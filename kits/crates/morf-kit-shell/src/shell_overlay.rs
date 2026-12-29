//! Unified active-modal overlay coordinator (`PluginShellOverlay`) and Spectrum-styled modal
//! card framing with dimmed backdrop scrim, fixed-capacity [`LayerHost`] coordination,
//! non-cascading Escape/backdrop dismissal, focus restoration, and hoisted floating popup rendering.

use morf::dsl::Elevation;
use morf::prelude::{A11y, Align, El, Len, block, col, row, stack};
use morf::{Edit, Ui};
use morf_kit::{Face, Tokens, Tone, Type, ink_text, rule};

use crate::escape_pressed;
use crate::layer::{LayerEvent, LayerHost, LayerId, LayerKind, SHELL_MODAL_ANCHOR};

/// Ancestry root ID of the full-viewport overlay stack hosting scrim, modal stage, and any
/// hoisted floating popups so keyboard focus remains trapped inside the entire overlay.
const OVERLAY_ROOT_ID: &str = "shell.overlay.root";

/// Hit-test ID of the full-viewport dimmed backdrop scrim rendered behind active modals.
pub const OVERLAY_SCRIM_ID: &str = "shell.overlay.scrim";

/// Fallback hit-test ID applied to modal content without an explicit ID so card clicks do not
/// fall through to the backdrop scrim.
pub const OVERLAY_CARD_ID: &str = "shell.overlay.card";

/// Which shell overlay modal (if any) is currently open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellModal {
    #[default]
    None,
    Settings,
    About,
    Diagnostics,
    License,
}

impl ShellModal {
    /// Returns `true` when any modal is active.
    #[must_use]
    pub const fn is_open(self) -> bool {
        !matches!(self, Self::None)
    }

    const fn layer_id(self) -> Option<LayerId> {
        match self {
            Self::None => None,
            Self::Settings => Some(10),
            Self::About => Some(20),
            Self::Diagnostics => Some(30),
            Self::License => Some(40),
        }
    }
}

/// Single-slot modal state coordinating mutually exclusive shell surfaces so opening one modal
/// automatically closes any other.
///
/// New editors using standard About / Settings / Diagnostics surfaces should prefer
/// [`crate::Shell`] or `ShellWindows` (with feature `moose`), which own modal state,
/// common settings, and native window hosting automatically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ShellOverlayState {
    pub active: ShellModal,
}

impl ShellOverlayState {
    /// Creates an idle overlay state with [`ShellModal::None`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: ShellModal::None,
        }
    }

    /// Returns `true` when any modal is currently open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.active.is_open()
    }

    /// Opens `modal`, automatically closing any other active modal.
    pub fn open(&mut self, modal: ShellModal) {
        self.active = modal;
    }

    /// Toggles `modal`: closes it if already active, otherwise opens it (closing any other).
    pub fn toggle(&mut self, modal: ShellModal) {
        if self.active == modal {
            self.active = ShellModal::None;
        } else {
            self.active = modal;
        }
    }

    /// Closes the active modal.
    pub fn close(&mut self) {
        self.active = ShellModal::None;
    }
}

/// Frames a modal card with clean surface separation: elevated `Tone::Overlay` card (with a
/// 1px `Tone::Hairline` outer edge only in edged / high-contrast mode), header row, hairline
/// divider, and flexible body (inner sections separate via typography and spacing rather than
/// nested 1px boxes).
#[must_use]
pub fn modal_card(
    t: &Tokens,
    id: &str,
    title: &str,
    close_btn: Option<El>,
    body: El,
    max_w: f32,
    max_h: f32,
) -> El {
    let heading = modal_title(t, title);
    headed_card(t, id, title, heading, close_btn, body, max_w, max_h)
}

/// The title of a [`modal_card`].
pub(crate) fn modal_title(t: &Tokens, title: &str) -> El {
    ink_text(t, title, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1)
}

