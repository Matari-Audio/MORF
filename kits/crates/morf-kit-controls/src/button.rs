//! Pressable controls: buttons in four variants, icon buttons, stepped choosers, toggles and
//! segmented choices (and their tab form).

use morf::prelude::{
    A11y, Align, Color, Cursor, El, Id, IntoEl, Justify, Key, Len, block, col, row, stack,
};
use morf::raw::{CanvasKey, MemoToken};
use morf_kit::paint::box_fade;
use morf_kit::plane::{self, Emphasis, Ring, Role, State};
use morf_kit::{
    Face, RadiusRole, Tokens, Tone, Type, Value, activated, cycle, flip, glyph, ink_text, part_id,
};

fn len_key(k: CanvasKey, len: Len) -> CanvasKey {
    match len {
        Len::Px(v) => k.u64(1).f32(v),
        Len::Fill => k.u64(2),
        Len::Fit => k.u64(3),
        Len::Pct(v) => k.u64(4).f32(v),
        Len::Container(v) => k.u64(5).f32(v),
        Len::Clamp { min, pct, max } => k.u64(6).f32(min).f32(pct).f32(max),
    }
}

/// How a button is filled and inked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Variant {
    /// The tone, filled, with the on-accent ink. The one live action in a panel.
    #[default]
    Solid,
    /// The tone at a low alpha with the tone as ink.
    Soft,
    /// Recessed `Tone::Well` surface matching `bar_slider` tracks and `select` fields
    /// (`.tone(...)` is ignored).
    Well,
    /// The tone as a hairline and as ink.
    Outline,
    /// Dim ink only, easing to the tone under the pointer.
    Ghost,
    /// Dual-accent 90° horizontal gradient jewel pill between two tones.
    DualGradient(Tone, Tone),
}

/// A pressable control; [`Button::clicked`] reports this frame's activation.
#[derive(Debug, Clone)]
pub struct Button<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    a11y: bool,
    id: morf::Id,
    name: String,
    clicked: bool,
    hover: f32,
    press: f32,
    focus: bool,
    variant: Variant,
    tone: Tone,
    ty: Type,
    face: Face,
    text: Option<String>,
    icon: Option<char>,
    icon_on: bool,
    content: Option<El>,
    /// The height of a box around a picture.
    side: Option<f32>,
    inline: bool,
    role: &'static str,
}

/// A button with id `id` and accessible name `name`; give it `.label`, `.icon` or `.content`.
pub fn button<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    id: impl Into<morf::Id>,
    name: impl Into<String>,
) -> Button<'t> {
    let id = id.into();
    Button {
        t,
        memo: ui.memo_token(),
        a11y: ui.accessibility(),
        id,
        name: name.into(),
        clicked: activated(ui, id),
        hover: morf_kit::hover(ui, t, id),
        press: morf_kit::press(ui, t, id),
        focus: ui.focus_visible(id),
        variant: Variant::Solid,
        tone: Tone::Accent,
        ty: Type::Label,
        face: Face::Body,
        text: None,
        icon: None,
        icon_on: false,
        content: None,
        side: None,
        inline: false,
        role: "button",
    }
}

/// A square ghost button holding one icon glyph.
pub fn icon_button<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    id: &str,
    ch: char,
    name: impl Into<String>,
) -> Button<'t> {
    button(ui, t, id, name)
        .icon(ch)
        .variant(Variant::Ghost)
        .tone(Tone::Ink)
}

/// A ghost button that moves a stepped value to its next step on each press, labelled with
/// `labels[step]` (or the value's text past the end of `labels`).
pub fn stepped<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    v: &mut impl Value,
    labels: &[&str],
) -> Button<'t> {
    let step = cycle(ui, v);
    let id = v.hit_id();
    let text = labels
        .get(step)
        .map_or_else(|| v.text(), |s| (*s).to_owned());
    button(ui, t, id, v.label())
        .label(text)
        .variant(Variant::Ghost)
        .tone(Tone::Ink)
}

