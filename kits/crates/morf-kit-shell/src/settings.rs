//! Composable Settings panel supporting Sidebar, Tabs, and ModalCard layouts, built-in common
//! preferences (UI scale, reduced motion, tooltips, diagnostics opt-out enabled by default),
//! hoisted floating popups, and lazy pluggable custom tabs.

use std::fmt;

use crate::sheet;
use morf::Ui;
use morf::prelude::{A11y, Align, El, GridTrack, Id, Len, col, grid, row, spacer};
use morf_kit::plane::{self, State};
use morf_kit::{Face, RadiusRole, Tokens, Tone, Type, Value, activated, ink_text};
use morf_kit_controls::{Variant, button, close_btn, toggle};

use morf_kit::behavior::{consume_escape, escape_consumed};

use crate::{escape_pressed, part, rows, shell_row};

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

type TabBuilder<'a> = Box<dyn FnOnce(&mut Ui, &Tokens) -> El + 'a>;

/// A tab of the caller's own in [`settings_panel`]. Only the open tab is built.
pub struct SettingsTab<'a> {
    pub id: String,
    pub label: String,
    build: TabBuilder<'a>,
}

impl fmt::Debug for SettingsTab<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsTab")
            .field("id", &self.id)
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl<'a> SettingsTab<'a> {
    /// A tab whose `body` is there already.
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, body: El) -> Self {
        Self::lazy(id, label, move |_, _| body)
    }

    /// A tab whose body is built only while it is open.
    #[must_use]
    pub fn lazy(
        id: impl Into<String>,
        label: impl Into<String>,
        build: impl FnOnce(&mut Ui, &Tokens) -> El + 'a,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            build: Box::new(build),
        }
    }
}

fn format_version_tag(version: &str) -> Option<String> {
    let trimmed = version.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.starts_with('v') || trimmed.starts_with('V') {
        Some(trimmed.to_owned())
    } else {
        Some(format!("v{trimmed}"))
    }
}

fn header_row(
    t: &Tokens,
    id: &str,
    heading: Option<&str>,
    version: Option<&str>,
    close_btn: El,
) -> El {
    let mut items = vec![heading.map_or_else(spacer, |title| {
        ink_text(t, title, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1)
    })];
    if let Some(ver) = version.and_then(format_version_tag) {
        items.push(
            ink_text(t, ver, Type::Caption, Face::Mono, t.tone(Tone::Dim))
                .lines(1)
                .id(format!("{id}.version")),
        );
    }
    if heading.is_some() {
        items.push(spacer());
    }
    items.push(close_btn.shrink(0.0));
    row(items).gap(t.space.m).align(Align::Center).shrink(0.0)
}

/// Configuration for [`settings_panel`].
#[derive(Debug)]
pub struct SettingsSpec<'a> {
    pub id: &'a str,
    pub title: &'a str,
    /// Optional compact version label displayed beside the header title (e.g. `"1.3.3"` -> `"v1.3.3"`).
    pub version: Option<&'a str>,
    /// Optional width override. By default the panel follows its content and available space.
    pub width: Option<f32>,
    pub layout: SettingsLayout,
    /// When `true` in [`SettingsLayout::Sidebar`], welds the active sidebar tab flush onto the
    /// right content surface (`0 px` right-side radii, matching surface tone, zero seam gap).
    pub welded_sidebar: bool,
    pub show_common_tab: bool,
    pub common_tab_label: &'a str,
    /// Titled rows of the plugin's own in the General tab; see [`Self::section`].
    pub sections: Vec<(&'a str, Vec<El>)>,
    pub custom_tabs: Vec<SettingsTab<'a>>,
    pub footer: Vec<El>,
    /// An open popup of the plugin's own, to show over the panel. A press outside closes only that.
    pub popup: Option<El>,
    /// Whether a [`crate::Shell`] ends the footer with the way to Diagnostics and About.
    pub links: bool,
}

impl<'a> SettingsSpec<'a> {
    /// Default sidebar lazy settings panel with the built-in General tab enabled.
    #[must_use]
    pub fn new(id: &'a str) -> Self {
        Self {
            id,
            title: "Settings",
            version: None,
            width: None,
            layout: SettingsLayout::Sidebar,
            welded_sidebar: false,
            show_common_tab: true,
            common_tab_label: "General",
            sections: Vec::new(),
            custom_tabs: Vec::new(),
            footer: Vec::new(),
            popup: None,
            links: false,
        }
    }

    /// The compact card: as large as what is in it.
    #[must_use]
    pub fn compact(id: &'a str) -> Self {
        Self {
            layout: SettingsLayout::ModalCard,
            ..Self::new(id)
        }
    }

    /// Horizontal navigation for several short pages. A single page needs no strip.
    #[must_use]
    pub fn tabs(id: &'a str) -> Self {
        Self {
            layout: SettingsLayout::Tabs,
            ..Self::new(id)
        }
    }

