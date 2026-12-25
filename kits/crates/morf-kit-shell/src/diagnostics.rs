//! Diagnostics & issue-reporting surface: optional live audio/frame metrics, scrollable activity
//! log, Copy SysInfo with unified 1.5s [`CopyFlash`] latch, and configurable report targets
//! (`None`, `GitHubIssue`, `HttpsEndpoint`).

use std::borrow::Cow;
use std::fmt::Write as _;
use std::time::Instant;

use morf::Ui;
use morf::prelude::{A11y, Align, El, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, dot, ink_text, rule};
use morf_kit_controls::{Variant, button, close_btn};

use morf_kit::behavior::escape_consumed;

use crate::{CopyFlash, diagnostics_opt_out_row, escape_pressed, modal_card, part};

/// Destination for submitting a diagnostics report or bug issue.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ReportTarget {
    /// Hide the report/issue button (copy-only diagnostics).
    #[default]
    None,
    /// Open a pre-filled GitHub issue URL in the user's browser.
    GitHubIssue {
        repo_url: String,
        label: Option<String>,
    },
    /// Submit a diagnostics payload to an HTTPS endpoint.
    HttpsEndpoint { url: String, label: Option<String> },
}

/// Optional runtime performance metrics displayed in the diagnostics header.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DiagnosticsMetrics {
    pub cpu_pct: Option<f32>,
    pub peak_pct: Option<f32>,
    pub voices: Option<u32>,
    pub xruns: Option<u64>,
    pub frame_p50_ms: Option<f32>,
    pub frame_p95_ms: Option<f32>,
    pub frame_p99_ms: Option<f32>,
}

/// Severity level for an [`ActivityItem`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ActivitySeverity {
    #[default]
    Info,
    Warning,
    Error,
}

impl ActivitySeverity {
    const fn tone(self) -> Tone {
        match self {
            Self::Info => Tone::Dim,
            Self::Warning => Tone::Warning,
            Self::Error => Tone::Danger,
        }
    }

    const fn tag(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERR",
        }
    }
}

/// A single entry in the diagnostics activity log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityItem {
    pub timestamp: String,
    pub severity: ActivitySeverity,
    pub message: String,
}

impl ActivityItem {
    /// Creates a timestamped activity log entry.
    #[must_use]
    pub fn new(
        timestamp: impl Into<String>,
        severity: ActivitySeverity,
        message: impl Into<String>,
    ) -> Self {
        Self {
            timestamp: timestamp.into(),
            severity,
            message: message.into(),
        }
    }
}

/// Configuration for [`diagnostics_panel`].
#[derive(Debug, Clone)]
pub struct DiagnosticsSpec<'a> {
    pub id: &'a str,
    pub sys_info: &'a str,
    pub metrics: &'a DiagnosticsMetrics,
    pub activity: &'a [ActivityItem],
    pub report_target: &'a ReportTarget,
}

/// Builder for a framed Diagnostics modal card combining optional opt-out toggle,
/// [`diagnostics_panel`], and [`modal_card`].
#[derive(Debug)]
#[must_use]
pub struct DiagnosticsModal<'a> {
    id: &'a str,
    card_id: Option<&'a str>,
    title: &'a str,
    enabled: Option<&'a mut bool>,
    sys_info: String,
    metrics: DiagnosticsMetrics,
    activity: Cow<'a, [ActivityItem]>,
    report_target: ReportTarget,
    close_button: bool,
    max_w: Option<f32>,
    max_h: Option<f32>,
}

impl<'a> DiagnosticsModal<'a> {
    /// Creates a Diagnostics modal builder with title, optional opt-out toggle, and activity log.
    pub fn new(
        title: &'a str,
        enabled: Option<&'a mut bool>,
        activity: impl Into<Cow<'a, [ActivityItem]>>,
    ) -> Self {
        Self {
            id: "diag",
            card_id: None,
            title,
            enabled,
            sys_info: String::new(),
            metrics: DiagnosticsMetrics::default(),
            activity: activity.into(),
            report_target: ReportTarget::None,
            close_button: false,
            max_w: None,
            max_h: None,
        }
    }

    /// Overrides the inner [`diagnostics_panel`] element id (defaults to `"diag"`).
    pub fn id(mut self, id: &'a str) -> Self {
        self.id = id;
        self
    }

