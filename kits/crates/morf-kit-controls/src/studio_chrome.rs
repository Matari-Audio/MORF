//! Ready-made Spectrum 2 studio buttons and Swiss asymmetric module headers.
//!
//! Every button renders flat and borderless at rest, steps to a subtle tonal wash on hover/press,
//! and communicates active state through ink (`Tone::Accent`) rather than muddy box backplates.

use morf::prelude::{A11y, Align, Color, El, Id, Justify, Ui, row, spacer};
use morf::raw::{CanvasKey, canvas_keyed};
use morf_kit::paint::{fill_at, outline};
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{Tokens, Tone, activated};
use morf_kit_data::{S2Icon, s2_icon_font};

use crate::audio_glyph::{AudioGlyph, audio_glyph};

/// Renders an official Apache-2.0 Adobe Spectrum 2 glyph from [`s2_icon_font()`], optically
/// centered inside a `size × size` square in `color`.
#[must_use]
pub fn s2_glyph(t: &Tokens, icon: S2Icon, color: Color, size: f32) -> El {
    let _ = t;
    let font = s2_icon_font();
    let ch = icon.codepoint();
    let key = CanvasKey::new(0x7332_6963)
        .u64(u64::from(ch))
        .f32(size)
        .color(color)
        .font(font.face.is_some().then_some(&font))
        .finish();
    canvas_keyed(key, move |r| {
        let Some((path, b)) = outline(&font, &ch.to_string(), size) else {
            return vec![];
        };
        vec![fill_at(
            &path,
            r.x + (r.w - b.w) * 0.5 - b.x,
            r.y + (r.h - b.h) * 0.5 - b.y,
            color,
        )]
    })
    .size(size, size)
    .fixed()
}

fn chrome_btn_shell(
    ui: &mut Ui,
    t: &Tokens,
    id: Id,
    tip: String,
    active: bool,
    content: impl FnOnce(&Tokens, Color) -> El,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let hover = morf_kit::hover(ui, t, id);
    let press = morf_kit::press(ui, t, id);
    let focus = ui.focus_visible(id);
    let state = State::interactive(hover > 0.0, press > 0.0, focus, false);
    let mut surf = plane::surface(
        t,
        Role::Control,
        Role::Group,
        Emphasis::Quiet,
        state,
        hover,
        press,
    );
    let ink = if active {
        t.tone(Tone::Accent)
    } else {
        t.tone(Tone::Dim)
            .mix(t.tone(Tone::Ink), 0.20 + 0.80 * hover)
    };
    surf.ink = ink;
    let body = row([content(&t.in_box(t.size.control), ink)])
        .align(Align::Center)
        .justify(Justify::Center)
        .size(t.size.control, t.size.control)
        .fixed();
    let el = plane::apply(body, &surf)
        .a11y(A11y::new(tip.clone(), "button"))
        .tip(tip)
        .focusable()
        .id(id);
    (el, clicked)
}

/// Flat borderless Spectrum 2 icon action button (`control × control`).
pub fn s2_icon_btn(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    icon: S2Icon,
    tip: impl Into<String>,
) -> (El, bool) {
    let id = id.into();
    let tip = tip.into();
    chrome_btn_shell(ui, t, id, tip, false, |t, ink| {
        s2_glyph(t, icon, ink, t.size.icon)
    })
}

/// Flat borderless Spectrum 2 icon toggle button: dim ink at rest, crisp `Tone::Accent` ink when
/// `active`, with zero persistent colored box backplate.
pub fn s2_toggle_btn(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    icon: S2Icon,
    tip: impl Into<String>,
    active: bool,
) -> (El, bool) {
    let id = id.into();
    let tip = tip.into();
    chrome_btn_shell(ui, t, id, tip, active, |t, ink| {
        s2_glyph(t, icon, ink, t.size.icon)
    })
}

/// Ready-made DSP toggle button wrapping [`audio_glyph`] with unified sizing, hover/press wash,
/// focus ring, accessibility label, and tooltip.
pub fn audio_toggle_btn(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    glyph: AudioGlyph,
    tip: impl Into<String>,
    active: bool,
) -> (El, bool) {
    let id = id.into();
    let tip = tip.into();
    chrome_btn_shell(ui, t, id, tip, active, |t, _| audio_glyph(t, glyph, active))
}

/// Standard studio Settings icon toggle button (`S2Icon::Settings`).
pub fn settings_btn(ui: &mut Ui, t: &Tokens, id: impl Into<Id>, open: bool) -> (El, bool) {
    s2_toggle_btn(ui, t, id, S2Icon::Settings, "Settings", open)
}

/// Standard studio Close icon button (`S2Icon::Close`).
pub fn close_btn(ui: &mut Ui, t: &Tokens, id: impl Into<Id>) -> (El, bool) {
    s2_icon_btn(ui, t, id, S2Icon::Close, "Close")
}

/// Standard studio Refresh icon button (`S2Icon::Refresh`).
pub fn refresh_btn(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    tip: impl Into<String>,
) -> (El, bool) {
    s2_icon_btn(ui, t, id, S2Icon::Refresh, tip)
}

/// Standard studio Reset icon button (`S2Icon::RotateCcw`).
pub fn reset_btn(ui: &mut Ui, t: &Tokens, id: impl Into<Id>, tip: impl Into<String>) -> (El, bool) {
    s2_icon_btn(ui, t, id, S2Icon::RotateCcw, tip)
}

/// Standard studio module/bypass power toggle button (`Symbol::Power`).
pub fn power_toggle_btn(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    tip: impl Into<String>,
    active: bool,
) -> (El, bool) {
    let id = id.into();
    let tip = tip.into();
    chrome_btn_shell(ui, t, id, tip, active, |t, ink| {
        morf_kit::symbol(t, morf_kit::Symbol::Power, ink)
    })
}

/// Swiss asymmetric **`X | Title    | O`** module card header: compact left power control,
/// left-aligned title directly beside it (`t.space.xs` gap), flexible spacer, and right dial or
/// utility control on a single optical midline, with uniform `t.space.m` bottom breathing space.
#[must_use]
pub fn module_header(t: &Tokens, left_power: El, title: El, right_control: El) -> El {
    row([
        row([left_power, title])
            .gap(t.space.xs)
            .align(Align::Center),
        spacer(),
        right_control,
    ])
    .align(Align::Center)
    .pad((0.0, 0.0, t.space.m, 0.0))
}