    /// Ends the footer with the way to Diagnostics and About, inside a [`crate::Shell`].
    #[must_use]
    pub const fn links(mut self) -> Self {
        self.links = true;
        self
    }

    /// Adds `rows` of the plugin's own under `title` in the General tab; [`settings_row`] makes one.
    #[must_use]
    pub fn section(mut self, title: &'a str, rows: impl IntoIterator<Item = El>) -> Self {
        self.sections.push((title, rows.into_iter().collect()));
        self
    }

    /// The General tab aligns these fields with every other section, including
    /// Interface and Privacy. A pair stacks when the pane is too narrow.
    #[must_use]
    pub fn fields(
        self,
        t: &Tokens,
        title: &'a str,
        fields: impl IntoIterator<Item = (&'a str, El)>,
    ) -> Self {
        self.section(
            title,
            fields
                .into_iter()
                .map(|(label, control)| shell_row(t, label, control)),
        )
    }

    /// Adds a page whose controls are only built when selected.
    #[must_use]
    pub fn tab(
        mut self,
        id: impl Into<String>,
        label: impl Into<String>,
        build: impl FnOnce(&mut Ui, &Tokens) -> El + 'a,
    ) -> Self {
        self.custom_tabs.push(SettingsTab::lazy(id, label, build));
        self
    }

    /// Welds the active sidebar tab flush onto the right content surface in [`SettingsLayout::Sidebar`].
    #[must_use]
    pub const fn welded_sidebar(mut self, welded: bool) -> Self {
        self.welded_sidebar = welded;
        self
    }

    /// Displays a subtle muted version tag beside the Settings header title.
    #[must_use]
    pub const fn version(mut self, version: &'a str) -> Self {
        self.version = Some(version);
        self
    }

    /// Overrides the default panel width in logical pixels.
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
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

struct BoolValue<'a> {
    id: Id,
    name: &'a str,
    on: &'a mut bool,
    default_on: bool,
}

impl Value for BoolValue<'_> {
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
        if self.default_on { 1.0 } else { 0.0 }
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

fn kit_toggle(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    name: &str,
    on: &mut bool,
    default_on: bool,
) -> (El, bool) {
    let before = *on;
    let mut v = BoolValue {
        id: Id::of(id),
        name,
        on,
        default_on,
    };
    let tog = toggle(ui, t, &mut v);
    let now = tog.on();
    (
        tog.label(if now { "On" } else { "Off" }).el(),
        now != before,
    )
}

/// Standalone row for toggling anonymous diagnostics auto-upload (opt-out by default).
///
/// Renders the canonical `"Anonymous diagnostics"` label paired with a switch control (`id`, a11y
/// name `"Share anonymous diagnostics"`), mutates `*enabled` in place when activated, and returns
/// `(row_el, Some(new_enabled))` on the frame it is toggled (or `(row_el, None)` otherwise).
///
/// Shared by [`settings_panel`]'s built-in Privacy section so custom
/// Settings popovers inherit the exact same row layout, copy, and accessibility semantics.
pub fn diagnostics_opt_out_row(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    enabled: &mut bool,
) -> (El, Option<bool>) {
    let default_on = CommonSettings::default().diagnostics_opt_in;
    let (toggle_el, hit) = kit_toggle(
        ui,
        t,
        id,
        "Share anonymous diagnostics",
        enabled,
        default_on,
    );
    let toggled = hit.then_some(*enabled);
    (shell_row(t, crate::PRIVACY_LABEL, toggle_el), toggled)
}

fn footer_row(t: &Tokens, items: Vec<El>) -> El {
    let items: Vec<El> = items
        .into_iter()
        .map(|mut el| {
            if el.grow <= 0.0 {
                el.shrink = 0.0;
            }
            el
        })
        .collect();
    row(items).gap(t.space.m).align(Align::Center).shrink(0.0)
}

/// A label and its control, stacked when the pair needs more room.
#[must_use]
pub fn settings_row(t: &Tokens, label: &str, control: El) -> El {
    shell_row(t, label, control)
}

/// A setting that is on or off, and whether the user just changed it.
pub fn settings_toggle(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: &str,
    on: &mut bool,
    default_on: bool,
) -> (El, bool) {
    let (control, hit) = kit_toggle(ui, t, id, label, on, default_on);
    (shell_row(t, label, control), hit)
}

/// The General tab, and what the user did on it.
struct CommonTab {
    el: El,
    floating: Option<El>,
    changed: bool,
    diagnostics_toggled: Option<bool>,
}

fn is_shell_row(el: &El) -> bool {
    matches!(el.kind, morf::prelude::ElKind::Row)
        && matches!(
            el.children.as_slice(),
            [label, _]
                if matches!(label.kind, morf::prelude::ElKind::Text(_))
                    && label.rare.as_deref().and_then(|r| r.reserve.as_deref())
                        == Some(crate::PRIVACY_LABEL)
        )
}

fn collect_shell_rows<'a>(
    el: &'a mut El,
    face: &morf::Font,
    text_size: f32,
    widest: &mut &'a str,
    width: &mut f32,
    labels: &mut Vec<&'a mut String>,
) {
    if is_shell_row(el) {
        if let [label, control] = el.children.as_mut_slice()
            && let morf::prelude::ElKind::Text(text) = &label.kind
            && let Some(reserve) = label.rare.as_mut().and_then(|r| r.reserve.as_mut())
        {
            let measured = face.measure(text.as_str(), text_size, &[]).w;
            if measured > *width {
                *width = measured;
                *widest = text.as_str();
            }
            labels.push(reserve);
            collect_shell_rows(control, face, text_size, widest, width, labels);
        }
    } else {
        for child in &mut el.children {
            collect_shell_rows(child, face, text_size, widest, width, labels);
        }
    }
}

