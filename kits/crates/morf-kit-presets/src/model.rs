//! Pure headless preset entry, filter, sort, rename validation, detail, and query helpers.

use std::cmp::Ordering;
use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;

/// A single preset item shown in a preset browser or queried with [`query_presets`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresetEntry {
    pub id: String,
    pub name: String,
    pub folder: String,
    pub author: String,
    pub tags: Vec<String>,
    pub is_user: bool,
    pub is_favorite: bool,
    pub rating: u8,
    pub description: String,
    pub notes: String,
    pub path: String,
    pub modified_unix_secs: i64,
}

/// Alias for [`PresetEntry`].
pub type PresetItem = PresetEntry;

impl PresetEntry {
    /// Construct a preset entry with required `id`, `name`, and `folder`/category.
    #[must_use]
    pub fn new(id: impl Into<String>, name: impl Into<String>, folder: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            folder: folder.into(),
            author: String::new(),
            tags: Vec::new(),
            is_user: false,
            is_favorite: false,
            rating: 0,
            description: String::new(),
            notes: String::new(),
            path: String::new(),
            modified_unix_secs: 0,
        }
    }

    #[must_use]
    pub fn with_author(mut self, author: impl Into<String>) -> Self {
        self.author = author.into();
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
    pub const fn with_modified_unix_secs(mut self, secs: i64) -> Self {
        self.modified_unix_secs = secs;
        self
    }

    #[must_use]
    pub const fn with_rating(mut self, rating: u8) -> Self {
        self.rating = if rating > 5 { 5 } else { rating };
        self
    }

    #[must_use]
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }

    #[must_use]
    pub fn with_notes(mut self, notes: impl Into<String>) -> Self {
        self.notes = notes.into();
        self
    }

    #[must_use]
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = path.into();
        self
    }
}

/// Top-level shelf filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PresetShelf {
    #[default]
    All,
    Factory,
    User,
    Favorites,
}

impl PresetShelf {
    pub const ALL: [Self; 4] = [Self::All, Self::Factory, Self::User, Self::Favorites];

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
    pub const fn next(self) -> Self {
        match self {
            Self::All => Self::Factory,
            Self::Factory => Self::User,
            Self::User => Self::Favorites,
            Self::Favorites => Self::All,
        }
    }

    #[must_use]
    pub const fn matches(self, item: &PresetEntry) -> bool {
        match self {
            Self::All => true,
            Self::Factory => !item.is_user,
            Self::User => item.is_user,
            Self::Favorites => item.is_favorite,
        }
    }
}

/// Primary sort key for [`query_presets`].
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

    pub const fn toggle_reverse(&mut self) {
        self.reversed = !self.reversed;
    }

    pub const fn select(&mut self, mode: PresetSort) {
        if self.mode as u8 == mode as u8 {
            self.reversed = !self.reversed;
        } else {
            self.mode = mode;
            self.reversed = false;
        }
    }

    /// Deterministic comparator for two [`PresetEntry`] items under this sort order.
    #[must_use]
    pub fn compare(self, a: &PresetEntry, b: &PresetEntry) -> Ordering {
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

        let primary = match self.mode {
            PresetSort::Name => by_name(),
            PresetSort::Date => b
                .modified_unix_secs
                .cmp(&a.modified_unix_secs)
                .then_with(by_name),
            PresetSort::Creator => a
                .author
                .is_empty()
                .cmp(&b.author.is_empty())
                .then_with(|| {
                    a.author
                        .to_ascii_lowercase()
                        .cmp(&b.author.to_ascii_lowercase())
                })
                .then_with(by_name),
            PresetSort::Favorites => b
                .is_favorite
                .cmp(&a.is_favorite)
                .then_with(|| b.rating.cmp(&a.rating))
                .then_with(by_name),
            PresetSort::Category => a
                .folder
                .is_empty()
                .cmp(&b.folder.is_empty())
                .then_with(|| {
                    a.folder
                        .to_ascii_lowercase()
                        .cmp(&b.folder.to_ascii_lowercase())
                })
                .then_with(by_name),
        };

        if self.reversed {
            primary.reverse()
        } else {
            primary
        }
    }
}

/// Multi-facet filter descriptor for [`query_presets`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PresetFilter {
    pub shelf: PresetShelf,
    pub folder: Option<String>,
    pub creator: Option<String>,
    pub tags: Vec<String>,
    pub query: String,
}

impl PresetFilter {
    /// Returns `true` when `item` satisfies every active shelf, facet, and query term.
    #[must_use]
    pub fn matches(&self, item: &PresetEntry) -> bool {
        if !self.shelf.matches(item) {
            return false;
        }
        if let Some(folder) = self.folder.as_deref().filter(|f| !f.is_empty())
            && !item.folder.eq_ignore_ascii_case(folder)
        {
            return false;
        }
        if let Some(creator) = self.creator.as_deref().filter(|c| !c.is_empty())
            && !item.author.eq_ignore_ascii_case(creator)
        {
            return false;
        }
        for tag in &self.tags {
            let tag = tag.trim();
            if tag.is_empty() {
                continue;
            }
            if !item.tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                return false;
            }
        }

