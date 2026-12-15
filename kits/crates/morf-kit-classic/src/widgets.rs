//! MORF 1's Classic controls: `knob`, `slider`, `button`, `icon_button`, `toggle`, `drag_value`,
//! `stepped` and `meter`. Same call shapes (`Response` with `.size(..).variant(..).role(..)`) and
//! geometry (`theme.control × size steps` px), drawn with morf-next primitives and responding to
//! both pointer/keyboard input and [`crate::ext::SemanticAction`].

use std::ops::RangeInclusive;

use morf::Color;
use morf::prelude::{
    A11y, Align, Cursor, Edit, El, Id, IntoEl, Justify, Key, Len, Role, Ui, block, col, icon, row,
    spacer, stack, text,
};

use crate::canvas::{Draw, Paint, Path, Point, canvas};
use crate::ext::{ElExt, take_activate, take_numeric};
use crate::roles;
use crate::tokens::Space;

/// Visual emphasis of a Classic button or toggle (MORF 1's `Variant`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Variant {
    /// Filled with the control's role; contrast-checked ink.
    #[default]
    Solid,
    /// Role at low alpha over whatever sits underneath; role ink.
    Soft,
    /// Role stroke and ink, transparent interior.
    Outline,
    /// Ink only until hovered.
    Ghost,
}

/// A control's value range (MORF 1's `Domain`, plain ranges only).
#[derive(Debug, Clone, PartialEq)]
pub struct Domain {
    pub range: RangeInclusive<f64>,
}

impl From<RangeInclusive<f64>> for Domain {
    fn from(range: RangeInclusive<f64>) -> Self {
        Self { range }
    }
}

impl Domain {
    fn unit(&self, v: f64) -> f64 {
        let (a, b) = (*self.range.start(), *self.range.end());
        if (b - a).abs() < f64::EPSILON {
            0.0
        } else {
            ((v - a) / (b - a)).clamp(0.0, 1.0)
        }
    }
    fn at(&self, t: f64) -> f64 {
        let (a, b) = (*self.range.start(), *self.range.end());
        a + t.clamp(0.0, 1.0) * (b - a)
    }
    fn clamp(&self, v: f64) -> f64 {
        let (a, b) = (*self.range.start(), *self.range.end());
        v.clamp(a.min(b), a.max(b))
    }
}

/// A control and whether this frame's gesture changed its value (MORF 1's `Response`).
#[derive(Debug, Clone)]
pub struct Response<T = bool, C = Control> {
    pub changed: T,
    pub el: C,
}

impl<T> Response<T, Control> {
    /// The control's size step.
    pub fn size(mut self, size: Space) -> Self {
        self.el.size = size;
        self
    }
    /// The reading shows `text` instead of the number.
    pub fn value_text(mut self, text: impl Into<String>) -> Self {
        self.el.text = Some(text.into());
        self
    }
    /// The control's base size in px, past the size steps.
    pub fn px(mut self, px: f64) -> Self {
        self.el.px = Some(px);
        self
    }
    /// The control's emphasis variant (`Solid`, `Soft`, `Outline`, `Ghost`).
    pub fn variant(mut self, variant: Variant) -> Self {
        self.el.variant = variant;
        self
    }
    /// The colour role the control paints with.
    pub fn role(mut self, role: Role) -> Self {
        self.el.role = role;
        self
    }
    /// Explicit width override.
    pub fn w(mut self, w: impl Into<Len>) -> Self {
        self.el.w = Some(w.into());
        self
    }
    /// Explicit height override.
    pub fn h(mut self, h: impl Into<Len>) -> Self {
        self.el.h = Some(h.into());
        self
    }
    /// Tooltip text.
    pub fn tip(mut self, tip: impl Into<String>) -> Self {
        self.el.tip = Some(tip.into());
        self
    }
    /// Accessible name override.
    pub fn named(mut self, label: impl Into<String>) -> Self {
        self.el.named = Some(label.into());
        self
    }
}

impl<T> Response<T, El> {
    pub fn w(mut self, w: impl Into<Len>) -> Self {
        self.el = self.el.w(w);
        self
    }
    pub fn h(mut self, h: impl Into<Len>) -> Self {
        self.el = self.el.h(h);
        self
    }
    pub fn tip(mut self, tip: impl Into<String>) -> Self {
        self.el = self.el.tip(tip);
        self
    }
    pub fn named(mut self, label: impl Into<String>) -> Self {
        self.el = self.el.named(label);
        self
    }
}

