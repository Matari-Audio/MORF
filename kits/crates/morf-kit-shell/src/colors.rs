//! The colours of a plugin that its user may change: small boxes in Settings, optional named
//! presets, undo/reset, and persistence to a file.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use morf::Ui;
use morf::prelude::{Color, El, Key, spacer};
use morf_kit::behavior::consume_escape;
use morf_kit::{Face, Palette, ThemeSpec, Tokens, Tone, Type, activated, container, ink_text};
use morf_kit_controls::{Variant, button};
use morf_kit_entry::{ColorFormat, color_picker_popup, color_swatch, format_color, parse_color};

use crate::settings::SettingsSpec;

const RESET: &str = "colors.reset";
const UNDO: &str = "colors.undo";
const MAX_SAVED_PRESETS: usize = 16;

/// Canonical persistence keys for [`ThemeSpec`] slots (never change when UI labels are customized).
const CANONICAL_KEYS: [&str; 4] = ["Background", "Accent", "Second accent", "Third accent"];

/// User-facing labels for the up to four customizable [`ThemeSpec`] slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorSlotLabels {
    pub background: &'static str,
    pub primary: &'static str,
    pub secondary: &'static str,
    pub tertiary: &'static str,
}

impl ColorSlotLabels {
    /// Default generic slot labels (`Background`, `Accent`, `Second accent`, `Third accent`).
    pub const DEFAULT: Self = Self {
        background: CANONICAL_KEYS[0],
        primary: CANONICAL_KEYS[1],
        secondary: CANONICAL_KEYS[2],
        tertiary: CANONICAL_KEYS[3],
    };

    /// Construct custom user-facing labels for all four [`ThemeSpec`] slots.
    #[must_use]
    pub const fn new(
        background: &'static str,
        primary: &'static str,
        secondary: &'static str,
        tertiary: &'static str,
    ) -> Self {
        Self {
            background,
            primary,
            secondary,
            tertiary,
        }
    }

    const fn array(self) -> [&'static str; 4] {
        [self.background, self.primary, self.secondary, self.tertiary]
    }
}

impl Default for ColorSlotLabels {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A named colour preset selectable from [`Colors`] (either built-in or user-saved).
#[derive(Debug, Clone, PartialEq)]
pub struct ColorPreset {
    pub name: String,
    pub spec: ThemeSpec,
    pub removable: bool,
}

impl ColorPreset {
    /// A shipped, non-removable colour preset.
    #[must_use]
    pub fn builtin(name: impl Into<String>, spec: ThemeSpec) -> Self {
        Self {
            name: name.into(),
            spec,
            removable: false,
        }
    }

    /// A user-saved, removable colour preset.
    #[must_use]
    pub fn saved(name: impl Into<String>, spec: ThemeSpec) -> Self {
        Self {
            name: name.into(),
            spec,
            removable: true,
        }
    }
}

/// Whether two [`ThemeSpec`]s match in displayed 8-bit sRGB across all active slots.
#[must_use]
pub fn same_spec(a: &ThemeSpec, b: &ThemeSpec) -> bool {
    let eq_opt = |x: Option<Color>, y: Option<Color>| match (x, y) {
        (Some(cx), Some(cy)) => cx.to_srgb_rgba8() == cy.to_srgb_rgba8(),
        (None, None) => true,
        _ => false,
    };
    a.seed.to_srgb_rgba8() == b.seed.to_srgb_rgba8()
        && a.primary.to_srgb_rgba8() == b.primary.to_srgb_rgba8()
        && eq_opt(a.secondary, b.secondary)
        && eq_opt(a.tertiary, b.tertiary)
}

/// The colours of a [`ThemeSpec`] as the user wants them, for [`SettingsSpec::colors`].
#[derive(Debug, Clone)]
pub struct Colors {
    shipped: ThemeSpec,
    spec: ThemeSpec,
    previous: Option<ThemeSpec>,
    labels: ColorSlotLabels,
    presets: Vec<ColorPreset>,
    file: Option<PathBuf>,
    /// Canonical key of the colour whose picker is open.
    open: Option<&'static str>,
    changed: bool,
    unsaved: bool,
    failed: bool,
}

/// The colours that `spec` sets itself, as `(canonical_key, ui_label, &mut Color)`.
fn slots_mut(
    spec: &mut ThemeSpec,
    labels: ColorSlotLabels,
) -> impl Iterator<Item = (&'static str, &'static str, &mut Color)> {
    let ui_labels = labels.array();
    [
        (CANONICAL_KEYS[0], ui_labels[0], Some(&mut spec.seed)),
        (CANONICAL_KEYS[1], ui_labels[1], Some(&mut spec.primary)),
        (CANONICAL_KEYS[2], ui_labels[2], spec.secondary.as_mut()),
        (CANONICAL_KEYS[3], ui_labels[3], spec.tertiary.as_mut()),
    ]
    .into_iter()
    .filter_map(|(key, label, color)| Some((key, label, color?)))
}

fn hex(color: Color) -> String {
    format_color(color, ColorFormat::Hex)
}

fn swatch_id(key: &str) -> String {
    format!("colors.{key}::swatch")
}

fn preset_id(index: usize) -> String {
    format!("colors.preset.{index}")
}

impl Colors {
    /// The colours a plugin ships with. What the user changes lasts as long as this value.
    #[must_use]
    pub const fn new(shipped: ThemeSpec) -> Self {
        Self {
            shipped,
            spec: shipped,
            previous: None,
            labels: ColorSlotLabels::DEFAULT,
            presets: Vec::new(),
            file: None,
            open: None,
            changed: true,
            unsaved: false,
            failed: false,
        }
    }

