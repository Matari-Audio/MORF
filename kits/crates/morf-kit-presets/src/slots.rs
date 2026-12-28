//! Composable, zero-branding MORF 2 slot primitives for preset browsers.
//!
//! Every primitive composes `morf-kit`, `morf-kit-controls`, `morf-kit-entry`,
//! and `morf-kit-overlay` — zero raw drawing, zero hand-rolled button/input chrome.

use morf::prelude::*;
use morf_kit::{
    Emphasis, Face, Role, Skin, State, Symbol, Tokens, Tone, Type, activated, apply_surface,
    container, label, surface_toned,
};
use morf_kit_controls::{Variant, button};
use morf_kit_entry::{Commit, text_field};
use morf_kit_overlay::chevron;

use crate::model::{PresetDetailModel, PresetEntry, PreviewState};

/// A browser with fixed search and actions. Supply plain rows, including any
/// empty state. The kit owns the scroll region and keeps its ID stable across filters.
#[derive(Debug)]
#[must_use]
pub struct PresetPicker {
    list: Id,
    search: El,
    filters: Option<El>,
    results: Vec<El>,
    footer: Option<El>,
}

impl PresetPicker {
    pub fn new(list: impl Into<Id>, search: El, results: impl IntoIterator<Item = El>) -> Self {
        Self {
            list: list.into(),
            search,
            filters: None,
            results: results.into_iter().collect(),
            footer: None,
        }
    }

    pub fn filters(mut self, filters: El) -> Self {
        self.filters = Some(filters);
        self
    }

    pub fn footer(mut self, actions: El) -> Self {
        self.footer = Some(actions);
        self
    }

    /// Place inside a bounded host or pin to a trigger. The frame never exceeds the viewport.
    pub fn show(self, ui: &Ui, t: &Tokens) -> El {
        let size = ui.viewport().layout_size();
        let available = |extent: f32| (extent - t.space.l * 2.0).max(0.0);
        let mut items = vec![self.search.fixed()];
        if let Some(filters) = self.filters {
            items.push(
                row([filters.fixed()])
                    .scroll_x()
                    .fixed()
                    .id(self.list.join("filters")),
            );
        }
        items.push(
            col(self.results)
                .gap(t.space.xxs)
                .align(Align::Stretch)
                .pad((0.0, t.space.l, 0.0, 0.0))
                .scroll_y()
                .id(self.list)
                .grow(1.0)
                .min_h(0.0),
        );
        if let Some(footer) = self.footer {
            items.extend([morf_kit::rule(t), footer.fixed()]);
        }
        container::popover(t, items)
            .pad(t.space.l)
            .gap(t.space.m)
            .w(Len::Pct(100.0))
            .max_w(available(size.w).min(t.text.body * 32.0))
            .max_h(available(size.h).min(t.text.body * 36.0))
            .min_w(0.0)
            .min_h(0.0)
    }
}

/// Events emitted by [`header_bar`] in one frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HeaderBarEvents {
    pub prev: bool,
    pub toggle: bool,
    pub next: bool,
    pub save: bool,
    pub favorite: bool,
    pub init: bool,
    pub toggle_ab: bool,
}

/// Configuration for [`header_bar`].
pub struct HeaderBarSpec<'a> {
    pub prev_id: &'a str,
    pub trigger_id: &'a str,
    pub next_id: &'a str,
    pub save_id: Option<&'a str>,
    pub favorite_id: Option<&'a str>,
    pub init_id: Option<&'a str>,
    pub ab_id: Option<&'a str>,
    pub preset_name: &'a str,
    pub dirty: bool,
    pub favorite: bool,
    pub open: bool,
    pub active_slot_b: bool,
    pub width: Option<f32>,
    pub prev_content: Option<Box<El>>,
    pub next_content: Option<Box<El>>,
    pub trigger_tip: &'a str,
    pub save_tip: &'a str,
}

impl std::fmt::Debug for HeaderBarSpec<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeaderBarSpec")
            .field("trigger_id", &self.trigger_id)
            .field("preset_name", &self.preset_name)
            .field("dirty", &self.dirty)
            .field("open", &self.open)
            .finish()
    }
}