impl Button<'_> {
    #[must_use]
    pub fn label(mut self, s: impl Into<String>) -> Self {
        self.text = Some(s.into());
        self
    }
    #[must_use]
    pub fn icon(mut self, ch: char) -> Self {
        self.icon = Some(ch);
        self
    }
    /// Paired glyphs keep the same hit area and focus treatment in both states.
    #[must_use]
    pub fn toggle_icon(mut self, outline: char, filled: char, on: bool) -> Self {
        self.icon = Some(if on { filled } else { outline });
        self.icon_on = on;
        self.variant = Variant::Ghost;
        self.tone = Tone::Accent;
        self
    }
    /// Arbitrary kit-built content in place of the label.
    #[must_use]
    pub fn content(mut self, el: El) -> Self {
        self.content = Some(el);
        self
    }
    /// A picture in place of the label, in a box at least as wide as it is high (`side`). `draw`
    /// gets the ink, and tokens whose `size.icon` is what the box leaves for the picture.
    #[must_use]
    pub fn picture(mut self, side: f32, draw: impl FnOnce(&Tokens, Color) -> El) -> Self {
        let ink = self.ink();
        self.content = Some(draw(&self.t.in_box(side), ink));
        self.side = Some(side);
        self
    }
    #[must_use]
    pub fn variant(mut self, v: Variant) -> Self {
        self.variant = v;
        self
    }
    /// Paints a dual-accent 90° horizontal gradient jewel pill between `start` and `end`.
    #[must_use]
    pub fn dual_gradient(mut self, start: Tone, end: Tone) -> Self {
        self.variant = Variant::DualGradient(start, end);
        self
    }
    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
    #[must_use]
    pub fn ty(mut self, ty: Type) -> Self {
        self.ty = ty;
        self
    }
    #[must_use]
    pub fn face(mut self, face: Face) -> Self {
        self.face = face;
        self
    }
    /// No control height or padding: the button is as big as its content (a link in a line).
    #[must_use]
    pub fn inline(mut self) -> Self {
        self.inline = true;
        self
    }
    /// The accessible role (`"button"` by default, `"link"` for a link).
    #[must_use]
    pub fn role(mut self, role: &'static str) -> Self {
        self.role = role;
        self
    }
    #[must_use]
    pub fn clicked(&self) -> bool {
        self.clicked
    }
    /// Current eased hover progress (`0.0..=1.0`), sampled once for this frame.
    #[must_use]
    pub const fn hover(&self) -> f32 {
        self.hover
    }
    /// Current eased press progress (`0.0..=1.0`), sampled once for this frame.
    #[must_use]
    pub const fn press(&self) -> f32 {
        self.press
    }
    /// The ink this frame: derived from the exact [`plane::Surface`] resolved for this button
    /// (so ink and fill never diverge on contrast), eased toward the tone under a ghost's pointer.
    #[must_use]
    pub fn ink(&self) -> Color {
        resolve_button_surface(self).ink
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

fn resolve_button_surface(b: &Button<'_>) -> plane::Surface {
    let t = b.t;
    let state = State::interactive(b.hover > 0.0, b.press > 0.0, b.focus, false);
    let emphasis = match b.variant {
        Variant::Well => {
            let mut surf = plane::surface(
                t,
                Role::Inset,
                Role::Group,
                Emphasis::Tonal,
                state,
                b.hover,
                b.press,
            );
            let well = t.tone(Tone::Well);
            let fill = well.mix(t.tone(Tone::Ink), b.hover * 0.04 + b.press * 0.06);
            surf.fill = Some(fill);
            surf.radius = t.radius_for(RadiusRole::Control);
            surf.ink = plane::readable(t.tone(Tone::Ink), &[well, fill], plane::AA_TEXT);
            return surf;
        }
        Variant::Solid => Emphasis::Ink,
        Variant::Soft => Emphasis::Tonal,
        Variant::Outline => Emphasis::Outline,
        Variant::Ghost | Variant::DualGradient(_, _) => Emphasis::Quiet,
    };
    let tone_override = match b.variant {
        Variant::DualGradient(_, _) => None,
        _ => Some(b.tone),
    };
    let mut surf = plane::surface_toned(
        t,
        Role::Control,
        Role::Group,
        emphasis,
        state,
        b.hover,
        b.press,
        tone_override,
    );
    match b.variant {
        Variant::Ghost if b.role == "link" => {
            let base = t.tone(b.tone);
            surf.ink = if b.hover > 0.0 {
                base.mix(t.tone(Tone::Ink), 0.35 * b.hover)
            } else {
                base
            };
        }
        Variant::Ghost if b.icon_on => surf.ink = t.tone(b.tone),
        Variant::Ghost => {
            surf.ink = surf.muted.mix(t.tone(b.tone), b.hover);
        }
        Variant::DualGradient(_, _) => {
            surf.fill = None;
            surf.ramp = None;
            surf.edge = None;
            surf.ink = t.tone(Tone::Ink);
        }
        _ => {}
    }
    surf
}

fn build_button(b: Button<'_>, surf: plane::Surface) -> El {
    let (t, ink) = (b.t, surf.ink);
    let side = if b.inline {
        t.size.line
    } else {
        t.size.control
    };
    let mut parts = Vec::new();
    if let Some(ch) = b.icon {
        parts.push(glyph(t, ch, ink, side));
    }
    let is_link = matches!(b.variant, Variant::Ghost) && b.role == "link";
    if let Some(s) = b.text {
        let mut txt = ink_text(t, s, b.ty, b.face, ink);
        if matches!(b.variant, Variant::DualGradient(_, _)) {
            txt = txt.axes(&[("wght", 600.0)]);
        }
        if is_link {
            let underline =
                block(Len::Fit, t.stroke.hairline).fill(ink.with_alpha(0.35 + 0.65 * b.hover));
            parts.push(col([txt.lines(1), underline]).align(Align::Stretch));
        } else {
            parts.push(txt);
        }
    }
    let icon_only = parts.len() == 1 && b.icon.is_some() && b.content.is_none();
    if let Some(c) = b.content {
        parts.push(c);
    }
    let mut el = plane::apply(
        row(parts)
            .gap(t.space.xs)
            .align(Align::Center)
            .justify(Justify::Center),
        &surf,
    );
    if let Variant::DualGradient(start, end) = b.variant {
        let well = t.tone(Tone::Well);
        let sink = |c: Color| {
            if b.press > 0.0 {
                c.mix(well, 0.16 * b.press)
            } else {
                c
            }
        };
        let (c_start, c_end) = (sink(t.tone(start)), sink(t.tone(end)));
        let a = (0.22 + 0.12 * b.hover - 0.05 * b.press).clamp(0.0, 1.0);
        let rim_a = (0.20 + 0.14 * b.hover + 0.08 * b.press).clamp(0.0, 1.0);
        let rim = c_start.mix(c_end, 0.5).mix(t.tone(Tone::Ink), 0.35);
        el = el
            .fill(box_fade(90.0, c_start.with_alpha(a), c_end.with_alpha(a)))
            .stroke(rim.with_alpha(rim_a), 1.0);
    }
    if let Some(side) = b.side {
        el = el.h(side).min_w(side).pad((t.space.xs, 0.0));
    } else if !b.inline && !icon_only {
        el = el.h(t.size.control).pad((t.space.s, 0.0));
    }
    let el = el.control(A11y::new(b.name, b.role)).id(b.id);
    if is_link {
        el.cursor(Cursor::Pointer)
    } else {
        el
    }
}

impl IntoEl for Button<'_> {
    fn into_el(self) -> El {
        let surf = resolve_button_surface(&self);
        if self.content.is_some() || self.a11y {
            return build_button(self, surf);
        }
        let t = self.t;
        let side = if self.inline {
            t.size.line
        } else {
            t.size.control
        };
        let icon_only = self.icon.is_some() && self.text.is_none();
        let slot = CanvasKey::new(0x4d42_746e).of(&self.id).finish();
        let mut k = plane::key(CanvasKey::new(0x4d42_746e), &surf)
            .u64(slot)
            .str(&self.name)
            .str(self.role)
            .f32(side)
            .bool(self.inline)
            .bool(icon_only)
            .f32(t.space.xs);
        if matches!(self.variant, Variant::Ghost) && self.role == "link" {
            k = k.u64(2).f32(self.hover).f32(t.stroke.hairline);
        } else if let Variant::DualGradient(start, end) = self.variant {
            k = k
                .u64(1)
                .color(t.tone(start))
                .color(t.tone(end))
                .color(t.tone(Tone::Well))
                .color(t.tone(Tone::Ink))
                .f32(self.hover)
                .f32(self.press);
        } else {
            k = k.u64(0);
        }
        if !self.inline && !icon_only {
            k = k.f32(t.size.control).f32(t.space.s);
        }
        k = match self.icon {
            Some(ch) => k
                .u64(1)
                .u64(u64::from(ch))
                .f32(t.size.icon)
                .font(t.fonts.icons.as_ref()),
            None => k.u64(0),
        };
        k = match &self.text {
            Some(s) => k
                .u64(1)
                .str(s)
                .f32(t.text.get(self.ty))
                .font(t.fonts.get(self.face)),
            None => k.u64(0),
        };
        self.memo
            .memo(slot, k.finish(), move || build_button(self, surf))
    }
}

