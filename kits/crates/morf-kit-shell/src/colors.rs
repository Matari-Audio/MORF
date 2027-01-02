//! Unified Color Theme Settings: curated presets, seed & fine-grained token overrides,
//! WCAG-verified live preview, persistence, and portable import/export.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use morf::Ui;
use morf::prelude::{A11y, Align, Color, Cursor, El, Key, block, col, row, spacer};
use morf_kit::behavior::consume_escape;
use morf_kit::plane::{self, Ring};
use morf_kit::tokens::{ColorThemeSpec, OverrideGroup, OverrideRole, ResolvedTheme, ThemePreset};
use morf_kit::{
    Face, Palette, ThemeSpec, Tokens, Tone, Type, activated, container, ink_text, plate,
};
use morf_kit_controls::{Variant, button};
use morf_kit_entry::{ColorFormat, color_picker_popup, color_swatch, format_color, parse_color};

use crate::settings::SettingsSpec;

const RESET: &str = "colors.reset";
const MORE_TOGGLE: &str = "colors.more";
const CLEAR_OVERRIDES: &str = "colors.clear_overrides";
const HIGH_CONTRAST: &str = "colors.high_contrast";
const PRESET_DEFAULT: &str = "colors.preset.default";
const CLEAR_SENTINEL: &str = "none";

fn is_clear_sentinel(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "none" | "clear" | "default"
    )
}

const CONTRAST_STEPS: [(&str, &str, f32); 3] = [
    ("colors.contrast.soft", "Soft", 0.85),
    ("colors.contrast.std", "Standard", 1.0),
    ("colors.contrast.strong", "Strong", 1.30),
];

const UI_PRESETS: [ThemePreset; 5] = [
    ThemePreset::StudioDark,
    ThemePreset::PaperLight,
    ThemePreset::AnalogWarm,
    ThemePreset::IceLab,
    ThemePreset::HighContrast,
];

type SavedBorders = [(Option<Tone>, f32); 5];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CoreSlot {
    Background,
    Accent,
    Secondary,
    Tertiary,
}

impl CoreSlot {
    const fn name(self) -> &'static str {
        match self {
            Self::Background => "Background",
            Self::Accent => "Accent",
            Self::Secondary => "Second accent",
            Self::Tertiary => "Third accent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpenSlot {
    Core(CoreSlot),
    Override(OverrideRole),
}

impl OpenSlot {
    const fn key(self) -> &'static str {
        match self {
            Self::Core(slot) => slot.name(),
            Self::Override(role) => role.key(),
        }
    }
}

/// A named colour-theme preset rendered as a compact preview card in Settings when supplied to
/// [`Colors::with_presets`] or [`Colors::set_presets`].
#[derive(Clone, Debug, PartialEq)]
pub struct ColorPreset {
    pub id: String,
    pub label: String,
    pub spec: ColorThemeSpec,
    /// Optional 5-stop gradient preview strip (e.g. heatmap/data ramp suggested by the preset).
    pub strip: Option<[Color; 5]>,
}

impl ColorPreset {
    /// Creates a named colour preset without a preview strip.
    #[must_use]
    pub fn new(id: impl Into<String>, label: impl Into<String>, spec: ColorThemeSpec) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            spec,
            strip: None,
        }
    }

    /// Attaches a 5-stop gradient/segmented preview strip to this preset card.
    #[must_use]
    pub fn with_strip(mut self, stops: [Color; 5]) -> Self {
        self.strip = Some(stops);
        self
    }
}

/// The colours of a plugin's theme as the user wants them, for [`SettingsSpec::colors`].
///
/// Wraps a full [`ColorThemeSpec`] (shipped seed, contrast step, high-contrast boundary mode, and
/// fine-grained [`morf_kit::tokens::ThemeOverrides`]) while staying backward-compatible with
/// [`ThemeSpec`]-based callers and saved `colors-*.txt` files.
#[derive(Debug, Clone)]
pub struct Colors {
    shipped: ColorThemeSpec,
    theme: ColorThemeSpec,
    file: Option<PathBuf>,
    /// The colour whose picker popup is open.
    open: Option<OpenSlot>,
    /// Whether the fine-grained token overrides disclosure section is open.
    expanded: bool,
    changed: bool,
    unsaved: bool,
    failed: bool,
    /// Original `Chrome` borders saved before high-contrast mode modifies them so toggling back
    /// off restores the host's exact chrome.
    saved_borders: Option<SavedBorders>,
    /// Optional custom preset cards overriding the default built-in preset chip strip.
    custom_presets: Vec<ColorPreset>,
}

/// The core colours that `spec` sets itself, by name. It derives the others from these.
fn core_slots(spec: &mut ThemeSpec) -> impl Iterator<Item = (CoreSlot, &mut Color)> {
    [
        (CoreSlot::Background, Some(&mut spec.seed)),
        (CoreSlot::Accent, Some(&mut spec.primary)),
        (CoreSlot::Secondary, spec.secondary.as_mut()),
        (CoreSlot::Tertiary, spec.tertiary.as_mut()),
    ]
    .into_iter()
    .filter_map(|(slot, color)| Some((slot, color?)))
}

fn hex(color: Color) -> String {
    format_color(color, ColorFormat::Hex)
}

fn swatch_id(name: &str) -> String {
    format!("colors.{name}::swatch")
}

fn preset_id(preset: ThemePreset) -> String {
    format!("colors.preset.{}", preset.id())
}

fn custom_preset_id(id: &str) -> String {
    format!("colors.preset.{id}")
}

fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "on" | "yes" => Some(true),
        "false" | "0" | "off" | "no" => Some(false),
        _ => None,
    }
}

fn parse_contrast(value: &str) -> Option<f32> {
    let v: f32 = value.trim().parse().ok()?;
    let (lo, hi) = ThemeSpec::CONTRAST;
    v.is_finite().then(|| v.clamp(lo, hi))
}

fn same_color(a: Color, b: Color) -> bool {
    hex(a) == hex(b)
}

fn same_opt_color(a: Option<Color>, b: Option<Color>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => same_color(x, y),
        (None, None) => true,
        _ => false,
    }
}

fn same_spec(a: &ThemeSpec, b: &ThemeSpec) -> bool {
    same_color(a.seed, b.seed)
        && same_color(a.primary, b.primary)
        && same_opt_color(a.secondary, b.secondary)
        && same_opt_color(a.tertiary, b.tertiary)
        && (a.contrast - b.contrast).abs() < 0.005
}

fn same_theme(a: &ColorThemeSpec, b: &ColorThemeSpec) -> bool {
    same_spec(&a.base, &b.base)
        && a.high_contrast == b.high_contrast
        && OverrideRole::ALL
            .into_iter()
            .all(|role| same_opt_color(a.overrides.get(role), b.overrides.get(role)))
}

fn capture_borders(t: &Tokens) -> SavedBorders {
    let c = &t.chrome;
    [
        (c.button.border, c.button.border_width),
        (c.field.border, c.field.border_width),
        (c.panel.border, c.panel.border_width),
        (c.popup.border, c.popup.border_width),
        (c.toggle.border, c.toggle.border_width),
    ]
}

