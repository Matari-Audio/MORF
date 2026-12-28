//! The frame every plugin editor stands in: a top bar, a stage, docked panels, an optional
//! docked footer, and one overlay.

use morf::Ui;
use morf::prelude::{Align, El, Id, Len, block, col, row, stack};
use morf_kit::{
    Face, Inverted, Role, Skin, Switch, Symbol, Tokens, Tone, Type, Value, container, flip,
    ink_text, power_button, symbol,
};
use morf_kit_controls::{
    AudioGlyph, ParamHintFlags, S2Icon, Variant, audio_glyph, button, choice, report_hover_str,
    s2_glyph,
};
use morf_kit_overlay::{Dock, DockPanel, dock};

/// What was pressed in a [`ShellBar`]. A bypass needs no action: its switch has already moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellAction {
    /// The title: usually the About card.
    Brand,
    /// The preset name: opens the browser.
    Presets,
    PrevPreset,
    NextPreset,
    /// Switch to the other A/B set.
    Compare,
    Undo,
    Redo,
    /// The `?` help button: opens or toggles the guided tour / quick-start help.
    Help,
    Settings,
}

/// A laid-out [`ShellBar`], and what was pressed in it.
#[derive(Debug, Clone)]
pub struct ShellBarOutput {
    pub el: El,
    pub action: Option<ShellAction>,
}

struct Preset {
    name: String,
    dirty: bool,
}

struct History {
    undo: bool,
    redo: bool,
}

/// Builds a plugin's top bar; see [`shell_bar`].
#[must_use]
pub struct ShellBar<'a> {
    id: Id,
    title: String,
    brand: Option<El>,
    start_items: Vec<El>,
    preset: Option<Preset>,
    middle: Option<El>,
    compare: Option<bool>,
    history: Option<History>,
    bypass: Option<&'a mut dyn Switch>,
    bypass_value: Option<&'a mut dyn Value>,
    help: bool,
    settings: bool,
    trailing: Vec<El>,
}