/// How a [`toggle`] shows on and off.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToggleStyle {
    /// On: filled with this tone (ink `Canvas`), or `None` to light only the ink.
    pub on_fill: Option<Tone>,
    pub on_ink: Tone,
    pub off_fill: Tone,
    pub off_ink: Tone,
    pub outline: Tone,
}

impl ToggleStyle {
    /// Calm neutral high-contrast selected fill, reserving Accent for primary actions and signals.
    #[must_use]
    pub const fn neutral() -> Self {
        Self {
            on_fill: Some(Tone::Raised),
            on_ink: Tone::Ink,
            off_fill: Tone::Field,
            off_ink: Tone::Dim,
            outline: Tone::Hairline,
        }
    }
    /// Fills with `tone` when on.
    #[must_use]
    pub const fn latch(tone: Tone) -> Self {
        Self {
            on_fill: Some(tone),
            on_ink: Tone::Canvas,
            off_fill: Tone::Field,
            off_ink: Tone::Dim,
            outline: Tone::Hairline,
        }
    }
    /// Lights its label in `tone` when on.
    #[must_use]
    pub const fn lamp(tone: Tone) -> Self {
        Self {
            on_fill: None,
            on_ink: tone,
            off_fill: Tone::Field,
            off_ink: Tone::Dim,
            outline: Tone::Hairline,
        }
    }
}

