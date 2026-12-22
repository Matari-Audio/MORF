//! Composable native MORF 2 preset browser supporting shelves, folder navigation, sort orders,
//! creator and tag facet filters, optional metadata detail pane, inline typed rename, row action
//! menus, audio preview hooks, 2-click delete confirmation, inline Save As, audition banners, and
//! plugin-injected preview visuals via `card_slot`.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;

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
    /// Optional modification/creation timestamp in seconds since the Unix epoch.
    pub modified_unix_secs: Option<i64>,
    /// Optional 0..=5 rating used when sorting by favorites/rating.
    pub rating: u8,
    /// Optional concise preset description or comment.
    pub description: Option<String>,
    /// Optional extended notes shown in the detail pane.
    pub notes: Option<String>,
    /// Optional display path or locator for reveal/export workflows.
    pub path: Option<String>,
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
            modified_unix_secs: None,
            rating: 0,
            description: None,
            notes: None,
            path: None,
        }
    }

    #[must_use]
    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author = Some(author.into());
        self
    }

    #[must_use]
    pub fn with_tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub const fn with_user(mut self, is_user: bool) -> Self {
        self.is_user = is_user;
        self
    }

    #[must_use]
    pub const fn with_favorite(mut self, is_favorite: bool) -> Self {
        self.is_favorite = is_favorite;
        self
    }

    #[must_use]
    pub const fn with_modified_unix_secs(mut self, unix_secs: i64) -> Self {
        self.modified_unix_secs = Some(unix_secs);
        self
    }

    #[must_use]
    pub fn with_rating(mut self, rating: u8) -> Self {
        self.rating = rating.min(5);
        self
    }

    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[must_use]
    pub fn with_notes(mut self, notes: impl Into<String>) -> Self {
        self.notes = Some(notes.into());
        self
    }

    #[must_use]
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }
}

/// Top-level shelf filter for [`preset_browser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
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

/// Primary sort key for [`query_presets`] and [`preset_browser`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PresetSort {
    #[default]
    Name,
    Date,
    Creator,
    Favorites,
    Category,
}

impl PresetSort {
    pub const ALL: [Self; 5] = [
        Self::Name,
        Self::Date,
        Self::Creator,
        Self::Favorites,
        Self::Category,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Date => "Date",
            Self::Creator => "Creator",
            Self::Favorites => "Favorites",
            Self::Category => "Category",
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Date => "date",
            Self::Creator => "creator",
            Self::Favorites => "favorites",
            Self::Category => "category",
        }
    }
}

/// Active sort key plus direction toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PresetSortOrder {
    pub mode: PresetSort,
    pub reversed: bool,
}

impl PresetSortOrder {
    #[must_use]
    pub const fn new(mode: PresetSort) -> Self {
        Self {
            mode,
            reversed: false,
        }
    }

    #[must_use]
    pub const fn with_reversed(mut self, reversed: bool) -> Self {
        self.reversed = reversed;
        self
    }

    /// Reverses the active sort direction in place.
    pub const fn toggle_reverse(&mut self) {
        self.reversed = !self.reversed;
    }

    /// Selects `mode`, or toggles `reversed` if `mode` is already active.
    pub const fn select(&mut self, mode: PresetSort) {
        if self.mode as u8 == mode as u8 {
            self.reversed = !self.reversed;
        } else {
            self.mode = mode;
            self.reversed = false;
        }
    }

    /// Deterministic comparator for two [`PresetItem`] entries under this sort order.
    #[must_use]
    pub fn compare(self, a: &PresetItem, b: &PresetItem) -> Ordering {
        let by_name = || {
            a.name
                .to_ascii_lowercase()
                .cmp(&b.name.to_ascii_lowercase())
                .then_with(|| {
                    a.folder
                        .to_ascii_lowercase()
                        .cmp(&b.folder.to_ascii_lowercase())
                })
                .then_with(|| a.id.cmp(&b.id))
        };

        let ord = match self.mode {
            PresetSort::Name => by_name(),
            PresetSort::Date => b
                .modified_unix_secs
                .cmp(&a.modified_unix_secs)
                .then_with(by_name),
            PresetSort::Creator => {
                let ca = a.author.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let cb = b.author.as_deref().map(str::trim).filter(|s| !s.is_empty());
                match (ca, cb) {
                    (Some(la), Some(lb)) => la
                        .to_ascii_lowercase()
                        .cmp(&lb.to_ascii_lowercase())
                        .then_with(by_name),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => by_name(),
                }
            }
            PresetSort::Favorites => b
                .is_favorite
                .cmp(&a.is_favorite)
                .then_with(|| b.rating.cmp(&a.rating))
                .then_with(by_name),
            PresetSort::Category => a
                .folder
                .to_ascii_lowercase()
                .cmp(&b.folder.to_ascii_lowercase())
                .then_with(by_name),
        };

        if self.reversed { ord.reverse() } else { ord }
    }
}

/// Composable filter predicate combining shelf, search query, category, creator, tags, and
/// favorites.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresetFilter {
    pub shelf: PresetShelf,
    pub query: String,
    pub category: Option<String>,
    pub creator: Option<String>,
    pub tags: Vec<String>,
    pub favorites_only: bool,
}