impl std::fmt::Debug for ShellBar<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellBar")
            .field("id", &self.id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// The bar over a plugin: title, presets in the middle, and the session controls. Only the zones
/// asked for appear, always in the same order.
///
/// ```
/// # use morf::prelude::{El, Ui};
/// # use morf_kit::Tokens;
/// use morf_kit_shell::{DockPanel, ShellAction, plugin_shell, shell_bar};
/// # struct App { preset: String, dirty: bool, second: bool, bypassed: bool, width: f32, open: bool }
/// # impl App { fn undo(&mut self) {} fn redo(&mut self) {} }
/// # fn view(ui: &mut Ui, t: &Tokens, app: &mut App, stage: El, inspector: El, modal: Option<El>) -> El {
/// let bar = shell_bar("shell", "Filter")
///     .preset(app.preset.as_str(), app.dirty)
///     .compare(app.second)
///     .history(true, false)
///     .bypass(&mut app.bypassed)
///     .settings()
///     .show(ui, t);
/// match bar.action {
///     Some(ShellAction::Compare) => app.second = !app.second,
///     Some(ShellAction::Undo) => app.undo(),
///     Some(ShellAction::Settings) => app.open = !app.open,
///     _ => {}
/// }
/// plugin_shell("shell", stage)
///     .top(bar.el)
///     .right(DockPanel::new(inspector).resizable(&mut app.width, 180.0..=360.0).open(app.open))
///     .overlay(modal)
///     .el(ui, t)
/// # }
/// ```
///
/// Handle the action before building a modal, and the modal opens on the frame of the press. The
/// parts are `"{id}::brand"`, `"::presets"`, `"::prev"`, `"::next"`, `"::ab"`, `"::undo"`,
/// `"::redo"`, `"::power"`, `"::help"`, and `"::settings"`, while the three layout zones carry
/// stable tour anchor IDs `"bar::start"`, `"bar::middle"`, and `"bar::end"`.
pub fn shell_bar<'a>(id: impl Into<Id>, title: impl Into<String>) -> ShellBar<'a> {
    ShellBar {
        id: id.into(),
        title: title.into(),
        brand: None,
        start_items: Vec::new(),
        preset: None,
        middle: None,
        compare: None,
        history: None,
        bypass: None,
        bypass_value: None,
        help: false,
        settings: false,
        trailing: Vec::new(),
    }
}

impl<'a> ShellBar<'a> {
    /// A logo in place of the title's text; the title stays its spoken name.
    pub fn brand(mut self, logo: El) -> Self {
        self.brand = Some(logo);
        self
    }
    /// Extra control placed right beside the brand button inside `"bar::start"` (for example mode
    /// tabs or view selectors).
    pub fn start(mut self, el: El) -> Self {
        self.start_items.push(el);
        self
    }
    /// The loaded preset between previous and next, with a dot while it is `dirty`. Mutually
    /// exclusive with [`Self::middle`].
    pub fn preset(mut self, name: impl Into<String>, dirty: bool) -> Self {
        self.preset = Some(Preset {
            name: name.into(),
            dirty,
        });
        self.middle = None;
        self
    }
    /// Custom centered widget placed inside `"bar::middle"` (for example a custom preset trigger
    /// bar). Mutually exclusive with [`Self::preset`].
    pub fn middle(mut self, el: El) -> Self {
        self.middle = Some(el);
        self.preset = None;
        self
    }
    /// The A/B switch, showing B when `second`.
    pub fn compare(mut self, second: bool) -> Self {
        self.compare = Some(second);
        self
    }
    /// Undo and redo, each dead while there is nothing to do.
    pub fn history(mut self, undo: bool, redo: bool) -> Self {
        self.history = Some(History { undo, redo });
        self
    }
    /// A power button over the plugin's bypass, a `bool` or a bound param.
    pub fn bypass(mut self, bypassed: &'a mut dyn Switch) -> Self {
        self.bypass = Some(bypassed);
        self.bypass_value = None;
        self
    }
    /// A [`Value`]-bound bypass toggle rendering [`AudioGlyph::Power`] (lit when active, dim when
    /// bypassed), using `bypassed.hit_id()` for right-click parameter menus and automatically
    /// reporting `"Bypass"` (`"Active"` / `"Bypassed"`) to [`morf_kit_controls::info_strip`].
    pub fn bypass_value(mut self, bypassed: &'a mut dyn Value) -> Self {
        self.bypass_value = Some(bypassed);
        self.bypass = None;
        self
    }
    /// Adds a `?` help button (`S2Icon::Help`, id `"{id}::help"`) emitting [`ShellAction::Help`].
    pub fn help(mut self) -> Self {
        self.help = true;
        self
    }
    pub fn settings(mut self) -> Self {
        self.settings = true;
        self
    }
    /// Anything of the plugin's own at the far end: a meter, a CPU readout, a licence pill.
    pub fn trailing(mut self, el: El) -> Self {
        self.trailing.push(el);
        self
    }

    pub fn show(self, ui: &mut Ui, t: &Tokens) -> ShellBarOutput {
        let id = self.id;
        let mut action = None;
        let gap = t.rhythm().pair;

        let brand = self
            .brand
            .unwrap_or_else(|| crate::matari::wordmark(t, &self.title));
        let brand = button(ui, t, id.join("brand"), self.title)
            .content(brand)
            .variant(Variant::Ghost)
            .inline();
        if brand.clicked() {
            action = Some(ShellAction::Brand);
        }
        let mut start_els = Vec::with_capacity(1 + self.start_items.len());
        start_els.push(brand.el());
        start_els.extend(self.start_items);

        let middle_els = if let Some(custom) = self.middle {
            vec![custom]
        } else if let Some(preset) = self.preset {
            let mut step = |ui: &mut Ui, part, mark, name, does| {
                let (el, hit) = mark_button(ui, t, id.join(part), mark, name, true);
                if hit {
                    action = Some(does);
                }
                el
            };
            let prev = ShellAction::PrevPreset;
            let next = ShellAction::NextPreset;
            let prev = step(ui, "prev", Symbol::Left, "Previous preset", prev);
            let next = step(ui, "next", Symbol::Right, "Next preset", next);
            let name = button(ui, t, id.join("presets"), "Presets").variant(Variant::Soft);
            if name.clicked() {
                action = Some(ShellAction::Presets);
            }
            let ink = name.ink();
            let label = ink_text(t, &preset.name, Type::Label, Face::Body, ink)
                .lines(1)
                .min_w(0.0)
                .shrink(1.0);
            let mut face = vec![label];
            if preset.dirty {
                face.push(morf_kit::dot(t, Tone::Accent).fixed());
            }
            face.push(symbol(t, Symbol::Down, ink).fixed());
            let face = row(face).gap(gap).align(Align::Center).min_w(0.0);
            let preset_btn = name
                .content(face)
                .el()
                .min_w(0.0)
                .shrink(1.0)
                .clip()
                .tip(preset.name);
            vec![prev.fixed(), preset_btn, next.fixed()]
        } else {
            Vec::new()
        };

        let mut end = Vec::with_capacity(7 + self.trailing.len());
        if let Some(live) = self.compare {
            let mut slot = live;
            let ab = choice(id.join("ab"), &mut slot)
                .options([(false, "A"), (true, "B")])
                .show(ui, t);
            if ab.changed {
                action = Some(ShellAction::Compare);
            }
            end.push(ab.el);
        }
        if let Some(can) = self.history {
            let mut history = Vec::with_capacity(2);
            for (part, mark, name, on, does) in [
                ("undo", Symbol::Undo, "Undo", can.undo, ShellAction::Undo),
                ("redo", Symbol::Redo, "Redo", can.redo, ShellAction::Redo),
            ] {
                let (el, hit) = mark_button(ui, t, id.join(part), mark, name, on);
                if hit {
                    action = Some(does);
                }
                history.push(el);
            }
            end.push(row(history).gap(gap).align(Align::Center));
        }
        if !self.trailing.is_empty() {
            end.push(row(self.trailing).gap(gap).align(Align::Center));
        }
        let mut utilities = Vec::new();
        if let Some(bypassed) = self.bypass {
            let mut on = Inverted(bypassed);
            utilities.push(power_button(ui, t, id.join("power"), "Power", &mut on).0);
        } else if let Some(mut bypassed) = self.bypass_value {
            let pid = bypassed.hit_id();
            let is_bypassed = flip(ui, &mut bypassed);
            let active = !is_bypassed;
            let desc = bypassed.description();
            let btn = button(ui, t, pid, if active { "Bypass" } else { "Turn on" })
                .variant(Variant::Soft)
                .tone(Tone::Ink)
                .role("switch")
                .picture(t.size.control, |t, _| {
                    audio_glyph(t, AudioGlyph::Power, active)
                });
            report_hover_str(
                ui,
                pid,
                "Bypass",
                desc.as_ref(),
                ParamHintFlags::MENU,
                |buf| buf.push_str(if active { "Active" } else { "Bypassed" }),
                None,
            );
            utilities.push(btn.el());
        }
        if self.help {
            let help_id = id.join("help");
            let help_btn = button(ui, t, help_id, "Help")
                .variant(Variant::Soft)
                .tone(Tone::Ink)
                .picture(t.size.control, |t, ink| {
                    s2_glyph(t, S2Icon::Help, ink, t.size.icon)
                });
            if help_btn.clicked() {
                action = Some(ShellAction::Help);
            }
            utilities.push(help_btn.el().tip("Help (?)"));
        }
        if self.settings {
            let part = id.join("settings");
            let settings_btn = button(ui, t, part, "Settings")
                .variant(Variant::Soft)
                .tone(Tone::Ink)
                .picture(t.size.control, |t, ink| {
                    s2_glyph(t, S2Icon::Settings, ink, t.size.icon)
                });
            if settings_btn.clicked() {
                action = Some(ShellAction::Settings);
            }
            utilities.push(settings_btn.el().tip("Settings"));
        }
        if !utilities.is_empty() {
            end.push(row(utilities).gap(gap).align(Align::Center));
        }
        if action.is_some() {
            // The app answers after this bar was built, so it shows its answer on the next frame.
            ui.request_frame();
        }

        let start = row(start_els)
            .gap(t.space.m)
            .align(Align::Center)
            .fixed()
            .id("bar::start");
        let middle = row(middle_els)
            .gap(gap)
            .align(Align::Center)
            .min_w(0.0)
            .id("bar::middle");
        let end = row(end)
            .gap(t.space.m)
            .align(Align::Center)
            .fixed()
            .id("bar::end");

        let el = if let (Some(sr), Some(er)) = (ui.rect("bar::start"), ui.rect("bar::end")) {
            let r = t.rhythm();
            let pad_x = r.group;
            let min_gap = t.space.xs;
            let left_pad = (er.w - sr.w).max(0.0);
            let right_pad = (sr.w - er.w).max(0.0);
            let left_gap = block(0.0, 0.0)
                .basis(min_gap + left_pad)
                .grow(1.0)
                .shrink(10_000.0)
                .min_w(min_gap);
            let right_gap = block(0.0, 0.0)
                .basis(min_gap + right_pad)
                .grow(1.0)
                .shrink(10_000.0)
                .min_w(min_gap);
            let body = row([start, left_gap, middle, right_gap, end]).align(Align::Center);
            Skin::new(Role::Group)
                .apply(t, body.pad((pad_x, r.pair)))
                .id(id)
        } else {
            // Request one follow-up frame so 0-Hz hosts settle immediately onto measured slack
            // centering once start/end zone rects exist.
            ui.request_frame();
            container::bar_centered(t, start, middle, end).id(id)
        };
        ShellBarOutput { el, action }
    }
}

/// A quiet button holding `mark`, and whether it was pressed. A disabled one is faint and deaf.
fn mark_button(
    ui: &mut Ui,
    t: &Tokens,
    id: Id,
    mark: Symbol,
    name: &str,
    enabled: bool,
) -> (El, bool) {
    let b = button(ui, t, id, name)
        .variant(Variant::Ghost)
        .tone(Tone::Ink);
    let ink = if enabled {
        b.ink()
    } else {
        t.tone(Tone::Dim).with_alpha(0.4)
    };
    let hit = enabled && b.clicked();
    let el = b.content(symbol(t, mark, ink)).inline().el();
    let el = el.min_h(t.size.line).pad((t.space.xxs, 0.0)).tip(name);
    (el, hit)
}

/// Builds the whole editor frame; see [`plugin_shell`].
#[derive(Debug)]
#[must_use]
pub struct PluginShell<'a> {
    dock: Dock<'a>,
    id: Id,
    top: Option<El>,
    footer: Option<El>,
    overlay: Option<El>,
    seams: bool,
}

