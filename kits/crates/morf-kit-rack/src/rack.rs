//! Horizontal and vertical rack flow layouts, spring reorder insertion indicator, and
//! collapsible tonal rack groups.

use std::hash::Hash;

use morf::prelude::{
    A11y, Align, Axis, Cursor, El, Id, IntoEl, Justify, Rect, Ui, block, col, row, spacer, stack,
};
use morf_kit::behavior::{Cx, Press, PressOut, Reorder, Target};
use morf_kit::{Face, Ink, Tokens, Tone, Type, hover, ink_text, press, rule};

use crate::anatomy::{ModuleAction, ModuleCardIds, ModuleCardResponse, add_slot};
use crate::model::{RackEdit, RackState, ReorderMode};

/// Layout and interaction configuration for [`Rack`].
#[derive(Debug, Clone)]
pub struct RackConfig {
    pub axis: Axis,
    pub gap: Option<f32>,
    pub pad: Option<f32>,
    pub tone: Tone,
    pub show_between_add_slots: bool,
    pub end_add_label: Option<String>,
    pub empty_label: Option<String>,
    pub drag_card_body: bool,
    pub spring_period_s: f32,
    pub spring_damping: f32,
    pub accent: Ink,
}

impl Default for RackConfig {
    fn default() -> Self {
        Self {
            axis: Axis::X,
            gap: None,
            pad: None,
            tone: Tone::Canvas,
            show_between_add_slots: false,
            end_add_label: Some("Add module".to_owned()),
            empty_label: None,
            drag_card_body: false,
            spring_period_s: 0.16,
            spring_damping: 0.86,
            accent: Ink::Tone(Tone::Accent),
        }
    }
}

impl RackConfig {
    #[must_use]
    pub fn horizontal() -> Self {
        Self {
            axis: Axis::X,
            ..Self::default()
        }
    }

    #[must_use]
    pub fn vertical() -> Self {
        Self {
            axis: Axis::Y,
            ..Self::default()
        }
    }

    #[must_use]
    pub const fn axis(mut self, axis: Axis) -> Self {
        self.axis = axis;
        self
    }

    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.gap = Some(gap);
        self
    }

    #[must_use]
    pub const fn pad(mut self, pad: f32) -> Self {
        self.pad = Some(pad);
        self
    }

    #[must_use]
    pub const fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    #[must_use]
    pub const fn between_add_slots(mut self, enabled: bool) -> Self {
        self.show_between_add_slots = enabled;
        self
    }

    #[must_use]
    pub fn end_add_label(mut self, label: Option<impl Into<String>>) -> Self {
        self.end_add_label = label.map(Into::into);
        self
    }

    #[must_use]
    pub fn empty_label(mut self, label: Option<impl Into<String>>) -> Self {
        self.empty_label = label.map(Into::into);
        self
    }

    /// When `true`, dragging anywhere on the module card body starts a reorder drag instead of
    /// only on its grip handle.
    #[must_use]
    pub const fn drag_card_body(mut self, enabled: bool) -> Self {
        self.drag_card_body = enabled;
        self
    }

    #[must_use]
    pub const fn accent(mut self, accent: Ink) -> Self {
        self.accent = accent;
        self
    }
}

/// Output from rendering a [`Rack`] for one frame.
#[derive(Debug, Clone)]
pub struct RackResponse<K> {
    pub el: El,
    pub edits: Vec<RackEdit<K>>,
    pub module_actions: Vec<(K, ModuleAction)>,
    /// Index where an `+ Add` slot was clicked (`order.len()` for the trailing slot).
    pub add_clicked: Option<usize>,
    /// Active drag snapshot `(key, origin_index, travel_px)`.
    pub dragged: Option<(K, usize, f32)>,
    /// Candidate landing slot index during an active drag.
    pub insertion: Option<usize>,
}

impl<K> IntoEl for RackResponse<K> {
    fn into_el(self) -> El {
        self.el
    }
}

/// Builder for a reorderable horizontal or vertical rack.
#[derive(Debug)]
pub struct Rack {
    id: Id,
    config: RackConfig,
}

