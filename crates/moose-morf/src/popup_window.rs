#![cfg_attr(not(windows), forbid(unsafe_code))]
#![deny(unsafe_code)]
//! Generic native OS floating popup window host backed by [`EditorWindows`].
//!
//! [`PopupWindowHost`] reconciles a caller-owned list of desired modal or utility dialogs (such as
//! Settings, About, Diagnostics, or License panels) against native OS top-level child windows,
//! with automatic graceful fallback to embedded overlay rendering whenever top-level windows are
//! unsupported, refused by the platform, disabled, or running under Wine/yabridge.

use std::cell::{Cell, RefCell};
use std::fmt::{self, Debug};
use std::rc::Rc;

use morf::host::View;
use morf::{El, Ui};
use morf_os::{
    Backdrop, FloatingWindowRole, OpenedWindow, Placement, PluginWindowEvent, UserIntent, WindowId,
    WindowRefused, WindowRequest, clamp_size_to_bounds,
};

use crate::editor::{DiagSessionSlot, with_diag_session_slot};
use crate::plugin::EditorWindows;

type OpenReply = Rc<RefCell<Option<Result<OpenedWindow, WindowRefused>>>>;

/// Returns `true` when native top-level floating popup windows are supported in this host session.
///
/// Checks [`WindowCaps::windows`](morf_os::WindowCaps::windows) and excludes Wine/yabridge
/// sessions on Windows where plugin-owned top-level child windows can behave unreliably across
/// bridge layers.
#[must_use]
pub fn supports_native_popups(wins: &EditorWindows) -> bool {
    wins.caps().windows && !morf_os::under_wine()
}

/// Specification for a native floating popup window managed by [`PopupWindowHost`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PopupWindowSpec {
    /// Window title displayed in the OS title bar.
    pub title: String,
    /// Initial logical `(width, height)` in points.
    pub size: (u32, u32),
    /// Minimum logical `(width, height)` in points.
    pub min_size: (u32, u32),
    /// Optional maximum logical `(width, height)` in points used to clamp `size`.
    pub max_size: Option<(u32, u32)>,
    /// Whether the user may resize the popup window.
    pub resizable: bool,
    /// Initial placement relative to the parent plugin editor.
    pub placement: Placement,
    /// Requested OS backdrop material (clamped by the platform to `WindowCaps::backdrop`).
    pub backdrop: Backdrop,
    /// Whether the window requests input focus when opened.
    pub focus: bool,
}

impl Default for PopupWindowSpec {
    fn default() -> Self {
        Self {
            title: String::new(),
            size: (420, 320),
            min_size: (280, 200),
            max_size: None,
            resizable: true,
            placement: Placement::Centered,
            backdrop: Backdrop::Opaque,
            focus: true,
        }
    }
}

impl PopupWindowSpec {
    /// Creates a modal floating dialog spec with `title` and initial logical `size`.
    ///
    /// Defaults to `min_size = size`, `max_size = None`, `resizable = true`,
    /// `placement = Placement::Centered`, `backdrop = Backdrop::Opaque`, and `focus = true`.
    #[must_use]
    pub fn new(title: impl Into<String>, size: (u32, u32)) -> Self {
        let clamped = (size.0.max(1), size.1.max(1));
        Self {
            title: title.into(),
            size: clamped,
            min_size: clamped,
            max_size: None,
            resizable: true,
            placement: Placement::Centered,
            backdrop: Backdrop::Opaque,
            focus: true,
        }
    }

    /// Sets the window title displayed in the OS title bar.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Sets the minimum logical `(width, height)` in points.
    #[must_use]
    pub fn min_size(mut self, min_size: (u32, u32)) -> Self {
        self.min_size = (min_size.0.max(1), min_size.1.max(1));
        self
    }

    /// Sets an upper logical `(width, height)` bound in points.
    #[must_use]
    pub fn max_size(mut self, max_size: (u32, u32)) -> Self {
        self.max_size = Some((max_size.0.max(1), max_size.1.max(1)));
        self
    }