impl<T, C: IntoEl> IntoEl for Response<T, C> {
    fn into_el(self) -> El {
        self.el.into_el()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Knob,
    Slider,
    Button(Option<char>),
    Toggle(bool),
    DragValue,
}

/// A Classic control, built when it becomes an [`El`].
#[derive(Debug, Clone)]
pub struct Control {
    kind: Kind,
    id: Id,
    label: String,
    value: f64,
    t: f64,
    hover: f64,
    hovered: bool,
    text: Option<String>,
    size: Space,
    px: Option<f64>,
    variant: Variant,
    role: Role,
    w: Option<Len>,
    h: Option<Len>,
    tip: Option<String>,
    named: Option<String>,
}

impl Control {
    fn new(kind: Kind, id: Id, label: &str, value: f64, t: f64, hover: f64, hovered: bool) -> Self {
        Self {
            kind,
            id,
            label: label.into(),
            value,
            t,
            hover,
            hovered,
            text: None,
            size: Space::M,
            px: None,
            variant: Variant::Solid,
            role: Role::Primary,
            w: None,
            h: None,
            tip: None,
            named: None,
        }
    }
    /// Lowers the control into its [`El`] (MORF 1's `Control::el`).
    pub fn el(self) -> El {
        self.into_el()
    }
    /// Formatted value readout shown on the control (MORF 1's `Control::value_text`).
    pub fn value_text(mut self, s: impl Into<String>) -> Self {
        self.text = Some(s.into());
        self
    }
    fn base(&self) -> f64 {
        self.px
            .unwrap_or_else(|| roles::current().control * self.size.control_steps())
    }
    fn reading(&self) -> String {
        self.text
            .clone()
            .unwrap_or_else(|| format!("{:.2}", self.value))
    }
}

impl IntoEl for Control {
    fn into_el(self) -> El {
        let el = match self.kind {
            Kind::Knob => knob_el(&self),
            Kind::Slider => slider_el(&self),
            Kind::Button(sym) => button_el(&self, sym),
            Kind::Toggle(on) => toggle_el(&self, on),
            Kind::DragValue => drag_value_el(&self),
        };
        finish_control(el, &self)
    }
}

fn finish_control(mut el: El, c: &Control) -> El {
    if let Some(w) = c.w {
        el = el.w(w);
    }
    if let Some(h) = c.h {
        el = el.h(h);
    }
    if let Some(tip) = &c.tip {
        el = el.tip(tip.clone());
    }
    if let Some(named) = &c.named {
        el = el.named(named.clone());
    }
    el
}

/// Where a gesture started.
#[derive(Debug, Clone, Copy, Default)]
struct Grab {
    base: f64,
    x0: f32,
    y0: f32,
}

const FINE_DRAG: f64 = 0.1;

/// Moves `value` with a press-drag on `id`: `travel` px sweeps the range, vertical drags count
/// upward. `jump` (grip) first puts a slider's thumb under a press that misses it.
fn drag(
    ui: &mut Ui,
    id: Id,
    value: &mut f64,
    d: &Domain,
    travel: f64,
    vertical: bool,
    jump: Option<f64>,
) {
    if travel <= 0.0 {
        return;
    }
    if ui.edit(id) == Some(Edit::Begin) {
        if let (Some(grip), Some(p)) = (jump, ui.local_pos(id)) {
            let along = f64::from(p.x);
            let at = d.unit(*value) * travel + grip / 2.0;
            if (along - at).abs() > grip / 2.0 {
                *value = d.at((along - grip / 2.0) / travel);
            }
        }
        let p = ui
            .last_pointer()
            .or_else(|| ui.local_pos(id))
            .unwrap_or_default();
        *ui.local::<Grab>(id) = Grab {
            base: d.unit(*value),
            x0: p.x,
            y0: p.y,
        };
    } else if ui.active(id)
        && let Some(p) = ui.last_pointer().or_else(|| ui.local_pos(id))
    {
        let g = *ui.local::<Grab>(id);
        let moved = if vertical { g.y0 - p.y } else { p.x - g.x0 };
        let scale = if ui.mods().shift { FINE_DRAG } else { 1.0 };
        *value = d.at(g.base + f64::from(moved) * scale / travel);
    }
}

pub(crate) fn drag_range(
    ui: &mut Ui,
    id: Id,
    value: &mut f64,
    range: RangeInclusive<f64>,
    travel: f64,
    vertical: bool,
) -> bool {
    let before = *value;
    drag(ui, id, value, &Domain::from(range), travel, vertical, None);
    (before - *value).abs() > f64::EPSILON
}

fn default_step(range: &RangeInclusive<f64>) -> f64 {
    (*range.end() - *range.start()) / 100.0
}

/// Steps `value` from keyboard arrows / PageUp / PageDown / Home / End when `id` is focused
/// (MORF 1's `stepped`).
pub fn stepped(ui: &Ui, id: &str, value: &mut f64, range: &RangeInclusive<f64>) -> bool {
    let (lo, hi) = (*range.start(), *range.end());
    if !(lo.is_finite() && hi.is_finite()) || !ui.focused(Id::of(id)) {
        return false;
    }
    let before = *value;
    let step = default_step(range);
    let (min, max) = (lo.min(hi), lo.max(hi));
    for k in ui.keys() {
        let one = step * if k.mods.shift { FINE_DRAG } else { 1.0 };
        *value = match k.key {
            Key::Right | Key::Up => *value + one,
            Key::Left | Key::Down => *value - one,
            Key::Home => lo,
            Key::End => hi,
            _ => continue,
        }
        .clamp(min, max);
    }
    before.to_bits() != value.to_bits()
}

fn apply_semantic_numeric(ui: &mut Ui, id: Id, value: &mut f64, d: &Domain) {
    let (set, steps) = take_numeric(ui, id);
    if let Some(v) = set {
        *value = d.clamp(v);
    }
    if steps != 0 {
        *value = d.clamp(*value + f64::from(steps) * default_step(&d.range));
    }
    stepped(ui, id.as_str(), value, &d.range);
}

fn activated(ui: &mut Ui, id: Id) -> bool {
    let key = ui.focused(id)
        && ui
            .keys()
            .iter()
            .any(|k| matches!(k.key, Key::Enter | Key::Space));
    ui.clicked(id) || take_activate(ui, id) || key
}

fn hover(ui: &mut Ui, id: Id) -> f64 {
    let on = if ui.hovered(id) { 1.0 } else { 0.0 };
    f64::from(ui.tween(format!("{}#hover", id.as_str()), on))
}

const THUMB: f64 = 0.35;
const LANE: f64 = 0.45;
const DRAG_TRAVEL: f64 = 200.0;

/// A dial: 120 px of vertical drag sweeps the range whatever its size.
pub fn knob(
    ui: &mut Ui,
    id: impl Into<Id>,
    label: &str,
    value: &mut f64,
    range: impl Into<Domain>,
) -> Response {
    let (id, d) = (id.into(), range.into());
    let before = *value;
    drag(ui, id, value, &d, 120.0, true, None);
    apply_semantic_numeric(ui, id, value, &d);
    let hovered = ui.hovered(id);
    let hover = hover(ui, id);
    let el = Control::new(
        Kind::Knob,
        id,
        label,
        *value,
        d.unit(*value),
        hover,
        hovered,
    );
    Response {
        changed: (before - *value).abs() > f64::EPSILON,
        el,
    }
}

/// Label, reading and a lane; a press off the thumb jumps there and the drag carries on.
pub fn slider(
    ui: &mut Ui,
    id: impl Into<Id>,
    label: &str,
    value: &mut f64,
    range: impl Into<Domain>,
) -> Response {
    let (id, d) = (id.into(), range.into());
    let before = *value;
    let hovered = ui.hovered(id);
    let h = if hovered { 1.0 } else { 0.0 };
    if let Some(r) = ui.rect(id) {
        let grip = f64::from(r.h) * THUMB / LANE + 2.0 * h;
        drag(ui, id, value, &d, f64::from(r.w) - grip, false, Some(grip));
    }
    apply_semantic_numeric(ui, id, value, &d);
    let hover = hover(ui, id);
    let el = Control::new(
        Kind::Slider,
        id,
        label,
        *value,
        d.unit(*value),
        hover,
        hovered,
    );
    Response {
        changed: (before - *value).abs() > f64::EPSILON,
        el,
    }
}

/// A clickable button (MORF 1's `button`).
pub fn button(ui: &mut Ui, id: impl Into<Id>, label: &str) -> Response<bool, Control> {
    let id = id.into();
    let changed = activated(ui, id);
    let hovered = ui.hovered(id);
    let hover = hover(ui, id);
    Response {
        changed,
        el: Control::new(Kind::Button(None), id, label, 0.0, 0.0, hover, hovered),
    }
}

/// An icon-only button whose label is its accessible name and tooltip (MORF 1's `icon_button`).
pub fn icon_button(
    ui: &mut Ui,
    id: impl Into<Id>,
    label: &str,
    symbol: char,
) -> Response<bool, Control> {
    let id = id.into();
    let changed = activated(ui, id);
    let hovered = ui.hovered(id);
    let hover = hover(ui, id);
    Response {
        changed,
        el: Control::new(
            Kind::Button(Some(symbol)),
            id,
            label,
            0.0,
            0.0,
            hover,
            hovered,
        ),
    }
}

/// A boolean switch: click, Space/Enter when focused, or `SemanticAction::activate` flips `on`.
pub fn toggle(
    ui: &mut Ui,
    id: impl Into<Id>,
    label: &str,
    on: &mut bool,
) -> Response<bool, Control> {
    let id = id.into();
    let changed = activated(ui, id);
    if changed {
        *on = !*on;
    }
    let hovered = ui.hovered(id);
    let hover = hover(ui, id);
    Response {
        changed,
        el: Control::new(
            Kind::Toggle(*on),
            id,
            label,
            if *on { 1.0 } else { 0.0 },
            if *on { 1.0 } else { 0.0 },
            hover,
            hovered,
        ),
    }
}

/// A draggable numeric readout (MORF 1's `drag_value`).
pub fn drag_value(
    ui: &mut Ui,
    id: impl Into<Id>,
    label: &str,
    value: &mut f64,
    range: impl Into<Domain>,
) -> Response<bool, Control> {
    let (id, d) = (id.into(), range.into());
    let before = *value;
    drag(ui, id, value, &d, DRAG_TRAVEL, false, None);
    apply_semantic_numeric(ui, id, value, &d);
    let hovered = ui.hovered(id);
    let hover = hover(ui, id);
    Response {
        changed: (before - *value).abs() > f64::EPSILON,
        el: Control::new(
            Kind::DragValue,
            id,
            label,
            *value,
            d.unit(*value),
            hover,
            hovered,
        ),
    }
}

/// Peak and RMS levels for [`meter`] (0..=1 linear or dBFS normalised).
/// Channels shown by [`meter`], as linear amplitudes (`1.0` = 0 dBFS).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Levels {
    pub peak: f32,
    pub rms: f32,
    channels: Vec<f32>,
}

