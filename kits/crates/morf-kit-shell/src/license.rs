//! Generic, zero-branding License & Account shell surfaces: compact header status pill,
//! embeddable [`license_panel`] for Settings tabs, card-level [`license_card`] for
//! [`crate::PluginShellOverlay`], and standalone [`license_modal`].

use morf::Ui;
use morf::prelude::{A11y, Align, El, block, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, dot, ink_text, rule};
use morf_kit_controls::{Variant, button};
use morf_kit_entry::{EntryOpts, EntryState, entry};

use crate::overlay::{ShellModal, modal_card, shell_overlay_frame};
use crate::{consume_escape, escape_pressed, shell_button, shell_link};

const KEY_ENTRY_ID: &str = "license.key";
const DEVICES_SCROLL_ID: &str = "license.devices";

/// Current activation state displayed by [`license_pill`], [`license_panel`], [`license_card`],
/// and [`license_modal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseStatusKind {
    Active { label: String },
    Trial { headline: String, remaining: String },
    Locked { headline: String, detail: String },
    Checking { label: String },
}

impl Default for LicenseStatusKind {
    fn default() -> Self {
        Self::Checking {
            label: "Checking license…".to_owned(),
        }
    }
}

impl LicenseStatusKind {
    const fn tone(&self) -> Tone {
        match self {
            Self::Active { .. } => Tone::Success,
            Self::Trial { .. } => Tone::Warning,
            Self::Locked { .. } => Tone::Danger,
            Self::Checking { .. } => Tone::Dim,
        }
    }

    fn pill_label(&self) -> String {
        match self {
            Self::Active { label } | Self::Checking { label } => label.clone(),
            Self::Trial {
                headline,
                remaining,
            } => {
                if remaining.trim().is_empty() {
                    headline.clone()
                } else if headline.trim().is_empty() {
                    remaining.clone()
                } else {
                    format!("{headline} · {remaining}")
                }
            }
            Self::Locked { headline, .. } => headline.clone(),
        }
    }
}

/// Feature flags controlling which activation and management controls are shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LicenseCapabilities {
    pub online_key: bool,
    pub offline_file: bool,
    pub trial: bool,
    pub manage_devices: bool,
    pub storefront_refresh: bool,
}

/// One activated device entry displayed in the license panel's device list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseDeviceRow {
    pub id: String,
    pub label: String,
    pub platform: String,
    pub last_seen: String,
    pub is_current: bool,
}

/// A labelled external URL call-to-action (e.g. account portal or purchase page).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseLinkCta {
    pub label: String,
    pub url: String,
}

/// Pure view model driving [`license_panel`], [`license_card`], and [`license_modal`] with zero
/// built-in branding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseViewModel {
    pub status: LicenseStatusKind,
    pub capabilities: LicenseCapabilities,
    pub key_placeholder: String,
    pub error_banner: Option<String>,
    pub info_banner: Option<String>,
    pub busy: bool,
    pub primary_cta: Option<LicenseLinkCta>,
    pub secondary_cta: Option<LicenseLinkCta>,
    pub storefront_refresh_label: Option<String>,
    pub devices: Vec<LicenseDeviceRow>,
    pub show_deactivate_current: bool,
}

impl Default for LicenseViewModel {
    fn default() -> Self {
        Self {
            status: LicenseStatusKind::default(),
            capabilities: LicenseCapabilities::default(),
            key_placeholder: "XXXX-XXXX-XXXX-XXXX".to_owned(),
            error_banner: None,
            info_banner: None,
            busy: false,
            primary_cta: None,
            secondary_cta: None,
            storefront_refresh_label: None,
            devices: Vec::new(),
            show_deactivate_current: false,
        }
    }
}

/// Pending inline confirmation for destructive deactivation actions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum LicenseConfirm {
    #[default]
    None,
    DeactivateCurrent,
    DeactivateDevice(String),
}

/// Persistent UI state for [`license_panel`], [`license_card`], and [`license_modal`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LicenseState {
    pub key_buffer: String,
    pub entry: EntryState,
    pub devices_scroll_y: f32,
    pub confirm: LicenseConfirm,
    entry_was_focused: bool,
    consumed_escape_this_frame: bool,
}

impl LicenseState {
    /// Creates an empty [`LicenseState`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns `true` when the key entry consumed `Escape` on this frame (so a host modal should
    /// stay open while the entry restores its pre-edit text and blurs).
    #[must_use]
    pub const fn consumed_escape(&self) -> bool {
        self.consumed_escape_this_frame
    }

    /// Clears any pending inline deactivation confirmation.
    pub fn clear_confirm(&mut self) {
        self.confirm = LicenseConfirm::None;
    }

