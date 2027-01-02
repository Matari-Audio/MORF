//! Diagnostics & issue-reporting surface: optional live audio/frame metrics, auto-enriched
//! live runtime diagnostics telemetry, scrollable activity log, Copy Diagnostics with unified
//! 1.5s [`CopyFlash`] latch, Open Logs, and configurable report targets (`None`, `GitHubIssue`,
//! `HttpsEndpoint`).

use std::borrow::Cow;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::time::Instant;

use moose_core::diagnostics::{
    Breadcrumb, GpuErrorRecord, LiveDiagnosticsSnapshot, UiNeverVisibleRecord,
};
use morf::Ui;
use morf::prelude::{A11y, Align, El, block, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, dot, ink_text, rule};
use morf_kit_controls::{Variant, button, close_btn};

use morf_kit::behavior::escape_consumed;

use crate::{CopyFeedback, CopyFlash, diagnostics_opt_out_row, escape_pressed, modal_card, part};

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
/// [`diagnostics_panel`], live runtime diagnostics enrichment, and [`modal_card`].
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
    live_runtime: bool,
    snapshot: Option<Box<LiveDiagnosticsSnapshot>>,
}

impl<'a> DiagnosticsModal<'a> {
    /// Creates a Diagnostics modal builder with title, optional opt-out toggle, and activity log.
    ///
    /// Live runtime telemetry from [`moose_core::diagnostics::live_snapshot`] is enabled by
    /// default and can be disabled with [`Self::live_runtime`] or overridden with
    /// [`Self::snapshot`].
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
            live_runtime: true,
            snapshot: None,
        }
    }

    /// Creates a zero-boilerplate Diagnostics modal automatically enriched by the active
    /// runtime diagnostics session.
    pub fn global(title: &'a str) -> Self {
        Self::new(title, None, &[])
    }

    /// Controls whether live runtime telemetry from [`moose_core::diagnostics::live_snapshot`]
    /// is automatically merged into the panel (defaults to `true`).
    pub fn live_runtime(mut self, enabled: bool) -> Self {
        self.live_runtime = enabled;
        self
    }

    /// Supplies an explicit [`LiveDiagnosticsSnapshot`] override instead of reading the active
    /// runtime session (useful for deterministic tests and visual rendering).
    pub fn snapshot(mut self, snapshot: LiveDiagnosticsSnapshot) -> Self {
        self.snapshot = Some(Box::new(snapshot));
        self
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

    let live = modal.snapshot.or_else(|| {
        modal
            .live_runtime
            .then(moose_core::diagnostics::live_snapshot)
            .flatten()
            .map(Box::new)
    });

    let mut metrics = modal.metrics;
    if let Some(perf) = live.as_deref().and_then(|s| s.audio_perf.as_ref()) {
        if metrics.cpu_pct.is_none() {
            metrics.cpu_pct = Some(perf.cpu_pct);
        }
        if metrics.peak_pct.is_none() {
            metrics.peak_pct = Some(perf.peak_pct);
        }
        if metrics.xruns.is_none() {
            metrics.xruns = Some(perf.xruns);
        }
    }

    let spec = DiagnosticsSpec {
        id: modal.id,
        sys_info: &modal.sys_info,
        metrics: &metrics,
        activity: &modal.activity,
        report_target: &modal.report_target,
    };
    let panel_out = render_diagnostics_panel(ui, t, state, &spec, live.as_deref());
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

    /// Returns `true` while the 1.5s clipboard write failure latch is active.
    #[must_use]
    pub fn is_copy_failed(&self) -> bool {
        self.flash.failed()
    }

    /// Returns `true` while a queued clipboard write is awaiting host acknowledgement.
    #[must_use]
    pub const fn is_copy_pending(&self) -> bool {
        self.flash.is_pending()
    }

    /// Expiry instant if the 1.5s copy feedback latch is currently active.
    #[must_use]
    pub fn expires_at(&self) -> Option<Instant> {
        self.flash.expires_at()
    }

    /// Queues `text` to the OS clipboard on `ui` and tracks its exclusive write acknowledgement.
    pub fn write_clipboard(&mut self, ui: &mut Ui, text: impl Into<String>) {
        self.flash.write(ui, text);
    }

    /// Marks a clipboard write with `token` as queued and awaiting native write confirmation.
    pub fn begin_copy(&mut self, token: morf_kit::ClipboardWriteToken) {
        self.flash.begin_write(token);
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

/// Action emitted by [`diagnostics_panel`] when the user triggers an export, log folder open,
/// or report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiagnosticsAction {
    CopySysInfo(String),
    OpenLogs(PathBuf),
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
    format_diagnostics_report_with_live(spec, None)
}

fn format_diagnostics_report_with_live(
    spec: &DiagnosticsSpec<'_>,
    live: Option<&LiveDiagnosticsSnapshot>,
) -> String {
    let mut out = String::new();
    if let Some(snapshot) = live {
        let summary = snapshot.format_summary();
        let trimmed = summary.trim_end();
        if !trimmed.is_empty() {
            out.push_str(trimmed);
        }
    }
    if !spec.sys_info.trim().is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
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

fn format_sample_rate(hz: u32) -> String {
    if hz.is_multiple_of(1000) {
        format!("{} kHz", hz / 1000)
    } else if hz.is_multiple_of(100) {
        format!("{}.{} kHz", hz / 1000, (hz % 1000) / 100)
    } else {
        format!("{hz} Hz")
    }
}

fn format_u64_grouped(mut n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    let mut groups = Vec::new();
    while n >= 1_000 {
        groups.push(format!("{:03}", n % 1_000));
        n /= 1_000;
    }
    groups.push(n.to_string());
    groups.reverse();
    groups.join(",")
}

fn format_host_audio_summary(live: &LiveDiagnosticsSnapshot) -> String {
    let mut items: Vec<String> = Vec::with_capacity(4);
    if !live.format.trim().is_empty() {
        items.push(live.format.trim().to_owned());
    }
    if !live.host_name.trim().is_empty() {
        items.push(live.host_name.trim().to_owned());
    }
    if let Some(perf) = &live.audio_perf {
        let block = if perf.last_block_size > 0 {
            perf.last_block_size
        } else {
            perf.max_block_size
        };
        match (perf.sample_rate_hz > 0, block > 0) {
            (true, true) => {
                items.push(format!(
                    "{} / {block} smp",
                    format_sample_rate(perf.sample_rate_hz)
                ));
            }
            (true, false) => items.push(format_sample_rate(perf.sample_rate_hz)),
            (false, true) => items.push(format!("{block} smp")),
            (false, false) => {}
        }
    }
    if live.blocks_done > 0 {
        items.push(format!("{} blocks", format_u64_grouped(live.blocks_done)));
    }
    items.join(" · ")
}

fn is_software_graphics(live: &LiveDiagnosticsSnapshot) -> bool {
    let backend = live.gpu_backend.to_ascii_lowercase();
    if backend.contains("cpu") || backend.contains("software") {
        return true;
    }
    let swapchain = live.swapchain_mode.to_ascii_lowercase();
    if swapchain.contains("software") || swapchain.contains("cpu") {
        return true;
    }
    let adapter = live.gpu_adapter.to_ascii_lowercase();
    adapter.contains("warp")
        || adapter.contains("llvmpipe")
        || adapter.contains("lavapipe")
        || adapter.contains("swiftshader")
        || adapter.contains("microsoft basic render")
}

fn graphics_tone(live: &LiveDiagnosticsSnapshot) -> Tone {
    if is_software_graphics(live) {
        Tone::Warning
    } else {
        Tone::Ink
    }
}

fn diagnostics_status_summary(live: &LiveDiagnosticsSnapshot) -> (Tone, Tone, String) {
    if !live.endpoint_configured {
        return (
            Tone::Dim,
            Tone::Dim,
            "Auto-upload: Not configured".to_owned(),
        );
    }
    if !live.auto_upload_enabled {
        return (
            Tone::Dim,
            Tone::Dim,
            format!(
                "Auto-upload: Off · {} pending · {} sent",
                live.pending_reports, live.submitted_reports
            ),
        );
    }
    let dot_tone = if live.pending_reports > 0 {
        Tone::Dim
    } else {
        Tone::Success
    };
    (
        dot_tone,
        Tone::Dim,
        format!(
            "Auto-upload: On · {} pending · {} sent",
            live.pending_reports, live.submitted_reports
        ),
    )
}

fn format_graphics_summary(live: &LiveDiagnosticsSnapshot) -> String {
    let mut items: Vec<String> = Vec::with_capacity(6);
    if !live.gpu_backend.trim().is_empty() {
        items.push(live.gpu_backend.trim().to_owned());
    }
    if !live.gpu_adapter.trim().is_empty() {
        items.push(live.gpu_adapter.trim().to_owned());
    }
    if !live.swapchain_mode.trim().is_empty() {
        items.push(live.swapchain_mode.trim().to_owned());
    }
    if live.display_hz > 0 {
        items.push(format!("{} Hz", live.display_hz));
    }
    if live.display_scale_pct > 0 {
        items.push(format!("{}%", live.display_scale_pct));
    }
    if !live.pacer_mode.trim().is_empty() {
        items.push(live.pacer_mode.trim().to_owned());
    }
    items.join(" · ")
}

fn format_gpu_error_summary(err: &GpuErrorRecord) -> String {
    let mut items: Vec<String> = Vec::with_capacity(5);
    if !err.stage.trim().is_empty() {
        items.push(err.stage.trim().to_owned());
    }
    let call_or_domain = match (err.domain.trim(), err.api_call.trim()) {
        ("", "") => String::new(),
        (d, "") => d.to_owned(),
        ("", a) => a.to_owned(),
        (d, a) => format!("{d}/{a}"),
    };
    match (!call_or_domain.is_empty(), err.code != 0) {
        (true, true) => items.push(format!("{call_or_domain} ({})", err.code)),
        (true, false) => items.push(call_or_domain),
        (false, true) => items.push(format!("code {}", err.code)),
        (false, false) => {}
    }
    if !err.action.trim().is_empty() {
        items.push(err.action.trim().to_owned());
    }
    if !err.message.trim().is_empty() {
        items.push(err.message.trim().to_owned());
    }
    if items.is_empty() {
        "GPU failure recorded".to_owned()
    } else {
        items.join(" · ")
    }
}

fn format_ui_never_visible_summary(uv: &UiNeverVisibleRecord) -> String {
    let mut items: Vec<String> = Vec::with_capacity(5);
    if !uv.reason.trim().is_empty() {
        items.push(uv.reason.trim().to_owned());
    }
    if !uv.backend.trim().is_empty() {
        items.push(uv.backend.trim().to_owned());
    }
    if uv.open_ms > 0 {
        items.push(format!("{} ms", uv.open_ms));
    }
    if uv.view_w > 0 || uv.view_h > 0 {
        items.push(format!("view {}x{}", uv.view_w, uv.view_h));
    }
    if uv.drawable_w > 0 || uv.drawable_h > 0 || (uv.view_w > 0 && uv.view_h > 0) {
        items.push(format!("drawable {}x{}", uv.drawable_w, uv.drawable_h));
    }
    if items.is_empty() {
        "Editor opened without presenting a visible frame".to_owned()
    } else {
        items.join(" · ")
    }
}

fn format_breadcrumb_ts(ts_ms: u64) -> String {
    if ts_ms == 0 {
        return "--:--:--".to_owned();
    }
    let secs = ts_ms / 1_000;
    let h = (secs / 3_600) % 24;
    let m = (secs / 60) % 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

fn breadcrumb_severity(milestone: &str) -> ActivitySeverity {
    let lower = milestone.to_ascii_lowercase();
    if lower.starts_with("hang_recovered") {
        ActivitySeverity::Warning
    } else if lower.starts_with("gpu_failure")
        || lower.starts_with("gpu_error")
        || lower.starts_with("panic")
        || lower.starts_with("hang")
        || lower.starts_with("error")
        || lower.starts_with("ui_never_visible")
        || lower.starts_with("ui.never_visible")
    {
        ActivitySeverity::Error
    } else if lower.starts_with("software")
        || lower.starts_with("fallback")
        || lower == "repeated_idle_visit"
    {
        ActivitySeverity::Warning
    } else {
        ActivitySeverity::Info
    }
}

fn breadcrumb_to_activity(bc: &Breadcrumb) -> ActivityItem {
    let detail = bc.detail.trim();
    let message = if detail.is_empty() {
        bc.milestone.clone()
    } else {
        format!("{}: {detail}", bc.milestone)
    };
    ActivityItem {
        timestamp: format_breadcrumb_ts(bc.ts_ms),
        severity: breadcrumb_severity(&bc.milestone),
        message,
    }
}

fn merge_activity_items<'a>(
    plugin_activity: &'a [ActivityItem],
    live: Option<&LiveDiagnosticsSnapshot>,
) -> Cow<'a, [ActivityItem]> {
    let Some(snapshot) = live else {
        return Cow::Borrowed(plugin_activity);
    };
    if snapshot.breadcrumbs.is_empty() {
        return Cow::Borrowed(plugin_activity);
    }
    let mut merged = Vec::with_capacity(plugin_activity.len() + snapshot.breadcrumbs.len());
    merged.extend_from_slice(plugin_activity);
    for bc in &snapshot.breadcrumbs {
        let item = breadcrumb_to_activity(bc);
        let duplicate_of_prev = merged
            .last()
            .is_some_and(|prev| prev.severity == item.severity && prev.message == item.message);
        let duplicate_of_plugin = plugin_activity
            .iter()
            .any(|existing| existing.message == item.message);
        if !duplicate_of_prev && !duplicate_of_plugin {
            merged.push(item);
        }
    }
    Cow::Owned(merged)
}

fn runtime_kv_row(t: &Tokens, label: &str, value: &str, value_tone: Tone) -> El {
    row([
        ink_text(t, label, Type::Micro, Face::Body, t.tone(Tone::Dim))
            .lines(1)
            .min_w(t.text.body * 4.5)
            .shrink(0.0),
        ink_text(t, value, Type::Micro, Face::Mono, t.tone(value_tone))
            .lines(2)
            .min_w(0.0)
            .grow(1.0),
    ])
    .gap(t.space.s)
    .align(Align::Start)
}

fn alert_callout(t: &Tokens, tone: Tone, title: &str, detail: &str) -> El {
    row([
        block(t.stroke.bold, t.size.line).fill(t.tone(tone)).fixed(),
        col([
            ink_text(t, title, Type::Micro, Face::Body, t.tone(tone)).lines(1),
            ink_text(t, detail, Type::Micro, Face::Mono, t.tone(Tone::Ink))
                .lines(2)
                .min_w(0.0),
        ])
        .gap(t.space.hair)
        .align(Align::Stretch)
        .min_w(0.0)
        .grow(1.0),
    ])
    .gap(t.space.s)
    .align(Align::Center)
    .pad((t.space.s, t.space.xs))
    .radius(t.chrome.field.radius)
    .fill(t.tone(Tone::Raised))
}

fn runtime_section(t: &Tokens, id: &str, live: &LiveDiagnosticsSnapshot) -> El {
    let mut rows: Vec<El> = Vec::with_capacity(5);

    let host_audio = format_host_audio_summary(live);
    if !host_audio.is_empty() {
        rows.push(
            runtime_kv_row(t, "Host", &host_audio, Tone::Ink).id(format!("{id}.runtime.host")),
        );
    }

    let graphics = format_graphics_summary(live);
    if !graphics.is_empty() {
        rows.push(
            runtime_kv_row(t, "Graphics", &graphics, graphics_tone(live))
                .id(format!("{id}.runtime.graphics")),
        );
    }

    if let Some(err) = &live.gpu_error {
        let detail = format_gpu_error_summary(err);
        rows.push(
            alert_callout(t, Tone::Danger, "GPU Error", &detail)
                .id(format!("{id}.alert.gpu_error")),
        );
    }

    if let Some(uv) = &live.ui_never_visible {
        let detail = format_ui_never_visible_summary(uv);
        rows.push(
            alert_callout(t, Tone::Warning, "UI Visibility Warning", &detail)
                .id(format!("{id}.alert.ui_never_visible")),
        );
    }

    let (dot_tone, status_tone, status_text) = diagnostics_status_summary(live);
    rows.push(
        row([
            dot(t, dot_tone).fixed(),
            ink_text(t, status_text, Type::Micro, Face::Mono, t.tone(status_tone))
                .lines(1)
                .min_w(0.0)
                .grow(1.0),
        ])
        .gap(t.space.xs)
        .align(Align::Center)
        .id(format!("{id}.runtime.status")),
    );

    part(
        t,
        "Runtime",
        col(rows).gap(t.space.xs).align(Align::Stretch),
    )
    .id(format!("{id}.runtime"))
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
/// Copy Diagnostics action, and an optional issue/report target button.
pub fn diagnostics_panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut DiagnosticsState,
    spec: &DiagnosticsSpec<'_>,
) -> DiagnosticsOutput {
    render_diagnostics_panel(ui, t, state, spec, None)
}

/// Renders a Diagnostics panel enriched with an optional [`LiveDiagnosticsSnapshot`]
/// (runtime host and graphics summary, GPU/visibility alerts, auto-upload status, Open Logs
/// action, and merged session breadcrumbs).
pub fn diagnostics_panel_live(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut DiagnosticsState,
    spec: &DiagnosticsSpec<'_>,
    live: Option<&LiveDiagnosticsSnapshot>,
) -> DiagnosticsOutput {
    render_diagnostics_panel(ui, t, state, spec, live)
}

fn render_diagnostics_panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut DiagnosticsState,
    spec: &DiagnosticsSpec<'_>,
    live: Option<&LiveDiagnosticsSnapshot>,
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

    if let Some(snapshot) = live {
        sections.push(runtime_section(t, spec.id, snapshot));
    }

    let merged_activity = merge_activity_items(spec.activity, live);
    let activity_el = if merged_activity.is_empty() {
        ink_text(
            t,
            "No activity recorded yet.",
            Type::Caption,
            Face::Body,
            t.tone(Tone::Dim),
        )
    } else {
        let rows: Vec<El> = merged_activity
            .iter()
            .map(|item| {
                row([
                    dot(t, item.severity.tone()).fixed(),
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
        .scroll_y()
        .id(format!("{}.activity", spec.id))
        .min_h(0.0)
        .grow(1.0);
    sections.push(part(t, "Activity", activity_scroll).min_h(0.0).grow(1.0));
    sections.push(rule(t));

    let mut action: Option<DiagnosticsAction> = None;
    let copy_id = format!("{}.copy_sysinfo", spec.id);
    let mut feedback = state.flash.poll_feedback(ui);
    if activated(ui, &copy_id) {
        let report = format_diagnostics_report_with_live(spec, live);
        state.write_clipboard(ui, report.clone());
        feedback = CopyFeedback::Idle;
        action = Some(DiagnosticsAction::CopySysInfo(report));
    }
    let (copy_label, copy_tone) = match feedback {
        CopyFeedback::Copied => ("Copied", Tone::Success),
        CopyFeedback::Failed => ("Copy Failed", Tone::Danger),
        CopyFeedback::Idle => ("Copy Diagnostics", Tone::Accent),
    };
    let copy_b = button(ui, t, &copy_id, copy_label)
        .label(copy_label)
        .variant(Variant::Soft)
        .tone(copy_tone);

    let mut actions_row = vec![copy_b.el()];
    if let Some(log_dir) = live
        .map(|s| &s.log_dir)
        .filter(|dir| !dir.as_os_str().is_empty())
    {
        let open_logs_id = format!("{}.open_logs", spec.id);
        let open_logs_b = button(ui, t, &open_logs_id, "Open Logs")
            .label("Open Logs")
            .variant(Variant::Ghost);
        if open_logs_b.clicked() && action.is_none() {
            action = Some(DiagnosticsAction::OpenLogs(log_dir.clone()));
        }
        actions_row.push(open_logs_b.el());
    }
    actions_row.push(spacer());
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
                    body: format_diagnostics_report_with_live(spec, live),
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
                    payload: format_diagnostics_report_with_live(spec, live),
                });
            }
            actions_row.push(b.el());
        }
    }
    sections.push(row(actions_row).gap(t.space.s).align(Align::Center));

    let el = col(sections)
        .gap(t.space.m)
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
        // Confirmation must wait for native clipboard write acknowledgement.
        assert!(!state.is_copied());
        assert!(state.is_copy_pending());

        // Failed clipboard write must never show "Copied" and must surface honest failure feedback.
        bench.ui.acknowledge_clipboard_write(false);
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        assert!(!state.is_copied());
        assert!(state.is_copy_failed());
        assert!(!state.is_copy_pending());

        // Retry copy and acknowledge success -> "Copied" latch activates cleanly.
        bench.click(copy_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        assert!(!state.is_copied());
        assert!(!state.is_copy_failed());
        assert!(state.is_copy_pending());
        bench.ui.acknowledge_clipboard_write(true);
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        assert!(state.is_copied());
        assert!(!state.is_copy_failed());

        let report_pos = centre(bench.rect("diag.report"));
        bench.click(report_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        assert!(matches!(
            last_action,
            Some(DiagnosticsAction::OpenIssue { ref url, .. })
                if url == "https://github.com/example/plugin/issues/new"
        ));
    }

    #[test]
    fn copy_diagnostics_supersedes_pending_entry_cut_without_deleting_entry_text() {
        use morf::prelude::{Key, KeyPress, Mods};
        use morf_kit_entry::{EntryOpts, entry};

        let tokens = Tokens::default();
        let metrics = DiagnosticsMetrics::default();
        let spec = DiagnosticsSpec {
            id: "diag",
            sys_info: "Plugin 2.0",
            metrics: &metrics,
            activity: &[],
            report_target: &ReportTarget::None,
        };
        let mut diag_state = DiagnosticsState::default();
        let mut entry_val = "keep this text".to_owned();
        let mut bench = Bench::new((640.0, 440.0));
        let cmd = Mods {
            ctrl: !cfg!(target_os = "macos"),
            meta: cfg!(target_os = "macos"),
            ..Mods::default()
        };

        let step = |ui: &mut Ui, entry_val: &mut String, diag_state: &mut DiagnosticsState| {
            // Entry renders BEFORE diagnostics_panel in tree order, testing the worst-case steal
            // order when `ack(true)` arrives on the next frame.
            let e = entry(ui, &tokens, "note", entry_val, &EntryOpts::default()).el;
            let d = diagnostics_panel(ui, &tokens, diag_state, &spec).el;
            col([e, d]).align(Align::Stretch).full()
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut entry_val, &mut diag_state)
        });
        // Focus entry, select all, and start Cut (no ack yet).
        bench.ui.focus("note");
        bench.frame(
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('a'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut |ui| step(ui, &mut entry_val, &mut diag_state),
        );
        bench.frame(
            Input {
                keys: vec![KeyPress {
                    key: Key::Char('x'),
                    mods: cmd,
                }],
                ..Input::default()
            },
            &mut |ui| step(ui, &mut entry_val, &mut diag_state),
        );
        assert_eq!(entry_val, "keep this text");

        // Before Entry's cut ack arrives, user clicks "Copy Diagnostics" (superseding Entry).
        let copy_pos = centre(bench.rect("diag.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| {
            step(ui, &mut entry_val, &mut diag_state)
        });
        assert!(diag_state.is_copy_pending());

        // Host acknowledges Diagnostics' clipboard write -> Entry must NOT steal the ack or delete
        // its text, while Diagnostics confirms `"Copied"`.
        bench.ui.acknowledge_clipboard_write(true);
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut entry_val, &mut diag_state)
        });
        assert_eq!(
            entry_val, "keep this text",
            "superseded Entry cut must not delete text when Copy Diagnostics write succeeds"
        );
        assert!(
            diag_state.is_copied(),
            "Copy Diagnostics must receive its own write ack"
        );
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
                .live_runtime(false)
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

    fn sample_live_snapshot() -> LiveDiagnosticsSnapshot {
        use moose_core::diagnostics::{AudioPerfSummary, LiveAudioPerf};
        LiveDiagnosticsSnapshot {
            plugin_id: "com.example.synth".into(),
            plugin_name: "Test Synth".into(),
            plugin_version: "2.4.1".into(),
            git_sha: "abc1234".into(),
            monorepo_sha: String::new(),
            format: "CLAP".into(),
            host_name: "REAPER".into(),
            host_process: "reaper".into(),
            os: "macos".into(),
            os_version: "15.3".into(),
            cpu_arch: "aarch64".into(),
            cpu_model: "Apple M3 Max".into(),
            cpu_cores: 16,
            ram_mb: 65536,
            gpu_backend: "Metal".into(),
            gpu_adapter: "Apple M3 Max".into(),
            gpu_driver_version: "Metal 3.2".into(),
            gpu_vram_mb: 0,
            swapchain_mode: "Direct".into(),
            display_hz: 120,
            display_scale_pct: 200,
            pacer_mode: "CVDisplayLink".into(),
            last_milestone: "first_frame_present_ok".into(),
            gpu_error: Some(GpuErrorRecord {
                stage: "swapchain_attach".into(),
                api_call: "nextDrawable".into(),
                domain: "CAMetalLayer".into(),
                code: -1001,
                action: "retry_present".into(),
                message: "Surface transiently unavailable during resize".into(),
                ..GpuErrorRecord::default()
            }),
            ui_never_visible: None,
            blocks_done: 12_480,
            set_processing_count: 2,
            audio_perf: Some(LiveAudioPerf {
                summary: AudioPerfSummary::default(),
                cpu_pct: 14.2,
                peak_pct: 28.6,
                avg_block_us: 750.0,
                xruns: 1,
                sample_rate_hz: 48_000,
                last_block_size: 256,
                max_block_size: 512,
            }),
            auto_upload_enabled: true,
            endpoint_configured: true,
            log_dir: PathBuf::from("/tmp/example-plugin-diagnostics"),
            pending_reports: 1,
            submitted_reports: 4,
            breadcrumbs: vec![
                Breadcrumb {
                    ts_ms: 1_766_880_001_000,
                    milestone: "plugin_create".into(),
                    detail: String::new(),
                },
                Breadcrumb {
                    ts_ms: 1_766_880_002_000,
                    milestone: "gpu_device_ok".into(),
                    detail: "Metal / Apple M3 Max".into(),
                },
                Breadcrumb {
                    ts_ms: 1_766_880_003_000,
                    milestone: "software_render:resize_probe".into(),
                    detail: "transient fallback".into(),
                },
                Breadcrumb {
                    ts_ms: 1_766_880_004_000,
                    milestone: "gpu_failure:swapchain_attach".into(),
                    detail: "nextDrawable timeout".into(),
                },
                Breadcrumb {
                    ts_ms: 1_766_880_005_000,
                    milestone: "first_frame_present_ok".into(),
                    detail: "120Hz".into(),
                },
            ],
        }
    }

    #[test]
    fn global_modal_auto_enriches_from_active_session() {
        use moose_core::diagnostics::{
            AudioPerfTracker, Milestone, SessionGuard, SessionInfo, with_active_session,
        };
        use moose_core::info::HostFormat;
        use std::sync::Arc;

        let dir =
            std::env::temp_dir().join(format!("morf-kit-shell-live-diag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diagnostics root");

        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: "com.example.live".into(),
                plugin_name: "Live Test".into(),
                plugin_version: "1.2.3".into(),
                git_sha: "deadbee".into(),
                format: HostFormat::Clap,
                host_name: "TestHost".into(),
            },
        );
        let handle = guard.handle();
        let tracker = Arc::new(AudioPerfTracker::new());
        tracker.record_block_duration(std::time::Duration::from_micros(1_200), 256, 48_000.0);
        tracker.record_host_xrun();
        tracker.record_host_xrun();
        handle.attach_audio_perf(tracker);
        handle.record_gpu_info("Metal", "Test GPU", "1.0");
        handle.record_display_info("Direct", 120, 200);
        handle.record_pacer_mode("CVDisplayLink");
        handle.record_milestone(Milestone::FirstFramePresentOk, "visible");

        let expected_log_dir = handle.live_snapshot().log_dir;
        let expected_summary = handle.live_snapshot().format_summary();

        let tokens = Tokens::default();
        let mut state = DiagnosticsState::default();
        let mut last_action = None;
        let mut bench = Bench::new((520.0, 400.0));

        let step = |ui: &mut Ui,
                    state: &mut DiagnosticsState,
                    last_action: &mut Option<DiagnosticsAction>| {
            with_active_session(&handle, || {
                let out = DiagnosticsModal::global("Diagnostics")
                    .close_button()
                    .show(ui, &tokens, state);
                *last_action = out.action;
                out.el
            })
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        assert!(bench.rect("diag.runtime").h > 0.0);
        assert!(bench.rect("diag.runtime.host").h > 0.0);
        assert!(bench.rect("diag.runtime.graphics").h > 0.0);
        assert!(bench.rect("diag.runtime.status").h > 0.0);
        assert!(bench.rect("diag.open_logs").w > 0.0);

        let copy_pos = centre(bench.rect("diag.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        let copied = match last_action.take() {
            Some(DiagnosticsAction::CopySysInfo(text)) => text,
            other => panic!("expected CopySysInfo, got {other:?}"),
        };
        assert!(
            copied.contains(expected_summary.trim_end()),
            "copied report should contain live snapshot summary:\n{copied}"
        );
        assert!(
            copied.contains("CPU:") && copied.contains("Peak:") && copied.contains("XRuns: 2"),
            "copied report should include auto-filled audio perf metrics:\n{copied}"
        );

        let open_logs_pos = centre(bench.rect("diag.open_logs"));
        bench.click(open_logs_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        assert_eq!(
            last_action,
            Some(DiagnosticsAction::OpenLogs(expected_log_dir))
        );

        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plugin_supplied_metrics_are_not_overwritten_by_live_snapshot() {
        let tokens = Tokens::default();
        let snap = sample_live_snapshot();
        let mut state = DiagnosticsState::default();
        let mut last_action = None;
        let mut bench = Bench::new((520.0, 400.0));

        let step = |ui: &mut Ui,
                    state: &mut DiagnosticsState,
                    last_action: &mut Option<DiagnosticsAction>| {
            let out = DiagnosticsModal::new("Diagnostics", None, &[])
                .metrics(DiagnosticsMetrics {
                    cpu_pct: Some(42.5),
                    peak_pct: None,
                    voices: Some(12),
                    xruns: Some(9),
                    ..DiagnosticsMetrics::default()
                })
                .snapshot(snap.clone())
                .show(ui, &tokens, state);
            *last_action = out.action;
            out.el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        let copy_pos = centre(bench.rect("diag.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        let copied = match last_action {
            Some(DiagnosticsAction::CopySysInfo(text)) => text,
            other => panic!("expected CopySysInfo, got {other:?}"),
        };
        assert!(
            copied.contains("CPU: 42.5%"),
            "plugin cpu_pct must be preserved: {copied}"
        );
        assert!(
            copied.contains("Peak: 28.6%"),
            "missing peak_pct should auto-fill from snapshot: {copied}"
        );
        assert!(
            copied.contains("Voices: 12"),
            "plugin voices must be preserved: {copied}"
        );
        assert!(
            copied.contains("XRuns: 9"),
            "plugin xruns must be preserved: {copied}"
        );
    }

    #[test]
    fn live_runtime_false_suppresses_active_session_enrichment() {
        use moose_core::diagnostics::{SessionGuard, SessionInfo, with_active_session};
        use moose_core::info::HostFormat;

        let dir = std::env::temp_dir().join(format!(
            "morf-kit-shell-live-diag-off-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp diagnostics root");

        let guard = SessionGuard::begin_in(
            &dir,
            SessionInfo {
                plugin_id: "com.example.disabled".into(),
                plugin_name: "Disabled Test".into(),
                plugin_version: "1.0.0".into(),
                git_sha: String::new(),
                format: HostFormat::Vst3,
                host_name: "Host".into(),
            },
        );
        let handle = guard.handle();
        let tokens = Tokens::default();
        let mut state = DiagnosticsState::default();
        let mut last_action = None;
        let mut bench = Bench::new((520.0, 400.0));

        let step = |ui: &mut Ui,
                    state: &mut DiagnosticsState,
                    last_action: &mut Option<DiagnosticsAction>| {
            with_active_session(&handle, || {
                let out = DiagnosticsModal::new("Diagnostics", None, &[])
                    .sys_info("Plugin-only info")
                    .live_runtime(false)
                    .show(ui, &tokens, state);
                *last_action = out.action;
                out.el
            })
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        assert!(
            bench.ui.rect("diag.runtime").is_none(),
            "runtime section must be hidden when live_runtime(false)"
        );
        assert!(
            bench.ui.rect("diag.open_logs").is_none(),
            "Open Logs button must be hidden when live_runtime(false)"
        );

        let copy_pos = centre(bench.rect("diag.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| step(ui, &mut state, &mut last_action));
        assert_eq!(
            last_action,
            Some(DiagnosticsAction::CopySysInfo("Plugin-only info".into()))
        );

        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn breadcrumb_severity_and_visual_layout_across_sizes_and_themes() {
        assert_eq!(
            breadcrumb_severity("gpu_failure:swapchain"),
            ActivitySeverity::Error
        );
        assert_eq!(breadcrumb_severity("panic:editor"), ActivitySeverity::Error);
        assert_eq!(breadcrumb_severity("hang:ui"), ActivitySeverity::Error);
        assert_eq!(breadcrumb_severity("error:preset"), ActivitySeverity::Error);
        assert_eq!(
            breadcrumb_severity("ui_never_visible"),
            ActivitySeverity::Error
        );
        assert_eq!(
            breadcrumb_severity("ui.never_visible"),
            ActivitySeverity::Error
        );
        assert_eq!(
            breadcrumb_severity("software_render:fallback"),
            ActivitySeverity::Warning
        );
        assert_eq!(
            breadcrumb_severity("fallback:cpu"),
            ActivitySeverity::Warning
        );
        assert_eq!(
            breadcrumb_severity("hang_recovered:ui_frame"),
            ActivitySeverity::Warning
        );
        assert_ne!(
            breadcrumb_severity("hang_recovered:ui_frame"),
            ActivitySeverity::Error
        );
        assert_eq!(
            breadcrumb_severity("first_frame_present_ok"),
            ActivitySeverity::Info
        );

        let hw_snap = sample_live_snapshot();
        assert!(!is_software_graphics(&hw_snap));
        assert_eq!(graphics_tone(&hw_snap), Tone::Ink);

        // Software fallback via detached/software swapchain even with hardware GPU backend.
        let mut sw_swapchain = sample_live_snapshot();
        sw_swapchain.gpu_backend = "Vulkan".into();
        sw_swapchain.gpu_adapter = "NVIDIA RTX".into();
        sw_swapchain.swapchain_mode = "Software".into();
        assert!(is_software_graphics(&sw_swapchain));
        assert_eq!(graphics_tone(&sw_swapchain), Tone::Warning);

        // Software fallback via backend or software rasterizer adapter names.
        for adapter in [
            "Microsoft Basic Render Driver",
            "llvmpipe (LLVM 18.1)",
            "Lavapipe",
            "Google SwiftShader",
            "D3D11 WARP",
        ] {
            let mut sw_adapter = sample_live_snapshot();
            sw_adapter.gpu_backend = "Vulkan".into();
            sw_adapter.swapchain_mode = "Direct".into();
            sw_adapter.gpu_adapter = adapter.into();
            assert!(
                is_software_graphics(&sw_adapter),
                "expected software fallback warning for adapter `{adapter}`"
            );
            assert_eq!(graphics_tone(&sw_adapter), Tone::Warning);
        }

        // Unconfigured endpoint must render "Auto-upload: Not configured" in Tone::Dim.
        let mut unconfigured = sample_live_snapshot();
        unconfigured.endpoint_configured = false;
        unconfigured.auto_upload_enabled = true;
        assert_eq!(
            diagnostics_status_summary(&unconfigured),
            (
                Tone::Dim,
                Tone::Dim,
                "Auto-upload: Not configured".to_owned()
            )
        );
        let mut unconf_state = DiagnosticsState::default();
        let mut unconf_bench = Bench::new((520.0, 400.0));
        let unconf_tokens = Tokens::studio();
        unconf_bench.frame(Input::default(), &mut |ui| {
            DiagnosticsModal::global("Diagnostics")
                .snapshot(unconfigured.clone())
                .show(ui, &unconf_tokens, &mut unconf_state)
                .el
        });
        assert!(
            unconf_bench.ui.scene().commands.iter().any(|cmd| matches!(
                cmd,
                morf::raw::PaintCmd::Text { text, .. } if text.contains("Not configured")
            )),
            "rendered scene must display 'Not configured' when endpoint_configured is false"
        );

        // Configured & enabled with pending reports stays neutral Tone::Dim (not Warning).
        let mut pending_snap = sample_live_snapshot();
        pending_snap.endpoint_configured = true;
        pending_snap.auto_upload_enabled = true;
        pending_snap.pending_reports = 2;
        let (dot_tone, text_tone, status_text) = diagnostics_status_summary(&pending_snap);
        assert_eq!(dot_tone, Tone::Dim);
        assert_eq!(text_tone, Tone::Dim);
        assert!(status_text.contains("Auto-upload: On"));

        let mut uv_snap = sample_live_snapshot();
        uv_snap.gpu_backend = "ParallelCpu".into();
        uv_snap.gpu_error = None;
        uv_snap.ui_never_visible = Some(UiNeverVisibleRecord {
            open_ms: 4_200,
            view_w: 520,
            view_h: 400,
            drawable_w: 0,
            drawable_h: 0,
            backend: "ParallelCpu".into(),
            reason: "drawable_zero".into(),
            ..UiNeverVisibleRecord::default()
        });
        assert!(is_software_graphics(&uv_snap));
        assert_eq!(graphics_tone(&uv_snap), Tone::Warning);
        let mut uv_state = DiagnosticsState::default();
        let mut uv_bench = Bench::new((520.0, 400.0));
        let uv_tokens = Tokens::studio();
        uv_bench.frame(Input::default(), &mut |ui| {
            DiagnosticsModal::global("Diagnostics")
                .snapshot(uv_snap.clone())
                .close_button()
                .show(ui, &uv_tokens, &mut uv_state)
                .el
        });
        assert!(uv_bench.ui.rect("diag.alert.gpu_error").is_none());
        assert!(uv_bench.rect("diag.alert.ui_never_visible").h > 0.0);

        let snap = sample_live_snapshot();
        let plugin_activity = [
            ActivityItem::new(
                "00:00:00",
                ActivitySeverity::Info,
                "Loaded factory preset bank (64 presets)",
            ),
            ActivityItem::new(
                "00:00:02",
                ActivitySeverity::Warning,
                "Sample rate switched to 48 kHz",
            ),
        ];

        let shot_dir = std::env::var("MORF_DIAG_SHOT_DIR").ok();
        if let Some(dir) = &shot_dir {
            std::fs::create_dir_all(dir).expect("create shot dir");
        }

        let load_font = |file: &str, name: &str| -> Option<morf::Font> {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../morf-kit-data/assets")
                .join(file);
            let bytes = std::fs::read(path).ok()?;
            morf::Font::from_bytes(name, &bytes).ok()
        };
        let body_font = load_font("GoogleSansFlex-Body.ttf", "Google Sans Flex Body");
        let head_font = load_font("GoogleSansFlex-Head.ttf", "Google Sans Flex Head");
        let mono_font = load_font("GeistMono-Regular.ttf", "Geist Mono");
        let with_fonts = |mut tokens: Tokens| -> Tokens {
            if let Some(f) = &body_font {
                tokens.fonts.body = Some(f.clone());
            }
            if let Some(f) = &head_font {
                tokens.fonts.head = Some(f.clone());
            }
            if let Some(f) = &mono_font {
                tokens.fonts.mono = Some(f.clone());
            }
            tokens
        };

        let light_tokens = with_fonts(Tokens::from_spec(&morf_kit::ThemeSpec::new(
            morf::prelude::Color::from_rgb8(233, 233, 233),
            morf::prelude::Color::from_rgb8(59, 99, 251),
        )));
        let themes = [
            ("studio", with_fonts(Tokens::studio())),
            ("graphite", with_fonts(Tokens::graphite())),
            ("light", light_tokens),
        ];
        let sizes = [(520.0_f32, 400.0_f32), (680.0_f32, 500.0_f32)];

        for (theme_name, tokens) in &themes {
            for &(w, h) in &sizes {
                let mut state = DiagnosticsState::default();
                let mut bench = Bench::new((w, h));
                if let Some(f) = &body_font {
                    bench.ui.set_default_font(f.clone());
                }
                bench.ui.set_color_tokens(&tokens.color_tokens());
                bench.frame(Input::default(), &mut |ui| {
                    let out = DiagnosticsModal::new("Diagnostics", None, &plugin_activity)
                        .sys_info("Test Synth 2.4.1")
                        .snapshot(snap.clone())
                        .close_button()
                        .size(w, h)
                        .show(ui, tokens, &mut state);
                    col([out.el])
                        .align(Align::Center)
                        .fill(tokens.tone(Tone::Well))
                        .full()
                });

                if let Some(dir) = &shot_dir {
                    let px = bench.render(2.0);
                    let path = format!(
                        "{dir}/morf_diag_panel_{theme_name}_{}x{}_px{}x{}.rgba",
                        w as u32,
                        h as u32,
                        px.width(),
                        px.height()
                    );
                    std::fs::write(path, px.data()).expect("write rgba shot");
                }

                let ids = [
                    "diag.modal",
                    "diag",
                    "diag.runtime",
                    "diag.runtime.host",
                    "diag.runtime.graphics",
                    "diag.alert.gpu_error",
                    "diag.runtime.status",
                    "diag.activity",
                    "diag.copy_sysinfo",
                    "diag.open_logs",
                ];
                let summary: Vec<String> = ids
                    .iter()
                    .map(|id| format!("{id}={:?}", bench.ui.rect(*id)))
                    .collect();
                for id in ids {
                    let r = bench.rect(id);
                    assert!(
                        r.w > 0.0
                            && r.h > 0.0
                            && r.x >= -0.5
                            && r.y >= -0.5
                            && r.x + r.w <= w + 0.5
                            && r.y + r.h <= h + 0.5,
                        "`{id}` out of bounds at {theme_name} {w}x{h}: {r:?}\nrects:\n{}",
                        summary.join("\n")
                    );
                }

                let act = bench.rect("diag.activity");
                assert!(
                    act.h >= 60.0,
                    "activity scroll pane must not be cramped at {theme_name} {w}x{h}: {act:?}\nrects:\n{}",
                    summary.join("\n")
                );
            }
        }
    }

    #[test]
    fn diagnostics_panel_live_renders_runtime_section_when_snapshot_provided() {
        let tokens = Tokens::studio();
        let metrics = DiagnosticsMetrics::default();
        let spec = DiagnosticsSpec {
            id: "diag_live",
            sys_info: "Test Host 1.0",
            metrics: &metrics,
            activity: &[],
            report_target: &ReportTarget::None,
        };
        let snap = sample_live_snapshot();
        let mut state = DiagnosticsState::default();
        let mut last_action = None;
        let mut bench = Bench::new((640.0, 460.0));

        bench.frame(Input::default(), &mut |ui| {
            let out = diagnostics_panel_live(ui, &tokens, &mut state, &spec, Some(&snap));
            last_action = out.action;
            out.el
        });

        for id in [
            "diag_live.runtime",
            "diag_live.runtime.host",
            "diag_live.runtime.graphics",
            "diag_live.alert.gpu_error",
            "diag_live.runtime.status",
            "diag_live.open_logs",
        ] {
            let r = bench.rect(id);
            assert!(r.w > 0.0 && r.h > 0.0, "expected `{id}` to render: {r:?}");
        }

        let copy_pos = centre(bench.rect("diag_live.copy_sysinfo"));
        bench.click(copy_pos, &mut |ui| {
            let out = diagnostics_panel_live(ui, &tokens, &mut state, &spec, Some(&snap));
            last_action = out.action;
            out.el
        });
        match last_action {
            Some(DiagnosticsAction::CopySysInfo(report)) => {
                assert!(
                    report.contains("Apple M3 Max"),
                    "live report should include snapshot summary:\n{report}"
                );
            }
            other => panic!("expected CopySysInfo, got {other:?}"),
        }

        bench.frame(Input::default(), &mut |ui| {
            diagnostics_panel_live(ui, &tokens, &mut state, &spec, None).el
        });
        assert!(
            bench.ui.rect("diag_live.runtime").is_none(),
            "runtime section must be omitted when live snapshot is None"
        );
    }
}
