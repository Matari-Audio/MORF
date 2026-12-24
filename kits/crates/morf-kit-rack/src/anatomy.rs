//! Composable borderless tonal module card anatomy and quiet `+ Add` slots.

use morf::geometry::Point;
use morf::prelude::{
    A11y, Align, Color, Cursor, El, Id, IntoEl, Justify, Len, Ui, block, col, row, spacer,
};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::behavior::{Cx, Press, PressOut};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{
    Face, Ink, Tokens, Tone, Type, concentric, hover, ink_text, press, rule, vertical_label,
};

/// Placement of a module's identity rail.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RailSide {
    /// Vertical identity rail along the leading edge.
    #[default]
    Left,
    /// Compact horizontal header rail along the top edge.
    Top,
    /// No identity rail; renders only body slots.
    None,
}

/// Visual configuration shared across modules in a rack.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModuleAnatomy {
    pub rail_side: RailSide,
    pub tone: Tone,
    pub well_tone: Tone,
    pub show_power: bool,
    pub show_fold: bool,
    pub show_drag_handle: bool,
    pub show_remove: bool,
    pub show_menu: bool,
    pub show_solo: bool,
    pub show_mute: bool,
    pub animate_layout: bool,
    pub spring_period_s: f32,
    pub spring_damping: f32,
    pub elevated_when_dragged: bool,
}

impl Default for ModuleAnatomy {
    fn default() -> Self {
        Self {
            rail_side: RailSide::Left,
            tone: Tone::Surface,
            well_tone: Tone::Well,
            show_power: true,
            show_fold: true,
            show_drag_handle: true,
            show_remove: true,
            show_menu: false,
            show_solo: false,
            show_mute: false,
            animate_layout: true,
            spring_period_s: 0.18,
            spring_damping: 0.85,
            elevated_when_dragged: true,
        }
    }
}

/// Deterministic interned element IDs for every region of a [`ModuleCard`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModuleCardIds {
    pub card: Id,
    pub rail: Id,
    pub drag_handle: Id,
    pub power: Id,
    pub title: Id,
    pub solo: Id,
    pub mute: Id,
    pub fold: Id,
    pub menu: Id,
    pub remove: Id,
    pub well: Id,
    pub controls: Id,
}

impl ModuleCardIds {
    /// Derives every sub-element ID from `base` via interned static tags.
    #[must_use]
    pub fn from_base(base: impl Into<Id>) -> Self {
        let card = base.into();
        Self {
            card,
            rail: card.join("rail"),
            drag_handle: card.join("drag"),
            power: card.join("power"),
            title: card.join("title"),
            solo: card.join("solo"),
            mute: card.join("mute"),
            fold: card.join("fold"),
            menu: card.join("menu"),
            remove: card.join("remove"),
            well: card.join("well"),
            controls: card.join("controls"),
        }
    }
}

/// Interaction events emitted by a [`ModuleCard`] during a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModuleAction {
    TogglePower,
    ToggleFold,
    ToggleSolo,
    SoloExclusive,
    ToggleMute,
    Remove,
    Menu,
    Focus,
}

/// Built [`ModuleCard`] element alongside this frame's actions and IDs.
#[derive(Debug, Clone)]
pub struct ModuleCardResponse {
    pub el: El,
    pub actions: Vec<ModuleAction>,
    pub ids: ModuleCardIds,
    pub hovered: bool,
    pub drag_handle_hovered: bool,
}

impl IntoEl for ModuleCardResponse {
    fn into_el(self) -> El {
        self.el
    }
}

/// Builder for a borderless tonal module card with optional rail, well, controls, and trailing
/// header slot.
#[derive(Debug)]
pub struct ModuleCard {
    base_id: Id,
    title: String,
    subtitle: Option<String>,
    anatomy: ModuleAnatomy,
    accent: Ink,
    folded: bool,
    bypassed: bool,
    solo: bool,
    muted: bool,
    effectively_muted: bool,
    dragged: bool,
    well: Option<El>,
    controls: Option<El>,
    trailing: Option<El>,
    badge: Option<El>,
    title_click_solos: bool,
}

/// Starts building a [`ModuleCard`].
#[must_use]
pub fn module_card(id: impl Into<Id>, title: impl Into<String>) -> ModuleCard {
    ModuleCard::new(id, title)
}