impl<'a> HeaderBarSpec<'a> {
    /// Minimal header bar spec with `< | Name ▾ | > | Save`.
    #[must_use]
    pub const fn new(
        prev_id: &'a str,
        trigger_id: &'a str,
        next_id: &'a str,
        preset_name: &'a str,
    ) -> Self {
        Self {
            prev_id,
            trigger_id,
            next_id,
            save_id: None,
            favorite_id: None,
            init_id: None,
            ab_id: None,
            preset_name,
            dirty: false,
            favorite: false,
            open: false,
            active_slot_b: false,
            width: None,
            prev_content: None,
            next_content: None,
            trigger_tip: "Open preset browser",
            save_tip: "Save preset",
        }
    }
}

/// Compact studio preset header bar: `< | [Preset Name * ▾] | > | [★] | [Save] | [Init] | [A/B]`.
#[must_use]
pub fn header_bar(ui: &mut Ui, t: &Tokens, spec: HeaderBarSpec<'_>) -> (El, HeaderBarEvents) {
    let mut prev_btn = button(ui, t, spec.prev_id, "Previous preset")
        .variant(Variant::Ghost)
        .tone(Tone::Dim)
        .inline();
    prev_btn = match spec.prev_content {
        Some(el) => prev_btn.content(*el),
        None => prev_btn.label("‹"),
    };
    let prev = prev_btn.clicked();

    let mut next_btn = button(ui, t, spec.next_id, "Next preset")
        .variant(Variant::Ghost)
        .tone(Tone::Dim)
        .inline();
    next_btn = match spec.next_content {
        Some(el) => next_btn.content(*el),
        None => next_btn.label("›"),
    };
    let next = next_btn.clicked();

    let trigger_hovered = ui.hovered(spec.trigger_id);
    let mut name_parts = vec![
        label(t, spec.preset_name)
            .ty(Type::Label)
            .face(Face::Body)
            .tone(Tone::Ink)
            .el()
            .lines(1)
            .clip()
            .min_w(0.0)
            .flex(1.0),
    ];
    if spec.dirty {
        name_parts.push(morf_kit::dot(t, Tone::Accent).fixed());
    }
    name_parts.push(
        chevron(
            spec.open,
            if spec.open {
                t.color.accent
            } else {
                t.color.dim
            },
        )
        .fixed(),
    );

    let trigger_skin = if spec.open {
        Skin::control(Emphasis::Tonal).state(State::SELECTED)
    } else {
        Skin::new(Role::Field).hover(if trigger_hovered { 1.0 } else { 0.0 })
    };
    let trigger_el = trigger_skin
        .apply(
            t,
            container::cells(t, name_parts)
                .align(Align::Center)
                .h(t.size.control)
                .pad(Padding::xy(t.space.s, 0.0)),
        )
        .grow(1.0)
        .basis(0.0)
        .control(A11y::new("Preset", "combobox").value(if spec.open {
            "expanded"
        } else {
            "collapsed"
        }))
        .id(spec.trigger_id);
    let toggle = activated(ui, spec.trigger_id);

    let mut parts = Vec::with_capacity(7);
    parts.push(prev_btn.el().tip("Previous preset"));
    parts.push(trigger_el.tip(spec.trigger_tip));
    parts.push(next_btn.el().tip("Next preset"));

    let mut favorite = false;
    if let Some(fav_id) = spec.favorite_id {
        let fav_btn = button(
            ui,
            t,
            fav_id,
            if spec.favorite {
                "Remove from favorites"
            } else {
                "Add to favorites"
            },
        )
        .label(if spec.favorite { "★" } else { "☆" })
        .ty(Type::Micro)
        .variant(Variant::Ghost)
        .tone(if spec.favorite {
            Tone::Accent
        } else {
            Tone::Dim
        })
        .inline();
        favorite = fav_btn.clicked();
        parts.push(fav_btn.el());
    }

    let mut save = false;
    if let Some(save_id) = spec.save_id {
        let save_btn = button(ui, t, save_id, "Save")
            .label("Save")
            .ty(Type::Micro)
            .variant(Variant::Soft)
            .tone(Tone::Ink)
            .inline();
        save = save_btn.clicked();
        parts.push(save_btn.el().tip(spec.save_tip));
    }

    let mut init = false;
    if let Some(init_id) = spec.init_id {
        let init_btn = button(ui, t, init_id, "Initialize preset")
            .label("Init")
            .ty(Type::Micro)
            .variant(Variant::Ghost)
            .tone(Tone::Dim)
            .inline();
        init = init_btn.clicked();
        parts.push(init_btn.el());
    }

    let mut toggle_ab = false;
    if let Some(ab_id) = spec.ab_id {
        let ab_btn = button(ui, t, ab_id, "Toggle A/B slot")
            .label(if spec.active_slot_b { "B" } else { "A" })
            .ty(Type::Micro)
            .variant(Variant::Soft)
            .tone(if spec.active_slot_b {
                Tone::Accent
            } else {
                Tone::Ink
            })
            .inline();
        toggle_ab = ab_btn.clicked();
        parts.push(ab_btn.el());
    }

    let mut bar = container::cells(t, parts).align(Align::Center).min_w(0.0);
    if let Some(w) = spec.width {
        bar = bar.w(w);
    }

    (
        bar,
        HeaderBarEvents {
            prev,
            toggle,
            next,
            save,
            favorite,
            init,
            toggle_ab,
        },
    )
}

