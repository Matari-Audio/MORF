#![forbid(unsafe_code)]
//! `morf-kit-presets`: composable, zero-branding preset header bar and preset browser built on
//! MORF 2 and [`morf_kit::Tokens`].

pub mod browser;
pub mod header;

pub use browser::{
    BrowserMode, PresetBrowserAction, PresetBrowserSpec, PresetBrowserUiState, PresetDetailModel,
    PresetFilter, PresetItem, PresetShelf, PresetSort, PresetSortOrder, PreviewState, RenameDraft,
    RenameError, RowMenuAction, collect_creators, collect_folders, collect_tags, filter_presets,
    preset_browser, preset_browser_with_detail, preset_detail_pane, query_presets,
};
pub use header::{PresetHeaderAction, PresetHeaderSpec, preset_header};

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, Key, Len, block, row};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, press};

pub(crate) fn escape_pressed(ui: &Ui) -> bool {
    ui.keys().iter().any(|k| k.key == Key::Escape)
}

pub(crate) fn vrule(t: &Tokens) -> El {
    block(t.stroke.hairline, Len::Fill)
        .fill(t.tone(Tone::Hairline))
        .fixed()
}

pub(crate) fn hrule(t: &Tokens) -> El {
    block(Len::Fill, t.stroke.hairline)
        .fill(t.tone(Tone::Hairline))
        .fixed()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ButtonStyle {
    Neutral,
    Primary,
    Danger,
    Ghost,
}

pub(crate) fn preset_button(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: &str,
    a11y_name: &str,
    style: ButtonStyle,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let bc = t.chrome.button;
    let (base_fill, hover_fill, ink) = match style {
        ButtonStyle::Primary => (
            t.tone(bc.active_fill),
            t.tone(bc.active_fill).mix(t.tone(Tone::Ink), 0.15),
            t.tone(bc.active_ink),
        ),
        ButtonStyle::Danger => (
            t.tone(Tone::Danger),
            t.tone(Tone::Danger).mix(t.tone(Tone::Ink), 0.15),
            t.tone(Tone::OnAccent),
        ),
        ButtonStyle::Neutral => (t.tone(bc.fill), t.tone(bc.hover_fill), t.tone(bc.ink)),
        ButtonStyle::Ghost => (
            t.tone(Tone::Surface),
            t.tone(bc.hover_fill),
            t.tone(Tone::Dim).mix(t.tone(Tone::Ink), h),
        ),
    };
    let fill = base_fill
        .mix(hover_fill, h)
        .mix(t.tone(Tone::Well), p * 0.2);
    let mut el = row([ink_text(t, label, Type::Label, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.s, 0.0))
        .radius(bc.radius)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(a11y_name, "button"))
        .focusable()
        .id(id);
    if ui.focus_visible(id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if matches!(style, ButtonStyle::Neutral)
        && let Some(b) = bc.border
        && bc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), bc.border_width);
    }
    (el, clicked)
}

pub(crate) fn preset_chip(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: &str,
    active: bool,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let tc = t.chrome.toggle;
    let fill = if active {
        t.tone(tc.active_fill).mix(t.tone(Tone::Ink), h * 0.12)
    } else {
        t.tone(tc.fill).mix(t.tone(tc.hover_fill), h)
    };
    let ink = if active {
        t.tone(tc.active_ink)
    } else {
        t.tone(tc.ink)
    };
    let mut el = row([ink_text(t, label, Type::Caption, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.s, 0.0))
        .radius(t.radius.pill)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(label, "tab").value(if active { "selected" } else { "unselected" }))
        .focusable()
        .id(id);
    if ui.focus_visible(id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if !active
        && let Some(b) = tc.border
        && tc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), tc.border_width);
    }
    (el, clicked)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TextInputResult {
    pub changed: bool,
    pub submitted: bool,
}

/// Lightweight focusable single-line text input using native MORF 2 key events and `morf-kit` field
/// chrome. Returns the element and whether the text changed or Enter was pressed.
pub(crate) fn preset_text_input(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    value: &mut String,
    placeholder: &str,
    max_len: usize,
) -> (El, TextInputResult) {
    if activated(ui, id) {
        ui.focus(id);
    }
    let focused = ui.focused(id);
    let mut changed = false;
    let mut submitted = false;
    if focused {
        for kp in ui.keys().to_vec() {
            match kp.key {
                Key::Backspace => {
                    if value.pop().is_some() {
                        changed = true;
                    }
                }
                Key::Enter => {
                    submitted = true;
                }
                Key::Char(ch)
                    if !kp.mods.ctrl
                        && !kp.mods.meta
                        && !ch.is_control()
                        && value.chars().count() < max_len =>
                {
                    value.push(ch);
                    changed = true;
                }
                _ => {}
            }
        }
    }

    let h = hover(ui, t, id);
    let fc = t.chrome.field;
    let fill = t.tone(fc.fill).mix(t.tone(fc.hover_fill), h * 0.4);
    let (display, ink) = if value.is_empty() {
        (placeholder.to_owned(), t.tone(Tone::Dim))
    } else if focused {
        (format!("{value}|"), t.tone(fc.ink))
    } else {
        (value.clone(), t.tone(fc.ink))
    };

    let mut el = row([ink_text(t, &display, Type::Label, Face::Body, ink)
        .lines(1)
        .min_w(0.0)
        .grow(1.0)])
    .align(Align::Center)
    .h(t.size.control)
    .min_w(0.0)
    .grow(1.0)
    .pad((t.space.s, 0.0))
    .radius(fc.radius)
    .fill(fill)
    .cursor(Cursor::Text)
    .a11y(A11y::new(placeholder, "textbox").value(value.as_str()))
    .focusable()
    .id(id);

    if focused {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if let Some(b) = fc.border
        && fc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), fc.border_width);
    }

    (el, TextInputResult { changed, submitted })
}