        let needle = self.query.trim().to_ascii_lowercase();
        if needle.is_empty() {
            return true;
        }

        let name = item.name.to_ascii_lowercase();
        let folder = item.folder.to_ascii_lowercase();
        let author = item.author.to_ascii_lowercase();
        let desc = item.description.to_ascii_lowercase();
        let notes = item.notes.to_ascii_lowercase();
        needle.split_whitespace().all(|term| {
            name.contains(term)
                || folder.contains(term)
                || author.contains(term)
                || desc.contains(term)
                || notes.contains(term)
                || item
                    .tags
                    .iter()
                    .any(|tag| tag.to_ascii_lowercase().contains(term))
        })
    }

    #[must_use]
    pub fn has_tag(&self, tag: &str) -> bool {
        self.tags.iter().any(|t| t.eq_ignore_ascii_case(tag))
    }

    pub fn toggle_tag(&mut self, tag: &str) {
        if let Some(pos) = self.tags.iter().position(|t| t.eq_ignore_ascii_case(tag)) {
            self.tags.remove(pos);
        } else if !tag.trim().is_empty() {
            self.tags.push(tag.trim().to_owned());
        }
    }

    pub fn clear_facets(&mut self) {
        self.folder = None;
        self.creator = None;
        self.tags.clear();
        self.query.clear();
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.shelf != PresetShelf::All
            || self.folder.as_deref().is_some_and(|f| !f.is_empty())
            || self.creator.as_deref().is_some_and(|c| !c.is_empty())
            || !self.tags.is_empty()
            || !self.query.trim().is_empty()
    }
}

/// Host-driven audio preview transport state for the active preset.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum PreviewState {
    #[default]
    Idle,
    Loading {
        id: String,
    },
    Playing {
        id: String,
        progress: f32,
    },
}

impl PreviewState {
    #[must_use]
    pub fn playing(id: impl Into<String>, progress: f32) -> Self {
        Self::Playing {
            id: id.into(),
            progress: if progress.is_finite() {
                progress.clamp(0.0, 1.0)
            } else {
                0.0
            },
        }
    }

    #[must_use]
    pub fn active_id(&self) -> Option<&str> {
        match self {
            Self::Idle => None,
            Self::Loading { id } | Self::Playing { id, .. } => Some(id.as_str()),
        }
    }

    #[must_use]
    pub fn is_playing_id(&self, id: &str) -> bool {
        matches!(self, Self::Playing { id: active, .. } if active == id)
    }

    #[must_use]
    pub fn is_loading_id(&self, id: &str) -> bool {
        matches!(self, Self::Loading { id: active } if active == id)
    }

    #[must_use]
    pub fn progress(&self) -> Option<f32> {
        match self {
            Self::Playing { progress, .. } => Some(*progress),
            Self::Idle | Self::Loading { .. } => None,
        }
    }
}

/// Validation failure returned by [`RenameDraft::validate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameError {
    EmptyName,
    EmptyCategory,
}

impl fmt::Display for RenameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => f.write_str("preset name cannot be empty"),
            Self::EmptyCategory => f.write_str("preset category cannot be empty"),
        }
    }
}

impl Error for RenameError {}

/// In-flight rename draft for a preset row or detail pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameDraft {
    pub id: String,
    pub name: String,
    pub category: String,
}

impl RenameDraft {
    #[must_use]
    pub fn from_item(item: &PresetEntry) -> Self {
        Self {
            id: item.id.clone(),
            name: item.name.clone(),
            category: item.folder.clone(),
        }
    }

    pub fn validate(&self) -> Result<(String, String), RenameError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(RenameError::EmptyName);
        }
        Ok((name.to_owned(), self.category.trim().to_owned()))
    }

    pub fn validate_typed(&self, require_category: bool) -> Result<(String, String), RenameError> {
        let (name, category) = self.validate()?;
        if require_category && category.is_empty() {
            return Err(RenameError::EmptyCategory);
        }
        Ok((name, category))
    }
}

/// Standard row context-menu actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowMenuAction {
    Load,
    ToggleFavorite,
    Rename,
    Delete,
    RevealInFileManager,
    CopyPath,
}