impl PresetFilter {
    /// Returns `true` when `item` satisfies every active predicate in this filter.
    #[must_use]
    pub fn matches(&self, item: &PresetItem) -> bool {
        if !self.shelf.matches(item) {
            return false;
        }
        if self.favorites_only && !item.is_favorite {
            return false;
        }
        if let Some(cat) = self.category.as_deref()
            && !item.folder.eq_ignore_ascii_case(cat)
        {
            return false;
        }
        if let Some(creator) = self.creator.as_deref() {
            let matches_creator = item
                .author
                .as_deref()
                .is_some_and(|a| a.eq_ignore_ascii_case(creator));
            if !matches_creator {
                return false;
            }
        }
        for required_tag in &self.tags {
            if !item
                .tags
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(required_tag))
            {
                return false;
            }
        }
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        q.split_whitespace().all(|token| {
            item.name.to_ascii_lowercase().contains(token)
                || item.folder.to_ascii_lowercase().contains(token)
                || item
                    .author
                    .as_deref()
                    .is_some_and(|a| a.to_ascii_lowercase().contains(token))
                || item
                    .tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(token))
                || item
                    .description
                    .as_deref()
                    .is_some_and(|d| d.to_ascii_lowercase().contains(token))
                || item
                    .notes
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(token))
        })
    }

    /// Returns `true` if `tag` is currently selected (case-insensitive).
    #[must_use]
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
    }

    /// Toggles `tag` in the selected tag set (case-insensitive).
    pub fn toggle_tag(&mut self, tag: &str) {
        if let Some(pos) = self.tags.iter().position(|t| t.eq_ignore_ascii_case(tag)) {
            self.tags.remove(pos);
        } else {
            self.tags.push(tag.to_owned());
        }
    }

    /// Clears category, creator, tag, and favorites-only facet filters while leaving shelf and
    /// search query intact.
    pub fn clear_facets(&mut self) {
        self.category = None;
        self.creator = None;
        self.tags.clear();
        self.favorites_only = false;
    }

    /// Returns `true` when any narrowing filter is active.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.shelf != PresetShelf::All
            || !self.query.trim().is_empty()
            || self.category.is_some()
            || self.creator.is_some()
            || !self.tags.is_empty()
            || self.favorites_only
    }
}

/// Audio preview playback state driven by the host engine.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum PreviewState {
    #[default]
    Idle,
    Loading {
        id: String,
    },
    Playing {
        id: String,
        /// Playback progress in permille (`0..=1000`).
        progress_permille: u16,
    },
    Error {
        id: String,
        message: String,
    },
}

impl PreviewState {
    /// Builds a [`Self::Playing`] state from a normalized `0.0..=1.0` progress fraction.
    #[must_use]
    pub fn playing(id: impl Into<String>, progress: f32) -> Self {
        let clamped = if progress.is_finite() {
            progress.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Self::Playing {
            id: id.into(),
            progress_permille: (clamped * 1000.0).round() as u16,
        }
    }

    /// Returns the preset ID currently loading, playing, or in error, if any.
    #[must_use]
    pub fn active_id(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Loading { id } | Self::Playing { id, .. } | Self::Error { id, .. } => {
                Some(id.as_str())
            }
        }
    }

    /// Returns `true` when `id` is currently playing.
    #[must_use]
    pub fn is_playing_id(&self, id: &str) -> bool {
        matches!(self, Self::Playing { id: active, .. } if active == id)
    }

    /// Returns `true` when `id` is currently loading.
    #[must_use]
    pub fn is_loading_id(&self, id: &str) -> bool {
        matches!(self, Self::Loading { id: active } if active == id)
    }

    /// Normalized playback progress in `0.0..=1.0` when [`Self::Playing`].
    #[must_use]
    pub fn progress(&self) -> Option<f32> {
        match self {
            Self::Playing {
                progress_permille, ..
            } => Some(f32::from((*progress_permille).min(1000)) / 1000.0),
            _ => None,
        }
    }
}

/// Validation failure returned when committing a [`RenameDraft`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RenameError {
    EmptyName,
    EmptyCategory,
    UnknownCategory,
}

impl fmt::Display for RenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => f.write_str("preset name cannot be empty"),
            Self::EmptyCategory => f.write_str("preset category cannot be empty"),
            Self::UnknownCategory => f.write_str("preset category is not in the allowed list"),
        }
    }
}

impl Error for RenameError {}

/// In-progress typed rename state preserving or selecting the item's category/type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDraft {
    pub id: String,
    pub name: String,
    pub category: String,
}

impl RenameDraft {
    /// Seeds a rename draft from `item`, preserving its existing name and category/folder.
    #[must_use]
    pub fn from_item(item: &PresetItem) -> Self {
        Self {
            id: item.id.clone(),
            name: item.name.clone(),
            category: item.folder.clone(),
        }
    }

    /// Validates that the trimmed name is non-empty and returns `(name, category)`.
    ///
    /// # Errors
    /// Returns [`RenameError::EmptyName`] if `name` is blank after trimming.
    pub fn validate(&self) -> Result<(String, String), RenameError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(RenameError::EmptyName);
        }
        Ok((name.to_owned(), self.category.trim().to_owned()))
    }

    /// Validates both a non-empty name and a non-empty category (optionally restricted to
    /// `allowed_categories` when non-empty).
    ///
    /// # Errors
    /// Returns [`RenameError`] if the name is empty, the category is empty, or `allowed_categories`
    /// is non-empty and does not contain the category.
    pub fn validate_typed(
        &self,
        allowed_categories: &[String],
    ) -> Result<(String, String), RenameError> {
        let (name, category) = self.validate()?;
        if category.is_empty() {
            return Err(RenameError::EmptyCategory);
        }
        if !allowed_categories.is_empty()
            && !allowed_categories
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&category))
        {
            return Err(RenameError::UnknownCategory);
        }
        Ok((name, category))
    }
}

/// Context / action menu items emitted per preset row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowMenuAction {
    Rename,
    Duplicate,
    Delete,
    ToggleFavorite,
    Reveal,
    Export,
}

impl RowMenuAction {
    pub const ALL: [Self; 6] = [
        Self::Rename,
        Self::Duplicate,
        Self::ToggleFavorite,
        Self::Reveal,
        Self::Export,
        Self::Delete,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rename => "Rename",
            Self::Duplicate => "Duplicate",
            Self::Delete => "Delete",
            Self::ToggleFavorite => "Favorite",
            Self::Reveal => "Reveal",
            Self::Export => "Export",
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Rename => "rename",
            Self::Duplicate => "duplicate",
            Self::Delete => "delete",
            Self::ToggleFavorite => "favorite",
            Self::Reveal => "reveal",
            Self::Export => "export",
        }
    }

    /// Returns the legal row menu actions for `item` under the given capability flags.
    #[must_use]
    pub fn available_for(item: &PresetItem, allow_delete: bool, allow_reveal: bool) -> Vec<Self> {
        let mut actions = Vec::with_capacity(Self::ALL.len());
        if item.is_user {
            actions.push(Self::Rename);
        }
        actions.push(Self::Duplicate);
        actions.push(Self::ToggleFavorite);
        if allow_reveal || item.path.is_some() {
            actions.push(Self::Reveal);
        }
        actions.push(Self::Export);
        if item.is_user && allow_delete {
            actions.push(Self::Delete);
        }
        actions
    }
}