impl ModuleCard {
    #[must_use]
    pub fn new(id: impl Into<Id>, title: impl Into<String>) -> Self {
        Self {
            base_id: id.into(),
            title: title.into(),
            subtitle: None,
            anatomy: ModuleAnatomy::default(),
            accent: Ink::Tone(Tone::Accent),
            folded: false,
            bypassed: false,
            solo: false,
            muted: false,
            effectively_muted: false,
            dragged: false,
            well: None,
            controls: None,
            trailing: None,
            badge: None,
            title_click_solos: true,
        }
    }

    #[must_use]
    pub fn anatomy(mut self, anatomy: ModuleAnatomy) -> Self {
        self.anatomy = anatomy;
        self
    }

    #[must_use]
    pub fn rail_side(mut self, side: RailSide) -> Self {
        self.anatomy.rail_side = side;
        self
    }

    #[must_use]
    pub fn subtitle(mut self, subtitle: impl Into<String>) -> Self {
        self.subtitle = Some(subtitle.into());
        self
    }

    #[must_use]
    pub fn accent(mut self, accent: Ink) -> Self {
        self.accent = accent;
        self
    }

    #[must_use]
    pub fn accent_slot(mut self, slot: u8) -> Self {
        self.accent = Ink::Series(slot);
        self
    }

    #[must_use]
    pub fn tone(mut self, tone: Tone) -> Self {
        self.anatomy.tone = tone;
        self
    }

    #[must_use]
    pub fn well_tone(mut self, tone: Tone) -> Self {
        self.anatomy.well_tone = tone;
        self
    }

    #[must_use]
    pub fn folded(mut self, folded: bool) -> Self {
        self.folded = folded;
        self
    }

    #[must_use]
    pub fn bypassed(mut self, bypassed: bool) -> Self {
        self.bypassed = bypassed;
        self
    }

    #[must_use]
    pub fn solo(mut self, solo: bool) -> Self {
        self.solo = solo;
        self
    }

    #[must_use]
    pub fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    #[must_use]
    pub fn effectively_muted(mut self, effectively_muted: bool) -> Self {
        self.effectively_muted = effectively_muted;
        self
    }

    #[must_use]
    pub fn dragged(mut self, dragged: bool) -> Self {
        self.dragged = dragged;
        self
    }

    #[must_use]
    pub fn title_click_solos(mut self, enabled: bool) -> Self {
        self.title_click_solos = enabled;
        self
    }

    /// Optional recessed plot, scope, or response well slot.
    #[must_use]
    pub fn well(mut self, well: El) -> Self {
        self.well = Some(well);
        self
    }

    /// Optional controls body region.
    #[must_use]
    pub fn controls(mut self, controls: El) -> Self {
        self.controls = Some(controls);
        self
    }

    /// Optional trailing slot placed at the end of the identity rail or header.
    #[must_use]
    pub fn trailing(mut self, trailing: El) -> Self {
        self.trailing = Some(trailing);
        self
    }

    /// Optional compact status badge placed beside the title.
    #[must_use]
    pub fn badge(mut self, badge: El) -> Self {
        self.badge = Some(badge);
        self
    }

