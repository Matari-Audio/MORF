//! Ready-made Spectrum 2 studio buttons and Swiss asymmetric module headers.
//!
//! Every button renders flat and borderless at rest, steps to a subtle tonal wash on hover/press,
//! and communicates active state through ink (`Tone::Accent`) rather than muddy box backplates.

use morf::prelude::{A11y, Align, Color, El, Id, Justify, Ui, row, spacer};
use morf::raw::{CanvasKey, canvas_keyed};
use morf_kit::paint::{fill_at, outline};
use morf_kit::plane::{self, Emphasis, Role, State};
use morf_kit::{Tokens, Tone, Value, activated, flip};
use morf_kit_data::{S2Icon, s2_icon_font};

use crate::audio_glyph::{AudioGlyph, audio_glyph};
use crate::button::{Variant, button};
use crate::info_strip::{ParamHintFlags, report_hover_str};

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
        .control(A11y::new(tip.clone(), "button"))
        .tip(tip)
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

/// Flat `Variant::Soft` / `Tone::Ink` switch toggle bound to `v` rendering a procedural
/// [`AudioGlyph`].
///
/// Toggles via atomic [`morf_kit::commit`] (through [`morf_kit::flip`]), sets ARIA role
/// `"switch"`, and automatically reports hover state to [`crate::info_strip`] without hardcoding
/// a `.tip(...)` popup (callers without an info strip may chain `.tip(...)` on the returned `El`).
#[must_use]
pub fn glyph_toggle(
    ui: &mut Ui,
    t: &Tokens,
    mut v: &mut (impl Value + ?Sized),
    glyph: AudioGlyph,
) -> El {
    let id = v.hit_id();
    let on = flip(ui, &mut v);
    let label = v.label();
    let desc = v.description();
    let btn = button(ui, t, id, label.as_ref())
        .variant(Variant::Soft)
        .tone(Tone::Ink)
        .role("switch")
        .picture(t.size.control, |t, _| audio_glyph(t, glyph, on));
    report_hover_str(
        ui,
        id,
        label.as_ref(),
        desc.as_ref(),
        ParamHintFlags::MENU,
        |buf| buf.push_str(&v.text()),
        None,
    );
    btn.el()
}

/// Single-button Stereo / Mono monitoring toggle (`role("switch")`) bound to a boolean `mono`
/// [`Value`].
///
/// Renders dim [`AudioGlyph::Stereo`] when stereo (`norm < 0.5`) and lit [`AudioGlyph::Mono`]
/// when mono (`norm >= 0.5`), toggles atomically via [`morf_kit::flip`], and reports `"Stereo"` /
/// `"Mono"` to [`crate::info_strip`] with zero hardcoded `.tip(...)`.
#[must_use]
pub fn stereo_mono_toggle(ui: &mut Ui, t: &Tokens, mut v: &mut (impl Value + ?Sized)) -> El {
    let id = v.hit_id();
    let mono = flip(ui, &mut v);
    let glyph = if mono {
        AudioGlyph::Mono
    } else {
        AudioGlyph::Stereo
    };
    let label = v.label();
    let desc = v.description();
    let accessible = if label.is_empty() {
        if mono { "Mono" } else { "Stereo" }
    } else {
        label.as_ref()
    };
    let btn = button(ui, t, id, accessible)
        .variant(Variant::Soft)
        .tone(Tone::Ink)
        .role("switch")
        .picture(t.size.control, |t, _| audio_glyph(t, glyph, mono));
    report_hover_str(
        ui,
        id,
        if label.is_empty() {
            "Output Mode"
        } else {
            label.as_ref()
        },
        desc.as_ref(),
        ParamHintFlags::MENU,
        |buf| buf.push_str(if mono { "Mono" } else { "Stereo" }),
        None,
    );
    btn.el()
}

/// Compact adjacent `[Stereo | Mono]` icon buttons using [`AudioGlyph::Stereo`] and
/// [`AudioGlyph::Mono`] (`Variant::Soft`, `Tone::Ink`). Returns `Some(false)` when stereo is
/// clicked and `Some(true)` when mono is clicked.
pub fn mono_stereo_pair(
    ui: &mut Ui,
    t: &Tokens,
    stereo_id: Id,
    mono_id: Id,
    mono: bool,
) -> (El, Option<bool>) {
    let stereo_btn = button(ui, t, stereo_id, "Stereo")
        .variant(Variant::Soft)
        .tone(Tone::Ink)
        .picture(t.size.control, |t, _| {
            audio_glyph(t, AudioGlyph::Stereo, !mono)
        });
    let stereo_clicked = stereo_btn.clicked();
    let stereo_el = stereo_btn.el().tip("Listen in stereo");

    let mono_btn = button(ui, t, mono_id, "Mono")
        .variant(Variant::Soft)
        .tone(Tone::Ink)
        .picture(t.size.control, |t, _| {
            audio_glyph(t, AudioGlyph::Mono, mono)
        });
    let mono_clicked = mono_btn.clicked();
    let mono_el = mono_btn.el().tip("Listen in mono");

    let picked = if stereo_clicked {
        Some(false)
    } else if mono_clicked {
        Some(true)
    } else {
        None
    };
    let el = row([stereo_el, mono_el])
        .gap(t.space.hair)
        .align(Align::Center);
    (el, picked)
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

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::Input;
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn mono_stereo_pair_emits_click_transitions() {
        let t = Tokens::studio();
        let mut bench = Bench::new((160.0, 64.0));
        let mut mono = false;
        let mut last = None;

        let step = |ui: &mut Ui, mono: &mut bool, out: &mut Option<bool>| {
            let (el, picked) = mono_stereo_pair(ui, &t, Id::of("st"), Id::of("mn"), *mono);
            *out = picked;
            if let Some(next) = picked {
                *mono = next;
            }
            el
        };

        bench.frame(Input::default(), &mut |ui| step(ui, &mut mono, &mut last));
        assert_eq!(last, None);
        assert!(!mono);

        let mono_pos = centre(bench.rect("mn"));
        bench.click(mono_pos, &mut |ui| step(ui, &mut mono, &mut last));
        assert_eq!(last, Some(true));
        assert!(mono);

        let stereo_pos = centre(bench.rect("st"));
        bench.click(stereo_pos, &mut |ui| step(ui, &mut mono, &mut last));
        assert_eq!(last, Some(false));
        assert!(!mono);
    }
}