impl Levels {
    fn as_channels(&self) -> Vec<f32> {
        if self.channels.is_empty() {
            vec![self.peak]
        } else {
            self.channels.clone()
        }
    }
}

impl From<f32> for Levels {
    fn from(peak: f32) -> Self {
        Self {
            peak,
            rms: 0.0,
            channels: vec![peak],
        }
    }
}
impl From<f64> for Levels {
    fn from(peak: f64) -> Self {
        Self {
            peak: peak as f32,
            rms: 0.0,
            channels: vec![peak as f32],
        }
    }
}
impl From<(f32, f32)> for Levels {
    fn from((peak, rms): (f32, f32)) -> Self {
        Self {
            peak,
            rms,
            channels: vec![peak],
        }
    }
}
impl<const N: usize> From<[f32; N]> for Levels {
    fn from(v: [f32; N]) -> Self {
        let peak = v.iter().copied().fold(0.0_f32, f32::max);
        Self {
            peak,
            rms: 0.0,
            channels: v.to_vec(),
        }
    }
}
impl From<&[f32]> for Levels {
    fn from(v: &[f32]) -> Self {
        let peak = v.iter().copied().fold(0.0_f32, f32::max);
        Self {
            peak,
            rms: 0.0,
            channels: v.to_vec(),
        }
    }
}
impl From<Vec<f32>> for Levels {
    fn from(v: Vec<f32>) -> Self {
        let peak = v.iter().copied().fold(0.0_f32, f32::max);
        Self {
            peak,
            rms: 0.0,
            channels: v,
        }
    }
}

