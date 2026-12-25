//! Unified active-modal overlay coordinator (`PluginShellOverlay`) and Spectrum-styled modal
//! card framing with dimmed backdrop scrim, fixed-capacity [`LayerHost`] coordination,
//! non-cascading Escape/backdrop dismissal, focus restoration, and hoisted floating popup rendering.

use morf::dsl::Elevation;
use morf::prelude::{A11y, Align, El, Len, block, col, row, spacer, stack};
use morf::{Edit, Ui};
use morf_kit::{Face, Tokens, Tone, Type, ink_text, rule};

use crate::escape_pressed;
use crate::layer::{LayerEvent, LayerHost, LayerId, LayerKind, SHELL_MODAL_ANCHOR};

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
    let mut header_items = vec![
        ink_text(t, title, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1),
        spacer(),
    ];
    if let Some(btn) = close_btn {
        header_items.push(btn);
    }
    let header = row(header_items).gap(t.space.s).align(Align::Center);
    let mut card = col([header, rule(t), body])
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

    (Some(stack(layers).full()), false)
}

/// High-level coordinator pairing [`ShellOverlayState`] with [`shell_overlay_frame`].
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