    /// Builds the card element and collects this frame's [`ModuleAction`]s using
    /// [`morf_kit::behavior::Cx`].
    #[must_use]
    pub fn build(self, ui: &mut Ui, t: &Tokens) -> ModuleCardResponse {
        let ids = ModuleCardIds::from_base(self.base_id);
        let mut actions = Vec::new();
        let accent = t.color.ink(self.accent);
        let dim = t.tone(Tone::Dim);
        let ink = t.tone(Tone::Ink);
        let danger = t.tone(Tone::Danger);
        let is_silenced = self.bypassed || self.muted || self.effectively_muted;
        let card_hovered = ui.hovered_within(ids.card);
        let handle_hovered = ui.hovered(ids.drag_handle);
        let card_focus = ui.focus_visible(ids.card);

        let base_surface = if self.dragged && self.anatomy.elevated_when_dragged {
            t.tone(Tone::Raised)
        } else {
            t.tone(self.anatomy.tone)
        };
        let card_fill = if is_silenced {
            base_surface.mix(t.tone(Tone::Canvas), 0.28)
        } else if self.solo {
            base_surface.mix(accent, 0.06)
        } else {
            base_surface
        };
        let rail_tint = if self.dragged {
            accent
        } else if is_silenced {
            dim.with_alpha(0.35)
        } else {
            accent
        };

        // Poll rail control presses through the unified behavior engine.
        let poll_press =
            |ui: &mut Ui, id: Id| -> Vec<PressOut> { Cx::new(ui).press(id, &Press::new()).out };
        if self.anatomy.show_power
            && poll_press(ui, ids.power)
                .into_iter()
                .any(|o| matches!(o, PressOut::Click | PressOut::DoubleClick))
        {
            actions.push(ModuleAction::TogglePower);
        }
        if self.anatomy.show_fold
            && poll_press(ui, ids.fold)
                .into_iter()
                .any(|o| matches!(o, PressOut::Click | PressOut::DoubleClick))
        {
            actions.push(ModuleAction::ToggleFold);
        }
        if self.anatomy.show_solo
            && let Some(out) = poll_press(ui, ids.solo).into_iter().next()
        {
            match out {
                PressOut::DoubleClick => actions.push(ModuleAction::SoloExclusive),
                PressOut::Click => actions.push(ModuleAction::ToggleSolo),
                _ => {}
            }
        }
        if self.anatomy.show_mute
            && poll_press(ui, ids.mute)
                .into_iter()
                .any(|o| matches!(o, PressOut::Click | PressOut::DoubleClick))
        {
            actions.push(ModuleAction::ToggleMute);
        }
        if self.anatomy.show_menu
            && poll_press(ui, ids.menu)
                .into_iter()
                .any(|o| matches!(o, PressOut::Click))
        {
            actions.push(ModuleAction::Menu);
        }
        if self.anatomy.show_remove
            && poll_press(ui, ids.remove)
                .into_iter()
                .any(|o| matches!(o, PressOut::Click))
        {
            actions.push(ModuleAction::Remove);
        }
        if self.anatomy.rail_side != RailSide::None {
            for out in poll_press(ui, ids.title) {
                match (out, self.title_click_solos) {
                    (PressOut::DoubleClick, true) => actions.push(ModuleAction::SoloExclusive),
                    (PressOut::Click, true) => actions.push(ModuleAction::ToggleSolo),
                    (PressOut::Click, false) => actions.push(ModuleAction::Focus),
                    _ => {}
                }
            }
        }

        let card_radius = t.radius.panel;
        let inner_radius = concentric(card_radius, t.space.xs).min(t.radius.control);
        let btn_side = t.size.line + t.space.xxs;

        // Build individual quiet icon buttons.
        let power_el = self.anatomy.show_power.then(|| {
            let dot_color = if !self.bypassed {
                accent
            } else {
                dim.with_alpha(0.45)
            };
            let h = hover(ui, t, ids.power);
            let p = press(ui, t, ids.power);
            let bg = t
                .tone(Tone::Surface)
                .with_alpha(0.0)
                .mix(t.tone(Tone::Raised), h * 0.65)
                .mix(t.tone(Tone::Field), p * 0.4);
            let el = power_glyph(dot_color, !self.bypassed, btn_side * 0.62);
            let mut node = row([el])
                .size(btn_side, btn_side)
                .align(Align::Center)
                .justify(Justify::Center)
                .radius(t.radius.control)
                .fill(bg)
                .cursor(Cursor::Pointer)
                .a11y(A11y::new(
                    if self.bypassed {
                        "Enable module"
                    } else {
                        "Bypass module"
                    },
                    "toggle",
                ))
                .id(ids.power);
            if ui.focus_visible(ids.power) {
                node = node.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
            }
            node
        });

        let drag_el = self.anatomy.show_drag_handle.then(|| {
            let h = hover(ui, t, ids.drag_handle);
            let dot_ink = dim.mix(ink, (0.35 + h * 0.55).clamp(0.0, 1.0));
            let cursor = if self.dragged {
                Cursor::Grabbing
            } else {
                Cursor::Grab
            };
            let grip = grip_glyph(
                dot_ink,
                self.anatomy.rail_side == RailSide::Left,
                btn_side * 0.65,
            );
            let mut node = row([grip])
                .size(btn_side, btn_side)
                .align(Align::Center)
                .justify(Justify::Center)
                .radius(t.radius.control)
                .cursor(cursor)
                .a11y(A11y::new("Reorder module", "handle"))
                .id(ids.drag_handle);
            if ui.focus_visible(ids.drag_handle) {
                node = node.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
            }
            node
        });

        let fold_el = self.anatomy.show_fold.then(|| {
            let h = hover(ui, t, ids.fold);
            let p = press(ui, t, ids.fold);
            let fg = dim.mix(ink, (0.4 + 0.6 * h).clamp(0.0, 1.0));
            let bg = t
                .tone(Tone::Surface)
                .with_alpha(0.0)
                .mix(t.tone(Tone::Raised), h * 0.6)
                .mix(t.tone(Tone::Field), p * 0.35);
            let chev = chevron_glyph(
                fg,
                self.folded,
                self.anatomy.rail_side == RailSide::Left,
                btn_side * 0.52,
            );
            let mut node = row([chev])
                .size(btn_side, btn_side)
                .align(Align::Center)
                .justify(Justify::Center)
                .radius(t.radius.control)
                .fill(bg)
                .cursor(Cursor::Pointer)
                .a11y(A11y::new(
                    if self.folded {
                        "Expand module"
                    } else {
                        "Collapse module"
                    },
                    "button",
                ))
                .id(ids.fold);
            if ui.focus_visible(ids.fold) {
                node = node.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
            }
            node
        });

        let solo_el = self.anatomy.show_solo.then(|| {
            mini_chip(
                ui,
                t,
                ids.solo,
                "S",
                "Solo module",
                self.solo,
                accent,
                t.tone(Tone::OnAccent),
                btn_side,
            )
        });

        let mute_el = self.anatomy.show_mute.then(|| {
            mini_chip(
                ui,
                t,
                ids.mute,
                "M",
                "Mute module",
                self.muted,
                danger,
                t.tone(Tone::OnAccent),
                btn_side,
            )
        });

        let menu_el = self.anatomy.show_menu.then(|| {
            let h = hover(ui, t, ids.menu);
            let fg = dim.mix(ink, (0.35 + 0.65 * h).clamp(0.0, 1.0));
            let bg = t
                .tone(Tone::Surface)
                .with_alpha(0.0)
                .mix(t.tone(Tone::Raised), h * 0.6);
            let mut node = row([dots_glyph(fg, btn_side * 0.52)])
                .size(btn_side, btn_side)
                .align(Align::Center)
                .justify(Justify::Center)
                .radius(t.radius.control)
                .fill(bg)
                .cursor(Cursor::Pointer)
                .a11y(A11y::new("Module menu", "button"))
                .id(ids.menu);
            if ui.focus_visible(ids.menu) {
                node = node.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
            }
            node
        });

        let remove_el = self.anatomy.show_remove.then(|| {
            let h = hover(ui, t, ids.remove);
            let p = press(ui, t, ids.remove);
            let fg = dim.mix(danger, h * 0.85);
            let bg = danger.with_alpha(h * 0.14 + p * 0.12);
            let mut node = row([close_glyph(fg, btn_side * 0.46)])
                .size(btn_side, btn_side)
                .align(Align::Center)
                .justify(Justify::Center)
                .radius(t.radius.control)
                .fill(bg)
                .cursor(Cursor::Pointer)
                .a11y(A11y::new("Remove module", "button"))
                .id(ids.remove);
            if ui.focus_visible(ids.remove) {
                node = node.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
            }
            node
        });

        // Build body content (omitted cleanly when folded).
        let body_el = if self.folded {
            None
        } else {
            let well_el = self.well.map(|w| {
                col([w])
                    .pad(t.space.xs)
                    .radius(inner_radius)
                    .fill(t.tone(self.anatomy.well_tone))
                    .id(ids.well)
            });
            let controls_el = self.controls.map(|c| col([c]).grow(1.0).id(ids.controls));
            match (well_el, controls_el, self.anatomy.rail_side) {
                (Some(w), Some(c), RailSide::Left) => {
                    Some(row([w, c]).gap(t.space.s).align(Align::Stretch).grow(1.0))
                }
                (Some(w), Some(c), _) => {
                    Some(col([w, rule(t), c]).gap(t.space.xs).align(Align::Stretch))
                }
                (Some(w), None, _) => Some(w),
                (None, Some(c), _) => Some(c),
                (None, None, _) => None,
            }
        };

        let title_ink = if self.solo {
            accent
        } else if is_silenced {
            dim
        } else {
            ink
        };
        let title_hover = hover(ui, t, ids.title);
        let effective_title_ink = if self.title_click_solos && title_hover > 0.0 {
            title_ink.mix(accent, title_hover * 0.45)
        } else {
            title_ink
        };

        let root = match self.anatomy.rail_side {
            RailSide::Left => {
                let rail_w = btn_side + t.space.xs * 2.0;
                let mut rail_items = Vec::new();
                if let Some(el) = drag_el {
                    rail_items.push(el);
                }
                if let Some(el) = power_el {
                    rail_items.push(el);
                }
                if let Some(el) = fold_el {
                    rail_items.push(el);
                }
                let title_node = if t.fonts.get(Face::Body).is_some() {
                    vertical_label(t, &self.title, Face::Body, Tone::Ink)
                        .grow(1.0)
                        .w(btn_side)
                } else {
                    ink_text(
                        t,
                        self.title.clone(),
                        Type::Micro,
                        Face::Body,
                        effective_title_ink,
                    )
                };
                rail_items.push(
                    row([title_node])
                        .grow(1.0)
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .cursor(Cursor::Pointer)
                        .a11y(A11y::new(self.title.clone(), "button"))
                        .id(ids.title),
                );
                if let Some(el) = solo_el {
                    rail_items.push(el);
                }
                if let Some(el) = mute_el {
                    rail_items.push(el);
                }
                if let Some(el) = self.trailing {
                    rail_items.push(el);
                }
                if let Some(el) = menu_el {
                    rail_items.push(el);
                }
                if let Some(el) = remove_el {
                    rail_items.push(el);
                }
                let rail_col = col(rail_items)
                    .w(rail_w)
                    .pad(t.space.xxs)
                    .gap(t.space.xxs)
                    .align(Align::Center)
                    .fill(base_surface.mix(t.tone(Tone::Raised), 0.35))
                    .id(ids.rail);
                let accent_bar = block(t.stroke.bold, Len::Fill).fill(rail_tint);
                let mut parts = vec![accent_bar, rail_col];
                if let Some(body) = body_el {
                    parts.push(col([body]).pad(t.space.s).grow(1.0).align(Align::Stretch));
                }
                row(parts).align(Align::Stretch)
            }
            RailSide::Top => {
                let mut header_items = Vec::new();
                header_items.push(
                    block(t.stroke.bold, btn_side * 0.85)
                        .radius(t.radius.pill)
                        .fill(rail_tint),
                );
                if let Some(el) = drag_el {
                    header_items.push(el);
                }
                if let Some(el) = power_el {
                    header_items.push(el);
                }
                if let Some(el) = fold_el {
                    header_items.push(el);
                }
                let mut label_children = vec![ink_text(
                    t,
                    self.title.clone(),
                    Type::Label,
                    Face::Head,
                    effective_title_ink,
                )];
                if let Some(sub) = self.subtitle {
                    label_children.push(ink_text(t, sub, Type::Caption, Face::Body, dim));
                }
                if let Some(badge) = self.badge {
                    label_children.push(badge);
                }
                header_items.push(
                    row(label_children)
                        .gap(t.space.xs)
                        .align(Align::Center)
                        .cursor(Cursor::Pointer)
                        .a11y(A11y::new(self.title.clone(), "button"))
                        .id(ids.title),
                );
                header_items.push(spacer());
                if let Some(el) = solo_el {
                    header_items.push(el);
                }
                if let Some(el) = mute_el {
                    header_items.push(el);
                }
                if let Some(el) = self.trailing {
                    header_items.push(el);
                }
                if let Some(el) = menu_el {
                    header_items.push(el);
                }
                if let Some(el) = remove_el {
                    header_items.push(el);
                }
                let header = row(header_items)
                    .pad(t.space.xs)
                    .gap(t.space.xxs)
                    .align(Align::Center)
                    .fill(base_surface.mix(t.tone(Tone::Raised), 0.35))
                    .id(ids.rail);
                let mut parts = vec![header];
                if let Some(body) = body_el {
                    parts.push(col([body]).pad(t.space.s).align(Align::Stretch));
                }
                col(parts).align(Align::Stretch)
            }
            RailSide::None => {
                let mut parts = Vec::new();
                if let Some(body) = body_el {
                    parts.push(body);
                }
                col(parts).pad(t.space.s).align(Align::Stretch)
            }
        };

        let mut card = col([root]).radius(card_radius).fill(card_fill).id(ids.card);
        if card_focus {
            card = card.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
        }
        if self.anatomy.animate_layout && !self.dragged {
            card = card
                .animate_layout_spring(self.anatomy.spring_period_s, self.anatomy.spring_damping);
        }

        ModuleCardResponse {
            el: card,
            actions,
            ids,
            hovered: card_hovered,
            drag_handle_hovered: handle_hovered,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn mini_chip(
    ui: &mut Ui,
    t: &Tokens,
    id: Id,
    glyph: &'static str,
    name: &'static str,
    active: bool,
    active_bg: Color,
    active_fg: Color,
    side: f32,
) -> El {
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let bg = if active {
        active_bg.mix(t.tone(Tone::Ink), p * 0.12)
    } else {
        t.tone(Tone::Field)
            .with_alpha(0.5 + h * 0.4)
            .mix(t.tone(Tone::Raised), p * 0.35)
    };
    let fg = if active {
        active_fg
    } else {
        t.tone(Tone::Dim).mix(t.tone(Tone::Ink), h * 0.6)
    };
    let mut chip = row([ink_text(t, glyph, Type::Micro, Face::Mono, fg)])
        .size(side, side)
        .align(Align::Center)
        .justify(Justify::Center)
        .radius(t.radius.control)
        .fill(bg)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(name, "toggle"))
        .id(id);
    if ui.focus_visible(id) {
        chip = chip.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    }
    chip
}

/// Quiet tonal `+ Add` trigger slot for end-of-rack or between-module insertion.
#[derive(Debug, Clone)]
pub struct AddSlotResponse {
    pub el: El,
    pub clicked: bool,
    pub id: Id,
}

impl IntoEl for AddSlotResponse {
    fn into_el(self) -> El {
        self.el
    }
}

/// Builder for a quiet tonal `+ Add` slot.
#[derive(Debug)]
pub struct AddSlot {
    id: Id,
    label: String,
    compact: bool,
    vertical: bool,
    accent: Option<Ink>,
}

/// Creates a quiet tonal [`AddSlot`].
#[must_use]
pub fn add_slot(id: impl Into<Id>, label: impl Into<String>) -> AddSlot {
    AddSlot {
        id: id.into(),
        label: label.into(),
        compact: false,
        vertical: false,
        accent: None,
    }
}

impl AddSlot {
    #[must_use]
    pub const fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }

    #[must_use]
    pub const fn vertical(mut self, vertical: bool) -> Self {
        self.vertical = vertical;
        self
    }

    #[must_use]
    pub const fn accent(mut self, accent: Ink) -> Self {
        self.accent = Some(accent);
        self
    }

    #[must_use]
    pub fn build(self, ui: &mut Ui, t: &Tokens) -> AddSlotResponse {
        let clicked = Cx::new(ui)
            .press(self.id, &Press::new())
            .out
            .into_iter()
            .any(|o| matches!(o, PressOut::Click | PressOut::DoubleClick));
        let h = hover(ui, t, self.id);
        let p = press(ui, t, self.id);
        let accent = self
            .accent
            .map_or_else(|| t.tone(Tone::Accent), |i| t.color.ink(i));
        let base = if self.compact {
            t.tone(Tone::Canvas).with_alpha(0.0)
        } else {
            t.tone(Tone::Well).with_alpha(0.65)
        };
        let fill = base
            .mix(t.tone(Tone::Surface), h * 0.9)
            .mix(t.tone(Tone::Raised), p * 0.5);
        let fg = t.tone(Tone::Dim).mix(accent, (h * 0.85).clamp(0.0, 1.0));
        let plus = plus_glyph(fg, t.size.icon * 0.72);
        let inner = if self.compact {
            row([plus])
                .size(t.size.control, t.size.control)
                .align(Align::Center)
                .justify(Justify::Center)
        } else if self.vertical {
            col([
                plus,
                ink_text(t, self.label.clone(), Type::Caption, Face::Body, fg),
            ])
            .pad(t.space.s)
            .gap(t.space.xxs)
            .align(Align::Center)
            .justify(Justify::Center)
        } else {
            row([
                plus,
                ink_text(t, self.label.clone(), Type::Caption, Face::Body, fg),
            ])
            .pad(t.space.s)
            .gap(t.space.xs)
            .align(Align::Center)
            .justify(Justify::Center)
        };
        let mut el = inner
            .radius(t.radius.control)
            .fill(fill)
            .cursor(Cursor::Pointer)
            .a11y(A11y::new(
                if self.label.is_empty() {
                    "Add module".to_owned()
                } else {
                    self.label
                },
                "button",
            ))
            .id(self.id);
        if ui.focus_visible(self.id) {
            el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
        }
        AddSlotResponse {
            el,
            clicked,
            id: self.id,
        }
    }
}

fn power_glyph(color: Color, active: bool, side: f32) -> El {
    let key = CanvasKey::new(0x726b_7077)
        .color(color)
        .bool(active)
        .f32(side)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let rad = r.w.min(r.h) * 0.36;
        let mut out = vec![Draw::stroke(disc(c, rad), solid(color), stroke(1.4, true))];
        if active {
            out.push(Draw::fill(disc(c, rad * 0.52), solid(color)));
        }
        out
    })
    .size(side, side)
}