/// Starts building a [`Rack`].
#[must_use]
pub fn rack(id: impl Into<Id>) -> Rack {
    Rack {
        id: id.into(),
        config: RackConfig::default(),
    }
}

impl Rack {
    #[must_use]
    pub fn config(mut self, config: RackConfig) -> Self {
        self.config = config;
        self
    }

    #[must_use]
    pub const fn axis(mut self, axis: Axis) -> Self {
        self.config.axis = axis;
        self
    }

    #[must_use]
    pub fn horizontal(mut self) -> Self {
        self.config.axis = Axis::X;
        self
    }

    #[must_use]
    pub fn vertical(mut self) -> Self {
        self.config.axis = Axis::Y;
        self
    }

    #[must_use]
    pub const fn between_add_slots(mut self, enabled: bool) -> Self {
        self.config.show_between_add_slots = enabled;
        self
    }

    #[must_use]
    pub fn end_add_label(mut self, label: Option<impl Into<String>>) -> Self {
        self.config.end_add_label = label.map(Into::into);
        self
    }

    #[must_use]
    pub fn empty_label(mut self, label: Option<impl Into<String>>) -> Self {
        self.config.empty_label = label.map(Into::into);
        self
    }

    #[must_use]
    pub const fn drag_card_body(mut self, enabled: bool) -> Self {
        self.config.drag_card_body = enabled;
        self
    }

    /// Renders all modules in `state`, drives pointer/keyboard reorder through
    /// [`morf_kit::behavior::Reorder`], applies resulting module actions, and renders the spring
    /// insertion indicator.
    pub fn show<K, F>(
        self,
        ui: &mut Ui,
        t: &Tokens,
        state: &mut RackState<K>,
        mut build_module: F,
    ) -> RackResponse<K>
    where
        K: Clone + Eq + Hash,
        F: FnMut(&mut Ui, &Tokens, &K, usize, &RackState<K>, Id) -> ModuleCardResponse,
    {
        let mut edits = Vec::new();
        let mut module_actions = Vec::new();
        let mut add_clicked = None;
        let gap = self.config.gap.unwrap_or(t.space.s);
        let pad = self.config.pad.unwrap_or(t.space.s);

        let keys_snapshot: Vec<K> = state.keys().to_vec();
        let mut card_ids: Vec<Id> = Vec::with_capacity(keys_snapshot.len());
        let mut handle_ids: Vec<Id> = Vec::with_capacity(keys_snapshot.len());

        // Stable per-key base IDs so springs, focus, and hover follow each module across reorders.
        let slot_base = self.id.join("slot");
        let slot_id = |state: &RackState<K>, k: &K, fallback: usize| {
            morf_kit::part_id(slot_base, state.ui_slot(k).unwrap_or(fallback))
        };
        for (i, key) in keys_snapshot.iter().enumerate() {
            let ids = ModuleCardIds::from_base(slot_id(state, key, i));
            card_ids.push(ids.card);
            handle_ids.push(if self.config.drag_card_body {
                ids.card
            } else {
                ids.drag_handle
            });
        }

        // 1. Poll pointer reorder via morf_kit::behavior::Reorder on the prior frame's rects.
        let (slot_rects, rack_rect) = {
            let cx = Cx::new(ui);
            (cx.rects(&card_ids), ui.rect(self.id))
        };
        if !keys_snapshot.is_empty() {
            let target = Target::new(self.id).handles(&handle_ids);
            let reorder = Reorder::new(self.config.axis, &slot_rects);
            let reorder_edits = {
                let mut cx = Cx::new(ui);
                let out = cx.run(target, &reorder, &mut ()).out;
                if let Some((_, travel)) = cx.state::<Reorder<'_>>(self.id).dragged() {
                    state.set_drag_travel(travel);
                }
                out
            };
            for edit in reorder_edits {
                state.apply_reorder_edit(edit, &mut edits);
            }
        }