    /// Overrides the outer [`modal_card`] id (defaults to `"{id}.modal"`).
    pub fn card_id(mut self, card_id: &'a str) -> Self {
        self.card_id = Some(card_id);
        self
    }

    /// Sets the plain-text system info string included in clipboard and issue reports.
    pub fn sys_info(mut self, sys_info: impl Into<String>) -> Self {
        self.sys_info = sys_info.into();
        self
    }

    /// Sets the optional performance metrics displayed in the header row.
    pub fn metrics(mut self, metrics: DiagnosticsMetrics) -> Self {
        self.metrics = metrics;
        self
    }

    /// Sets the optional issue/report submission target.
    pub fn report_target(mut self, target: ReportTarget) -> Self {
        self.report_target = target;
        self
    }

    /// Displays a `"Close"` button in the modal header row.
    pub fn close_button(mut self) -> Self {
        self.close_button = true;
        self
    }

    /// Overrides the modal card maximum width and height.
    pub fn size(mut self, max_w: f32, max_h: f32) -> Self {
        self.max_w = Some(max_w);
        self.max_h = Some(max_h);
        self
    }

    /// Renders this Diagnostics modal by delegating to [`diagnostics_modal`].
    pub fn show(
        self,
        ui: &mut Ui,
        t: &Tokens,
        state: &mut DiagnosticsState,
    ) -> DiagnosticsModalOutput {
        diagnostics_modal(ui, t, state, self)
    }
}

/// Output of [`diagnostics_modal`] for the current frame.
#[derive(Debug, Clone)]
pub struct DiagnosticsModalOutput {
    pub el: El,
    pub open: bool,
    pub action: Option<DiagnosticsAction>,
    pub diagnostics_toggled: Option<bool>,
}

/// Renders a framed Diagnostics modal card wrapping [`diagnostics_panel`] and an optional
/// anonymous diagnostics opt-out toggle row.
pub fn diagnostics_modal(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut DiagnosticsState,
    modal: DiagnosticsModal<'_>,
) -> DiagnosticsModalOutput {
    let card_id = modal
        .card_id
        .map_or_else(|| format!("{}.modal", modal.id), str::to_owned);
    let (close_el, close_hit) = if modal.close_button {
        let close_id = format!("{card_id}.close");
        let (btn, hit) = close_btn(ui, t, &close_id);
        (Some(btn), hit)
    } else {
        (None, false)
    };
    let open = !(close_hit || (escape_pressed(ui) && !escape_consumed(ui)));

    let mut body_parts: Vec<El> = Vec::with_capacity(2);
    let mut diagnostics_toggled = None;
    if let Some(enabled) = modal.enabled {
        let toggle_id = format!("{}.enabled", modal.id);
        let (toggle_row, toggled) = diagnostics_opt_out_row(ui, t, &toggle_id, enabled);
        diagnostics_toggled = toggled;
        body_parts.push(toggle_row);
    }

    let spec = DiagnosticsSpec {
        id: modal.id,
        sys_info: &modal.sys_info,
        metrics: &modal.metrics,
        activity: &modal.activity,
        report_target: &modal.report_target,
    };
    let panel_out = diagnostics_panel(ui, t, state, &spec);
    body_parts.push(panel_out.el);

    let body = if body_parts.len() == 1 {
        body_parts.pop().expect("single body part present")
    } else {
        col(body_parts)
            .gap(t.space.m)
            .align(Align::Stretch)
            .min_h(0.0)
            .grow(1.0)
    };

    let max_w = modal.max_w.unwrap_or(t.text.body * 44.0);
    let max_h = modal.max_h.unwrap_or(t.text.body * 34.0);
    let el = modal_card(t, &card_id, modal.title, close_el, body, max_w, max_h);

    DiagnosticsModalOutput {
        el,
        open,
        action: panel_out.action,
        diagnostics_toggled,
    }
}

/// Persistent UI state for [`diagnostics_panel`].
#[derive(Debug, Clone, Default)]
pub struct DiagnosticsState {
    flash: CopyFlash,
}

impl DiagnosticsState {
    /// Returns `true` while the 1.5s `"Copied"` confirmation latch is active.
    #[must_use]
    pub fn is_copied(&self) -> bool {
        self.flash.active()
    }

    /// Expiry instant if the 1.5s `"Copied"` latch is currently active.
    #[must_use]
    pub fn expires_at(&self) -> Option<Instant> {
        self.flash.expires_at()
    }