/// [`modal_card`] with more than its title in the header row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn headed_card(
    t: &Tokens,
    id: &str,
    title: &str,
    heading: El,
    close_btn: Option<El>,
    body: El,
    max_w: f32,
    max_h: f32,
) -> El {
    let mut header_items = vec![heading.min_w(0.0).grow(1.0)];
    if let Some(btn) = close_btn {
        header_items.push(btn.fixed());
    }
    let header = row(header_items)
        .gap(t.space.s)
        .align(Align::Center)
        .shrink(0.0);
    let mut card = col([header, rule(t).shrink(0.0), body])
        .gap(t.space.s)
        .pad(t.space.m)
        .align(Align::Stretch)
        .w(Len::Pct(100.0))
        .h(Len::Pct(100.0))
        .max_w(max_w)
        .max_h(max_h)
        .min_w(0.0)
        .min_h(0.0)
        .radius(t.chrome.panel.radius)
        .fill(t.tone(Tone::Overlay))
        .elevation(Elevation::Floating)
        .a11y(A11y::new(title, "dialog"))
        .id(id);
    if t.edged() {
        card = card.stroke(t.tone(Tone::Hairline), t.stroke.hairline);
    }
    card
}

fn with_layer_host<R>(ui: &mut Ui, f: impl FnOnce(&mut LayerHost, &mut Ui) -> R) -> R {
    let mut host = std::mem::take(ui.local::<LayerHost>(OVERLAY_SCRIM_ID));
    let out = f(&mut host, ui);
    *ui.local::<LayerHost>(OVERLAY_SCRIM_ID) = host;
    out
}