    /// The colours kept in `file`, one `name = #rrggbb` to a line. A colour that is not there, or
    /// that no one can read, is the shipped one.
    #[must_use]
    pub fn at(file: impl Into<PathBuf>, shipped: ThemeSpec) -> Self {
        let file = file.into();
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let mut colors = Self::new(shipped);
        for (key, _, color) in slots_mut(&mut colors.spec, colors.labels) {
            let kept = text.lines().filter_map(|line| line.split_once('='));
            let mut kept = kept.filter(|(k, _)| k.trim() == key);
            if let Some(kept) = kept.next_back().and_then(|(_, value)| parse_color(value)) {
                *color = kept;
            }
        }
        colors.file = Some(file);
        colors
    }

    /// Customize the user-facing slot labels while preserving canonical on-disk keys.
    #[must_use]
    pub const fn with_labels(mut self, labels: ColorSlotLabels) -> Self {
        self.labels = labels;
        self
    }

    /// Attach named colour presets (built-in and/or saved) shown as selectable chips.
    #[must_use]
    pub fn with_presets(mut self, presets: impl IntoIterator<Item = ColorPreset>) -> Self {
        self.presets = presets.into_iter().collect();
        self
    }

    #[must_use]
    pub const fn labels(&self) -> ColorSlotLabels {
        self.labels
    }

    #[must_use]
    pub fn presets(&self) -> &[ColorPreset] {
        &self.presets
    }

    #[must_use]
    pub const fn previous(&self) -> Option<ThemeSpec> {
        self.previous
    }

    #[must_use]
    pub const fn spec(&self) -> &ThemeSpec {
        &self.spec
    }

    /// Replace the active [`ThemeSpec`], recording the prior spec for [`Self::undo`].
    pub fn set_spec(&mut self, spec: ThemeSpec) {
        if !same_spec(&self.spec, &spec) {
            self.previous = Some(self.spec);
        }
        self.spec = spec;
        self.open = None;
        self.changed = true;
        self.unsaved = true;
    }

    /// Apply a named preset by case-insensitive match. Returns `true` if found.
    pub fn apply_preset(&mut self, name: &str) -> bool {
        let Some(spec) = self
            .presets
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
            .map(|p| p.spec)
        else {
            return false;
        };
        self.set_spec(spec);
        true
    }

