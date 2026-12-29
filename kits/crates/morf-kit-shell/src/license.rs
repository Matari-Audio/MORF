//! Generic, zero-branding License & Account shell surfaces: compact header status pill,
//! embeddable [`license_panel`] for Settings tabs, and card-level [`license_card`]
//! for [`crate::PluginShellOverlay`].

use morf::Ui;
use morf::prelude::{A11y, Align, El, Len, block, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, container, dot, ink_text, rule};
use morf_kit_controls::{Variant, button, refresh_btn};
use morf_kit_entry::{EntryOpts, EntryState, entry};

use crate::shell_overlay::{headed_card, modal_title};
use morf_kit::behavior::consume_escape;

use crate::{escape_pressed, part};

const KEY_ENTRY_ID: &str = "license.key";
const DEVICES_SCROLL_ID: &str = "license.devices";

/// Current activation state displayed by [`license_pill`], [`license_panel`] and
/// [`license_card`].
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

/// Pure view model driving [`license_panel`] and [`license_card`] with zero
/// built-in branding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseViewModel {
    pub status: LicenseStatusKind,
    pub capabilities: LicenseCapabilities,
    pub key_placeholder: String,
    pub error_banner: Option<String>,
    pub success_banner: Option<String>,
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
            success_banner: None,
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

/// Persistent UI state for [`license_panel`] and [`license_card`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct LicenseState {
    pub key_buffer: String,
    pub entry: EntryState,
    pub devices_scroll_y: f32,
    pub confirm: LicenseConfirm,
    entry_was_focused: bool,
    consumed_escape_this_frame: bool,
    pending_key_paste: bool,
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
        self.pending_key_paste = false;
    }
}

/// User intent emitted by [`license_panel`] and [`license_card`].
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

/// Output of [`license_card`] for the current frame.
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

fn banner_fill(t: &Tokens, tone: Tone) -> morf::Color {
    match tone {
        Tone::Success => t.tone(Tone::Raised).mix(t.tone(Tone::Success), 0.10),
        _ => t.tone(Tone::Raised),
    }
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
    .fill(banner_fill(t, tone))
}

fn apply_busy(el: El, busy: bool) -> El {
    if busy {
        el.disabled().opacity(0.42)
    } else {
        el
    }
}

fn show_standalone_deactivate_current(vm: &LicenseViewModel) -> bool {
    vm.show_deactivate_current && !vm.devices.iter().any(|d| d.is_current)
}

/// Formats ISO-8601 timestamps like `2026-12-26T01:09:13.000Z` into a compact, scannable string
/// (`2026-12-26 01:09 UTC`), while passing human-readable strings (e.g. `"Active now"`) through
/// unchanged.
fn format_last_seen(raw: &str) -> String {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() >= 16
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && matches!(b[10], b'T' | b't')
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[13] == b':'
        && b[14..16].iter().all(u8::is_ascii_digit)
    {
        let date = &s[0..10];
        let hm = &s[11..16];
        let rest = &s[16..];
        let is_utc = rest.ends_with('Z')
            || rest.ends_with('z')
            || rest.ends_with("+00:00")
            || rest.ends_with("-00:00");
        if is_utc {
            return format!("{date} {hm} UTC");
        }
        if let Some(pos) = rest.rfind(['+', '-']) {
            return format!("{date} {hm}{}", &rest[pos..]);
        }
        return format!("{date} {hm}");
    }
    s.to_owned()
}

/// The status in one line: a lamp and the words, and whether work is going on.
fn status_line(t: &Tokens, status: &LicenseStatusKind, busy: bool) -> El {
    let mut items = vec![
        dot(t, status.tone()).fixed().id("license.status.dot"),
        ink_text(
            t,
            status.pill_label(),
            Type::Label,
            Face::Body,
            t.tone(Tone::Ink),
        )
        .lines(1)
        .min_w(0.0)
        .id("license.status"),
    ];
    if busy {
        items.push(
            ink_text(t, "Working…", Type::Micro, Face::Mono, t.tone(Tone::Dim))
                .lines(1)
                .min_w(0.0),
        );
    }
    row(items)
        .gap(t.space.xs)
        .wrap()
        .line_gap(t.space.xxs)
        .align(Align::Center)
        .min_w(0.0)
}