        // 2. Poll keyboard reorder (Alt+Arrow) and Escape cancel on focused module cards/handles.
        let keys_pressed = ui.keys().to_vec();
        if !keys_pressed.is_empty() {
            for press in &keys_pressed {
                if press.key == morf::prelude::Key::Escape
                    && state.is_dragging()
                    && let Some(first) = keys_snapshot.first()
                {
                    state.handle_key(first, *press, self.config.axis, &mut edits);
                    break;
                }
            }
            for (i, key) in keys_snapshot.iter().enumerate() {
                let focused = ui.focused(card_ids[i]) || ui.focused(handle_ids[i]);
                if focused {
                    for press in &keys_pressed {
                        if state.handle_key(key, *press, self.config.axis, &mut edits) {
                            break;
                        }
                    }
                    break;
                }
            }
        }

        // 3. Build module elements in the current (live or committed) order.
        let render_keys: Vec<K> = state.keys().to_vec();
        let mut flow_items: Vec<El> = Vec::new();
        let between_base = self.id.join("add_at");

        if render_keys.is_empty() {
            if let Some(empty) = self.config.empty_label {
                flow_items.push(
                    row([ink_text(
                        t,
                        empty,
                        Type::Caption,
                        Face::Body,
                        t.tone(Tone::Dim),
                    )])
                    .pad(t.space.l)
                    .align(Align::Center)
                    .justify(Justify::Center),
                );
            }
        } else {
            for (idx, key) in render_keys.iter().enumerate() {
                if self.config.show_between_add_slots {
                    let aid = morf_kit::part_id(between_base, idx);
                    let resp = add_slot(aid, "")
                        .compact(true)
                        .accent(self.config.accent)
                        .build(ui, t);
                    if resp.clicked && add_clicked.is_none() {
                        add_clicked = Some(idx);
                    }
                    flow_items.push(resp.el);
                }

                let card_base = slot_id(state, key, idx);
                let resp = build_module(ui, t, key, idx, state, card_base);
                for action in resp.actions {
                    module_actions.push((key.clone(), action));
                }
                flow_items.push(resp.el);
            }
        }

        // Apply built-in metadata actions (fold/bypass/solo/mute) immediately for zero-lag state.
        let mut mutated_meta = false;
        for (key, action) in &module_actions {
            mutated_meta |= match action {
                ModuleAction::ToggleFold => state.toggle_folded(key, &mut edits),
                ModuleAction::TogglePower => state.toggle_bypassed(key, &mut edits),
                ModuleAction::ToggleSolo => state.toggle_solo(key, &mut edits),
                ModuleAction::SoloExclusive => state.toggle_solo_exclusive(key, &mut edits),
                ModuleAction::ToggleMute => state.toggle_muted(key, &mut edits),
                ModuleAction::Remove | ModuleAction::Menu | ModuleAction::Focus => false,
            };
        }
        if mutated_meta {
            ui.request_frame();
        }

        // Trailing `+ Add` slot.
        if let Some(label) = self.config.end_add_label {
            let end_id = self.id.join("add_end");
            let resp = add_slot(end_id, label)
                .vertical(self.config.axis == Axis::X)
                .accent(self.config.accent)
                .build(ui, t);
            if resp.clicked && add_clicked.is_none() {
                add_clicked = Some(render_keys.len());
            }
            flow_items.push(resp.el);
        }

        let flow = match self.config.axis {
            Axis::X => row(flow_items)
                .gap(gap)
                .pad(pad)
                .align(Align::Stretch)
                .fill(t.tone(self.config.tone))
                .id(self.id),
            Axis::Y => col(flow_items)
                .gap(gap)
                .pad(pad)
                .align(Align::Stretch)
                .fill(t.tone(self.config.tone))
                .id(self.id),
        };

        // 4. Smooth spring insertion indicator when dragging.
        let insertion = state.insertion_slot();
        let dragged = state
            .dragged()
            .map(|(k, from, travel)| (k.clone(), from, travel));
        let root = if let (Some(ins), Some(rrect)) = (insertion, rack_rect)
            && !slot_rects.is_empty()
        {
            let indicator = insertion_bar(
                t,
                self.config.axis,
                self.config.accent,
                rrect,
                &slot_rects,
                ins,
                gap,
                self.config.spring_period_s,
                self.config.spring_damping,
            );
            let show_bar = state.reorder_mode == ReorderMode::IndicatorOnly
                || dragged.as_ref().is_some_and(|(_, from, _)| *from != ins);
            if show_bar {
                stack([flow, indicator])
            } else {
                flow
            }
        } else {
            flow
        };