fn grip_glyph(color: Color, vertical_rail: bool, side: f32) -> El {
    let key = CanvasKey::new(0x726b_6772)
        .color(color)
        .bool(vertical_rail)
        .f32(side)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let (cols, rows) = if vertical_rail { (3, 2) } else { (2, 3) };
        let gap = r.w.min(r.h) * 0.28;
        let rad = (r.w.min(r.h) * 0.085).max(0.9);
        let x0 = r.x + r.w * 0.5 - (cols as f32 - 1.0) * 0.5 * gap;
        let y0 = r.y + r.h * 0.5 - (rows as f32 - 1.0) * 0.5 * gap;
        let mut out = Vec::with_capacity(cols * rows);
        for ry in 0..rows {
            for cx in 0..cols {
                out.push(Draw::fill(
                    disc(Point::new(x0 + cx as f32 * gap, y0 + ry as f32 * gap), rad),
                    solid(color),
                ));
            }
        }
        out
    })
    .size(side, side)
}

fn chevron_glyph(color: Color, folded: bool, left_rail: bool, side: f32) -> El {
    let key = CanvasKey::new(0x726b_6368)
        .color(color)
        .bool(folded)
        .bool(left_rail)
        .f32(side)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let s = r.w.min(r.h) * 0.30;
        let mut p = Path::new();
        if folded {
            p.move_to(Point::new(cx - s * 0.5, cy - s));
            p.line_to(Point::new(cx + s * 0.6, cy));
            p.line_to(Point::new(cx - s * 0.5, cy + s));
        } else {
            p.move_to(Point::new(cx - s, cy - s * 0.45));
            p.line_to(Point::new(cx, cy + s * 0.6));
            p.line_to(Point::new(cx + s, cy - s * 0.45));
        }
        vec![Draw::stroke(p, solid(color), stroke(1.5, true))]
    })
    .size(side, side)
}

