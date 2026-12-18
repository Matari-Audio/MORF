//! Composable native MORF 2 preset browser supporting shelves, folder navigation, search
//! filtering, 2-click delete confirmation, inline Save As, audition banners, and plugin-injected
//! preview visuals via `card_slot`.

use std::collections::BTreeSet;

use morf::Ui;
use morf::prelude::{A11y, Align, Cursor, El, Len, col, row, spacer};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, press};

use crate::{
    ButtonStyle, escape_pressed, hrule, preset_button, preset_chip, preset_text_input, vrule,
};

const MAX_QUERY_LEN: usize = 64;
const MAX_PRESET_NAME_LEN: usize = 64;

/// A single preset entry displayed in [`preset_browser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetItem {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub author: Option<String>,
    pub tags: Vec<String>,
    pub is_user: bool,
    pub is_favorite: bool,
}

impl PresetItem {
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>, folder: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            folder: folder.into(),
            author: None,
            tags: Vec::new(),
            is_user: false,
            is_favorite: false,
        }
    }
}

/// Top-level shelf filter for [`preset_browser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PresetShelf {
    #[default]
    All,
    Factory,
    User,
    Favorites,
}

impl PresetShelf {
    const ALL: [Self; 4] = [Self::All, Self::Factory, Self::User, Self::Favorites];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Factory => "Factory",
            Self::User => "User",
            Self::Favorites => "Favorites",
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Factory => "factory",
            Self::User => "user",
            Self::Favorites => "favorites",
        }
    }

    #[must_use]
    pub const fn matches(self, item: &PresetItem) -> bool {
        match self {
            Self::All => true,
            Self::Factory => !item.is_user,
            Self::User => item.is_user,
            Self::Favorites => item.is_favorite,
        }
    }
}

/// Layout presentation mode for [`preset_browser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BrowserMode {
    #[default]
    CascadingPopover,
    FullSheet,
}

/// Persistent UI state owned by the host between frames.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresetBrowserUiState {
    pub shelf: PresetShelf,
    pub search_query: String,
    pub active_folder: Option<String>,
    pub delete_arm_id: Option<String>,
    pub save_buffer: String,
    pub save_open: bool,
    pub auditioning: bool,
}

/// Configuration for [`preset_browser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetBrowserSpec<'a> {
    pub id: &'a str,
    pub mode: BrowserMode,
    pub presets: &'a [PresetItem],
    pub active_id: Option<&'a str>,
    pub title: &'a str,
    pub allow_save: bool,
    pub allow_delete: bool,
}

impl<'a> PresetBrowserSpec<'a> {
    #[must_use]
    pub const fn new(id: &'a str, presets: &'a [PresetItem]) -> Self {
        Self {
            id,
            mode: BrowserMode::CascadingPopover,
            presets,
            active_id: None,
            title: "Presets",
            allow_save: true,
            allow_delete: true,
        }
    }
}

/// Actions emitted by [`preset_browser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetBrowserAction {
    Select(String),
    ToggleFavorite(String),
    SaveAs(String),
    Delete(String),
    KeepAudition,
    CancelAudition,
    Close,
}

/// Collect sorted unique folder names visible under `shelf`.
#[must_use]
pub fn collect_folders(presets: &[PresetItem], shelf: PresetShelf) -> Vec<String> {
    let mut folders = BTreeSet::new();
    for item in presets {
        if shelf.matches(item) && !item.folder.is_empty() {
            folders.insert(item.folder.clone());
        }
    }
    folders.into_iter().collect()
}

/// Filter `presets` by `shelf`, optional `folder`, and case-insensitive substring `query`
/// (matched against name, folder, author, and tags).
#[must_use]
pub fn filter_presets<'a>(
    presets: &'a [PresetItem],
    shelf: PresetShelf,
    folder: Option<&str>,
    query: &str,
) -> Vec<&'a PresetItem> {
    let q = query.trim().to_ascii_lowercase();
    presets
        .iter()
        .filter(|item| {
            if !shelf.matches(item) {
                return false;
            }
            if let Some(f) = folder
                && item.folder != f
            {
                return false;
            }
            if q.is_empty() {
                return true;
            }
            item.name.to_ascii_lowercase().contains(&q)
                || item.folder.to_ascii_lowercase().contains(&q)
                || item
                    .author
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(&q))
                || item
                    .tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(&q))
        })
        .collect()
}

