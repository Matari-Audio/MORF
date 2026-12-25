//! Headless preset browser state machine (`PresetBrowserController`).
//!
//! Owns the non-visual browser lifecycle shared across plugin preset browsers:
//! open/close, audition-snapshot capture and deleted-ID-safe Escape restore,
//! live search/shelf/facet/sort state, wrapping list/window stepping, inline
//! Save/Rename form state, 2-step overwrite and 2-click delete confirmation,
//! and a unified Escape hierarchy.

use std::ops::Range;

use crate::model::{PresetFilter, PresetShelf, PresetSortOrder, step_index};

/// Active inline form inside the preset browser.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum BrowserForm<Id> {
    #[default]
    None,
    Save,
    Rename(Id),
}

/// Result of pressing Escape inside the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EscapeEffect {
    /// Escape closed an active Save or Rename inline form.
    ClosedForm,
    /// Escape cancelled a pending 2-click delete confirmation.
    ClearedDelete,
    /// Escape cleared the active search query.
    ClearedQuery,
    /// Nothing nested was active — caller should close/cancel the browser.
    CloseBrowser,
}

#[derive(Debug, Clone)]
struct RestoreState<Id, S> {
    snapshot: S,
    active: Option<Id>,
    dirty: bool,
}

/// Headless preset browser controller generic over preset identifier `Id` and
/// optional audition-restore snapshot `S`.
#[derive(Debug, Clone)]
pub struct PresetBrowserController<Id, S = ()> {
    pub active: Option<Id>,
    pub dirty: bool,
    pub open: bool,
    pub query: String,
    pub shelf: PresetShelf,
    pub folder: Option<String>,
    pub creator: Option<String>,
    pub active_tags: Vec<String>,
    pub sort: PresetSortOrder,
    pub highlighted: Option<usize>,
    pub scroll_top: usize,
    pub form: BrowserForm<Id>,
    pub form_name: String,
    pub form_category: String,
    pub overwrite_armed_name: Option<String>,
    pub delete_armed: Option<Id>,
    pub status: Option<String>,
    pub opened_this_frame: bool,
    pub focus_form_next: bool,
    restore: Option<RestoreState<Id, S>>,
}

impl<Id, S> Default for PresetBrowserController<Id, S> {
    fn default() -> Self {
        Self::new()
    }
}

impl<Id, S> PresetBrowserController<Id, S> {
    /// Create a closed, clean preset browser controller.
    #[must_use]
    pub fn new() -> Self {
        Self {
            active: None,
            dirty: false,
            open: false,
            query: String::new(),
            shelf: PresetShelf::All,
            folder: None,
            creator: None,
            active_tags: Vec::new(),
            sort: PresetSortOrder::default(),
            highlighted: None,
            scroll_top: 0,
            form: BrowserForm::None,
            form_name: String::new(),
            form_category: String::new(),
            overwrite_armed_name: None,
            delete_armed: None,
            status: None,
            opened_this_frame: false,
            focus_form_next: false,
            restore: None,
        }
    }

    /// Snapshot current shelf/folder/creator/tags/query into a [`PresetFilter`].
    #[must_use]
    pub fn as_filter(&self) -> PresetFilter {
        PresetFilter {
            shelf: self.shelf,
            folder: self.folder.clone(),
            creator: self.creator.clone(),
            tags: self.active_tags.clone(),
            query: self.query.clone(),
        }
    }