/// Where on a meter running from `floor` dB to 0 dBFS a linear `level` sits.
pub fn meter_position(level: f32, floor: f32) -> f64 {
    if !level.is_finite() || level <= 0.0 {
        return 0.0;
    }
    f64::from(((20.0 * level.log10() - floor) / -floor).clamp(0.0, 1.0))
}

#[derive(Default)]
struct MeterHold {
    channels: Vec<f32>,
}

/// A Classic level meter (MORF 1's `meter`): multi-channel dB bars, peak hold, click-to-clear.
#[derive(Debug, Clone)]
pub struct Meter {
    id: Id,
    levels: Vec<f32>,
    hold: Vec<f32>,
    floor: f32,
    segments: usize,
    ticks: bool,
    readout: bool,
    vertical: bool,
    quiet: morf::prelude::Fill,
    w: Option<Len>,
    h: Option<Len>,
}

impl Meter {
    /// Quietest level shown, in dB (default `-60.0`).
    pub fn floor(mut self, db: f64) -> Self {
        self.floor = (db as f32).min(-1.0);
        self
    }
    /// LED-style: `n` lit segments instead of a continuous bar.
    pub fn segments(mut self, n: usize) -> Self {
        self.segments = n;
        self
    }
    /// Tick marks at -48, -36, -24, -12, -6 and 0 dB.
    pub fn ticks(mut self) -> Self {
        self.ticks = true;
        self
    }
    /// Held peak readout in dB beside the bars.
    pub fn readout(mut self) -> Self {
        self.readout = true;
        self
    }
    pub fn vertical(mut self) -> Self {
        self.vertical = true;
        self
    }
    pub fn horizontal(mut self) -> Self {
        self.vertical = false;
        self
    }
    /// Quiet-zone bar fill (below -12 dB; default `Role::Primary`).
    pub fn color(mut self, fill: impl Into<morf::prelude::Fill>) -> Self {
        self.quiet = fill.into();
        self
    }
    pub fn w(mut self, w: impl Into<Len>) -> Self {
        self.w = Some(w.into());
        self
    }
    pub fn h(mut self, h: impl Into<Len>) -> Self {
        self.h = Some(h.into());
        self
    }
    /// Loudest held peak across channels (linear amplitude).
    pub fn held(&self) -> f32 {
        self.hold.iter().copied().fold(0.0_f32, f32::max)
    }
    /// Builds the meter element tree.
    pub fn el(self) -> El {
        self.into_el()
    }
}