fn restore_borders(t: &mut Tokens, saved: SavedBorders) {
    let c = &mut t.chrome;
    let surfaces = [
        &mut c.button,
        &mut c.field,
        &mut c.panel,
        &mut c.popup,
        &mut c.toggle,
    ];
    for (surf, (border, width)) in surfaces.into_iter().zip(saved) {
        surf.border = border;
        surf.border_width = width;
    }
}

impl Colors {
    /// The colours a plugin ships with. What the user changes lasts as long as this value.
    #[must_use]
    pub const fn new(shipped: ThemeSpec) -> Self {
        Self::from_theme(ColorThemeSpec::new(shipped))
    }

    /// Creates a unified colour-theme controller from a full shipped [`ColorThemeSpec`].
    #[must_use]
    pub const fn from_theme(shipped: ColorThemeSpec) -> Self {
        Self {
            shipped,
            theme: shipped,
            file: None,
            open: None,
            expanded: false,
            changed: true,
            unsaved: false,
            failed: false,
            saved_borders: None,
            custom_presets: Vec::new(),
        }
    }

    /// Configures custom [`ColorPreset`] preview cards rendered in place of the default studio
    /// preset chips. Passing an empty vector restores the default chip strip.
    #[must_use]
    pub fn with_presets(mut self, presets: Vec<ColorPreset>) -> Self {
        self.custom_presets = presets;
        self
    }

    /// Replaces the custom [`ColorPreset`] preview cards rendered in Settings. Passing an empty
    /// vector restores the default chip strip.
    pub fn set_presets(&mut self, presets: Vec<ColorPreset>) {
        self.custom_presets = presets;
    }

    /// Returns the `id` of the first custom preset whose [`ColorThemeSpec`] matches the active
    /// theme, or `None` when no custom preset matches.
    #[must_use]
    pub fn active_preset_id(&self) -> Option<&str> {
        self.custom_presets
            .iter()
            .find(|preset| same_theme(&self.theme, &preset.spec))
            .map(|preset| preset.id.as_str())
    }

    /// Applies the custom preset matching `id`, closing any open colour picker and marking the
    /// theme changed and unsaved. Returns `false` when no custom preset matches `id`.
    pub fn apply_custom_preset(&mut self, id: &str) -> bool {
        let Some(preset) = self.custom_presets.iter().find(|preset| preset.id == id) else {
            return false;
        };
        self.theme = preset.spec;
        self.open = None;
        self.changed = true;
        self.unsaved = true;
        true
    }

    /// The colours kept in `file`, one `name = value` to a line. A colour that is not there, or
    /// that no one can read, stays at the shipped value.
    #[must_use]
    pub fn at(file: impl Into<PathBuf>, shipped: ThemeSpec) -> Self {
        Self::from_theme_at(file, ColorThemeSpec::new(shipped))
    }

    /// Like [`Self::at`], initialized from a full shipped [`ColorThemeSpec`].
    #[must_use]
    pub fn from_theme_at(file: impl Into<PathBuf>, shipped: ColorThemeSpec) -> Self {
        let file = file.into();
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut colors = Self::from_theme(shipped);
        let _ = colors.load_lines(&text);
        colors.changed = true;
        colors.unsaved = false;
        colors.file = Some(file);
        colors
    }

    /// The active base [`ThemeSpec`].
    #[must_use]
    pub const fn spec(&self) -> &ThemeSpec {
        &self.theme.base
    }

    /// The full active [`ColorThemeSpec`] including high-contrast mode and fine-grained overrides.
    #[must_use]
    pub const fn theme(&self) -> &ColorThemeSpec {
        &self.theme
    }

    /// Resolves the complete WCAG-verified [`ResolvedTheme`] for the current selection.
    #[must_use]
    pub fn resolved(&self) -> ResolvedTheme {
        self.theme.resolve()
    }

    /// Resolves the WCAG-verified [`Palette`] for the current selection.
    #[must_use]
    pub fn palette(&self) -> Palette {
        self.theme.resolve().palette
    }

    /// Whether the fine-grained token overrides disclosure section is expanded.
    #[must_use]
    pub const fn expanded(&self) -> bool {
        self.expanded
    }