/// Only rows made by `shell_row` reserve the common privacy label. Leave unrelated
/// plugin content (including custom controls with their own reserves) alone.
fn align_fields<'a>(t: &Tokens, rows: impl Iterator<Item = &'a mut El>) {
    let fallback = morf::Font::system_ui();
    let face = t.fonts.body.as_ref().unwrap_or(&fallback);
    let mut labels = Vec::new();
    let mut widest = crate::PRIVACY_LABEL;
    let mut width = face.measure(widest, t.text.label, &[]).w;
    for el in rows {
        collect_shell_rows(el, face, t.text.label, &mut widest, &mut width, &mut labels);
    }
    for sample in labels {
        if sample != widest {
            sample.clear();
            sample.push_str(widest);
        }
    }
}

fn build_common_tab(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    state: &mut SettingsState,
    mut sections: Vec<(&str, Vec<El>)>,
) -> CommonTab {
    let mut changed = false;
    let choices = &state.common.ui_scale_choices;
    let mut selected = choices
        .iter()
        .position(|&s| s == state.common.ui_scale_pct)
        .unwrap_or(0);
    let scale_id = format!("{id}.common.scale");
    let trigger_hit = activated(ui, &scale_id);
    let before_scale = selected;

    if trigger_hit {
        state.scale_menu_open = !state.scale_menu_open && !choices.is_empty();
    }
    let items = choices
        .iter()
        .enumerate()
        .map(|(i, s)| morf_kit_overlay::item(format!("{s}%"), i).selected(i == selected));
    let (pop, picked) =
        morf_kit_overlay::action_menu(ui, t, &scale_id, &mut state.scale_menu_open, items);
    if !trigger_hit && let Some(i) = picked {
        selected = i;
    }
    let floating = state.scale_menu_open.then_some(pop);

    let shown = choices
        .get(selected)
        .map_or_else(String::new, |s| format!("{s}%"));
    let hovered = morf_kit::hover(ui, t, &scale_id);
    let mut trig_state =
        State::interactive(hovered > 0.0, false, ui.focus_visible(&scale_id), false);
    if state.scale_menu_open {
        trig_state = trig_state.with(State::OPEN);
    }
    let trig_surf = plane::field(t, trig_state, hovered);
    let chev_ink = if state.scale_menu_open {
        t.tone(Tone::Accent)
    } else {
        t.tone(Tone::Dim)
    };
    let scale_el = plane::apply(
        row([
            ink_text(t, &shown, Type::Label, Face::Body, trig_surf.ink).lines(1),
            spacer(),
            morf_kit_overlay::chevron(state.scale_menu_open, chev_ink),
        ])
        .gap(t.space.xs)
        .align(Align::Center)
        .h(t.size.control)
        .min_w(t.size.knob * 1.4)
        .pad((t.space.s, 0.0)),
        &trig_surf,
    )
    .control(
        A11y::new(&shown, "combobox").value(if state.scale_menu_open {
            "expanded"
        } else {
            "collapsed"
        }),
    )
    .id(&scale_id);
    if selected != before_scale
        && let Some(&pct) = state.common.ui_scale_choices.get(selected)
        && pct != state.common.ui_scale_pct
    {
        state.common.ui_scale_pct = pct;
        changed = true;
    }

    let defaults = CommonSettings::default();
    let motion_id = format!("{id}.common.reduced_motion");
    let (motion, motion_hit) = settings_toggle(
        ui,
        t,
        &motion_id,
        "Reduced motion",
        &mut state.common.reduced_motion,
        defaults.reduced_motion,
    );

    let tips_id = format!("{id}.common.tooltips");
    let (tips, tips_hit) = settings_toggle(
        ui,
        t,
        &tips_id,
        "Show tooltips",
        &mut state.common.show_tooltips,
        defaults.show_tooltips,
    );

    let diag_id = format!("{id}.common.diagnostics");
    let (mut diag_row, diag_toggled) =
        diagnostics_opt_out_row(ui, t, &diag_id, &mut state.common.diagnostics_opt_in);
    changed |= motion_hit || tips_hit || diag_toggled.is_some();

    // A plugin whose size is set elsewhere offers no scales.
    let scale =
        (!state.common.ui_scale_choices.is_empty()).then(|| shell_row(t, "UI scale", scale_el));
    let mut interface: Vec<_> = scale.into_iter().chain([motion, tips]).collect();
    align_fields(
        t,
        interface
            .iter_mut()
            .chain(sections.iter_mut().flat_map(|(_, rows)| rows))
            .chain([&mut diag_row]),
    );
    let own = sections
        .into_iter()
        .map(|(title, own)| part(t, title, rows(t, own)));
    let groups = std::iter::once(part(t, "Interface", rows(t, interface)))
        .chain(own)
        .chain([part(t, "Privacy", diag_row)]);
    let el = col(groups.enumerate().flat_map(|(i, group)| {
        (i > 0)
            .then(|| morf_kit::rule(t).w(Len::Fit))
            .into_iter()
            .chain([group])
    }))
    .gap(t.space.l)
    .align(Align::Stretch);
    CommonTab {
        el,
        floating,
        changed,
        diagnostics_toggled: diag_toggled,
    }
}