    /// Toggle a creator facet (clicking the active creator clears it).
    pub fn toggle_creator(&mut self, creator: &str) {
        if self
            .creator
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case(creator))
        {
            self.creator = None;
        } else if !creator.trim().is_empty() {
            self.creator = Some(creator.trim().to_owned());
        }
        self.scroll_top = 0;
    }

    /// Toggle a tag facet.
    pub fn toggle_tag(&mut self, tag: &str) {
        if let Some(pos) = self
            .active_tags
            .iter()
            .position(|t| t.eq_ignore_ascii_case(tag))
        {
            self.active_tags.remove(pos);
        } else if !tag.trim().is_empty() {
            self.active_tags.push(tag.trim().to_owned());
        }
        self.scroll_top = 0;
    }

    /// Mark the active sound modified relative to the loaded preset.
    pub const fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// True while a Save or Rename inline form is open.
    #[must_use]
    pub const fn has_form(&self) -> bool {
        !matches!(self.form, BrowserForm::None)
    }

    /// True if a restore snapshot is currently held (audition session active).
    #[must_use]
    pub const fn has_restore(&self) -> bool {
        self.restore.is_some()
    }

    /// Open the browser without a restore snapshot.
    pub fn open_plain(&mut self) {
        if !self.open {
            self.open = true;
            self.opened_this_frame = true;
            self.overwrite_armed_name = None;
            self.delete_armed = None;
            self.status = None;
        }
    }

    /// Open the browser and capture a restore snapshot if it was previously closed.
    pub fn open_with(&mut self, snapshot: S)
    where
        Id: Clone,
    {
        if !self.open {
            self.query.clear();
            self.restore = Some(RestoreState {
                snapshot,
                active: self.active.clone(),
                dirty: self.dirty,
            });
            self.open = true;
            self.opened_this_frame = true;
            self.overwrite_armed_name = None;
            self.delete_armed = None;
            self.status = None;
        }
    }

    /// Replace the stored restore snapshot (for example after saving a new user preset
    /// while the browser stays open so Cancel restores the newly saved state).
    pub fn update_restore_snapshot(&mut self, snapshot: S, active: Option<Id>, dirty: bool) {
        self.restore = Some(RestoreState {
            snapshot,
            active,
            dirty,
        });
    }

    /// Close the browser and keep the currently auditioned preset.
    pub fn close_keep(&mut self) {
        self.open = false;
        self.form = BrowserForm::None;
        self.query.clear();
        self.restore = None;
        self.overwrite_armed_name = None;
        self.delete_armed = None;
        self.status = None;
        self.opened_this_frame = false;
    }

    /// Close the browser and return the captured restore snapshot, guarding against
    /// restoring an `Id` that was deleted while the browser was open.
    pub fn close_cancel(&mut self, id_exists: impl Fn(&Id) -> bool) -> Option<S> {
        self.open = false;
        self.form = BrowserForm::None;
        self.query.clear();
        self.overwrite_armed_name = None;
        self.delete_armed = None;
        self.status = None;
        self.opened_this_frame = false;
        let restore = self.restore.take()?;
        let had_active = restore.active.is_some();
        let restored_active = restore.active.filter(|id| id_exists(id));
        let was_deleted = had_active && restored_active.is_none();
        self.dirty = restore.dirty || was_deleted;
        self.active = restored_active;
        Some(restore.snapshot)
    }

    /// Record that `id` was successfully loaded.
    pub fn on_loaded(&mut self, id: Id) {
        self.active = Some(id);
        self.dirty = false;
        self.status = None;
        self.delete_armed = None;
    }

    /// Record that `id` was deleted, scrubbing both `active` and any held restore
    /// snapshot so a subsequent Cancel/Escape never restores a deleted ID.
    pub fn on_deleted(&mut self, id: &Id)
    where
        Id: PartialEq,
    {
        if self.active.as_ref() == Some(id) {
            self.active = None;
            self.dirty = true;
        }
        if let Some(restore) = &mut self.restore
            && restore.active.as_ref() == Some(id)
        {
            restore.active = None;
            restore.dirty = true;
        }
        if self.delete_armed.as_ref() == Some(id) {
            self.delete_armed = None;
        }
        self.status = None;
    }

    /// Enter inline Save form with a default name.
    pub fn begin_save(&mut self, default_name: impl Into<String>) {
        self.form = BrowserForm::Save;
        self.form_name = default_name.into();
        self.overwrite_armed_name = None;
        self.delete_armed = None;
        self.status = None;
        self.focus_form_next = true;
    }

    /// Enter inline Rename form for `id`.
    pub fn begin_rename(&mut self, id: Id, current_name: impl Into<String>) {
        self.form = BrowserForm::Rename(id);
        self.form_name = current_name.into();
        self.overwrite_armed_name = None;
        self.delete_armed = None;
        self.status = None;
        self.focus_form_next = true;
    }

    /// Cancel the active inline form.
    pub fn cancel_form(&mut self) {
        self.form = BrowserForm::None;
        self.overwrite_armed_name = None;
        self.status = None;
    }

    /// Disarm overwrite confirmation whenever the user edits `form_name`.
    pub fn on_form_name_edited(&mut self, previous: &str) {
        if self.form_name != previous && self.overwrite_armed_name.take().is_some() {
            self.status = None;
        }
    }

    /// True when `overwrite_armed_name` matches the current trimmed `form_name`.
    #[must_use]
    pub fn is_overwrite_armed(&self) -> bool {
        self.overwrite_armed_name
            .as_deref()
            .is_some_and(|armed| armed.eq_ignore_ascii_case(self.form_name.trim()))
    }

    /// Two-step overwrite confirmation: first call arms `trimmed_name` and returns
    /// `false`; second call with the same name (case-insensitive) clears arming and
    /// returns `true`.
    pub fn arm_or_confirm_overwrite(&mut self, trimmed_name: &str) -> bool {
        if self
            .overwrite_armed_name
            .as_deref()
            .is_some_and(|armed| armed.eq_ignore_ascii_case(trimmed_name))
        {
            self.overwrite_armed_name = None;
            true
        } else {
            self.overwrite_armed_name = Some(trimmed_name.to_owned());
            false
        }
    }

    /// Two-click delete confirmation: first call arms `id` and returns `false`;
    /// second call with the same `id` clears arming and returns `true`.
    pub fn arm_or_confirm_delete(&mut self, id: Id) -> bool
    where
        Id: PartialEq,
    {
        if self.delete_armed.as_ref() == Some(&id) {
            self.delete_armed = None;
            true
        } else {
            self.delete_armed = Some(id);
            self.form = BrowserForm::None;
            false
        }
    }

    /// Unified Escape key hierarchy:
    /// 1. Active inline form -> closes form (`ClosedForm`)
    /// 2. Armed delete confirmation -> cancels delete (`ClearedDelete`)
    /// 3. Non-empty search query (when `clear_query_first`) -> clears query (`ClearedQuery`)
    /// 4. Otherwise -> signals caller to close/cancel browser (`CloseBrowser`)
    pub fn handle_escape(&mut self, clear_query_first: bool) -> EscapeEffect {
        if self.has_form() {
            self.cancel_form();
            return EscapeEffect::ClosedForm;
        }
        if self.delete_armed.take().is_some() {
            self.status = None;
            return EscapeEffect::ClearedDelete;
        }
        if clear_query_first && !self.query.is_empty() {
            self.query.clear();
            self.highlighted = None;
            self.scroll_top = 0;
            return EscapeEffect::ClearedQuery;
        }
        EscapeEffect::CloseBrowser
    }

    /// Step the highlighted row forward or backward with wrap-around.
    pub fn step_highlight(
        &mut self,
        len: usize,
        fallback_current: Option<usize>,
        forward: bool,
    ) -> Option<usize> {
        let next = step_index(len, self.highlighted.or(fallback_current), forward)?;
        self.highlighted = Some(next);
        Some(next)
    }

    /// Clamp `scroll_top` so a paginated window of `visible` rows stays in bounds.
    pub fn clamp_window(&mut self, total: usize, visible: usize) {
        let max_top = total.saturating_sub(visible);
        self.scroll_top = self.scroll_top.min(max_top);
    }

    /// Step `scroll_top` by `delta` within `[0, total.saturating_sub(visible)]`.
    pub fn step_window(&mut self, delta: isize, total: usize, visible: usize) {
        let max_top = total.saturating_sub(visible);
        if delta < 0 {
            self.scroll_top = self.scroll_top.saturating_sub(delta.unsigned_abs());
        } else {
            self.scroll_top = self.scroll_top.saturating_add(delta as usize).min(max_top);
        }
    }

    /// Visible index range for a paginated list of length `total`.
    #[must_use]
    pub fn page_range(&self, total: usize, visible: usize) -> Range<usize> {
        let start = self.scroll_top.min(total.saturating_sub(visible));
        let end = (start + visible).min(total);
        start..end
    }
}
