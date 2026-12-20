//! Pressable controls: buttons in four variants, icon buttons, stepped choosers, toggles and
//! segmented choices (and their tab form).

use morf::prelude::{
    A11y, Align, CanvasKey, Color, El, IntoEl, Justify, Key, Len, MemoToken, block, col, row, stack,
};
use morf_kit::paint::box_fade;
use morf_kit::{Face, Family, Tokens, Tone, Type, Value, activated, cycle, flip, glyph, ink_text};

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
    content: Option<El>,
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
        content: None,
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
    /// Arbitrary kit-built content in place of the label.
    #[must_use]
    pub fn content(mut self, el: El) -> Self {
        self.content = Some(el);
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
    /// The ink this frame: the variant's ink, eased toward the tone under a ghost's pointer.
    #[must_use]
    pub fn ink(&self) -> Color {
        let t = self.t;
        match self.variant {
            Variant::Solid => {
                if t.chrome.gradient_accent {
                    t.tone(Tone::Ink)
                } else {
                    t.tone(Tone::OnAccent)
                }
            }
            Variant::Soft => match t.family() {
                Family::Studio | Family::Graphite => t.tone(Tone::Ink),
                Family::Obsidian => t.tone(self.tone),
            },
            Variant::Outline => match t.family() {
                Family::Graphite => t.tone(Tone::Ink),
                Family::Studio | Family::Obsidian => t.tone(self.tone),
            },
            Variant::Ghost => t.tone(Tone::Dim).mix(t.tone(self.tone), self.hover),
            Variant::DualGradient(_, _) => t.tone(Tone::Ink),
        }
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

fn build_button(b: Button<'_>) -> El {
    let (t, ink) = (b.t, b.ink());
    let side = if b.inline {
        t.size.line
    } else {
        t.size.control
    };
    let mut parts = Vec::new();
    if let Some(ch) = b.icon {
        parts.push(glyph(t, ch, ink, side));
    }
    if let Some(s) = b.text {
        let mut txt = ink_text(t, s, b.ty, b.face, ink);
        if matches!(b.variant, Variant::DualGradient(_, _)) {
            txt = txt.axes(&[("wght", 600.0)]);
        }
        parts.push(txt);
    }
    let icon_only = parts.len() == 1 && b.icon.is_some() && b.content.is_none();
    if let Some(c) = b.content {
        parts.push(c);
    }
    let tone = t.tone(b.tone);
    let bc = t.chrome.button;
    let mut el = row(parts)
        .gap(t.space.xs)
        .align(Align::Center)
        .justify(Justify::Center)
        .radius(bc.radius);
    let well = t.tone(Tone::Well);
    let press = b.press;
    let sink = |c: Color| {
        if press > 0.0 {
            c.mix(well, 0.18 * press)
        } else {
            c
        }
    };
    el = match b.variant {
        Variant::Solid => {
            if t.chrome.gradient_accent {
                let tail = sink(tone.mix(well, 0.60));
                let head = sink(tone.mix(t.tone(Tone::Ink), b.hover * 0.18));
                let rim = (0.85 + 0.10 * press).min(1.0);
                el.fill(box_fade(90.0, tail, head))
                    .stroke(tone.with_alpha(rim), t.stroke.hairline)
            } else {
                let e = el.fill(sink(tone.mix(t.tone(Tone::Ink), b.hover * 0.15)));
                if t.family() == Family::Graphite {
                    e.stroke(tone, t.stroke.hairline)
                } else {
                    e
                }
            }
        }
        Variant::Soft => match t.family() {
            Family::Studio => el.fill(sink(
                t.tone(Tone::Field)
                    .mix(t.tone(Tone::Raised), b.hover * 0.45),
            )),
            Family::Graphite => {
                let bd = if press > 0.0 {
                    t.tone(Tone::Hairline).mix(t.tone(Tone::Ink), 0.12 * press)
                } else {
                    t.tone(Tone::Hairline)
                };
                el.fill(sink(
                    t.tone(Tone::Raised)
                        .mix(t.tone(Tone::Field), b.hover * 0.35),
                ))
                .stroke(bd, t.stroke.hairline)
            }
            Family::Obsidian => {
                let tail = sink(well.mix(tone, 0.10));
                let head = sink(well.mix(tone, (0.30 + 0.14 * b.hover - 0.04 * press).max(0.10)));
                el.fill(box_fade(90.0, tail, head)).stroke(
                    tone.with_alpha((0.45 + 0.12 * press).min(1.0)),
                    t.stroke.hairline,
                )
            }
        },
        Variant::Outline => {
            let base = if t.family() == Family::Graphite {
                sink(t.tone(Tone::Surface).mix(t.tone(Tone::Raised), b.hover))
            } else if t.chrome.gradient_accent {
                sink(well.mix(tone, 0.10 * b.hover))
            } else {
                tone.with_alpha((0.10 * b.hover - 0.03 * press).max(0.0))
            };
            let rim = (0.85 + 0.10 * press).min(1.0);
            el.stroke(tone.with_alpha(rim), t.stroke.hairline)
                .fill(base)
        }
        Variant::Ghost => {
            if press > 0.0 {
                let a = (0.036 * b.hover - 0.014 * press).max(0.014 * press);
                el.fill(tone.with_alpha(a))
            } else if b.hover > 0.0 {
                el.fill(tone.with_alpha(0.036 * b.hover))
            } else {
                el
            }
        }
        Variant::DualGradient(start, end) => {
            let sink_dual = |c: Color| {
                if press > 0.0 {
                    c.mix(well, 0.16 * press)
                } else {
                    c
                }
            };
            let (c_start, c_end) = (sink_dual(t.tone(start)), sink_dual(t.tone(end)));
            let a = (0.22 + 0.12 * b.hover - 0.05 * press).clamp(0.0, 1.0);
            let rim_a = (0.20 + 0.14 * b.hover + 0.08 * press).clamp(0.0, 1.0);
            let rim = c_start.mix(c_end, 0.5).mix(t.tone(Tone::Ink), 0.35);
            el.fill(box_fade(90.0, c_start.with_alpha(a), c_end.with_alpha(a)))
                .stroke(rim.with_alpha(rim_a), 1.0)
        }
    };
    if !b.inline && !icon_only {
        el = el.h(t.size.control).pad((t.space.s, 0.0));
    }
    if b.focus {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    }
    el.a11y(A11y::new(b.name, b.role)).focusable().id(b.id)
}

impl IntoEl for Button<'_> {
    fn into_el(self) -> El {
        if self.content.is_some() || self.a11y {
            return build_button(self);
        }
        let (t, ink) = (self.t, self.ink());
        let bc = t.chrome.button;
        let side = if self.inline {
            t.size.line
        } else {
            t.size.control
        };
        let icon_only = self.icon.is_some() && self.text.is_none();
        let tone = t.tone(self.tone);
        let slot = CanvasKey::new(0x4d42_746e).of(&self.id).finish();
        let mut k = CanvasKey::new(0x4d42_746e)
            .u64(slot)
            .u64(t.family() as u64)
            .bool(t.chrome.gradient_accent)
            .color(t.tone(Tone::Well))
            .color(t.tone(Tone::Field))
            .color(t.tone(Tone::Surface))
            .color(t.tone(Tone::Raised))
            .str(&self.name)
            .str(self.role)
            .color(ink)
            .f32(side)
            .bool(self.inline)
            .bool(icon_only)
            .color(tone)
            .f32(self.hover)
            .f32(self.press)
            .f32(t.space.xs)
            .f32(bc.radius)
            .bool(self.focus);
        k = match self.variant {
            Variant::Solid => k.u64(0).color(t.tone(Tone::Ink)).f32(t.stroke.hairline),
            Variant::Soft => k
                .u64(1)
                .color(t.tone(Tone::Hairline))
                .color(t.tone(Tone::Ink))
                .f32(t.stroke.hairline),
            Variant::Outline => k.u64(2).f32(t.stroke.hairline),
            Variant::Ghost => k.u64(3),
            Variant::DualGradient(start, end) => k
                .u64(4)
                .color(t.tone(start))
                .color(t.tone(end))
                .color(t.tone(Tone::Ink)),
        };
        if !self.inline && !icon_only {
            k = k.f32(t.size.control).f32(t.space.s);
        }
        if self.focus {
            k = k
                .color(t.tone(t.chrome.focus_ring))
                .f32(t.chrome.focus_width);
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
        self.memo.memo(slot, k.finish(), move || build_button(self))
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
        style: ToggleStyle::lamp(Tone::Accent),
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

impl IntoEl for Toggle<'_> {
    fn into_el(self) -> El {
        let (t, s) = (self.t, self.style);
        let filled = self.on && s.on_fill.is_some();
        let active_tone = s.on_fill.unwrap_or(s.on_ink);
        let fill = if filled {
            match t.family() {
                Family::Graphite => Tone::Raised,
                Family::Studio | Family::Obsidian => active_tone,
            }
        } else {
            s.off_fill
        };
        let ink = if self.on {
            if filled {
                match t.family() {
                    Family::Studio => Tone::OnAccent,
                    Family::Graphite | Family::Obsidian => Tone::Ink,
                }
            } else {
                s.on_ink
            }
        } else {
            s.off_ink
        };
        let outline = if self.on {
            if filled || t.chrome.gradient_accent {
                active_tone
            } else {
                s.outline
            }
        } else {
            s.outline
        };
        let tc = t.chrome.toggle;
        let base_fill_c = t.tone(fill);
        let fill_c = if self.hover == 0.0 {
            base_fill_c
        } else if filled {
            base_fill_c.mix(t.tone(Tone::Ink), self.hover * 0.15)
        } else {
            base_fill_c.mix(t.tone(tc.hover_fill), self.hover)
        };
        let ink_base = t.tone(ink);
        let ink_c = if !self.on && self.hover > 0.0 {
            ink_base.mix(t.tone(Tone::Ink), self.hover * 0.35)
        } else {
            ink_base
        };
        let outline_c = t.tone(outline);
        let focus_c = t.tone(t.chrome.focus_ring);
        let focus_w = t.chrome.focus_width;
        let build = move |label: Option<String>, name: std::borrow::Cow<'static, str>| {
            let shown = label.unwrap_or_else(|| name.clone().into_owned());
            let mut items = Vec::with_capacity(2);
            if t.family() == Family::Studio {
                let d = (t.size.dot * 1.15).max(6.0);
                let mut ring = block(d, d).pill().stroke(ink_c, t.stroke.hairline).fixed();
                if self.on && !filled {
                    ring = ring.fill(ink_c);
                }
                items.push(ring);
            }
            items.push(ink_text(t, shown, Type::Micro, Face::Body, ink_c));
            let bg: morf::prelude::Fill = if t.chrome.gradient_accent && self.on {
                let well = t.tone(Tone::Well);
                if filled {
                    box_fade(
                        90.0,
                        base_fill_c.mix(well, 0.56),
                        base_fill_c.mix(t.tone(Tone::Ink), self.hover * 0.18),
                    )
                } else {
                    box_fade(90.0, well, outline_c.with_alpha(0.22 + 0.10 * self.hover))
                }
            } else {
                fill_c.into()
            };
            let mut el = row(items)
                .gap(t.space.xs)
                .center()
                .w(self.w)
                .h(t.size.line)
                .pad((t.space.xs, 0.0))
                .radius(tc.radius)
                .fill(bg);
            if self.focus {
                el = el.stroke(focus_c, focus_w);
            } else if tc.border_width > 0.0 {
                let bw = if self.on && t.family() == Family::Graphite && filled {
                    t.stroke.hairline
                } else {
                    tc.border_width
                };
                el = el.stroke(outline_c, bw);
            }
            el.a11y(A11y::new(name, "switch").value(if self.on { "on" } else { "off" }))
                .focusable()
                .id(self.id)
        };
        if self.a11y {
            return build(self.label, self.name);
        }
        let label_str: &str = self.label.as_deref().unwrap_or(&self.name);
        let slot = CanvasKey::new(0x4d54_6f67).of(&self.id).finish();
        let mut key = len_key(CanvasKey::new(0x4d54_6f67), self.w)
            .u64(slot)
            .u64(t.family() as u64)
            .bool(self.on)
            .bool(filled)
            .bool(t.chrome.gradient_accent)
            .f32(self.hover)
            .bool(self.focus)
            .str(&self.name)
            .str(label_str)
            .color(base_fill_c)
            .color(fill_c)
            .color(ink_c)
            .color(outline_c)
            .color(t.tone(Tone::Well))
            .color(t.tone(Tone::Ink))
            .f32(t.text.micro)
            .font(t.fonts.get(Face::Body))
            .f32(t.size.line)
            .f32(t.size.dot)
            .f32(t.space.xs)
            .f32(tc.radius)
            .f32(tc.border_width);
        if self.focus {
            key = key.color(focus_c).f32(focus_w);
        }
        let (memo, label, name) = (self.memo, self.label, self.name);
        memo.memo(slot, key.finish(), move || build(label, name))
    }
}

/// One of a few choices, in a pill; `.tabs()` draws it as a tab strip.
#[derive(Debug, Clone)]
pub struct Segmented<'t> {
    t: &'t Tokens,
    memo: MemoToken,
    a11y: bool,
    id: String,
    options: Vec<String>,
    selected: usize,
    hovers: Vec<f32>,
    focused: Option<usize>,
    changed: bool,
    idle: (Tone, Tone),
    tabs: bool,
    fill: bool,
}

/// Cell `i` has the id `"{id}:{i}"`. A click or an arrow key on a focused cell selects.
pub fn segmented<'t>(
    ui: &mut morf::Ui,
    t: &'t Tokens,
    id: &str,
    selected: &mut usize,
    options: &[&str],
) -> Segmented<'t> {
    let cell = |i: usize| format!("{id}:{i}");
    let before = *selected;
    for i in 0..options.len() {
        if activated(ui, cell(i)) {
            *selected = i;
        }
    }
    if !options.is_empty() && (0..options.len()).any(|i| ui.focused(cell(i))) {
        for k in ui.keys() {
            match k.key {
                Key::Left | Key::Up => *selected = selected.saturating_sub(1),
                Key::Right | Key::Down => *selected = (*selected + 1).min(options.len() - 1),
                _ => {}
            }
        }
    }
    let hovers = (0..options.len())
        .map(|i| morf_kit::hover(ui, t, cell(i)))
        .collect();
    let focused = (0..options.len()).find(|&i| ui.focus_visible(cell(i)));
    Segmented {
        t,
        memo: ui.memo_token(),
        a11y: ui.accessibility(),
        id: id.to_owned(),
        options: options.iter().map(|s| (*s).to_owned()).collect(),
        selected: *selected,
        hovers,
        focused,
        changed: *selected != before,
        idle: (Tone::Field, Tone::Dim),
        tabs: false,
        fill: false,
    }
}