/// The settings of a plugin in the chosen [`SettingsLayout`]: the common ones, the plugin's own
/// sections and tabs, and a hoisted `floating` popup. Only the open tab builds elements or reads
/// input.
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
    let (close_btn, close_hit) = close_btn(ui, t, &close_id);
    if esc && had_popup {
        state.scale_menu_open = false;
        consume_escape(ui);
    }
    let open = !(close_hit || (esc && !had_popup && !esc_consumed));
    if !open {
        state.scale_menu_open = false;
    }

    let mut floating = spec.popup;
    let mut changed = false;
    let mut diagnostics_toggled: Option<bool> = None;

    let tab_count = spec.custom_tabs.len() + usize::from(spec.show_common_tab);
    if tab_count == 0 {
        let empty = sheet(t, [close_btn])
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
        tab_headers.push((
            format!("{}.tab.common", spec.id),
            spec.common_tab_label.to_owned(),
        ));
    }
    for tab in &spec.custom_tabs {
        tab_headers.push((format!("{}.tab.{}", spec.id, tab.id), tab.label.clone()));
    }
    for (idx, (tid, _)) in tab_headers.iter().enumerate() {
        if activated(ui, tid) && idx != state.active_tab {
            state.active_tab = idx;
            state.scale_menu_open = false;
        }
    }

    let is_welded_sidebar = matches!(spec.layout, SettingsLayout::Sidebar) && spec.welded_sidebar;
    let weld_r = t.radius_for(RadiusRole::Control);
    let nav_els: Vec<El> = tab_headers
        .iter()
        .enumerate()
        .map(|(idx, (tid, label))| {
            let active = idx == state.active_tab;
            let mut el = button(ui, t, tid, label)
                .label(label)
                .variant(if active && !is_welded_sidebar {
                    Variant::Soft
                } else {
                    Variant::Ghost
                })
                .tone(Tone::Ink)
                .role("tab")
                .el();
            if is_welded_sidebar && active {
                el = el
                    .fill(t.tone(Tone::Surface))
                    .radii(weld_r, 0.0, 0.0, weld_r);
            }
            el
        })
        .collect();

    let common_active = spec.show_common_tab && state.active_tab == 0;
    if !common_active {
        state.scale_menu_open = false;
    }

    let (active_id, active_label, active_body) = if common_active {
        let common = build_common_tab(ui, t, spec.id, state, spec.sections);
        floating = common.floating.or(floating);
        changed = common.changed;
        diagnostics_toggled = common.diagnostics_toggled;
        (
            "common".to_owned(),
            spec.common_tab_label.to_owned(),
            common.el,
        )
    } else {
        let custom_idx = state.active_tab - usize::from(spec.show_common_tab);
        let mut custom = spec.custom_tabs;
        let tab = custom.swap_remove(custom_idx);
        let mut body = (tab.build)(ui, t);
        align_fields(t, std::iter::once(&mut body));
        (tab.id, tab.label, body)
    };
    if !open {
        floating = None;
    }
    // Reserve right gutter padding (t.space.l = 12 px on Spectrum 2) so MORF's overlay scrollbar
    // (6 px hover thumb + 2 px margin, 10 px hit gutter) never paints over right-aligned controls.
    let scroll_body = col([active_body])
        .align(Align::Stretch)
        .pad((0.0, t.space.l, 0.0, 0.0))
        .scroll()
        .id(format!("{}.body.{active_id}", spec.id))
        .min_h(0.0)
        .grow(1.0);

    let mut pane_items: Vec<El> = Vec::new();
    match spec.layout {
        SettingsLayout::Sidebar => {
            // For multiple tabs the active navigation item already supplies the title.
            let heading = (tab_count == 1).then_some(active_label.as_str());
            pane_items.push(header_row(t, spec.id, heading, spec.version, close_btn));
            pane_items.push(scroll_body);
            if !spec.footer.is_empty() {
                pane_items.push(footer_row(t, spec.footer));
            }
            let mut sidebar = col(nav_els)
                .gap(t.space.xxs)
                .align(Align::Stretch)
                .scroll_y()
                .min_h(0.0)
                .id(format!("{}.nav", spec.id));
            let mut content = col(pane_items)
                .gap(t.space.l)
                .align(Align::Stretch)
                .min_w(0.0)
                .min_h(0.0)
                .grow(1.0)
                .clip()
                .id(format!("{}.content", spec.id));
            if is_welded_sidebar {
                sidebar = sidebar.pad((t.space.m, 0.0, t.space.m, t.space.s));
                content = content.fill(t.tone(Tone::Surface)).pad(t.space.xl);
            }
            let seam_gap = if is_welded_sidebar { 0.0 } else { t.space.m };
            // A requested width gives the second track a definite wrapping constraint.
            // In a floating sheet, a fractional track would claim the whole viewport.
            let panes = if spec.width.is_some() {
                grid(2, [sidebar, content]).grid_tracks([GridTrack::Auto, GridTrack::Fr(1.0)])
            } else {
                row([sidebar.fixed(), content])
            }
            .gap(seam_gap)
            .align(Align::Stretch)
            .min_h(0.0)
            .grow(1.0);
            let el = if is_welded_sidebar {
                sheet(t, [panes]).fill(t.tone(Tone::Canvas)).pad(0.0).clip()
            } else {
                sheet(t, [panes])
            };
            let el = match spec.width {
                Some(w) => el.w(w).max_w(w),
                None => el.max_w(t.text.body * 52.0),
            }
            .max_h(t.text.body * 42.0)
            .min_w(0.0)
            .min_h(0.0)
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
            pane_items.push(header_row(
                t,
                spec.id,
                Some(spec.title),
                spec.version,
                close_btn,
            ));
            let show_strip = nav_els.len() > 1;
            if show_strip {
                pane_items.push(
                    row(nav_els)
                        .gap(t.space.xs)
                        .wrap()
                        .align(Align::Center)
                        .shrink(0.0),
                );
            }
            pane_items.push(scroll_body);
            if !spec.footer.is_empty() {
                pane_items.push(footer_row(t, spec.footer));
            }
            let max_w = if matches!(spec.layout, SettingsLayout::ModalCard) {
                t.text.body * 38.0
            } else {
                t.text.body * 50.0
            };
            let el = sheet(t, pane_items);
            let el = match spec.width {
                Some(w) => el.w(w).max_w(w),
                // As large as what is in it; the host only sets how large it may become.
                None => el.max_w(max_w),
            }
            .max_h(t.text.body * 40.0)
            .min_w(0.0)
            .min_h(0.0)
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
    use morf_kit::container;
    use morf_kit::testing::{Bench, centre};

    #[test]
    fn fields_share_a_column_and_lazy_tabs_wait_for_selection() {
        let t = Tokens::studio();
        let mut state = SettingsState::default();
        let mut bench = Bench::new((720.0, 560.0));
        let mut view = |ui: &mut Ui| {
            let control = |id| morf::prelude::block(t.size.control, t.size.control).id(id);
            let spec = SettingsSpec::new("prefs")
                .fields(
                    &t,
                    "Audio",
                    [
                        ("Mode", control("mode")),
                        ("Render audio on export", control("render")),
                    ],
                )
                .fields(
                    &t,
                    "Output",
                    [(
                        "Use maximum quality for offline rendering",
                        control("quality"),
                    )],
                )
                .tab("more", "More", |_, _| control("advanced"));
            settings_panel(ui, &t, &mut state, spec).el
        };
        bench.frame(Input::default(), &mut view);
        let x = bench.rect("quality").x;
        for id in [
            "mode",
            "render",
            "prefs.common.scale",
            "prefs.common.reduced_motion",
            "prefs.common.tooltips",
            "prefs.common.diagnostics",
        ] {
            assert!(
                (bench.rect(id).x - x).abs() < 0.5,
                "{id} should start at {x}, got {:?}",
                bench.rect(id)
            );
        }
        assert!(bench.ui.rect("advanced").is_none());
        bench.click(centre(bench.rect("prefs.tab.more")), &mut view);
        assert!(bench.rect("advanced").w > 0.0);
    }

    #[test]
    fn custom_tab_fields_align_to_widest_label_without_touching_custom_reserves() {
        let t = Tokens::studio();
        let mut state = SettingsState::default();
        let mut midi_thru = false;
        let mut bench = Bench::new((760.0, 560.0));
        let mut view = |ui: &mut Ui| {
            let control = |id| morf::prelude::block(t.size.control, t.size.control).id(id);
            let spec = SettingsSpec::new("prefs").tab("audio", "Audio", |ui, t| {
                let (thru_row, _) = settings_toggle(
                    ui,
                    t,
                    "custom.midi_thru",
                    "MIDI thru",
                    &mut midi_thru,
                    false,
                );
                let unrelated = row([
                    ink_text(t, "Peak", Type::Label, Face::Body, t.tone(Tone::Ink))
                        .reserve("-88.8 dB")
                        .min_w(0.0),
                    control("custom.unrelated"),
                ])
                .gap(t.space.m)
                .align(Align::Center);
                col([
                    container::section(
                        t,
                        "Routing",
                        [settings_row(t, "Mode", control("custom.mode")), thru_row],
                    ),
                    container::section(
                        t,
                        "Quality",
                        [
                            settings_row(
                                t,
                                "Use maximum quality for offline rendering",
                                control("custom.quality"),
                            ),
                            unrelated,
                        ],
                    ),
                ])
                .gap(t.space.l)
                .align(Align::Stretch)
            });
            settings_panel(ui, &t, &mut state, spec).el
        };

        bench.frame(Input::default(), &mut view);
        bench.click(centre(bench.rect("prefs.tab.audio")), &mut view);

        let widest_x = bench.rect("custom.quality").x;
        for id in ["custom.mode", "custom.midi_thru"] {
            assert!(
                (bench.rect(id).x - widest_x).abs() < 0.5,
                "{id} should align with widest custom tab label at x={widest_x}, got {:?}",
                bench.rect(id)
            );
        }
        assert!(
            bench.rect("custom.unrelated").x < widest_x - 20.0,
            "unrelated row with its own reserve must not be widened to {widest_x}: {:?}",
            bench.rect("custom.unrelated")
        );
    }

    /// What wraps in a tab makes the panel taller; it does not push the end under the fold.
    #[test]
    fn a_sidebar_panel_makes_room_for_rows_that_wrap() {
        let tokens = Tokens::default();
        let mut state = SettingsState::default();
        let mut bench = Bench::new((900.0, 800.0));
        for _ in 0..2 {
            bench.frame(morf::prelude::Input::default(), &mut |ui| {
                let tab = SettingsTab::lazy("look", "Look", |_, t| {
                    let chips = (0..12).map(|i| {
                        ink_text(
                            t,
                            format!("A theme with a name {i}"),
                            Type::Body,
                            Face::Body,
                            t.tone(Tone::Ink),
                        )
                        .fixed()
                    });
                    container::group(
                        t,
                        [
                            container::strip(t, chips),
                            spacer().h(t.size.control).id("end"),
                        ],
                    )
                });
                let spec = SettingsSpec {
                    layout: SettingsLayout::Sidebar,
                    show_common_tab: false,
                    custom_tabs: vec![tab],
                    ..SettingsSpec::new("settings")
                };
                let panel = settings_panel(ui, &tokens, &mut state, spec.width(560.0));
                col([panel.el]).center().full()
            });
        }
        let (end, body) = (bench.rect("end"), bench.rect("settings.body.look"));
        assert!(
            end.y + end.h <= body.y + body.h + 0.5,
            "{end:?} in {body:?}"
        );
    }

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

    #[test]
    fn settings_panel_renders_version_and_respects_explicit_width() {
        assert_eq!(format_version_tag("1.2.3").as_deref(), Some("v1.2.3"));
        assert_eq!(format_version_tag("v2.0.0").as_deref(), Some("v2.0.0"));
        assert_eq!(format_version_tag("  "), None);

        let tokens = Tokens::default();
        for layout in [
            SettingsLayout::Sidebar,
            SettingsLayout::Tabs,
            SettingsLayout::ModalCard,
        ] {
            let mut state = SettingsState::default();
            let mut bench = Bench::new((720.0, 520.0));
            bench.frame(Input::default(), &mut |ui| {
                let spec = SettingsSpec::new("sp").version("1.4.0").width(380.0);
                let spec = SettingsSpec { layout, ..spec };
                settings_panel(ui, &tokens, &mut state, spec).el
            });
            let panel_r = bench.rect("sp");
            let ver_r = bench.rect("sp.version");
            let close_r = bench.rect("sp.close");
            assert!(
                (panel_r.w - 380.0).abs() < 0.5,
                "{layout:?}: expected width 380.0, got {}",
                panel_r.w
            );
            assert!(
                ver_r.x >= panel_r.x && ver_r.x + ver_r.w <= close_r.x + 0.5,
                "{layout:?}: version label sits inside header before close: {ver_r:?} vs {close_r:?}"
            );
        }
    }

    #[test]
    fn bool_value_defaults_and_rapid_clicks_flip_cleanly() {
        let mut on = false;
        let v = BoolValue {
            id: Id::of("tips"),
            name: "Show tooltips",
            on: &mut on,
            default_on: true,
        };
        assert_eq!(v.default_norm(), 1.0);
        let mut off = true;
        let v_off = BoolValue {
            id: Id::of("motion"),
            name: "Reduced motion",
            on: &mut off,
            default_on: false,
        };
        assert_eq!(v_off.default_norm(), 0.0);

        let tokens = Tokens::default();
        let mut state = SettingsState::default();
        state.common.diagnostics_opt_in = false;
        let mut flips = Vec::new();
        let mut build = |ui: &mut Ui| {
            let out = settings_panel(ui, &tokens, &mut state, SettingsSpec::new("settings"));
            if let Some(next) = out.diagnostics_toggled {
                flips.push(next);
            }
            out.el
        };
        let mut host = morf_kit::testing::Host::sized((720.0, 560.0), &mut build);

        // Two rapid clicks within the double-click window must flip false -> true -> false,
        // never pinning the switch to default_on.
        let p = host.centre("settings.common.diagnostics");
        host.click(p, &mut build);
        host.click(p, &mut build);
        drop(build);
        assert_eq!(flips, vec![true, false]);
        assert!(
            !state.common.diagnostics_opt_in,
            "second rapid click on Anonymous diagnostics must flip back to false"
        );
    }

    #[test]
    fn sidebar_omits_duplicate_title_with_multiple_tabs_and_welds_flush() {
        let tokens = Tokens::studio();

        // Multi-tab Sidebar: active tab title appears only in sidebar nav (no duplicate header).
        let mut state = SettingsState::default();
        let mut ui = Ui::default();
        ui.set_accessibility(true);
        let mut spec = SettingsSpec::new("sp").version("2.1.0");
        spec.custom_tabs
            .push(SettingsTab::new("audio", "Audio", col([])));
        let out = settings_panel(&mut ui, &tokens, &mut state, spec);
        let mut texts = Vec::new();
        collect_texts(&out.el, &mut texts);
        assert_eq!(
            texts.iter().filter(|s| s.as_str() == "General").count(),
            1,
            "multi-tab Sidebar must not repeat active tab title as a duplicate header: {texts:?}"
        );
        assert!(!texts.iter().any(|s| s == "Settings"));
        assert!(texts.iter().any(|s| s == "v2.1.0"));
        fn has_close_a11y(el: &El) -> bool {
            if el
                .a11y
                .as_deref()
                .is_some_and(|a| a.name == "Close" && a.role == "button")
            {
                return true;
            }
            el.children.iter().any(has_close_a11y)
        }
        assert!(
            has_close_a11y(&out.el),
            "header must include Close icon button"
        );

        // Single-tab Sidebar: keeps the heading title.
        let mut single_ui = Ui::default();
        single_ui.set_accessibility(true);
        let mut single_state = SettingsState::default();
        let single_out = settings_panel(
            &mut single_ui,
            &tokens,
            &mut single_state,
            SettingsSpec::new("sp1").version("2.1.0"),
        );
        let mut single_texts = Vec::new();
        collect_texts(&single_out.el, &mut single_texts);
        assert_eq!(
            single_texts
                .iter()
                .filter(|s| s.as_str() == "General")
                .count(),
            2,
            "single-tab Sidebar must keep both its nav item and heading title: {single_texts:?}"
        );

        // Welded Sidebar: active tab welds flush to content pane with zero right-side radii.
        let mut bench = Bench::new((720.0, 480.0));
        bench.ui.set_accessibility(true);
        let mut welded_state = SettingsState::default();
        let mut welded_root: Option<El> = None;
        bench.frame(Input::default(), &mut |ui| {
            let mut spec = SettingsSpec::new("ws").welded_sidebar(true);
            spec.custom_tabs
                .push(SettingsTab::new("audio", "Audio", col([])));
            let out = settings_panel(ui, &tokens, &mut welded_state, spec);
            welded_root = Some(out.el.clone());
            col([out.el]).center().full()
        });
        let panel = bench.rect("ws");
        assert!(
            panel.w < bench.size.0 && panel.h < bench.size.1,
            "short settings should hug their content: {panel:?}"
        );
        let tab_r = bench.rect("ws.tab.common");
        let content_r = bench.rect("ws.content");
        assert!(
            ((tab_r.x + tab_r.w) - content_r.x).abs() < 0.5,
            "welded active tab must sit flush against content pane: {tab_r:?} vs {content_r:?}"
        );
        let root = welded_root.expect("welded root");
        let active_tab_el = find_row_containing_id(&root, morf::Id::of("ws.tab.common"))
            .and_then(|parent| {
                parent
                    .children
                    .iter()
                    .find(|c| c.id == Some(morf::Id::of("ws.tab.common")))
            })
            .expect("ws.tab.common element");
        let r = tokens.radius_for(RadiusRole::Control);
        assert_eq!(
            active_tab_el.style.radius,
            Some(morf::dsl::Radius::Corners([r, 0.0, 0.0, r]))
        );

        // Welded Sidebar inside a full-height window/sheet must stretch `content` to the bottom
        // (zero empty void) and clamp tall scrollable tabs so the footer stays visible.
        let sheet_r = bench.rect("ws");
        assert!(
            ((content_r.y + content_r.h) - (sheet_r.y + sheet_r.h)).abs() < 0.5,
            "welded content pane ({content_r:?}) must fill full sheet height ({sheet_r:?})"
        );
        assert_eq!(
            root.style.fill,
            Some(morf::dsl::Fill::Color(tokens.tone(Tone::Canvas))),
            "welded sidebar rail must use recessed Tone::Canvas beneath Tone::Surface content"
        );

        let mut tall_bench = Bench::new((600.0, 360.0));
        let mut tall_state = SettingsState::default();
        for _ in 0..2 {
            tall_bench.frame(Input::default(), &mut |ui| {
                let tall_tab = SettingsTab::lazy("tall", "Tall", |_, t| {
                    container::group(
                        t,
                        (0..25).map(|i| {
                            ink_text(
                                t,
                                format!("Setting item {i}"),
                                Type::Body,
                                Face::Body,
                                t.tone(Tone::Ink),
                            )
                        }),
                    )
                });
                let spec = SettingsSpec {
                    layout: SettingsLayout::Sidebar,
                    show_common_tab: false,
                    custom_tabs: vec![tall_tab],
                    footer: vec![
                        ink_text(
                            &tokens,
                            "Footer",
                            Type::Caption,
                            Face::Body,
                            tokens.tone(Tone::Dim),
                        )
                        .id("tall.footer"),
                    ],
                    ..SettingsSpec::new("tall")
                }
                .welded_sidebar(true);
                settings_panel(ui, &tokens, &mut tall_state, spec).el.full()
            });
        }
        let tall_content = tall_bench.rect("tall.content");
        let tall_footer = tall_bench.rect("tall.footer");
        assert!(
            (tall_content.h - 360.0).abs() < 0.5,
            "tall welded sidebar content must clamp to window height: {tall_content:?}"
        );
        assert!(
            tall_footer.y + tall_footer.h <= 360.5,
            "footer must remain visible inside tall welded sidebar: {tall_footer:?}"
        );
    }

    #[test]
    fn settings_scroll_body_reserves_scrollbar_gutter_and_modal_card_hugs_content() {
        let tokens = Tokens::default();
        let mut state = SettingsState::default();
        let mut bench = Bench::new((720.0, 560.0));
        bench.frame(Input::default(), &mut |ui| {
            let panel = settings_panel(ui, &tokens, &mut state, SettingsSpec::compact("settings"));
            col([panel.el]).center().full()
        });
        let body = bench.rect("settings.body.common");
        let scale_btn = bench.rect("settings.common.scale");
        assert!(
            body.x + body.w - (scale_btn.x + scale_btn.w) >= 10.0 - 0.5,
            "right-aligned control must clear MORF's 10 px scrollbar gutter: body={body:?} scale={scale_btn:?}"
        );
        let card = bench.rect("settings");
        assert!(
            card.h < 500.0,
            "compact ModalCard should hug content height when it fits viewport: {card:?}"
        );
    }

    /// Regression for `board#1210`: when tab content exceeds `max_h`, non-scrolling header/footer
    /// chrome must stay pinned (`shrink(0.0)`) so `settings.close` (24 px) never shrinks or
    /// overflows the header in either Sidebar or Tabs layouts.
    #[test]
    fn settings_close_stays_full_height_and_unclipped_when_tab_content_exceeds_max_h() {
        use morf::prelude::block;

        let tokens = Tokens::studio();
        for layout in [SettingsLayout::Sidebar, SettingsLayout::Tabs] {
            let mut state = SettingsState::default();
            let mut bench = Bench::new((720.0, 420.0));
            bench.frame(Input::default(), &mut |ui| {
                let mut spec = SettingsSpec::new("settings");
                spec.layout = layout;
                spec.show_common_tab = false;
                spec.version = Some("1.0.0");
                let rows: Vec<El> = (0..40)
                    .map(|i| {
                        settings_row(
                            &tokens,
                            &format!("Option {i}"),
                            block(80.0, tokens.size.control),
                        )
                    })
                    .collect();
                spec.custom_tabs = vec![
                    SettingsTab::new(
                        "tall",
                        "General",
                        col(rows).gap(tokens.space.s).align(Align::Stretch),
                    ),
                    SettingsTab::new("extra", "Audio", block(80.0, tokens.size.control)),
                ];
                spec.footer = vec![block(80.0, tokens.size.control).id("settings.footer.btn")];
                let panel = settings_panel(ui, &tokens, &mut state, spec);
                col([panel.el]).center().full()
            });

            let card = bench.rect("settings");
            let close = bench.rect("settings.close");
            let body = bench.rect("settings.body.tall");
            let footer = bench.rect("settings.footer.btn");
            assert!(
                close.h >= tokens.size.control - 0.5,
                "{layout:?}: settings.close shrank below full control height ({}): close={close:?} card={card:?}",
                tokens.size.control
            );
            assert!(
                close.y >= card.y - 0.5 && close.y + close.h <= body.y + 0.5,
                "{layout:?}: settings.close overflowed header into body: close={close:?} body={body:?} card={card:?}"
            );
            assert!(
                footer.h >= tokens.size.control - 0.5
                    && footer.y + footer.h <= card.y + card.h + 0.5,
                "{layout:?}: footer shrank or clipped: footer={footer:?} card={card:?}"
            );
        }
    }
}