    /// Sets whether the user can resize the floating popup window.
    #[must_use]
    pub fn resizable(mut self, resizable: bool) -> Self {
        self.resizable = resizable;
        self
    }

    /// Sets the initial placement relative to the parent plugin editor.
    #[must_use]
    pub fn placement(mut self, placement: Placement) -> Self {
        self.placement = placement;
        self
    }

    /// Sets the requested OS backdrop material.
    #[must_use]
    pub fn backdrop(mut self, backdrop: Backdrop) -> Self {
        self.backdrop = backdrop;
        self
    }

    /// Sets whether the popup window requests focus upon opening.
    #[must_use]
    pub fn focus(mut self, focus: bool) -> Self {
        self.focus = focus;
        self
    }

    /// Converts this specification into a [`WindowRequest`], clamping `size` to `[min_size, max_size]`.
    #[must_use]
    pub fn to_window_request(&self) -> WindowRequest {
        let min_size = (self.min_size.0.max(1), self.min_size.1.max(1));
        let size = clamp_size_to_bounds(self.size, min_size, self.max_size, None);
        WindowRequest {
            title: self.title.clone(),
            size,
            min_size,
            resizable: self.resizable,
            backdrop: self.backdrop,
            placement: self.placement,
            focus: self.focus,
        }
    }
}

enum EntryState {
    Opening {
        reply: OpenReply,
        opened_title: String,
        opened_backdrop: Backdrop,
        opened_size: (u32, u32),
        opened_min_size: (u32, u32),
        focus_on_open: bool,
    },
    Open {
        id: WindowId,
        granted_backdrop: Backdrop,
    },
}

struct Entry<K> {
    key: K,
    title: String,
    backdrop: Backdrop,
    size: (u32, u32),
    min_size: (u32, u32),
    content_revision: Option<u64>,
    revision: Rc<Cell<u64>>,
    closed_by_host: Rc<Cell<bool>>,
    dropped_unexpectedly: Rc<Cell<bool>>,
    state: EntryState,
}

impl<K> Entry<K> {
    fn bump_revision(&self) {
        self.revision.set(self.revision.get().wrapping_add(1));
    }
}

/// Reusable editor-thread controller reconciling keyed floating popup dialogs against
/// [`EditorWindows`], with automatic fallback to embedded overlays when native windows are
/// unavailable or refused.
pub struct PopupWindowHost<K> {
    enabled: bool,
    refused: bool,
    entries: Vec<Entry<K>>,
    orphaned: Vec<OpenReply>,
    closed: Vec<K>,
    failed: Vec<K>,
    pending_raise: Vec<K>,
    key_revisions: Vec<(K, u64)>,
    key_roles: Vec<(K, FloatingWindowRole)>,
}

impl<K: Debug> Debug for PopupWindowHost<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PopupWindowHost")
            .field("enabled", &self.enabled)
            .field("refused", &self.refused)
            .field("open_entries", &self.entries.len())
            .field("orphaned", &self.orphaned.len())
            .field("pending_closed", &self.closed)
            .finish()
    }
}

impl<K> Default for PopupWindowHost<K> {
    fn default() -> Self {
        Self::new(true)
    }
}

impl<K> Drop for PopupWindowHost<K> {
    fn drop(&mut self) {
        for entry in &self.entries {
            entry.closed_by_host.set(true);
        }
    }
}