/// Output from [`search_bar`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SearchBarEvents {
    pub changed: bool,
    pub submitted: bool,
    pub cleared: bool,
}

/// Live search field with automatic clear action button when non-empty.
#[must_use]
pub fn search_bar(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    query: &mut String,
    placeholder: &str,
) -> (El, SearchBarEvents) {
    let had_query = !query.is_empty();
    let mut field = text_field(id, query)
        .placeholder(placeholder)
        .commit(Commit::Immediate);
    if had_query {
        field = field.action(Symbol::Cross, "Clear search", String::clear);
    }
    let res = field.show(ui, t);
    let cleared = had_query && query.is_empty();
    (
        res.el.w(Len::Fill),
        SearchBarEvents {
            changed: res.changed || cleared,
            submitted: res.submitted,
            cleared,
        },
    )
}

/// One pill descriptor for [`category_pills`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryPill<'a> {
    pub label: &'a str,
    pub count: Option<usize>,
}

impl<'a> CategoryPill<'a> {
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self { label, count: None }
    }

    #[must_use]
    pub const fn with_count(mut self, count: usize) -> Self {
        self.count = Some(count);
        self
    }
}

/// Calm neutral category/shelf pill strip. Returns `(el, clicked_index)`.
#[must_use]
pub fn category_pills(
    ui: &mut Ui,
    t: &Tokens,
    id_prefix: &str,
    pills: &[CategoryPill<'_>],
    active: Option<usize>,
) -> (El, Option<usize>) {
    let mut clicked = None;
    let mut items = Vec::with_capacity(pills.len());
    for (idx, pill) in pills.iter().enumerate() {
        let selected = active == Some(idx);
        let id = format!("{id_prefix}/{idx}");
        let text = match pill.count {
            Some(n) => format!("{} ({n})", pill.label),
            None => pill.label.to_owned(),
        };
        let btn = button(ui, t, &id, pill.label)
            .label(text)
            .ty(Type::Micro)
            .variant(if selected {
                Variant::Soft
            } else {
                Variant::Ghost
            })
            .tone(if selected { Tone::Ink } else { Tone::Dim })
            .inline();
        if btn.clicked() {
            clicked = Some(idx);
        }
        items.push(btn.el());
    }
    (container::strip(t, items), clicked)
}

/// Events emitted by [`preset_row`] in one frame.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PresetRowEvents {
    pub clicked: bool,
    pub double_clicked: bool,
    pub toggle_favorite: bool,
    pub rename: bool,
    pub delete: bool,
}

/// Configuration for [`preset_row`].
pub struct PresetRowSpec<'a> {
    pub row_id: &'a str,
    pub fav_id: Option<&'a str>,
    pub rename_id: Option<&'a str>,
    pub delete_id: Option<&'a str>,
    pub name: &'a str,
    pub meta_badge: &'a str,
    pub active: bool,
    pub highlighted: bool,
    pub favorite: bool,
    pub delete_armed: bool,
    pub row_height: Option<f32>,
    pub star_width: Option<f32>,
    pub star_content: Option<Box<El>>,
}

impl std::fmt::Debug for PresetRowSpec<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PresetRowSpec")
            .field("row_id", &self.row_id)
            .field("name", &self.name)
            .field("active", &self.active)
            .field("favorite", &self.favorite)
            .finish()
    }
}