fn fill_to_classic_paint(fill: &morf::prelude::Fill) -> crate::canvas::Paint {
    match fill {
        morf::prelude::Fill::Role(r) => crate::canvas::Paint::Role(*r),
        morf::prelude::Fill::Color(c) => crate::canvas::Paint::Color(*c),
        morf::prelude::Fill::Paint(p) => crate::canvas::Paint::Native((**p).clone()),
    }
}

fn rect_path(x0: f64, y0: f64, x1: f64, y1: f64) -> crate::canvas::Path {
    crate::canvas::Path::polyline(
        [
            crate::canvas::Point::new(x0, y0),
            crate::canvas::Point::new(x1, y0),
            crate::canvas::Point::new(x1, y1),
            crate::canvas::Point::new(x0, y1),
        ],
        true,
    )
}

impl IntoEl for Meter {
    fn into_el(self) -> El {
        let Meter {
            id,
            levels,
            hold,
            floor,
            segments,
            ticks,
            readout,
            vertical,
            quiet,
            w,
            h,
        } = self;
        let at: Vec<f64> = levels.iter().map(|&l| meter_position(l, floor)).collect();
        let held: Vec<f64> = hold.iter().map(|&l| meter_position(l, floor)).collect();
        let channels = at.len().max(1);
        let (ink, danger) = (meter_position(0.251, floor), meter_position(0.708, floor));
        let tick_at: Vec<f64> = [-48.0_f32, -36.0, -24.0, -12.0, -6.0, 0.0]
            .into_iter()
            .filter(|&db| db > floor)
            .map(|db| f64::from((db - floor) / -floor))
            .collect();
        let quiet_paint = fill_to_classic_paint(&quiet);
        let zone = move |p: f64| -> crate::canvas::Paint {
            if p > danger {
                crate::canvas::Paint::Role(Role::Danger)
            } else if p > ink {
                crate::canvas::Paint::Role(Role::Ink)
            } else {
                quiet_paint.clone()
            }
        };
        let bars = crate::canvas::canvas(move |size| {
            let (len, across) = if vertical {
                (size.height, size.width)
            } else {
                (size.width, size.height)
            };
            let marks = if ticks { 3.0 } else { 0.0 };
            let gap = 1.0;
            let bar = ((across - marks - gap * (channels - 1) as f64) / channels as f64).max(1.0);
            let span = |a: f64, b: f64, c: usize| {
                let (a, b) = (a * len, b * len);
                let x = c as f64 * (bar + gap);
                if vertical {
                    rect_path(x, len - b, x + bar, len - a)
                } else {
                    rect_path(a, x, b, x + bar)
                }
            };
            let off = crate::canvas::Paint::Role(Role::Dim).faded(0.14);
            let mut draws = Vec::new();
            for (c, (&level, &hold_pos)) in at.iter().zip(&held).enumerate() {
                if segments > 0 {
                    let pitch = 1.0 / segments as f64;
                    let top = ((hold_pos * segments as f64).ceil() as usize).saturating_sub(1);
                    for i in 0..segments {
                        let (a, b) = (i as f64 * pitch, (i + 1) as f64 * pitch);
                        let lit = level > 0.0 && a < level || hold_pos > 0.0 && i == top;
                        let paint = if lit { zone(b) } else { off.clone() };
                        draws.push(crate::canvas::Draw::fill(
                            span(a, b - pitch * 0.15, c),
                            paint,
                        ));
                    }
                } else {
                    draws.push(crate::canvas::Draw::fill(span(0.0, 1.0, c), off.clone()));
                    for (a, b) in [(0.0, ink), (ink, danger), (danger, 1.0)] {
                        let b = b.min(level);
                        if b > a {
                            draws.push(crate::canvas::Draw::fill(span(a, b, c), zone(b)));
                        }
                    }
                    if hold_pos > 0.0 {
                        let t = 2.0 / len.max(1.0);
                        draws.push(crate::canvas::Draw::fill(
                            span((hold_pos - t).max(0.0), hold_pos, c),
                            zone(hold_pos),
                        ));
                    }
                }
            }
            if ticks {
                let x = channels as f64 * (bar + gap) - gap + 1.0;
                for &t in &tick_at {
                    let p = (t * len).clamp(0.0, len - 1.0);
                    draws.push(crate::canvas::Draw::fill(
                        if vertical {
                            rect_path(x, len - p - 1.0, x + 2.0, len - p)
                        } else {
                            rect_path(p, x, p + 1.0, x + 2.0)
                        },
                        crate::canvas::Paint::Role(Role::Dim),
                    ));
                }
            }
            draws
        });
        let thick = Len::Px(
            (channels as f32) * 4.0 + (channels - 1) as f32 + if ticks { 3.0 } else { 0.0 },
        );
        let bars = if vertical {
            bars.w(w.unwrap_or(thick)).h(h.unwrap_or(Len::Pct(100.0)))
        } else {
            bars.w(w.unwrap_or(Len::Pct(100.0))).h(h.unwrap_or(thick))
        }
        .shrink(0.0);
        let body = if readout {
            let peak = hold.iter().copied().fold(0.0_f32, f32::max);
            let text_db = if peak <= 1e-4 {
                "-inf".to_owned()
            } else {
                format!("{:+.1}", 20.0 * peak.log10())
            };
            let reading = text(text_db)
                .fill(if peak >= 0.999 {
                    Role::Danger
                } else {
                    Role::Dim
                })
                .lines(1)
                .reserve("-00.0");
            if vertical {
                col([bars, reading]).gap(Space::Xs).align(Align::Center)
            } else {
                row([bars, reading]).gap(Space::Xs).align(Align::Center)
            }
        } else {
            bars
        };
        body.cursor(Cursor::Pointer)
            .a11y(A11y::new("Level", "meter"))
            .tip("Level · click clears the held peak")
            .id(id)
    }
}