impl Segmented<'_> {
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
    /// The strip spans its parent's width and the cells share it equally.
    #[must_use]
    pub fn fill(mut self) -> Self {
        self.fill = true;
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

fn build_segmented(seg: Segmented<'_>) -> El {
    let t = seg.t;
    let bc = t.chrome.button;
    let fc = t.chrome.field;
    let strip_radius = if t.family() == Family::Studio {
        bc.radius
    } else {
        fc.radius
    };
    let flat_tabs = t.family() == Family::Graphite && seg.tabs;
    let cells = seg.options.into_iter().enumerate().map(|(i, s)| {
        let (lit, hover, focused) = (i == seg.selected, seg.hovers[i], seg.focused == Some(i));
        let ink = if lit {
            if flat_tabs {
                t.tone(Tone::Ink)
            } else if seg.tabs {
                t.tone(Tone::Accent)
            } else {
                match t.family() {
                    Family::Studio => t.tone(Tone::OnAccent),
                    Family::Graphite | Family::Obsidian => t.tone(Tone::Ink),
                }
            }
        } else {
            t.tone(seg.idle.1).mix(t.tone(Tone::Ink), hover)
        };
        let fill: morf::prelude::Fill = if lit {
            if seg.tabs {
                t.tone(seg.idle.0).into()
            } else if t.chrome.gradient_accent {
                let acc = t.tone(Tone::Accent);
                box_fade(90.0, acc.mix(t.tone(Tone::Well), 0.56), acc)
            } else if t.family() == Family::Graphite {
                t.tone(Tone::Raised).into()
            } else {
                t.tone(Tone::Accent).into()
            }
        } else {
            t.tone(seg.idle.0).mix(t.tone(Tone::Raised), hover).into()
        };
        let mut cell = if flat_tabs {
            let line = if lit {
                t.tone(Tone::Accent)
            } else {
                t.tone(Tone::Accent).with_alpha(0.0)
            };
            let tab_bg = t
                .tone(Tone::Ink)
                .with_alpha(if lit { 0.0 } else { hover * 0.06 });
            col([
                row([ink_text(t, s.clone(), Type::Caption, Face::Head, ink)])
                    .center()
                    .pad((t.space.s, t.space.xxs))
                    .grow(1.0),
                block(Len::Fit, t.stroke.regular).fill(line),
            ])
            .align(Align::Stretch)
            .radius(0.0)
            .fill(tab_bg)
        } else if t.family() == Family::Graphite && lit {
            col([
                row([ink_text(t, s.clone(), Type::Caption, Face::Head, ink)])
                    .center()
                    .pad((t.space.s, t.space.xxs))
                    .grow(1.0),
                block(Len::Fit, t.stroke.regular).fill(t.tone(Tone::Accent)),
            ])
            .align(Align::Stretch)
            .radius(0.0)
            .fill(fill)
        } else {
            let mut c = row([ink_text(t, s.clone(), Type::Caption, Face::Head, ink)])
                .center()
                .pad((t.space.s, t.space.xxs))
                .radius(bc.radius)
                .fill(fill);
            if lit && t.chrome.gradient_accent && !seg.tabs {
                c = c.stroke(t.tone(Tone::Accent).with_alpha(0.85), t.stroke.hairline);
            }
            c
        };
        let has_bottom_bar = flat_tabs || (t.family() == Family::Graphite && lit);
        if seg.tabs && lit && !flat_tabs {
            cell = cell.stroke(t.tone(Tone::Accent), t.stroke.hairline);
        }
        if focused {
            if has_bottom_bar {
                let ring = block(Len::Pct(100.0), Len::Pct(100.0))
                    .radius(0.0)
                    .stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width)
                    .pass_through();
                cell = stack([cell.anchor_xy(Align::Stretch, Align::Stretch), ring]);
            } else {
                cell = cell.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
            }
        }
        if seg.fill {
            cell = cell.grow(1.0).basis(0.0);
        }
        cell.a11y(
            A11y::new(s, if seg.tabs { "tab" } else { "radio" }).value(if lit {
                "selected"
            } else {
                ""
            }),
        )
        .focusable()
        .id(format!("{}:{i}", seg.id))
    });
    let strip = if flat_tabs {
        row(cells).gap(t.space.xs).align(Align::Stretch).radius(0.0)
    } else {
        let mut s = row(cells)
            .gap(t.space.xxs)
            .pad(t.space.xxs)
            .align(Align::Stretch)
            .radius(strip_radius)
            .fill(t.tone(seg.idle.0));
        if let Some(bd) = fc.border
            && fc.border_width > 0.0
        {
            s = s.stroke(t.tone(bd), fc.border_width);
        }
        s
    };
    let strip = if seg.fill { strip.w(Len::Fill) } else { strip };
    strip.id(seg.id)
}

