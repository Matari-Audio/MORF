#![forbid(unsafe_code)]
//! `morf-kit-shell`: composable, zero-branding application shell surfaces built on MORF 2 and
//! [`morf_kit::Tokens`] — About modals with changelog rendering, multi-layout Settings panels
//! with pluggable tabs and hoisted popups, and Diagnostics / issue-reporting panels.

pub mod about;
pub mod diagnostics;
pub mod settings;

pub use about::{
    AboutBrand, AboutLink, AboutOutput, AboutSpec, AboutState, BuildInfo, ChangelogRelease,
    about_modal, format_version_info, parse_changelog,
};
pub use diagnostics::{
    ActivityItem, ActivitySeverity, DiagnosticsAction, DiagnosticsMetrics, DiagnosticsOutput,
    DiagnosticsSpec, DiagnosticsState, ReportTarget, diagnostics_panel, format_diagnostics_report,
};
pub use settings::{
    CommonSettings, SettingsLayout, SettingsOutput, SettingsSpec, SettingsState, SettingsTab,
    diagnostics_opt_out_row, settings_panel,
};

use std::time::Duration;

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, Key, Len, block, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, press};

pub(crate) const COPIED_LATCH: Duration = Duration::from_millis(1500);

pub(crate) fn escape_pressed(ui: &Ui) -> bool {
    ui.keys().iter().any(|k| k.key == Key::Escape)
}

pub(crate) fn vrule(t: &Tokens) -> El {
    block(t.stroke.hairline, Len::Fill)
        .fill(t.tone(Tone::Hairline))
        .fixed()
}

pub(crate) fn shell_button(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: &str,
    primary: bool,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let bc = t.chrome.button;
    let (base_fill, hover_fill, ink) = if primary {
        (
            t.tone(bc.active_fill),
            t.tone(bc.active_fill).mix(t.tone(Tone::Ink), 0.15),
            t.tone(bc.active_ink),
        )
    } else {
        (t.tone(bc.fill), t.tone(bc.hover_fill), t.tone(bc.ink))
    };
    let fill = base_fill
        .mix(hover_fill, h)
        .mix(t.tone(Tone::Well), p * 0.2);
    let mut el = row([ink_text(t, label, Type::Label, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.m, 0.0))
        .radius(bc.radius)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(label, "button"))
        .focusable()
        .id(id);
    if ui.focus_visible(id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if !primary
        && let Some(b) = bc.border
        && bc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), bc.border_width);
    }
    (el, clicked)
}

