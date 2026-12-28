#![forbid(unsafe_code)]

//! Kitchen-sink MORF 2 editor view for `morf-metaplugin`.
//!
//! Exercises every failure-prone MORF 2 subsystem inside one realistic audio plugin editor:
//! - Offset opacity layers with small `5x7` direct strokes, union strokes, and negative-origin
//!   clipped strokes (live regression guard for pass-local stroke coordinates).
//! - Scrollable `.scroll_y()` panel with `.wrap_text()` multi-paragraph text at fractional
//!   font sizes (`10.5`, `11.5`, `13.5`, `16.0` px) and dynamic live readouts.
//! - Rotary knobs, horizontal slider, toggles, stepped mode selector, tab bar, popover/modal
//!   overlay, focus + IME text input, and an animated stereo meter + waveform canvas.
//! - reflow layout supporting rapid host size & DPI transitions (`1.0x..=2.0x`).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::f32::consts::PI;
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use crate::text_input::{
    Clipboard as WidgetClipboard, EditKind, Key as WidgetKey, Modifiers as WidgetModifiers,
    TextInput,
};
use moose_core::editor::PluginContext;
use moose_core::local_params::LocalParams;
use moose_morf::{
    Backdrop, EditorWindows, OpenedWindow, Params as UiParams, Placement, PluginEditor,
    PluginWindowEvent, TypedBridge, WindowId, WindowRefused, WindowRequest,
};
use moose_params::FloatParamReadF32;
use morf::prelude::*;
use morf::raw::*;
use morf_geometry::Point;

use crate::params::{FilterMode, MetapluginParams, MetapluginParamsParamId as P};
use crate::presets::{FACTORY_PRESETS, apply_preset_from_ui};

/// Base 1x logical window dimensions for the metaplugin editor.
pub const DEFAULT_EDITOR_SIZE: (u32, u32) = (760, 520);
/// Minimum allowed logical window dimensions.
pub const MIN_EDITOR_SIZE: (u32, u32) = (560, 400);
/// Maximum allowed logical window dimensions.
pub const MAX_EDITOR_SIZE: (u32, u32) = (1600, 1100);

const KNOB_SENSITIVITY_PX: f32 = 140.0;
const TAB_TITLES: [&str; 3] = ["Main", "Strokes & Text", "Presets"];

const PROBE_WIDGET_IDS: [&str; 22] = [
    "knob_gain",
    "knob_drive",
    "knob_mix",
    "knob_cutoff",
    "knob_reso",
    "slider_drive",
    "note_input",
    "num_drive",
    "ctx_target",
    "ctx_menu",
    "ctx_scrim",
    "ctx_item_boost",
    "ctx_item_reset",
    "ctx_bg_btn",
    "scroll_contract_v",
    "scroll_contract_h",
    "status_scroll_panel",
    "toggle_popup",
    "toggle_overlay",
    "tab_0",
    "tab_1",
    "tab_2",
];

/// Immutable snapshot of live layout geometry and interaction telemetry published by [`MetapluginView`].
#[derive(Debug, Clone, Default)]
pub struct ContractSnapshot {
    /// Monotonic count of `View::build` frames completed.
    pub frames_built: u64,
    /// Monotonic count of frames actually presented by the editor compositor/swapchain.
    pub frames_presented: u64,
    /// Last-laid-out logical rects for all inspectable contract widgets.
    pub rects: BTreeMap<String, Rect>,
    /// Currently focused contract widget ID, if any.
    pub focused_id: Option<String>,
    /// Whether MORF currently reports text/numeric keyboard focus (`Ui::focus_is_text`).
    pub focus_is_text: bool,
    /// Whether `knob_gain` currently owns an active pointer drag.
    pub knob_gain_active: bool,
    /// Last observed normalized value of `knob_gain`.
    pub knob_gain_norm: f64,
    /// Last observed plain gain value in dB (`MetapluginParams::gain_db`).
    pub gain_db: f32,
    /// Current text inside `note_input`.
    pub note_text: String,
    /// Current byte caret offset in `note_input`.
    pub note_caret: usize,
    /// Current byte selection range `(start, end)` in `note_input`.
    pub note_selection: (usize, usize),
    /// Number of times `Enter` committed `note_input`.
    pub note_commits: u64,
    /// Number of times `Escape` reverted `note_input`.
    pub note_cancels: u64,
    /// Current text displayed/edited in `num_drive`.
    pub num_text: String,
    /// Whether `num_drive` is actively being edited.
    pub num_editing: bool,
    /// Number of times `Enter` committed `num_drive`.
    pub num_commits: u64,
    /// Number of times `Escape` reverted `num_drive`.
    pub num_cancels: u64,
    /// Whether the right-click context menu overlay is open.
    pub ctx_menu_open: bool,
    /// Last picked context menu action (`"boost"` or `"reset"`).
    pub ctx_last_action: Option<String>,
    /// Total number of context menu actions picked.
    pub ctx_action_count: u64,
    /// Total number of clicks received by the background button (`ctx_bg_btn`).
    pub ctx_bg_clicks: u64,
    /// Current vertical scroll offset of `scroll_contract_v`.
    pub scroll_v_y: f32,
    /// Current horizontal scroll offset of `scroll_contract_h`.
    pub scroll_h_x: f32,
    /// Current vertical scroll offset of `status_scroll_panel`.
    pub status_scroll_y: f32,
    /// Whether the child/popup plugin window is currently open.
    pub popup_open: bool,
    /// Whether opening the child/popup window consumed a genuine OS [`UserIntent`](moose_morf::UserIntent).
    pub popup_used_real_intent: bool,
    /// Total frames built by the child/popup plugin window.
    pub popup_frames: u64,
    /// Total clicks recorded inside the child/popup plugin window.
    pub popup_clicks: u64,
    /// Last laid-out logical rect of the interactive `popup_action` button inside the popup.
    pub popup_action_rect: Option<Rect>,
    /// Last logical host viewport `(width, height)` reported via `viewport_changed`.
    pub viewport_logical: (f32, f32),
    /// Last OS DPI scale reported via `viewport_changed`.
    pub viewport_os_dpi: f64,
    /// Last effective DPI scale (`host_override.unwrap_or(os_dpi)`) from `ViewportState::dpi_scale`.
    pub viewport_effective_dpi: f64,
    /// Last effective zoom reported via `viewport_changed`.
    pub viewport_effective_zoom: f32,
    /// Last modifier flags `(shift, ctrl, alt, meta)` observed by `Ui::mods`.
    pub last_mods: (bool, bool, bool, bool),
}

impl ContractSnapshot {
    /// Center point `(x, y)` in logical coordinates for widget `id`, if laid out.
    #[must_use]
    pub fn center_of(&self, id: &str) -> Option<(f32, f32)> {
        let r = self.rects.get(id)?;
        Some((r.x + r.w * 0.5, r.y + r.h * 0.5))
    }

    /// Encode this snapshot as compact, self-contained UTF-8 JSON for C-ABI host inspection.
    #[must_use]
    pub fn to_contract_json(&self) -> String {
        fn push_json_str(out: &mut String, s: &str) {
            out.push('"');
            for ch in s.chars() {
                match ch {
                    '"' => out.push_str("\\\""),
                    '\\' => out.push_str("\\\\"),
                    '\n' => out.push_str("\\n"),
                    '\r' => out.push_str("\\r"),
                    '\t' => out.push_str("\\t"),
                    c if (c as u32) < 0x20 => {
                        let _ = write!(out, "\\u{:04x}", c as u32);
                    }
                    c => out.push(c),
                }
            }
            out.push('"');
        }

        let (note_cx, note_cy) = self.center_of("note_input").unwrap_or((-1.0, -1.0));
        let (knob_cx, knob_cy) = self.center_of("knob_gain").unwrap_or((-1.0, -1.0));
        let focused = self.focused_id.as_deref().unwrap_or("");
        let mut out = String::with_capacity(256);
        out.push_str("{\"focused\":");
        push_json_str(&mut out, focused);
        let _ = write!(
            out,
            ",\"focus_is_text\":{},\"note_text\":",
            self.focus_is_text
        );
        push_json_str(&mut out, &self.note_text);
        let _ = write!(
            out,
            ",\"viewport_w\":{:.2},\"viewport_h\":{:.2},\"frames_built\":{},\"frames_presented\":{},\"scroll_y\":{:.2},\"gain_db\":{:.3},\"note_cx\":{:.2},\"note_cy\":{:.2},\"knob_cx\":{:.2},\"knob_cy\":{:.2}}}",
            self.viewport_logical.0,
            self.viewport_logical.1,
            self.frames_built,
            self.frames_presented,
            self.scroll_v_y,
            self.gain_db,
            note_cx,
            note_cy,
            knob_cx,
            knob_cy,
        );
        out
    }
}

/// Process-wide latest editor probe updated strictly on the UI thread (zero audio-thread access).
static LATEST_CONTRACT_PROBE: Mutex<Option<ContractProbe>> = Mutex::new(None);