    /// Save the active colours as a removable preset, updating any existing removable preset of
    /// the same name (case-insensitive) and capping saved presets at 16.
    pub fn save_preset(&mut self, raw_name: &str) -> Option<String> {
        let trimmed = raw_name.trim();
        if trimmed.is_empty() {
            return None;
        }
        let name: String = trimmed.chars().take(24).collect();
        if let Some(existing) = self
            .presets
            .iter_mut()
            .find(|p| p.removable && p.name.eq_ignore_ascii_case(&name))
        {
            existing.name.clone_from(&name);
            existing.spec = self.spec;
        } else {
            let saved_count = self.presets.iter().filter(|p| p.removable).count();
            if saved_count >= MAX_SAVED_PRESETS
                && let Some(oldest) = self.presets.iter().position(|p| p.removable)
            {
                self.presets.remove(oldest);
            }
            self.presets
                .push(ColorPreset::saved(name.clone(), self.spec));
        }
        Some(name)
    }

    /// Delete a removable preset by case-insensitive name. Built-in presets are never removed.
    pub fn delete_preset(&mut self, name: &str) -> bool {
        let before = self.presets.len();
        self.presets
            .retain(|p| !p.removable || !p.name.eq_ignore_ascii_case(name));
        self.presets.len() != before
    }

    /// Restore the shipped colours, keeping the prior colours available for [`Self::undo`].
    pub fn reset(&mut self) {
        self.set_spec(self.shipped);
    }

    /// Swap back to the previous [`ThemeSpec`] captured before the last preset/reset change.
    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.previous else {
            return false;
        };
        self.set_spec(prev);
        true
    }

    /// Gives `t` these colours, the first time and after each change. Returns whether it did. Call
    /// it before the view is built.
    pub fn apply(&mut self, t: &mut Tokens) -> bool {
        let changed = self.take_changed();
        if changed {
            t.color = Palette::from_spec(&self.spec);
        }
        changed
    }

    /// Whether this is the first call or the user changed a colour since the last one, for a plugin
    /// that makes its palette from [`Self::spec`] itself.
    pub const fn take_changed(&mut self) -> bool {
        std::mem::replace(&mut self.changed, false)
    }

    /// The lines of the file: only what differs from the shipped colours.
    fn text(&self) -> String {
        let (mut spec, mut shipped) = (self.spec, self.shipped);
        slots_mut(&mut spec, self.labels)
            .zip(slots_mut(&mut shipped, self.labels))
            .map(|((key, _, now), (_, _, was))| (key, hex(*now), hex(*was)))
            .filter(|(_, now, was)| now != was)
            .map(|(key, now, _)| format!("{key} = {now}\n"))
            .collect()
    }

    fn save(&mut self) {
        self.unsaved = false;
        self.failed = self
            .file
            .as_deref()
            .is_some_and(|file| write(file, &self.text()).is_err());
    }

    /// Process swatch/preset/reset/undo interactions and return the active colour picker popup,
    /// if any, so custom Settings tabs can hoist it directly.
    pub fn step_and_picker(&mut self, ui: &mut Ui, t: &Tokens) -> Option<El> {
        if activated(ui, RESET) {
            self.reset();
        }
        if activated(ui, UNDO) {
            self.undo();
        }
        let picked_preset = (0..self.presets.len())
            .find(|&i| activated(ui, preset_id(i)))
            .map(|i| self.presets[i].spec);
        if let Some(spec) = picked_preset {
            self.set_spec(spec);
        }
        let pressed = slots_mut(&mut self.spec, self.labels)
            .find(|(key, _, _)| activated(ui, swatch_id(key)))
            .map(|(key, _, _)| key);
        if let Some(key) = pressed {
            self.open = (self.open != Some(key)).then_some(key);
        }
        let popup = self.picker(ui, t);
        if self.changed {
            ui.request_frame();
        }
        // One write for a drag, at its end.
        if self.unsaved && !ui.last_buttons().primary {
            self.save();
        }
        popup
    }

    /// The open picker, over the panel.
    fn picker(&mut self, ui: &mut Ui, t: &Tokens) -> Option<El> {
        let open = self.open?;
        let anchor = swatch_id(open);
        let Some((_, _, color)) =
            slots_mut(&mut self.spec, self.labels).find(|(key, _, _)| *key == open)
        else {
            self.open = None;
            return None;
        };
        if ui.keys().iter().any(|press| press.key == Key::Escape) {
            // Escape closes one thing at a time.
            consume_escape(ui);
            ui.focus(anchor.as_str());
        }
        let mut stays = true;
        let id = format!("colors.{open}");
        let (popup, changed) = color_picker_popup(ui, t, &id, &anchor, &mut stays, color);
        self.changed |= changed;
        self.unsaved |= changed;
        if !stays {
            self.open = None;
        }
        stays.then(|| popup.w(t.text.body * 20.0))
    }