/// Read-only view model supplied to the optional detail pane and custom `detail_slot` callbacks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetDetailModel<'a> {
    pub item: &'a PresetItem,
    pub author: Option<&'a str>,
    pub category: &'a str,
    pub tags: &'a [String],
    pub description: Option<&'a str>,
    pub notes: Option<&'a str>,
    pub modified_unix_secs: Option<i64>,
    pub path: Option<&'a str>,
    pub rating: u8,
    pub preview: PreviewState,
}

impl<'a> PresetDetailModel<'a> {
    #[must_use]
    pub fn from_item(item: &'a PresetItem, preview: PreviewState) -> Self {
        Self {
            item,
            author: item.author.as_deref(),
            category: item.folder.as_str(),
            tags: item.tags.as_slice(),
            description: item.description.as_deref(),
            notes: item.notes.as_deref(),
            modified_unix_secs: item.modified_unix_secs,
            path: item.path.as_deref(),
            rating: item.rating,
            preview,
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
    pub sort: PresetSortOrder,
    pub active_creator: Option<String>,
    pub active_tags: Vec<String>,
    pub favorites_only: bool,
    pub selected_detail_id: Option<String>,
    pub rename_draft: Option<RenameDraft>,
    pub open_row_menu_id: Option<String>,
    pub preview: PreviewState,
}

impl PresetBrowserUiState {
    /// Builds a [`PresetFilter`] snapshot from the current UI filter controls.
    #[must_use]
    pub fn as_filter(&self) -> PresetFilter {
        PresetFilter {
            shelf: self.shelf,
            query: self.search_query.clone(),
            category: self.active_folder.clone(),
            creator: self.active_creator.clone(),
            tags: self.active_tags.clone(),
            favorites_only: self.favorites_only,
        }
    }

    /// Toggles `creator` as the active creator filter.
    pub fn toggle_creator(&mut self, creator: &str) {
        if self
            .active_creator
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(creator))
        {
            self.active_creator = None;
        } else {
            self.active_creator = Some(creator.to_owned());
        }
        self.delete_arm_id = None;
    }

    /// Toggles `tag` in `active_tags` (case-insensitive).
    pub fn toggle_tag(&mut self, tag: &str) {
        if let Some(pos) = self
            .active_tags
            .iter()
            .position(|t| t.eq_ignore_ascii_case(tag))
        {
            self.active_tags.remove(pos);
        } else {
            self.active_tags.push(tag.to_owned());
        }
        self.delete_arm_id = None;
    }

    /// Begins an inline typed rename flow for `item`, preserving its category.
    pub fn begin_rename(&mut self, item: &PresetItem) {
        self.rename_draft = Some(RenameDraft::from_item(item));
        self.save_open = false;
        self.open_row_menu_id = None;
        self.delete_arm_id = None;
    }

    /// Updates the selected category/type on the active rename draft, if any.
    pub fn set_rename_category(&mut self, category: impl Into<String>) {
        if let Some(draft) = self.rename_draft.as_mut() {
            draft.category = category.into();
        }
    }

    /// Validates and commits the active rename draft, returning [`PresetBrowserAction::Rename`].
    ///
    /// # Errors
    /// Returns [`RenameError::EmptyName`] if there is no active draft or its name is blank.
    pub fn commit_rename(&mut self) -> Result<PresetBrowserAction, RenameError> {
        let Some(draft) = self.rename_draft.as_ref() else {
            return Err(RenameError::EmptyName);
        };
        let (new_name, category) = draft.validate()?;
        let id = draft.id.clone();
        self.rename_draft = None;
        Ok(PresetBrowserAction::Rename {
            id,
            new_name,
            category,
        })
    }

    /// Validates and commits the active rename draft against `allowed_categories`.
    ///
    /// # Errors
    /// Returns [`RenameError`] if the draft is missing, blank, or has an invalid category.
    pub fn commit_rename_typed(
        &mut self,
        allowed_categories: &[String],
    ) -> Result<PresetBrowserAction, RenameError> {
        let Some(draft) = self.rename_draft.as_ref() else {
            return Err(RenameError::EmptyName);
        };
        let (new_name, category) = draft.validate_typed(allowed_categories)?;
        let id = draft.id.clone();
        self.rename_draft = None;
        Ok(PresetBrowserAction::Rename {
            id,
            new_name,
            category,
        })
    }

    /// Discards any active rename draft.
    pub fn cancel_rename(&mut self) {
        self.rename_draft = None;
    }
}

/// Configuration for [`preset_browser`] and [`preset_browser_with_detail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetBrowserSpec<'a> {
    pub id: &'a str,
    pub mode: BrowserMode,
    pub presets: &'a [PresetItem],
    pub active_id: Option<&'a str>,
    pub title: &'a str,
    pub allow_save: bool,
    pub allow_delete: bool,
    pub show_sort_bar: bool,
    pub show_facet_chips: bool,
    pub show_detail_pane: bool,
    pub show_row_menu: bool,
    pub allow_preview: bool,
    pub allow_reveal: bool,
    pub categories: &'a [String],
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
            show_sort_bar: true,
            show_facet_chips: true,
            show_detail_pane: false,
            show_row_menu: true,
            allow_preview: false,
            allow_reveal: false,
            categories: &[],
        }
    }

    #[must_use]
    pub const fn with_sort_bar(mut self, show: bool) -> Self {
        self.show_sort_bar = show;
        self
    }

    #[must_use]
    pub const fn with_facet_chips(mut self, show: bool) -> Self {
        self.show_facet_chips = show;
        self
    }

    #[must_use]
    pub const fn with_detail_pane(mut self, show: bool) -> Self {
        self.show_detail_pane = show;
        self
    }

    #[must_use]
    pub const fn with_row_menu(mut self, show: bool) -> Self {
        self.show_row_menu = show;
        self
    }

    #[must_use]
    pub const fn with_preview(mut self, allow: bool) -> Self {
        self.allow_preview = allow;
        self
    }

    #[must_use]
    pub const fn with_reveal(mut self, allow: bool) -> Self {
        self.allow_reveal = allow;
        self
    }

    #[must_use]
    pub const fn with_categories(mut self, categories: &'a [String]) -> Self {
        self.categories = categories;
        self
    }
}