/// A switch bound to `v`: each activation flips it as one whole gesture.
#[derive(Debug, Clone)]
pub struct Toggle<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    a11y: bool,
    id: morf::Id,
    name: std::borrow::Cow<'static, str>,
    on: bool,
    hover: f32,
    focus: bool,
    label: Option<String>,
    style: ToggleStyle,
    compact: bool,
    w: Len,
}

pub fn toggle<'t>(ui: &mut morf::Ui, t: &'t Tokens, v: &mut impl Value) -> Toggle<'t> {
    let on = flip(ui, v);
    let name = v.label();
    let id = v.hit_id();
    Toggle {
        t,
        memo: ui.memo_token(),
        a11y: ui.accessibility(),
        id,
        label: None,
        name,
        on,
        hover: morf_kit::hover(ui, t, id),
        focus: ui.focus_visible(id),
        style: ToggleStyle::neutral(),
        compact: false,
        w: Len::Fit,
    }
}

impl Toggle<'_> {
    #[must_use]
    pub fn label(mut self, s: impl Into<String>) -> Self {
        self.label = Some(s.into());
        self
    }
    #[must_use]
    pub fn style(mut self, s: ToggleStyle) -> Self {
        self.style = s;
        self
    }
    /// Opts into accent lamp styling for live signals or primary states.
    #[must_use]
    pub fn accent(mut self) -> Self {
        self.style = ToggleStyle::lamp(Tone::Accent);
        self
    }
    /// Opts into tighter line-height sizing for dense strips.
    #[must_use]
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
    #[must_use]
    pub fn w(mut self, w: impl Into<Len>) -> Self {
        self.w = w.into();
        self
    }
    #[must_use]
    pub fn on(&self) -> bool {
        self.on
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

/// Shared calm neutral high-contrast selected surface (Spectrum 2 attention hierarchy).
/// Steps away from `Tone::Raised` toward `Tone::Ink` so selection reads crisply on both dark and
/// light themes without competing with `Tone::Accent`.
fn neutral_selected_surface(t: &Tokens, surf: &mut plane::Surface, hover: f32) -> Color {
    let base = t.tone(Tone::Raised).mix(t.tone(Tone::Ink), 0.14);
    let fill = base.mix(t.tone(Tone::Ink), hover * 0.06);
    surf.fill = Some(fill);
    surf.ramp = None;
    surf.edge = None;
    let ink = plane::readable(t.tone(Tone::Ink), &[fill], plane::AA_TEXT);
    surf.ink = ink;
    ink
}

impl IntoEl for Toggle<'_> {
    fn into_el(self) -> El {
        let (t, s) = (self.t, self.style);
        let filled = self.on && s.on_fill.is_some();
        let is_lamp = s.on_fill.is_none();
        let state = State::interactive(self.hover > 0.0, false, self.focus, filled);
        let mut surf = plane::surface_toned(
            t,
            Role::Control,
            Role::Group,
            Emphasis::Tonal,
            state,
            self.hover,
            0.0,
            filled.then_some(s.on_fill).flatten(),
        );
        if filled && s.on_fill == Some(Tone::Raised) {
            neutral_selected_surface(t, &mut surf, self.hover);
        }
        if !filled && s.off_fill != Tone::Field {
            surf.fill = Some(t.tone(s.off_fill).mix(surf.ink, self.hover * 0.08));
        }
        if !filled && s.outline != Tone::Hairline {
            surf.edge = Some((t.tone(s.outline), t.stroke.hairline));
        }
        let lamp_ink = t.tone(s.on_ink);
        if self.on && is_lamp {
            let base = surf.fill.unwrap_or_else(|| t.tone(s.off_fill));
            surf.fill = Some(base.mix(lamp_ink, 0.14));
        }
        let ink_c = if self.on && is_lamp {
            lamp_ink
        } else if !self.on && self.hover > 0.0 {
            t.tone(s.off_ink).mix(surf.ink, self.hover * 0.35)
        } else if !self.on {
            t.tone(s.off_ink)
        } else {
            surf.ink
        };
        let pip_stroke = if self.on { lamp_ink } else { ink_c };
        let (h_px, pad_x, ty, dot_px) = if self.compact {
            (t.size.line, t.space.xs, Type::Micro, t.size.dot)
        } else {
            (t.size.control, t.space.s, Type::Label, t.size.dot)
        };
        let build = move |label: Option<String>, name: std::borrow::Cow<'static, str>| {
            let shown = label.unwrap_or_else(|| name.clone().into_owned());
            let mut items = Vec::with_capacity(2);
            if is_lamp {
                // Status pip sized from tokens: hollow hairline ring OFF, filled ON.
                let pip = block(dot_px, dot_px).pill().fixed();
                let pip = if self.on {
                    pip.fill(lamp_ink)
                } else {
                    pip.stroke(pip_stroke, t.stroke.hairline)
                };
                items.push(pip);
            }
            items.push(ink_text(t, shown, ty, Face::Body, ink_c));
            plane::apply(
                row(items)
                    .gap(t.space.xs)
                    .center()
                    .w(self.w)
                    .h(h_px)
                    .pad((pad_x, 0.0)),
                &surf,
            )
            .control(A11y::new(name, "switch").value(if self.on { "on" } else { "off" }))
            .id(self.id)
        };
        if self.a11y {
            return build(self.label, self.name);
        }
        let label_str: &str = self.label.as_deref().unwrap_or(&self.name);
        let slot = CanvasKey::new(0x4d54_6f67).of(&self.id).finish();
        let key = plane::key(len_key(CanvasKey::new(0x4d54_6f67), self.w), &surf)
            .u64(slot)
            .bool(self.on)
            .bool(is_lamp)
            .bool(self.compact)
            .f32(dot_px)
            .color(pip_stroke)
            .f32(t.stroke.hairline)
            .str(&self.name)
            .str(label_str)
            .color(ink_c)
            .f32(t.text.get(ty))
            .font(t.fonts.get(Face::Body))
            .f32(h_px)
            .f32(pad_x)
            .f32(t.space.xs);
        let (memo, label, name) = (self.memo, self.label, self.name);
        memo.memo(slot, key.finish(), move || build(label, name))
    }
}

