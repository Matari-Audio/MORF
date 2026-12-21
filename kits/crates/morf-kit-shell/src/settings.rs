//! Composable Settings panel supporting Sidebar, Tabs, and ModalCard layouts, built-in common
//! preferences (UI scale, reduced motion, tooltips, diagnostics opt-out enabled by default),
//! hoisted floating popups, and pluggable custom tabs.

use morf::Ui;
use morf::dsl::Elevation;
use morf::prelude::{A11y, Align, Cursor, El, Len, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, panel, rule};

use crate::{
    escape_consumed, escape_pressed, shell_button, shell_row, shell_section, shell_select,
    shell_toggle, vrule,
};

/// Structural layout for [`settings_panel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsLayout {
    /// Left navigation sidebar with active tab header and scrollable body on the right.
    #[default]
    Sidebar,
    /// Horizontal top tab strip over the scrollable tab body.
    Tabs,
    /// Compact single-card modal layout (shows a compact tab strip only when multiple tabs exist).
    ModalCard,
}

/// Shared application preferences built into the default General tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommonSettings {
    pub ui_scale_pct: u16,
    pub ui_scale_choices: Vec<u16>,
    pub reduced_motion: bool,
    pub show_tooltips: bool,
    /// Whether anonymous diagnostics auto-upload is enabled (`true` by default; opt-out toggle).
    pub diagnostics_opt_in: bool,
}

impl CommonSettings {
    /// Sets whether anonymous diagnostics auto-upload is enabled.
    #[must_use]
    pub fn with_diagnostics_enabled(mut self, enabled: bool) -> Self {
        self.diagnostics_opt_in = enabled;
        self
    }
}

impl Default for CommonSettings {
    fn default() -> Self {
        Self {
            ui_scale_pct: 100,
            ui_scale_choices: vec![75, 100, 125, 150, 200],
            reduced_motion: false,
            show_tooltips: true,
            diagnostics_opt_in: true,
        }
    }
}

/// A caller-supplied tab injected into [`settings_panel`] (e.g. Audio, MIDI, or a private
/// plugin-specific license tab).
#[derive(Debug, Clone)]
pub struct SettingsTab {
    pub id: String,
    pub label: String,
    pub body: El,
}

impl SettingsTab {
    /// Creates a new custom settings tab.
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, body: El) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            body,
        }
    }
}

/// Configuration for [`settings_panel`].
#[derive(Debug)]
pub struct SettingsSpec<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub layout: SettingsLayout,
    pub show_common_tab: bool,
    pub common_tab_label: &'a str,
    pub custom_tabs: Vec<SettingsTab>,
    pub footer: Vec<El>,
}

impl<'a> SettingsSpec<'a> {
    /// Default sidebar settings panel with the built-in General tab enabled.
    #[must_use]
    pub fn new(id: &'a str) -> Self {
        Self {
            id,
            title: "Settings",
            layout: SettingsLayout::Sidebar,
            show_common_tab: true,
            common_tab_label: "General",
            custom_tabs: Vec::new(),
            footer: Vec::new(),
        }
    }
}

/// Persistent UI state for [`settings_panel`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SettingsState {
    pub active_tab: usize,
    pub scale_menu_open: bool,
    pub common: CommonSettings,
}

impl SettingsState {
    /// Sets whether anonymous diagnostics auto-upload is enabled in `self.common`.
    #[must_use]
    pub fn with_diagnostics_enabled(mut self, enabled: bool) -> Self {
        self.common = self.common.with_diagnostics_enabled(enabled);
        self
    }
}

/// Output of [`settings_panel`] for the current frame.
#[derive(Debug, Clone)]
pub struct SettingsOutput {
    pub el: El,
    /// Hoisted floating popup (e.g. open scale dropdown) so the caller can render it above the
    /// clipped settings container.
    pub floating: Option<El>,
    pub open: bool,
    pub changed: bool,
    /// `Some(enabled)` on the frame the user toggles anonymous diagnostics, `None` otherwise.
    ///
    /// Host shells can persist this opt-out signal without coupling `morf-kit-shell` to runtime
    /// diagnostics crates.
    pub diagnostics_toggled: Option<bool>,
}