/// Actions emitted by [`preset_browser`] and [`preset_browser_with_detail`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PresetBrowserAction {
    Select(String),
    ToggleFavorite(String),
    SaveAs(String),
    Delete(String),
    KeepAudition,
    CancelAudition,
    Close,
    Rename {
        id: String,
        new_name: String,
        category: String,
    },
    RowMenu {
        id: String,
        action: RowMenuAction,
    },
    StartPreview(String),
    StopPreview,
}

/// Collect sorted unique folder/category names visible under `shelf`.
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

/// Collect sorted unique non-empty creator/author names visible under `shelf`.
#[must_use]
pub fn collect_creators(presets: &[PresetItem], shelf: PresetShelf) -> Vec<String> {
    let mut creators = BTreeSet::new();
    for item in presets {
        if shelf.matches(item)
            && let Some(author) = item.author.as_deref()
        {
            let trimmed = author.trim();
            if !trimmed.is_empty() {
                creators.insert(trimmed.to_owned());
            }
        }
    }
    creators.into_iter().collect()
}

/// Collect sorted unique non-empty tags visible under `shelf`.
#[must_use]
pub fn collect_tags(presets: &[PresetItem], shelf: PresetShelf) -> Vec<String> {
    let mut tags = BTreeSet::new();
    for item in presets {
        if shelf.matches(item) {
            for tag in &item.tags {
                let trimmed = tag.trim();
                if !trimmed.is_empty() {
                    tags.insert(trimmed.to_owned());
                }
            }
        }
    }
    tags.into_iter().collect()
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
    let filter = PresetFilter {
        shelf,
        query: query.to_owned(),
        category: folder.map(str::to_owned),
        creator: None,
        tags: Vec::new(),
        favorites_only: false,
    };
    presets.iter().filter(|item| filter.matches(item)).collect()
}

/// Filters `presets` with [`PresetFilter`] and sorts the matches according to [`PresetSortOrder`].
#[must_use]
pub fn query_presets<'a>(
    presets: &'a [PresetItem],
    filter: &PresetFilter,
    sort: PresetSortOrder,
) -> Vec<&'a PresetItem> {
    let mut out: Vec<&'a PresetItem> = presets.iter().filter(|item| filter.matches(item)).collect();
    out.sort_by(|a, b| sort.compare(a, b));
    out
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
    card_slot: F,
) -> (El, Option<PresetBrowserAction>)
where
    F: FnMut(&mut Ui, &PresetItem) -> Option<El>,
{
    preset_browser_with_detail(ui, t, state, spec, card_slot, |_, _| None)
}