/// One of a few choices, in a pill; `.tabs()` draws it as a tab strip.
#[derive(Debug, Clone)]
pub struct Segmented<'t, 'a> {
    t: &'t Tokens,
    memo: MemoToken,
    a11y: bool,
    base_id: Id,
    cell_ids: Option<Vec<Id>>,
    options: &'a [&'a str],
    selected: usize,
    hovers: Vec<f32>,
    focused: Option<usize>,
    changed: bool,
    idle: (Tone, Tone),
    tabs: bool,
    neutral: bool,
    fill: bool,
    marks: Vec<bool>,
}

/// Cell `i` has the id `"{id}:{i}"`. A click or an arrow key on a focused cell selects.
pub fn segmented<'t, 'a>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    id: &str,
    selected: &mut usize,
    options: &'a [&'a str],
) -> Segmented<'t, 'a> {
    segmented_inner(ui, t, id, selected, options, None)
}

/// Like [`segmented`], using explicit per-cell IDs (falling back to `"{id}:{i}"` when shorter).
pub fn segmented_with_ids<'t, 'a>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    id: &str,
    selected: &mut usize,
    options: &'a [&'a str],
    cell_ids: Vec<Id>,
) -> Segmented<'t, 'a> {
    segmented_inner(ui, t, id, selected, options, Some(cell_ids))
}