/// Render the preset browser and return its element plus any triggered action.
///
/// `card_slot` lets each plugin inject its own preview visual (e.g. waveform thumbnail,
/// oscillator cycle, modal icon) into each preset card without re-implementing shelves,
/// filtering, CRUD, or audition banners.
pub fn preset_browser<F>(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    spec: &PresetBrowserSpec<'_>,
    mut card_slot: F,
) -> (El, Option<PresetBrowserAction>)
where
    F: FnMut(&mut Ui, &PresetItem) -> Option<El>,
{
    let mut action: Option<PresetBrowserAction> = None;

    if escape_pressed(ui) {
        if state.save_open {
            state.save_open = false;
        } else if state.delete_arm_id.is_some() {
            state.delete_arm_id = None;
        } else {
            action = Some(PresetBrowserAction::Close);
        }
    }

    let folders = collect_folders(spec.presets, state.shelf);
    if let Some(ref active_folder) = state.active_folder
        && !folders.iter().any(|f| f == active_folder)
    {
        state.active_folder = None;
    }

    let filtered = filter_presets(
        spec.presets,
        state.shelf,
        state.active_folder.as_deref(),
        &state.search_query,
    );

    let mut sections: Vec<El> = Vec::with_capacity(6);

    // 1. Top bar: title, count, Save As toggle, Close.
    let (top_bar, top_act) = build_top_bar(ui, t, state, spec, filtered.len());
    if let Some(a) = top_act {
        action = Some(a);
    }
    sections.push(top_bar);

    // 2. Audition banner (when auditioning).
    if state.auditioning {
        let (banner, aud_act) = build_audition_banner(ui, t, spec.id);
        if let Some(a) = aud_act {
            action = Some(a);
        }
        sections.push(banner);
    }

    // 3. Inline Save As / Rename bar (when open).
    if state.save_open && spec.allow_save {
        let (save_bar, save_act) = build_save_bar(ui, t, state, spec.id);
        if let Some(a) = save_act {
            action = Some(a);
        }
        sections.push(save_bar);
    }

    // 4. Shelf chips + search input.
    sections.push(build_filter_bar(ui, t, state, spec.id));
    sections.push(hrule(t));

    // 5. Two-pane body: folder rail + preset list.
    let folder_rail = build_folder_rail(ui, t, state, spec.id, &folders);
    let (list_pane, list_act) = build_preset_list(ui, t, state, spec, &filtered, &mut card_slot);
    if let Some(a) = list_act {
        action = Some(a);
    }

    let body = row([folder_rail, vrule(t), list_pane])
        .gap(t.space.xs)
        .align(Align::Stretch)
        .min_h(0.0)
        .grow(1.0);
    sections.push(body);

    let mut root = col(sections)
        .gap(t.space.xs)
        .align(Align::Stretch)
        .pad(t.space.s)
        .radius(t.radius.panel)
        .fill(t.tone(Tone::Raised))
        .stroke(t.tone(Tone::Hairline), t.stroke.hairline)
        .id(spec.id);

    root = match spec.mode {
        BrowserMode::CascadingPopover => root.min_w(420.0).min_h(280.0),
        BrowserMode::FullSheet => root.w(Len::Fill).h(Len::Fill),
    };

    (root, action)
}

fn build_top_bar(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    spec: &PresetBrowserSpec<'_>,
    visible_count: usize,
) -> (El, Option<PresetBrowserAction>) {
    let mut action = None;
    let count_text = format!("{visible_count} / {}", spec.presets.len());

    let mut items = vec![
        ink_text(t, spec.title, Type::Title, Face::Head, t.tone(Tone::Ink)).lines(1),
        ink_text(t, &count_text, Type::Caption, Face::Mono, t.tone(Tone::Dim)).lines(1),
        spacer(),
    ];

    if spec.allow_save {
        let save_toggle_id = format!("{}.save_toggle", spec.id);
        let style = if state.save_open {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Neutral
        };
        let (btn, hit) = preset_button(
            ui,
            t,
            &save_toggle_id,
            "Save As",
            "Open save preset bar",
            style,
        );
        if hit {
            state.save_open = !state.save_open;
            state.delete_arm_id = None;
        }
        items.push(btn);
    }

    let close_id = format!("{}.close", spec.id);
    let (close_btn, close_hit) = preset_button(
        ui,
        t,
        &close_id,
        "Close",
        "Close preset browser",
        ButtonStyle::Ghost,
    );
    if close_hit {
        action = Some(PresetBrowserAction::Close);
    }
    items.push(close_btn);

    (row(items).gap(t.space.xs).align(Align::Center), action)
}