    /// Clears the key entry buffer and resets entry selection state.
    pub fn clear_key(&mut self) {
        self.key_buffer.clear();
        self.entry.reset_selected(0);
    }
}

/// User intent emitted by [`license_panel`], [`license_card`], and [`license_modal`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LicenseAction {
    ActivateKey(String),
    ImportFile,
    CopyRequest,
    StartTrial,
    DeactivateCurrent,
    DeactivateDevice(String),
    RefreshStorefront,
    OpenUrl(String),
    Retry,
}

/// Output of [`license_card`] and [`license_modal`] for the current frame.
#[derive(Debug, Clone)]
pub struct LicenseModalOutput {
    pub el: El,
    pub action: Option<LicenseAction>,
    pub dismissed: bool,
}

/// Compact status pill for plugin headers; returns `(el, clicked)`.
pub fn license_pill(ui: &mut Ui, t: &Tokens, id: &str, status: &LicenseStatusKind) -> (El, bool) {
    let tone = status.tone();
    let text = status.pill_label();
    let content = row([
        dot(t, tone),
        ink_text(t, &text, Type::Micro, Face::Body, t.tone(Tone::Ink)).lines(1),
    ])
    .gap(t.space.xs)
    .align(Align::Center)
    .pad((t.space.xs, 0.0));
    let variant = match status {
        LicenseStatusKind::Locked { .. } => Variant::Outline,
        _ => Variant::Soft,
    };
    let b = button(ui, t, id, format!("License status: {text}"))
        .content(content)
        .variant(variant)
        .tone(tone)
        .inline();
    let clicked = b.clicked();
    (b.el(), clicked)
}

fn banner_strip(t: &Tokens, tone: Tone, message: &str) -> El {
    row([
        block(t.stroke.bold, t.size.line).fill(t.tone(tone)).fixed(),
        ink_text(t, message, Type::Caption, Face::Body, t.tone(Tone::Ink))
            .wrap_text()
            .min_w(0.0)
            .grow(1.0),
    ])
    .gap(t.space.s)
    .align(Align::Center)
    .pad((t.space.s, t.space.xs))
    .radius(t.chrome.field.radius)
    .fill(t.tone(Tone::Raised))
}

fn status_strip(t: &Tokens, status: &LicenseStatusKind, busy: bool) -> El {
    let tone = status.tone();
    let (headline, detail): (&str, Option<&str>) = match status {
        LicenseStatusKind::Active { label } | LicenseStatusKind::Checking { label } => {
            (label.as_str(), None)
        }
        LicenseStatusKind::Trial {
            headline,
            remaining,
        } => (
            headline.as_str(),
            (!remaining.trim().is_empty()).then_some(remaining.as_str()),
        ),
        LicenseStatusKind::Locked { headline, detail } => (
            headline.as_str(),
            (!detail.trim().is_empty()).then_some(detail.as_str()),
        ),
    };
    let mut text_lines = vec![
        ink_text(t, headline, Type::Label, Face::Head, t.tone(Tone::Ink))
            .lines(1)
            .min_w(0.0),
    ];
    if let Some(sub) = detail {
        text_lines.push(
            ink_text(t, sub, Type::Caption, Face::Body, t.tone(Tone::Dim))
                .wrap_text()
                .min_w(0.0),
        );
    }
    let mut items = vec![
        dot(t, tone),
        col(text_lines)
            .gap(t.space.hair)
            .align(Align::Stretch)
            .min_w(0.0)
            .grow(1.0),
    ];
    if busy {
        items.push(
            ink_text(t, "Working…", Type::Micro, Face::Mono, t.tone(Tone::Dim))
                .lines(1)
                .fixed(),
        );
    }
    row(items)
        .gap(t.space.s)
        .align(Align::Center)
        .pad((t.space.s, t.space.s))
        .radius(t.chrome.field.radius)
        .fill(t.tone(Tone::Raised))
}

fn sanitize_confirm(state: &mut LicenseState, vm: &LicenseViewModel) {
    match &state.confirm {
        LicenseConfirm::None => {}
        LicenseConfirm::DeactivateCurrent => {
            if !vm.capabilities.manage_devices || !vm.show_deactivate_current {
                state.confirm = LicenseConfirm::None;
            }
        }
        LicenseConfirm::DeactivateDevice(id) => {
            if !vm.capabilities.manage_devices || !vm.devices.iter().any(|d| &d.id == id) {
                state.confirm = LicenseConfirm::None;
            }
        }
    }
}