    /// Expands or collapses the fine-grained token overrides section in Settings.
    pub const fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded;
    }

    /// Switches to a built-in [`ThemePreset`] (clearing any previous fine overrides while
    /// preserving secondary/tertiary slots that the plugin shipped with if needed).
    pub fn apply_preset(&mut self, preset: ThemePreset) {
        let mut next = preset.color_theme_spec();
        if self.shipped.base.secondary.is_some() && next.base.secondary.is_none() {
            next.base.secondary = self.shipped.base.secondary;
        }
        if self.shipped.base.tertiary.is_some() && next.base.tertiary.is_none() {
            next.base.tertiary = self.shipped.base.tertiary;
        }
        self.theme = next;
        self.open = None;
        self.changed = true;
        self.unsaved = true;
    }

    /// Resets every colour, contrast step, high-contrast flag, and override back to shipped.
    pub fn reset(&mut self) {
        self.theme = self.shipped;
        self.open = None;
        self.changed = true;
        self.unsaved = true;
    }

    /// Sets the tonal-ladder contrast multiplier (clamped to [`ThemeSpec::CONTRAST`]).
    pub fn set_contrast(&mut self, contrast: f32) {
        let (lo, hi) = ThemeSpec::CONTRAST;
        let next = if contrast.is_finite() {
            contrast.clamp(lo, hi)
        } else {
            1.0
        };
        if (self.theme.base.contrast - next).abs() > 1e-4 {
            self.theme.base.contrast = next;
            self.changed = true;
            self.unsaved = true;
        }
    }

    /// Toggles 3:1 high-contrast structural borders and full-strength secondary text.
    pub fn set_high_contrast(&mut self, enabled: bool) {
        if self.theme.high_contrast != enabled {
            self.theme.high_contrast = enabled;
            self.changed = true;
            self.unsaved = true;
        }
    }

    /// Sets or clears a single fine-grained [`OverrideRole`].
    pub fn set_override(&mut self, role: OverrideRole, color: Option<Color>) {
        self.theme.overrides.set(role, color);
        self.changed = true;
        self.unsaved = true;
    }

    /// Clears all fine-grained overrides while keeping the active preset / base seed.
    pub fn clear_overrides(&mut self) {
        if !self.theme.overrides.is_empty() {
            self.theme.overrides.clear();
            if matches!(self.open, Some(OpenSlot::Override(_))) {
                self.open = None;
            }
            self.changed = true;
            self.unsaved = true;
        }
    }

    /// Exports the complete active theme as human-readable `key = value` lines.
    #[must_use]
    pub fn export_text(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!("Background = {}\n", hex(self.theme.base.seed)));
        out.push_str(&format!("Accent = {}\n", hex(self.theme.base.primary)));
        match (self.theme.base.secondary, self.shipped.base.secondary) {
            (Some(c), _) => out.push_str(&format!("Second accent = {}\n", hex(c))),
            (None, Some(_)) => out.push_str(&format!("Second accent = {CLEAR_SENTINEL}\n")),
            (None, None) => {}
        }
        match (self.theme.base.tertiary, self.shipped.base.tertiary) {
            (Some(c), _) => out.push_str(&format!("Third accent = {}\n", hex(c))),
            (None, Some(_)) => out.push_str(&format!("Third accent = {CLEAR_SENTINEL}\n")),
            (None, None) => {}
        }
        out.push_str(&format!("Contrast = {:.2}\n", self.theme.base.contrast));
        if self.theme.high_contrast {
            out.push_str("High contrast = true\n");
        }
        for role in OverrideRole::ALL {
            match (
                self.theme.overrides.get(role),
                self.shipped.overrides.get(role),
            ) {
                (Some(c), _) => out.push_str(&format!("{} = {}\n", role.key(), hex(c))),
                (None, Some(_)) => out.push_str(&format!("{} = {CLEAR_SENTINEL}\n", role.key())),
                (None, None) => {}
            }
        }
        out
    }

    /// Imports theme entries from human-readable `key = value` lines (such as [`Self::export_text`]).
    ///
    /// Invalid or unknown lines are safely ignored. Returns the number of valid entries applied.
    pub fn import_text(&mut self, text: &str) -> usize {
        let applied = self.load_lines(text);
        if applied > 0 {
            self.changed = true;
            self.unsaved = true;
        }
        applied
    }

    /// Gives `t` these colours, the first time and after each change. Returns whether it did. Call
    /// it before the view is built.
    pub fn apply(&mut self, t: &mut Tokens) -> bool {
        let changed = self.take_changed();
        if changed {
            let resolved = self.theme.resolve();
            if resolved.high_contrast {
                if self.saved_borders.is_none() {
                    self.saved_borders = Some(capture_borders(t));
                }
            } else if let Some(saved) = self.saved_borders.take() {
                restore_borders(t, saved);
            }
            resolved.apply_to(t);
        }
        changed
    }

    /// Whether this is the first call or the user changed a colour since the last one, for a plugin
    /// that makes its palette from [`Self::spec`] or [`Self::resolved`] itself.
    pub const fn take_changed(&mut self) -> bool {
        std::mem::replace(&mut self.changed, false)
    }

    fn load_lines(&mut self, text: &str) -> usize {
        let mut applied = 0_usize;
        for line in text.lines() {
            let Some((raw_key, raw_val)) = line.split_once('=') else {
                continue;
            };
            let key = raw_key.trim();
            let val = raw_val.trim();
            if key.eq_ignore_ascii_case("Preset") {
                if let Some(preset) = ThemePreset::from_id(val) {
                    self.theme.base = preset.spec();
                    self.theme.high_contrast = preset.high_contrast();
                    applied += 1;
                }
                continue;
            }
            if key.eq_ignore_ascii_case("Contrast") {
                if let Some(c) = parse_contrast(val) {
                    self.theme.base.contrast = c;
                    applied += 1;
                }
                continue;
            }
            if key.eq_ignore_ascii_case("High contrast") {
                if let Some(b) = parse_bool(val) {
                    self.theme.high_contrast = b;
                    applied += 1;
                }
                continue;
            }
            if key == CoreSlot::Background.name() {
                if let Some(c) = parse_color(val) {
                    self.theme.base.seed = c;
                    applied += 1;
                }
                continue;
            }
            if key == CoreSlot::Accent.name() {
                if let Some(c) = parse_color(val) {
                    self.theme.base.primary = c;
                    applied += 1;
                }
                continue;
            }
            if key == CoreSlot::Secondary.name() {
                if is_clear_sentinel(val) {
                    self.theme.base.secondary = None;
                    applied += 1;
                } else if let Some(c) = parse_color(val) {
                    self.theme.base.secondary = Some(c);
                    applied += 1;
                }
                continue;
            }
            if key == CoreSlot::Tertiary.name() {
                if is_clear_sentinel(val) {
                    self.theme.base.tertiary = None;
                    applied += 1;
                } else if let Some(c) = parse_color(val) {
                    self.theme.base.tertiary = Some(c);
                    applied += 1;
                }
                continue;
            }
            if let Some(role) = OverrideRole::from_key(key) {
                if is_clear_sentinel(val) {
                    self.theme.overrides.set(role, None);
                    applied += 1;
                } else if let Some(c) = parse_color(val) {
                    self.theme.overrides.set(role, Some(c));
                    applied += 1;
                }
            }
        }
        applied
    }

    /// The lines of the persistence file: only what differs from the shipped colours.
    fn text(&self) -> String {
        let mut out = String::new();
        if !same_color(self.theme.base.seed, self.shipped.base.seed) {
            out.push_str(&format!("Background = {}\n", hex(self.theme.base.seed)));
        }
        if !same_color(self.theme.base.primary, self.shipped.base.primary) {
            out.push_str(&format!("Accent = {}\n", hex(self.theme.base.primary)));
        }
        match (self.theme.base.secondary, self.shipped.base.secondary) {
            (Some(now), was) if was.is_none_or(|w| !same_color(now, w)) => {
                out.push_str(&format!("Second accent = {}\n", hex(now)));
            }
            (None, Some(_)) => {
                out.push_str(&format!("Second accent = {CLEAR_SENTINEL}\n"));
            }
            _ => {}
        }
        match (self.theme.base.tertiary, self.shipped.base.tertiary) {
            (Some(now), was) if was.is_none_or(|w| !same_color(now, w)) => {
                out.push_str(&format!("Third accent = {}\n", hex(now)));
            }
            (None, Some(_)) => {
                out.push_str(&format!("Third accent = {CLEAR_SENTINEL}\n"));
            }
            _ => {}
        }
        if (self.theme.base.contrast - self.shipped.base.contrast).abs() >= 0.005 {
            out.push_str(&format!("Contrast = {:.2}\n", self.theme.base.contrast));
        }
        if self.theme.high_contrast != self.shipped.high_contrast {
            out.push_str(&format!("High contrast = {}\n", self.theme.high_contrast));
        }
        for role in OverrideRole::ALL {
            match (
                self.theme.overrides.get(role),
                self.shipped.overrides.get(role),
            ) {
                (Some(now), was) if was.is_none_or(|w| !same_color(now, w)) => {
                    out.push_str(&format!("{} = {}\n", role.key(), hex(now)));
                }
                (None, Some(_)) => {
                    out.push_str(&format!("{} = {CLEAR_SENTINEL}\n", role.key()));
                }
                _ => {}
            }
        }
        out
    }

    fn save(&mut self) {
        self.unsaved = false;
        self.failed = self
            .file
            .as_deref()
            .is_some_and(|file| write(file, &self.text()).is_err());
    }

    fn visible_override_roles(&self) -> impl Iterator<Item = OverrideRole> {
        let has_core_secondary = self.theme.base.secondary.is_some();
        let has_core_tertiary = self.theme.base.tertiary.is_some();
        OverrideRole::ALL.into_iter().filter(move |&role| {
            !matches!(role, OverrideRole::Canvas | OverrideRole::Accent)
                && !(role == OverrideRole::Secondary && has_core_secondary)
                && !(role == OverrideRole::Tertiary && has_core_tertiary)
        })
    }

    /// The open picker popup, anchored over the Settings panel.
    fn picker(&mut self, ui: &mut Ui, t: &Tokens) -> Option<El> {
        let open = self.open?;
        let key = open.key();
        let anchor = swatch_id(key);
        let had_escape = ui.keys().iter().any(|press| press.key == Key::Escape);
        if had_escape {
            // Escape closes one thing at a time.
            consume_escape(ui);
        }
        let mut stays = true;
        let id = format!("colors.{key}");
        let (popup, changed) = match open {
            OpenSlot::Core(slot) => {
                let Some((_, color)) = core_slots(&mut self.theme.base).find(|(s, _)| *s == slot)
                else {
                    self.open = None;
                    return None;
                };
                color_picker_popup(ui, t, &id, &anchor, &mut stays, color)
            }
            OpenSlot::Override(role) => {
                let mut current = self
                    .theme
                    .overrides
                    .get(role)
                    .unwrap_or_else(|| self.resolved().role_color(role));
                let (popup, changed) =
                    color_picker_popup(ui, t, &id, &anchor, &mut stays, &mut current);
                if changed {
                    self.theme.overrides.set(role, Some(current));
                }
                (popup, changed)
            }
        };
        self.changed |= changed;
        self.unsaved |= changed;
        if !stays {
            if had_escape {
                ui.focus(anchor.as_str());
            }
            self.open = None;
        }
        stays.then(|| popup.w(t.text.body * 20.0))
    }

    fn is_preset_active(&self, preset: ThemePreset) -> bool {
        if !self.theme.overrides.is_empty() {
            return false;
        }
        let p = preset.color_theme_spec();
        same_color(self.theme.base.seed, p.base.seed)
            && same_color(self.theme.base.primary, p.base.primary)
            && (self.theme.base.contrast - p.base.contrast).abs() < 0.005
            && self.theme.high_contrast == p.high_contrast
    }

    fn preview_strip(t: &Tokens, resolved: &ResolvedTheme) -> El {
        let plane_chip = |c: Color| {
            block(t.size.line, t.size.line)
                .radius(t.radius.control)
                .fill(c)
                .stroke(resolved.palette.hairline, t.stroke.hairline)
                .fixed()
        };
        let status_dot = |c: Color| block(t.size.dot, t.size.dot).pill().fill(c).fixed();
        let accent_badge = row([ink_text(
            t,
            "Aa",
            Type::Caption,
            Face::Body,
            resolved.palette.on_accent,
        )
        .lines(1)])
        .pad(t.space.xxs)
        .radius(t.radius.control)
        .fill(resolved.palette.accent)
        .align(Align::Center)
        .fixed();

        let mut items = vec![
            plane_chip(resolved.palette.well),
            plane_chip(resolved.palette.canvas),
            plane_chip(resolved.palette.surface),
            plane_chip(resolved.palette.raised),
            ink_text(t, "Aa", Type::Label, Face::Body, resolved.palette.ink)
                .lines(1)
                .fixed(),
            ink_text(t, "Aa", Type::Caption, Face::Body, resolved.palette.dim)
                .lines(1)
                .fixed(),
            accent_badge,
            status_dot(resolved.palette.success),
            status_dot(resolved.palette.warning),
            status_dot(resolved.palette.danger),
        ];
        if resolved.any_adapted() {
            items.push(spacer());
            items.push(
                ink_text(
                    t,
                    "Contrast adapted",
                    Type::Caption,
                    Face::Body,
                    resolved.palette.dim,
                )
                .lines(1)
                .fixed(),
            );
        }
        let border = if resolved.high_contrast {
            resolved.edge
        } else {
            resolved.palette.hairline
        };
        row(items)
            .gap(t.space.xs)
            .align(Align::Center)
            .pad(t.space.xs)
            .radius(t.radius.control)
            .fill(resolved.palette.surface)
            .stroke(border, t.stroke.hairline)
    }

    fn preset_card(ui: &mut Ui, t: &Tokens, preset: &ColorPreset, active: bool) -> El {
        let card_id = custom_preset_id(&preset.id);
        let hovered = morf_kit::hover(ui, t, card_id.as_str());
        let pressed = morf_kit::press(ui, t, card_id.as_str());
        let focused = ui.focus_visible(card_id.as_str());
        let preview = preset.spec.resolve();

        let card_r = t.radius.control;
        let has_secondary =
            preset.spec.base.secondary.is_some() || preset.spec.overrides.secondary.is_some();
        let second_bar = if has_secondary {
            preview.secondary.fill
        } else {
            preview.palette.raised
        };

        // Crisp mini waveform-like accent signal bars sitting directly on the theme ground
        // (single outer tile border, zero nested inner border box).
        const SIGNAL_BARS: [(f32, bool); 7] = [
            (0.36, false),
            (0.72, true),
            (1.00, true),
            (0.54, false),
            (0.86, true),
            (0.46, false),
            (0.64, true),
        ];
        let signal_h = t.size.line;
        let signal_bars = SIGNAL_BARS.into_iter().map(|(frac, primary)| {
            let bar_h = (signal_h * frac).max(t.space.xxs);
            let fill = if primary {
                preview.accent.fill
            } else {
                second_bar
            };
            block(0.0, bar_h).fill(fill).grow(1.0).basis(0.0).min_w(0.0)
        });
        let signal_row = row(signal_bars)
            .gap(t.space.xxs)
            .h(signal_h)
            .align(Align::Center);
        let signal_wrap = col([signal_row])
            .pad((t.space.s, t.space.xs))
            .align(Align::Stretch);

        let strip_h = t.space.xs;
        let bottom_strip = if let Some(stops) = preset.strip {
            let segments = stops.into_iter().map(|stop| {
                block(0.0, strip_h)
                    .fill(stop)
                    .grow(1.0)
                    .basis(0.0)
                    .min_w(0.0)
            });
            row(segments).gap(0.0).h(strip_h).align(Align::Stretch)
        } else {
            row([
                block(0.0, strip_h)
                    .fill(preview.palette.surface)
                    .grow(1.0)
                    .basis(0.0)
                    .min_w(0.0),
                block(0.0, strip_h)
                    .fill(preview.palette.raised)
                    .grow(1.0)
                    .basis(0.0)
                    .min_w(0.0),
            ])
            .gap(0.0)
            .h(strip_h)
            .align(Align::Stretch)
        };

        let preview_area = plate(preview.palette.canvas, [signal_wrap, bottom_strip]).gap(0.0);

        let label_ink = if active || hovered > 0.0 {
            t.tone(Tone::Ink)
        } else {
            t.tone(Tone::Dim)
        };
        let label_el = ink_text(t, &preset.label, Type::Caption, Face::Body, label_ink)
            .lines(1)
            .min_w(0.0);
        let label_band = col([label_el])
            .pad((t.space.xs, t.space.xxs))
            .align(Align::Stretch);

        let base_fill = if active {
            t.tone(Tone::Raised)
        } else {
            t.tone(Tone::Surface)
        };
        let wash = (hovered * 0.06 + pressed * 0.06).min(0.14);
        let card_fill = if wash > 0.0 {
            base_fill.mix(t.tone(Tone::Ink), wash)
        } else {
            base_fill
        };
        let border = if active {
            t.tone(Tone::Accent)
        } else if hovered > 0.0 {
            t.tone(Tone::Hairline)
                .mix(t.tone(Tone::Ink), hovered * 0.35)
        } else {
            t.tone(Tone::Hairline)
        };
        let border_w = if active {
            t.stroke.regular
        } else {
            t.stroke.hairline
        };

        let a11y_name = if preset.label.trim().is_empty() {
            preset.id.as_str()
        } else {
            preset.label.as_str()
        };
        let card_w = (t.size.control * 3.5).max(t.text.body * 6.5);
        let mut card = plate(card_fill, [preview_area, label_band])
            .gap(0.0)
            .w(card_w)
            .radius(card_r)
            .clip()
            .stroke(border, border_w)
            .cursor(Cursor::Pointer)
            .control(A11y::new(a11y_name, "button").value(if active {
                "selected"
            } else {
                "unselected"
            }))
            .id(card_id)
            .fixed();
        if focused {
            card = plane::apply_ring(card, t, Ring::Inset);
        }
        card
    }

    fn rows(&mut self, ui: &mut Ui, t: &Tokens) -> Vec<El> {
        let resolved = self.resolved();
        let differs = !same_theme(&self.theme, &self.shipped);

        // 1. Presets row: custom preview cards when configured, else Default + studio chips.
        let preset_row = if self.custom_presets.is_empty() {
            let mut preset_chips = Vec::with_capacity(UI_PRESETS.len() + 1);
            let default_btn = button(ui, t, PRESET_DEFAULT, "Default theme")
                .label("Default")
                .tone(if !differs { Tone::Ink } else { Tone::Dim })
                .variant(if !differs {
                    Variant::Soft
                } else {
                    Variant::Ghost
                });
            preset_chips.push(default_btn.el().fixed());
            for preset in UI_PRESETS {
                let active = differs && self.is_preset_active(preset);
                let id = preset_id(preset);
                let btn = button(ui, t, id.as_str(), preset.label())
                    .label(preset.label())
                    .tone(if active { Tone::Ink } else { Tone::Dim })
                    .variant(if active {
                        Variant::Soft
                    } else {
                        Variant::Ghost
                    });
                preset_chips.push(btn.el().fixed());
            }
            container::strip(t, preset_chips)
        } else {
            let active_id = self.active_preset_id();
            let cards: Vec<El> = self
                .custom_presets
                .iter()
                .map(|preset| {
                    let active = active_id == Some(preset.id.as_str());
                    Self::preset_card(ui, t, preset, active)
                })
                .collect();
            container::rack(t, cards).line_gap(t.rhythm().peer)
        };

        // 2. Core seed swatches + progressive disclosure toggle + Reset.
        let mut core_line: Vec<El> = core_slots(&mut self.theme.base)
            .map(|(slot, color)| {
                let name = slot.name();
                let open = self.open == Some(OpenSlot::Core(slot));
                let (swatch, _) = color_swatch(ui, t, &swatch_id(name), *color, open);
                container::field_row(t, name, swatch).fixed()
            })
            .collect();
        let override_count = self.theme.overrides.count();
        let more_label = if self.expanded {
            "Less".to_owned()
        } else if override_count > 0 {
            format!("Tokens ({override_count})")
        } else {
            "Tokens".to_owned()
        };
        let more_btn = button(ui, t, MORE_TOGGLE, "Customize colour tokens")
            .label(more_label)
            .tone(if self.expanded || override_count > 0 {
                Tone::Ink
            } else {
                Tone::Dim
            })
            .variant(if self.expanded {
                Variant::Soft
            } else {
                Variant::Ghost
            });
        let reset_btn = button(ui, t, RESET, "Reset colors")
            .label("Reset")
            .tone(if differs { Tone::Ink } else { Tone::Dim })
            .variant(Variant::Ghost);
        core_line.extend([spacer(), more_btn.el().fixed(), reset_btn.el().fixed()]);

        // 3. Contrast ladder chips + High-contrast borders toggle + live WCAG preview strip.
        let contrast_steps: Vec<El> = CONTRAST_STEPS
            .into_iter()
            .map(|(id, label, value)| {
                let active = (self.theme.base.contrast - value).abs() < 0.08;
                button(ui, t, id, label)
                    .label(label)
                    .tone(if active { Tone::Ink } else { Tone::Dim })
                    .variant(if active {
                        Variant::Soft
                    } else {
                        Variant::Ghost
                    })
                    .el()
                    .fixed()
            })
            .collect();
        let contrast_group = container::field_row(
            t,
            "Contrast",
            row(contrast_steps).gap(t.space.xxs).align(Align::Center),
        )
        .fixed();
        let hc_btn = button(ui, t, HIGH_CONTRAST, "High contrast borders")
            .label("Borders")
            .tone(if self.theme.high_contrast {
                Tone::Ink
            } else {
                Tone::Dim
            })
            .variant(if self.theme.high_contrast {
                Variant::Soft
            } else {
                Variant::Ghost
            });
        let contrast_line = vec![
            contrast_group,
            hc_btn.el().fixed(),
            spacer(),
            Self::preview_strip(t, &resolved).fixed(),
        ];

        let mut rows = vec![
            preset_row,
            container::strip(t, core_line),
            container::strip(t, contrast_line),
        ];

        // 4. Expanded fine-grained token overrides grouped by semantic role.
        if self.expanded {
            let visible: Vec<OverrideRole> = self.visible_override_roles().collect();
            let mut groups: Vec<El> = Vec::with_capacity(OverrideGroup::ALL.len() + 1);
            for group in OverrideGroup::ALL {
                let swatches: Vec<El> = visible
                    .iter()
                    .copied()
                    .filter(|role| role.group() == group)
                    .map(|role| {
                        let open = self.open == Some(OpenSlot::Override(role));
                        let display = resolved.role_color(role);
                        let (swatch, _) =
                            color_swatch(ui, t, &swatch_id(role.key()), display, open);
                        container::field_row(t, role.label(), swatch).fixed()
                    })
                    .collect();
                if !swatches.is_empty() {
                    groups.push(
                        col([
                            container::item_heading(t, group.label(), ""),
                            container::strip(t, swatches),
                        ])
                        .gap(t.space.xs)
                        .align(Align::Stretch),
                    );
                }
            }
            if !self.theme.overrides.is_empty() {
                let clear = button(ui, t, CLEAR_OVERRIDES, "Clear token overrides")
                    .label("Clear overrides")
                    .tone(Tone::Dim)
                    .variant(Variant::Ghost);
                groups.push(row([spacer(), clear.el().fixed()]).align(Align::Center));
            }
            rows.push(
                col(groups)
                    .gap(t.space.s)
                    .pad(t.space.xs)
                    .radius(t.radius.control)
                    .fill(t.tone(Tone::Well))
                    .align(Align::Stretch),
            );
        }

        if self.failed {
            let note = "Can't save the colors";
            rows.push(ink_text(
                t,
                note,
                Type::Caption,
                Face::Body,
                t.tone(Tone::Danger),
            ));
        }
        rows
    }
}

