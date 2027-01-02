#![forbid(unsafe_code)]
//! `morf-kit-shell`: unified MORF 2 plugin shell facade and shell surfaces built
//! on [`morf_kit::Tokens`] — About modals with cached changelog rendering, lazy multi-layout
//! Settings panels with hoisted popups, Diagnostics / issue-reporting panels, generic License &
//! Account surfaces, and a fixed-capacity `[Layer; 8]` active-modal overlay coordinator.

pub mod about;
pub mod colors;
pub mod diagnostics;
pub mod layer;
pub mod layer_core;
pub mod license;
mod mark;
pub mod matari;
mod plugin_shell;
#[cfg(kani)]
mod proofs;
pub mod settings;
pub mod shell;
mod shell_overlay;
mod shortcuts;
pub mod tour;
#[cfg(feature = "moose")]
pub mod windows;

/// Re-exported design-token & primitive kit.
pub use morf_kit as kit;
/// Re-exported shared controls kit.
pub use morf_kit_controls as controls;
/// Re-exported text-entry & color-picker kit.
pub use morf_kit_entry as entry;

/// Unified overlay facade combining `morf_kit_overlay` popups/menus/drawers with the shell's
/// active-modal coordinator (`PluginShellOverlay`, `ShellModal`, `modal_card`, `shell_overlay_frame`).
pub mod overlay {
    pub use crate::shell_overlay::*;
    pub use morf_kit_overlay::*;
}

pub use about::{
    AboutBrand, AboutLink, AboutModal, AboutOutput, AboutSpec, AboutState, BuildInfo,
    ChangelogRelease, about_modal, format_version_info, parse_changelog,
};
pub use colors::{ColorPreset, Colors};
pub use diagnostics::{
    ActivityItem, ActivitySeverity, DiagnosticsAction, DiagnosticsMetrics, DiagnosticsModal,
    DiagnosticsModalOutput, DiagnosticsOutput, DiagnosticsSpec, DiagnosticsState, ReportTarget,
    diagnostics_modal, diagnostics_panel, diagnostics_panel_live, format_diagnostics_report,
};
pub use layer::{
    AnchorId, FocusId, Layer, LayerEffect, LayerEvent, LayerHost, LayerId, LayerKind, LayerStack,
    MAX_INK_PER_LAYER, MAX_LAYERS,
};
pub use license::{
    LicenseAction, LicenseCapabilities, LicenseConfirm, LicenseDeviceRow, LicenseLinkCta,
    LicenseModalOutput, LicenseState, LicenseStatusKind, LicenseViewModel, license_card,
    license_panel, license_pill,
};
pub use morf_kit_overlay::DockPanel;
pub use plugin_shell::{
    PluginShell, ShellAction, ShellBar, ShellBarOutput, plugin_shell, shell_bar,
};
pub use settings::{
    CommonSettings, SettingsLayout, SettingsOutput, SettingsSpec, SettingsState, SettingsTab,
    diagnostics_opt_out_row, settings_panel, settings_row, settings_toggle,
};
pub use shell::{Shell, ShellHost, ShellPage};
pub use shell_overlay::{
    OVERLAY_CARD_ID, OVERLAY_SCRIM_ID, PluginShellOverlay, ShellModal, ShellOverlayState,
    modal_card, shell_overlay_frame,
};
pub use shortcuts::{Chord, Shortcuts};
pub use tour::{
    CONTRACT_CHILD_ENV, GuideKeyEvent, Onboarding, OnboardingConfig, TourConfig, TourOutput,
    TourPoint, TourState, TourStep, tour_overlay,
};
#[cfg(feature = "moose")]
pub use windows::{
    Pages, PopupFallbackReason, PopupRefusalRecord, ShellWindows, modal_window_role,
};

