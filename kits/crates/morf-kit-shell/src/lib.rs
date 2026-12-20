#![forbid(unsafe_code)]
//! `morf-kit-shell`: composable, zero-branding application shell surfaces built on MORF 2 and
//! [`morf_kit::Tokens`] — About modals with changelog rendering, multi-layout Settings panels
//! with pluggable tabs and hoisted popups, Diagnostics / issue-reporting panels, generic License
//! & Account surfaces, and a unified active-modal overlay coordinator.

pub mod about;
pub mod diagnostics;
pub mod license;
pub mod overlay;
pub mod settings;

pub use about::{
    AboutBrand, AboutLink, AboutOutput, AboutSpec, AboutState, BuildInfo, ChangelogRelease,
    about_modal, format_version_info, parse_changelog,
};
pub use diagnostics::{
    ActivityItem, ActivitySeverity, DiagnosticsAction, DiagnosticsMetrics, DiagnosticsOutput,
    DiagnosticsSpec, DiagnosticsState, ReportTarget, diagnostics_panel, format_diagnostics_report,
};
pub use license::{
    LicenseAction, LicenseCapabilities, LicenseConfirm, LicenseDeviceRow, LicenseLinkCta,
    LicenseModalOutput, LicenseState, LicenseStatusKind, LicenseViewModel, license_card,
    license_modal, license_panel, license_pill,
};
pub use overlay::{
    OVERLAY_CARD_ID, OVERLAY_SCRIM_ID, PluginShellOverlay, ShellModal, ShellOverlayState,
    modal_card, shell_overlay_frame,
};
pub use settings::{
    CommonSettings, SettingsLayout, SettingsOutput, SettingsSpec, SettingsState, SettingsTab,
    diagnostics_opt_out_row, settings_panel,
};

use std::time::Duration;

use morf::Ui;
use morf::prelude::{A11y, Align, El, Id, Key, Len, MemoToken, block, col, row, spacer};
use morf_kit::{Face, Family, Tokens, Tone, Type, Value, activated, hover, ink_text};
use morf_kit_controls::Variant;

pub(crate) const COPIED_LATCH: Duration = Duration::from_millis(1500);

const ESCAPE_GUARD_ID: &str = "morf_kit_shell.__escape_guard";

#[derive(Debug, Default)]
struct EscapeGuard {
    consumed_at: Option<MemoToken>,
}

pub(crate) fn escape_pressed(ui: &Ui) -> bool {
    ui.keys().iter().any(|k| k.key == Key::Escape)
}

pub(crate) fn consume_escape(ui: &mut Ui) {
    let tok = ui.memo_token();
    ui.local::<EscapeGuard>(ESCAPE_GUARD_ID).consumed_at = Some(tok);
}

pub(crate) fn escape_consumed(ui: &mut Ui) -> bool {
    let tok = ui.memo_token();
    ui.local::<EscapeGuard>(ESCAPE_GUARD_ID).consumed_at == Some(tok)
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
    let b = morf_kit_controls::button(ui, t, id, label)
        .label(label)
        .variant(if primary {
            Variant::Solid
        } else {
            Variant::Soft
        });
    let clicked = b.clicked();
    (b.el(), clicked)
}

pub(crate) fn shell_link(ui: &mut Ui, t: &Tokens, id: &str, label: &str) -> (El, bool) {
    let b = morf_kit_controls::button(ui, t, id, label)
        .label(label)
        .variant(Variant::Ghost)
        .tone(Tone::Accent)
        .inline()
        .role("link");
    let clicked = b.clicked();
    (b.el(), clicked)
}

struct SwitchValue<'a> {
    id: Id,
    name: &'a str,
    on: &'a mut bool,
}

impl Value for SwitchValue<'_> {
    fn id(&self) -> String {
        self.id.into()
    }
    fn name(&self) -> String {
        self.name.to_owned()
    }
    fn hit_id(&self) -> Id {
        self.id
    }
    fn norm(&self) -> f64 {
        if *self.on { 1.0 } else { 0.0 }
    }
    fn default_norm(&self) -> f64 {
        0.0
    }
    fn steps(&self) -> usize {
        1
    }
    fn text(&self) -> String {
        if *self.on { "On" } else { "Off" }.to_owned()
    }
    fn begin(&mut self) {}
    fn set(&mut self, norm: f64) {
        *self.on = norm >= 0.5;
    }
    fn end(&mut self) {}
}

pub(crate) fn shell_toggle(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    name: &str,
    on: &mut bool,
) -> (El, bool) {
    let before = *on;
    let mut v = SwitchValue {
        id: Id::of(id),
        name,
        on,
    };
    let tog = morf_kit_controls::toggle(ui, t, &mut v);
    let now = tog.on();
    let el = tog.label(if now { "On" } else { "Off" }).el();
    (el, now != before)
}

/// Composes a combobox trigger with [`morf_kit_overlay::menu`] and [`morf_kit_overlay::chevron`]
/// using `*open` as the single source of truth so callers can hoist the floating menu cleanly.
pub(crate) fn shell_select(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    open: &mut bool,
    selected: &mut usize,
    options: &[&str],
) -> (El, Option<El>, bool) {
    let trigger_hit = activated(ui, id);
    let before = *selected;

    let floating = if *open {
        if trigger_hit {
            *open = false;
            None
        } else {
            let (pop_el, picked) = morf_kit_overlay::menu(ui, t, id, open, options);
            if let Some(i) = picked {
                *selected = i;
            }
            (*open).then_some(pop_el)
        }
    } else if trigger_hit && !options.is_empty() {
        *open = true;
        let (pop_el, _) = morf_kit_overlay::menu(ui, t, id, open, options);
        (*open).then_some(pop_el)
    } else {
        None
    };

    if *open && ui.focused(id) {
        for k in ui.keys() {
            match k.key {
                Key::Up => *selected = selected.saturating_sub(1),
                Key::Down => *selected = (*selected + 1).min(options.len().saturating_sub(1)),
                _ => {}
            }
        }
    }

    let hovered = hover(ui, t, id);
    let shown = options.get(*selected).copied().unwrap_or_default();
    let fc = t.chrome.field;
    let base_fill = if t.family() == Family::Studio {
        t.tone(Tone::Well)
    } else {
        t.tone(fc.fill)
    };
    let fill = base_fill.mix(t.tone(fc.hover_fill), hovered * 0.5);
    let chev_ink = if *open {
        t.tone(Tone::Accent)
    } else {
        t.tone(Tone::Dim)
    };
    let mut trigger = row([
        ink_text(t, shown, Type::Label, Face::Body, t.tone(fc.ink)).lines(1),
        spacer(),
        morf_kit_overlay::chevron(*open, chev_ink),
    ])
    .gap(t.space.xs)
    .align(Align::Center)
    .h(t.size.control)
    .min_w(t.size.knob * 1.4)
    .pad((t.space.s, 0.0))
    .radius(fc.radius)
    .fill(fill);
    if *open || ui.focus_visible(id) {
        trigger = trigger.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    } else if let Some(b) = fc.border
        && fc.border_width > 0.0
    {
        trigger = trigger.stroke(t.tone(b), fc.border_width);
    }
    trigger = trigger
        .a11y(A11y::new(shown, "combobox").value(if *open { "expanded" } else { "collapsed" }))
        .focusable()
        .id(id);

    (trigger, floating, *selected != before)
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