/// Renders the active modal `content` centered over a dimmed backdrop scrim, with any hoisted
/// `floating` popup (such as an open dropdown from [`crate::settings_panel`]) layered above the
/// modal card so popups never clip.
///
/// Coordinated by [`LayerHost`]:
/// - When `active == ShellModal::None`, closes any tracked layers, restores opener focus, and
///   returns `(None, false)`.
/// - When `dismissible == true`, Escape or a backdrop scrim click pops ONLY the top layer (popup
///   first, never cascading to the modal on the same frame). Dismissing the modal restores focus
///   to its opener and returns `(None, true)`.
/// - When `dismissible == false`, Escape and backdrop clicks are ignored while the scrim still
///   absorbs pointer hits behind the blocking modal.
pub fn shell_overlay_frame(
    ui: &mut Ui,
    t: &Tokens,
    active: ShellModal,
    dismissible: bool,
    content: El,
    floating: Option<El>,
) -> (Option<El>, bool) {
    morf_kit::behavior::prune_orphans(ui);
    let Some(modal_id) = active.layer_id() else {
        with_layer_host(ui, LayerHost::close_all);
        return (None, false);
    };

    let scrim_pressed = ui.edit(OVERLAY_SCRIM_ID) == Some(Edit::Begin);
    let scrim_active = ui.active(OVERLAY_SCRIM_ID);
    let scrim_clicked = ui.clicked(OVERLAY_SCRIM_ID);
    let esc_pressed = escape_pressed(ui);
    let esc_consumed = morf_kit::behavior::escape_consumed(ui);

    let dismissed = with_layer_host(ui, |host, ui| {
        let mut opener_focus = None;
        let prev_modal = host.active_modal();
        if prev_modal != Some(modal_id) {
            let captured = host.capture_focus(ui);
            // Switching directly between modals keeps the original opener focus if one existed.
            if prev_modal.is_some()
                && let Some(prev) = host.stack().as_slice().first().copied()
                && prev.kind == LayerKind::Modal
            {
                opener_focus = Some(prev.opener_focus);
            }
            host.clear_stack();
            let _ = host.apply(LayerEvent::Open {
                id: modal_id,
                anchor: SHELL_MODAL_ANCHOR,
                kind: LayerKind::Modal,
                opener_focus: opener_focus.unwrap_or(captured),
                dismissible,
            });
        } else if let Some(prev) = host.stack().as_slice().first().copied()
            && prev.kind == LayerKind::Modal
            && prev.dismissible != dismissible
        {
            let _ = host.apply(LayerEvent::Open {
                id: modal_id,
                anchor: SHELL_MODAL_ANCHOR,
                kind: LayerKind::Modal,
                opener_focus: prev.opener_focus,
                dismissible,
            });
        }

        let had_floating = host.had_popup();
        let suppress_click = host.scrim_suppressed(scrim_pressed, scrim_active);

        let mut closed = false;
        let mut restore_focus = None;
        if esc_pressed && !esc_consumed {
            let eff = host.apply(LayerEvent::Escape);
            if eff.closed_id.is_some() {
                morf_kit::behavior::consume_escape(ui);
            }
            if eff.closed_id == Some(modal_id) {
                closed = true;
                restore_focus = eff.restore_focus;
            }
        } else if scrim_clicked && !suppress_click {
            let eff = host.apply(LayerEvent::OutsidePress { target: 0 });
            if eff.closed_id == Some(modal_id) {
                closed = true;
                restore_focus = eff.restore_focus;
            }
        }

        if closed {
            host.restore_focus(ui, restore_focus);
            return true;
        }

        // If Escape or scrim click dismissed a popup on this frame, keep it closed regardless
        // of whether the caller cleared its flag yet; otherwise sync with `floating.is_some()`.
        let popup_should_be_open = if had_floating && (esc_pressed || scrim_clicked) {
            false
        } else {
            floating.is_some()
        };
        host.sync_popup(ui, popup_should_be_open);
        false
    });

    if dismissed {
        return (None, true);
    }

    let scrim = block(Len::Fill, Len::Fill)
        .fill(t.tone(Tone::Well).with_alpha(0.72))
        .id(OVERLAY_SCRIM_ID);

    let card = if content.id.is_some() {
        content
    } else {
        content.id(OVERLAY_CARD_ID)
    };
    let stage = col([card]).center().pad(t.space.l).full();

    let mut layers = Vec::with_capacity(2 + usize::from(floating.is_some()));
    layers.push(scrim);
    layers.push(stage);
    if let Some(pop) = floating {
        layers.push(pop);
    }

    ui.trap_focus(OVERLAY_ROOT_ID);
    (
        Some(stack(layers).full().id(OVERLAY_ROOT_ID).pass_through()),
        false,
    )
}

/// High-level coordinator pairing [`ShellOverlayState`] with [`shell_overlay_frame`].
///
/// New editors hosting standard About / Settings / Diagnostics modals should prefer
/// [`crate::Shell`] or `ShellWindows` (with feature `moose`), keeping
/// `PluginShellOverlay` for custom modal stacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PluginShellOverlay {
    pub state: ShellOverlayState,
}