fn tab_button(ui: &mut Ui, t: &Tokens, id: &str, label: &str, active: bool) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let bc = t.chrome.button;
    let (fill, ink) = if active {
        (t.tone(bc.active_fill), t.tone(bc.active_ink))
    } else {
        (
            t.tone(Tone::Surface).mix(t.tone(bc.hover_fill), h),
            t.tone(Tone::Ink),
        )
    };
    let el = row([ink_text(t, label, Type::Label, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.s, 0.0))
        .radius(t.chrome.field.radius)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(label, "tab").value(if active { "selected" } else { "" }))
        .focusable()
        .id(id);
    (el, clicked)
}

/// Standalone row for toggling anonymous diagnostics auto-upload (opt-out by default).
///
/// Renders the canonical `"Anonymous diagnostics"` label paired with a switch control (`id`, a11y
/// name `"Share anonymous diagnostics"`), mutates `*enabled` in place when activated, and returns
/// `(row_el, Some(new_enabled))` on the frame it is toggled (or `(row_el, None)` otherwise).
///
/// Shared by [`settings_panel`]'s built-in Privacy section so custom Settings popovers inherit the
/// exact same row layout, copy, and accessibility semantics with a single call.
pub fn diagnostics_opt_out_row(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    enabled: &mut bool,
) -> (El, Option<bool>) {
    let (toggle_el, hit) = shell_toggle(ui, t, id, "Share anonymous diagnostics", enabled);
    let toggled = hit.then_some(*enabled);
    (shell_row(t, "Anonymous diagnostics", toggle_el), toggled)
}

fn build_common_tab(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    state: &mut SettingsState,
    floating: &mut Option<El>,
    changed: &mut bool,
    diagnostics_toggled: &mut Option<bool>,
) -> El {
    let scale_labels: Vec<String> = state
        .common
        .ui_scale_choices
        .iter()
        .map(|s| format!("{s}%"))
        .collect();
    let scale_refs: Vec<&str> = scale_labels.iter().map(String::as_str).collect();
    let mut selected = state
        .common
        .ui_scale_choices
        .iter()
        .position(|&s| s == state.common.ui_scale_pct)
        .unwrap_or(0);
    let scale_id = format!("{id}.common.scale");
    let (scale_el, scale_pop, scale_changed) = shell_select(
        ui,
        t,
        &scale_id,
        &mut state.scale_menu_open,
        &mut selected,
        &scale_refs,
    );
    if scale_pop.is_some() {
        *floating = scale_pop;
    }
    if scale_changed
        && let Some(&pct) = state.common.ui_scale_choices.get(selected)
        && pct != state.common.ui_scale_pct
    {
        state.common.ui_scale_pct = pct;
        *changed = true;
    }

    let motion_id = format!("{id}.common.reduced_motion");
    let (motion_el, motion_hit) = shell_toggle(
        ui,
        t,
        &motion_id,
        "Reduced motion",
        &mut state.common.reduced_motion,
    );
    if motion_hit {
        *changed = true;
    }

    let tips_id = format!("{id}.common.tooltips");
    let (tips_el, tips_hit) = shell_toggle(
        ui,
        t,
        &tips_id,
        "Show tooltips",
        &mut state.common.show_tooltips,
    );
    if tips_hit {
        *changed = true;
    }

    let diag_id = format!("{id}.common.diagnostics");
    let (diag_row, diag_toggled) =
        diagnostics_opt_out_row(ui, t, &diag_id, &mut state.common.diagnostics_opt_in);
    if let Some(enabled) = diag_toggled {
        *changed = true;
        *diagnostics_toggled = Some(enabled);
    }

    col([
        shell_section(
            t,
            "Interface",
            vec![
                shell_row(t, "UI scale", scale_el),
                shell_row(t, "Reduced motion", motion_el),
                shell_row(t, "Show tooltips", tips_el),
            ],
        ),
        rule(t),
        shell_section(t, "Privacy", vec![diag_row]),
    ])
    .gap(t.space.m)
    .align(Align::Stretch)
}