fn close_glyph(color: Color, side: f32) -> El {
    let key = CanvasKey::new(0x726b_7878).color(color).f32(side).finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let s = r.w.min(r.h) * 0.36;
        let mut p = Path::new();
        p.move_to(Point::new(cx - s, cy - s));
        p.line_to(Point::new(cx + s, cy + s));
        p.move_to(Point::new(cx + s, cy - s));
        p.line_to(Point::new(cx - s, cy + s));
        vec![Draw::stroke(p, solid(color), stroke(1.4, true))]
    })
    .size(side, side)
}

fn plus_glyph(color: Color, side: f32) -> El {
    let key = CanvasKey::new(0x726b_706c).color(color).f32(side).finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let s = r.w.min(r.h) * 0.36;
        let mut p = Path::new();
        p.move_to(Point::new(cx - s, cy));
        p.line_to(Point::new(cx + s, cy));
        p.move_to(Point::new(cx, cy - s));
        p.line_to(Point::new(cx, cy + s));
        vec![Draw::stroke(p, solid(color), stroke(1.5, true))]
    })
    .size(side, side)
}

fn dots_glyph(color: Color, side: f32) -> El {
    let key = CanvasKey::new(0x726b_6474).color(color).f32(side).finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let cx = r.x + r.w * 0.5;
        let cy = r.y + r.h * 0.5;
        let gap = r.w.min(r.h) * 0.32;
        let rad = (r.w.min(r.h) * 0.1).max(1.0);
        vec![
            Draw::fill(disc(Point::new(cx - gap, cy), rad), solid(color)),
            Draw::fill(disc(Point::new(cx, cy), rad), solid(color)),
            Draw::fill(disc(Point::new(cx + gap, cy), rad), solid(color)),
        ]
    })
    .size(side, side)
}