/// Render the preset browser with an optional custom detail-pane slot (`detail_slot`) invoked
/// whenever a preset is selected for detail display and `spec.show_detail_pane` is enabled.
pub fn preset_browser_with_detail<F, D>(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    spec: &PresetBrowserSpec<'_>,
    mut card_slot: F,
    mut detail_slot: D,
) -> (El, Option<PresetBrowserAction>)
where
    F: FnMut(&mut Ui, &PresetItem) -> Option<El>,
    D: FnMut(&mut Ui, &PresetDetailModel<'_>) -> Option<El>,
{
    let mut action: Option<PresetBrowserAction> = None;

    if escape_pressed(ui) {
        if state.rename_draft.is_some() {
            state.rename_draft = None;
        } else if state.open_row_menu_id.is_some() {
            state.open_row_menu_id = None;
        } else if state.save_open {
            state.save_open = false;
        } else if state.delete_arm_id.is_some() {
            state.delete_arm_id = None;
        } else {
            action = Some(PresetBrowserAction::Close);
        }
    }

    let folders = collect_folders(spec.presets, state.shelf);
    if let Some(ref active_folder) = state.active_folder
        && !folders
            .iter()
            .any(|f| f.eq_ignore_ascii_case(active_folder))
    {
        state.active_folder = None;
    }

    let creators = collect_creators(spec.presets, state.shelf);
    if let Some(ref active_creator) = state.active_creator
        && !creators
            .iter()
            .any(|c| c.eq_ignore_ascii_case(active_creator))
    {
        state.active_creator = None;
    }

    let tags = collect_tags(spec.presets, state.shelf);
    state
        .active_tags
        .retain(|active| tags.iter().any(|t| t.eq_ignore_ascii_case(active)));

    let filter = state.as_filter();
    let filtered = query_presets(spec.presets, &filter, state.sort);

    let rename_categories: Vec<String> = if !spec.categories.is_empty() {
        spec.categories.to_vec()
    } else {
        collect_folders(spec.presets, PresetShelf::All)
    };

    let mut sections: Vec<El> = Vec::with_capacity(9);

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

    // 3. Inline Save As bar (when open).
    if state.save_open && spec.allow_save {
        let (save_bar, save_act) = build_save_bar(ui, t, state, spec.id);
        if let Some(a) = save_act {
            action = Some(a);
        }
        sections.push(save_bar);
    }

    // 4. Inline Rename-with-type bar (when active).
    if state.rename_draft.is_some() {
        let (rename_bar, rename_act) =
            build_rename_bar(ui, t, state, spec.id, &rename_categories, spec.categories);
        if let Some(a) = rename_act {
            action = Some(a);
        }
        sections.push(rename_bar);
    }

    // 5. Shelf chips + search input.
    sections.push(build_filter_bar(ui, t, state, spec.id));

    // 6. Optional sort bar + creator/tag facet chips.
    if spec.show_sort_bar {
        sections.push(build_sort_bar(ui, t, state, spec.id));
    }
    if spec.show_facet_chips && (!creators.is_empty() || !tags.is_empty()) {
        sections.push(build_facet_bar(ui, t, state, spec.id, &creators, &tags));
    }

    sections.push(hrule(t));

    // 7. Body: folder rail + preset list + optional detail pane.
    let folder_rail = build_folder_rail(ui, t, state, spec.id, &folders);
    let (list_pane, list_act) = build_preset_list(ui, t, state, spec, &filtered, &mut card_slot);
    if let Some(a) = list_act {
        action = Some(a);
    }

    let mut body_panes = vec![folder_rail, vrule(t), list_pane];
    if spec.show_detail_pane {
        let detail_item = state
            .selected_detail_id
            .as_deref()
            .or(spec.active_id)
            .and_then(|id| spec.presets.iter().find(|p| p.id == id))
            .or_else(|| filtered.first().copied());
        if let Some(item) = detail_item {
            let model = PresetDetailModel::from_item(item, state.preview.clone());
            let custom = detail_slot(ui, &model);
            let (pane, detail_act) = build_detail_pane_with_slot(
                ui,
                t,
                spec.id,
                &model,
                state,
                spec.allow_preview,
                custom,
            );
            if let Some(a) = detail_act {
                action = Some(a);
            }
            body_panes.push(vrule(t));
            body_panes.push(pane);
        }
    }

    let body = row(body_panes)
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

/// Renders the standalone built-in detail pane for `detail`.
pub fn preset_detail_pane(
    ui: &mut Ui,
    t: &Tokens,
    root_id: &str,
    detail: &PresetDetailModel<'_>,
    state: &mut PresetBrowserUiState,
    allow_preview: bool,
) -> (El, Option<PresetBrowserAction>) {
    build_detail_pane_with_slot(ui, t, root_id, detail, state, allow_preview, None)
}

fn build_detail_pane_with_slot(
    ui: &mut Ui,
    t: &Tokens,
    root_id: &str,
    detail: &PresetDetailModel<'_>,
    state: &mut PresetBrowserUiState,
    allow_preview: bool,
    custom_slot: Option<El>,
) -> (El, Option<PresetBrowserAction>) {
    let mut action = None;
    let mut rows: Vec<El> = Vec::with_capacity(8);

    rows.push(
        ink_text(
            t,
            &detail.item.name,
            Type::Title,
            Face::Head,
            t.tone(Tone::Ink),
        )
        .lines(1)
        .min_w(0.0),
    );

    let mut meta_parts: Vec<String> = Vec::new();
    if !detail.category.is_empty() {
        meta_parts.push(detail.category.to_owned());
    }
    if let Some(author) = detail.author
        && !author.is_empty()
    {
        meta_parts.push(format!("by {author}"));
    }
    if detail.rating > 0 {
        meta_parts.push(format!("{}★", detail.rating));
    }
    if !meta_parts.is_empty() {
        rows.push(
            ink_text(
                t,
                meta_parts.join(" · "),
                Type::Caption,
                Face::Body,
                t.tone(Tone::Dim),
            )
            .lines(1)
            .min_w(0.0),
        );
    }

    if let Some(desc) = detail.description
        && !desc.is_empty()
    {
        rows.push(ink_text(t, desc, Type::Body, Face::Body, t.tone(Tone::Ink)).min_w(0.0));
    }

    if let Some(notes) = detail.notes
        && !notes.is_empty()
    {
        rows.push(ink_text(t, notes, Type::Caption, Face::Body, t.tone(Tone::Dim)).min_w(0.0));
    }

    if !detail.tags.is_empty() {
        let mut tag_els = Vec::with_capacity(detail.tags.len());
        for (idx, tag) in detail.tags.iter().enumerate() {
            let tid = format!("{root_id}.detail.tag.{idx}");
            let active = state
                .active_tags
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(tag));
            let (chip, hit) = preset_chip(ui, t, &tid, tag, active);
            if hit {
                state.toggle_tag(tag);
            }
            tag_els.push(chip);
        }
        rows.push(row(tag_els).gap(t.space.xxs).wrap());
    }

    if let Some(slot_el) = custom_slot {
        rows.push(slot_el);
    }

    let mut actions_row: Vec<El> = Vec::new();
    if allow_preview {
        let playing = detail.preview.is_playing_id(&detail.item.id)
            || detail.preview.is_loading_id(&detail.item.id);
        let prev_id = format!("{root_id}.detail.preview");
        let (btn, hit) = preset_button(
            ui,
            t,
            &prev_id,
            if playing { "Stop" } else { "Preview" },
            if playing {
                "Stop audio preview"
            } else {
                "Start audio preview"
            },
            if playing {
                ButtonStyle::Primary
            } else {
                ButtonStyle::Neutral
            },
        );
        if hit {
            action = Some(if playing {
                PresetBrowserAction::StopPreview
            } else {
                PresetBrowserAction::StartPreview(detail.item.id.clone())
            });
        }
        actions_row.push(btn);
    }

    if detail.item.is_user {
        let ren_id = format!("{root_id}.detail.rename");
        let (btn, hit) = preset_button(
            ui,
            t,
            &ren_id,
            "Rename",
            "Rename preset",
            ButtonStyle::Neutral,
        );
        if hit {
            state.begin_rename(detail.item);
        }
        actions_row.push(btn);
    }

    if !actions_row.is_empty() {
        rows.push(row(actions_row).gap(t.space.xs).align(Align::Center));
    }

    let pane = col(rows)
        .gap(t.space.xs)
        .align(Align::Stretch)
        .w(200.0)
        .min_h(0.0)
        .pad(t.space.xs)
        .radius(t.radius.control)
        .fill(t.tone(Tone::Surface))
        .scroll()
        .id(format!("{root_id}.detail"));

    (pane, action)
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
            state.rename_draft = None;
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

fn build_rename_bar(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    root_id: &str,
    categories: &[String],
    allowed_categories: &[String],
) -> (El, Option<PresetBrowserAction>) {
    let mut action = None;
    let input_id = format!("{root_id}.rename_input");
    let confirm_id = format!("{root_id}.rename_confirm");
    let cancel_id = format!("{root_id}.rename_cancel");

    let (input_el, res, active_cat) = if let Some(draft) = state.rename_draft.as_mut() {
        let (el, r) = preset_text_input(
            ui,
            t,
            &input_id,
            &mut draft.name,
            "Rename preset...",
            MAX_PRESET_NAME_LEN,
        );
        (el, r, draft.category.clone())
    } else {
        return (row([]).id(format!("{root_id}.rename_bar")), None);
    };

    let (confirm_btn, confirm_hit) = preset_button(
        ui,
        t,
        &confirm_id,
        "Rename",
        "Confirm rename preset",
        ButtonStyle::Primary,
    );
    let (cancel_btn, cancel_hit) = preset_button(
        ui,
        t,
        &cancel_id,
        "Cancel",
        "Cancel rename preset",
        ButtonStyle::Ghost,
    );

    let mut cat_chips = Vec::with_capacity(categories.len());
    for (idx, cat) in categories.iter().enumerate() {
        let cid = format!("{root_id}.rename_cat.{idx}");
        let selected = active_cat.eq_ignore_ascii_case(cat);
        let (chip, hit) = preset_chip(ui, t, &cid, cat, selected);
        if hit {
            state.set_rename_category(cat.clone());
        }
        cat_chips.push(chip);
    }

    if confirm_hit || res.submitted {
        let committed = if allowed_categories.is_empty() {
            state.commit_rename()
        } else {
            state.commit_rename_typed(allowed_categories)
        };
        if let Ok(act) = committed {
            action = Some(act);
        }
    } else if cancel_hit {
        state.cancel_rename();
    }

    let mut bar_rows = vec![
        row([input_el, confirm_btn, cancel_btn])
            .gap(t.space.xs)
            .align(Align::Center),
    ];
    if !cat_chips.is_empty() {
        bar_rows.push(row(cat_chips).gap(t.space.xxs).align(Align::Center).wrap());
    }

    let bar = col(bar_rows)
        .gap(t.space.xxs)
        .align(Align::Stretch)
        .pad((t.space.xs, t.space.xxs))
        .radius(t.radius.control)
        .fill(t.tone(Tone::Surface))
        .stroke(t.tone(Tone::Accent), t.stroke.hairline)
        .id(format!("{root_id}.rename_bar"));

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

fn build_sort_bar(ui: &mut Ui, t: &Tokens, state: &mut PresetBrowserUiState, root_id: &str) -> El {
    let mut chips = Vec::with_capacity(PresetSort::ALL.len() + 2);
    chips.push(ink_text(t, "Sort", Type::Caption, Face::Body, t.tone(Tone::Dim)).lines(1));
    for mode in PresetSort::ALL {
        let sid = format!("{root_id}.sort.{}", mode.slug());
        let (chip, hit) = preset_chip(ui, t, &sid, mode.label(), state.sort.mode == mode);
        if hit {
            state.sort.select(mode);
        }
        chips.push(chip);
    }
    let rev_id = format!("{root_id}.sort.reverse");
    let rev_label = if state.sort.reversed {
        "↓ Rev"
    } else {
        "↑ Asc"
    };
    let (rev_btn, rev_hit) = preset_button(
        ui,
        t,
        &rev_id,
        rev_label,
        "Toggle sort direction",
        if state.sort.reversed {
            ButtonStyle::Primary
        } else {
            ButtonStyle::Ghost
        },
    );
    if rev_hit {
        state.sort.toggle_reverse();
    }
    chips.push(rev_btn);
    row(chips)
        .gap(t.space.xxs)
        .align(Align::Center)
        .id(format!("{root_id}.sort_bar"))
}

fn build_facet_bar(
    ui: &mut Ui,
    t: &Tokens,
    state: &mut PresetBrowserUiState,
    root_id: &str,
    creators: &[String],
    tags: &[String],
) -> El {
    let mut chips: Vec<El> = Vec::new();
    for (idx, creator) in creators.iter().enumerate() {
        let cid = format!("{root_id}.creator.{idx}");
        let active = state
            .active_creator
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(creator));
        let (chip, hit) = preset_chip(ui, t, &cid, creator, active);
        if hit {
            state.toggle_creator(creator);
        }
        chips.push(chip);
    }
    for (idx, tag) in tags.iter().enumerate() {
        let tid = format!("{root_id}.tag.{idx}");
        let active = state
            .active_tags
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(tag));
        let label = format!("#{tag}");
        let (chip, hit) = preset_chip(ui, t, &tid, &label, active);
        if hit {
            state.toggle_tag(tag);
        }
        chips.push(chip);
    }
    row(chips)
        .gap(t.space.xxs)
        .align(Align::Center)
        .wrap()
        .id(format!("{root_id}.facets"))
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
        let selected = state
            .active_folder
            .as_deref()
            .is_some_and(|f| f.eq_ignore_ascii_case(folder));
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
        let is_menu_open = state.open_row_menu_id.as_deref() == Some(item.id.as_str());

        let select_id = format!("{}.item.{}", spec.id, item.id);
        let fav_id = format!("{}.fav.{}", spec.id, item.id);
        let del_id = format!("{}.del.{}", spec.id, item.id);
        let preview_id = format!("{}.preview.{}", spec.id, item.id);
        let menu_id = format!("{}.menu.{}", spec.id, item.id);

        let select_hit = activated(ui, &select_id);
        let h = hover(ui, t, &select_id);
        let p = press(ui, t, &select_id);

        if select_hit {
            state.delete_arm_id = None;
            state.open_row_menu_id = None;
            state.selected_detail_id = Some(item.id.clone());
            action = Some(PresetBrowserAction::Select(item.id.clone()));
        }

        let preview_el = if spec.allow_preview {
            let is_playing =
                state.preview.is_playing_id(&item.id) || state.preview.is_loading_id(&item.id);
            let (btn, hit) = preset_button(
                ui,
                t,
                &preview_id,
                if is_playing { "■" } else { "▶" },
                if is_playing {
                    "Stop audio preview"
                } else {
                    "Preview preset audio"
                },
                if is_playing {
                    ButtonStyle::Primary
                } else {
                    ButtonStyle::Ghost
                },
            );
            if hit {
                state.delete_arm_id = None;
                action = Some(if is_playing {
                    PresetBrowserAction::StopPreview
                } else {
                    PresetBrowserAction::StartPreview(item.id.clone())
                });
            }
            Some(btn)
        } else {
            None
        };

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

        let menu_el = if spec.show_row_menu {
            let (btn, hit) = preset_button(
                ui,
                t,
                &menu_id,
                "...",
                "Open preset actions menu",
                if is_menu_open {
                    ButtonStyle::Primary
                } else {
                    ButtonStyle::Ghost
                },
            );
            if hit {
                state.open_row_menu_id = if is_menu_open {
                    None
                } else {
                    Some(item.id.clone())
                };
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

        let mut card_children = vec![select_el];
        if let Some(btn) = preview_el {
            card_children.push(btn);
        }
        card_children.push(fav_el);
        if let Some(btn) = del_el {
            card_children.push(btn);
        }
        if let Some(btn) = menu_el {
            card_children.push(btn);
        }

        let row_main = row(card_children)
            .gap(t.space.xs)
            .align(Align::Center)
            .pad((t.space.xxs, t.space.xxs))
            .radius(t.radius.control)
            .fill(t.tone(Tone::Surface));

        let mut card = if is_menu_open {
            let menu_actions =
                RowMenuAction::available_for(item, spec.allow_delete, spec.allow_reveal);
            let mut menu_btns = Vec::with_capacity(menu_actions.len());
            for act in menu_actions {
                let mid = format!("{}.menu_act.{}.{}", spec.id, item.id, act.slug());
                let style = if act == RowMenuAction::Delete {
                    ButtonStyle::Danger
                } else {
                    ButtonStyle::Neutral
                };
                let (btn, hit) = preset_button(ui, t, &mid, act.label(), act.label(), style);
                if hit {
                    state.open_row_menu_id = None;
                    if act == RowMenuAction::Rename {
                        state.begin_rename(item);
                    }
                    action = Some(PresetBrowserAction::RowMenu {
                        id: item.id.clone(),
                        action: act,
                    });
                }
                menu_btns.push(btn);
            }
            let menu_strip = row(menu_btns)
                .gap(t.space.xxs)
                .align(Align::Center)
                .pad((t.space.xs, t.space.xxs))
                .id(format!("{}.menu_strip.{}", spec.id, item.id));
            col([row_main, menu_strip])
                .gap(t.space.hair)
                .align(Align::Stretch)
                .radius(t.radius.control)
                .fill(t.tone(Tone::Surface))
        } else {
            row_main
        };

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
            PresetItem::new("f1", "Punch Kick", "Kicks")
                .with_author("Factory")
                .with_tags(["sub", "punch"])
                .with_favorite(true)
                .with_modified_unix_secs(1_700_000_100)
                .with_rating(5)
                .with_description("Tight sub kick with transient click")
                .with_notes("Great for club mixes"),
            PresetItem::new("f2", "Glass Bell", "Mallet")
                .with_author("Factory")
                .with_tags(["bright"])
                .with_modified_unix_secs(1_700_000_500)
                .with_rating(3),
            PresetItem::new("u1", "My Deep Sub", "Kicks")
                .with_author("Me")
                .with_tags(["club", "sub"])
                .with_user(true)
                .with_favorite(true)
                .with_modified_unix_secs(1_700_000_900)
                .with_rating(4)
                .with_path("/presets/user/my_deep_sub.preset"),
            PresetItem::new("u2", "Warm Pad", "Pads")
                .with_tags(["analog"])
                .with_user(true)
                .with_modified_unix_secs(1_700_000_200)
                .with_rating(2),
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
    fn query_presets_combines_sort_modes_reverse_and_all_facets() {
        let presets = sample_presets();

        // Name sort ascending and reversed.
        let by_name: Vec<&str> = query_presets(
            &presets,
            &PresetFilter::default(),
            PresetSortOrder::new(PresetSort::Name),
        )
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
        assert_eq!(by_name, vec!["f2", "u1", "f1", "u2"]);

        let mut rev = PresetSortOrder::new(PresetSort::Name);
        rev.toggle_reverse();
        let by_name_rev: Vec<&str> = query_presets(&presets, &PresetFilter::default(), rev)
            .into_iter()
            .map(|p| p.id.as_str())
            .collect();
        assert_eq!(by_name_rev, vec!["u2", "f1", "u1", "f2"]);

        // Date sort (newest first).
        let by_date: Vec<&str> = query_presets(
            &presets,
            &PresetFilter::default(),
            PresetSortOrder::new(PresetSort::Date),
        )
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
        assert_eq!(by_date, vec!["u1", "f2", "u2", "f1"]);

        // Creator sort (named creators alphabetically, then None).
        let by_creator: Vec<&str> = query_presets(
            &presets,
            &PresetFilter::default(),
            PresetSortOrder::new(PresetSort::Creator),
        )
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
        assert_eq!(by_creator, vec!["f2", "f1", "u1", "u2"]);

        // Favorites + rating sort.
        let by_fav: Vec<&str> = query_presets(
            &presets,
            &PresetFilter::default(),
            PresetSortOrder::new(PresetSort::Favorites),
        )
        .into_iter()
        .map(|p| p.id.as_str())
        .collect();
        assert_eq!(by_fav, vec!["f1", "u1", "f2", "u2"]);

        // Combined query + category + creator + multi-tag + favorites predicate.
        let mut filter = PresetFilter {
            shelf: PresetShelf::All,
            query: "deep".into(),
            category: Some("kicks".into()),
            creator: Some("ME".into()),
            tags: vec!["sub".into()],
            favorites_only: true,
        };
        filter.toggle_tag("club");
        assert!(filter.has_tag("CLUB"));
        let hits = query_presets(&presets, &filter, PresetSortOrder::default());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, "u1");

        // Adding a non-matching tag narrows to empty.
        filter.toggle_tag("bright");
        assert!(query_presets(&presets, &filter, PresetSortOrder::default()).is_empty());

        // Facet collectors return deduplicated sorted values.
        assert_eq!(
            collect_creators(&presets, PresetShelf::All),
            vec!["Factory".to_owned(), "Me".to_owned()]
        );
        assert_eq!(
            collect_tags(&presets, PresetShelf::All),
            vec![
                "analog".to_owned(),
                "bright".to_owned(),
                "club".to_owned(),
                "punch".to_owned(),
                "sub".to_owned(),
            ]
        );
    }

    #[test]
    fn rename_with_type_validates_non_empty_and_preserves_or_updates_category() {
        let presets = sample_presets();
        let allowed = vec!["Kicks".to_owned(), "Pads".to_owned(), "Leads".to_owned()];
        let mut state = PresetBrowserUiState::default();

        state.begin_rename(&presets[2]); // u1 ("My Deep Sub", "Kicks")
        assert_eq!(
            state.rename_draft.as_ref().map(|d| d.category.as_str()),
            Some("Kicks")
        );

        // Blank name is rejected and keeps draft open.
        state.rename_draft.as_mut().unwrap().name = "   ".into();
        assert_eq!(state.commit_rename(), Err(RenameError::EmptyName));
        assert!(state.rename_draft.is_some());

        // Unknown category rejected by typed validation.
        state.rename_draft.as_mut().unwrap().name = "Deepest Sub".into();
        state.set_rename_category("UnknownType");
        assert_eq!(
            state.commit_rename_typed(&allowed),
            Err(RenameError::UnknownCategory)
        );

        // Valid name + updated allowed category commits cleanly and closes draft.
        state.set_rename_category("Leads");
        let act = state.commit_rename_typed(&allowed).expect("valid rename");
        assert_eq!(
            act,
            PresetBrowserAction::Rename {
                id: "u1".into(),
                new_name: "Deepest Sub".into(),
                category: "Leads".into(),
            }
        );
        assert!(state.rename_draft.is_none());
    }

    #[test]
    fn delete_requires_two_click_confirmation_and_rearms_safely() {
        let tokens = Tokens::default();
        let presets = sample_presets();
        let spec = PresetBrowserSpec::new("br", &presets);
        let mut state = PresetBrowserUiState::default();
        let mut bench = Bench::new((720.0, 480.0));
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
        let mut bench = Bench::new((760.0, 520.0));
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

        // Audition Keep / Revert actions.
        let keep_pos = centre(bench.rect("br.audition_keep"));
        bench.click(keep_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut slot_calls)
        });
        assert_eq!(last_action, Some(PresetBrowserAction::KeepAudition));

        let cancel_pos = centre(bench.rect("br.audition_cancel"));
        bench.click(cancel_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut slot_calls)
        });
        assert_eq!(last_action, Some(PresetBrowserAction::CancelAudition));
    }

    #[test]
    fn browser_row_menu_detail_pane_and_audio_preview_events() {
        let tokens = Tokens::default();
        let presets = sample_presets();
        let categories = vec!["Kicks".to_owned(), "Mallet".to_owned(), "Pads".to_owned()];
        let mut spec = PresetBrowserSpec::new("br", &presets)
            .with_detail_pane(true)
            .with_preview(true)
            .with_reveal(true)
            .with_categories(&categories);
        spec.mode = BrowserMode::FullSheet;
        spec.active_id = Some("u1");

        let mut state = PresetBrowserUiState::default();
        let mut bench = Bench::new((960.0, 560.0));
        let mut last_action: Option<PresetBrowserAction> = None;
        let mut detail_slot_seen = false;

        let step = |ui: &mut Ui,
                    state: &mut PresetBrowserUiState,
                    last: &mut Option<PresetBrowserAction>,
                    seen: &mut bool| {
            let (el, act) = preset_browser_with_detail(
                ui,
                &tokens,
                state,
                &spec,
                |_, _| None,
                |_, detail| {
                    *seen = true;
                    Some(block(100.0, 24.0).id(format!("detail.custom.{}", detail.item.id)))
                },
            );
            *last = act;
            el
        };

        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert!(detail_slot_seen);
        assert!(bench.ui.rect("br.detail").is_some());
        assert!(bench.ui.rect("detail.custom.u1").is_some());

        // Start audio preview from row button.
        let prev_u1 = centre(bench.rect("br.preview.u1"));
        bench.click(prev_u1, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert_eq!(
            last_action,
            Some(PresetBrowserAction::StartPreview("u1".into()))
        );

        // Host updates PreviewState to Playing; clicking again emits StopPreview.
        state.preview = PreviewState::playing("u1", 0.42);
        assert!((state.preview.progress().unwrap() - 0.42).abs() < 1e-3);
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        let stop_u1 = centre(bench.rect("br.preview.u1"));
        bench.click(stop_u1, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert_eq!(last_action, Some(PresetBrowserAction::StopPreview));

        // Open row context menu on u1 and trigger Duplicate.
        let menu_u1 = centre(bench.rect("br.menu.u1"));
        bench.click(menu_u1, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert_eq!(state.open_row_menu_id.as_deref(), Some("u1"));
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        let dup_pos = centre(bench.rect("br.menu_act.u1.duplicate"));
        bench.click(dup_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert_eq!(
            last_action,
            Some(PresetBrowserAction::RowMenu {
                id: "u1".into(),
                action: RowMenuAction::Duplicate,
            })
        );
        assert!(state.open_row_menu_id.is_none());

        // Trigger Rename from row menu -> opens rename bar -> select Pads -> confirm.
        let menu_u1 = centre(bench.rect("br.menu.u1"));
        bench.click(menu_u1, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        let ren_act_pos = centre(bench.rect("br.menu_act.u1.rename"));
        bench.click(ren_act_pos, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert_eq!(
            last_action,
            Some(PresetBrowserAction::RowMenu {
                id: "u1".into(),
                action: RowMenuAction::Rename,
            })
        );
        assert!(state.rename_draft.is_some());

        // Edit rename name & pick category "Pads" (index 2).
        state.rename_draft.as_mut().unwrap().name = "Sub Renamed".into();
        bench.frame(Input::default(), &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        let cat_pads = centre(bench.rect("br.rename_cat.2"));
        bench.click(cat_pads, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        let confirm = centre(bench.rect("br.rename_confirm"));
        bench.click(confirm, &mut |ui| {
            step(ui, &mut state, &mut last_action, &mut detail_slot_seen)
        });
        assert_eq!(
            last_action,
            Some(PresetBrowserAction::Rename {
                id: "u1".into(),
                new_name: "Sub Renamed".into(),
                category: "Pads".into(),
            })
        );
    }
}