fn build_audition_banner(
    ui: &mut Ui,
    t: &Tokens,
    root_id: &str,
) -> (El, Option<PresetBrowserAction>) {
    let mut action = None;
    let keep_id = format!("{root_id}.audition_keep");
    let cancel_id = format!("{root_id}.audition_cancel");

    let (keep_btn, keep_hit) = preset_button(
        ui,
        t,
        &keep_id,
        "Keep",
        "Keep auditioned preset",
        ButtonStyle::Primary,
    );
    if keep_hit {
        action = Some(PresetBrowserAction::KeepAudition);
    }

    let (cancel_btn, cancel_hit) = preset_button(
        ui,
        t,
        &cancel_id,
        "Revert",
        "Cancel audition and revert",
        ButtonStyle::Neutral,
    );
    if cancel_hit {
        action = Some(PresetBrowserAction::CancelAudition);
    }

    let banner = row([
        ink_text(
            t,
            "Auditioning preset",
            Type::Label,
            Face::Body,
            t.tone(Tone::Ink),
        )
        .lines(1),
        spacer(),
        cancel_btn,
        keep_btn,
    ])
    .gap(t.space.xs)
    .align(Align::Center)
    .pad((t.space.s, t.space.xxs))
    .radius(t.radius.control)
    .fill(t.tone(Tone::Surface))
    .stroke(t.tone(Tone::Accent), t.stroke.hairline)
    .id(format!("{root_id}.audition_banner"));

    (banner, action)
}

fn build_save_bar(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    root_id: &str,
) -> (El, Option<PresetBrowserAction>) {
    let mut action = None;
    let input_id = format!("{root_id}.save_input");
    let confirm_id = format!("{root_id}.save_confirm");
    let cancel_id = format!("{root_id}.save_cancel");

    let (input_el, res) = preset_text_input(
        ui,
        t,
        &input_id,
        &mut state.save_buffer,
        "Preset name...",
        MAX_PRESET_NAME_LEN,
    );

    let (confirm_btn, confirm_hit) = preset_button(
        ui,
        t,
        &confirm_id,
        "Save",
        "Confirm save preset",
        ButtonStyle::Primary,
    );
    let (cancel_btn, cancel_hit) = preset_button(
        ui,
        t,
        &cancel_id,
        "Cancel",
        "Cancel save preset",
        ButtonStyle::Ghost,
    );

    if confirm_hit || res.submitted {
        let trimmed = state.save_buffer.trim().to_owned();
        if !trimmed.is_empty() {
            action = Some(PresetBrowserAction::SaveAs(trimmed));
            state.save_buffer.clear();
            state.save_open = false;
        }
    } else if cancel_hit {
        state.save_open = false;
    }

    let bar = row([input_el, confirm_btn, cancel_btn])
        .gap(t.space.xs)
        .align(Align::Center)
        .pad((t.space.xs, t.space.xxs))
        .radius(t.radius.control)
        .fill(t.tone(Tone::Surface))
        .id(format!("{root_id}.save_bar"));

    (bar, action)
}

fn build_filter_bar(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    root_id: &str,
) -> El {
    let mut shelf_els = Vec::with_capacity(PresetShelf::ALL.len());
    for shelf in PresetShelf::ALL {
        let sid = format!("{root_id}.shelf.{}", shelf.slug());
        let (chip, hit) = preset_chip(ui, t, &sid, shelf.label(), state.shelf == shelf);
        if hit && state.shelf != shelf {
            state.shelf = shelf;
            state.delete_arm_id = None;
        }
        shelf_els.push(chip);
    }

    let search_id = format!("{root_id}.search");
    let (search_el, search_res) = preset_text_input(
        ui,
        t,
        &search_id,
        &mut state.search_query,
        "Search presets...",
        MAX_QUERY_LEN,
    );
    if search_res.changed {
        state.delete_arm_id = None;
    }

    let mut items = vec![
        row(shelf_els).gap(t.space.xxs).align(Align::Center),
        search_el,
    ];
    if !state.search_query.is_empty() {
        let clear_id = format!("{root_id}.search_clear");
        let (clear_btn, clear_hit) = preset_button(
            ui,
            t,
            &clear_id,
            "Clear",
            "Clear search query",
            ButtonStyle::Ghost,
        );
        if clear_hit {
            state.search_query.clear();
            state.delete_arm_id = None;
        }
        items.push(clear_btn);
    }

    row(items).gap(t.space.xs).align(Align::Center)
}