/// `stage` under a bar, between docked panels, above an optional footer, below at most one
/// overlay. It fills the window and paints its background. The example is at [`shell_bar`].
///
/// The dock is `"{id}::dock"`; its panels are named as in [`dock`]. Calling [`PluginShell::seams`]
/// squares the full-bleed top bar and adds quiet structural hairlines (`"{id}::top-seam"` and
/// fixed panel `"::seam"` boundaries). Calling [`PluginShell::footer`] docks a bottom strip below
/// the stage separated by a quiet structural hairline (`"{id}::footer-seam"`).
pub fn plugin_shell<'a>(id: impl Into<Id>, stage: El) -> PluginShell<'a> {
    let id = id.into();
    PluginShell {
        dock: dock(id.join("dock"), stage),
        id,
        top: None,
        footer: None,
        overlay: None,
        seams: false,
    }
}

impl<'a> PluginShell<'a> {
    pub fn top(mut self, bar: El) -> Self {
        self.top = Some(bar);
        self
    }
    /// The rail or browser.
    pub fn left(mut self, panel: DockPanel<'a>) -> Self {
        self.dock = self.dock.left(panel);
        self
    }
    /// The inspector.
    pub fn right(mut self, panel: DockPanel<'a>) -> Self {
        self.dock = self.dock.right(panel);
        self
    }
    /// The drawer, across the whole width.
    pub fn drawer(mut self, panel: DockPanel<'a>) -> Self {
        self.dock = self.dock.bottom(panel);
        self
    }
    /// Docks `el` along the bottom of the stage (for example [`morf_kit_controls::info_strip`]),
    /// separated from the workspace above by a quiet flush hairline (`"{id}::footer-seam"`).
    pub fn footer(mut self, el: El) -> Self {
        self.footer = Some(el);
        self
    }
    /// What covers everything else: the output of [`crate::PluginShellOverlay::render_with`].
    pub fn overlay(mut self, overlay: Option<El>) -> Self {
        self.overlay = overlay;
        self
    }
    /// Keeps the full-bleed top bar square and separates fixed workspace regions with quiet
    /// neutral hairlines (`"{id}::top-seam"` and fixed dock `"::seam"` dividers).
    pub const fn seams(mut self) -> Self {
        self.seams = true;
        self
    }

    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        let dock = if self.seams {
            self.dock.seams()
        } else {
            self.dock
        }
        .el(ui, t)
        .grow(1.0)
        .basis(0.0)
        .min_h(0.0);
        let mut parts = Vec::with_capacity(5);
        if let Some(top) = self.top {
            if self.seams {
                parts.push(top.radius(0.0));
                parts.push(
                    morf_kit::rule(t)
                        .fixed()
                        .pass_through()
                        .id(self.id.join("top-seam")),
                );
            } else {
                parts.push(top);
            }
        }
        parts.push(dock);
        if let Some(footer) = self.footer {
            parts.push(
                morf_kit::rule(t)
                    .fixed()
                    .pass_through()
                    .id(self.id.join("footer-seam")),
            );
            parts.push(footer.fixed());
        }
        let body = col(parts).align(Align::Stretch).w(Len::Fill).h(Len::Fill);
        let layers = std::iter::once(body.full()).chain(self.overlay);
        stack(layers)
            .fill(t.tone(Tone::Canvas))
            .full()
            .id(self.id.join("frame"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::dsl::CanvasContent;
    use morf::prelude::{ElKind, Input};
    use morf_kit::testing::Bench;

    fn find_by_id(el: &El, id: Id) -> Option<&El> {
        if el.id == Some(id) {
            return Some(el);
        }
        el.children.iter().find_map(|c| find_by_id(c, id))
    }

    fn canvas_key(el: &El) -> Option<u64> {
        if let ElKind::Canvas(CanvasContent::Keyed(key, _)) = el.kind {
            return Some(key);
        }
        el.children.iter().find_map(canvas_key)
    }

    #[test]
    fn shell_bar_settings_uses_cog_glyph_not_sliders() {
        let t = Tokens::default();
        let mut bench = Bench::new((640.0, 48.0));
        let mut got = None;
        let mut expected_cog = None;
        let mut sliders = None;
        bench.frame(Input::default(), &mut |ui| {
            let out = shell_bar("bar", "TEST").settings().show(ui, &t);
            got = find_by_id(&out.el, Id::of("bar").join("settings")).and_then(canvas_key);
            let cog_btn = button(ui, &t, "ref_cog", "Settings")
                .variant(Variant::Soft)
                .tone(Tone::Ink)
                .picture(t.size.control, |t, ink| {
                    s2_glyph(t, S2Icon::Settings, ink, t.size.icon)
                })
                .el();
            let sliders_btn = button(ui, &t, "ref_sliders", "Settings")
                .variant(Variant::Soft)
                .tone(Tone::Ink)
                .picture(t.size.control, |t, ink| symbol(t, Symbol::Sliders, ink))
                .el();
            expected_cog = canvas_key(&cog_btn);
            sliders = canvas_key(&sliders_btn);
            out.el
        });
        assert!(
            got.is_some(),
            "settings button must render a keyed canvas glyph"
        );
        assert_eq!(
            got, expected_cog,
            "shell_bar().settings() must render S2Icon::Settings plain cog (U+E000)"
        );
        assert_ne!(
            got, sliders,
            "shell_bar().settings() must not render Symbol::Sliders"
        );
    }
}