impl PluginShellOverlay {
    /// Creates a new coordinator with no active modal.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: ShellOverlayState::new(),
        }
    }

    /// Currently active [`ShellModal`].
    #[must_use]
    pub const fn active(&self) -> ShellModal {
        self.state.active
    }

    /// Returns `true` when any modal is active.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.state.is_open()
    }

    /// Opens `modal`, automatically closing any other active modal.
    pub fn open(&mut self, modal: ShellModal) {
        self.state.open(modal);
    }

    /// Toggles `modal`, closing any other active modal when opening.
    pub fn toggle(&mut self, modal: ShellModal) {
        self.state.toggle(modal);
    }

    /// Closes the active modal.
    pub fn close(&mut self) {
        self.state.close();
    }

    /// Frames pre-built modal `content` and optional hoisted `floating` popup for the current
    /// `self.state.active`, closing `self.state` automatically on dismissal.
    pub fn frame(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        dismissible: bool,
        content: El,
        floating: Option<El>,
    ) -> Option<El> {
        let (el, dismissed) =
            shell_overlay_frame(ui, t, self.state.active, dismissible, content, floating);
        if dismissed {
            self.state.close();
        }
        el
    }

    /// Lazily builds only the active modal via `build(ui, modal) -> (content, floating, keep_open)`
    /// and frames it over the scrim, automatically closing `self.state` when the modal reports
    /// `!keep_open` or the overlay is dismissed.
    pub fn render_with(
        &mut self,
        ui: &mut Ui,
        t: &Tokens,
        dismissible: bool,
        build: impl FnOnce(&mut Ui, ShellModal) -> (El, Option<El>, bool),
    ) -> Option<El> {
        morf_kit::behavior::prune_orphans(ui);
        if !self.state.is_open() {
            with_layer_host(ui, LayerHost::close_all);
            return None;
        }
        let (content, floating, keep_open) = build(ui, self.state.active);
        if !keep_open {
            self.state.close();
            with_layer_host(ui, LayerHost::close_all);
            return None;
        }
        self.frame(ui, t, dismissible, content, floating)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Button, Input, Key, KeyPress, Mods, PointerInput, Size, Vec2};

    fn tab_input(shift: bool) -> Input {
        Input {
            keys: vec![KeyPress {
                key: Key::Tab,
                mods: Mods {
                    shift,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        }
    }

    fn esc_input() -> Input {
        Input {
            keys: vec![KeyPress {
                key: Key::Escape,
                mods: Mods::default(),
            }],
            ..Input::default()
        }
    }

    fn enter_input() -> Input {
        Input {
            keys: vec![KeyPress {
                key: Key::Enter,
                mods: Mods::default(),
            }],
            ..Input::default()
        }
    }

    fn ctrl(id: &str) -> El {
        block(80.0, 24.0).control(A11y::new(id, "button")).id(id)
    }

    #[test]
    fn shell_overlay_traps_tab_and_shift_tab_and_reaches_hoisted_floating_popup() {
        let t = Tokens::studio();
        let mut ui = Ui::default();
        let vp = Size::new(480.0, 320.0);
        let mut overlay = PluginShellOverlay::new();

        let step =
            |ui: &mut Ui, overlay: &mut PluginShellOverlay, input: Input, popup_open: bool| {
                ui.begin_frame(input, vp, 0.016);
                let base = col([ctrl("bg.first"), ctrl("bg.opener"), ctrl("bg.last")]).full();
                let modal_el = overlay.render_with(ui, &t, true, |_ui, _modal| {
                    let card = modal_card(
                        &t,
                        "modal.card",
                        "Settings",
                        Some(ctrl("modal.close")),
                        col([ctrl("modal.action")]),
                        320.0,
                        220.0,
                    );
                    let floating = popup_open.then(|| {
                        col([ctrl("popup.opt1"), ctrl("popup.opt2")])
                            .id("popup.menu")
                            .overlay()
                    });
                    (card, floating, true)
                });
                let mut layers = vec![base];
                if let Some(m) = modal_el {
                    layers.push(m);
                }
                let _ = ui.end_frame(stack(layers).full());
            };

        // Initial closed state with focus on opener.
        step(&mut ui, &mut overlay, Input::default(), false);
        ui.focus("bg.opener");
        step(&mut ui, &mut overlay, Input::default(), false);
        assert_eq!(ui.focus_key(), Some("bg.opener"));

        // Open modal -> overlay root traps focus and immediately moves focus inside the modal.
        overlay.open(ShellModal::Settings);
        step(&mut ui, &mut overlay, Input::default(), false);
        assert_eq!(ui.focus_key(), Some("modal.close"));
        assert!(ui.focus_visible("modal.close"));

        // Tab & Shift+Tab cycle strictly within the modal controls and never escape to bg.*.
        for (shift, want) in [
            (false, "modal.action"),
            (false, "modal.close"),
            (true, "modal.action"),
            (true, "modal.close"),
        ] {
            step(&mut ui, &mut overlay, tab_input(shift), false);
            assert_eq!(
                ui.focus_key(),
                Some(want),
                "modal focus trap must stay inside modal controls"
            );
            assert!(ui.focus_visible(want));
        }

        // Hoisted floating popup controls inside shell_overlay_frame remain reachable by Tab /
        // Shift+Tab while still trapping focus away from underlying background controls.
        step(&mut ui, &mut overlay, Input::default(), true);
        for (shift, want) in [
            (false, "modal.action"),
            (false, "popup.opt1"),
            (false, "popup.opt2"),
            (false, "modal.close"),
            (true, "popup.opt2"),
        ] {
            step(&mut ui, &mut overlay, tab_input(shift), true);
            assert_eq!(
                ui.focus_key(),
                Some(want),
                "overlay-root focus trap must include hoisted floating popup controls"
            );
        }
    }

    #[test]
    fn shell_overlay_dismiss_via_esc_and_scrim_restores_opener_focus_and_releases_trap() {
        let t = Tokens::studio();
        let mut ui = Ui::default();
        let vp = Size::new(480.0, 320.0);
        let mut overlay = PluginShellOverlay::new();

        let step = |ui: &mut Ui, overlay: &mut PluginShellOverlay, input: Input| {
            ui.begin_frame(input, vp, 0.016);
            let base = col([ctrl("bg.first"), ctrl("bg.opener"), ctrl("bg.last")]).full();
            let modal_el = overlay.render_with(ui, &t, true, |_ui, _modal| {
                let card = modal_card(
                    &t,
                    "modal.card",
                    "About",
                    Some(ctrl("modal.close")),
                    col([ctrl("modal.link")]),
                    260.0,
                    160.0,
                );
                (card, None, true)
            });
            let mut layers = vec![base];
            if let Some(m) = modal_el {
                layers.push(m);
            }
            let _ = ui.end_frame(stack(layers).full());
        };

        // 1. Open from bg.opener, Tab into modal, dismiss with Escape -> restores bg.opener.
        step(&mut ui, &mut overlay, Input::default());
        ui.focus("bg.opener");
        step(&mut ui, &mut overlay, Input::default());
        overlay.open(ShellModal::About);
        step(&mut ui, &mut overlay, Input::default());
        assert_eq!(ui.focus_key(), Some("modal.close"));
        step(&mut ui, &mut overlay, tab_input(false));
        assert_eq!(ui.focus_key(), Some("modal.link"));

        step(&mut ui, &mut overlay, esc_input());
        assert!(!overlay.is_open(), "Escape must dismiss modal");
        assert!(
            ui.focused("bg.opener") && ui.focus_visible("bg.opener"),
            "Escape dismiss must restore opener focus, got {:?}",
            ui.focus_key()
        );

        // Next Tab traverses base controls normally again.
        step(&mut ui, &mut overlay, tab_input(false));
        assert_eq!(ui.focus_key(), Some("bg.last"));

        // 2. Re-open from bg.opener, Tab inside modal, dismiss via scrim click -> restores bg.opener.
        ui.focus("bg.opener");
        step(&mut ui, &mut overlay, Input::default());
        overlay.open(ShellModal::About);
        step(&mut ui, &mut overlay, Input::default());
        assert_eq!(ui.focus_key(), Some("modal.close"));
        step(&mut ui, &mut overlay, tab_input(false));
        assert_eq!(ui.focus_key(), Some("modal.link"));

        let scrim_pt = Vec2::new(6.0, 6.0);
        step(
            &mut ui,
            &mut overlay,
            Input::from(PointerInput {
                pos: Some(scrim_pt),
                down: morf::Buttons::PRIMARY,
                pressed: Some(Button::Primary),
                ..PointerInput::default()
            }),
        );
        step(
            &mut ui,
            &mut overlay,
            Input::from(PointerInput {
                pos: Some(scrim_pt),
                released: Some(Button::Primary),
                ..PointerInput::default()
            }),
        );
        assert!(!overlay.is_open(), "scrim click must dismiss modal");
        assert!(
            ui.focused("bg.opener") && ui.focus_visible("bg.opener"),
            "scrim dismiss must restore opener focus, got {:?}",
            ui.focus_key()
        );
    }

    #[test]
    fn empty_non_dismissible_modal_evicts_background_focus_so_tab_and_enter_cannot_leak() {
        let t = Tokens::studio();
        let mut ui = Ui::default();
        let vp = Size::new(480.0, 320.0);
        let mut overlay = PluginShellOverlay::new();
        let mut opener_activations = 0usize;

        let step = |ui: &mut Ui,
                    overlay: &mut PluginShellOverlay,
                    input: Input,
                    opener_activations: &mut usize| {
            ui.begin_frame(input, vp, 0.016);
            let bg_opener = morf_kit_controls::button(ui, &t, "bg.opener", "Open");
            if bg_opener.clicked() {
                *opener_activations += 1;
            }
            let base = col([ctrl("bg.a"), bg_opener.el()]).full();
            let modal_el = overlay.render_with(ui, &t, false, |_ui, _modal| {
                let card = modal_card(
                    &t,
                    "modal.busy",
                    "Working",
                    None,
                    block(100.0, 24.0),
                    240.0,
                    120.0,
                );
                (card, None, true)
            });
            let mut layers = vec![base];
            if let Some(m) = modal_el {
                layers.push(m);
            }
            let _ = ui.end_frame(stack(layers).full());
        };

        // Background opener is focused before the empty blocking modal opens.
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut opener_activations,
        );
        ui.focus("bg.opener");
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut opener_activations,
        );
        assert_eq!(ui.focus_key(), Some("bg.opener"));

        // Opening an empty blocking modal immediately evicts focus from bg.opener.
        overlay.open(ShellModal::Diagnostics);
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut opener_activations,
        );
        assert_eq!(ui.focus_key(), None);

        // Tab, Shift+Tab, and Enter must NOT re-focus or activate bg.opener behind the modal.
        step(
            &mut ui,
            &mut overlay,
            tab_input(false),
            &mut opener_activations,
        );
        assert_eq!(ui.focus_key(), None);
        step(
            &mut ui,
            &mut overlay,
            enter_input(),
            &mut opener_activations,
        );
        assert_eq!(opener_activations, 0);
        step(
            &mut ui,
            &mut overlay,
            tab_input(true),
            &mut opener_activations,
        );
        assert_eq!(ui.focus_key(), None);
    }

    #[test]
    fn modal_open_evicts_background_opener_and_entry_so_enter_and_typing_cannot_leak() {
        let t = Tokens::studio();
        let mut ui = Ui::default();
        let vp = Size::new(480.0, 320.0);
        let mut overlay = PluginShellOverlay::new();
        let mut bg_activations = 0usize;
        let mut modal_activations = 0usize;
        let mut bg_text = "keep".to_owned();

        let step = |ui: &mut Ui,
                    overlay: &mut PluginShellOverlay,
                    input: Input,
                    bg_activations: &mut usize,
                    modal_activations: &mut usize,
                    bg_text: &mut String| {
            ui.begin_frame(input, vp, 0.016);
            let bg_opener = morf_kit_controls::button(ui, &t, "bg.opener", "Open");
            if bg_opener.clicked() {
                *bg_activations += 1;
            }
            let bg_entry = morf_kit_entry::entry(
                ui,
                &t,
                "bg.entry",
                bg_text,
                &morf_kit_entry::EntryOpts::default(),
            );
            let base = col([bg_opener.el(), bg_entry.el]).full();
            let modal_el = overlay.render_with(ui, &t, true, |ui, _modal| {
                let ok = morf_kit_controls::button(ui, &t, "modal.ok", "OK");
                if ok.clicked() {
                    *modal_activations += 1;
                }
                let card = modal_card(&t, "modal.card", "Confirm", None, ok.el(), 260.0, 160.0);
                (card, None, true)
            });
            let mut layers = vec![base];
            if let Some(m) = modal_el {
                layers.push(m);
            }
            let _ = ui.end_frame(stack(layers).full());
        };

        // 1. Background opener focused -> open modal -> Enter must activate modal.ok, NEVER bg.opener.
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        ui.focus("bg.opener");
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        overlay.open(ShellModal::Settings);
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        assert_eq!(ui.focus_key(), Some("modal.ok"));
        step(
            &mut ui,
            &mut overlay,
            enter_input(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        assert_eq!(
            bg_activations, 0,
            "Enter must not activate background opener behind open modal"
        );
        assert_eq!(modal_activations, 1);

        // Escape restores bg.opener cleanly.
        step(
            &mut ui,
            &mut overlay,
            esc_input(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        assert!(!overlay.is_open());
        assert_eq!(ui.focus_key(), Some("bg.opener"));

        // 2. Background text field focused -> open modal -> typing "leak" must NOT reach bg.entry.
        ui.focus("bg.entry");
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        overlay.open(ShellModal::About);
        step(
            &mut ui,
            &mut overlay,
            Input::default(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        assert_eq!(ui.focus_key(), Some("modal.ok"));
        step(
            &mut ui,
            &mut overlay,
            Input {
                text: "leak".into(),
                ..Input::default()
            },
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        assert_eq!(
            bg_text, "keep",
            "typed text must not leak into background entry while modal is open"
        );

        // Escape restores focus to bg.entry.
        step(
            &mut ui,
            &mut overlay,
            esc_input(),
            &mut bg_activations,
            &mut modal_activations,
            &mut bg_text,
        );
        assert_eq!(ui.focus_key(), Some("bg.entry"));
    }

    /// Regression for `L5-05`: when a nested `DragValue` inside a shell modal consumes `Escape`
    /// to cancel the drag, `PluginShellOverlay` must not also dismiss the enclosing modal on the
    /// same frame.
    #[test]
    fn escape_consumed_by_nested_drag_does_not_dismiss_shell_modal() {
        use morf::prelude::{Button, KeyPress, PointerInput, Vec2};
        use morf_kit::behavior::{Cx, DragValue};

        let t = Tokens::studio();
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 240.0);
        let mut overlay = PluginShellOverlay::new();
        overlay.open(ShellModal::About);
        let mut val = 0.5_f64;

        let step = |ui: &mut Ui, overlay: &mut PluginShellOverlay, val: &mut f64, input: Input| {
            ui.begin_frame(input, vp, 1.0 / 60.0);
            let host = block(400.0, 240.0).id("bg");
            let modal_el = overlay.render_with(ui, &t, true, |ui, _modal| {
                let _ = Cx::new(ui).run("modal.drag", &DragValue::knob(), val);
                let card = modal_card(
                    &t,
                    "modal.card",
                    "Edit",
                    None,
                    block(80.0, 80.0).id("modal.drag"),
                    260.0,
                    160.0,
                );
                (card, None, true)
            });
            let mut layers = vec![host];
            if let Some(m) = modal_el {
                layers.push(m);
            }
            let _ = ui.end_frame(stack(layers).full());
        };

        step(&mut ui, &mut overlay, &mut val, Input::default());
        let r = ui.rect("modal.drag").expect("modal.drag rect");
        let c = Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let moved = Vec2::new(c.x, c.y - 30.0);

        step(
            &mut ui,
            &mut overlay,
            &mut val,
            Input {
                pointer: PointerInput {
                    pos: Some(c),
                    down: Button::Primary.into(),
                    pressed: Button::Primary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
        );
        step(
            &mut ui,
            &mut overlay,
            &mut val,
            Input {
                pointer: PointerInput {
                    pos: Some(moved),
                    down: Button::Primary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
        );
        assert!((val - 0.5).abs() > 0.05);

        // 1st Escape: cancels drag and restores val=0.5, keeping the shell modal open.
        step(
            &mut ui,
            &mut overlay,
            &mut val,
            Input {
                pointer: PointerInput {
                    pos: Some(moved),
                    down: Button::Primary.into(),
                    ..PointerInput::default()
                },
                keys: vec![KeyPress {
                    key: Key::Escape,
                    mods: Default::default(),
                }],
                ..Input::default()
            },
        );
        assert!(
            (val - 0.5).abs() < 1e-6,
            "drag must restore anchor on Escape"
        );
        assert!(
            overlay.is_open(),
            "Escape consumed by nested drag must not also close PluginShellOverlay"
        );

        // Release pointer, then 2nd Escape closes the shell modal.
        step(
            &mut ui,
            &mut overlay,
            &mut val,
            Input {
                pointer: PointerInput {
                    pos: Some(moved),
                    released: Button::Primary.into(),
                    ..PointerInput::default()
                },
                ..Input::default()
            },
        );
        step(&mut ui, &mut overlay, &mut val, esc_input());
        assert!(
            !overlay.is_open(),
            "second Escape must close PluginShellOverlay"
        );
    }

    /// Regression for `L5-05` (`&Ui` Escape channel): a nested read-only `&Ui` surface (such as
    /// `CurveSurface`) consuming Escape via `morf_kit::behavior::consume_escape(&*ui)` must keep
    /// an enclosing dismissible `PluginShellOverlay` open on that frame, and allow the next
    /// unconsumed Escape to dismiss the modal.
    #[test]
    fn escape_consumed_by_shared_ui_surface_keeps_shell_modal_open() {
        let t = Tokens::studio();
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 240.0);
        let mut overlay = PluginShellOverlay::new();
        overlay.open(ShellModal::About);
        let mut inner_drag_active = true;

        let step = |ui: &mut Ui,
                    overlay: &mut PluginShellOverlay,
                    inner_drag_active: &mut bool,
                    input: Input| {
            ui.begin_frame(input, vp, 1.0 / 60.0);
            let host = block(400.0, 240.0).id("bg");
            let modal_el = overlay.render_with(ui, &t, true, |ui, _modal| {
                // Simulates CurveSurface(&Ui) consuming Escape to cancel an active curve drag.
                let ui_ref: &Ui = ui;
                if *inner_drag_active && morf_kit::behavior::unconsumed_escape(ui_ref) {
                    *inner_drag_active = false;
                    morf_kit::behavior::consume_escape(ui_ref);
                }
                let card = modal_card(
                    &t,
                    "modal.card",
                    "Curve",
                    None,
                    block(120.0, 80.0).id("modal.curve"),
                    260.0,
                    160.0,
                );
                (card, None, true)
            });
            let mut layers = vec![host];
            if let Some(m) = modal_el {
                layers.push(m);
            }
            let _ = ui.end_frame(stack(layers).full());
        };

        step(
            &mut ui,
            &mut overlay,
            &mut inner_drag_active,
            Input::default(),
        );
        assert!(overlay.is_open());

        // 1st Escape: consumed by nested &Ui surface -> modal stays open.
        step(&mut ui, &mut overlay, &mut inner_drag_active, esc_input());
        assert!(
            !inner_drag_active,
            "nested surface must cancel on 1st Escape"
        );
        assert!(
            overlay.is_open(),
            "enclosing dismissible PluginShellOverlay must stay open when nested &Ui surface consumes Escape"
        );

        // 2nd Escape: nothing nested consumes it -> modal closes.
        step(&mut ui, &mut overlay, &mut inner_drag_active, esc_input());
        assert!(
            !overlay.is_open(),
            "2nd unconsumed Escape must close PluginShellOverlay"
        );
    }
}