fn build_folder_rail(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    root_id: &str,
    folders: &[String],
) -> El {
    let mut rows = Vec::with_capacity(folders.len() + 1);

    let all_id = format!("{root_id}.folder.all");
    let (all_el, all_hit) =
        folder_item(ui, t, &all_id, "All Folders", state.active_folder.is_none());
    if all_hit {
        state.active_folder = None;
        state.delete_arm_id = None;
    }
    rows.push(all_el);

    for (idx, folder) in folders.iter().enumerate() {
        let fid = format!("{root_id}.folder.{idx}");
        let selected = state.active_folder.as_deref() == Some(folder.as_str());
        let (el, hit) = folder_item(ui, t, &fid, folder, selected);
        if hit {
            state.active_folder = Some(folder.clone());
            state.delete_arm_id = None;
        }
        rows.push(el);
    }

    col(rows)
        .gap(t.space.hair)
        .align(Align::Stretch)
        .w(128.0)
        .min_h(0.0)
        .scroll()
        .id(format!("{root_id}.folders"))
}

fn folder_item(ui: &mut Ui, t: &Tokens, id: &str, label: &str, selected: bool) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let (fill, ink) = if selected {
        (t.tone(Tone::Accent), t.tone(Tone::OnAccent))
    } else {
        (
            t.tone(Tone::Surface).mix(t.tone(Tone::Field), h),
            t.tone(Tone::Ink),
        )
    };
    let el = row([ink_text(t, label, Type::Label, Face::Body, ink)
        .lines(1)
        .min_w(0.0)
        .grow(1.0)])
    .align(Align::Center)
    .h(t.size.control)
    .pad((t.space.s, 0.0))
    .radius(t.radius.control)
    .fill(fill)
    .cursor(Cursor::Pointer)
    .a11y(A11y::new(label, "option"))
    .focusable()
    .id(id);
    (el, clicked)
}

fn build_preset_list<F>(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    spec: &PresetBrowserSpec<'_>,
    filtered: &[&PresetItem],
    card_slot: &mut F,
) -> (El, Option<PresetBrowserAction>)
where
    F: FnMut(&mut Ui, &PresetItem) -> Option<El>,
{
    let mut action: Option<PresetBrowserAction> = None;

    if filtered.is_empty() {
        let empty = col([ink_text(
            t,
            "No matching presets",
            Type::Body,
            Face::Body,
            t.tone(Tone::Dim),
        )
        .lines(1)])
        .align(Align::Center)
        .pad(t.space.l)
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .id(format!("{}.empty", spec.id));
        return (empty, None);
    }

    let mut cards = Vec::with_capacity(filtered.len());
    for item in filtered {
        let is_active = spec.active_id == Some(item.id.as_str());
        let is_armed = state.delete_arm_id.as_deref() == Some(item.id.as_str());

        let select_id = format!("{}.item.{}", spec.id, item.id);
        let fav_id = format!("{}.fav.{}", spec.id, item.id);
        let del_id = format!("{}.del.{}", spec.id, item.id);

        let select_hit = activated(ui, &select_id);
        let h = hover(ui, t, &select_id);
        let p = press(ui, t, &select_id);

        if select_hit {
            state.delete_arm_id = None;
            action = Some(PresetBrowserAction::Select(item.id.clone()));
        }

        let (fav_el, fav_hit) = preset_button(
            ui,
            t,
            &fav_id,
            if item.is_favorite { "★" } else { "☆" },
            "Toggle favorite",
            if item.is_favorite {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Ghost
            },
        );
        if fav_hit {
            state.delete_arm_id = None;
            action = Some(PresetBrowserAction::ToggleFavorite(item.id.clone()));
        }

        let del_el = if item.is_user && spec.allow_delete {
            let (label, style) = if is_armed {
                ("Confirm?", ButtonStyle::Danger)
            } else {
                ("Del", ButtonStyle::Ghost)
            };
            let (btn, del_hit) = preset_button(ui, t, &del_id, label, "Delete preset", style);
            if del_hit {
                if is_armed {
                    state.delete_arm_id = None;
                    action = Some(PresetBrowserAction::Delete(item.id.clone()));
                } else {
                    state.delete_arm_id = Some(item.id.clone());
                }
            }
            Some(btn)
        } else {
            None
        };

        let meta = format_item_meta(item);
        let mut text_col = vec![
            ink_text(
                t,
                &item.name,
                Type::Label,
                Face::Body,
                t.tone(if is_active { Tone::Accent } else { Tone::Ink }),
            )
            .lines(1)
            .min_w(0.0),
        ];
        if !meta.is_empty() {
            text_col.push(
                ink_text(t, &meta, Type::Caption, Face::Body, t.tone(Tone::Dim))
                    .lines(1)
                    .min_w(0.0),
            );
        }

        let mut select_children = Vec::with_capacity(2);
        if let Some(preview) = card_slot(ui, item) {
            select_children.push(preview);
        }
        select_children.push(
            col(text_col)
                .gap(t.space.hair)
                .align(Align::Start)
                .min_w(0.0)
                .grow(1.0),
        );

        let base_fill = if is_active {
            t.tone(Tone::Surface).mix(t.tone(Tone::Accent), 0.14)
        } else {
            t.tone(Tone::Surface)
        };
        let fill = base_fill
            .mix(t.tone(Tone::Field), h * 0.65)
            .mix(t.tone(Tone::Well), p * 0.2);

        let select_el = row(select_children)
            .gap(t.space.s)
            .align(Align::Center)
            .min_w(0.0)
            .grow(1.0)
            .pad((t.space.s, t.space.xs))
            .radius(t.radius.control)
            .fill(fill)
            .cursor(Cursor::Pointer)
            .a11y(A11y::new(&item.name, "option"))
            .focusable()
            .id(&select_id);

        let mut card_children = vec![select_el, fav_el];
        if let Some(btn) = del_el {
            card_children.push(btn);
        }

        let mut card = row(card_children)
            .gap(t.space.xs)
            .align(Align::Center)
            .pad((t.space.xxs, t.space.xxs))
            .radius(t.radius.control)
            .fill(t.tone(Tone::Surface));
        if is_active {
            card = card.stroke(t.tone(Tone::Accent), t.stroke.hairline);
        }
        cards.push(card);
    }

    let list = col(cards)
        .gap(t.space.xs)
        .align(Align::Stretch)
        .min_w(0.0)
        .min_h(0.0)
        .grow(1.0)
        .scroll()
        .id(format!("{}.list", spec.id));

    (list, action)
}