fn resolve_device_confirm_inputs(
    ui: &Ui,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
    can_act: bool,
    action: &mut Option<LicenseAction>,
) {
    if !vm.capabilities.manage_devices {
        return;
    }
    // Resolve any newly activated trigger first so at most one target is ever confirming.
    let mut switched = false;
    for dev in &vm.devices {
        let already =
            matches!(&state.confirm, LicenseConfirm::DeactivateDevice(id) if id == &dev.id);
        if !already && can_act && activated(ui, format!("license.device.{}.deactivate", dev.id)) {
            state.confirm = LicenseConfirm::DeactivateDevice(dev.id.clone());
            switched = true;
            break;
        }
    }
    if !switched
        && vm.show_deactivate_current
        && state.confirm != LicenseConfirm::DeactivateCurrent
        && can_act
        && activated(ui, "license.deactivate_current")
    {
        state.confirm = LicenseConfirm::DeactivateCurrent;
        switched = true;
    }
    if switched {
        return;
    }
    match state.confirm.clone() {
        LicenseConfirm::None => {}
        LicenseConfirm::DeactivateDevice(id) => {
            if can_act && activated(ui, format!("license.device.{id}.confirm")) && action.is_none()
            {
                state.confirm = LicenseConfirm::None;
                *action = Some(LicenseAction::DeactivateDevice(id));
            } else if activated(ui, format!("license.device.{id}.cancel")) {
                state.confirm = LicenseConfirm::None;
            }
        }
        LicenseConfirm::DeactivateCurrent => {
            if can_act && activated(ui, "license.deactivate_current.confirm") && action.is_none() {
                state.confirm = LicenseConfirm::None;
                *action = Some(LicenseAction::DeactivateCurrent);
            } else if activated(ui, "license.deactivate_current.cancel") {
                state.confirm = LicenseConfirm::None;
            }
        }
    }
}