fn register_latest_contract_probe(probe: &ContractProbe) {
    let mut guard = LATEST_CONTRACT_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    *guard = Some(probe.clone());
}

/// Return the latest [`ContractSnapshot`] published by an active [`MetapluginView`], if any.
#[must_use]
pub fn latest_contract_snapshot() -> Option<ContractSnapshot> {
    let probe = LATEST_CONTRACT_PROBE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()?;
    Some(probe.snapshot())
}

fn metaplugin_color_tokens() -> &'static morf::theme::ColorTokens {
    static TOKENS: OnceLock<morf::theme::ColorTokens> = OnceLock::new();
    TOKENS.get_or_init(|| {
        // Distinct non-black dark slate ground (`OKLCH L=0.24`, ~RGB(26, 32, 45)) so any
        // unrendered `#000000` live-resize strip is unambiguously distinguishable from painted UI.
        morf::theme::derive(&morf::theme::ThemeSpec::new(
            Color::oklch(0.24, 0.025, 245.0),
            Color::oklch(0.72, 0.15, 230.0),
        ))
    })
}

fn continuous_animation_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("MORF_METAPLUGIN_CONTINUOUS_ANIM")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// Thread-safe, poison-tolerant test-probe handle shared between integration tests and [`MetapluginView`].
#[derive(Debug, Clone, Default)]
pub struct ContractProbe {
    inner: Arc<Mutex<ContractSnapshot>>,
    present_counter: Arc<AtomicU64>,
}

impl ContractProbe {
    /// Create a fresh empty probe.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Shared monotonic counter incremented by `moose-morf` on each real frame presentation.
    #[must_use]
    pub fn present_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.present_counter)
    }

    /// Clone the latest [`ContractSnapshot`], refreshed with the latest compositor present count.
    #[must_use]
    pub fn snapshot(&self) -> ContractSnapshot {
        let mut snap = self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone();
        snap.frames_presented = self.present_counter.load(Ordering::Acquire);
        snap
    }

    fn update(&self, f: impl FnOnce(&mut ContractSnapshot)) {
        let presented = self.present_counter.load(Ordering::Acquire);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        f(&mut guard);
        guard.frames_presented = presented;
    }
}

struct UiClipboard<'a> {
    ui: &'a mut Ui,
}

impl WidgetClipboard for UiClipboard<'_> {
    fn get_text(&self) -> Option<String> {
        self.ui.clipboard_in()
    }

    fn set_text(&mut self, text: &str) {
        self.ui.set_clipboard(text.to_owned());
    }
}

struct PopupContractView {
    probe: Option<ContractProbe>,
    clicks: u64,
}

impl View for PopupContractView {
    fn build(&mut self, ui: &mut Ui) -> El {
        if ui.clicked("popup_action") {
            self.clicks += 1;
        }
        if let Some(probe) = &self.probe {
            let clicks = self.clicks;
            let action_rect = ui.rect("popup_action");
            if action_rect.is_none() {
                ui.request_frame();
            }
            probe.update(|s| {
                s.popup_open = true;
                s.popup_frames = s.popup_frames.saturating_add(1);
                s.popup_clicks = clicks;
                s.popup_action_rect = action_rect;
            });
        }
        col![
            text("MORF Child Popup").text_size(13.5).fill(Role::Ink),
            row![
                text(format!("Popup Clicks: {}", self.clicks))
                    .text_size(11.5)
                    .fill(Role::Ink)
            ]
            .pad(Padding::xy(M.px(), Xs.px()))
            .fill(Role::Primary)
            .radius(6.0)
            .id("popup_action"),
        ]
        .gap(S)
        .pad(M)
        .full()
        .fill(Role::Surface)
    }
}

type PopupOpenReply = Rc<RefCell<Option<Result<OpenedWindow, WindowRefused>>>>;

/// Stateful MORF 2 `View` driving the `MORF Metaplugin` UI.
pub struct MetapluginView {
    params: UiParams<P>,
    shared: Arc<MetapluginParams>,
    windows: Option<EditorWindows>,
    probe: Option<ContractProbe>,
    overlay_open: bool,
    ime_preedit: String,
    active_drag: Option<P>,
    slider_dragging: bool,
    meter_l: f32,
    meter_r: f32,
    last_peak_gen: u64,
    anim_phase: f32,
    viewport_summary: String,
    viewport_logical: (f32, f32),
    viewport_os_dpi: f64,
    viewport_effective_dpi: f64,
    viewport_effective_zoom: f32,
    last_tab: u32,
    note_editor: TextInput,
    note_was_focused: bool,
    note_commits: u64,
    note_cancels: u64,
    num_editor: TextInput,
    num_was_focused: bool,
    num_commits: u64,
    num_cancels: u64,
    ctx_menu_open: bool,
    ctx_last_action: Option<String>,
    ctx_action_count: u64,
    ctx_bg_clicks: u64,
    popup_id: Option<WindowId>,
    popup_reply: Option<PopupOpenReply>,
    popup_used_real_intent: bool,
}

impl std::fmt::Debug for MetapluginView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetapluginView")
            .field("overlay_open", &self.overlay_open)
            .field("ctx_menu_open", &self.ctx_menu_open)
            .field("popup_open", &self.popup_id.is_some())
            .field("last_tab", &self.last_tab)
            .finish_non_exhaustive()
    }
}

impl MetapluginView {
    /// Construct a host-connected view from a Moose [`PluginContext`] and shared parameter store.
    #[must_use]
    pub fn from_context(ctx: PluginContext, shared: Arc<MetapluginParams>) -> Self {
        Self::from_context_with_windows(ctx, shared, None, None)
    }

    /// Construct a host-connected view with optional [`EditorWindows`] and [`ContractProbe`].
    #[must_use]
    pub fn from_context_with_windows(
        ctx: PluginContext,
        shared: Arc<MetapluginParams>,
        windows: Option<EditorWindows>,
        probe: Option<ContractProbe>,
    ) -> Self {
        let params = UiParams::new(shared.clone(), TypedBridge::new(0), Some(ctx));
        Self::new(params, shared, windows, probe)
    }

    /// Construct a standalone/headless view bound directly to `shared` without a live DAW host.
    #[must_use]
    pub fn headless(shared: Arc<MetapluginParams>) -> Self {
        let local = LocalParams::new(shared.clone());
        let params = UiParams::local(&local, || {});
        Self::new(params, shared, None, None)
    }

    fn new(
        params: UiParams<P>,
        shared: Arc<MetapluginParams>,
        windows: Option<EditorWindows>,
        probe: Option<ContractProbe>,
    ) -> Self {
        let last_tab = shared.active_tab_index();
        let initial_note = shared.note_text_string();
        let initial_drive = format!("{:.2}", shared.drive.value());
        Self {
            params,
            shared,
            windows,
            probe,
            overlay_open: false,
            ime_preedit: String::new(),
            active_drag: None,
            slider_dragging: false,
            meter_l: 0.0,
            meter_r: 0.0,
            last_peak_gen: 0,
            anim_phase: 0.0,
            viewport_summary: format!(
                "{}x{} @ 1.00x",
                DEFAULT_EDITOR_SIZE.0, DEFAULT_EDITOR_SIZE.1
            ),
            viewport_logical: (DEFAULT_EDITOR_SIZE.0 as f32, DEFAULT_EDITOR_SIZE.1 as f32),
            viewport_os_dpi: 1.0,
            viewport_effective_dpi: 1.0,
            viewport_effective_zoom: 1.0,
            last_tab,
            note_editor: TextInput::with_text(initial_note, false, 32).with_max_len(Some(256)),
            note_was_focused: false,
            note_commits: 0,
            note_cancels: 0,
            num_editor: TextInput::with_text(initial_drive, false, 16).with_max_len(Some(24)),
            num_was_focused: false,
            num_commits: 0,
            num_cancels: 0,
            ctx_menu_open: false,
            ctx_last_action: None,
            ctx_action_count: 0,
            ctx_bg_clicks: 0,
            popup_id: None,
            popup_reply: None,
            popup_used_real_intent: false,
        }
    }

    /// Build the Moose [`PluginEditor`] instrumented with the process-wide read-only contract probe.
    #[must_use]
    pub fn plugin_editor(shared: Arc<MetapluginParams>) -> PluginEditor {
        let probe = ContractProbe::new();
        register_latest_contract_probe(&probe);
        Self::plugin_editor_with_probe(shared, probe)
    }

    /// Build the Moose [`PluginEditor`] instrumented with a [`ContractProbe`] for OS integration tests.
    #[must_use]
    pub fn plugin_editor_with_probe(
        shared: Arc<MetapluginParams>,
        probe: ContractProbe,
    ) -> PluginEditor {
        register_latest_contract_probe(&probe);
        let present_counter = probe.present_counter();
        PluginEditor::new_with_windows(
            "MORF Metaplugin",
            DEFAULT_EDITOR_SIZE,
            MIN_EDITOR_SIZE,
            move |ctx, wins| {
                Self::from_context_with_windows(
                    ctx,
                    shared.clone(),
                    Some(wins),
                    Some(probe.clone()),
                )
            },
        )
        .with_bounds(Self::bounds())
        .with_present_counter(present_counter)
    }