        RackResponse {
            el: root,
            edits,
            module_actions,
            add_clicked,
            dragged,
            insertion,
        }
    }
}

/// Computes and renders a spring-animated insertion indicator bar at slot boundary `insertion`.
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn insertion_bar(
    t: &Tokens,
    axis: Axis,
    accent: Ink,
    rack_rect: Rect,
    slots: &[Rect],
    insertion: usize,
    gap: f32,
    spring_period_s: f32,
    spring_damping: f32,
) -> El {
    let color = t.color.ink(accent);
    let thickness = t.stroke.bold;
    let clamped = insertion.min(slots.len());
    let (x, y, w, h) = match axis {
        Axis::X => {
            let edge_x = if clamped == 0 {
                slots[0].x - gap * 0.5
            } else if clamped >= slots.len() {
                let last = slots[slots.len() - 1];
                last.x + last.w + gap * 0.5
            } else {
                let prev = slots[clamped - 1];
                let next = slots[clamped];
                (prev.x + prev.w + next.x) * 0.5
            };
            let top = slots[0].y;
            let height = slots
                .iter()
                .fold(0.0_f32, |acc, r| acc.max(r.h))
                .max(t.size.control);
            (
                edge_x - rack_rect.x - thickness * 0.5,
                top - rack_rect.y,
                thickness,
                height,
            )
        }
        Axis::Y => {
            let edge_y = if clamped == 0 {
                slots[0].y - gap * 0.5
            } else if clamped >= slots.len() {
                let last = slots[slots.len() - 1];
                last.y + last.h + gap * 0.5
            } else {
                let prev = slots[clamped - 1];
                let next = slots[clamped];
                (prev.y + prev.h + next.y) * 0.5
            };
            let left = slots[0].x;
            let width = slots
                .iter()
                .fold(0.0_f32, |acc, r| acc.max(r.w))
                .max(t.size.control);
            (
                left - rack_rect.x,
                edge_y - rack_rect.y - thickness * 0.5,
                width,
                thickness,
            )
        }
    };
    block(w, h)
        .radius(t.radius.pill)
        .fill(color)
        .overlay_at(x.max(0.0), y.max(0.0))
        .animate_layout_spring(spring_period_s, spring_damping)
}

/// State of a collapsible tonal rack group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct GroupState {
    pub folded: bool,
    pub bypassed: bool,
}

impl GroupState {
    #[must_use]
    pub const fn folded(mut self, folded: bool) -> Self {
        self.folded = folded;
        self
    }

    #[must_use]
    pub const fn bypassed(mut self, bypassed: bool) -> Self {
        self.bypassed = bypassed;
        self
    }
}

/// Interaction emitted by a [`rack_group`] header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GroupAction {
    ToggleFold,
    ToggleBypass,
}

/// Result of building a collapsible rack group.
#[derive(Debug, Clone)]
pub struct RackGroupResponse {
    pub el: El,
    pub action: Option<GroupAction>,
}

impl IntoEl for RackGroupResponse {
    fn into_el(self) -> El {
        self.el
    }
}

/// Builder for a borderless tonal collapsible rack group.
#[derive(Debug)]
pub struct RackGroup {
    id: Id,
    title: String,
    state: GroupState,
    accent: Ink,
    trailing: Option<El>,
    body: El,
}

/// Starts building a collapsible tonal [`RackGroup`].
#[must_use]
pub fn rack_group(id: impl Into<Id>, title: impl Into<String>, body: El) -> RackGroup {
    RackGroup {
        id: id.into(),
        title: title.into(),
        state: GroupState::default(),
        accent: Ink::Tone(Tone::Accent),
        trailing: None,
        body,
    }
}

impl RackGroup {
    #[must_use]
    pub const fn state(mut self, state: GroupState) -> Self {
        self.state = state;
        self
    }

    #[must_use]
    pub const fn accent(mut self, accent: Ink) -> Self {
        self.accent = accent;
        self
    }

    #[must_use]
    pub fn trailing(mut self, trailing: El) -> Self {
        self.trailing = Some(trailing);
        self
    }