/// Embeddable License & Account panel suitable for a `SettingsTab`, [`license_card`], or
/// [`license_modal`].
///
/// Uses `morf_kit_entry::entry` for license-key editing and `morf_kit_controls::button` for all
/// actions, with two-step inline confirmation for device deactivation and zero built-in branding.
pub fn license_panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
) -> (El, Option<LicenseAction>) {
    sanitize_confirm(state, vm);
    let mut action: Option<LicenseAction> = None;
    let mut sections: Vec<El> = Vec::new();
    let can_act = !vm.busy;

    let entry_consumed_esc =
        vm.capabilities.online_key && state.entry_was_focused && escape_pressed(ui);
    state.consumed_escape_this_frame = entry_consumed_esc;
    if entry_consumed_esc {
        consume_escape(ui);
    }

    sections.push(status_strip(t, &vm.status, vm.busy));

    if let Some(err) = vm.error_banner.as_deref().filter(|s| !s.trim().is_empty()) {
        sections.push(banner_strip(t, Tone::Danger, err));
    }
    if let Some(info) = vm.info_banner.as_deref().filter(|s| !s.trim().is_empty()) {
        sections.push(banner_strip(t, Tone::Accent, info));
    }

    if vm.capabilities.online_key {
        let opts = EntryOpts {
            placeholder: vm.key_placeholder.clone(),
            face: Face::Mono,
            ..EntryOpts::default()
        };
        let key_resp = entry(ui, t, KEY_ENTRY_ID, &mut state.key_buffer, &opts);
        state.entry = ui.local::<EntryState>(KEY_ENTRY_ID).clone();
        state.entry_was_focused = ui.focused(KEY_ENTRY_ID);

        let activate_btn = button(ui, t, "license.activate", "Activate")
            .label("Activate")
            .variant(Variant::Solid)
            .tone(Tone::Accent);
        let activate_clicked = activate_btn.clicked();
        if can_act && (activate_clicked || key_resp.submitted) {
            let trimmed = state.key_buffer.trim();
            if !trimmed.is_empty() {
                action = Some(LicenseAction::ActivateKey(trimmed.to_owned()));
            }
        }
        sections.push(
            col([
                ink_text(t, "License Key", Type::Label, Face::Head, t.tone(Tone::Dim)).lines(1),
                row([key_resp.el.min_w(0.0).grow(1.0), activate_btn.el()])
                    .gap(t.space.s)
                    .align(Align::Center),
            ])
            .gap(t.space.xs)
            .align(Align::Stretch),
        );
    } else {
        state.entry_was_focused = false;
    }

    let mut secondary: Vec<El> = Vec::new();
    if vm.capabilities.trial {
        let (btn, hit) = shell_button(ui, t, "license.start_trial", "Start Trial", false);
        if can_act && hit && action.is_none() {
            action = Some(LicenseAction::StartTrial);
        }
        secondary.push(btn);
    }
    if vm.capabilities.offline_file {
        let (import_btn, import_hit) =
            shell_button(ui, t, "license.import_file", "Import File", false);
        if can_act && import_hit && action.is_none() {
            action = Some(LicenseAction::ImportFile);
        }
        let copy_btn = button(ui, t, "license.copy_request", "Copy Request")
            .label("Copy Request")
            .variant(Variant::Ghost);
        if can_act && copy_btn.clicked() && action.is_none() {
            action = Some(LicenseAction::CopyRequest);
        }
        secondary.push(import_btn);
        secondary.push(copy_btn.el());
    }
    if vm.capabilities.storefront_refresh {
        let label = vm
            .storefront_refresh_label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("Refresh License");
        let (btn, hit) = shell_button(ui, t, "license.refresh", label, false);
        if can_act && hit && action.is_none() {
            action = Some(LicenseAction::RefreshStorefront);
        }
        secondary.push(btn);
    }
    if vm.error_banner.is_some() || matches!(vm.status, LicenseStatusKind::Locked { .. }) {
        let retry_btn = button(ui, t, "license.retry", "Retry")
            .label("Retry")
            .variant(Variant::Outline);
        if can_act && retry_btn.clicked() && action.is_none() {
            action = Some(LicenseAction::Retry);
        }
        secondary.push(retry_btn.el());
    }
    if !secondary.is_empty() {
        sections.push(row(secondary).gap(t.space.xs).align(Align::Center));
    }

    // Also inspect CTA links before resolving device confirmation so clicking a link clears any
    // pending inline confirmation on the same frame.
    let mut link_els: Vec<El> = Vec::new();
    if let Some(cta) = &vm.primary_cta {
        let (el, hit) = shell_link(ui, t, "license.cta.primary", &cta.label);
        if hit && action.is_none() {
            action = Some(LicenseAction::OpenUrl(cta.url.clone()));
        }
        link_els.push(el);
    }
    if let Some(cta) = &vm.secondary_cta {
        if !link_els.is_empty() {
            link_els.push(ink_text(t, "·", Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1));
        }
        let (el, hit) = shell_link(ui, t, "license.cta.secondary", &cta.label);
        if hit && action.is_none() {
            action = Some(LicenseAction::OpenUrl(cta.url.clone()));
        }
        link_els.push(el);
    }

    if action.is_some() {
        state.confirm = LicenseConfirm::None;
    } else {
        resolve_device_confirm_inputs(ui, state, vm, can_act, &mut action);
    }

    if vm.capabilities.manage_devices && (!vm.devices.is_empty() || vm.show_deactivate_current) {
        sections.push(rule(t));
        let mut device_section: Vec<El> =
            vec![ink_text(t, "Devices", Type::Label, Face::Head, t.tone(Tone::Dim)).lines(1)];

        if !vm.devices.is_empty() {
            let mut device_rows = Vec::with_capacity(vm.devices.len());
            for dev in &vm.devices {
                let confirming =
                    matches!(&state.confirm, LicenseConfirm::DeactivateDevice(id) if id == &dev.id);
                let title = if dev.is_current {
                    format!("{} (This device)", dev.label)
                } else {
                    dev.label.clone()
                };
                let meta = if dev.last_seen.trim().is_empty() {
                    dev.platform.clone()
                } else if dev.platform.trim().is_empty() {
                    dev.last_seen.clone()
                } else {
                    format!("{} · {}", dev.platform, dev.last_seen)
                };
                let mut row_items = vec![
                    col([
                        ink_text(t, title, Type::Body, Face::Body, t.tone(Tone::Ink))
                            .lines(1)
                            .min_w(0.0),
                        ink_text(t, meta, Type::Micro, Face::Mono, t.tone(Tone::Dim))
                            .lines(1)
                            .min_w(0.0),
                    ])
                    .gap(t.space.hair)
                    .align(Align::Stretch)
                    .min_w(0.0)
                    .grow(1.0),
                ];

                if confirming {
                    row_items.push(
                        button(
                            ui,
                            t,
                            format!("license.device.{}.confirm", dev.id),
                            format!("Confirm deactivate {}", dev.label),
                        )
                        .label("Confirm")
                        .variant(Variant::Solid)
                        .tone(Tone::Danger)
                        .inline()
                        .el(),
                    );
                    row_items.push(
                        button(
                            ui,
                            t,
                            format!("license.device.{}.cancel", dev.id),
                            "Cancel deactivation",
                        )
                        .label("Cancel")
                        .variant(Variant::Ghost)
                        .inline()
                        .el(),
                    );
                } else {
                    row_items.push(
                        button(
                            ui,
                            t,
                            format!("license.device.{}.deactivate", dev.id),
                            format!("Deactivate {}", dev.label),
                        )
                        .label("Deactivate")
                        .variant(Variant::Ghost)
                        .tone(Tone::Danger)
                        .inline()
                        .el(),
                    );
                }

                device_rows.push(
                    row(row_items)
                        .gap(t.space.xs)
                        .align(Align::Center)
                        .pad((t.space.s, t.space.xs))
                        .radius(t.chrome.field.radius)
                        .fill(t.tone(Tone::Raised)),
                );
            }
            state.devices_scroll_y = ui.scroll_y(DEVICES_SCROLL_ID);
            let row_est = t.size.control + t.space.m + t.space.xs;
            let list_h = (vm.devices.len() as f32 * row_est).min(t.text.body * 11.0);
            let rows_col = col(device_rows).gap(t.space.xxs).align(Align::Stretch);
            device_section.push(
                col([rows_col])
                    .align(Align::Stretch)
                    .scroll()
                    .id(DEVICES_SCROLL_ID)
                    .h(list_h)
                    .min_h(list_h),
            );
        }

        if vm.show_deactivate_current {
            let btns = if state.confirm == LicenseConfirm::DeactivateCurrent {
                vec![
                    button(
                        ui,
                        t,
                        "license.deactivate_current.confirm",
                        "Confirm deactivate this device",
                    )
                    .label("Confirm Deactivation")
                    .variant(Variant::Solid)
                    .tone(Tone::Danger)
                    .el(),
                    button(
                        ui,
                        t,
                        "license.deactivate_current.cancel",
                        "Cancel deactivation",
                    )
                    .label("Cancel")
                    .variant(Variant::Ghost)
                    .el(),
                ]
            } else {
                vec![
                    button(
                        ui,
                        t,
                        "license.deactivate_current",
                        "Deactivate this device",
                    )
                    .label("Deactivate This Device")
                    .variant(Variant::Outline)
                    .tone(Tone::Danger)
                    .el(),
                ]
            };
            device_section.push(row(btns).gap(t.space.xs).align(Align::Center));
        }

        sections.push(col(device_section).gap(t.space.xs).align(Align::Stretch));
    }

    if !link_els.is_empty() {
        sections.push(rule(t));
        link_els.push(spacer());
        sections.push(row(link_els).gap(t.space.xs).align(Align::Center));
    }

    let el = col(sections)
        .gap(t.space.s)
        .align(Align::Stretch)
        .min_h(0.0)
        .grow(1.0)
        .a11y(A11y::new("License", "region"))
        .id("license.panel");

    (el, action)
}