/// A level meter widget (MORF 1's `meter`).
pub fn meter(ui: &mut Ui, id: impl Into<Id>, levels: impl Into<Levels>) -> Meter {
    let id = id.into();
    let levels = levels.into().as_channels();
    let pressed = ui.clicked(id);
    let hold = {
        let state = ui.local::<MeterHold>(id);
        if pressed || state.channels.len() != levels.len() {
            state.channels.clear();
            state.channels.resize(levels.len(), 0.0);
        }
        for (h, &l) in state.channels.iter_mut().zip(&levels) {
            let l = if l.is_finite() {
                l.clamp(0.0, 1.0)
            } else {
                0.0
            };
            *h = l.max(*h * 0.992);
            if *h < 1e-4 {
                *h = 0.0;
            }
        }
        state.channels.clone()
    };
    Meter {
        id,
        levels,
        hold,
        floor: -60.0,
        segments: 0,
        ticks: false,
        readout: false,
        vertical: false,
        quiet: Role::Primary.into(),
        w: None,
        h: None,
    }
}

/// Resolves a Classic control's fill, optional stroke, and ink colour for `(variant, role, hovered)`.
fn variant_paint(
    variant: Variant,
    role: Role,
    hovered: bool,
) -> (Option<Color>, Option<(Color, f32)>, Color) {
    let theme = roles::current();
    let p = &theme.palette;
    let under = p.surface();
    let base = p.color(role, under);
    match variant {
        Variant::Solid => {
            let fill = if hovered { p.hover(base) } else { base };
            (Some(fill), None, p.on(fill))
        }
        Variant::Soft => {
            let a = if hovered { 0.28 } else { 0.18 };
            (Some(base.with_alpha(a)), None, base)
        }
        Variant::Outline => {
            let fill = hovered.then(|| base.with_alpha(0.10));
            (fill, Some((base, theme.stroke_width as f32)), base)
        }
        Variant::Ghost => {
            let fill = hovered.then(|| base.with_alpha(0.12));
            (fill, None, base)
        }
    }
}