impl RowMenuAction {
    #[must_use]
    pub const fn label(self, is_favorite: bool) -> &'static str {
        match self {
            Self::Load => "Load",
            Self::ToggleFavorite => {
                if is_favorite {
                    "Unfavorite"
                } else {
                    "Favorite"
                }
            }
            Self::Rename => "Rename",
            Self::Delete => "Delete",
            Self::RevealInFileManager => "Reveal in File Manager",
            Self::CopyPath => "Copy Path",
        }
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Load => "load",
            Self::ToggleFavorite => "favorite",
            Self::Rename => "rename",
            Self::Delete => "delete",
            Self::RevealInFileManager => "reveal",
            Self::CopyPath => "copy-path",
        }
    }

    #[must_use]
    pub const fn is_danger(self) -> bool {
        matches!(self, Self::Delete)
    }

    #[must_use]
    pub fn available_for(item: &PresetEntry, allow_delete: bool, allow_reveal: bool) -> Vec<Self> {
        let mut actions = vec![Self::Load, Self::ToggleFavorite];
        if item.is_user {
            actions.push(Self::Rename);
            if allow_delete {
                actions.push(Self::Delete);
            }
        }
        if !item.path.is_empty() {
            if allow_reveal {
                actions.push(Self::RevealInFileManager);
            }
            actions.push(Self::CopyPath);
        }
        actions
    }
}

/// View model passed to [`crate::slots::preset_detail_pane`].
#[derive(Debug, Clone)]
pub struct PresetDetailModel<'a> {
    pub item: &'a PresetEntry,
    pub preview: PreviewState,
    pub allow_rename: bool,
    pub allow_delete: bool,
    pub allow_reveal: bool,
}

impl<'a> PresetDetailModel<'a> {
    #[must_use]
    pub fn from_item(item: &'a PresetEntry, preview: PreviewState) -> Self {
        Self {
            item,
            preview,
            allow_rename: item.is_user,
            allow_delete: item.is_user,
            allow_reveal: !item.path.is_empty(),
        }
    }

    #[must_use]
    pub const fn with_permissions(
        mut self,
        allow_rename: bool,
        allow_delete: bool,
        allow_reveal: bool,
    ) -> Self {
        self.allow_rename = allow_rename;
        self.allow_delete = allow_delete;
        self.allow_reveal = allow_reveal;
        self
    }
}

/// Collect unique, sorted non-empty folder names visible under `shelf`.
#[must_use]
pub fn collect_folders(presets: &[PresetEntry], shelf: PresetShelf) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in presets {
        if shelf.matches(item) && !item.folder.is_empty() {
            set.insert(item.folder.clone());
        }
    }
    set.into_iter().collect()
}

/// Collect unique, sorted non-empty creator/author names visible under `shelf`.
#[must_use]
pub fn collect_creators(presets: &[PresetEntry], shelf: PresetShelf) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in presets {
        if shelf.matches(item) {
            let author = item.author.trim();
            if !author.is_empty() {
                set.insert(author.to_owned());
            }
        }
    }
    set.into_iter().collect()
}

/// Collect unique, sorted non-empty tags visible under `shelf`.
#[must_use]
pub fn collect_tags(presets: &[PresetEntry], shelf: PresetShelf) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in presets {
        if shelf.matches(item) {
            for tag in &item.tags {
                let tag = tag.trim();
                if !tag.is_empty() {
                    set.insert(tag.to_owned());
                }
            }
        }
    }
    set.into_iter().collect()
}

/// Filter `presets` by shelf, optional folder, and case-insensitive substring query.
#[must_use]
pub fn filter_presets<'a>(
    presets: &'a [PresetEntry],
    shelf: PresetShelf,
    folder: Option<&str>,
    query: &str,
) -> Vec<&'a PresetEntry> {
    let filter = PresetFilter {
        shelf,
        folder: folder.map(str::to_owned),
        creator: None,
        tags: Vec::new(),
        query: query.to_owned(),
    };
    query_presets(presets, &filter, PresetSortOrder::default())
}

/// Filter and deterministically sort `presets` using `filter` and `sort`.
#[must_use]
pub fn query_presets<'a>(
    presets: &'a [PresetEntry],
    filter: &PresetFilter,
    sort: PresetSortOrder,
) -> Vec<&'a PresetEntry> {
    let mut out: Vec<&'a PresetEntry> =
        presets.iter().filter(|item| filter.matches(item)).collect();
    out.sort_by(|a, b| sort.compare(a, b));
    out
}

/// Wrapping prev/next stepping across a list of length `len`.
#[must_use]
pub fn step_index(len: usize, current: Option<usize>, forward: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match current.filter(|&i| i < len) {
        Some(i) if forward => (i + 1) % len,
        Some(i) => {
            if i == 0 {
                len - 1
            } else {
                i - 1
            }
        }
        None if forward => 0,
        None => len - 1,
    })
}

/// Case-insensitive multi-field substring match (returns `true` if `query` is blank).
#[must_use]
pub fn matches_query(query: &str, fields: &[&str]) -> bool {
    let needle = query.trim().to_lowercase();
    needle.is_empty()
        || fields
            .iter()
            .any(|field| field.to_lowercase().contains(&needle))
}