    /// Activates the 1.5s `"Copied"` confirmation latch.
    pub fn mark_copied(&mut self) {
        self.flash.mark();
    }

    /// Clears the copy latch.
    pub fn reset(&mut self) {
        self.flash.clear();
    }
}

/// Action emitted by [`diagnostics_panel`] when the user triggers an export or report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticsAction {
    CopySysInfo(String),
    OpenIssue { url: String, body: String },
    SubmitReport { url: String, payload: String },
}

/// Output of [`diagnostics_panel`] for the current frame.
#[derive(Debug, Clone)]
pub struct DiagnosticsOutput {
    pub el: El,
    pub action: Option<DiagnosticsAction>,
}

/// Formats system info, populated metrics, and activity entries into a plain-text report.
#[must_use]
pub fn format_diagnostics_report(spec: &DiagnosticsSpec<'_>) -> String {
    let mut out = String::new();
    if !spec.sys_info.trim().is_empty() {
        out.push_str(spec.sys_info.trim());
    }
    let m = spec.metrics;
    let mut metrics = Vec::new();
    if let Some(v) = m.cpu_pct {
        metrics.push(format!("CPU: {v:.1}%"));
    }
    if let Some(v) = m.peak_pct {
        metrics.push(format!("Peak: {v:.1}%"));
    }
    if let Some(v) = m.voices {
        metrics.push(format!("Voices: {v}"));
    }
    if let Some(v) = m.xruns {
        metrics.push(format!("XRuns: {v}"));
    }
    if let Some(v) = m.frame_p50_ms {
        metrics.push(format!("p50: {v:.2} ms"));
    }
    if let Some(v) = m.frame_p95_ms {
        metrics.push(format!("p95: {v:.2} ms"));
    }
    if let Some(v) = m.frame_p99_ms {
        metrics.push(format!("p99: {v:.2} ms"));
    }
    if !metrics.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        let _ = write!(out, "Metrics: {}", metrics.join(" | "));
    }
    if !spec.activity.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("Activity:");
        for item in spec.activity {
            let _ = write!(
                out,
                "\n[{}] {} {}",
                item.timestamp,
                item.severity.tag(),
                item.message
            );
        }
    }
    out
}

fn metric_tile(t: &Tokens, label: &str, value: String, tone: Tone) -> El {
    col([
        ink_text(t, label, Type::Micro, Face::Body, t.tone(Tone::Dim)).lines(1),
        ink_text(t, value, Type::Body, Face::Mono, t.tone(tone)).lines(1),
    ])
    .align(Align::Stretch)
    .pad((t.space.s, t.space.xs))
    .gap(t.space.hair)
    .radius(t.chrome.field.radius)
    .fill(t.tone(Tone::Raised))
    .grow(1.0)
    .min_w(0.0)
}