fn button_el(c: &Control, symbol: Option<char>) -> El {
    let theme = roles::current();
    let px = c.base();
    let (fill, stroke, ink) = variant_paint(c.variant, c.role, c.hovered);
    let pad_y = ((px - theme.text * 1.25) * 0.5).max(0.0);
    let mut face = match symbol {
        Some(ch) => row([icon(ch).text_size(px * 0.5).fill(ink)])
            .square(px)
            .tip(c.label.clone()),
        None => row([text(c.label.clone()).fill(ink)]).pad(((px * 0.4) as f32, pad_y as f32)),
    };
    face = face
        .center()
        .pill()
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(c.label.clone(), "button"))
        .focusable()
        .id(c.id);
    if let Some(bg) = fill {
        face = face.fill(bg);
    }
    if let Some((col, w)) = stroke {
        face = face.stroke(col, w);
    }
    face
}

fn toggle_el(c: &Control, on: bool) -> El {
    let px = c.base();
    let (w, h) = (px, px * 0.55);
    let t = if on { 1.0 } else { 0.0 };
    let (fill, stroke, _) = if on {
        variant_paint(c.variant, c.role, c.hovered)
    } else {
        let p = roles::current().palette;
        let base = p.color(Role::Field, p.surface());
        (
            Some(if c.hovered { p.hover(base) } else { base }),
            None,
            p.ink(),
        )
    };
    let mut track = row([
        spacer().grow(t),
        block(h * 0.73, h * 0.73).pill().fill(Role::Ink),
        spacer().grow(1.0 - t),
    ])
    .w(w)
    .h(h)
    .pad((h * 0.14) as f32)
    .pill()
    .cursor(Cursor::Pointer)
    .a11y(A11y::new(c.label.clone(), "switch").value(if on { "on" } else { "off" }))
    .focusable()
    .id(c.id);
    if let Some(bg) = fill {
        track = track.fill(bg);
    }
    if let Some((col, sw)) = stroke {
        track = track.stroke(col, sw);
    }
    track
}

fn drag_value_el(c: &Control) -> El {
    let px = c.base();
    let (fill, stroke, ink) = variant_paint(c.variant, c.role, c.hovered);
    let mut box_el = row([text(c.reading()).fill(ink)])
        .center()
        .h(px)
        .pad(((px * 0.35) as f32, 0.0_f32))
        .pill()
        .cursor(Cursor::EwResize)
        .a11y(A11y::new(c.label.clone(), "slider").value(c.reading()))
        .focusable()
        .id(c.id);
    if let Some(bg) = fill {
        box_el = box_el.fill(bg);
    }
    if let Some((col, sw)) = stroke {
        box_el = box_el.stroke(col, sw);
    }
    box_el
}

/// MORF 1's `Knob::clean`: a thin track, an ink arc, a quiet face with a soft shadow.
fn dial(t: f64) -> El {
    canvas(move |size| {
        let c = Point::new(size.width * 0.5, size.height * 0.5);
        let r = size.width.min(size.height) * 0.5;
        let (ring, width) = (r * 0.92, r * 0.14);
        let arc = |from: f64, to: f64| {
            Path::polyline(
                (0..=48).map(|i| {
                    let a = std::f64::consts::PI
                        * (0.75 + 1.5 * (from + (to - from) * f64::from(i) / 48.0));
                    Point::new(c.x + a.cos() * ring, c.y + a.sin() * ring)
                }),
                false,
            )
        };
        let face = (ring - width * 0.5).max(0.0);
        let mut draws = vec![
            Draw::stroke(arc(0.0, 1.0), Role::Level(4), width),
            Draw::stroke(arc(0.0, t), Role::Ink, width),
        ];
        if let Ok(circle) = Path::circle(c, face) {
            draws.push(Draw::shadow(
                circle.clone(),
                r * 0.12,
                (0.0, 0.0),
                Paint::from(Role::Level(-12)).faded(0.55),
            ));
            draws.push(Draw::fill(circle, Role::Level(5)));
        }
        draws
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
}

fn knob_el(c: &Control) -> El {
    let px = c.base();
    let size = px * 1.25;
    let line = |s: &str| text(s).text_size(px * 0.3).fill(Role::Ink);
    let reading = c.reading();
    let reading = match reading.split_once(' ') {
        Some((v, u)) => col([line(v), line(u)]).gap(0.0).align(Align::Center),
        None => line(&reading),
    };
    // Square by its height, so an overflowing column shrinks the dial as MORF 1's `square` did.
    let face = stack([
        dial(c.t),
        col([reading])
            .center()
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0)),
    ])
    .h(size)
    .aspect(1.0)
    .cursor(Cursor::NsResize)
    .focusable()
    .id(c.id);
    let mut parts = vec![face];
    if !c.label.is_empty() {
        parts.push(text(c.label.clone()).text_size(px * 0.3).fill(Role::Dim));
    }
    col(parts).gap(Space::Xs).align(Align::Center)
}