    /// Declarative host bounds.
    #[must_use]
    pub const fn bounds() -> HostBounds {
        HostBounds::new(DEFAULT_EDITOR_SIZE, MIN_EDITOR_SIZE).with_max(MAX_EDITOR_SIZE)
    }

    /// Current IME preedit text (exposed for stress assertions).
    #[must_use]
    pub fn ime_preedit(&self) -> &str {
        &self.ime_preedit
    }

    /// Whether the inspector popover overlay is currently open.
    #[must_use]
    pub const fn overlay_open(&self) -> bool {
        self.overlay_open
    }

    /// Current active tab index (`0..=2`).
    #[must_use]
    pub fn active_tab(&self) -> u32 {
        self.shared.active_tab_index()
    }

    /// Programmatically switch tab (also persists to `shared.active_tab`).
    pub fn set_active_tab(&mut self, tab: u32) {
        let clamped = tab.min(2);
        self.shared.set_active_tab_index(clamped);
        self.last_tab = clamped;
    }

    /// Programmatically toggle the inspector overlay.
    pub fn set_overlay_open(&mut self, open: bool) {
        self.overlay_open = open;
    }

    fn map_widget_key(key: Key) -> Option<WidgetKey> {
        match key {
            Key::Left => Some(WidgetKey::Left),
            Key::Right => Some(WidgetKey::Right),
            Key::Up => Some(WidgetKey::Up),
            Key::Down => Some(WidgetKey::Down),
            Key::Home => Some(WidgetKey::Home),
            Key::End => Some(WidgetKey::End),
            Key::Insert => Some(WidgetKey::Insert),
            Key::Backspace => Some(WidgetKey::Backspace),
            Key::Delete => Some(WidgetKey::Delete),
            Key::Enter => Some(WidgetKey::Enter),
            Key::Escape => Some(WidgetKey::Escape),
            Key::Char(c) => Some(WidgetKey::Char(c)),
            _ => None,
        }
    }

    fn map_widget_mods(mods: Mods) -> WidgetModifiers {
        WidgetModifiers {
            shift: mods.shift,
            alt: mods.alt,
            ctrl_or_cmd: mods.ctrl || mods.meta,
        }
    }