/// Modal card wrapping [`license_panel`] without a backdrop scrim, for clean composition inside
/// [`crate::PluginShellOverlay`] / [`crate::shell_overlay_frame`] with [`ShellModal::License`].
pub fn license_card(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
    dismissible: bool,
) -> LicenseModalOutput {
    let (close_btn, close_hit) = if dismissible {
        let (btn, hit) = shell_button(ui, t, "license.modal.close", "Close", false);
        (Some(btn), hit)
    } else {
        (None, false)
    };
    let (panel_el, action) = license_panel(ui, t, state, vm);
    let scroll_body = col([panel_el])
        .align(Align::Stretch)
        .scroll()
        .id("license.modal.body")
        .min_h(0.0)
        .grow(1.0);
    let card = modal_card(
        t,
        "license.modal",
        "License",
        close_btn,
        scroll_body,
        t.text.body * 40.0,
        t.text.body * 38.0,
    );
    LicenseModalOutput {
        el: card,
        action,
        dismissed: dismissible && close_hit,
    }
}

/// Full-overlay License modal wrapping [`license_card`] over a dimmed backdrop scrim.
///
/// When `dismissible == false`, renders as a blocking activation gate (no Close button, Escape
/// and backdrop scrim clicks do not dismiss). When `dismissible == true`, Escape (unless consumed
/// by an active key-entry edit), backdrop scrim clicks, and the Close button dismiss the modal.
pub fn license_modal(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
    dismissible: bool,
) -> LicenseModalOutput {
    let card_out = license_card(ui, t, state, vm, dismissible);
    let (overlay_el, overlay_dismissed) =
        shell_overlay_frame(ui, t, ShellModal::License, dismissible, card_out.el, None);
    let dismissed = dismissible && (card_out.dismissed || overlay_dismissed);
    LicenseModalOutput {
        el: if dismissed {
            El::empty()
        } else {
            overlay_el.unwrap_or_else(El::empty)
        },
        action: card_out.action,
        dismissed,
    }
}