    /// Renders the group header and optional body.
    #[must_use]
    pub fn build(self, ui: &mut Ui, t: &Tokens) -> RackGroupResponse {
        let base = self.id;
        let header_id = base.join("header");
        let fold_id = base.join("fold");
        let mut action = None;
        let pressed = Cx::new(ui)
            .press(fold_id, &Press::new())
            .out
            .into_iter()
            .any(|o| matches!(o, PressOut::Click | PressOut::DoubleClick));
        if pressed {
            action = Some(GroupAction::ToggleFold);
        }

        let accent_color = t.color.ink(self.accent);
        let h = hover(ui, t, fold_id);
        let p = press(ui, t, fold_id);
        let ink = if self.state.bypassed {
            t.tone(Tone::Dim)
        } else {
            t.tone(Tone::Ink)
        };
        let fold_text = if self.state.folded { "+" } else { "−" };
        let header_bg = t
            .tone(Tone::Surface)
            .mix(t.tone(Tone::Raised), h * 0.45)
            .mix(t.tone(Tone::Field), p * 0.3);
        let title_str = self.title;

        let mut header_items = vec![
            block(t.stroke.bold, t.size.line * 0.8)
                .radius(t.radius.pill)
                .fill(if self.state.bypassed {
                    t.tone(Tone::Dim)
                } else {
                    accent_color
                }),
            ink_text(t, title_str.clone(), Type::Label, Face::Head, ink),
            spacer(),
        ];
        if let Some(tr) = self.trailing {
            header_items.push(tr);
        }
        header_items.push(
            row([ink_text(
                t,
                fold_text,
                Type::Caption,
                Face::Mono,
                t.tone(Tone::Dim).mix(ink, h * 0.7),
            )])
            .size(t.size.line + t.space.xxs, t.size.line + t.space.xxs)
            .align(Align::Center)
            .justify(Justify::Center)
            .radius(t.radius.control)
            .cursor(Cursor::Pointer)
            .a11y(A11y::new(
                if self.state.folded {
                    format!("Expand {title_str}")
                } else {
                    format!("Collapse {title_str}")
                },
                "button",
            ))
            .id(fold_id),
        );

        let header = row(header_items)
            .pad(t.space.xs)
            .gap(t.space.xs)
            .align(Align::Center)
            .fill(header_bg)
            .id(header_id);

        let mut parts = vec![header];
        if !self.state.folded {
            parts.push(rule(t));
            parts.push(col([self.body]).pad(t.space.xs).align(Align::Stretch));
        }

        let el = col(parts)
            .radius(t.radius.panel)
            .fill(t.tone(Tone::Surface))
            .id(base)
            .animate_layout_spring(0.18, 0.86);

        RackGroupResponse { el, action }
    }
}

/// Renders a quiet borderless tonal drop zone for [`crate::DropTarget::NewGroup`].
///
/// Highlights cleanly with the accent tone when `active` (pointer hovering during a card drag).
#[must_use]
pub fn new_group_drop_zone(
    t: &Tokens,
    id: impl Into<Id>,
    label: impl Into<String>,
    active: bool,
    axis: Axis,
    accent: Ink,
) -> El {
    let accent_color = t.color.ink(accent);
    let fill = if active {
        t.tone(Tone::Raised).mix(accent_color, 0.22)
    } else {
        t.tone(Tone::Surface).mix(t.tone(Tone::Well), 0.35)
    };
    let ink = if active {
        t.tone(Tone::Ink)
    } else {
        t.tone(Tone::Dim)
    };
    let label_str = label.into();
    let mut el = row([ink_text(t, label_str.clone(), Type::Caption, Face::Head, ink).lines(1)])
        .align(Align::Center)
        .justify(Justify::Center)
        .pad(t.space.s)
        .radius(t.radius.panel)
        .fill(fill)
        .a11y(A11y::new(label_str, "region"))
        .id(id.into());
    el = match axis {
        Axis::X => el.min_w(t.size.control * 1.5),
        Axis::Y => el.min_h(t.size.control * 1.25),
    };
    if active {
        el = el.stroke(accent_color, t.stroke.regular);
    }
    el
}