pub(crate) fn shell_link(ui: &mut Ui, t: &Tokens, id: &str, label: &str) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let ink = t.tone(Tone::Accent).mix(t.tone(Tone::Ink), h * 0.3);
    let el = row([ink_text(t, label, Type::Label, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .pad((t.space.xxs, t.space.xxs))
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(label, "link"))
        .focusable()
        .id(id);
    (el, clicked)
}

pub(crate) fn shell_toggle(ui: &mut Ui, t: &Tokens, id: &str, name: &str, on: bool) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let tc = t.chrome.toggle;
    let fill = if on {
        t.tone(tc.active_fill).mix(t.tone(Tone::Ink), h * 0.12)
    } else {
        t.tone(tc.fill).mix(t.tone(tc.hover_fill), h)
    };
    let ink = if on {
        t.tone(tc.active_ink)
    } else {
        t.tone(tc.ink)
    };
    let text = if on { "On" } else { "Off" };
    let mut el = row([ink_text(t, text, Type::Label, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.m, 0.0))
        .radius(tc.radius)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(name, "switch").value(text))
        .focusable()
        .id(id);
    if ui.focus_visible(id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if !on
        && let Some(b) = tc.border
        && tc.border_width > 0.0
    {
        el = el.stroke(t.tone(b), tc.border_width);
    }
    (el, clicked)
}

pub(crate) fn shell_select(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    open: &mut bool,
    selected: usize,
    options: &[String],
) -> (El, Option<El>, Option<usize>) {
    let menu_id = format!("{id}:menu");
    let opt_id = |i: usize| format!("{id}:{i}");
    let trigger_hit = activated(ui, id);
    let picked = if *open {
        (0..options.len()).find(|&i| activated(ui, opt_id(i)))
    } else {
        None
    };
    let dismissed = *open && ui.dismissed(&[id, menu_id.as_str()]);

    if *open {
        if picked.is_some() || trigger_hit || dismissed {
            *open = false;
        }
    } else if trigger_hit && !options.is_empty() {
        *open = true;
    }

    let h = hover(ui, t, id);
    let fc = t.chrome.field;
    let shown = options.get(selected).map_or("", String::as_str);
    let fill = t.tone(fc.fill).mix(t.tone(fc.hover_fill), h * 0.5);
    let mut trigger = row([
        ink_text(t, shown, Type::Label, Face::Body, t.tone(fc.ink)).lines(1),
        spacer(),
        ink_text(
            t,
            if *open { "^" } else { "v" },
            Type::Caption,
            Face::Mono,
            t.tone(if *open { Tone::Accent } else { Tone::Dim }),
        )
        .lines(1),
    ])
    .gap(t.space.s)
    .align(Align::Center)
    .h(t.size.control)
    .min_w(t.size.knob * 1.4)
    .pad((t.space.s, 0.0))
    .radius(fc.radius)
    .fill(fill)
    .cursor(Cursor::Pointer)
    .a11y(A11y::new(shown, "combobox").value(if *open { "expanded" } else { "collapsed" }))
    .focusable()
    .id(id);
    if *open || ui.focus_visible(id) {
        trigger = trigger.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if let Some(b) = fc.border
        && fc.border_width > 0.0
    {
        trigger = trigger.stroke(t.tone(b), fc.border_width);
    }

    let floating = if *open {
        let pc = t.chrome.popup;
        let items: Vec<El> = options
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let oid = opt_id(i);
                let oh = hover(ui, t, &oid);
                let lit = i == selected;
                let (item_fill, item_ink) = if lit {
                    (t.tone(pc.active_fill), t.tone(pc.active_ink))
                } else {
                    (
                        t.tone(pc.fill).mix(t.tone(pc.hover_fill), oh),
                        t.tone(pc.ink),
                    )
                };
                row([ink_text(t, label, Type::Label, Face::Body, item_ink).lines(1)])
                    .align(Align::Center)
                    .h(t.size.control)
                    .pad((t.space.s, 0.0))
                    .radius(fc.radius)
                    .fill(item_fill)
                    .cursor(Cursor::Pointer)
                    .a11y(A11y::new(label, "option"))
                    .focusable()
                    .id(oid)
            })
            .collect();
        let width = ui.rect(id).map_or(t.size.knob * 1.4, |r| r.w);
        let mut pop = col(items)
            .gap(t.space.hair)
            .pad(t.space.xxs)
            .align(Align::Stretch)
            .min_w(width)
            .radius(pc.radius)
            .fill(t.tone(pc.fill));
        if let Some(b) = pc.border
            && pc.border_width > 0.0
        {
            pop = pop.stroke(t.tone(b), pc.border_width);
        }
        Some(pop.id(menu_id).pin(id))
    } else {
        None
    };

    (trigger, floating, picked)
}

pub(crate) fn shell_row(t: &Tokens, label: &str, control: El) -> El {
    row([
        ink_text(t, label, Type::Body, Face::Body, t.tone(Tone::Ink))
            .lines(1)
            .min_w(0.0)
            .grow(1.0),
        control,
    ])
    .gap(t.space.m)
    .align(Align::Center)
    .min_h(t.size.control)
}

pub(crate) fn shell_section(t: &Tokens, title: &str, rows: Vec<El>) -> El {
    let mut children = Vec::with_capacity(rows.len() + 1);
    children.push(ink_text(t, title, Type::Label, Face::Head, t.tone(Tone::Dim)).lines(1));
    children.extend(rows);
    col(children).gap(t.space.s).align(Align::Stretch)
}