/// Concise plugin-facing prelude re-exporting the shell facade and sibling kits.
pub mod prelude {
    pub use crate::about::{
        AboutBrand, AboutLink, AboutModal, AboutOutput, AboutSpec, AboutState, BuildInfo,
        ChangelogRelease, about_modal, format_version_info, parse_changelog,
    };
    pub use crate::colors::{ColorPreset, Colors};
    pub use crate::diagnostics::{
        ActivityItem, ActivitySeverity, DiagnosticsAction, DiagnosticsMetrics, DiagnosticsModal,
        DiagnosticsModalOutput, DiagnosticsOutput, DiagnosticsSpec, DiagnosticsState, ReportTarget,
        diagnostics_modal, diagnostics_panel, diagnostics_panel_live, format_diagnostics_report,
    };
    pub use crate::layer::{
        AnchorId, FocusId, Layer, LayerEffect, LayerEvent, LayerHost, LayerId, LayerKind,
        LayerStack, MAX_INK_PER_LAYER, MAX_LAYERS,
    };
    pub use crate::license::{
        LicenseAction, LicenseCapabilities, LicenseConfirm, LicenseDeviceRow, LicenseLinkCta,
        LicenseModalOutput, LicenseState, LicenseStatusKind, LicenseViewModel, license_card,
        license_panel, license_pill,
    };
    pub use crate::plugin_shell::{
        PluginShell, ShellAction, ShellBar, ShellBarOutput, plugin_shell, shell_bar,
    };
    pub use crate::settings::{
        CommonSettings, SettingsLayout, SettingsOutput, SettingsSpec, SettingsState, SettingsTab,
        diagnostics_opt_out_row, settings_panel, settings_row,
    };
    pub use crate::shell::{Shell, ShellHost, ShellPage};
    pub use crate::shell_overlay::{
        OVERLAY_CARD_ID, OVERLAY_SCRIM_ID, PluginShellOverlay, ShellModal, ShellOverlayState,
        modal_card, shell_overlay_frame,
    };
    pub use crate::tour::{
        CONTRACT_CHILD_ENV, GuideKeyEvent, Onboarding, OnboardingConfig, TourConfig, TourOutput,
        TourPoint, TourState, TourStep, tour_overlay,
    };
    pub use crate::{CopyFeedback, CopyFlash, DockPanel, controls, entry, kit, overlay};
}

use std::time::{Duration, Instant};

use morf::Ui;
use morf::prelude::{Align, El, Key, col, row};
use morf_kit::{Face, Tokens, Tone, Type, container, ink_text};

/// Visual feedback state of a [`CopyFlash`] clipboard write latch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CopyFeedback {
    /// Resting state (no active confirmation or failure banner).
    #[default]
    Idle,
    /// Native clipboard write was acknowledged as successful (active for [`CopyFlash::LATCH`]).
    Copied,
    /// Native clipboard write failed (active for [`CopyFlash::LATCH`]).
    Failed,
}

/// Shared 1.5-second clipboard confirmation/failure latch stored directly on surface state.
///
/// Defers `"Copied"` confirmation until the host acknowledges the native clipboard write via
/// `Ui::take_clipboard_write_result`, surfacing honest failure feedback when the write fails.
/// Requests frames only while a latch is active (so feedback cleanly reverts after 1.5s and then
/// settles immediately to 0 Hz idle). Hosts using external timer schedulers can read
/// [`Self::expires_at`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyFlash {
    copied_until: Option<Instant>,
    failed_until: Option<Instant>,
    pending_token: Option<morf_kit::ClipboardWriteToken>,
}

impl CopyFlash {
    /// Duration a `"Copied"` or failure confirmation stays active.
    pub const LATCH: Duration = Duration::from_millis(1500);

    /// Queues `text` to the OS clipboard on `ui` and tracks its exclusive write token so later
    /// writes from other widgets cannot cause false confirmations or steal acknowledgements.
    pub fn write(&mut self, ui: &mut Ui, text: impl Into<String>) {
        let token = morf_kit::write_clipboard(ui, text);
        self.begin_write(token);
    }

    /// Records that a clipboard write with `token` was just queued and awaits native write
    /// acknowledgement on the next frame.
    pub fn begin_write(&mut self, token: morf_kit::ClipboardWriteToken) {
        self.pending_token = Some(token);
        self.copied_until = None;
        self.failed_until = None;
    }

    /// Returns `true` while a queued clipboard write is still awaiting native acknowledgement.
    #[must_use]
    pub const fn is_pending(&self) -> bool {
        self.pending_token.is_some()
    }