fn segmented_inner<'t, 'a>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    id: &str,
    selected: &mut usize,
    options: &'a [&'a str],
    cell_ids: Option<Vec<Id>>,
) -> Segmented<'t, 'a> {
    let base_id = Id::of(id);
    let before = *selected;
    let mut any_focused = false;
    let mut focused = None;
    let mut hovers = Vec::with_capacity(options.len());
    for i in 0..options.len() {
        let cid = cell_ids
            .as_ref()
            .and_then(|ids| ids.get(i).copied())
            .unwrap_or_else(|| part_id(base_id, i));
        if activated(ui, cid) {
            *selected = i;
        }
        if !any_focused && ui.focused(cid) {
            any_focused = true;
        }
        if focused.is_none() && ui.focus_visible(cid) {
            focused = Some(i);
        }
        hovers.push(morf_kit::hover(ui, t, cid));
    }
    if any_focused {
        let last = options.len().saturating_sub(1);
        for k in ui.keys() {
            match k.key {
                Key::Left | Key::Up => *selected = selected.saturating_sub(1).min(last),
                Key::Right | Key::Down => *selected = selected.saturating_add(1).min(last),
                _ => {}
            }
        }
    }
    Segmented {
        t,
        memo: ui.memo_token(),
        a11y: ui.accessibility(),
        base_id,
        cell_ids,
        options,
        selected: *selected,
        hovers,
        focused,
        changed: *selected != before,
        idle: (Tone::Field, Tone::Dim),
        tabs: false,
        neutral: true,
        fill: false,
        marks: Vec::new(),
    }
}