/// Composable single-line preset row with optional star toggle, badge, and inline
/// Rename / 2-click Delete buttons.
#[must_use]
pub fn preset_row(ui: &mut Ui, t: &Tokens, spec: PresetRowSpec<'_>) -> (El, PresetRowEvents) {
    let hovered = ui.hovered(spec.row_id);
    let mut toggle_favorite = false;
    let mut rename = false;
    let mut delete = false;
    let mut parts = Vec::with_capacity(5);

    if let Some(fav_id) = spec.fav_id {
        let mut fav_btn = button(ui, t, fav_id, if spec.favorite { "Unstar" } else { "Star" })
            .variant(Variant::Ghost)
            .tone(if spec.favorite {
                Tone::Accent
            } else {
                Tone::Dim
            })
            .inline();
        fav_btn = match spec.star_content {
            Some(el) => fav_btn.content(*el),
            None => fav_btn
                .label(if spec.favorite { "★" } else { "☆" })
                .ty(Type::Micro),
        };
        toggle_favorite = fav_btn.clicked();
        let mut fav_el = fav_btn.el().shrink(0.0);
        if let Some(w) = spec.star_width {
            fav_el = fav_el.w(w);
        }
        parts.push(fav_el);
    }

    parts.push(
        label(t, spec.name)
            .ty(Type::Caption)
            .face(if spec.active { Face::Head } else { Face::Body })
            .tone(if spec.active { Tone::Accent } else { Tone::Ink })
            .el()
            .lines(1)
            .min_w(0.0)
            .clip()
            .grow(1.0)
            .basis(0.0),
    );

    if !spec.meta_badge.is_empty() && !spec.delete_armed {
        parts.push(
            label(t, spec.meta_badge)
                .ty(Type::Micro)
                .tone(Tone::Dim)
                .el()
                .lines(1)
                .max_w(t.text.body * 8.0)
                .clip()
                .tip(spec.meta_badge),
        );
    }

    if let Some(ren_id) = spec.rename_id {
        let ren_btn = button(ui, t, ren_id, "Rename")
            .label("Ren")
            .ty(Type::Micro)
            .variant(Variant::Ghost)
            .tone(Tone::Dim)
            .inline();
        rename = ren_btn.clicked();
        parts.push(ren_btn.el().shrink(0.0));
    }

    if let Some(del_id) = spec.delete_id {
        let del_label = if spec.delete_armed { "Delete?" } else { "Del" };
        let del_btn = button(ui, t, del_id, del_label)
            .label(del_label)
            .ty(Type::Micro)
            .variant(if spec.delete_armed {
                Variant::Solid
            } else {
                Variant::Ghost
            })
            .tone(if spec.delete_armed {
                Tone::Danger
            } else {
                Tone::Dim
            })
            .inline();
        delete = del_btn.clicked();
        parts.push(del_btn.el().shrink(0.0));
    }

    let sub_action = toggle_favorite || rename || delete;
    let clicked = !sub_action && activated(ui, spec.row_id);
    let double_clicked = !sub_action && ui.double_click(spec.row_id);

    let row_h = spec.row_height.unwrap_or(t.size.control);
    let row_body = container::strip_nowrap(t, parts)
        .h(row_h)
        .pad(Padding::xy(t.space.s, 0.0));
    let el = if spec.delete_armed {
        let surf = surface_toned(
            t,
            Role::Control,
            Role::Inset,
            Emphasis::Tonal,
            State::SELECTED,
            0.0,
            0.0,
            Some(Tone::Danger),
        );
        apply_surface(row_body, &surf)
    } else {
        // Loaded state uses heading ink. Keep keyboard focus distinct while auditioning.
        let sel = spec.highlighted;
        Skin::control(if sel {
            Emphasis::Tonal
        } else {
            Emphasis::Quiet
        })
        .state(if sel { State::SELECTED } else { State::NONE })
        .hover(if hovered { 1.0 } else { 0.0 })
        .apply(t, row_body)
    }
    .clip()
    .w(Len::Fill)
    .tip(spec.name)
    .control(A11y::new(spec.name, "option"))
    .id(spec.row_id);

    (
        el,
        PresetRowEvents {
            clicked,
            double_clicked,
            toggle_favorite,
            rename,
            delete,
        },
    )
}