impl<K> PopupWindowHost<K> {
    /// Creates a new popup window host. Pass `enabled = supports_native_popups(&wins)` (or a user
    /// preference combined with it) to start enabled only when native windows are supported.
    #[must_use]
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            refused: false,
            entries: Vec::new(),
            orphaned: Vec::new(),
            closed: Vec::new(),
            failed: Vec::new(),
            pending_raise: Vec::new(),
            key_revisions: Vec::new(),
            key_roles: Vec::new(),
        }
    }

    /// Returns `true` while native popup hosting is enabled and has not been refused by the
    /// platform.
    #[must_use]
    pub const fn is_native_active(&self) -> bool {
        self.enabled && !self.refused
    }

    /// Records an explicit semantic [`FloatingWindowRole`] for popup `key` so diagnostics and
    /// `ui_health_v1` attribute that child window without sniffing localized title strings.
    pub fn set_window_role(&mut self, key: K, role: FloatingWindowRole)
    where
        K: PartialEq,
    {
        if let Some((_, existing)) = self.key_roles.iter_mut().find(|(k, _)| *k == key) {
            *existing = role;
        } else {
            self.key_roles.push((key, role));
        }
    }

    /// Enables or disables native floating popups. Disabling closes open native popups on the next
    /// [`Self::sync`] (or immediately via [`Self::close_all`]). Platform refusal remains sticky.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Bumps the revision counter on every open child popup view so each rebuilds on its next tick.
    pub fn bump_revision(&self) {
        for entry in &self.entries {
            entry.bump_revision();
        }
    }

    /// Number of currently tracked popup entries (both opening and open).
    #[must_use]
    pub fn open_count(&self) -> usize {
        self.entries.len()
    }
}