impl Segmented<'_, '_> {
    /// The unlit cells' (fill, ink).
    #[must_use]
    pub fn idle(mut self, fill: Tone, ink: Tone) -> Self {
        self.idle = (fill, ink);
        self
    }
    #[must_use]
    pub fn tabs(mut self) -> Self {
        self.tabs = true;
        self
    }
    /// Uses a calm neutral high-contrast selected surface (or ink underline for tabs) instead of
    /// `Tone::Accent`, per Spectrum 2 attention hierarchy.
    #[must_use]
    pub fn neutral(mut self) -> Self {
        self.neutral = true;
        self
    }
    /// Opts into `Tone::Accent` selection highlight for live signals or primary choices.
    #[must_use]
    pub fn accent(mut self) -> Self {
        self.neutral = false;
        self
    }
    /// The strip spans its parent's width and the cells share it equally.
    #[must_use]
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    /// Puts a dot in every cell whose entry is `true`: a page with edits, a slot in use.
    #[must_use]
    pub fn marks(mut self, marks: Vec<bool>) -> Self {
        self.marks = marks;
        self
    }
    #[must_use]
    pub fn changed(&self) -> bool {
        self.changed
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

struct SegResolved {
    strip: plane::Surface,
    cells: Vec<(plane::Surface, Color)>,
}

fn resolve_segmented(seg: &Segmented<'_, '_>) -> SegResolved {
    let t = seg.t;
    let mut strip = plane::surface(
        t,
        Role::Group,
        Role::Canvas,
        Emphasis::Tonal,
        State::NONE,
        0.0,
        0.0,
    );
    strip.fill = Some(t.tone(seg.idle.0));
    let cell_r = if seg.tabs {
        0.0
    } else {
        plane::concentric(strip.radius, t.space.xxs)
    };
    let cells = seg
        .options
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let (lit, hover, focused) = (i == seg.selected, seg.hovers[i], seg.focused == Some(i));
            let state = State::interactive(hover > 0.0, false, focused, lit && !seg.tabs);
            let emphasis = if seg.tabs {
                Emphasis::Quiet
            } else {
                Emphasis::Tonal
            };
            let mut surf =
                plane::surface(t, Role::Control, Role::Group, emphasis, state, hover, 0.0);
            surf.radius = cell_r;
            // Tightly packed / strip-bounded cells use Ring::Inset so focus never clips or bleeds.
            if let Some((rc, rw, _)) = surf.ring {
                surf.ring = Some((rc, rw, Ring::Inset));
            }
            let ink = if seg.tabs {
                if lit {
                    t.tone(Tone::Ink)
                } else {
                    t.tone(seg.idle.1).mix(surf.ink, hover)
                }
            } else if lit && seg.neutral {
                neutral_selected_surface(t, &mut surf, hover)
            } else if lit {
                surf.ink
            } else {
                surf.fill = Some(t.tone(seg.idle.0).mix(t.tone(Tone::Raised), hover));
                surf.edge = None;
                t.tone(seg.idle.1).mix(surf.ink, hover)
            };
            (surf, ink)
        })
        .collect();
    SegResolved { strip, cells }
}

fn build_segmented(seg: Segmented<'_, '_>, res: SegResolved) -> El {
    let t = seg.t;
    let indicator = t.tone(if seg.neutral { Tone::Ink } else { Tone::Accent });
    let cells =
        seg.options
            .iter()
            .copied()
            .zip(res.cells)
            .enumerate()
            .map(|(i, (s, (mut surf, ink)))| {
                let lit = i == seg.selected;
                let marked = seg.marks.get(i) == Some(&true);
                let face = || {
                    let mut parts = vec![ink_text(t, s, Type::Label, Face::Head, ink)];
                    if marked {
                        parts.push(block(t.space.xs, t.space.xs).pill().fill(ink).fixed());
                    }
                    row(parts).gap(t.space.xs)
                };
                let mut cell = if seg.tabs {
                    let line = if lit {
                        indicator
                    } else {
                        indicator.with_alpha(0.0)
                    };
                    let has_ring = surf.ring.is_some();
                    surf.ring = None;
                    let inner = plane::apply(
                        col([
                            face().center().pad((t.space.s, 0.0)).grow(1.0),
                            block(Len::Fit, t.stroke.regular).fill(line),
                        ])
                        .align(Align::Stretch)
                        .h(t.size.control),
                        &surf,
                    );
                    if has_ring {
                        let overlay = plane::apply_ring(
                            block(Len::Pct(100.0), Len::Pct(100.0)).pass_through(),
                            t,
                            Ring::Inset,
                        );
                        stack([inner.anchor_xy(Align::Stretch, Align::Stretch), overlay])
                            .h(t.size.control)
                    } else {
                        inner
                    }
                } else {
                    plane::apply(
                        face()
                            .align(Align::Center)
                            .justify(Justify::Center)
                            .pad((t.space.s, 0.0))
                            .align_self(Align::Stretch),
                        &surf,
                    )
                };
                if seg.fill {
                    cell = cell.grow(1.0).basis(0.0);
                }
                let cid = seg
                    .cell_ids
                    .as_ref()
                    .and_then(|ids| ids.get(i).copied())
                    .unwrap_or_else(|| part_id(seg.base_id, i));
                cell.control(
                    A11y::new(s, if seg.tabs { "tab" } else { "radio" }).value(if lit {
                        "selected"
                    } else {
                        ""
                    }),
                )
                .id(cid)
            });
    let strip = if seg.tabs {
        row(cells).gap(t.space.xs).align(Align::Stretch)
    } else {
        plane::apply(
            row(cells)
                .gap(t.space.xxs)
                .pad(t.space.xxs)
                .h(t.size.control)
                .align(Align::Stretch),
            &res.strip,
        )
    };
    let strip = if seg.fill { strip.w(Len::Fill) } else { strip };
    strip.id(seg.base_id)
}