/// Configuration for [`inline_name_form`].
#[derive(Debug, Clone, Copy)]
pub struct InlineNameFormSpec<'a> {
    pub input_id: &'a str,
    pub submit_id: &'a str,
    pub cancel_id: &'a str,
    pub title: &'a str,
    pub submit_label: &'a str,
    pub placeholder: &'a str,
}

/// Events emitted by [`inline_name_form`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct InlineFormEvents {
    pub submitted: bool,
    pub cancelled: bool,
    pub changed: bool,
}

/// Reusable inline Save / Rename form (`title` + `text_field` + Cancel + Submit).
#[must_use]
pub fn inline_name_form(
    ui: &mut Ui,
    t: &Tokens,
    spec: InlineNameFormSpec<'_>,
    value: &mut String,
) -> (El, InlineFormEvents) {
    let res = text_field(spec.input_id, value)
        .placeholder(spec.placeholder)
        .show(ui, t);
    let cancel_btn = button(ui, t, spec.cancel_id, "Cancel")
        .label("Cancel")
        .ty(Type::Micro)
        .variant(Variant::Ghost)
        .tone(Tone::Dim)
        .inline();
    let submit_btn = button(ui, t, spec.submit_id, spec.submit_label)
        .label(spec.submit_label)
        .ty(Type::Micro)
        .variant(Variant::Solid)
        .tone(Tone::Accent)
        .inline();

    let submitted = submit_btn.clicked() || res.submitted;
    let cancelled = cancel_btn.clicked();

    let el = container::group(
        t,
        [
            label(t, spec.title)
                .ty(Type::Micro)
                .face(Face::Head)
                .tone(Tone::Dim)
                .el(),
            container::strip_nowrap(
                t,
                [
                    res.el.grow(1.0).basis(0.0),
                    cancel_btn.el(),
                    submit_btn.el(),
                ],
            )
            .w(Len::Fill),
        ],
    )
    .w(Len::Fill);

    (
        el,
        InlineFormEvents {
            submitted,
            cancelled,
            changed: res.changed,
        },
    )
}

/// Events emitted by [`footer_bar`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FooterBarEvents {
    pub save: bool,
    pub cancel: bool,
    pub keep: bool,
}

/// Standard browser footer: `[+ Save]   [Cancel] [Keep]`.
#[must_use]
pub fn footer_bar(
    ui: &mut Ui,
    t: &Tokens,
    save_id: &str,
    cancel_id: &str,
    keep_id: &str,
) -> (El, FooterBarEvents) {
    let save_btn = button(ui, t, save_id, "Save to User")
        .label("+ Save")
        .ty(Type::Micro)
        .variant(Variant::Soft)
        .tone(Tone::Accent)
        .inline();
    let cancel_btn = button(ui, t, cancel_id, "Cancel")
        .label("Cancel")
        .ty(Type::Micro)
        .variant(Variant::Ghost)
        .tone(Tone::Dim)
        .inline();
    let keep_btn = button(ui, t, keep_id, "Keep")
        .label("Keep")
        .ty(Type::Micro)
        .variant(Variant::Solid)
        .tone(Tone::Accent)
        .inline();

    let events = FooterBarEvents {
        save: save_btn.clicked(),
        cancel: cancel_btn.clicked(),
        keep: keep_btn.clicked(),
    };
    let el = container::strip_nowrap(t, [save_btn.el(), spacer(), cancel_btn.el(), keep_btn.el()])
        .w(Len::Fill);
    (el, events)
}

/// Centered empty-state message inside a preset list.
#[must_use]
pub fn empty_state(t: &Tokens, message: &str) -> El {
    col![
        label(t, message)
            .ty(Type::Caption)
            .tone(Tone::Dim)
            .el()
            .text_align(TextAlign::Center)
    ]
    .pad(t.space.l)
    .align(Align::Center)
    .w(Len::Fill)
}

/// Actions emitted by [`preset_detail_pane`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailAction {
    TogglePreview(String),
    ToggleTag(String),
    Rename(String),
    Delete(String),
    Reveal(String),
}