/// Renders a composable Settings panel with the chosen [`SettingsLayout`], built-in common
/// controls, pluggable `custom_tabs`, and a hoisted `floating` popup slot.
pub fn settings_panel(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut SettingsState,
    spec: SettingsSpec<'_>,
) -> SettingsOutput {
    let had_popup = state.scale_menu_open;
    let esc = escape_pressed(ui);
    let esc_consumed = escape_consumed(ui);
    let close_id = format!("{}.close", spec.id);
    let (close_btn, close_hit) = shell_button(ui, t, &close_id, "Close", false);
    if esc && had_popup {
        state.scale_menu_open = false;
    }
    let open = !(close_hit || (esc && !had_popup && !esc_consumed));
    if !open {
        state.scale_menu_open = false;
    }

    let mut floating: Option<El> = None;
    let mut changed = false;
    let mut diagnostics_toggled: Option<bool> = None;

    let tab_count = spec.custom_tabs.len() + usize::from(spec.show_common_tab);
    if tab_count == 0 {
        let empty = panel(t, Tone::Surface, [close_btn])
            .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
            .elevation(Elevation::Floating)
            .a11y(A11y::new(spec.title, "dialog"))
            .id(spec.id);
        return SettingsOutput {
            el: empty,
            floating,
            open,
            changed,
            diagnostics_toggled,
        };
    }

    if state.active_tab >= tab_count {
        state.active_tab = 0;
    }

    // Resolve navigation clicks/keyboard activations first so switching away from the General tab
    // clears `scale_menu_open` before `build_common_tab` can emit a floating popup.
    let mut tab_headers: Vec<(String, String)> = Vec::with_capacity(tab_count);
    if spec.show_common_tab {
        tab_headers.push(("common".to_owned(), spec.common_tab_label.to_owned()));
    }
    for tab in &spec.custom_tabs {
        tab_headers.push((tab.id.clone(), tab.label.clone()));
    }
    for (idx, (tid_part, _)) in tab_headers.iter().enumerate() {
        let tid = format!("{}.tab.{tid_part}", spec.id);
        if activated(ui, &tid) && idx != state.active_tab {
            state.active_tab = idx;
            state.scale_menu_open = false;
        }
    }

    let nav_els: Vec<El> = tab_headers
        .iter()
        .enumerate()
        .map(|(idx, (tid_part, label))| {
            let tid = format!("{}.tab.{tid_part}", spec.id);
            let (btn, _) = tab_button(ui, t, &tid, label, idx == state.active_tab);
            btn
        })
        .collect();

    let common_active = spec.show_common_tab && state.active_tab == 0;
    if !common_active {
        state.scale_menu_open = false;
    }

    let active = if common_active {
        let common_body = build_common_tab(
            ui,
            t,
            spec.id,
            state,
            &mut floating,
            &mut changed,
            &mut diagnostics_toggled,
        );
        SettingsTab::new("common", spec.common_tab_label, common_body)
    } else {
        let custom_idx = state.active_tab - usize::from(spec.show_common_tab);
        let mut custom = spec.custom_tabs;
        custom.swap_remove(custom_idx)
    };
    if !open {
        floating = None;
    }
    let scroll_body = col([active.body])
        .align(Align::Stretch)
        .scroll()
        .id(format!("{}.body.{}", spec.id, active.id))
        .min_h(0.0)
        .grow(1.0);

    let mut pane_items: Vec<El> = Vec::new();
    match spec.layout {
        SettingsLayout::Sidebar => {
            let header = row([
                ink_text(t, &active.label, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1),
                spacer(),
                close_btn,
            ])
            .gap(t.space.s)
            .align(Align::Center);
            pane_items.push(header);
            pane_items.push(rule(t));
            pane_items.push(scroll_body);
            if !spec.footer.is_empty() {
                pane_items.push(rule(t));
                pane_items.push(row(spec.footer).gap(t.space.s).align(Align::Center));
            }
            let sidebar = col(nav_els)
                .gap(t.space.xxs)
                .align(Align::Stretch)
                .w(t.text.body * 11.0)
                .fixed();
            let content = col(pane_items)
                .gap(t.space.s)
                .align(Align::Stretch)
                .min_w(0.0)
                .min_h(0.0)
                .grow(1.0);
            let el = panel(
                t,
                Tone::Surface,
                [row([sidebar, vrule(t), content])
                    .gap(t.space.m)
                    .align(Align::Stretch)
                    .min_h(0.0)
                    .grow(1.0)],
            )
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
            .max_w(t.text.body * 52.0)
            .max_h(t.text.body * 42.0)
            .min_w(0.0)
            .min_h(0.0)
            .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
            .elevation(Elevation::Floating)
            .a11y(A11y::new(spec.title, "dialog"))
            .id(spec.id);
            SettingsOutput {
                el,
                floating,
                open,
                changed,
                diagnostics_toggled,
            }
        }
        SettingsLayout::Tabs | SettingsLayout::ModalCard => {
            let header = row([
                ink_text(t, spec.title, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1),
                spacer(),
                close_btn,
            ])
            .gap(t.space.s)
            .align(Align::Center);
            pane_items.push(header);
            let show_strip = matches!(spec.layout, SettingsLayout::Tabs) || nav_els.len() > 1;
            if show_strip {
                pane_items.push(row(nav_els).gap(t.space.xs).align(Align::Center));
            }
            pane_items.push(rule(t));
            pane_items.push(scroll_body);
            if !spec.footer.is_empty() {
                pane_items.push(rule(t));
                pane_items.push(row(spec.footer).gap(t.space.s).align(Align::Center));
            }
            let max_w = if matches!(spec.layout, SettingsLayout::ModalCard) {
                t.text.body * 38.0
            } else {
                t.text.body * 50.0
            };
            let el = panel(t, Tone::Surface, pane_items)
                .w(Len::Pct(100.0))
                .h(Len::Pct(100.0))
                .max_w(max_w)
                .max_h(t.text.body * 40.0)
                .min_w(0.0)
                .min_h(0.0)
                .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
                .elevation(Elevation::Floating)
                .a11y(A11y::new(spec.title, "dialog"))
                .id(spec.id);
            SettingsOutput {
                el,
                floating,
                open,
                changed,
                diagnostics_toggled,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Input, Key, stack};
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn settings_panel_switches_custom_tabs_toggles_and_hoists_popup() {
        let tokens = Tokens::default();
        let mut state = SettingsState::default();
        let mut bench = Bench::new((720.0, 560.0));
        let mut last_changed = false;
        let mut last_open = true;
        let mut has_floating = false;

        let step = |ui: &mut Ui,
                    state: &mut SettingsState,
                    last_changed: &mut bool,
                    last_open: &mut bool,
                    has_floating: &mut bool| {
            let mut spec = SettingsSpec::new("settings");
            spec.custom_tabs.push(SettingsTab::new(
                "audio",
                "Audio",
                ink_text(
                    &tokens,
                    "Audio settings",
                    Type::Body,
                    Face::Body,
                    tokens.tone(Tone::Ink),
                ),
            ));
            let out = settings_panel(ui, &tokens, state, spec);
            *last_changed = out.changed;
            *last_open = out.open;
            *has_floating = out.floating.is_some();
            if let Some(pop) = out.floating {
                stack([out.el, pop])
            } else {
                out.el
            }
        };

        bench.frame(Input::default(), &mut |ui| {
            step(
                ui,
                &mut state,
                &mut last_changed,
                &mut last_open,
                &mut has_floating,
            )
        });
        assert!(last_open);
        assert!(!has_floating);

        // Toggle reduced motion.
        let motion_pos = centre(bench.rect("settings.common.reduced_motion"));
        bench.click(motion_pos, &mut |ui| {
            step(
                ui,
                &mut state,
                &mut last_changed,
                &mut last_open,
                &mut has_floating,
            )
        });
        assert!(state.common.reduced_motion);
        assert!(last_changed);

        // Open scale dropdown -> hoists floating popup.
        let scale_pos = centre(bench.rect("settings.common.scale"));
        bench.click(scale_pos, &mut |ui| {
            step(
                ui,
                &mut state,
                &mut last_changed,
                &mut last_open,
                &mut has_floating,
            )
        });
        assert!(state.scale_menu_open);
        assert!(has_floating);

        // Escape closes popup first, keeping panel open.
        bench.key(Key::Escape, &mut |ui| {
            step(
                ui,
                &mut state,
                &mut last_changed,
                &mut last_open,
                &mut has_floating,
            )
        });
        assert!(!state.scale_menu_open);
        assert!(last_open);

        // Switch to custom Audio tab.
        let audio_tab = centre(bench.rect("settings.tab.audio"));
        bench.click(audio_tab, &mut |ui| {
            step(
                ui,
                &mut state,
                &mut last_changed,
                &mut last_open,
                &mut has_floating,
            )
        });
        assert_eq!(state.active_tab, 1);

        // Escape now closes the panel.
        bench.key(Key::Escape, &mut |ui| {
            step(
                ui,
                &mut state,
                &mut last_changed,
                &mut last_open,
                &mut has_floating,
            )
        });
        assert!(!last_open);
    }

    #[test]
    fn settings_panel_supports_tabs_and_modal_card_layouts() {
        let tokens = Tokens::default();
        for layout in [
            SettingsLayout::Sidebar,
            SettingsLayout::Tabs,
            SettingsLayout::ModalCard,
        ] {
            let mut state = SettingsState::default();
            let mut bench = Bench::new((640.0, 480.0));
            bench.frame(Input::default(), &mut |ui| {
                let mut spec = SettingsSpec::new("s");
                spec.layout = layout;
                settings_panel(ui, &tokens, &mut state, spec).el
            });
            assert!(bench.rect("s").w > 0.0);
        }
    }

    #[test]
    fn diagnostics_defaults_enabled_and_toggle_emits_opt_out_signal() {
        assert!(CommonSettings::default().diagnostics_opt_in);
        assert!(SettingsState::default().common.diagnostics_opt_in);
        assert!(
            !CommonSettings::default()
                .with_diagnostics_enabled(false)
                .diagnostics_opt_in
        );
        assert!(
            !SettingsState::default()
                .with_diagnostics_enabled(false)
                .common
                .diagnostics_opt_in
        );
        assert!(
            SettingsState::default()
                .with_diagnostics_enabled(false)
                .with_diagnostics_enabled(true)
                .common
                .diagnostics_opt_in
        );

        let tokens = Tokens::default();
        let mut state = SettingsState::default();
        let mut bench = Bench::new((720.0, 560.0));
        let mut last_changed = false;
        let mut last_diag_toggled: Option<bool> = None;

        let step = |ui: &mut Ui,
                    state: &mut SettingsState,
                    last_changed: &mut bool,
                    last_diag_toggled: &mut Option<bool>| {
            let out = settings_panel(ui, &tokens, state, SettingsSpec::new("settings"));
            *last_changed = out.changed;
            *last_diag_toggled = out.diagnostics_toggled;
            out.el
        };

        // Initial idle frame: diagnostics ON by default, no toggle event emitted.
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_changed, &mut last_diag_toggled)
        });
        assert!(state.common.diagnostics_opt_in);
        assert!(!last_changed);
        assert_eq!(last_diag_toggled, None);

        // Clicking an unrelated toggle sets `changed` without firing `diagnostics_toggled`.
        let motion_pos = centre(bench.rect("settings.common.reduced_motion"));
        bench.click(motion_pos, &mut |ui| {
            step(ui, &mut state, &mut last_changed, &mut last_diag_toggled)
        });
        assert!(state.common.reduced_motion);
        assert!(last_changed);
        assert_eq!(last_diag_toggled, None);

        // Clicking diagnostics opts out (`true -> false`) and emits `Some(false)`.
        let diag_pos = centre(bench.rect("settings.common.diagnostics"));
        bench.click(diag_pos, &mut |ui| {
            step(ui, &mut state, &mut last_changed, &mut last_diag_toggled)
        });
        assert!(!state.common.diagnostics_opt_in);
        assert!(last_changed);
        assert_eq!(last_diag_toggled, Some(false));

        // Subsequent frame without clicking emits `None`.
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_changed, &mut last_diag_toggled)
        });
        assert!(!state.common.diagnostics_opt_in);
        assert!(!last_changed);
        assert_eq!(last_diag_toggled, None);

        // Clicking diagnostics again re-enables (`false -> true`) and emits `Some(true)`.
        let diag_pos = centre(bench.rect("settings.common.diagnostics"));
        bench.click(diag_pos, &mut |ui| {
            step(ui, &mut state, &mut last_changed, &mut last_diag_toggled)
        });
        assert!(state.common.diagnostics_opt_in);
        assert!(last_changed);
        assert_eq!(last_diag_toggled, Some(true));

        // Subsequent frame without clicking emits `None` again.
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_changed, &mut last_diag_toggled)
        });
        assert!(state.common.diagnostics_opt_in);
        assert!(!last_changed);
        assert_eq!(last_diag_toggled, None);
    }

    fn collect_texts(el: &El, out: &mut Vec<String>) {
        if let morf::prelude::ElKind::Text(ref s) = el.kind {
            out.push(s.as_str().to_owned());
        }
        for child in &el.children {
            collect_texts(child, out);
        }
    }

    fn find_row_containing_id(el: &El, target: morf::Id) -> Option<&El> {
        if el.children.iter().any(|c| c.id == Some(target)) {
            return Some(el);
        }
        el.children
            .iter()
            .find_map(|c| find_row_containing_id(c, target))
    }

    #[test]
    fn diagnostics_opt_out_row_toggles_standalone_and_matches_settings_panel_parity() {
        let tokens = Tokens::default();
        let mut enabled = true;
        let mut last_toggled: Option<bool> = None;
        let mut bench = Bench::new((480.0, 120.0));

        let step = |ui: &mut Ui, enabled: &mut bool, last_toggled: &mut Option<bool>| {
            let (row_el, toggled) = diagnostics_opt_out_row(ui, &tokens, "custom.diag", enabled);
            *last_toggled = toggled;
            row_el
        };

        // Idle frame: stays enabled, emits None.
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut enabled, &mut last_toggled)
        });
        assert!(enabled);
        assert_eq!(last_toggled, None);

        // Click opts out (`true -> false`) and emits `Some(false)`.
        let pos = centre(bench.rect("custom.diag"));
        bench.click(pos, &mut |ui| step(ui, &mut enabled, &mut last_toggled));
        assert!(!enabled);
        assert_eq!(last_toggled, Some(false));

        // Next idle frame emits `None`.
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut enabled, &mut last_toggled)
        });
        assert!(!enabled);
        assert_eq!(last_toggled, None);

        // Click opts back in (`false -> true`) and emits `Some(true)`.
        let pos = centre(bench.rect("custom.diag"));
        bench.click(pos, &mut |ui| step(ui, &mut enabled, &mut last_toggled));
        assert!(enabled);
        assert_eq!(last_toggled, Some(true));

        // Single-source parity: standalone row and `settings_panel` produce identical copy & a11y
        // for both `true` and `false` states.
        for initial in [true, false] {
            let mut standalone_ui = Ui::default();
            standalone_ui.set_accessibility(true);
            let mut standalone_flag = initial;
            let (standalone_row, standalone_sig) = diagnostics_opt_out_row(
                &mut standalone_ui,
                &tokens,
                "standalone.diag",
                &mut standalone_flag,
            );
            assert_eq!(standalone_sig, None);

            let mut panel_ui = Ui::default();
            panel_ui.set_accessibility(true);
            let mut panel_state = SettingsState::default().with_diagnostics_enabled(initial);
            let panel_out = settings_panel(
                &mut panel_ui,
                &tokens,
                &mut panel_state,
                SettingsSpec::new("settings"),
            );
            let panel_diag_id = morf::Id::of("settings.common.diagnostics");
            let panel_row = find_row_containing_id(&panel_out.el, panel_diag_id)
                .expect("settings_panel contains diagnostics row");

            let mut standalone_texts = Vec::new();
            collect_texts(&standalone_row, &mut standalone_texts);
            let mut panel_texts = Vec::new();
            collect_texts(panel_row, &mut panel_texts);
            assert_eq!(standalone_texts, panel_texts);
            assert_eq!(
                standalone_texts,
                vec![
                    "Anonymous diagnostics".to_owned(),
                    if initial { "On" } else { "Off" }.to_owned()
                ]
            );

            let standalone_toggle = standalone_row
                .children
                .iter()
                .find(|c| c.id == Some(morf::Id::of("standalone.diag")))
                .expect("standalone toggle present");
            let panel_toggle = panel_row
                .children
                .iter()
                .find(|c| c.id == Some(panel_diag_id))
                .expect("panel toggle present");
            let sa = standalone_toggle.a11y.as_deref().expect("standalone a11y");
            let pa = panel_toggle.a11y.as_deref().expect("panel a11y");
            assert_eq!(sa.name, pa.name);
            assert_eq!(sa.role, pa.role);
            assert_eq!(sa.value, pa.value);
            assert_eq!(sa.name, "Share anonymous diagnostics");
            assert_eq!(sa.role, "switch");
        }
    }
}
