//! The frame every plugin editor stands in: a top bar, a stage, docked panels and one overlay.

use morf::Ui;
use morf::prelude::{Align, El, Id, Len, col, row, stack};
use morf_kit::{
    Face, Inverted, Switch, Symbol, Tokens, Tone, Type, container, ink_text, power_button, symbol,
};
use morf_kit_controls::{Variant, button, choice};
use morf_kit_overlay::{Dock, DockPanel, dock};

/// Which of two compared states is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AbSlot {
    #[default]
    A,
    B,
}

/// What was pressed in a [`ShellBar`]. A bypass needs no action: its switch has already moved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellAction {
    /// The title: usually the About card.
    Brand,
    /// The preset name: opens the browser.
    Presets,
    PrevPreset,
    NextPreset,
    /// Make this slot the live one.
    Compare(AbSlot),
    Undo,
    Redo,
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
    preset: Option<Preset>,
    compare: Option<AbSlot>,
    history: Option<History>,
    bypass: Option<&'a mut dyn Switch>,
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
/// use morf_kit_shell::{AbSlot, DockPanel, ShellAction, plugin_shell, shell_bar};
/// # struct App { preset: String, dirty: bool, slot: AbSlot, bypassed: bool, width: f32, open: bool }
/// # impl App { fn undo(&mut self) {} fn redo(&mut self) {} }
/// # fn view(ui: &mut Ui, t: &Tokens, app: &mut App, stage: El, inspector: El, modal: Option<El>) -> El {
/// let bar = shell_bar("shell", "Filter")
///     .preset(app.preset.as_str(), app.dirty)
///     .compare(app.slot)
///     .history(true, false)
///     .bypass(&mut app.bypassed)
///     .settings()
///     .show(ui, t);
/// match bar.action {
///     Some(ShellAction::Compare(slot)) => app.slot = slot,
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
/// `"::redo"`, `"::power"` and `"::settings"`.
pub fn shell_bar<'a>(id: impl Into<Id>, title: impl Into<String>) -> ShellBar<'a> {
    ShellBar {
        id: id.into(),
        title: title.into(),
        brand: None,
        preset: None,
        compare: None,
        history: None,
        bypass: None,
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
    /// The loaded preset between previous and next, with a dot while it is `dirty`.
    pub fn preset(mut self, name: impl Into<String>, dirty: bool) -> Self {
        self.preset = Some(Preset {
            name: name.into(),
            dirty,
        });
        self
    }
    /// The A/B switch, showing `live`.
    pub fn compare(mut self, live: AbSlot) -> Self {
        self.compare = Some(live);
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

        let brand = self.brand.unwrap_or_else(|| {
            ink_text(t, &self.title, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1)
        });
        let brand = button(ui, t, id.join("brand"), self.title)
            .content(brand)
            .variant(Variant::Ghost)
            .inline();
        if brand.clicked() {
            action = Some(ShellAction::Brand);
        }

        let mut middle = Vec::with_capacity(3);
        if let Some(preset) = self.preset {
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
            let label = ink_text(t, preset.name, Type::Label, Face::Body, ink).lines(1);
            let mut face = vec![label.min_w(0.0)];
            if preset.dirty {
                face.push(morf_kit::dot(t, Tone::Accent));
            }
            face.push(symbol(t, Symbol::Down, ink));
            let face = row(face).gap(gap).align(Align::Center);
            middle.extend([prev, name.content(face).el(), next]);
        }

        let mut end = Vec::with_capacity(6 + self.trailing.len());
        if let Some(live) = self.compare {
            let mut slot = live;
            let ab = choice(id.join("ab"), &mut slot)
                .options([(AbSlot::A, "A"), (AbSlot::B, "B")])
                .show(ui, t);
            if ab.changed {
                action = Some(ShellAction::Compare(slot));
            }
            end.push(ab.el);
        }
        if let Some(can) = self.history {
            for (part, mark, name, on, does) in [
                ("undo", Symbol::Undo, "Undo", can.undo, ShellAction::Undo),
                ("redo", Symbol::Redo, "Redo", can.redo, ShellAction::Redo),
            ] {
                let (el, hit) = mark_button(ui, t, id.join(part), mark, name, on);
                if hit {
                    action = Some(does);
                }
                end.push(el);
            }
        }
        end.extend(self.trailing);
        if let Some(bypassed) = self.bypass {
            let mut on = Inverted(bypassed);
            end.push(power_button(ui, t, id.join("power"), "Power", &mut on).0);
        }
        if self.settings {
            let part = id.join("settings");
            let (el, hit) = mark_button(ui, t, part, Symbol::Sliders, "Settings", true);
            if hit {
                action = Some(ShellAction::Settings);
            }
            end.push(el);
        }
        if action.is_some() {
            // The app answers after this bar was built, so it shows its answer on the next frame.
            ui.request_frame();
        }

        let zone = |els: Vec<El>| row(els).gap(gap).align(Align::Center);
        let el = container::bar_centered(t, brand.el(), zone(middle), zone(end)).id(id);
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
    overlay: Option<El>,
    seams: bool,
}

/// `stage` under a bar, between docked panels, below at most one overlay. It fills the window and
/// paints its background. The example is at [`shell_bar`].
///
/// The dock is `"{id}::dock"`; its panels are named as in [`dock`]. Calling [`PluginShell::seams`]
/// squares the full-bleed top bar and adds quiet structural hairlines (`"{id}::top-seam"` and
/// fixed panel `"::seam"` boundaries).
pub fn plugin_shell<'a>(id: impl Into<Id>, stage: El) -> PluginShell<'a> {
    let id = id.into();
    PluginShell {
        dock: dock(id.join("dock"), stage),
        id,
        top: None,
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
        let mut parts = Vec::with_capacity(3);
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
        let body = col(parts).align(Align::Stretch).w(Len::Fill).h(Len::Fill);
        let layers = std::iter::once(body.full()).chain(self.overlay);
        stack(layers)
            .fill(t.tone(Tone::Canvas))
            .full()
            .id(self.id.join("frame"))
    }
}