fn format_item_meta(item: &PresetItem) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if !item.folder.is_empty() {
        parts.push(item.folder.as_str());
    }
    if let Some(author) = item.author.as_deref()
        && !author.is_empty()
    {
        parts.push(author);
    }
    let mut out = parts.join(" · ");
    if !item.tags.is_empty() {
        if !out.is_empty() {
            out.push_str(" · ");
        }
        out.push_str(&item.tags.join(", "));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Input, block};
    use morf_kit::testing::{Bench, centre};

    fn sample_presets() -> Vec<PresetItem> {
        vec![
            PresetItem {
                id: "f1".into(),
                name: "Punch Kick".into(),
                folder: "Kicks".into(),
                author: Some("Factory".into()),
                tags: vec!["sub".into(), "punch".into()],
                is_user: false,
                is_favorite: true,
            },
            PresetItem {
                id: "f2".into(),
                name: "Glass Bell".into(),
                folder: "Mallet".into(),
                author: Some("Factory".into()),
                tags: vec!["bright".into()],
                is_user: false,
                is_favorite: false,
            },
            PresetItem {
                id: "u1".into(),
                name: "My Deep Sub".into(),
                folder: "Kicks".into(),
                author: Some("Me".into()),
                tags: vec!["club".into()],
                is_user: true,
                is_favorite: true,
            },
            PresetItem {
                id: "u2".into(),
                name: "Warm Pad".into(),
                folder: "Pads".into(),
                author: None,
                tags: vec!["analog".into()],
                is_user: true,
                is_favorite: false,
            },
        ]
    }

    #[test]
    fn filter_presets_handles_shelf_folder_and_query() {
        let presets = sample_presets();

        assert_eq!(
            filter_presets(&presets, PresetShelf::All, None, "").len(),
            4
        );
        assert_eq!(
            filter_presets(&presets, PresetShelf::Factory, None, "").len(),
            2
        );
        assert_eq!(
            filter_presets(&presets, PresetShelf::User, None, "").len(),
            2
        );
        assert_eq!(
            filter_presets(&presets, PresetShelf::Favorites, None, "").len(),
            2
        );

        let kicks = filter_presets(&presets, PresetShelf::All, Some("Kicks"), "");
        assert_eq!(kicks.len(), 2);

        let by_tag = filter_presets(&presets, PresetShelf::All, None, "ANALOG");
        assert_eq!(by_tag.len(), 1);
        assert_eq!(by_tag[0].id, "u2");

        let by_author = filter_presets(&presets, PresetShelf::User, None, "me");
        assert_eq!(by_author.len(), 1);
        assert_eq!(by_author[0].id, "u1");

        assert_eq!(
            collect_folders(&presets, PresetShelf::User),
            vec!["Kicks".to_owned(), "Pads".to_owned()]
        );
    }

    #[test]
    fn delete_requires_two_click_confirmation_and_rearms_safely() {
        let tokens = Tokens::default();
        let presets = sample_presets();
        let spec = PresetBrowserSpec::new("br", &presets);
        let mut state = PresetBrowserUiState::default();
        let mut bench = Bench::new((640.0, 420.0));
        let mut last_action: Option<PresetBrowserAction> = None;

        let step = |ui: &mut Ui,
                    state: &mut PresetBrowserUiState,
                    last: &mut Option<PresetBrowserAction>| {
            let (el, act) = preset_browser(ui, &tokens, state, &spec, |_, _| None);
            *last = act;
            el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });

        // Factory preset has no delete button.
        assert!(bench.ui.rect("br.del.f1").is_none());

        // 1st click on u1 arms delete without emitting Delete.
        let del_u1 = centre(bench.rect("br.del.u1"));
        bench.click(del_u1, &mut |ui| step(ui, &mut state, &mut last_action));
        assert_eq!(last_action, None);
        assert_eq!(state.delete_arm_id.as_deref(), Some("u1"));

        // Clicking u2 delete re-arms to u2 without deleting u1 or u2.
        let del_u2 = centre(bench.rect("br.del.u2"));
        bench.click(del_u2, &mut |ui| step(ui, &mut state, &mut last_action));
        assert_eq!(last_action, None);
        assert_eq!(state.delete_arm_id.as_deref(), Some("u2"));

        // 2nd click on armed u2 emits Delete("u2") and disarms.
        let del_u2_confirm = centre(bench.rect("br.del.u2"));
        bench.click(del_u2_confirm, &mut |ui| {
            step(ui, &mut state, &mut last_action)
        });
        assert_eq!(last_action, Some(PresetBrowserAction::Delete("u2".into())));
        assert_eq!(state.delete_arm_id, None);
    }

    #[test]
    fn browser_supports_card_slot_audition_and_save_as() {
        let tokens = Tokens::default();
        let presets = sample_presets();
        let mut spec = PresetBrowserSpec::new("br", &presets);
        spec.mode = BrowserMode::FullSheet;
        let mut state = PresetBrowserUiState {
            auditioning: true,
            save_open: true,
            save_buffer: "  Bass 808  ".into(),
            ..PresetBrowserUiState::default()
        };
        let mut bench = Bench::new((700.0, 460.0));
        let mut last_action: Option<PresetBrowserAction> = None;
        let mut slot_calls = 0usize;

        let step = |ui: &mut Ui,
                    state: &mut PresetBrowserUiState,
                    last: &mut Option<PresetBrowserAction>,
                    calls: &mut usize| {
            let (el, act) = preset_browser(ui, &tokens, state, &spec, |_, item| {
                *calls += 1;
                Some(block(16.0, 16.0).id(format!("slot.{}", item.id)))
            });
            *last = act;
            el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut slot_calls)
        });
        assert_eq!(slot_calls, 4);
        assert!(bench.ui.rect("slot.f1").is_some());

        // Confirm Save As trims whitespace and closes bar.
        let save_pos = centre(bench.rect("br.save_confirm"));
        bench.click(save_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut slot_calls)
        });
        assert_eq!(
            last_action,
            Some(PresetBrowserAction::SaveAs("Bass 808".into()))
        );
        assert!(!state.save_open);

        // Keep audition emits KeepAudition.
        let keep_pos = centre(bench.rect("br.audition_keep"));
        bench.click(keep_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut slot_calls)
        });
        assert_eq!(last_action, Some(PresetBrowserAction::KeepAudition));

        // Selecting a preset emits Select(id).
        let item_pos = centre(bench.rect("br.item.f2"));
        bench.click(item_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut slot_calls)
        });
        assert_eq!(last_action, Some(PresetBrowserAction::Select("f2".into())));
    }
}