/// What the user can do about a license that is locked.
fn status_detail(t: &Tokens, status: &LicenseStatusKind) -> Option<El> {
    match status {
        LicenseStatusKind::Locked { detail, .. } if !detail.trim().is_empty() => Some(
            ink_text(t, detail, Type::Label, Face::Body, t.tone(Tone::Ink))
                .wrap_text()
                .min_w(0.0),
        ),
        _ => None,
    }
}

/// A web link: words with a line under them, so that it reads as one before it is touched.
fn link(ui: &mut Ui, t: &Tokens, id: &str, cta: &LicenseLinkCta) -> (El, bool) {
    let b = button(ui, t, id, &cta.label)
        .label(&cta.label)
        .variant(Variant::Ghost)
        .tone(Tone::Accent)
        .inline()
        .role("link");
    let hit = b.clicked();
    (b.el().fixed(), hit)
}

fn sanitize_confirm(state: &mut LicenseState, vm: &LicenseViewModel) {
    match &state.confirm {
        LicenseConfirm::None => {}
        LicenseConfirm::DeactivateCurrent => {
            if !vm.capabilities.manage_devices || !show_standalone_deactivate_current(vm) {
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
        && show_standalone_deactivate_current(vm)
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
    let pending = match &state.confirm {
        LicenseConfirm::None => None,
        LicenseConfirm::DeactivateDevice(id) => Some(Some(id.as_str())),
        LicenseConfirm::DeactivateCurrent => Some(None),
    };
    match pending {
        None => {}
        Some(Some(id)) => {
            if can_act && activated(ui, format!("license.device.{id}.confirm")) && action.is_none()
            {
                let dev_id = id.to_owned();
                state.confirm = LicenseConfirm::None;
                *action = Some(LicenseAction::DeactivateDevice(dev_id));
            } else if activated(ui, format!("license.device.{id}.cancel")) {
                state.confirm = LicenseConfirm::None;
            }
        }
        Some(None) => {
            if can_act && activated(ui, "license.deactivate_current.confirm") && action.is_none() {
                state.confirm = LicenseConfirm::None;
                *action = Some(LicenseAction::DeactivateCurrent);
            } else if activated(ui, "license.deactivate_current.cancel") {
                state.confirm = LicenseConfirm::None;
            }
        }
    }
}

/// Embeddable License & Account panel suitable for a `SettingsTab` or [`license_card`].
///
/// Uses `morf_kit_entry::entry` for license-key editing and `morf_kit_controls::button` for all
/// actions, with two-step inline confirmation for device deactivation and zero built-in branding.
pub fn license_panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
) -> (El, Option<LicenseAction>) {
    let status = status_line(t, &vm.status, vm.busy);
    panel(ui, t, state, vm, Some(status))
}

/// [`license_panel`], with the status line on top unless it shows elsewhere.
fn panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
    status: Option<El>,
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

    sections.extend(status);
    sections.extend(status_detail(t, &vm.status));

    if let Some(err) = vm.error_banner.as_deref().filter(|s| !s.trim().is_empty()) {
        sections.push(banner_strip(t, Tone::Danger, err).id("license.banner.error"));
    }
    if let Some(ok) = vm
        .success_banner
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        sections.push(banner_strip(t, Tone::Success, ok).id("license.banner.success"));
    }
    if let Some(info) = vm.info_banner.as_deref().filter(|s| !s.trim().is_empty()) {
        sections.push(banner_strip(t, Tone::Accent, info).id("license.banner.info"));
    }

    if vm.capabilities.online_key {
        if state.pending_key_paste {
            if !can_act {
                state.pending_key_paste = false;
            } else if let Some(clip_opt) = ui.take_clipboard_response() {
                state.pending_key_paste = false;
                if let Some(clip) = clip_opt {
                    let cleaned: String = clip
                        .chars()
                        .filter(|&c| !c.is_control() && c != '\u{FFFD}')
                        .collect();
                    let trimmed = cleaned.trim();
                    if !trimmed.is_empty() {
                        state.key_buffer.clear();
                        state.key_buffer.push_str(trimmed);
                        let len = state.key_buffer.len();
                        let st = ui.local::<EntryState>(KEY_ENTRY_ID);
                        st.reset_selected(len);
                        st.anchor = len;
                        st.caret = len;
                        ui.focus(KEY_ENTRY_ID);
                    }
                }
            }
        }

        let opts = EntryOpts {
            placeholder: vm.key_placeholder.clone(),
            face: Face::Mono,
            ..EntryOpts::default()
        };
        let key_resp = entry(ui, t, KEY_ENTRY_ID, &mut state.key_buffer, &opts);
        state.entry = ui.local::<EntryState>(KEY_ENTRY_ID).clone();
        state.entry_was_focused = ui.focused(KEY_ENTRY_ID);

        let paste_btn = button(ui, t, "license.paste", "Paste")
            .label("Paste")
            .variant(Variant::Outline);
        if can_act && paste_btn.clicked() {
            ui.request_clipboard();
            state.pending_key_paste = true;
        }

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
        sections.push(part(
            t,
            "License Key",
            row([
                key_resp.el.min_w(t.text.body * 9.0).grow(1.0),
                apply_busy(paste_btn.el(), vm.busy),
                apply_busy(activate_btn.el(), vm.busy),
            ])
            .gap(t.space.s)
            .wrap()
            .line_gap(t.space.xs)
            .align(Align::Center),
        ));
    } else {
        state.entry_was_focused = false;
        state.pending_key_paste = false;
    }

    let inline_devices_refresh =
        vm.capabilities.manage_devices && vm.capabilities.storefront_refresh;
    let refresh_label = vm
        .storefront_refresh_label
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(if vm.capabilities.manage_devices {
            "Refresh devices"
        } else {
            "Refresh License"
        });

    let mut secondary: Vec<El> = Vec::new();
    if vm.capabilities.trial {
        let btn = button(ui, t, "license.start_trial", "Start Trial")
            .label("Start Trial")
            .variant(Variant::Soft);
        if can_act && btn.clicked() && action.is_none() {
            action = Some(LicenseAction::StartTrial);
        }
        secondary.push(apply_busy(btn.el(), vm.busy));
    }
    if vm.capabilities.offline_file {
        let import_btn = button(ui, t, "license.import_file", "Import File")
            .label("Import File")
            .variant(Variant::Soft);
        if can_act && import_btn.clicked() && action.is_none() {
            action = Some(LicenseAction::ImportFile);
        }
        let copy_btn = button(ui, t, "license.copy_request", "Copy Request")
            .label("Copy Request")
            .variant(Variant::Ghost);
        if can_act && copy_btn.clicked() && action.is_none() {
            action = Some(LicenseAction::CopyRequest);
        }
        secondary.push(apply_busy(import_btn.el(), vm.busy));
        secondary.push(apply_busy(copy_btn.el(), vm.busy));
    }
    if vm.capabilities.storefront_refresh && !inline_devices_refresh {
        let btn = button(ui, t, "license.refresh", refresh_label)
            .label(refresh_label)
            .variant(Variant::Soft);
        if can_act && btn.clicked() && action.is_none() {
            action = Some(LicenseAction::RefreshStorefront);
        }
        secondary.push(apply_busy(btn.el(), vm.busy));
    }
    if vm.error_banner.is_some() || matches!(vm.status, LicenseStatusKind::Locked { .. }) {
        let retry_btn = button(ui, t, "license.retry", "Retry")
            .label("Retry")
            .variant(Variant::Outline);
        if can_act && retry_btn.clicked() && action.is_none() {
            action = Some(LicenseAction::Retry);
        }
        secondary.push(apply_busy(retry_btn.el(), vm.busy));
    }
    if !secondary.is_empty() {
        sections.push(
            row(secondary)
                .gap(t.space.s)
                .wrap()
                .line_gap(t.space.xs)
                .align(Align::Center),
        );
    }

    // Build inline Devices refresh icon button before resolving confirmations so clicking it
    // clears any pending inline deactivation confirmation on the same frame.
    let inline_refresh_el = if inline_devices_refresh {
        let (btn_el, hit) = refresh_btn(ui, t, "license.refresh", refresh_label);
        if can_act && hit && action.is_none() {
            action = Some(LicenseAction::RefreshStorefront);
        }
        Some(apply_busy(btn_el, vm.busy))
    } else {
        None
    };

    // Also inspect CTA links before resolving device confirmation so clicking a link clears any
    // pending inline confirmation on the same frame.
    let mut link_els: Vec<El> = Vec::new();
    if let Some(cta) = &vm.primary_cta {
        let (el, hit) = link(ui, t, "license.cta.primary", cta);
        if hit && action.is_none() {
            action = Some(LicenseAction::OpenUrl(cta.url.clone()));
        }
        link_els.push(el);
    }
    if let Some(cta) = &vm.secondary_cta {
        if !link_els.is_empty() {
            link_els.push(ink_text(t, "·", Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1));
        }
        let (el, hit) = link(ui, t, "license.cta.secondary", cta);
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

    let show_standalone = show_standalone_deactivate_current(vm);
    if vm.capabilities.manage_devices
        && (!vm.devices.is_empty() || show_standalone || inline_refresh_el.is_some())
    {
        let mut device_section: Vec<El> = Vec::new();

        let devices_header = if let Some(refresh_el) = inline_refresh_el {
            row([
                container::item_heading(t, "Devices", "").min_w(0.0),
                spacer(),
                refresh_el,
            ])
            .gap(t.space.xs)
            .align(Align::Center)
            .id("license.devices.header")
        } else {
            container::item_heading(t, "Devices", "").id("license.devices.header")
        };
        device_section.push(devices_header);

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
                let seen = format_last_seen(&dev.last_seen);
                let meta = if seen.is_empty() {
                    dev.platform.clone()
                } else if dev.platform.trim().is_empty() {
                    seen
                } else {
                    format!("{} · {}", dev.platform, seen)
                };
                let mut row_items =
                    vec![container::item_heading(t, title, meta).min_w(0.0).grow(1.0)];

                if confirming {
                    row_items.push(apply_busy(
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
                        vm.busy,
                    ));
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
                    row_items.push(apply_busy(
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
                        vm.busy,
                    ));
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
            let max_list_h = t.text.body * 11.0;
            let needs_gutter = vm.devices.len() > 3
                || match (ui.rect("license.devices.rows"), ui.rect(DEVICES_SCROLL_ID)) {
                    (Some(rows_r), Some(box_r)) => rows_r.h > box_r.h + 0.5,
                    _ => false,
                };
            let mut rows_col = col(device_rows)
                .gap(t.space.xs)
                .align(Align::Stretch)
                .id("license.devices.rows");
            if needs_gutter {
                rows_col = rows_col.pad((0.0, t.space.l, 0.0, 0.0));
            }
            device_section.push(
                col([rows_col])
                    .align(Align::Stretch)
                    .scroll_y()
                    .h(Len::Fit)
                    .max_h(max_list_h)
                    .id(DEVICES_SCROLL_ID),
            );
        }

        if show_standalone {
            let btns = if state.confirm == LicenseConfirm::DeactivateCurrent {
                vec![
                    apply_busy(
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
                        vm.busy,
                    ),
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
                vec![apply_busy(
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
                    vm.busy,
                )]
            };
            device_section.push(row(btns).gap(t.space.xs).align(Align::Center));
        }

        sections.push(
            col(device_section)
                .gap(t.rhythm().pair)
                .align(Align::Stretch),
        );
    }

    if !link_els.is_empty() {
        sections.push(rule(t));
        link_els.push(spacer());
        sections.push(row(link_els).gap(t.space.xs).align(Align::Center));
    }

    let el = col(sections)
        .gap(t.space.m)
        .align(Align::Stretch)
        .min_h(0.0)
        .grow(1.0)
        .a11y(A11y::new("License", "region"))
        .id("license.panel");

    (el, action)
}

/// Modal card wrapping [`license_panel`] without a backdrop scrim, for clean composition inside
/// [`crate::PluginShellOverlay`] / [`crate::shell_overlay_frame`] with [`crate::ShellModal::License`].
/// The status stands beside the title, and `logo`, if there is one, before it.
pub fn license_card(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut LicenseState,
    vm: &LicenseViewModel,
    dismissible: bool,
    logo: Option<El>,
) -> LicenseModalOutput {
    let (close_btn, close_hit) = if dismissible {
        let btn = button(ui, t, "license.modal.close", "Close")
            .label("Close")
            .variant(Variant::Soft);
        let hit = btn.clicked();
        (Some(btn.el()), hit)
    } else {
        (None, false)
    };
    let (panel_el, action) = panel(ui, t, state, vm, None);
    let scroll_body = col([panel_el])
        .align(Align::Stretch)
        .scroll()
        .id("license.modal.body")
        .min_h(0.0)
        .grow(1.0);
    let mut heading: Vec<El> = Vec::new();
    if let Some(mark) = logo {
        let brand_lockup = row([
            row([mark])
                .align(Align::Center)
                .fixed()
                .id("license.header.logo"),
            block(t.stroke.hairline, t.text.title * 0.9)
                .fill(t.tone(Tone::Hairline))
                .fixed()
                .id("license.header.separator"),
            modal_title(t, "License").fixed().id("license.title"),
        ])
        .gap(t.space.s)
        .align(Align::Center)
        .fixed();
        heading.push(brand_lockup);
    } else {
        heading.push(modal_title(t, "License").fixed().id("license.title"));
    }
    heading.push(status_line(t, &vm.status, vm.busy));
    let vp = ui.viewport().layout_size();
    let pad_both = 2.0 * t.space.l;
    let max_w = if vp.w.is_finite() && vp.w > 0.0 {
        (t.text.body * 40.0).min((vp.w - pad_both).max(0.0))
    } else {
        t.text.body * 40.0
    };
    let max_h = if vp.h.is_finite() && vp.h > 0.0 {
        (t.text.body * 38.0).min((vp.h - pad_both).max(0.0))
    } else {
        t.text.body * 38.0
    };
    let card = headed_card(
        t,
        "license.modal",
        "License",
        container::strip(t, heading).min_w(0.0).line_gap(t.space.xs),
        close_btn,
        scroll_body,
        max_w,
        max_h,
    )
    // Stay compact when content fits, while `max_h` clamps to available viewport room so
    // `scroll_body` scrolls cleanly at constrained/small viewport heights.
    .h(Len::Fit);
    LicenseModalOutput {
        el: card,
        action,
        dismissed: dismissible && close_hit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf_kit::contrast_ratio;

    #[test]
    fn format_last_seen_strips_iso_milliseconds_and_preserves_human_strings() {
        assert_eq!(
            format_last_seen("2026-12-26T01:09:13.000Z"),
            "2026-12-26 01:09 UTC"
        );
        assert_eq!(
            format_last_seen("2026-12-26T01:09:13Z"),
            "2026-12-26 01:09 UTC"
        );
        assert_eq!(
            format_last_seen("2026-12-26t14:30:00.123456+00:00"),
            "2026-12-26 14:30 UTC"
        );
        assert_eq!(
            format_last_seen("2026-12-26T01:09:13+02:00"),
            "2026-12-26 01:09+02:00"
        );
        assert_eq!(
            format_last_seen("2026-12-26T01:09:13.250-05:00"),
            "2026-12-26 01:09-05:00"
        );
        assert_eq!(format_last_seen("2026-12-26T01:09:13"), "2026-12-26 01:09");
        assert_eq!(format_last_seen("2026-12-26"), "2026-12-26");
        assert_eq!(format_last_seen("Active now"), "Active now");
        assert_eq!(format_last_seen("2 days ago"), "2 days ago");
        assert_eq!(format_last_seen("   "), "");
    }

    #[test]
    fn banner_strip_tints_only_success_with_wcag_aa_contrast() {
        for tokens in [Tokens::studio(), Tokens::graphite(), Tokens::obsidian()] {
            let ink = tokens.tone(Tone::Ink);
            let raised = tokens.tone(Tone::Raised);
            let success_bg = banner_fill(&tokens, Tone::Success);
            assert_ne!(
                success_bg, raised,
                "Tone::Success banner should be subtly tinted"
            );
            let ratio = contrast_ratio(ink, success_bg);
            assert!(
                ratio >= 4.5,
                "expected >= 4.5:1 AA contrast for Tone::Success banner ink on bg, got {ratio:.2}"
            );
            assert_eq!(
                banner_fill(&tokens, Tone::Danger),
                raised,
                "Tone::Danger banner must remain untinted Tone::Raised"
            );
            assert_eq!(
                banner_fill(&tokens, Tone::Accent),
                raised,
                "Tone::Accent banner must remain untinted Tone::Raised"
            );
        }
    }

    #[test]
    fn inline_license_card_clamps_and_scrolls_at_constrained_viewports() {
        use crate::{ShellModal, shell_overlay_frame};
        use morf::prelude::{Input, PointerInput, Vec2};
        use morf_kit::testing::{Bench, centre};

        let tokens = Tokens::studio();
        let vm = LicenseViewModel {
            status: LicenseStatusKind::Locked {
                headline: "Activation required".into(),
                detail: "Enter your license key to unlock this plugin on this computer.".into(),
            },
            error_banner: Some(
                "Network verification timed out. Paste your license key and retry.".into(),
            ),
            capabilities: LicenseCapabilities {
                online_key: true,
                trial: true,
                offline_file: true,
                storefront_refresh: true,
                manage_devices: false,
            },
            primary_cta: Some(LicenseLinkCta {
                label: "Buy License".into(),
                url: "https://example.org/buy".into(),
            }),
            secondary_cta: Some(LicenseLinkCta {
                label: "Manage Account".into(),
                url: "https://example.org/account".into(),
            }),
            ..LicenseViewModel::default()
        };

        // 1. At a tall normal viewport (920x480), the card stays compact (shorter than full
        //    available overlay height) and keeps key input, Paste, and Activate directly visible.
        {
            let mut state = LicenseState::new();
            state.key_buffer = "KEY-1234-5678".into();
            let mut bench = Bench::new((920.0, 480.0));
            bench.ui.set_color_tokens(&tokens.color_tokens());
            bench.frame(Input::default(), &mut |ui| {
                let out = license_card(ui, &tokens, &mut state, &vm, true, None);
                let (overlay, _) =
                    shell_overlay_frame(ui, &tokens, ShellModal::License, true, out.el, None);
                overlay.expect("overlay rendered")
            });
            let card = bench.rect("license.modal");
            let body = bench.rect("license.modal.body");
            assert!(
                card.x >= 0.0
                    && card.y >= 0.0
                    && card.x + card.w <= 920.5
                    && card.y + card.h <= 480.5,
                "card must fit inside 920x480: {card:?}"
            );
            assert!(
                card.h < 480.0 - 2.0 * tokens.space.l - 10.0,
                "card should stay compact at 920x480 instead of stretching to full height: {card:?}"
            );
            for id in [
                "license.title",
                KEY_ENTRY_ID,
                "license.paste",
                "license.activate",
            ] {
                let r = bench.rect(id);
                assert!(
                    r.w > 0.0
                        && r.h > 0.0
                        && r.x >= card.x - 0.5
                        && r.x + r.w <= card.x + card.w + 0.5
                        && r.y >= card.y - 0.5
                        && r.y + r.h <= card.y + card.h + 0.5,
                    "{id} must fit cleanly inside 920x480 card: rect={r:?} card={card:?} body={body:?}"
                );
            }
        }

        // 2. At constrained viewports (744x360, 420x240, 240x200), the card clamps strictly inside
        //    viewport bounds (zero negative/overflow rect), keeps header visible, scrolls
        //    `license.modal.body` when content exceeds available height, and keeps key input,
        //    Paste, and Activate reachable (visible or scrollable into view).
        for (vw, vh) in [(744.0_f32, 360.0_f32), (420.0, 240.0), (240.0, 200.0)] {
            let mut state = LicenseState::new();
            state.key_buffer = "KEY-1234-5678".into();
            let mut last_action: Option<LicenseAction> = None;
            let mut bench = Bench::new((vw, vh));
            bench.ui.set_color_tokens(&tokens.color_tokens());

            let step =
                |ui: &mut Ui, state: &mut LicenseState, last_action: &mut Option<LicenseAction>| {
                    let out = license_card(ui, &tokens, state, &vm, true, None);
                    *last_action = out.action;
                    let (overlay, _) =
                        shell_overlay_frame(ui, &tokens, ShellModal::License, true, out.el, None);
                    overlay.expect("overlay rendered")
                };

            bench.frame(Input::default(), &mut |ui| {
                step(ui, &mut state, &mut last_action)
            });

            let card = bench.rect("license.modal");
            let title = bench.rect("license.title");
            let body = bench.rect("license.modal.body");
            assert!(
                card.x >= -0.5
                    && card.y >= -0.5
                    && card.x + card.w <= vw + 0.5
                    && card.y + card.h <= vh + 0.5,
                "card overflowed {vw}x{vh}: {card:?}"
            );
            assert!(
                title.y >= card.y - 0.5 && title.y + title.h <= body.y + 0.5,
                "header must remain above scroll body at {vw}x{vh}: title={title:?} body={body:?}"
            );
            assert!(
                body.h > 20.0 && body.y + body.h <= card.y + card.h + 0.5,
                "scroll body must stay inside card at {vw}x{vh}: body={body:?} card={card:?}"
            );

            // Scroll `license.modal.body` until the key row controls are inside `body`'s visible
            // vertical bounds (or confirm they are already visible).
            let mut scrolled = false;
            for _ in 0..8 {
                let act_r = bench.rect("license.activate");
                let key_r = bench.rect(KEY_ENTRY_ID);
                let paste_r = bench.rect("license.paste");
                if key_r.y >= body.y - 0.5
                    && act_r.y + act_r.h <= body.y + body.h + 0.5
                    && paste_r.y + paste_r.h <= body.y + body.h + 0.5
                {
                    break;
                }
                bench.frame(
                    Input {
                        pointer: PointerInput {
                            pos: Some(centre(body)),
                            ..PointerInput::default()
                        },
                        wheel: Vec2::new(0.0, 48.0),
                        ..Input::default()
                    },
                    &mut |ui| step(ui, &mut state, &mut last_action),
                );
                if bench.ui.scroll_y("license.modal.body") > 0.0 {
                    scrolled = true;
                }
            }

            if vh <= 240.0 {
                // Verify `scroll_body` actually accepts vertical scrolling at constrained heights.
                if !scrolled {
                    bench.frame(
                        Input {
                            pointer: PointerInput {
                                pos: Some(centre(body)),
                                ..PointerInput::default()
                            },
                            wheel: Vec2::new(0.0, 60.0),
                            ..Input::default()
                        },
                        &mut |ui| step(ui, &mut state, &mut last_action),
                    );
                    assert!(
                        bench.ui.scroll_y("license.modal.body") > 0.0,
                        "scroll body must scroll at constrained height {vw}x{vh}"
                    );
                    // Scroll back up to top so key/paste/activate are in view for click check.
                    bench.frame(
                        Input {
                            pointer: PointerInput {
                                pos: Some(centre(body)),
                                ..PointerInput::default()
                            },
                            wheel: Vec2::new(0.0, -60.0),
                            ..Input::default()
                        },
                        &mut |ui| step(ui, &mut state, &mut last_action),
                    );
                }
            }

            for id in [KEY_ENTRY_ID, "license.paste", "license.activate"] {
                let r = bench.rect(id);
                assert!(
                    r.w > 0.0
                        && r.h > 0.0
                        && r.x >= body.x - 0.5
                        && r.x + r.w <= body.x + body.w + 0.5
                        && r.y >= body.y - 0.5
                        && r.y + r.h <= body.y + body.h + 0.5,
                    "{id} must be reachable within scroll body at {vw}x{vh}: rect={r:?} body={body:?}"
                );
            }

            // Prove Activate button is genuinely clickable inside the constrained viewport.
            let act_pos = centre(bench.rect("license.activate"));
            bench.click(act_pos, &mut |ui| step(ui, &mut state, &mut last_action));
            assert_eq!(
                last_action,
                Some(LicenseAction::ActivateKey("KEY-1234-5678".into())),
                "Activate must trigger cleanly at {vw}x{vh}"
            );
        }
    }

    #[test]
    fn branded_busy_inline_license_card_stays_within_bounds_at_narrow_viewports() {
        use crate::{ShellModal, matari, shell_overlay_frame};
        use morf::prelude::Input;
        use morf_kit::testing::Bench;

        let tokens = Tokens::studio();
        let vm = LicenseViewModel {
            status: LicenseStatusKind::Locked {
                headline: "Activation required".into(),
                detail: "Verifying license key…".into(),
            },
            busy: true,
            capabilities: LicenseCapabilities {
                online_key: true,
                trial: true,
                ..LicenseCapabilities::default()
            },
            ..LicenseViewModel::default()
        };

        for (vw, vh) in [(420.0_f32, 240.0_f32), (240.0, 200.0)] {
            let mut state = LicenseState::new();
            let mut bench = Bench::new((vw, vh));
            bench.ui.set_color_tokens(&tokens.color_tokens());
            bench.frame(Input::default(), &mut |ui| {
                let out = license_card(
                    ui,
                    &tokens,
                    &mut state,
                    &vm,
                    true,
                    Some(matari::logo(&tokens, tokens.size.icon)),
                );
                let (overlay, _) =
                    shell_overlay_frame(ui, &tokens, ShellModal::License, true, out.el, None);
                overlay.expect("overlay rendered")
            });

            let card = bench.rect("license.modal");
            let body = bench.rect("license.modal.body");
            assert!(
                card.x >= -0.5
                    && card.y >= -0.5
                    && card.x + card.w <= vw + 0.5
                    && card.y + card.h <= vh + 0.5,
                "branded busy card overflowed {vw}x{vh}: {card:?}"
            );
            for id in [
                "license.header.logo",
                "license.header.separator",
                "license.title",
                "license.status.dot",
                "license.status",
                "license.modal.close",
            ] {
                let r = bench.rect(id);
                assert!(
                    r.w > 0.0
                        && r.h > 0.0
                        && r.x >= card.x - 0.5
                        && r.x + r.w <= card.x + card.w + 0.5
                        && r.y >= card.y - 0.5
                        && r.y + r.h <= body.y + 0.5,
                    "header element `{id}` overflowed at {vw}x{vh}: rect={r:?} card={card:?} body={body:?}"
                );
            }
            assert!(
                body.h > 20.0
                    && body.x >= card.x - 0.5
                    && body.x + body.w <= card.x + card.w + 0.5
                    && body.y + body.h <= card.y + card.h + 0.5,
                "body overflowed at {vw}x{vh}: body={body:?} card={card:?}"
            );
        }
    }
}