impl<K: Copy + Eq + Debug + 'static> PopupWindowHost<K> {
    /// Bumps the revision counter of a single tracked popup view identified by `key`.
    pub fn bump_key_revision(&self, key: K) {
        if let Some(entry) = self.entries.iter().find(|e| e.key == key) {
            entry.bump_revision();
        }
    }

    /// Records an explicit content revision for `key`, invalidating only that popup's view when
    /// `revision` changes while leaving unchanged popups idle.
    pub fn set_content_revision(&mut self, key: K, revision: u64) {
        if let Some((_, stored)) = self.key_revisions.iter_mut().find(|(k, _)| *k == key) {
            if *stored == revision {
                return;
            }
            *stored = revision;
        } else {
            self.key_revisions.push((key, revision));
        }
        if let Some(entry) = self.entries.iter_mut().find(|e| e.key == key)
            && entry.content_revision != Some(revision)
        {
            entry.content_revision = Some(revision);
            entry.bump_revision();
        }
    }
    /// Requests that the open popup window for `key` be raised and focused on the next
    /// [`Self::sync`] without reopening it.
    pub fn raise(&mut self, key: K) {
        if !self.pending_raise.contains(&key) {
            self.pending_raise.push(key);
        }
    }

    /// Drains keys whose native child tick failed. The host switches to embedded rendering.
    pub fn take_failed(&mut self) -> Vec<K> {
        std::mem::take(&mut self.failed)
    }

    /// Drains keys of popup windows closed by the user/OS since the last call.
    pub fn take_closed(&mut self) -> Vec<K> {
        std::mem::take(&mut self.closed)
    }

    /// Returns `true` if `key` currently has an opening or open native popup window.
    #[must_use]
    pub fn is_key_open(&self, key: K) -> bool {
        self.entries.iter().any(|e| e.key == key)
    }

    /// Returns the granted (or pending requested) [`Backdrop`] for `key`, if currently tracked.
    #[must_use]
    pub fn granted_backdrop(&self, key: K) -> Option<Backdrop> {
        self.entries
            .iter()
            .find(|e| e.key == key)
            .map(|e| match e.state {
                EntryState::Open {
                    granted_backdrop, ..
                } => granted_backdrop,
                EntryState::Opening { .. } => e.backdrop,
            })
    }

    /// Polls pending open replies and OS window lifecycle events.
    ///
    /// Safe to call from [`View::changed`] so an idle main editor wakes immediately when a popup
    /// window is closed by the user or refused by the platform. Returns `true` if any popup
    /// closed, promoted to open, or fell back to embedded mode.
    pub fn poll(&mut self, wins: &EditorWindows) -> bool {
        let mut changed = self.reap_orphaned(wins);

        if !self.is_native_active() {
            return changed;
        }

        let mut refused = false;
        let mut promoted = false;
        let mut focus_after_open = Vec::new();
        for entry in &mut self.entries {
            let resolved = match &entry.state {
                EntryState::Opening {
                    reply,
                    opened_title,
                    opened_backdrop,
                    opened_size,
                    opened_min_size,
                    focus_on_open,
                } => reply.borrow().as_ref().copied().map(|res| {
                    (
                        res,
                        opened_title.clone(),
                        *opened_backdrop,
                        *opened_size,
                        *opened_min_size,
                        *focus_on_open,
                    )
                }),
                EntryState::Open { .. } => None,
            };
            if let Some((
                result,
                opened_title,
                opened_backdrop,
                opened_size,
                opened_min_size,
                focus_on_open,
            )) = resolved
            {
                match result {
                    Ok(opened) => {
                        if entry.title != opened_title {
                            wins.set_title(opened.id, &entry.title);
                        }
                        let granted_backdrop = if entry.backdrop != opened_backdrop {
                            wins.set_backdrop(opened.id, entry.backdrop);
                            Backdrop::grant(entry.backdrop, wins.caps())
                        } else {
                            opened.backdrop
                        };
                        if entry.size != opened_size || entry.min_size != opened_min_size {
                            wins.resize(opened.id, entry.size, entry.min_size);
                        }
                        entry.state = EntryState::Open {
                            id: opened.id,
                            granted_backdrop,
                        };
                        entry.bump_revision();
                        if focus_on_open {
                            focus_after_open.push(opened.id);
                        }
                        promoted = true;
                    }
                    Err(_reason) => {
                        refused = true;
                        break;
                    }
                }
            }
        }

        if promoted {
            changed = true;
        }

        if refused {
            self.refused = true;
            self.close_all(wins);
            return true;
        }

        if !focus_after_open.is_empty() {
            let intent_meta = wins.take_intent().map(|i| (i.serial(), i.time_ms()));
            for id in focus_after_open {
                let intent = match intent_meta {
                    Some((serial, time_ms)) => UserIntent::from_input(serial, time_ms),
                    None => UserIntent::from_input(0, 0),
                };
                wins.focus(id, intent);
            }
        }

        // Drain OS lifecycle events (title-bar / WM close).
        let mut newly_closed = Vec::new();
        for event in wins.drain_window_results() {
            let (Ok(PluginWindowEvent::Closed(id)) | Err(id)) = event else {
                continue;
            };
            if let Some(pos) = self
                .entries
                .iter()
                .position(|e| matches!(e.state, EntryState::Open { id: eid, .. } if eid == id))
            {
                let key = self.entries.remove(pos).key;
                if event.is_err() {
                    self.failed.push(key);
                    self.refused = true;
                } else {
                    newly_closed.push(key);
                }
            }
        }

        if self.refused {
            self.close_all(wins);
            changed = true;
        }

        // Defensive check: remove any Open entry whose native window is no longer live.
        self.entries.retain(|entry| match entry.state {
            EntryState::Open { id, .. }
                if !wins.is_open(id) || entry.dropped_unexpectedly.get() =>
            {
                newly_closed.push(entry.key);
                false
            }
            _ => true,
        });

        for key in newly_closed {
            self.key_revisions.retain(|(k, _)| *k != key);
            self.push_closed(key);
            changed = true;
        }

        changed
    }

    /// Reconciles native floating popup windows against `desired`.
    ///
    /// Returns `true` when native popups are active and the caller should skip embedded overlay
    /// rendering for these panels. Returns `false` when native popups are disabled, unsupported by
    /// the host (`!supports_native_popups(wins)`), or refused by the platform, in which case the
    /// caller should render embedded overlays instead.
    pub fn sync<F>(
        &mut self,
        wins: &EditorWindows,
        desired: &[(K, PopupWindowSpec)],
        mut build_view: F,
    ) -> bool
    where
        F: FnMut(K) -> Box<dyn View>,
    {
        let _ = self.poll(wins);

        if !self.is_native_active() || !supports_native_popups(wins) {
            self.close_all(wins);
            return false;
        }

        // Close windows no longer present in `desired`.
        let mut i = 0;
        while i < self.entries.len() {
            let key = self.entries[i].key;
            if !desired.iter().any(|(k, _)| *k == key) {
                let removed = self.entries.remove(i);
                self.close_entry(wins, removed);
            } else {
                i += 1;
            }
        }

        // Lazily consume single-use UserIntent only if we open or focus a window.
        let mut cached_intent: Option<Option<(u32, u32)>> = None;
        let mut next_intent = || {
            let meta = *cached_intent
                .get_or_insert_with(|| wins.take_intent().map(|i| (i.serial(), i.time_ms())));
            match meta {
                Some((serial, time_ms)) => UserIntent::from_input(serial, time_ms),
                None => UserIntent::from_input(0, 0),
            }
        };

        // Reconcile metadata updates and open newly desired popups.
        for (key, spec) in desired {
            let req = spec.to_window_request();
            if let Some(entry) = self.entries.iter_mut().find(|e| e.key == *key) {
                let mut entry_changed = false;
                if entry.title != spec.title {
                    entry.title.clone_from(&spec.title);
                    if let EntryState::Open { id, .. } = entry.state {
                        wins.set_title(id, &entry.title);
                    }
                    entry_changed = true;
                }
                if entry.backdrop != spec.backdrop {
                    entry.backdrop = spec.backdrop;
                    if let EntryState::Open {
                        id,
                        granted_backdrop,
                    } = &mut entry.state
                    {
                        wins.set_backdrop(*id, entry.backdrop);
                        *granted_backdrop = Backdrop::grant(entry.backdrop, wins.caps());
                    }
                    entry_changed = true;
                }
                if entry.size != req.size || entry.min_size != req.min_size {
                    entry.size = req.size;
                    entry.min_size = req.min_size;
                    if let EntryState::Open { id, .. } = entry.state {
                        wins.resize(id, entry.size, entry.min_size);
                    }
                    entry_changed = true;
                }
                if entry_changed {
                    entry.bump_revision();
                }
                continue;
            }

            // Do not immediately reopen a window that the user just closed and the caller has not
            // yet acknowledged via `take_closed()`.
            if self.closed.contains(key) {
                continue;
            }

            let opened_size = req.size;
            let opened_min_size = req.min_size;
            let revision = Rc::new(Cell::new(1));
            let closed_by_host = Rc::new(Cell::new(false));
            let dropped_unexpectedly = Rc::new(Cell::new(false));
            let diag_session = wins.diag_session_slot();
            let inner = wins.with_diag_session(|| build_view(*key));
            let wrapped = PopupChildView {
                inner,
                revision: Rc::clone(&revision),
                seen_revision: 0,
                warmup_frames: 2,
                closed_by_host: Rc::clone(&closed_by_host),
                dropped_unexpectedly: Rc::clone(&dropped_unexpectedly),
                diag_session,
            };
            let role = self
                .key_roles
                .iter()
                .find(|(k, _)| *k == *key)
                .map_or(FloatingWindowRole::Popup, |(_, role)| *role);
            let reply = wins.queue_open_with_role(req, role, next_intent(), wrapped);
            let initial_content_revision = self
                .key_revisions
                .iter()
                .find(|(k, _)| *k == *key)
                .map(|(_, rev)| *rev);
            self.entries.push(Entry {
                key: *key,
                title: spec.title.clone(),
                backdrop: spec.backdrop,
                size: opened_size,
                min_size: opened_min_size,
                content_revision: initial_content_revision,
                revision,
                closed_by_host,
                dropped_unexpectedly,
                state: EntryState::Opening {
                    reply,
                    opened_title: spec.title.clone(),
                    opened_backdrop: spec.backdrop,
                    opened_size,
                    opened_min_size,
                    focus_on_open: false,
                },
            });
        }

        // Focus/raise requested open windows (or defer focus until an Opening window resolves).
        for key in std::mem::take(&mut self.pending_raise) {
            if let Some(entry) = self.entries.iter_mut().find(|e| e.key == key) {
                match &mut entry.state {
                    EntryState::Open { id, .. } => wins.focus(*id, next_intent()),
                    EntryState::Opening { focus_on_open, .. } => *focus_on_open = true,
                }
            }
        }

        true
    }

    /// Closes all tracked popup windows and reaps any resolved orphaned open replies.
    pub fn close_all(&mut self, wins: &EditorWindows) {
        self.pending_raise.clear();
        self.key_revisions.clear();
        let entries = std::mem::take(&mut self.entries);
        for entry in entries {
            self.close_entry(wins, entry);
        }
        let _ = self.reap_orphaned(wins);
    }

    fn close_entry(&mut self, wins: &EditorWindows, entry: Entry<K>) {
        self.key_revisions.retain(|(k, _)| *k != entry.key);
        entry.closed_by_host.set(true);
        match entry.state {
            EntryState::Open { id, .. } => wins.close(id),
            EntryState::Opening { reply, .. } => {
                let resolved = reply.borrow().as_ref().copied();
                match resolved {
                    Some(Ok(opened)) => wins.close(opened.id),
                    Some(Err(_)) => {}
                    None => self.orphaned.push(reply),
                }
            }
        }
    }

    fn reap_orphaned(&mut self, wins: &EditorWindows) -> bool {
        let mut reaped = false;
        self.orphaned.retain(|reply| {
            let Some(res) = reply.borrow().as_ref().copied() else {
                return true;
            };
            if let Ok(opened) = res {
                wins.close(opened.id);
            }
            reaped = true;
            false
        });
        reaped
    }

    fn push_closed(&mut self, key: K) {
        if !self.closed.contains(&key) {
            self.closed.push(key);
        }
    }
}