    /// Polls any pending clipboard write result and active confirmation/failure latch, requesting
    /// frames only while the 1.5s feedback latch is running so the label reverts cleanly and then
    /// idles at 0 Hz.
    pub fn poll_feedback(&mut self, ui: &mut Ui) -> CopyFeedback {
        if let Some(token) = self.pending_token {
            match morf_kit::take_clipboard_write_result_for(ui, token) {
                morf_kit::ClipboardWriteStatus::Pending => {}
                morf_kit::ClipboardWriteStatus::Superseded => {
                    self.pending_token = None;
                }
                morf_kit::ClipboardWriteStatus::Completed(succeeded) => {
                    self.pending_token = None;
                    if succeeded {
                        self.mark();
                    } else {
                        self.mark_failed();
                    }
                }
            }
        }
        let now = Instant::now();
        if let Some(until) = self.copied_until {
            if now < until {
                ui.request_frame();
                return CopyFeedback::Copied;
            }
            self.copied_until = None;
        }
        if let Some(until) = self.failed_until {
            if now < until {
                ui.request_frame();
                return CopyFeedback::Failed;
            }
            self.failed_until = None;
        }
        CopyFeedback::Idle
    }

    /// Polls whether the `"Copied"` latch is still active, clearing it once expired and requesting
    /// a frame only while the 1.5s latch is running so the label reverts cleanly and then idles at
    /// 0 Hz.
    pub fn poll_active(&mut self, ui: &mut Ui) -> bool {
        self.poll_feedback(ui) == CopyFeedback::Copied
    }

    /// Expiry instant if either confirmation or failure latch is still active.
    #[must_use]
    pub fn expires_at(&self) -> Option<Instant> {
        let now = Instant::now();
        self.copied_until
            .filter(|&until| now < until)
            .or_else(|| self.failed_until.filter(|&until| now < until))
    }

    /// Returns `true` while the `"Copied"` latch has not expired.
    #[must_use]
    pub fn active(&self) -> bool {
        self.copied_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Returns `true` while the copy-failure latch has not expired.
    #[must_use]
    pub fn failed(&self) -> bool {
        self.failed_until
            .is_some_and(|until| Instant::now() < until)
    }

    /// Marks the `"Copied"` latch active for [`Self::LATCH`].
    pub fn mark(&mut self) {
        self.pending_token = None;
        self.failed_until = None;
        self.copied_until = Some(Instant::now() + Self::LATCH);
    }

    /// Marks the failure latch active for [`Self::LATCH`].
    pub fn mark_failed(&mut self) {
        self.pending_token = None;
        self.copied_until = None;
        self.failed_until = Some(Instant::now() + Self::LATCH);
    }

    /// Clears all pending and active copy state.
    pub fn clear(&mut self) {
        self.pending_token = None;
        self.copied_until = None;
        self.failed_until = None;
    }
}

pub(crate) fn escape_pressed(ui: &Ui) -> bool {
    ui.keys().iter().any(|k| k.key == Key::Escape)
}

/// The opaque sheet under Settings and About.
pub(crate) fn sheet(t: &Tokens, children: impl IntoIterator<Item = El>) -> El {
    let s = t.chrome.panel;
    let el = morf_kit::plate(t.tone(Tone::Overlay), children)
        .gap(t.space.l)
        .pad(t.space.xl)
        .radius(s.radius);
    match s.border {
        Some(b) if s.border_width > 0.0 => el.stroke(t.tone(b), s.border_width),
        _ => el,
    }
}

/// A titled part of a surface that has a title of its own: a small heading right over its body.
pub(crate) fn part(t: &Tokens, title: &str, body: El) -> El {
    col([container::item_heading(t, title, ""), body])
        .gap(t.rhythm().pair)
        .align(Align::Stretch)
}

/// Rows of one [`part`].
pub(crate) fn rows(t: &Tokens, rows: impl IntoIterator<Item = El>) -> El {
    col(rows).gap(t.space.xs).align(Align::Stretch)
}

const PRIVACY_LABEL: &str = "Anonymous diagnostics";

pub(crate) fn shell_row(t: &Tokens, label: &str, control: El) -> El {
    row([
        ink_text(t, label, Type::Label, Face::Body, t.tone(Tone::Ink))
            .wrap_text()
            .reserve(PRIVACY_LABEL)
            .min_w(0.0),
        control,
    ])
    .gap(t.space.m)
    .wrap()
    .line_gap(t.space.xs)
    .align(Align::Center)
    .min_h(t.size.control)
}