/// Renders a Diagnostics panel with optional live metrics, a scrollable activity log, a
/// Copy SysInfo action, and an optional issue/report target button.
pub fn diagnostics_panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut DiagnosticsState,
    spec: &DiagnosticsSpec<'_>,
) -> DiagnosticsOutput {
    let mut sections: Vec<El> = Vec::new();
    let m = spec.metrics;
    let mut tiles: Vec<El> = Vec::new();
    if let Some(cpu) = m.cpu_pct {
        let tone = if cpu >= 85.0 {
            Tone::Danger
        } else if cpu >= 65.0 {
            Tone::Warning
        } else {
            Tone::Ink
        };
        tiles.push(metric_tile(t, "CPU", format!("{cpu:.1}%"), tone));
    }
    if let Some(peak) = m.peak_pct {
        tiles.push(metric_tile(t, "Peak", format!("{peak:.1}%"), Tone::Ink));
    }
    if let Some(voices) = m.voices {
        tiles.push(metric_tile(t, "Voices", voices.to_string(), Tone::Ink));
    }
    if let Some(xruns) = m.xruns {
        let tone = if xruns > 0 {
            Tone::Danger
        } else {
            Tone::Success
        };
        tiles.push(metric_tile(t, "XRuns", xruns.to_string(), tone));
    }
    if let Some(p50) = m.frame_p50_ms {
        tiles.push(metric_tile(
            t,
            "Frame p50",
            format!("{p50:.1}ms"),
            Tone::Ink,
        ));
    }
    if let Some(p95) = m.frame_p95_ms {
        tiles.push(metric_tile(
            t,
            "Frame p95",
            format!("{p95:.1}ms"),
            Tone::Ink,
        ));
    }
    if let Some(p99) = m.frame_p99_ms {
        tiles.push(metric_tile(
            t,
            "Frame p99",
            format!("{p99:.1}ms"),
            Tone::Ink,
        ));
    }
    if !tiles.is_empty() {
        sections.push(part(
            t,
            "Performance",
            row(tiles).gap(t.space.s).align(Align::Stretch),
        ));
    }

    let activity_el = if spec.activity.is_empty() {
        ink_text(
            t,
            "No activity recorded yet.",
            Type::Caption,
            Face::Body,
            t.tone(Tone::Dim),
        )
    } else {
        let rows: Vec<El> = spec
            .activity
            .iter()
            .map(|item| {
                row([
                    dot(t, item.severity.tone()),
                    ink_text(
                        t,
                        &item.timestamp,
                        Type::Micro,
                        Face::Mono,
                        t.tone(Tone::Dim),
                    )
                    .lines(1)
                    .min_w(t.text.body * 4.0)
                    .shrink(0.0),
                    ink_text(
                        t,
                        &item.message,
                        Type::Caption,
                        Face::Body,
                        t.tone(Tone::Ink),
                    )
                    .lines(2)
                    .min_w(0.0)
                    .grow(1.0),
                ])
                .gap(t.space.xs)
                .align(Align::Center)
            })
            .collect();
        col(rows).gap(t.space.xxs).align(Align::Stretch)
    };

    let activity_scroll = col([activity_el])
        .align(Align::Stretch)
        .scroll()
        .id(format!("{}.activity", spec.id))
        .min_h(0.0)
        .grow(1.0);
    sections.push(part(t, "Activity", activity_scroll).min_h(0.0).grow(1.0));
    sections.push(rule(t));

    let mut action: Option<DiagnosticsAction> = None;
    let copy_id = format!("{}.copy_sysinfo", spec.id);
    if activated(ui, &copy_id) {
        let report = format_diagnostics_report(spec);
        ui.set_clipboard(report.clone());
        state.mark_copied();
        action = Some(DiagnosticsAction::CopySysInfo(report));
    }
    let copied = state.flash.poll_active(ui);
    let copy_label = if copied { "Copied" } else { "Copy SysInfo" };
    let copy_b = button(ui, t, &copy_id, copy_label)
        .label(copy_label)
        .variant(Variant::Soft)
        .tone(if copied { Tone::Success } else { Tone::Accent });

    let mut actions_row = vec![copy_b.el(), spacer()];
    match spec.report_target {
        ReportTarget::None => {}
        ReportTarget::GitHubIssue { repo_url, label } => {
            let btn_id = format!("{}.report", spec.id);
            let text = label.as_deref().unwrap_or("Open Issue");
            let b = button(ui, t, &btn_id, text)
                .label(text)
                .variant(Variant::Solid);
            if b.clicked() {
                let base = repo_url.trim_end_matches('/');
                action = Some(DiagnosticsAction::OpenIssue {
                    url: format!("{base}/issues/new"),
                    body: format_diagnostics_report(spec),
                });
            }
            actions_row.push(b.el());
        }
        ReportTarget::HttpsEndpoint { url, label } => {
            let btn_id = format!("{}.report", spec.id);
            let text = label.as_deref().unwrap_or("Submit Report");
            let b = button(ui, t, &btn_id, text)
                .label(text)
                .variant(Variant::Solid);
            if b.clicked() {
                action = Some(DiagnosticsAction::SubmitReport {
                    url: url.clone(),
                    payload: format_diagnostics_report(spec),
                });
            }
            actions_row.push(b.el());
        }
    }
    sections.push(row(actions_row).gap(t.space.s).align(Align::Center));

    let el = col(sections)
        .gap(t.space.l)
        .align(Align::Stretch)
        .min_h(0.0)
        .grow(1.0)
        .a11y(A11y::new("Diagnostics", "region"))
        .id(spec.id);

    DiagnosticsOutput { el, action }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::Input;
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn format_diagnostics_report_collects_sysinfo_metrics_and_activity() {
        let metrics = DiagnosticsMetrics {
            cpu_pct: Some(12.5),
            peak_pct: Some(24.0),
            voices: Some(8),
            xruns: Some(1),
            frame_p50_ms: Some(2.1),
            frame_p95_ms: None,
            frame_p99_ms: Some(6.4),
        };
        let activity = [ActivityItem {
            timestamp: "12:00:01".into(),
            severity: ActivitySeverity::Warning,
            message: "Buffer underrun".into(),
        }];
        let spec = DiagnosticsSpec {
            id: "diag",
            sys_info: "App 1.0 | Linux x86_64",
            metrics: &metrics,
            activity: &activity,
            report_target: &ReportTarget::None,
        };
        let report = format_diagnostics_report(&spec);
        assert!(report.contains("App 1.0 | Linux x86_64"));
        assert!(report.contains("CPU: 12.5%"));
        assert!(report.contains("XRuns: 1"));
        assert!(report.contains("p99: 6.40 ms"));
        assert!(report.contains("[12:00:01] WARN Buffer underrun"));
    }

    #[test]
    fn diagnostics_panel_emits_copy_and_report_actions() {
        let tokens = Tokens::default();
        let metrics = DiagnosticsMetrics {
            cpu_pct: Some(18.0),
            voices: Some(4),
            ..DiagnosticsMetrics::default()
        };
        let target = ReportTarget::GitHubIssue {
            repo_url: "https://github.com/example/plugin".into(),
            label: None,
        };
        let spec = DiagnosticsSpec {
            id: "diag",
            sys_info: "Plugin 2.0",
            metrics: &metrics,
            activity: &[],
            report_target: &target,
        };
        let mut state = DiagnosticsState::default();
        let mut bench = Bench::new((640.0, 400.0));
        let mut last_action = None;

        let step = |ui: &mut Ui,
                    state: &mut DiagnosticsState,
                    last_action: &mut Option<DiagnosticsAction>| {
            let out = diagnostics_panel(ui, &tokens, state, &spec);
            *last_action = out.action;
            out.el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        let copy_pos = centre(bench.rect("diag.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        assert!(matches!(
            last_action,
            Some(DiagnosticsAction::CopySysInfo(_))
        ));
        assert!(state.is_copied());

        let report_pos = centre(bench.rect("diag.report"));
        bench.click(report_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        assert!(matches!(
            last_action,
            Some(DiagnosticsAction::OpenIssue { ref url, .. })
                if url == "https://github.com/example/plugin/issues/new"
        ));
    }

    #[test]
    fn diagnostics_modal_wraps_card_toggle_and_close() {
        let tokens = Tokens::default();
        let activity = [ActivityItem::new(
            "12:00:00",
            ActivitySeverity::Info,
            "Initialized",
        )];
        let mut enabled = true;
        let mut state = DiagnosticsState::default();
        let mut toggled = None;
        let mut still_open = true;
        let mut last_action = None;
        let mut bench = Bench::new((760.0, 560.0));

        let step = |ui: &mut Ui,
                    enabled: &mut bool,
                    state: &mut DiagnosticsState,
                    toggled: &mut Option<bool>,
                    still_open: &mut bool,
                    last_action: &mut Option<DiagnosticsAction>| {
            let out = DiagnosticsModal::new("Diagnostics", Some(enabled), &activity)
                .sys_info("Plugin 1.0")
                .close_button()
                .show(ui, &tokens, state);
            *toggled = out.diagnostics_toggled;
            *still_open = out.open;
            *last_action = out.action;
            out.el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(
                ui,
                &mut enabled,
                &mut state,
                &mut toggled,
                &mut still_open,
                &mut last_action,
            )
        });
        assert!(bench.rect("diag.modal").w > 0.0);
        assert!(still_open);
        assert_eq!(toggled, None);

        let toggle_pos = centre(bench.rect("diag.enabled"));
        bench.click(toggle_pos, &mut |ui| {
            step(
                ui,
                &mut enabled,
                &mut state,
                &mut toggled,
                &mut still_open,
                &mut last_action,
            )
        });
        assert!(!enabled);
        assert_eq!(toggled, Some(false));

        let copy_pos = centre(bench.rect("diag.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| {
            step(
                ui,
                &mut enabled,
                &mut state,
                &mut toggled,
                &mut still_open,
                &mut last_action,
            )
        });
        assert!(matches!(
            last_action,
            Some(DiagnosticsAction::CopySysInfo(_))
        ));

        let close_pos = centre(bench.rect("diag.modal.close"));
        bench.click(close_pos, &mut |ui| {
            step(
                ui,
                &mut enabled,
                &mut state,
                &mut toggled,
                &mut still_open,
                &mut last_action,
            )
        });
        assert!(!still_open);
    }
}