/// Thin wrapper around a caller-supplied child [`View`] providing warmup ticks, revision-driven
/// invalidation, reflow-by-default resizing, and unexpected-drop tracking.
struct PopupChildView {
    inner: Box<dyn View>,
    revision: Rc<Cell<u64>>,
    seen_revision: u64,
    warmup_frames: u8,
    closed_by_host: Rc<Cell<bool>>,
    dropped_unexpectedly: Rc<Cell<bool>>,
    diag_session: Rc<RefCell<DiagSessionSlot>>,
}

impl Drop for PopupChildView {
    fn drop(&mut self) {
        if !self.closed_by_host.get() {
            self.dropped_unexpectedly.set(true);
        }
    }
}

impl View for PopupChildView {
    fn build(&mut self, ui: &mut Ui) -> El {
        self.warmup_frames = self.warmup_frames.saturating_sub(1);
        self.seen_revision = self.revision.get();
        with_diag_session_slot(&self.diag_session, || self.inner.build(ui))
    }

    fn changed(&mut self) -> bool {
        self.warmup_frames > 0
            || self.revision.get() != self.seen_revision
            || with_diag_session_slot(&self.diag_session, || self.inner.changed())
    }

    fn wants_frame(&self) -> bool {
        self.warmup_frames > 0
            || with_diag_session_slot(&self.diag_session, || self.inner.wants_frame())
    }

    crate::delegate_view_methods!(wrapped inner, with_diag_session_slot, diag_session:
        after_frame, cancel, on_close_requested, host_bounds, user_scale_override,
        request_resize, rescaled, viewport_changed, claims_key, still,
        hover_only_on_target_change, min_size
    );
}