/// Compact metadata detail pane for a selected [`PresetDetailModel`].
///
/// Renders preset title, category/author/notes, clickable tag pills that toggle
/// `active_tags`, and optional preview/action controls.
#[must_use]
pub fn preset_detail_pane(
    ui: &mut Ui,
    t: &Tokens,
    root_id: &str,
    model: &PresetDetailModel<'_>,
    active_tags: &mut Vec<String>,
    show_actions: bool,
) -> (El, Option<DetailAction>) {
    let item = model.item;
    let mut action = None;
    let mut rows = Vec::with_capacity(8);

    rows.push(
        label(t, &item.name)
            .ty(Type::Title)
            .face(Face::Head)
            .tone(Tone::Ink)
            .el()
            .clip()
            .w(Len::Fill),
    );

    let meta = format_item_meta(item);
    if !meta.is_empty() {
        rows.push(label(t, meta).ty(Type::Caption).tone(Tone::Dim).el());
    }

    if !item.description.is_empty() {
        rows.push(
            label(t, &item.description)
                .ty(Type::Caption)
                .tone(Tone::Ink)
                .el()
                .w(Len::Fill),
        );
    }

    if !item.notes.is_empty() {
        rows.push(
            label(t, &item.notes)
                .ty(Type::Caption)
                .tone(Tone::Dim)
                .el()
                .w(Len::Fill),
        );
    }

    if !item.tags.is_empty() {
        let mut tag_els = Vec::with_capacity(item.tags.len());
        for (i, tag) in item.tags.iter().enumerate() {
            let active = active_tags.iter().any(|at| at.eq_ignore_ascii_case(tag));
            let id = format!("{root_id}.tag.{i}");
            let btn = button(ui, t, &id, tag)
                .label(tag)
                .ty(Type::Micro)
                .variant(if active {
                    Variant::Soft
                } else {
                    Variant::Ghost
                })
                .tone(if active { Tone::Ink } else { Tone::Dim })
                .inline();
            if btn.clicked() {
                if let Some(pos) = active_tags
                    .iter()
                    .position(|at| at.eq_ignore_ascii_case(tag))
                {
                    active_tags.remove(pos);
                } else {
                    active_tags.push(tag.clone());
                }
                action = Some(DetailAction::ToggleTag(tag.clone()));
            }
            tag_els.push(btn.el());
        }
        rows.push(container::strip(t, tag_els).w(Len::Fill));
    }

    if show_actions {
        let mut btns = Vec::new();
        let preview_label = match &model.preview {
            PreviewState::Playing { id, .. } if id == &item.id => "Stop",
            PreviewState::Loading { id } if id == &item.id => "Loading…",
            _ => "Preview",
        };
        let pv = button(ui, t, format!("{root_id}.preview"), preview_label)
            .label(preview_label)
            .ty(Type::Micro)
            .variant(Variant::Soft)
            .tone(Tone::Ink)
            .inline();
        if pv.clicked() {
            action = Some(DetailAction::TogglePreview(item.id.clone()));
        }
        btns.push(pv.el());

        if model.allow_rename {
            let ren = button(ui, t, format!("{root_id}.rename"), "Rename")
                .label("Rename")
                .ty(Type::Micro)
                .variant(Variant::Ghost)
                .tone(Tone::Dim)
                .inline();
            if ren.clicked() {
                action = Some(DetailAction::Rename(item.id.clone()));
            }
            btns.push(ren.el());
        }
        if model.allow_delete {
            let del = button(ui, t, format!("{root_id}.delete"), "Delete")
                .label("Delete")
                .ty(Type::Micro)
                .variant(Variant::Ghost)
                .tone(Tone::Danger)
                .inline();
            if del.clicked() {
                action = Some(DetailAction::Delete(item.id.clone()));
            }
            btns.push(del.el());
        }
        if model.allow_reveal {
            let rev = button(ui, t, format!("{root_id}.reveal"), "Reveal")
                .label("Reveal")
                .ty(Type::Micro)
                .variant(Variant::Ghost)
                .tone(Tone::Dim)
                .inline();
            if rev.clicked() {
                action = Some(DetailAction::Reveal(item.id.clone()));
            }
            btns.push(rev.el());
        }
        rows.push(container::strip(t, btns).w(Len::Fill));
    }

    (container::group(t, rows).w(Len::Fill).id(root_id), action)
}

fn format_item_meta(item: &PresetEntry) -> String {
    let mut parts = Vec::with_capacity(3);
    if !item.folder.is_empty() {
        parts.push(item.folder.as_str());
    }
    if !item.author.is_empty() {
        parts.push(item.author.as_str());
    }
    if item.is_user {
        parts.push("User");
    }
    parts.join(" · ")
}