impl IntoEl for Segmented<'_> {
    fn into_el(self) -> El {
        if self.a11y {
            return build_segmented(self);
        }
        let t = self.t;
        let (bc, fc) = (t.chrome.button, t.chrome.field);
        let slot = CanvasKey::new(0x4d53_6567).str(&self.id).finish();
        let mut k = CanvasKey::new(0x4d53_6567)
            .str(&self.id)
            .u64(t.family() as u64)
            .bool(t.chrome.gradient_accent)
            .color(t.tone(Tone::Well))
            .u64(self.selected as u64)
            .bool(self.tabs)
            .bool(self.fill)
            .color(t.tone(self.idle.0))
            .color(t.tone(self.idle.1))
            .color(t.tone(Tone::Accent))
            .color(t.tone(Tone::Raised))
            .color(t.tone(Tone::Ink))
            .opt_color(fc.border.map(|b| t.tone(b)))
            .f32(fc.border_width)
            .f32(t.text.caption)
            .font(t.fonts.get(Face::Head))
            .f32(t.space.s)
            .f32(t.space.xxs)
            .f32(bc.radius)
            .f32(fc.radius)
            .u64(self.options.len() as u64);
        if self.tabs {
            k = k
                .f32(t.stroke.hairline)
                .f32(t.stroke.regular)
                .f32(t.space.xs);
        } else {
            k = k.color(t.tone(Tone::OnAccent)).f32(t.stroke.regular);
        }
        for s in &self.options {
            k = k.str(s);
        }
        k = k.u64(self.hovers.len() as u64);
        for &h in &self.hovers {
            k = k.f32(h);
        }
        k = match self.focused {
            Some(i) => k
                .u64(1 + i as u64)
                .color(t.tone(t.chrome.focus_ring))
                .f32(t.chrome.focus_width),
            None => k.u64(0),
        };
        self.memo
            .memo(slot, k.finish(), move || build_segmented(self))
    }
}
