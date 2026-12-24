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
pub mod settings;
pub mod shell;
mod shell_overlay;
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
pub use colors::Colors;
pub use diagnostics::{
    ActivityItem, ActivitySeverity, DiagnosticsAction, DiagnosticsMetrics, DiagnosticsModal,
    DiagnosticsModalOutput, DiagnosticsOutput, DiagnosticsSpec, DiagnosticsState, ReportTarget,
    diagnostics_modal, diagnostics_panel, format_diagnostics_report,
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
    AbSlot, PluginShell, ShellAction, ShellBar, ShellBarOutput, plugin_shell, shell_bar,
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
#[cfg(feature = "moose")]
pub use windows::{Pages, ShellWindows};

/// Concise plugin-facing prelude re-exporting the shell facade and sibling kits.
pub mod prelude {
    pub use crate::about::{
        AboutBrand, AboutLink, AboutModal, AboutOutput, AboutSpec, AboutState, BuildInfo,
        ChangelogRelease, about_modal, format_version_info, parse_changelog,
    };
    pub use crate::colors::Colors;
    pub use crate::diagnostics::{
        ActivityItem, ActivitySeverity, DiagnosticsAction, DiagnosticsMetrics, DiagnosticsModal,
        DiagnosticsModalOutput, DiagnosticsOutput, DiagnosticsSpec, DiagnosticsState, ReportTarget,
        diagnostics_modal, diagnostics_panel, format_diagnostics_report,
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
        AbSlot, PluginShell, ShellAction, ShellBar, ShellBarOutput, plugin_shell, shell_bar,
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
    pub use crate::{CopyFlash, DockPanel, controls, entry, kit, overlay};
    #[expect(deprecated, reason = "kept until every caller names `container`")]
    pub use crate::{heading_pair, section_group};
}

use std::time::{Duration, Instant};

use morf::Ui;
use morf::prelude::{Align, El, Key, Len, block, col, row};
use morf::raw::MemoToken;
use morf_kit::{Face, Tokens, Tone, Type, container, ink_text};

/// Shared 1.5-second clipboard confirmation latch stored directly on surface state.
///
/// Requests frames only while active (so `"Copied"` cleanly reverts after 1.5s and then settles
/// immediately to 0 Hz idle). Hosts using external timer schedulers can read [`Self::expires_at`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CopyFlash {
    copied_until: Option<Instant>,
}

impl CopyFlash {
    /// Duration a `"Copied"` confirmation stays active.
    pub const LATCH: Duration = Duration::from_millis(1500);

    /// Polls whether the latch is still active, clearing it once expired and requesting a frame
    /// only while the 1.5s latch is running so the label reverts cleanly and then idles at 0 Hz.
    pub fn poll_active(&mut self, ui: &mut Ui) -> bool {
        let now = Instant::now();
        match self.copied_until {
            Some(until) if now < until => {
                ui.request_frame();
                true
            }
            Some(_) => {
                self.copied_until = None;
                false
            }
            None => false,
        }
    }

    /// Expiry instant if the latch is still active.
    #[must_use]
    pub fn expires_at(&self) -> Option<Instant> {
        self.copied_until.filter(|&until| Instant::now() < until)
    }

    /// Returns `true` while this latch has not expired.
    #[must_use]
    pub fn active(&self) -> bool {
        self.expires_at().is_some()
    }

    /// Marks this latch active for [`Self::LATCH`].
    pub fn mark(&mut self) {
        self.copied_until = Some(Instant::now() + Self::LATCH);
    }

    /// Clears this latch.
    pub fn clear(&mut self) {
        self.copied_until = None;
    }
}

const ESCAPE_GUARD_ID: &str = "morf_kit_shell.__escape_guard";

#[derive(Debug, Default)]
struct EscapeGuard {
    consumed_at: Option<MemoToken>,
}

pub(crate) fn escape_pressed(ui: &Ui) -> bool {
    ui.keys().iter().any(|k| k.key == Key::Escape)
}

/// Tells the open surface that this frame's Escape closed a popup of the plugin's own, so that the
/// surface stays open.
pub fn consume_escape(ui: &mut Ui) {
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

/// [`container::item_heading`].
#[deprecated(note = "use `morf_kit::container::item_heading`, or `heading` over a section")]
#[must_use]
pub fn heading_pair(t: &Tokens, title: &str, subtitle: Option<&str>) -> El {
    container::item_heading(t, title, subtitle.unwrap_or_default())
}

/// [`container::section_with`].
#[deprecated(note = "use `morf_kit::container::section` or `section_with`")]
#[must_use]
pub fn section_group(t: &Tokens, title: &str, subtitle: Option<&str>, body: El) -> El {
    container::section_with(t, title, subtitle.unwrap_or_default(), [body])
}

/// A titled part of a surface that has a title of its own: a small heading right over its body.
pub(crate) fn part(t: &Tokens, title: &str, body: El) -> El {
    col([container::item_heading(t, title, ""), body])
        .gap(t.rhythm().pair)
        .align(Align::Stretch)
}

/// Rows of one [`part`].
pub(crate) fn rows(t: &Tokens, rows: impl IntoIterator<Item = El>) -> El {
    col(rows).gap(t.rhythm().pair).align(Align::Stretch)
}

/// The [`part`]s of a surface, set apart by more than what is in them.
pub(crate) fn parts(t: &Tokens, parts: impl IntoIterator<Item = El>) -> El {
    col(parts).gap(t.rhythm().group).align(Align::Stretch)
}

pub(crate) fn shell_row(t: &Tokens, label: &str, control: El) -> El {
    row([
        ink_text(t, label, Type::Label, Face::Body, t.tone(Tone::Ink))
            .lines(1)
            .min_w(0.0)
            .grow(1.0),
        control,
    ])
    .gap(t.rhythm().group)
    .align(Align::Center)
    .min_h(t.size.control)
}