impl IntoEl for Segmented<'_, '_> {
    fn into_el(self) -> El {
        let res = resolve_segmented(&self);
        if self.a11y {
            return build_segmented(self, res);
        }
        let t = self.t;
        let slot = CanvasKey::new(0x4d53_6567).of(&self.base_id).finish();
        let mut k = plane::key(CanvasKey::new(0x4d53_6567), &res.strip)
            .u64(slot)
            .u64(self.selected as u64)
            .bool(self.tabs)
            .bool(self.neutral)
            .bool(self.fill)
            .f32(t.text.label)
            .font(t.fonts.get(Face::Head))
            .f32(t.size.control)
            .f32(t.space.s)
            .f32(t.space.xxs)
            .f32(t.stroke.regular)
            .u64(self.options.len() as u64);
        if self.tabs {
            k = k
                .color(t.tone(if self.neutral {
                    Tone::Ink
                } else {
                    Tone::Accent
                }))
                .f32(t.space.xs);
        }
        for (&s, (surf, ink)) in self.options.iter().zip(&res.cells) {
            k = plane::key(k.str(s), surf).color(*ink);
        }
        for &marked in &self.marks {
            k = k.bool(marked);
        }
        if let Some(ids) = &self.cell_ids {
            k = k.u64(ids.len() as u64);
            for cid in ids {
                k = k.of(cid);
            }
        } else {
            k = k.u64(0);
        }
        self.memo
            .memo(slot, k.finish(), move || build_segmented(self, res))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::Input;
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn ghost_link_renders_accent_at_rest_and_highlights_on_hover() {
        let t = Tokens::default();
        let mut bench = Bench::new((240.0, 80.0));
        let ink = std::cell::Cell::new(Color::TRANSPARENT);
        let mut build = |ui: &mut morf::Ui| {
            let b = button(ui, &t, "link", "Website")
                .label("Website")
                .variant(Variant::Ghost)
                .tone(Tone::Accent)
                .inline()
                .role("link");
            ink.set(b.ink());
            b.el()
        };
        bench.frame(Input::default(), &mut build);
        assert_eq!(
            ink.get(),
            t.tone(Tone::Accent),
            "link must use Accent at rest"
        );
        let pos = centre(bench.rect("link"));
        for _ in 0..8 {
            bench.hover(pos, &mut build);
        }
        assert_ne!(
            ink.get(),
            t.tone(Tone::Accent),
            "link ink must shift on hover"
        );
        assert_eq!(bench.ui.cursor(), Cursor::Pointer);
    }

    #[test]
    fn ghost_link_hugs_text_width_inside_stretch_and_wrap_containers() {
        let t = Tokens::default();
        let mut bench = Bench::new((360.0, 140.0));
        bench.frame(Input::default(), &mut |ui| {
            let mk = |ui: &mut morf::Ui, id: &str, text: &str| {
                button(ui, &t, id, text)
                    .label(text)
                    .variant(Variant::Ghost)
                    .tone(Tone::Accent)
                    .inline()
                    .role("link")
                    .el()
            };
            let brand = col([mk(ui, "brand", "Matari Audio")]).align(Align::Start);
            let links = row([
                mk(ui, "l0", "Website"),
                mk(ui, "l1", "Support"),
                mk(ui, "l2", "Discord"),
            ])
            .gap(t.space.s)
            .wrap();
            col([brand, links])
                .gap(t.space.s)
                .w(300.0)
                .align(Align::Stretch)
        });
        let brand = bench.rect("brand");
        let l0 = bench.rect("l0");
        let l1 = bench.rect("l1");
        let l2 = bench.rect("l2");
        assert!(
            brand.w > 0.0 && brand.w < 120.0,
            "brand link stretched: {brand:?}"
        );
        for (name, r) in [("l0", l0), ("l1", l1), ("l2", l2)] {
            assert!(r.w > 0.0 && r.w < 120.0, "{name} link stretched: {r:?}");
        }
        assert!(
            (l0.y - l2.y).abs() < 2.0,
            "wrapped row links must share one horizontal line: l0={l0:?} l1={l1:?} l2={l2:?}"
        );
    }
}
