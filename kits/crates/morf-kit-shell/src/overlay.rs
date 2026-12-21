//! Unified active-modal overlay coordinator (`PluginShellOverlay`) and Spectrum-styled modal
//! card framing with dimmed backdrop scrim, Escape/backdrop dismissal, and hoisted floating popup
//! rendering above the modal card.

use morf::dsl::Elevation;
use morf::prelude::{A11y, Align, El, Len, block, col, row, spacer, stack};
use morf::{Edit, Ui};
use morf_kit::{Face, Tokens, Tone, Type, ink_text, rule};

use crate::{escape_consumed, escape_pressed};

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

#[derive(Debug, Default)]
struct OverlayMemory {
    had_floating: bool,
    suppress_scrim_click: bool,
}

fn reset_overlay_memory(ui: &mut Ui) {
    let mem = ui.local::<OverlayMemory>(OVERLAY_SCRIM_ID);
    mem.had_floating = false;
    mem.suppress_scrim_click = false;
}

/// Frames a modal card with Spectrum-inspired surface separation: elevated `Tone::Surface` card
/// with a crisp 1px `Tone::Hairline` outer edge, header row, hairline divider, and flexible body
/// (inner sections separate via surface elevation, spacing, and hairline dividers rather than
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
    col([header, rule(t), body])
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
        .fill(t.tone(Tone::Surface))
        .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
        .elevation(Elevation::Floating)
        .a11y(A11y::new(title, "dialog"))
        .id(id)
}

/// Renders the active modal `content` centered over a dimmed backdrop scrim, with any hoisted
/// `floating` popup (such as an open dropdown from [`crate::settings_panel`]) layered above the
/// modal card so popups never clip.
///
/// Returns `(overlay_el, dismissed)`:
/// - When `active == ShellModal::None`, returns `(None, false)`.
/// - When `dismissible == true`, pressing Escape or clicking the backdrop scrim sets
///   `dismissed = true` and returns `(None, true)` — unless a hoisted `floating` popup or focused
///   entry consumed the dismissal first, in which case the modal remains open.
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
    if !active.is_open() {
        reset_overlay_memory(ui);
        return (None, false);
    }

    let scrim_pressed = ui.edit(OVERLAY_SCRIM_ID) == Some(Edit::Begin);
    let scrim_active = ui.active(OVERLAY_SCRIM_ID);
    let scrim_clicked = ui.clicked(OVERLAY_SCRIM_ID);
    let esc_consumed = escape_consumed(ui);

    let (had_floating, suppress_click) = {
        let mem = ui.local::<OverlayMemory>(OVERLAY_SCRIM_ID);
        let prev_floating = mem.had_floating;
        if prev_floating && scrim_pressed {
            mem.suppress_scrim_click = true;
        }
        let suppressed = mem.suppress_scrim_click;
        if !scrim_active {
            mem.suppress_scrim_click = false;
        }
        mem.had_floating = floating.is_some();
        (prev_floating, suppressed)
    };

    let esc_dismiss = escape_pressed(ui) && !had_floating && !esc_consumed;
    let scrim_dismiss = scrim_clicked && !had_floating && !suppress_click;
    let dismissed = dismissible && (esc_dismiss || scrim_dismiss);
    if dismissed {
        reset_overlay_memory(ui);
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
            reset_overlay_memory(ui);
            return None;
        }
        let (content, floating, keep_open) = build(ui, self.state.active);
        if !keep_open {
            self.state.close();
            reset_overlay_memory(ui);
            return None;
        }
        self.frame(ui, t, dismissible, content, floating)
    }
}