fn slider_el(c: &Control) -> El {
    let px = c.base();
    let (lane, grip, cross) = (px * LANE, px * THUMB + 2.0 * c.hover, px * 0.15);
    let t = c.t;
    let header = row([
        text(c.label.clone()),
        spacer(),
        text(c.reading()).fill(Role::Dim),
    ])
    .gap(Space::S);
    let rail = row([
        block(0.0, cross).grow(0.0),
        block(0.0, cross).grow(t).pill().fill(Role::Primary),
        block(0.0, cross).grow(1.0 - t),
    ])
    .h(cross)
    .w(Len::Pct(100.0))
    .pill()
    .fill(Role::Field);
    let rail = col([rail])
        .justify(Justify::Center)
        .w(Len::Pct(100.0))
        .h(Len::Pct(100.0));
    let thumb = row([
        spacer().grow(t),
        block(grip, grip).pill().fill(Role::Primary),
        spacer().grow(1.0 - t),
    ])
    .align(Align::Center)
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0));
    let lane_el = stack([rail, thumb])
        .h(lane)
        .w(Len::Pct(100.0))
        .cursor(Cursor::EwResize)
        .focusable()
        .id(c.id);
    col([header, lane_el]).gap(Space::Xs)
}

/// Single-line text field (MORF 1's `text_input`), backed by `morf-kit-entry`.
pub fn text_input(ui: &mut Ui, id: impl Into<Id>, value: &mut String) -> Response<bool, El> {
    let id = id.into();
    let tokens = morf_kit::Tokens::default();
    let r = morf_kit_entry::entry(
        ui,
        &tokens,
        id.as_str(),
        value,
        &morf_kit_entry::EntryOpts::default(),
    );
    Response {
        changed: r.changed,
        el: r.el,
    }
}

/// Classic machined knob visual spec (MORF 1's `widgets::Knob`).
#[derive(Debug, Clone)]
pub struct Knob {
    pub ring: f64,
    pub width: f64,
    pub inset: f64,
    pub track: morf::prelude::Fill,
    pub arc: Option<morf::prelude::Fill>,
    pub face: morf::prelude::Fill,
    pub cap: morf::prelude::Cap,
    pub shadow: Option<(f64, morf::prelude::Fill)>,
    pub pointer: morf::prelude::Fill,
}

impl Knob {
    /// Default Classic knob spec (`Knob::k()`).
    pub fn k() -> Self {
        Self {
            ring: 0.78,
            width: 0.125,
            inset: 0.14,
            track: Role::Level(3).into(),
            arc: None,
            face: Role::Raised.into(),
            cap: morf::prelude::Cap::Round,
            shadow: None,
            pointer: Role::Ink.into(),
        }
    }
}

/// Inline exact-value entry popup state (MORF 1's `ExactEntry`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExactEntry {
    pub target: Option<String>,
    pub text: String,
}

/// Simple option chooser row (MORF 1's `chooser`).
pub fn chooser<T: Copy + PartialEq>(
    ui: &mut Ui,
    id: impl Into<Id>,
    current: &mut T,
    options: &[(T, &str)],
) -> Response<bool, El> {
    let base = id.into();
    let mut changed = false;
    let mut items = Vec::with_capacity(options.len());
    for (idx, (val, label)) in options.iter().enumerate() {
        let on = *current == *val;
        let btn = button(ui, Id::from(format!("{}.{idx}", base.as_str())), label).variant(if on {
            Variant::Solid
        } else {
            Variant::Ghost
        });
        if btn.changed {
            *current = *val;
            changed = true;
        }
        items.push(btn.into_el());
    }
    Response {
        changed,
        el: row(items).gap(Space::Xs),
    }
}
