//! Unified interactive color swatch, clean `Label [■]` swatch row (no inline hex clutter),
//! and floating Spectrum 2 `Tone::Overlay` popup picker with live bidirectional Hex/OKLCH input.

use morf::Ui;
use morf::prelude::{A11y, Align, Color, Cursor, El, Key, block, col, row, spacer};
use morf_kit::plane::{self, Ring};
use morf_kit::{Face, RadiusRole, Tokens, Tone, Type, activated, container, ink_text};

use crate::color_parse::{ColorFormat, format_color, parse_color};
use crate::color_picker::color_picker_oklch;
use crate::{EntryOpts, entry};

const POPUP_MIN_WIDTH: f32 = 220.0;

#[derive(Debug, Default)]
struct ColorPickerPopupState {
    format: ColorFormat,
    text: String,
    last_rgba: [u8; 4],
    last_bits: [u32; 3],
    invalid: bool,
    was_open: bool,
}

#[derive(Debug, Default)]
struct ColorSwatchRowState {
    open: bool,
}

fn color_bits(c: Color) -> [u32; 3] {
    [c.0.l.to_bits(), c.0.c.to_bits(), c.0.h.to_bits()]
}

fn apply_parsed_color(dst: &mut Color, parsed: Color) {
    let alpha = if dst.0.a.is_finite() {
        dst.0.a.clamp(0.0, 1.0)
    } else {
        1.0
    };
    *dst = Color::oklcha(parsed.0.l, parsed.0.c, parsed.0.h, alpha);
}

fn format_tab(ui: &mut Ui, t: &Tokens, id: &str, label: &str, active: bool) -> (El, bool) {
    let clicked = activated(ui, id);
    let hovered = morf_kit::hover(ui, t, id);
    let focused = ui.focus_visible(id);
    let fill = if active {
        t.tone(Tone::Raised).mix(t.tone(Tone::Ink), 0.14)
    } else if hovered > 0.0 {
        t.tone(Tone::Ink).with_alpha(0.06 * hovered)
    } else {
        Color::oklcha(0.0, 0.0, 0.0, 0.0)
    };
    let ink = t.tone(if active { Tone::Ink } else { Tone::Dim });
    let mut el = row([ink_text(t, label, Type::Caption, Face::Body, ink).lines(1)])
        .center()
        .h(t.size.line + t.space.xs)
        .pad((t.space.s, 0.0))
        .radius(t.radius_for(RadiusRole::Control))
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(label, "tab").value(if active { "selected" } else { "unselected" }))
        .focusable()
        .id(id);
    if focused {
        el = plane::apply_ring(el, t, Ring::Inset);
    }
    (el, clicked)
}

/// Interactive color swatch button `[■]` with concentric control radius, subtle hairline border,
/// and accessible focus ring. Renders NO raw hex text. Returns `(element, clicked)`.
pub fn color_swatch(ui: &mut Ui, t: &Tokens, id: &str, color: Color, open: bool) -> (El, bool) {
    let clicked = activated(ui, id);
    let hovered = morf_kit::hover(ui, t, id);
    let focused = ui.focus_visible(id);
    let edge_color = if open || hovered > 0.0 {
        t.tone(Tone::Ink).with_alpha(0.45)
    } else {
        t.tone(Tone::Hairline)
    };
    let mut el = block(t.size.control, t.size.control)
        .radius(t.radius_for(RadiusRole::Control))
        .fill(color)
        .stroke(edge_color, t.stroke.hairline)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new("Color swatch", "button").value(if open {
            "expanded"
        } else {
            "collapsed"
        }))
        .focusable()
        .id(id);
    if focused {
        el = plane::apply_ring(el, t, Ring::Inset);
    }
    (el, clicked)
}