/// Replaces `file`; the shipped colors, with no text, need no file.
fn write(file: &Path, text: &str) -> std::io::Result<()> {
    if text.is_empty() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    moose_core::file::write(file, text)
}

impl SettingsSpec<'_> {
    /// Adds a Colors section: curated presets, seed & fine-grained colour pickers with live
    /// WCAG-preserved preview, and Reset to shipped defaults. [`Colors::apply`] shows a change on
    /// the next frame, which this requests automatically.
    #[must_use]
    pub fn colors(mut self, ui: &mut Ui, t: &Tokens, colors: &mut Colors) -> Self {
        if activated(ui, RESET) {
            colors.reset();
        }
        if activated(ui, MORE_TOGGLE) {
            colors.expanded = !colors.expanded;
            if !colors.expanded && matches!(colors.open, Some(OpenSlot::Override(_))) {
                colors.open = None;
            }
        }
        if activated(ui, CLEAR_OVERRIDES) {
            colors.clear_overrides();
        }
        if activated(ui, HIGH_CONTRAST) {
            colors.set_high_contrast(!colors.theme.high_contrast);
        }
        for (id, _, value) in CONTRAST_STEPS {
            if activated(ui, id) {
                colors.set_contrast(value);
            }
        }
        if colors.custom_presets.is_empty() {
            if activated(ui, PRESET_DEFAULT) {
                colors.reset();
            }
            for preset in UI_PRESETS {
                if activated(ui, preset_id(preset)) {
                    colors.apply_preset(preset);
                }
            }
        } else if let Some(hit_id) = colors
            .custom_presets
            .iter()
            .find(|preset| activated(ui, custom_preset_id(&preset.id)))
            .map(|preset| preset.id.clone())
        {
            colors.apply_custom_preset(&hit_id);
        }

        let pressed_core = core_slots(&mut colors.theme.base)
            .find(|(slot, _)| activated(ui, swatch_id(slot.name())))
            .map(|(slot, _)| OpenSlot::Core(slot));
        let pressed_override = if colors.expanded && pressed_core.is_none() {
            colors
                .visible_override_roles()
                .find(|role| activated(ui, swatch_id(role.key())))
                .map(OpenSlot::Override)
        } else {
            None
        };
        if let Some(slot) = pressed_core.or(pressed_override) {
            colors.open = (colors.open != Some(slot)).then_some(slot);
        }
        if let Some(popup) = colors.picker(ui, t) {
            self.popup = Some(popup);
        }
        if colors.changed {
            ui.request_frame();
        }
        // One write for a drag, at its end.
        if colors.unsaved && !ui.last_buttons().primary {
            colors.save();
        }
        self.section("Colors", colors.rows(ui, t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{SettingsState, settings_panel};
    use morf::prelude::{Input, KeyPress, Mods, col, stack};
    use morf_kit::testing::{Bench, centre};

    const SPEC: ThemeSpec = ThemeSpec::new(
        Color::oklch(0.22, 0.02, 65.0),
        Color::oklch(0.75, 0.13, 65.0),
    );

    #[test]
    fn a_picked_color_is_kept_until_reset() {
        let file = std::env::temp_dir()
            .join(format!("morf-colors-{}", std::process::id()))
            .join("colors.txt");
        let mut bench = Bench::new((640.0, 700.0));
        let mut state = SettingsState::default();
        let mut colors = Colors::at(&file, SPEC);
        let (mut open, mut applied) = (true, 0);
        let mut tokens = Tokens::studio();
        let mut build = |ui: &mut Ui| {
            applied += usize::from(colors.apply(&mut tokens));
            let spec = SettingsSpec::compact("settings").colors(ui, &tokens, &mut colors);
            let out = settings_panel(ui, &tokens, &mut state, spec);
            open = out.open;
            let card = col([out.el]).center().full();
            stack(std::iter::once(card).chain(out.floating)).full()
        };
        bench.frame(Input::default(), &mut build);
        let swatch = bench.rect(&swatch_id("Accent"));
        bench.click(centre(swatch), &mut build);
        bench.frame(Input::default(), &mut build);
        let hue = bench.rect("colors.Accent::picker::hue");
        bench.click(centre(hue), &mut build);
        let escape = KeyPress {
            key: Key::Escape,
            mods: Mods::default(),
        };
        let escape = Input {
            keys: vec![escape],
            ..Input::default()
        };
        bench.frame(escape, &mut build);
        assert!(open, "Escape closes the picker and leaves Settings");
        assert_eq!(colors.open, None);
        assert_eq!(applied, 2, "the shipped colors, then the picked one");
        let picked = hex(colors.spec().primary);
        assert_ne!(picked, hex(SPEC.primary));

        let mut again = Colors::at(&file, SPEC);
        assert_eq!(hex(again.spec().primary), picked);
        assert_eq!(again.spec().seed, SPEC.seed);
        let mut build = |ui: &mut Ui| {
            let spec = SettingsSpec::compact("settings").colors(ui, &tokens, &mut again);
            let out = settings_panel(ui, &tokens, &mut state, spec);
            col([out.el]).center().full()
        };
        bench.frame(Input::default(), &mut build);
        let reset = bench.rect(RESET);
        bench.click(centre(reset), &mut build);
        assert_eq!(*again.spec(), SPEC);
        assert!(!file.exists(), "nothing of the user's is left to keep");
        let _ = std::fs::remove_dir(file.parent().expect("a directory"));
    }

    #[test]
    fn a_damaged_file_gives_the_shipped_colors() {
        let file = std::env::temp_dir().join(format!("morf-colors-bad-{}", std::process::id()));
        std::fs::write(&file, "Accent = nonsense\nBackground\n= #fff\n\u{0}").expect("a file");
        assert_eq!(*Colors::at(&file, SPEC).spec(), SPEC);
        std::fs::remove_file(file).expect("removed");
    }

    #[test]
    fn presets_high_contrast_and_expanded_overrides_persist_and_reset_cleanly() {
        let dir = std::env::temp_dir().join(format!("morf-colors-full-{}", std::process::id()));
        let file = dir.join("colors.txt");
        let mut bench = Bench::new((720.0, 820.0));
        let mut state = SettingsState::default();
        let mut colors = Colors::at(&file, SPEC);
        let mut tokens = Tokens::studio();
        let original_panel_border = tokens.chrome.panel.border;

        let step =
            |ui: &mut Ui, colors: &mut Colors, tokens: &mut Tokens, state: &mut SettingsState| {
                let _ = colors.apply(tokens);
                let spec = SettingsSpec::compact("settings").colors(ui, tokens, colors);
                let out = settings_panel(ui, tokens, state, spec);
                let card = col([out.el]).center().full();
                stack(std::iter::once(card).chain(out.floating)).full()
            };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });

        // 1. Click High contrast preset -> enables edged borders and passes WCAG audit.
        let hc_preset = bench.rect(&preset_id(ThemePreset::HighContrast));
        bench.click(centre(hc_preset), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert!(colors.theme().high_contrast);
        assert!(tokens.edged(), "high contrast preset must enable 3:1 edges");
        assert!(
            colors.resolved().audit_wcag().is_ok(),
            "high contrast preset must pass WCAG audit"
        );

        // 2. Click Light preset -> disables high contrast and restores original panel border.
        let light_preset = bench.rect(&preset_id(ThemePreset::PaperLight));
        bench.click(centre(light_preset), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert!(!colors.theme().high_contrast);
        assert!(colors.resolved().light);
        assert_eq!(tokens.chrome.panel.border, original_panel_border);
        assert!(colors.resolved().audit_wcag().is_ok());

        // 3. Expand fine token overrides and pick a custom Modulation colour.
        let more = bench.rect(MORE_TOGGLE);
        bench.click(centre(more), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert!(colors.expanded());
        let mod_swatch = bench.rect(&swatch_id(OverrideRole::Modulation.key()));
        bench.click(centre(mod_swatch), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        let hue = bench.rect("colors.Modulation::picker::hue");
        bench.click(centre(hue), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert!(
            colors
                .theme()
                .overrides
                .get(OverrideRole::Modulation)
                .is_some(),
            "picking Modulation must store a fine override"
        );
        assert!(colors.resolved().audit_wcag().is_ok());

        // 4. Reload from disk -> Light preset + Modulation override round-trip cleanly.
        let reloaded = Colors::at(&file, SPEC);
        assert!(reloaded.resolved().light);
        assert_eq!(
            reloaded
                .theme()
                .overrides
                .get(OverrideRole::Modulation)
                .map(hex),
            colors
                .theme()
                .overrides
                .get(OverrideRole::Modulation)
                .map(hex)
        );
        assert!(reloaded.resolved().audit_wcag().is_ok());

        // 5. Export & import round-trip onto a fresh Colors instance.
        let exported = reloaded.export_text();
        let mut imported = Colors::new(SPEC);
        let count = imported.import_text(&exported);
        assert!(
            count >= 4,
            "export/import must apply core + override fields"
        );
        assert!(imported.resolved().light);
        assert_eq!(
            imported
                .theme()
                .overrides
                .get(OverrideRole::Modulation)
                .map(hex),
            reloaded
                .theme()
                .overrides
                .get(OverrideRole::Modulation)
                .map(hex)
        );

        // 6. Reset removes saved file cleanly.
        let reset = bench.rect(RESET);
        bench.click(centre(reset), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert_eq!(*colors.spec(), SPEC);
        assert!(colors.theme().overrides.is_empty());
        assert!(!file.exists(), "reset must delete persisted override file");
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn unified_color_settings_renders_cleanly_across_viewports_and_themes() {
        for (w, h) in [(420.0_f32, 540.0_f32), (680.0_f32, 760.0_f32)] {
            for preset in [
                ThemePreset::StudioDark,
                ThemePreset::PaperLight,
                ThemePreset::HighContrast,
            ] {
                let mut bench = Bench::new((w, h));
                let mut state = SettingsState::default();
                let mut colors = Colors::new(SPEC);
                colors.apply_preset(preset);
                colors.set_expanded(true);
                let mut tokens = Tokens::studio();
                bench.frame(Input::default(), &mut |ui| {
                    let _ = colors.apply(&mut tokens);
                    let spec = SettingsSpec::compact("settings").colors(ui, &tokens, &mut colors);
                    let out = settings_panel(ui, &tokens, &mut state, spec);
                    let card = col([out.el]).center().full();
                    stack(std::iter::once(card).chain(out.floating)).full()
                });
                for id in [
                    PRESET_DEFAULT.to_owned(),
                    preset_id(preset),
                    swatch_id("Background"),
                    swatch_id("Accent"),
                    MORE_TOGGLE.to_owned(),
                    RESET.to_owned(),
                    HIGH_CONTRAST.to_owned(),
                    swatch_id(OverrideRole::Surface.key()),
                    swatch_id(OverrideRole::Ink.key()),
                    swatch_id(OverrideRole::FocusRing.key()),
                    swatch_id(OverrideRole::PlotTrace.key()),
                ] {
                    let r = bench.rect(&id);
                    assert!(
                        r.w > 0.0 && r.h > 0.0 && r.x.is_finite() && r.y.is_finite(),
                        "widget {id} degenerate at ({w}x{h}, {preset:?}): {r:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn tok1_colors_apply_preserves_non_palette_overrides_on_tokens() {
        let mut colors = Colors::new(SPEC);
        let mut base = Tokens::studio();
        assert!(colors.apply(&mut base));

        let custom_overlay = Color::oklch(0.36, 0.05, 310.0);
        let custom_focus = Color::oklch(0.84, 0.17, 90.0);
        let custom_plot = Color::oklch(0.82, 0.17, 30.0);
        let custom_mod = Color::oklch(0.82, 0.15, 195.0);
        colors.set_override(OverrideRole::Overlay, Some(custom_overlay));
        colors.set_override(OverrideRole::FocusRing, Some(custom_focus));
        colors.set_override(OverrideRole::PlotTrace, Some(custom_plot));
        colors.set_override(OverrideRole::Modulation, Some(custom_mod));

        let mut updated = Tokens::studio();
        assert!(colors.apply(&mut updated));
        let expected = colors.resolved();
        assert_eq!(updated.tone(Tone::Overlay), expected.overlay);
        assert_eq!(updated.focus_color(), expected.focus_ring);
        assert_eq!(updated.plot_colors().trace, expected.plot.trace);
        assert_eq!(updated.modulation_color(), expected.modulation.text);
        assert_ne!(updated.tone(Tone::Overlay), base.tone(Tone::Overlay));
        assert_ne!(updated.focus_color(), base.focus_color());
        assert_ne!(updated.plot_colors().trace, base.plot_colors().trace);
        assert_ne!(updated.modulation_color(), base.modulation_color());
    }

    #[test]
    fn tok2_clearing_shipped_override_persists_across_save_and_reload() {
        let dir = std::env::temp_dir().join(format!("morf-colors-clear-{}", std::process::id()));
        let file = dir.join("colors.txt");
        let shipped = ColorThemeSpec::new(SPEC)
            .with_override(OverrideRole::Modulation, Color::oklch(0.80, 0.15, 190.0))
            .with_override(OverrideRole::PlotTrace, Color::oklch(0.82, 0.17, 35.0));

        // 1. Clear one shipped override, persist to disk, and reload.
        let mut colors = Colors::from_theme_at(&file, shipped);
        assert!(
            colors
                .theme()
                .overrides
                .get(OverrideRole::Modulation)
                .is_some()
        );
        colors.set_override(OverrideRole::Modulation, None);
        colors.save();

        let disk_text = std::fs::read_to_string(&file).expect("saved clear sentinel file");
        assert!(
            disk_text.contains("Modulation = none"),
            "saved file must record explicit clear sentinel, got:\n{disk_text}"
        );

        let reloaded = Colors::from_theme_at(&file, shipped);
        assert_eq!(
            reloaded.theme().overrides.get(OverrideRole::Modulation),
            None,
            "cleared shipped Modulation override must stay cleared after reload"
        );
        assert!(
            reloaded
                .theme()
                .overrides
                .get(OverrideRole::PlotTrace)
                .is_some(),
            "untouched shipped PlotTrace override must remain intact"
        );

        // 2. Export -> import onto a fresh shipped instance also preserves explicit clear.
        let exported = reloaded.export_text();
        let mut imported = Colors::from_theme(shipped);
        assert!(imported.import_text(&exported) > 0);
        assert_eq!(
            imported.theme().overrides.get(OverrideRole::Modulation),
            None
        );

        // 3. Clearing all overrides persists both clears; resetting removes the file cleanly.
        colors.clear_overrides();
        colors.save();
        let reloaded_all = Colors::from_theme_at(&file, shipped);
        assert!(reloaded_all.theme().overrides.is_empty());

        colors.reset();
        colors.save();
        assert_eq!(*colors.theme(), shipped);
        assert!(
            !file.exists(),
            "reset back to shipped theme must remove persisted file"
        );
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn custom_preset_cards_render_switch_theme_and_reset_to_shipped() {
        let midnight_spec = ColorThemeSpec::new(ThemeSpec {
            seed: Color::oklch(0.20, 0.03, 250.0),
            primary: Color::oklch(0.76, 0.16, 210.0),
            secondary: Some(Color::oklch(0.74, 0.14, 330.0)),
            tertiary: None,
            contrast: 1.0,
        });
        let daylight_spec = ColorThemeSpec::from_preset(ThemePreset::PaperLight);
        let ramp = [
            Color::oklch(0.32, 0.08, 260.0),
            Color::oklch(0.48, 0.13, 225.0),
            Color::oklch(0.64, 0.15, 180.0),
            Color::oklch(0.76, 0.15, 110.0),
            Color::oklch(0.84, 0.16, 55.0),
        ];
        let presets = vec![
            ColorPreset::new("midnight", "Midnight", midnight_spec).with_strip(ramp),
            ColorPreset::new("daylight", "Daylight", daylight_spec),
        ];

        let mut bench = Bench::new((640.0, 720.0));
        let mut state = SettingsState::default();
        let mut colors = Colors::new(SPEC).with_presets(presets);
        let mut tokens = Tokens::studio();

        assert_eq!(colors.active_preset_id(), None);
        assert!(!colors.apply_custom_preset("missing"));

        let step =
            |ui: &mut Ui, colors: &mut Colors, tokens: &mut Tokens, state: &mut SettingsState| {
                let _ = colors.apply(tokens);
                let spec = SettingsSpec::compact("settings").colors(ui, tokens, colors);
                let out = settings_panel(ui, tokens, state, spec);
                let card = col([out.el]).center().full();
                stack(std::iter::once(card).chain(out.floating)).full()
            };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });

        let midnight_rect = bench.rect(&custom_preset_id("midnight"));
        let daylight_rect = bench.rect(&custom_preset_id("daylight"));
        assert!(midnight_rect.w > 0.0 && midnight_rect.h > 0.0);
        assert!(daylight_rect.w > 0.0 && daylight_rect.h > 0.0);
        assert!(
            bench.ui.rect(PRESET_DEFAULT).is_none(),
            "built-in default chip must not render when custom presets are configured"
        );

        // Clicking Midnight card switches active_preset_id and updates theme.
        bench.click(centre(midnight_rect), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert_eq!(colors.active_preset_id(), Some("midnight"));
        assert!(same_theme(colors.theme(), &midnight_spec));
        assert!(colors.resolved().audit_wcag().is_ok());

        // Clicking Daylight card switches to the second preset.
        let daylight_rect = bench.rect(&custom_preset_id("daylight"));
        bench.click(centre(daylight_rect), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert_eq!(colors.active_preset_id(), Some("daylight"));
        assert!(same_theme(colors.theme(), &daylight_spec));
        assert!(colors.resolved().light);

        // Clicking Reset restores the shipped theme and clears active custom preset.
        let reset_rect = bench.rect(RESET);
        bench.click(centre(reset_rect), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert_eq!(*colors.spec(), SPEC);
        assert_eq!(colors.active_preset_id(), None);

        // Clearing custom presets restores the default built-in preset chips.
        colors.set_presets(Vec::new());
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut colors, &mut tokens, &mut state)
        });
        assert!(bench.rect(PRESET_DEFAULT).w > 0.0);

        // Multi-viewport & multi-theme visual layout check with mixed strip/no-strip presets.
        let amber_spec = ColorThemeSpec::from_preset(ThemePreset::AnalogWarm);
        let ice_spec = ColorThemeSpec::from_preset(ThemePreset::IceLab);
        let ice_ramp = [
            Color::oklch(0.28, 0.06, 240.0),
            Color::oklch(0.45, 0.11, 220.0),
            Color::oklch(0.62, 0.14, 200.0),
            Color::oklch(0.76, 0.12, 185.0),
            Color::oklch(0.88, 0.06, 175.0),
        ];
        let gallery = vec![
            ColorPreset::new("midnight", "Midnight", midnight_spec).with_strip(ramp),
            ColorPreset::new("daylight", "Daylight", daylight_spec),
            ColorPreset::new("amber", "Amber Desk", amber_spec),
            ColorPreset::new("ice", "Ice Lab", ice_spec).with_strip(ice_ramp),
        ];
        for (theme_name, mut base_tokens, active_preset) in [
            ("studio", Tokens::studio(), "midnight"),
            ("graphite", Tokens::graphite(), "ice"),
            ("light", Tokens::studio(), "daylight"),
        ] {
            for (w, h) in [(420.0_f32, 560.0_f32), (680.0_f32, 720.0_f32)] {
                let mut b = Bench::new((w, h));
                let mut st = SettingsState::default();
                let mut c = Colors::new(SPEC).with_presets(gallery.clone());
                assert!(c.apply_custom_preset(active_preset));
                let _ = c.apply(&mut base_tokens);
                b.frame(Input::default(), &mut |ui| {
                    let spec = SettingsSpec::compact("settings").colors(ui, &base_tokens, &mut c);
                    let out = settings_panel(ui, &base_tokens, &mut st, spec);
                    let card = col([out.el]).center().full();
                    stack(std::iter::once(card).chain(out.floating))
                        .fill(base_tokens.tone(Tone::Well))
                        .full()
                });
                let rects: Vec<morf::Rect> = gallery
                    .iter()
                    .map(|p| b.rect(&custom_preset_id(&p.id)))
                    .collect();
                for (p, r) in gallery.iter().zip(&rects) {
                    assert!(
                        r.w > 0.0
                            && r.h > 0.0
                            && r.x >= -0.5
                            && r.y >= -0.5
                            && r.x + r.w <= w + 0.5
                            && r.y + r.h <= h + 0.5,
                        "preset card `{}` out of bounds at {theme_name} {w}x{h}: {r:?}",
                        p.id
                    );
                }
                // All cards (with or without a 5-stop strip) stay uniform in width and height.
                let first = rects[0];
                for (p, r) in gallery.iter().zip(&rects).skip(1) {
                    assert!(
                        (r.w - first.w).abs() < 1.0 && (r.h - first.h).abs() < 1.0,
                        "preset card `{}` size {r:?} diverged from first {first:?} at {theme_name} {w}x{h}",
                        p.id
                    );
                }
            }
        }
    }
}