    /// Build the swatch row, optional preset chip strip, undo/reset controls, and save error note.
    pub fn rows(&mut self, ui: &mut Ui, t: &Tokens) -> Vec<El> {
        let differs = !self.text().is_empty();
        let mut line: Vec<El> = slots_mut(&mut self.spec, self.labels)
            .map(|(key, label, color)| {
                let open = self.open == Some(key);
                let (swatch, _) = color_swatch(ui, t, &swatch_id(key), *color, open);
                container::field_row(t, label, swatch).fixed()
            })
            .collect();
        line.push(spacer());
        if self.previous.is_some() {
            let undo = button(ui, t, UNDO, "Undo color change")
                .label("Undo")
                .tone(Tone::Ink)
                .variant(Variant::Ghost);
            line.push(undo.el().fixed());
        }
        let reset = button(ui, t, RESET, "Reset colors")
            .label("Reset")
            .tone(if differs { Tone::Ink } else { Tone::Dim })
            .variant(Variant::Ghost);
        line.push(reset.el().fixed());
        let mut rows = vec![container::strip(t, line)];
        if !self.presets.is_empty() {
            let chips: Vec<El> = self
                .presets
                .iter()
                .enumerate()
                .map(|(i, preset)| {
                    let active = same_spec(&self.spec, &preset.spec);
                    button(ui, t, preset_id(i), &preset.name)
                        .label(&preset.name)
                        .tone(if active { Tone::Accent } else { Tone::Ink })
                        .variant(if active {
                            Variant::Solid
                        } else {
                            Variant::Soft
                        })
                        .el()
                        .fixed()
                })
                .collect();
            rows.push(container::strip(t, chips));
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
    /// Adds a Colors section: a small box for each colour, optional preset chips, undo, and the
    /// way back to the shipped ones. [`Colors::apply`] shows a change on the next frame, which
    /// this asks for.
    #[must_use]
    pub fn colors(mut self, ui: &mut Ui, t: &Tokens, colors: &mut Colors) -> Self {
        if let Some(popup) = colors.step_and_picker(ui, t) {
            self.popup = Some(popup);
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
    fn custom_slot_labels_presets_save_delete_and_undo() {
        let alt = ThemeSpec::new(
            Color::oklch(0.145, 0.004, 250.0),
            Color::oklch(0.79, 0.125, 224.0),
        );
        let labels = ColorSlotLabels::new("Background", "Oscillator", "Noise", "Drive");
        let mut colors = Colors::new(SPEC).with_labels(labels).with_presets([
            ColorPreset::builtin("Default", SPEC),
            ColorPreset::builtin("Alt", alt),
        ]);
        assert_eq!(colors.labels(), labels);
        assert!(colors.apply_preset("alt"));
        assert!(same_spec(colors.spec(), &alt));
        assert_eq!(colors.previous(), Some(SPEC));

        assert_eq!(
            colors.save_preset("  My Custom  "),
            Some("My Custom".into())
        );
        assert_eq!(colors.presets().len(), 3);
        assert!(colors.delete_preset("my custom"));
        assert!(
            !colors.delete_preset("Default"),
            "built-in presets are protected"
        );

        colors.reset();
        assert!(same_spec(colors.spec(), &SPEC));
        assert!(colors.undo());
        assert!(same_spec(colors.spec(), &alt));
    }

    #[test]
    fn a_damaged_file_gives_the_shipped_colors() {
        let file = std::env::temp_dir().join(format!("morf-colors-bad-{}", std::process::id()));
        std::fs::write(&file, "Accent = nonsense\nBackground\n= #fff\n\u{0}").expect("a file");
        assert_eq!(*Colors::at(&file, SPEC).spec(), SPEC);
        std::fs::remove_file(file).expect("removed");
    }
}