/// Floating Spectrum 2 `Tone::Overlay` color picker popup pinned to `anchor`:
/// - Interactive OKLCH lightness-chroma plane and constant-lightness hue strip
/// - Compact calm neutral `Hex | OKLCH` format toggle
/// - Live bidirectional text entry accepting BOTH Hex (`#43C5EF`, `43c5ef`, `#fff`) and OKLCH
///   (`oklch(0.77 0.14 220)`, `oklch(77% 0.14 220)`, `0.77 0.14 220`)
/// - Escape and outside-click dismissal with zero decorative chrome debt.
///
/// Returns `(popup_element, color_changed)`.
pub fn color_picker_popup(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    anchor: &str,
    open: &mut bool,
    color: &mut Color,
) -> (El, bool) {
    let popup_id = format!("{id}::popup");
    let picker_id = format!("{id}::picker");
    let input_id = format!("{id}::input");
    let hex_tab_id = format!("{id}::fmt::hex");
    let oklch_tab_id = format!("{id}::fmt::oklch");

    if !*open {
        let st = ui.local::<ColorPickerPopupState>(id);
        st.was_open = false;
        st.invalid = false;
        return (El::empty(), false);
    }

    let was_open = ui.local::<ColorPickerPopupState>(id).was_open;
    let escape = ui.keys().iter().any(|k| k.key == Key::Escape);
    let outside = was_open && ui.clicked_outside(&[anchor, &popup_id]);
    if escape || outside {
        *open = false;
        let st = ui.local::<ColorPickerPopupState>(id);
        st.was_open = false;
        st.invalid = false;
        return (El::empty(), false);
    }

    let cur_format = ui.local::<ColorPickerPopupState>(id).format;
    let mut format_switched = false;
    let (hex_btn, hex_clicked) = format_tab(
        ui,
        t,
        &hex_tab_id,
        ColorFormat::Hex.label(),
        cur_format == ColorFormat::Hex,
    );
    let (oklch_btn, oklch_clicked) = format_tab(
        ui,
        t,
        &oklch_tab_id,
        ColorFormat::Oklch.label(),
        cur_format == ColorFormat::Oklch,
    );
    if hex_clicked {
        let st = ui.local::<ColorPickerPopupState>(id);
        st.format = ColorFormat::Hex;
        format_switched = true;
    } else if oklch_clicked {
        let st = ui.local::<ColorPickerPopupState>(id);
        st.format = ColorFormat::Oklch;
        format_switched = true;
    }

    let cur_bits_before = color_bits(*color);
    let cur_rgba_before = color.to_srgb_rgba8();
    let input_focused_before = ui.focused(&input_id);
    {
        let st = ui.local::<ColorPickerPopupState>(id);
        let external_change =
            !st.was_open || st.last_bits != cur_bits_before || st.last_rgba != cur_rgba_before;
        if format_switched || (external_change && !input_focused_before) {
            st.text = format_color(*color, st.format);
            st.invalid = false;
        }
        st.was_open = true;
    }

    let (picker_el, picker_changed) = color_picker_oklch(ui, t, &picker_id, color);
    let mut changed = picker_changed;

    let mut text = {
        let st = ui.local::<ColorPickerPopupState>(id);
        if picker_changed {
            st.text = format_color(*color, st.format);
            st.invalid = false;
        }
        std::mem::take(&mut st.text)
    };

    let opts = EntryOpts {
        face: Face::Mono,
        ty: Type::Label,
        placeholder: "#RRGGBB or oklch(L C H)".to_owned(),
        ..EntryOpts::default()
    };
    let entry_resp = entry(ui, t, &input_id, &mut text, &opts);
    let input_focused = ui.focused(&input_id);

    let mut invalid = ui.local::<ColorPickerPopupState>(id).invalid;
    if entry_resp.changed || entry_resp.submitted {
        if let Some(parsed) = parse_color(&text) {
            apply_parsed_color(color, parsed);
            changed = true;
            invalid = false;
            if entry_resp.submitted {
                let fmt = ui.local::<ColorPickerPopupState>(id).format;
                text = format_color(*color, fmt);
            }
        } else if entry_resp.submitted {
            let fmt = ui.local::<ColorPickerPopupState>(id).format;
            text = format_color(*color, fmt);
            invalid = false;
        } else {
            invalid = !text.trim().is_empty();
        }
    } else if !input_focused && invalid {
        let fmt = ui.local::<ColorPickerPopupState>(id).format;
        text = format_color(*color, fmt);
        invalid = false;
    }

    {
        let st = ui.local::<ColorPickerPopupState>(id);
        st.text = text;
        st.invalid = invalid;
        st.last_bits = color_bits(*color);
        st.last_rgba = color.to_srgb_rgba8();
    }

    let header = row([
        row([hex_btn, oklch_btn])
            .gap(t.space.xs)
            .align(Align::Center),
        spacer(),
        block(t.size.line, t.size.line)
            .radius(t.radius_for(RadiusRole::Control))
            .fill(*color),
    ])
    .align(Align::Center)
    .gap(t.space.s);

    let input_row = row([entry_resp.el.grow(1.0)]).align(Align::Center);
    let mut sections = vec![header, picker_el, input_row];
    if invalid {
        sections.push(
            ink_text(
                t,
                "Invalid Hex or OKLCH",
                Type::Micro,
                Face::Body,
                t.tone(Tone::Danger),
            )
            .lines(1),
        );
    }

    let body = col(sections)
        .gap(t.space.s)
        .align(Align::Stretch)
        .min_w(POPUP_MIN_WIDTH);
    let popup = container::popover(t, [body]).id(popup_id).pin(anchor);
    (popup, changed)
}

/// Snug Gestalt-proximity settings row: `Label [■]` with zero raw `#RRGGBB` hex clutter.
/// Clicking the swatch toggles the unified floating [`color_picker_popup`] supporting both
/// interactive OKLCH picking and live bidirectional Hex/OKLCH text entry.
///
/// IDs:
/// - `{id}`: the row container
/// - `{id}::swatch`: the clickable color swatch button
/// - `{id}::popup`: the floating `Tone::Overlay` popup
/// - `{id}::fmt::hex` / `{id}::fmt::oklch`: format toggle tabs
/// - `{id}::picker` (`::lc`, `::hue`): interactive OKLCH plane and hue strip
/// - `{id}::input`: live Hex/OKLCH text entry field
pub fn color_swatch_row(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: impl Into<String>,
    color: &mut Color,
) -> (El, bool) {
    let swatch_id = format!("{id}::swatch");
    let mut open = ui.local::<ColorSwatchRowState>(id).open;
    let (swatch_el, swatch_clicked) = color_swatch(ui, t, &swatch_id, *color, open);
    if swatch_clicked {
        open = !open;
    }
    let (popup_el, changed) = color_picker_popup(ui, t, id, &swatch_id, &mut open, color);
    ui.local::<ColorSwatchRowState>(id).open = open;

    let mut row_el = container::field_row(t, label, swatch_el).id(id);
    if open {
        row_el.children.push(popup_el);
    }
    (row_el, changed)
}