    fn process_note_input(&mut self, ui: &mut Ui) {
        if !ui.focused("note_input") {
            if self.note_was_focused {
                self.note_was_focused = false;
                if ui.keys().iter().any(|k| k.key == Key::Escape) {
                    self.ime_preedit.clear();
                    let mut clip = UiClipboard { ui };
                    let _ = self.note_editor.handle_key(
                        WidgetKey::Escape,
                        WidgetModifiers::default(),
                        &mut clip,
                    );
                    self.shared.set_note_text(self.note_editor.text());
                    self.note_cancels = self.note_cancels.saturating_add(1);
                    return;
                }
            }
            let persisted = self.shared.note_text_string();
            if self.note_editor.text() != persisted {
                self.note_editor =
                    TextInput::with_text(persisted, false, 32).with_max_len(Some(256));
            }
            return;
        }
        if !self.note_was_focused {
            let persisted = self.shared.note_text_string();
            self.note_editor = TextInput::with_text(persisted, false, 32).with_max_len(Some(256));
            self.note_was_focused = true;
        }

        let prev_text = self.note_editor.text().to_owned();
        let keys = ui.keys().to_vec();
        let mut saw_enter = false;
        let mut saw_escape = false;
        let mut backspaces = Vec::new();

        // Phase 1: navigation, selection, clipboard shortcuts, and forward-delete before text insertion.
        {
            let mut clip = UiClipboard { ui };
            for press in &keys {
                match press.key {
                    Key::Enter => saw_enter = true,
                    Key::Escape => saw_escape = true,
                    Key::Backspace => backspaces.push(press.mods),
                    Key::Char(_) if !(press.mods.ctrl || press.mods.meta) => {
                        // Printable characters arrive via `Ui::take_text("note_input")`.
                    }
                    other => {
                        if let Some(wk) = Self::map_widget_key(other) {
                            let _ = self.note_editor.handle_key(
                                wk,
                                Self::map_widget_mods(press.mods),
                                &mut clip,
                            );
                        }
                    }
                }
            }
        }

        // Phase 2: typed text, clipboard paste, and IME preedit/commit.
        if let Some(typed) = ui.take_text("note_input") {
            let clean: String = typed.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                self.note_editor.insert_str(&clean, EditKind::Typing);
            }
        }
        if let Some(pasted) = ui.take_paste() {
            let clean: String = pasted.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                self.note_editor.insert_str(&clean, EditKind::Other);
            }
        }

        let ime_events: Vec<Ime> = ui.ime().to_vec();
        for ev in ime_events {
            match ev {
                Ime::Preedit(pre) => {
                    self.ime_preedit = pre;
                }
                // `Ui` already pushes `Ime::Commit` payloads into `take_text("note_input")`;
                // only clear the inline preedit string here to avoid duplicating committed text.
                Ime::Commit(_) | Ime::Clear => {
                    self.ime_preedit.clear();
                }
            }
        }

        // Phase 3: backspace after any text coalesced in the same frame.
        if !backspaces.is_empty() {
            let mut clip = UiClipboard { ui };
            for mods in backspaces {
                let _ = self.note_editor.handle_key(
                    WidgetKey::Backspace,
                    Self::map_widget_mods(mods),
                    &mut clip,
                );
            }
        }

        // Phase 4: Escape reverts and releases focus; Enter commits and releases focus.
        if saw_escape {
            self.ime_preedit.clear();
            let mut clip = UiClipboard { ui };
            let _ = self.note_editor.handle_key(
                WidgetKey::Escape,
                WidgetModifiers::default(),
                &mut clip,
            );
            self.shared.set_note_text(self.note_editor.text());
            self.note_cancels = self.note_cancels.saturating_add(1);
            self.note_was_focused = false;
            ui.blur();
            return;
        }
        if saw_enter {
            let mut clip = UiClipboard { ui };
            let _ = self.note_editor.handle_key(
                WidgetKey::Enter,
                WidgetModifiers::default(),
                &mut clip,
            );
            self.shared.set_note_text(self.note_editor.text());
            self.note_commits = self.note_commits.saturating_add(1);
            self.note_was_focused = false;
            ui.blur();
            return;
        }

        if self.note_editor.text() != prev_text {
            self.shared.set_note_text(self.note_editor.text());
        }
    }

    fn process_num_drive(&mut self, ui: &mut Ui) {
        if !ui.focused("num_drive") {
            if self.num_was_focused {
                self.num_was_focused = false;
                if ui.keys().iter().any(|k| k.key == Key::Escape) {
                    self.num_cancels = self.num_cancels.saturating_add(1);
                }
            }
            let formatted = format!("{:.2}", self.shared.drive.value());
            if self.num_editor.text() != formatted {
                self.num_editor = TextInput::with_text(formatted, false, 16).with_max_len(Some(24));
            }
            return;
        }
        if !self.num_was_focused {
            let formatted = format!("{:.2}", self.shared.drive.value());
            self.num_editor = TextInput::with_text(formatted, false, 16).with_max_len(Some(24));
            let mut clip = UiClipboard { ui };
            let _ = self.num_editor.handle_key(
                WidgetKey::Char('a'),
                WidgetModifiers {
                    ctrl_or_cmd: true,
                    ..WidgetModifiers::default()
                },
                &mut clip,
            );
            self.num_was_focused = true;
        }

        let keys = ui.keys().to_vec();
        let mut saw_enter = false;
        let mut saw_escape = false;
        let mut backspaces = Vec::new();

        {
            let mut clip = UiClipboard { ui };
            for press in &keys {
                match press.key {
                    Key::Enter => saw_enter = true,
                    Key::Escape => saw_escape = true,
                    Key::Backspace => backspaces.push(press.mods),
                    Key::Char(_) if !(press.mods.ctrl || press.mods.meta) => {}
                    other => {
                        if let Some(wk) = Self::map_widget_key(other) {
                            let _ = self.num_editor.handle_key(
                                wk,
                                Self::map_widget_mods(press.mods),
                                &mut clip,
                            );
                        }
                    }
                }
            }
        }

        if let Some(typed) = ui.take_text("num_drive") {
            let clean: String = typed
                .chars()
                .filter(|c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+' | '%'))
                .collect();
            if !clean.is_empty() {
                self.num_editor.insert_str(&clean, EditKind::Typing);
            }
        }

        if !backspaces.is_empty() {
            let mut clip = UiClipboard { ui };
            for mods in backspaces {
                let _ = self.num_editor.handle_key(
                    WidgetKey::Backspace,
                    Self::map_widget_mods(mods),
                    &mut clip,
                );
            }
        }

        if saw_escape {
            let formatted = format!("{:.2}", self.shared.drive.value());
            self.num_editor = TextInput::with_text(formatted, false, 16).with_max_len(Some(24));
            self.num_cancels = self.num_cancels.saturating_add(1);
            self.num_was_focused = false;
            ui.blur();
            return;
        }

        if saw_enter {
            let raw = self.num_editor.text().trim().replace(',', ".");
            let parsed = if let Some(pct) = raw.strip_suffix('%') {
                pct.trim().parse::<f64>().ok().map(|v| v / 100.0)
            } else {
                raw.parse::<f64>().ok()
            };
            if let Some(val) = parsed.filter(|v| v.is_finite()) {
                let clamped = val.clamp(0.0, 1.0);
                self.params.set(P::Drive, clamped);
                self.num_editor =
                    TextInput::with_text(format!("{clamped:.2}"), false, 16).with_max_len(Some(24));
                self.num_commits = self.num_commits.saturating_add(1);
            }
            self.num_was_focused = false;
            ui.blur();
        }
    }

    fn sync_popup_window(&mut self, ui: &mut Ui) {
        let resolved = self
            .popup_reply
            .as_ref()
            .and_then(|reply| reply.borrow_mut().take());
        if let Some(res) = resolved {
            self.popup_reply = None;
            if let Ok(opened) = res {
                self.popup_id = Some(opened.id);
            }
        }
        if let Some(wins) = &self.windows {
            for ev in wins.drain_events() {
                if let PluginWindowEvent::Closed(id) = ev
                    && self.popup_id == Some(id)
                {
                    self.popup_id = None;
                    if let Some(probe) = &self.probe {
                        probe.update(|s| s.popup_open = false);
                    }
                }
            }
            if let Some(id) = self.popup_id
                && !wins.is_open(id)
            {
                self.popup_id = None;
                if let Some(probe) = &self.probe {
                    probe.update(|s| s.popup_open = false);
                }
            }
        }
        if ui.clicked("toggle_popup")
            && let Some(wins) = &self.windows
        {
            if let Some(id) = self.popup_id.take() {
                wins.close(id);
                if let Some(probe) = &self.probe {
                    probe.update(|s| {
                        s.popup_open = false;
                        s.popup_action_rect = None;
                    });
                }
            } else if let Some(intent) = wins.take_intent() {
                self.popup_used_real_intent = true;
                let req = WindowRequest {
                    title: "MORF Metaplugin Popup".into(),
                    size: (260, 140),
                    min_size: (180, 100),
                    resizable: true,
                    backdrop: Backdrop::Opaque,
                    placement: Placement::Centered,
                    focus: false,
                };
                self.popup_reply = Some(wins.queue_open(
                    req,
                    intent,
                    PopupContractView {
                        probe: self.probe.clone(),
                        clicks: 0,
                    },
                ));
            } else {
                self.popup_used_real_intent = false;
            }
        }
    }

    fn build_knob(&mut self, ui: &mut Ui, id_str: &str, param: P, label: &str) -> El {
        let mut norm = self.params.norm(param) as f32;
        let active = ui.active(id_str);
        let hovered = ui.hovered(id_str);
        let dy = ui.drag_delta_px(id_str).y;
        let wheel = ui.wheel_over(id_str).y;

        if active && self.active_drag != Some(param) {
            if let Some(prev) = self.active_drag.replace(param) {
                self.params.end(prev);
            }
            self.params.begin(param);
        } else if !active && self.active_drag == Some(param) {
            self.params.end(param);
            self.active_drag = None;
        }

        let reset_requested = ui.double_click(id_str)
            || (ui.clicked(id_str) && ui.mods().alt)
            || ui.clicked_with(id_str, Button::Secondary);

        if reset_requested {
            let def = self.params.default_norm(param);
            norm = def as f32;
            self.params.set(param, def);
        } else if dy != 0.0 {
            let sens = if ui.mods().shift { FINE_DRAG } else { 1.0 };
            norm = (norm - (dy * sens) / KNOB_SENSITIVITY_PX).clamp(0.0, 1.0);
            self.params.update(param, f64::from(norm));
        } else if wheel != 0.0 {
            // `Ui::wheel_over` uses scroll pixels (negative = wheel up, 40 px per notch).
            norm = (norm - (wheel / 40.0) * 0.04).clamp(0.0, 1.0);
            self.params.set(param, f64::from(norm));
        }

        let readout = self.params.text(param);
        let accent = if active {
            [0.98, 0.56, 0.22, 1.0]
        } else if hovered {
            [0.36, 0.80, 0.98, 1.0]
        } else {
            [0.24, 0.68, 0.92, 1.0]
        };

        let dial = canvas_sized(move |rect| {
            let cx = rect.w * 0.5;
            let cy = rect.h * 0.5;
            let r = (rect.w.min(rect.h) * 0.5 - 5.0).max(8.0);
            let start = 0.75 * PI;
            let sweep_total = 1.5 * PI;

            let mut track = Path::new();
            track.arc(Point::new(cx, cy), r, start, sweep_total);

            let mut value_arc = Path::new();
            value_arc.arc(Point::new(cx, cy), r, start, (sweep_total * norm).max(0.03));

            let angle = start + sweep_total * norm;
            let px = cx + angle.cos() * (r - 5.0);
            let py = cy + angle.sin() * (r - 5.0);
            let mut pointer = Path::new();
            pointer.move_to(Point::new(cx, cy));
            pointer.line_to(Point::new(px, py));

            vec![
                Draw::stroke(
                    track,
                    Paint::Solid([0.22, 0.25, 0.30, 1.0]),
                    StrokeStyle {
                        width: 3.5,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    value_arc,
                    Paint::Solid(accent),
                    StrokeStyle {
                        width: 3.5,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    pointer,
                    Paint::Solid([0.96, 0.97, 0.99, 1.0]),
                    StrokeStyle {
                        width: 2.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
            ]
        })
        .size(56.0, 56.0)
        .radius(28.0)
        .fill(Role::Raised)
        .stroke(Role::Dim, 1.0)
        .control(A11y::new(label, "slider"))
        .id(id_str);

        col![
            text(label).text_size(11.5).fill(Role::Dim),
            dial,
            text(readout).text_size(10.5).fill(Role::Ink),
        ]
        .gap(Xs)
        .center()
        .w(Len::Px(88.0))
    }

    fn build_horizontal_slider(&mut self, ui: &mut Ui) -> El {
        let id_str = "slider_drive";
        let mut norm = self.params.norm(P::Drive) as f32;
        let active = ui.active(id_str);
        let dx = ui.drag_delta_px(id_str).x;
        let wheel = ui.wheel_over(id_str).y;

        if active && !self.slider_dragging {
            self.slider_dragging = true;
            self.params.begin(P::Drive);
        } else if !active && self.slider_dragging {
            self.slider_dragging = false;
            self.params.end(P::Drive);
        }

        if dx != 0.0 {
            let track_w = ui.rect(id_str).map_or(200.0, |r| r.w).max(20.0);
            norm = (norm + dx / track_w).clamp(0.0, 1.0);
            self.params.update(P::Drive, f64::from(norm));
        } else if wheel != 0.0 {
            norm = (norm - (wheel / 40.0) * 0.05).clamp(0.0, 1.0);
            self.params.set(P::Drive, f64::from(norm));
        }

        let readout = format!("Fine Drive {:.0}%", norm * 100.0);
        let slider_canvas = canvas_sized(move |rect| {
            let cy = rect.h * 0.5;
            let pad = 8.0;
            let usable = (rect.w - 2.0 * pad).max(4.0);
            let thumb_x = pad + usable * norm;

            let mut bg = Path::new();
            bg.move_to(Point::new(pad, cy));
            bg.line_to(Point::new(pad + usable, cy));

            let mut fill = Path::new();
            fill.move_to(Point::new(pad, cy));
            fill.line_to(Point::new(thumb_x.max(pad + 1.0), cy));

            let mut thumb = Path::new();
            thumb.arc(Point::new(thumb_x, cy), 6.0, 0.0, 2.0 * PI);

            vec![
                Draw::stroke(
                    bg,
                    Paint::Solid([0.20, 0.23, 0.28, 1.0]),
                    StrokeStyle {
                        width: 4.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    fill,
                    Paint::Solid([0.92, 0.54, 0.20, 1.0]),
                    StrokeStyle {
                        width: 4.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::fill(thumb, Paint::Solid([0.96, 0.98, 1.0, 1.0])),
            ]
        })
        .h(24.0)
        .full_w()
        .radius(6.0)
        .fill(Role::Field)
        .stroke(Role::Dim, 1.0)
        .control(A11y::new("Fine Drive Slider", "slider"))
        .id(id_str);

        col![
            row![
                text("Drive Slider").text_size(11.5).fill(Role::Dim),
                spacer(),
                text(readout).text_size(11.5).fill(Role::Ink),
            ]
            .align(Align::Center),
            slider_canvas,
        ]
        .gap(Xs)
        .grow(1.0)
    }

    fn build_mode_selector(&mut self, ui: &mut Ui) -> El {
        let modes = [
            (FilterMode::LowPass, "mode_lp", "LP"),
            (FilterMode::BandPass, "mode_bp", "BP"),
            (FilterMode::HighPass, "mode_hp", "HP"),
            (FilterMode::SoftClipOnly, "mode_sc", "Clip"),
        ];
        let current = self.shared.mode.value();
        let mut buttons = Vec::with_capacity(modes.len());
        for (idx, (mode, id_str, label)) in modes.into_iter().enumerate() {
            if ui.clicked(id_str) {
                let norm = idx as f64 / (modes.len() - 1) as f64;
                self.params.set(P::Mode, norm);
            }
            let selected = current == mode;
            let mut container = row![text(label).text_size(11.5).fill(Role::Ink)]
                .size(54.0, 26.0)
                .center()
                .fill(if selected {
                    Role::Primary
                } else {
                    Role::Raised
                })
                .radius(6.0)
                .stroke(Role::Dim, 1.0)
                .control(A11y::new(label, "radio"))
                .id(id_str);
            if selected {
                container = container.stroke(Role::Accent, 1.5);
            }
            buttons.push(container);
        }

        col![
            text("Filter Mode").text_size(11.5).fill(Role::Dim),
            row(buttons).gap(Xs),
        ]
        .gap(Xs)
    }

    /// Offset opacity layers containing small `5x7` direct strokes, union strokes,
    /// and negative-origin clipped strokes — live regression guard for pass-local
    /// stroke coordinate encoding across Vulkan, Metal, and D3D11.
    fn build_stroke_regression_strip(&self, id: &str) -> El {
        let direct_5x7 = canvas_sized(|_rect| {
            // Non-overlapping 5x7 glyph-sized direct stroke path inside an offset opacity layer.
            let mut path = Path::new();
            path.move_to(Point::new(2.0, 2.0));
            path.line_to(Point::new(7.0, 2.0));
            path.move_to(Point::new(2.0, 5.5));
            path.line_to(Point::new(6.0, 5.5));
            path.move_to(Point::new(2.0, 9.0));
            path.line_to(Point::new(7.0, 9.0));
            vec![Draw::stroke(
                path,
                Paint::Solid([0.95, 0.82, 0.28, 1.0]),
                StrokeStyle {
                    width: 1.5,
                    cap: Cap::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
        .size(20.0, 16.0)
        .fill(Role::Field)
        .radius(3.0);

        let union_stroke = canvas_sized(|rect| {
            // Self-intersecting X + loop forces `run.union = true` (two-pass coverage union).
            let w = rect.w.max(24.0);
            let h = rect.h.max(16.0);
            let pts = [
                Point::new(3.0, 3.0),
                Point::new(w - 3.0, h - 3.0),
                Point::new(w - 3.0, 3.0),
                Point::new(3.0, h - 3.0),
                Point::new(w * 0.5, 2.0),
                Point::new(w * 0.5, h - 2.0),
            ];
            vec![Draw::stroke(
                Path::polyline(&pts),
                Paint::Solid([0.32, 0.88, 0.72, 0.90]),
                StrokeStyle {
                    width: 2.5,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
        .size(48.0, 22.0)
        .fill(Role::Field)
        .radius(4.0);

        let neg_origin_clipped = canvas_sized(|rect| {
            // Starts at negative coordinates (-10, -8) inside a `.clip()` container so the
            // stroke bounding box straddles the clipped layer's top-left origin.
            let pts = [
                Point::new(-10.0, -8.0),
                Point::new(rect.w * 0.35, rect.h * 0.65),
                Point::new(rect.w * 0.70, -4.0),
                Point::new(rect.w + 8.0, rect.h * 0.80),
            ];
            vec![Draw::stroke(
                Path::polyline(&pts),
                Paint::Solid([0.96, 0.42, 0.54, 0.95]),
                StrokeStyle {
                    width: 2.25,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            )]
        })
        .size(56.0, 22.0)
        .clip()
        .fill(Role::Field)
        .radius(4.0);

        // Wrapped in an offset opacity layer (`opacity < 1.0`) positioned away from `(0, 0)`.
        row![
            text("Stroke Guard").text_size(10.5).fill(Role::Dim),
            direct_5x7,
            union_stroke,
            neg_origin_clipped,
        ]
        .gap(S)
        .pad(Padding::xy(S.px(), Xs.px()))
        .align(Align::Center)
        .fill(Role::Surface)
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .opacity(0.86)
        .id(id)
    }

    fn build_meter_waveform_canvas(&self) -> El {
        let wave = self.shared.waveform.snapshot();
        let ml = self.meter_l.clamp(0.0, 1.0);
        let mr = self.meter_r.clamp(0.0, 1.0);
        let phase = self.anim_phase;

        canvas_sized(move |rect| {
            let mut draws = Vec::with_capacity(6);
            let w = rect.w.max(40.0);
            let h = rect.h.max(40.0);
            let meter_zone_w = 26.0;
            let wave_w = (w - meter_zone_w - 12.0).max(20.0);
            let mid_y = h * 0.5;

            // Center guide line.
            let mut guide = Path::new();
            guide.move_to(Point::new(6.0, mid_y));
            guide.line_to(Point::new(6.0 + wave_w, mid_y));
            draws.push(Draw::stroke(
                guide,
                Paint::Solid([0.24, 0.28, 0.34, 0.8]),
                StrokeStyle {
                    width: 1.0,
                    ..StrokeStyle::default()
                },
            ));

            // Live waveform polyline (blends real audio ring samples with a gentle idle trace).
            let mut pts = Vec::with_capacity(wave.len());
            for (i, &s) in wave.iter().enumerate() {
                let t = i as f32 / (wave.len().saturating_sub(1).max(1)) as f32;
                let x = 6.0 + t * wave_w;
                let idle = (t * 4.0 * PI + phase).sin() * 0.08;
                let amp = if s.abs() > 1.0e-4 { s } else { idle };
                let y = mid_y - amp.clamp(-1.0, 1.0) * (h * 0.38);
                pts.push(Point::new(x, y));
            }
            draws.push(Draw::stroke(
                Path::polyline(&pts),
                Paint::Solid([0.28, 0.78, 0.96, 1.0]),
                StrokeStyle {
                    width: 2.0,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            ));

            // Stereo L/R vertical peak meters.
            let bar_h = (h - 16.0).max(8.0);
            let base_x = wave_w + 14.0;
            for (idx, level) in [ml, mr].into_iter().enumerate() {
                let x = base_x + idx as f32 * 10.0;
                let mut track = Path::new();
                track.move_to(Point::new(x, 8.0));
                track.line_to(Point::new(x, 8.0 + bar_h));
                draws.push(Draw::stroke(
                    track,
                    Paint::Solid([0.16, 0.19, 0.24, 1.0]),
                    StrokeStyle {
                        width: 6.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ));

                let filled_h = (bar_h * level.max(0.04)).min(bar_h);
                let mut bar = Path::new();
                bar.move_to(Point::new(x, 8.0 + bar_h));
                bar.line_to(Point::new(x, 8.0 + bar_h - filled_h));
                let color = if level > 0.85 {
                    [0.95, 0.32, 0.28, 1.0]
                } else {
                    [0.24, 0.86, 0.56, 1.0]
                };
                draws.push(Draw::stroke(
                    bar,
                    Paint::Solid(color),
                    StrokeStyle {
                        width: 6.0,
                        cap: Cap::Round,
                        ..StrokeStyle::default()
                    },
                ));
            }

            draws
        })
        .h(62.0)
        .full_w()
        .radius(8.0)
        .fill(Role::Field)
        .stroke(Role::Dim, 1.0)
        .id("meter_waveform_canvas")
    }

    fn build_contract_strip(&mut self, ui: &mut Ui) -> El {
        self.process_num_drive(ui);
        self.sync_popup_window(ui);

        if ui.clicked_with("ctx_target", Button::Secondary) {
            self.ctx_menu_open = true;
        }
        if ui.clicked("ctx_bg_btn") {
            self.ctx_bg_clicks = self.ctx_bg_clicks.saturating_add(1);
        }

        let num_focused = ui.focused("num_drive");
        let num_display = if num_focused {
            format!("{}|", self.num_editor.text())
        } else {
            format!("{:.2}", self.shared.drive.value())
        };
        let num_box = col![
            text("Drive Num").text_size(10.5).fill(Role::Dim),
            row![text(num_display).text_size(11.5).fill(Role::Ink)]
                .pad(Padding::xy(S.px(), Xs.px()))
                .size(78.0, 26.0)
                .align(Align::Center)
                .fill(Role::Field)
                .radius(6.0)
                .stroke(
                    if num_focused { Role::Accent } else { Role::Dim },
                    if num_focused { 1.5 } else { 1.0 },
                )
                .clip()
                .control(A11y::new("Drive Numeric Input", "spinbutton"))
                .id("num_drive"),
        ]
        .gap(Xs);

        let ctx_target = row![text("R-Click Menu").text_size(11.5).fill(Role::Ink)]
            .pad(Padding::xy(S.px(), Xs.px()))
            .h(30.0)
            .align(Align::Center)
            .fill(if self.ctx_menu_open {
                Role::Primary
            } else {
                Role::Raised
            })
            .radius(6.0)
            .stroke(Role::Dim, 1.0)
            .id("ctx_target");

        let scroll_v = col![
            text("V-Row 1").text_size(10.5).fill(Role::Ink),
            text("V-Row 2").text_size(10.5).fill(Role::Dim),
            text("V-Row 3").text_size(10.5).fill(Role::Ink),
            text("V-Row 4").text_size(10.5).fill(Role::Dim),
            text("V-Row 5").text_size(10.5).fill(Role::Ink),
            text("V-Row 6").text_size(10.5).fill(Role::Dim),
        ]
        .gap(Xs)
        .pad(Xs)
        .size(96.0, 44.0)
        .fill(Role::Field)
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .scroll_y()
        .id("scroll_contract_v");

        let scroll_h = row![
            row![text("H1").text_size(10.5).fill(Role::Ink)]
                .size(44.0, 24.0)
                .center()
                .fill(Role::Raised)
                .radius(4.0),
            row![text("H2").text_size(10.5).fill(Role::Ink)]
                .size(44.0, 24.0)
                .center()
                .fill(Role::Raised)
                .radius(4.0),
            row![text("H3").text_size(10.5).fill(Role::Ink)]
                .size(44.0, 24.0)
                .center()
                .fill(Role::Raised)
                .radius(4.0),
            row![text("H4").text_size(10.5).fill(Role::Ink)]
                .size(44.0, 24.0)
                .center()
                .fill(Role::Raised)
                .radius(4.0),
            row![text("H5").text_size(10.5).fill(Role::Ink)]
                .size(44.0, 24.0)
                .center()
                .fill(Role::Raised)
                .radius(4.0),
            row![text("H6").text_size(10.5).fill(Role::Ink)]
                .size(44.0, 24.0)
                .center()
                .fill(Role::Raised)
                .radius(4.0),
        ]
        .gap(Xs)
        .pad(Xs)
        .size(96.0, 44.0)
        .align(Align::Center)
        .fill(Role::Field)
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .scroll_x()
        .id("scroll_contract_h");

        let popup_btn = row![
            text(if self.popup_id.is_some() {
                "Close Popup"
            } else {
                "Open Popup"
            })
            .text_size(11.5)
            .fill(Role::Ink)
        ]
        .pad(Padding::xy(S.px(), Xs.px()))
        .h(30.0)
        .align(Align::Center)
        .fill(if self.popup_id.is_some() {
            Role::Accent
        } else {
            Role::Raised
        })
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .id("toggle_popup");

        let bg_btn = row![
            text(format!("Bg ({})", self.ctx_bg_clicks))
                .text_size(11.5)
                .fill(Role::Ink)
        ]
        .pad(Padding::xy(S.px(), Xs.px()))
        .h(30.0)
        .align(Align::Center)
        .fill(Role::Raised)
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .id("ctx_bg_btn");

        row![
            num_box,
            ctx_target,
            scroll_v,
            scroll_h,
            popup_btn,
            spacer(),
            bg_btn,
        ]
        .gap(S)
        .pad(Padding::xy(S.px(), Xs.px()))
        .align(Align::Center)
        .fill(Role::Surface)
        .radius(8.0)
        .stroke(Role::Dim, 1.0)
    }

    fn build_context_menu_overlays(&mut self, ui: &mut Ui) -> (El, El) {
        if self.ctx_menu_open {
            if ui.clicked("ctx_item_boost") {
                self.ctx_last_action = Some("boost".to_owned());
                self.ctx_action_count = self.ctx_action_count.saturating_add(1);
                self.params.set(P::GainDb, 0.9);
                self.ctx_menu_open = false;
            } else if ui.clicked("ctx_item_reset") {
                self.ctx_last_action = Some("reset".to_owned());
                self.ctx_action_count = self.ctx_action_count.saturating_add(1);
                let def = self.params.default_norm(P::GainDb);
                self.params.set(P::GainDb, def);
                self.ctx_menu_open = false;
            } else if ui.clicked("ctx_scrim")
                || (ui.keys().iter().any(|k| k.key == Key::Escape) && !ui.focus_is_text())
            {
                self.ctx_menu_open = false;
            }
        }

        if !self.ctx_menu_open {
            return (El::empty().overlay(), El::empty().overlay());
        }

        let scrim = block(Len::Fill, Len::Fill)
            .fill(Color::from_rgba8(0, 0, 0, 24))
            .id("ctx_scrim")
            .full()
            .overlay();

        let menu_card = col![
            text("Context Actions").text_size(11.5).fill(Role::Dim),
            row![text("Boost Gain").text_size(11.5).fill(Role::Ink)]
                .pad(Padding::xy(S.px(), Xs.px()))
                .full_w()
                .fill(Role::Surface)
                .radius(4.0)
                .stroke(Role::Dim, 1.0)
                .id("ctx_item_boost"),
            row![text("Reset Gain").text_size(11.5).fill(Role::Ink)]
                .pad(Padding::xy(S.px(), Xs.px()))
                .full_w()
                .fill(Role::Surface)
                .radius(4.0)
                .stroke(Role::Dim, 1.0)
                .id("ctx_item_reset"),
        ]
        .gap(Xs)
        .pad(S)
        .w(Len::Px(150.0))
        .fill(Role::Raised)
        .radius(8.0)
        .stroke(Role::Accent, 1.5)
        .id("ctx_menu")
        .overlay_at(28.0, 220.0);

        (scrim, menu_card)
    }

    fn publish_probe(&self, ui: &mut Ui) {
        let Some(probe) = &self.probe else {
            return;
        };
        let mut rects = BTreeMap::new();
        let mut focused_id = None;
        for id in PROBE_WIDGET_IDS {
            if let Some(r) = ui.rect(id) {
                rects.insert(id.to_owned(), r);
            }
            if focused_id.is_none() && ui.focused(id) {
                focused_id = Some(id.to_owned());
            }
        }
        // `Ui::rect` reflects the previous frame's layout pass; when a test probe is attached,
        // request one follow-up frame on initial mount or freshly opened context menu so the
        // harness sees settled rects immediately without polling idle windows.
        if (self.last_tab == 0 && !rects.contains_key("knob_gain"))
            || (self.ctx_menu_open && !rects.contains_key("ctx_item_boost"))
        {
            ui.request_frame();
        }
        let mods = ui.mods();
        let sel = self.note_editor.selection_range();
        let snapshot_popup_open = self.popup_id.is_some();
        let popup_used_real_intent = self.popup_used_real_intent;
        let note_text = self.shared.note_text_string();
        let note_caret = self.note_editor.caret();
        let note_commits = self.note_commits;
        let note_cancels = self.note_cancels;
        let num_text = self.num_editor.text().to_owned();
        let num_editing = self.num_was_focused;
        let num_commits = self.num_commits;
        let num_cancels = self.num_cancels;
        let ctx_menu_open = self.ctx_menu_open;
        let ctx_last_action = self.ctx_last_action.clone();
        let ctx_action_count = self.ctx_action_count;
        let ctx_bg_clicks = self.ctx_bg_clicks;
        let knob_gain_active = ui.active("knob_gain");
        let knob_gain_norm = self.params.norm(P::GainDb);
        let gain_db = self.shared.gain_db.value();
        let focus_is_text = ui.focus_is_text();
        let scroll_v_y = ui.scroll_y("scroll_contract_v");
        let scroll_h_x = ui.scroll_x("scroll_contract_h");
        let status_scroll_y = ui.scroll_y("status_scroll_panel");
        let vp_log = self.viewport_logical;
        let vp_dpi = self.viewport_os_dpi;
        let vp_eff_dpi = ui.viewport().dpi_scale();
        let vp_zoom = self.viewport_effective_zoom;

        probe.update(|s| {
            s.frames_built = s.frames_built.saturating_add(1);
            s.rects = rects;
            s.focused_id = focused_id;
            s.focus_is_text = focus_is_text;
            s.knob_gain_active = knob_gain_active;
            s.knob_gain_norm = knob_gain_norm;
            s.gain_db = gain_db;
            s.note_text = note_text;
            s.note_caret = note_caret;
            s.note_selection = (sel.start, sel.end);
            s.note_commits = note_commits;
            s.note_cancels = note_cancels;
            s.num_text = num_text;
            s.num_editing = num_editing;
            s.num_commits = num_commits;
            s.num_cancels = num_cancels;
            s.ctx_menu_open = ctx_menu_open;
            s.ctx_last_action = ctx_last_action;
            s.ctx_action_count = ctx_action_count;
            s.ctx_bg_clicks = ctx_bg_clicks;
            s.scroll_v_y = scroll_v_y;
            s.scroll_h_x = scroll_h_x;
            s.status_scroll_y = status_scroll_y;
            s.popup_open = snapshot_popup_open;
            s.popup_used_real_intent = popup_used_real_intent;
            s.viewport_logical = vp_log;
            s.viewport_os_dpi = vp_dpi;
            s.viewport_effective_dpi = vp_eff_dpi;
            s.viewport_effective_zoom = vp_zoom;
            s.last_mods = (mods.shift, mods.ctrl, mods.alt, mods.meta);
        });
    }

    fn build_scroll_status_panel(&self) -> El {
        let live_summary = format!(
            "Live State: Gain {} | Drive {} | Mix {} | Cutoff {} | Reso {} | Mode {} | Bypass {} | MIDI note {} (count {}) | Viewport {}",
            self.params.text(P::GainDb),
            self.params.text(P::Drive),
            self.params.text(P::Mix),
            self.params.text(P::CutoffHz),
            self.params.text(P::Resonance),
            self.params.text(P::Mode),
            if self.params.on(P::Bypass) {
                "ON"
            } else {
                "OFF"
            },
            self.shared.midi.last_note(),
            self.shared.midi.note_count(),
            self.viewport_summary,
        );

        col![
            text("MORF 2 Cross-Platform Stress Status (16.0 px)")
                .text_size(16.0)
                .fill(Role::Ink)
                .wrap_text(),
            text(live_summary)
                .text_size(13.5)
                .fill(Role::Accent)
                .wrap_text(),
            text(
                "Paragraph 1 (11.5 px): This scrollable panel exercises wrapped multi-paragraph \
                 text layout, fractional glyph rasterization, scissor clipping, and wheel scroll \
                 accumulation under dynamic host DPI scaling (1.0x, 1.25x, 1.5x, 2.0x)."
            )
            .text_size(11.5)
            .fill(Role::Ink)
            .wrap_text(),
            text(
                "Paragraph 2 (10.5 px): Offset opacity layers validate pass-local stroke \
                 coordinate transforms for small 5x7 direct strokes, overlapping two-pass union \
                 strokes, and negative-origin clipped strokes across Vulkan, Metal, D3D11, and \
                 the parallel CPU reference backend."
            )
            .text_size(10.5)
            .fill(Role::Dim)
            .wrap_text(),
            text(
                "Paragraph 3 (11.5 px): Audio processing stays 100% allocation-free and \
                 denormal-safe across block sizes 1..=4096 and sample rates 22050..=192000 Hz, \
                 handling NaN, Inf, subnormal inputs, MIDI note accents, and rapid automation."
            )
            .text_size(11.5)
            .fill(Role::Dim)
            .wrap_text(),
            text(
                "Paragraph 4 (10.5 px): Host state save/restore persists all automatable \
                 parameters plus active tab selection, preset index, and free-form note text \
                 edited through keyboard and IME composition pipelines."
            )
            .text_size(10.5)
            .fill(Role::Dim)
            .wrap_text(),
        ]
        .gap(S)
        .pad(M)
        .full_w()
        .h(126.0)
        .fill(Role::Field)
        .radius(8.0)
        .stroke(Role::Dim, 1.0)
        .scroll_y()
        .id("status_scroll_panel")
    }

    fn build_note_input_row(&mut self, ui: &mut Ui) -> El {
        self.process_note_input(ui);
        let focused = ui.focused("note_input");
        let base_text = self.shared.note_text_string();
        let display = if self.ime_preedit.is_empty() {
            if focused {
                format!("{base_text}|")
            } else {
                base_text
            }
        } else {
            format!("{base_text}[{}]", self.ime_preedit)
        };

        let field = row![text(display).text_size(13.5).fill(Role::Ink)]
            .pad(Padding::xy(S.px(), Xs.px()))
            .h(30.0)
            .grow(1.0)
            .align(Align::Center)
            .fill(Role::Field)
            .radius(6.0)
            .stroke(
                if focused { Role::Accent } else { Role::Dim },
                if focused { 1.5 } else { 1.0 },
            )
            .clip()
            .control(A11y::new("Persisted Note Input", "textbox"))
            .id("note_input");

        row![text("Note / IME").text_size(11.5).fill(Role::Dim), field,]
            .gap(S)
            .align(Align::Center)
    }

    fn build_preset_strip(&mut self, ui: &mut Ui) -> El {
        let active_preset = self.shared.preset_index.load() as usize;
        let mut items = Vec::with_capacity(FACTORY_PRESETS.len());
        for (idx, preset) in FACTORY_PRESETS.iter().enumerate() {
            let id_str = match idx {
                0 => "preset_0",
                1 => "preset_1",
                _ => "preset_2",
            };
            if ui.clicked(id_str) {
                let _ = apply_preset_from_ui(&mut self.params, &self.shared, idx);
            }
            let selected = active_preset == idx;
            items.push(
                col![
                    text(preset.name).text_size(13.5).fill(Role::Ink),
                    text(preset.note)
                        .text_size(10.5)
                        .fill(Role::Dim)
                        .wrap_text(),
                ]
                .gap(Xs)
                .pad(S)
                .grow(1.0)
                .fill(if selected {
                    Role::Primary
                } else {
                    Role::Raised
                })
                .radius(8.0)
                .stroke(if selected { Role::Accent } else { Role::Dim }, 1.0)
                .control(A11y::new(preset.name, "button"))
                .id(id_str),
            );
        }
        row(items).gap(S)
    }

    fn build_header(&mut self, ui: &mut Ui) -> El {
        let current_tab = self.shared.active_tab_index();
        let mut tab_els = Vec::with_capacity(TAB_TITLES.len());
        for (idx, label) in TAB_TITLES.iter().enumerate() {
            let id_str = match idx {
                0 => "tab_0",
                1 => "tab_1",
                _ => "tab_2",
            };
            if ui.clicked(id_str) {
                self.set_active_tab(idx as u32);
            }
            let active = current_tab == idx as u32;
            tab_els.push(
                row![text(*label).text_size(11.5).fill(Role::Ink)]
                    .pad(Padding::xy(M.px(), Xs.px()))
                    .fill(if active { Role::Primary } else { Role::Raised })
                    .radius(6.0)
                    .stroke(if active { Role::Accent } else { Role::Dim }, 1.0)
                    .control(A11y::new(*label, "tab"))
                    .id(id_str),
            );
        }

        if ui.clicked("toggle_overlay") {
            self.overlay_open = !self.overlay_open;
        }
        if ui.clicked("toggle_bypass") {
            let next = !self.params.on(P::Bypass);
            self.params.set(P::Bypass, if next { 1.0 } else { 0.0 });
        }

        let bypass_on = self.params.on(P::Bypass);
        let overlay_btn = row![text("Inspector").text_size(11.5).fill(Role::Ink)]
            .pad(Padding::xy(S.px(), Xs.px()))
            .fill(if self.overlay_open {
                Role::Accent
            } else {
                Role::Raised
            })
            .radius(6.0)
            .stroke(Role::Dim, 1.0)
            .control(A11y::new("Inspector Overlay", "button"))
            .id("toggle_overlay");

        let bypass_btn = row![
            text(if bypass_on { "Bypassed" } else { "Active" })
                .text_size(11.5)
                .fill(Role::Ink)
        ]
        .pad(Padding::xy(S.px(), Xs.px()))
        .fill(if bypass_on {
            Role::Danger
        } else {
            Role::Success
        })
        .radius(6.0)
        .stroke(Role::Dim, 1.0)
        .control(A11y::new("Bypass", "switch"))
        .id("toggle_bypass");

        row![
            text("MORF Metaplugin").text_size(16.0).fill(Role::Ink),
            row(tab_els).gap(Xs),
            spacer(),
            overlay_btn,
            bypass_btn,
        ]
        .gap(S)
        .pad(Padding::xy(M.px(), S.px()))
        .align(Align::Center)
        .fill(Role::Surface)
        .radius(8.0)
        .stroke(Role::Dim, 1.0)
    }

    fn build_overlay(&mut self, ui: &mut Ui) -> El {
        if self.overlay_open {
            if ui.clicked("overlay_close") {
                self.overlay_open = false;
            }
            let keys = ui.keys().to_vec();
            if keys.iter().any(|k| k.key == Key::Escape) && !ui.focused("note_input") {
                self.overlay_open = false;
            }
        }

        let card_body = col![
            row![
                text("Inspector Popover").text_size(13.5).fill(Role::Ink),
                spacer(),
                row![text("Close").text_size(11.5).fill(Role::Ink)]
                    .pad(Padding::xy(S.px(), Xs.px()))
                    .fill(Role::Raised)
                    .radius(4.0)
                    .stroke(Role::Dim, 1.0)
                    .control(A11y::new("Close Inspector", "button"))
                    .id("overlay_close"),
            ]
            .align(Align::Center),
            text(format!("Viewport: {}", self.viewport_summary))
                .text_size(11.5)
                .fill(Role::Accent),
            text(format!(
                "Active Tab: {} | Preset: {}",
                TAB_TITLES[self.shared.active_tab_index() as usize],
                FACTORY_PRESETS
                    .get(self.shared.preset_index.load() as usize)
                    .map_or("Custom", |p| p.name)
            ))
            .text_size(10.5)
            .fill(Role::Dim)
            .wrap_text(),
            text(format!(
                "Persisted Note: {}",
                self.shared.note_text_string()
            ))
            .text_size(10.5)
            .fill(Role::Ink)
            .wrap_text(),
        ]
        .gap(S)
        .pad(M)
        .w(Len::Px(280.0))
        .fill(Role::Raised)
        .radius(10.0)
        .stroke(Role::Accent, 1.5);

        popover(ui, "inspector_popover", self.overlay_open, card_body).overlay_at(240.0, 72.0)
    }
}

impl View for MetapluginView {
    fn build(&mut self, ui: &mut Ui) -> El {
        ui.set_color_tokens(metaplugin_color_tokens());
        self.params.flush();
        let (peak_l, peak_r) = self
            .shared
            .waveform
            .take_peaks_if_updated(&mut self.last_peak_gen)
            .unwrap_or((0.0, 0.0));
        self.meter_l = peak_l.max(self.meter_l * 0.85);
        self.meter_r = peak_r.max(self.meter_r * 0.85);
        if self.meter_l <= 0.005 {
            self.meter_l = 0.0;
        }
        if self.meter_r <= 0.005 {
            self.meter_r = 0.0;
        }
        self.anim_phase = (self.anim_phase + 0.08) % (2.0 * PI);
        self.last_tab = self.shared.active_tab_index();

        let header = self.build_header(ui);
        let stroke_guard = self.build_stroke_regression_strip("stroke_regression_layer");
        let note_row = self.build_note_input_row(ui);

        let body = match self.last_tab {
            0 => {
                let knobs = row![
                    self.build_knob(ui, "knob_gain", P::GainDb, "Gain"),
                    self.build_knob(ui, "knob_drive", P::Drive, "Drive"),
                    self.build_knob(ui, "knob_mix", P::Mix, "Mix"),
                    self.build_knob(ui, "knob_cutoff", P::CutoffHz, "Cutoff"),
                    self.build_knob(ui, "knob_reso", P::Resonance, "Resonance"),
                ]
                .gap(S)
                .justify(Justify::SpaceEvenly)
                .pad(S)
                .fill(Role::Surface)
                .radius(8.0)
                .stroke(Role::Dim, 1.0);

                let controls_row = row![
                    self.build_horizontal_slider(ui),
                    self.build_mode_selector(ui),
                ]
                .gap(M)
                .pad(S)
                .align(Align::Center)
                .fill(Role::Surface)
                .radius(8.0)
                .stroke(Role::Dim, 1.0);

                col![
                    knobs,
                    controls_row,
                    self.build_meter_waveform_canvas(),
                    self.build_contract_strip(ui),
                ]
                .gap(S)
            }
            1 => col![
                self.build_scroll_status_panel(),
                self.build_meter_waveform_canvas(),
                // Additional offset opacity stroke panel at larger scale on Tab 1.
                row![
                    self.build_stroke_regression_strip("stroke_regression_layer_tab1"),
                    col![
                        text("Fractional Typography Check (13.5 px)")
                            .text_size(13.5)
                            .fill(Role::Ink),
                        text("10.5 px detail line / 11.5 px body / 16.0 px heading")
                            .text_size(10.5)
                            .fill(Role::Dim)
                            .wrap_text(),
                    ]
                    .gap(Xs)
                    .grow(1.0),
                ]
                .gap(M)
                .pad(S)
                .align(Align::Center)
                .fill(Role::Surface)
                .radius(8.0)
                .stroke(Role::Dim, 1.0)
                .opacity(0.92),
            ]
            .gap(S),
            _ => col![
                self.build_preset_strip(ui),
                self.build_scroll_status_panel(),
            ]
            .gap(S),
        };

        let base = col![header, stroke_guard, body, note_row,]
            .gap(S)
            .pad(M)
            .full()
            .fill(Role::Background);

        let overlay = self.build_overlay(ui);
        let (ctx_scrim, ctx_menu) = self.build_context_menu_overlays(ui);
        self.publish_probe(ui);

        stack![base, overlay, ctx_scrim, ctx_menu].full()
    }

    fn changed(&mut self) -> bool {
        self.last_tab != self.shared.active_tab_index()
            || self.last_peak_gen != self.shared.waveform.peak_generation()
    }

    fn wants_frame(&self) -> bool {
        continuous_animation_enabled()
            || self.meter_l > 0.005
            || self.meter_r > 0.005
            || self.shared.midi.active_notes() > 0
    }

    fn cancel(&mut self, _ui: &mut Ui) {
        if let Some(p) = self.active_drag.take() {
            self.params.end(p);
        }
        if self.slider_dragging {
            self.slider_dragging = false;
            self.params.end(P::Drive);
        }
        self.ime_preedit.clear();
        self.params.cancel();
    }

    fn host_bounds(&self) -> Option<HostBounds> {
        Some(Self::bounds())
    }

    fn viewport_changed(&mut self, viewport: &ViewportState) {
        self.viewport_logical = viewport.host_logical;
        self.viewport_os_dpi = viewport.os_dpi;
        self.viewport_effective_dpi = viewport.dpi_scale();
        self.viewport_effective_zoom = viewport.effective_zoom();
        self.viewport_summary = format!(
            "{:.0}x{:.0} @ {:.2}x (zoom {:.2}x)",
            viewport.host_logical.0,
            viewport.host_logical.1,
            viewport.dpi_scale(),
            viewport.effective_zoom()
        );
    }

    fn claims_key(&self, key: &Key, _mods: Mods) -> bool {
        matches!(key, Key::Escape) && (self.overlay_open || self.ctx_menu_open)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::host::Driver;

    #[test]
    fn l4b04_meter_decays_to_zero_hz_idle_after_loud_audio_stops() {
        let shared = Arc::new(MetapluginParams::default());
        shared.waveform.store_peaks(1.0, 0.9);
        let view = MetapluginView::headless(Arc::clone(&shared));
        let mut drv = Driver::new(view, Ui::new(Look::default()), Size::new(760.0, 520.0), 1.0);

        // First frame consumes the published peak generation and starts decay animation.
        assert!(drv.view_mut().changed());
        let _ = drv.advance(1.0 / 60.0);
        assert!(
            drv.view().wants_frame(),
            "loud peak must initially drive meter decay frames"
        );

        // With audio stopped (no further `store_peaks`), decay must converge cleanly to 0 Hz idle.
        let mut settled = false;
        for _ in 0..64 {
            let _ = drv.advance(1.0 / 60.0);
            if !drv.view().wants_frame() {
                settled = true;
                break;
            }
        }
        assert!(
            settled,
            "meter must decay to 0.0 and stop requesting frames once audio processing stops"
        );
        assert!(
            !drv.view_mut().changed(),
            "settled view must report changed() == false until a new audio peak generation arrives"
        );

        // A fresh loud block must immediately wake the view via peak_generation().
        shared.waveform.store_peaks(0.8, 0.8);
        assert!(drv.view_mut().changed());
        let _ = drv.advance(1.0 / 60.0);
        assert!(drv.view().wants_frame());
    }

    #[test]
    fn l4b01_frames_built_and_frames_presented_are_tracked_independently() {
        let shared = Arc::new(MetapluginParams::default());
        let probe = ContractProbe::new();
        let view = MetapluginView::new(
            UiParams::local(&LocalParams::new(Arc::clone(&shared)), || {}),
            Arc::clone(&shared),
            None,
            Some(probe.clone()),
        );
        let mut drv = Driver::new(view, Ui::new(Look::default()), Size::new(760.0, 520.0), 1.0);

        // Building frames without real presentation receipts must advance frames_built ONLY.
        let _ = drv.advance(1.0 / 60.0);
        drv.mark_dirty();
        let _ = drv.advance(1.0 / 60.0);
        let snap = probe.snapshot();
        assert_eq!(snap.frames_built, 2);
        assert_eq!(
            snap.frames_presented, 0,
            "View::build alone must never inflate frames_presented"
        );

        // Recording a real presentation receipt advances frames_presented independently.
        probe.present_counter().fetch_add(1, Ordering::Release);
        let snap2 = probe.snapshot();
        assert_eq!(snap2.frames_built, 2);
        assert_eq!(snap2.frames_presented, 1);
    }
}
