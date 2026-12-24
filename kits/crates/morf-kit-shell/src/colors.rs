//! The colours of a plugin that its user may change: small boxes in Settings, kept in a file.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use morf::Ui;
use morf::prelude::{Color, El, Key, spacer};
use morf_kit::{Face, Palette, ThemeSpec, Tokens, Tone, Type, activated, container, ink_text};
use morf_kit_controls::{Variant, button};
use morf_kit_entry::{ColorFormat, color_picker_popup, color_swatch, format_color, parse_color};

use crate::consume_escape;
use crate::settings::SettingsSpec;

const RESET: &str = "colors.reset";

/// The colours of a [`ThemeSpec`] as the user wants them, for [`SettingsSpec::colors`].
#[derive(Debug, Clone)]
pub struct Colors {
    shipped: ThemeSpec,
    spec: ThemeSpec,
    file: Option<PathBuf>,
    /// The colour whose picker is open.
    open: Option<&'static str>,
    changed: bool,
    unsaved: bool,
    failed: bool,
}

/// The colours that `spec` sets itself, by name. It derives the others from these.
fn named(spec: &mut ThemeSpec) -> impl Iterator<Item = (&'static str, &mut Color)> {
    [
        ("Background", Some(&mut spec.seed)),
        ("Accent", Some(&mut spec.primary)),
        ("Second accent", spec.secondary.as_mut()),
        ("Third accent", spec.tertiary.as_mut()),
    ]
    .into_iter()
    .filter_map(|(name, color)| Some((name, color?)))
}

fn hex(color: Color) -> String {
    format_color(color, ColorFormat::Hex)
}

fn swatch_id(name: &str) -> String {
    format!("colors.{name}::swatch")
}

impl Colors {
    /// The colours a plugin ships with. What the user changes lasts as long as this value.
    #[must_use]
    pub const fn new(shipped: ThemeSpec) -> Self {
        Self {
            shipped,
            spec: shipped,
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
        for (name, color) in named(&mut colors.spec) {
            let kept = text.lines().filter_map(|line| line.split_once('='));
            let mut kept = kept.filter(|(key, _)| key.trim() == name);
            if let Some(kept) = kept.next_back().and_then(|(_, value)| parse_color(value)) {
                *color = kept;
            }
        }
        colors.file = Some(file);
        colors
    }

    #[must_use]
    pub const fn spec(&self) -> &ThemeSpec {
        &self.spec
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
        named(&mut spec)
            .zip(named(&mut shipped))
            .map(|((name, now), (_, was))| (name, hex(*now), hex(*was)))
            .filter(|(_, now, was)| now != was)
            .map(|(name, now, _)| format!("{name} = {now}\n"))
            .collect()
    }

    fn save(&mut self) {
        self.unsaved = false;
        self.failed = self
            .file
            .as_deref()
            .is_some_and(|file| write(file, &self.text()).is_err());
    }

    /// The open picker, over the panel.
    fn picker(&mut self, ui: &mut Ui, t: &Tokens) -> Option<El> {
        let open = self.open?;
        let anchor = swatch_id(open);
        let Some((_, color)) = named(&mut self.spec).find(|(name, _)| *name == open) else {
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

    fn rows(&mut self, ui: &mut Ui, t: &Tokens) -> Vec<El> {
        let differs = !self.text().is_empty();
        let mut line: Vec<El> = named(&mut self.spec)
            .map(|(name, color)| {
                let open = self.open == Some(name);
                let (swatch, _) = color_swatch(ui, t, &swatch_id(name), *color, open);
                container::field_row(t, name, swatch).fixed()
            })
            .collect();
        let reset = button(ui, t, RESET, "Reset colors")
            .label("Reset")
            .tone(if differs { Tone::Ink } else { Tone::Dim })
            .variant(Variant::Ghost);
        line.extend([spacer(), reset.el().fixed()]);
        let mut rows = vec![container::strip(t, line)];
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

/// Replaces `file` in one step, so that no other window reads half of it.
fn write(file: &Path, text: &str) -> std::io::Result<()> {
    if text.is_empty() {
        return match std::fs::remove_file(file) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let new = file.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&new, text)?;
    std::fs::rename(&new, file)
}

impl SettingsSpec<'_> {
    /// Adds a Colors section: a small box for each colour, and the way back to the shipped ones.
    /// [`Colors::apply`] shows a change on the next frame, which this asks for.
    #[must_use]
    pub fn colors(mut self, ui: &mut Ui, t: &Tokens, colors: &mut Colors) -> Self {
        if activated(ui, RESET) {
            colors.spec = colors.shipped;
            (colors.changed, colors.unsaved) = (true, true);
        }
        let pressed = named(&mut colors.spec).find(|(name, _)| activated(ui, swatch_id(name)));
        if let Some((name, _)) = pressed {
            colors.open = (colors.open != Some(name)).then_some(name);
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
}
