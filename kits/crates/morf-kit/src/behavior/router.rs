//! Who owns Escape and outside presses this frame.
//!
//! The owner is fixed once per frame, from what was open when the frame began. That is what stops
//! a cascade: closing the top layer cannot hand the same Escape to the layer under it, whatever
//! order the widgets are built in.

use std::any::TypeId;
use std::cell::RefCell;

use morf::prelude::{Buttons, Key as MorfKey};
use morf::raw::MemoToken;
use morf::{Id, Ui};

use crate::value::BindingKey;

/// One behaviour on one element.
pub(super) type Key = (Id, TypeId);

const MAX_CONSUMED_ESCAPES: usize = 16;

thread_local! {
    /// Recent `(ui_id, frame, theme_gen)` tokens whose Escape press has already been claimed.
    /// Keyed by [`MemoToken`] so `&Ui`-only surfaces (such as `CurveSurface`) participate in the
    /// same authoritative Escape channel as `&mut Ui` surfaces.
    static CONSUMED_ESCAPES: RefCell<Vec<MemoToken>> = const { RefCell::new(Vec::new()) };
}

struct ActiveEdit {
    key: Key,
    binding_key: Option<BindingKey>,
    last_seen: MemoToken,
    reset_slot: fn(&mut Ui, Id),
    closer: Option<Box<dyn FnOnce()>>,
}

#[derive(Default)]
pub(super) struct Router {
    token: Option<MemoToken>,
    prune_token: Option<MemoToken>,
    prev_prune_token: Option<MemoToken>,
    /// Open gestures and layers, oldest first.
    gestures: Vec<Key>,
    layers: Vec<Key>,
    /// Behaviours holding non-default slot state (`focused` / `primary` / `other`) even when closed.
    tracked: Vec<Key>,
    /// Active host/store-bound `Value` edits that must emit terminal `end()` immediately if their
    /// control disappears, is replaced by a different binding, or the `Ui` is torn down.
    active_edits: Vec<ActiveEdit>,
    buttons: Buttons,
    frame: Turn,
}

impl std::fmt::Debug for Router {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Router")
            .field("token", &self.token)
            .field("prune_token", &self.prune_token)
            .field("gestures", &self.gestures)
            .field("layers", &self.layers)
            .field("tracked", &self.tracked)
            .field("active_edits", &self.active_edits.len())
            .field("buttons", &self.buttons)
            .field("frame", &self.frame)
            .finish()
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        for mut entry in self.active_edits.drain(..) {
            if let Some(closer) = entry.closer.take() {
                closer();
            }
        }
    }
}

/// What the router settled for one frame.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Turn {
    /// The newest open gesture, or else the top layer.
    pub(super) escape: Option<Key>,
    pub(super) top_layer: Option<Key>,
    /// The buttons held last frame and this frame.
    pub(super) was: Buttons,
    pub(super) now: Buttons,
}

fn router(ui: &mut Ui) -> &mut Router {
    ui.local::<Router>(Id::default())
}

fn sync_prune_frame(r: &mut Router, token: MemoToken) {
    if r.prune_token != Some(token) {
        r.prev_prune_token = r.prune_token;
        r.prune_token = Some(token);
    }
}

fn close_entry(ui: &mut Ui, r: &mut Router, mut entry: ActiveEdit) {
    mark(&mut r.gestures, entry.key, false);
    mark(&mut r.tracked, entry.key, false);
    (entry.reset_slot)(ui, entry.key.0);
    if let Some(closer) = entry.closer.take() {
        closer();
    }
}

fn prune_disappeared(ui: &mut Ui, r: &mut Router) {
    let token = ui.memo_token();
    sync_prune_frame(r, token);
    if !r.active_edits.is_empty() {
        let prev_token = r.prev_prune_token;
        let mut kept = Vec::with_capacity(r.active_edits.len());
        let mut dropped = Vec::new();
        for entry in r.active_edits.drain(..) {
            let missing_rect = ui.rect(entry.key.0).is_none();
            let missed_last_frame =
                prev_token.is_some_and(|prev| entry.last_seen != prev && entry.last_seen != token);
            if missing_rect || missed_last_frame {
                dropped.push(entry);
            } else {
                kept.push(entry);
            }
        }
        r.active_edits = kept;
        for entry in dropped {
            close_entry(ui, r, entry);
        }
    }
}

/// Explicitly closes any active bound gestures whose control is no longer present in `ui`'s
/// laid-out tree or was not built on the previous frame (e.g. unmount, tab switch, or disabling
/// mid-drag). O(1) when no gestures are active.
pub fn prune_orphans(ui: &mut Ui) {
    if router(ui).active_edits.is_empty() {
        return;
    }
    let mut r = std::mem::take(router(ui));
    prune_disappeared(ui, &mut r);
    *router(ui) = r;
}

/// This frame's owners, settled on the first call of the frame.
pub(super) fn turn(ui: &mut Ui) -> Turn {
    let (token, now) = (ui.memo_token(), ui.last_buttons());
    if router(ui).token == Some(token) {
        return router(ui).frame;
    }
    let mut r = std::mem::take(router(ui));
    // Close any orphaned bound edits whose element disappeared before pruning their gesture keys.
    prune_disappeared(ui, &mut r);
    // Something that was not painted last frame is gone, even if nobody closed it.
    r.gestures.retain(|k| ui.rect(k.0).is_some());
    r.layers.retain(|k| ui.rect(k.0).is_some());
    r.tracked.retain(|k| ui.rect(k.0).is_some());
    r.token = Some(token);
    r.frame = Turn {
        escape: r.gestures.last().or(r.layers.last()).copied(),
        top_layer: r.layers.last().copied(),
        was: r.buttons,
        now,
    };
    r.buttons = now;
    let frame = r.frame;
    *router(ui) = r;
    frame
}

/// Stamps `last_seen` for an active edit at `key`, or evicts and closes the previous edit if a
/// strictly different [`BindingKey`] (`Some(new_key) != Some(old_key)`) reused the same element
/// id mid-drag. Never evicts when keys match or when the current binding supplies no key.
pub(super) fn evict_if_binding_changed(ui: &mut Ui, key: Key, current: Option<BindingKey>) {
    let token = ui.memo_token();
    let r = router(ui);
    let Some(idx) = r.active_edits.iter().position(|e| e.key == key) else {
        return;
    };
    let differs = matches!(
        (r.active_edits[idx].binding_key, current),
        (Some(old_key), Some(new_key)) if old_key != new_key
    );
    if !differs {
        r.active_edits[idx].last_seen = token;
        return;
    }
    let mut r = std::mem::take(router(ui));
    if let Some(idx) = r.active_edits.iter().position(|e| e.key == key) {
        let old = r.active_edits.swap_remove(idx);
        close_entry(ui, &mut r, old);
    }
    *router(ui) = r;
}

pub(super) fn register_active_edit(
    ui: &mut Ui,
    key: Key,
    binding_key: Option<BindingKey>,
    reset_slot: fn(&mut Ui, Id),
    closer: Option<Box<dyn FnOnce()>>,
) {
    let token = ui.memo_token();
    let r = router(ui);
    if let Some(existing) = r.active_edits.iter_mut().find(|e| e.key == key) {
        existing.last_seen = token;
        return;
    }
    r.active_edits.push(ActiveEdit {
        key,
        binding_key,
        last_seen: token,
        reset_slot,
        closer,
    });
}

pub(super) fn clear_active_edit(ui: &mut Ui, key: Key) {
    let r = router(ui);
    if let Some(i) = r.active_edits.iter().position(|e| e.key == key) {
        let mut entry = r.active_edits.swap_remove(i);
        // Normal close already emitted `v.end()`; disarm the orphan closer.
        entry.closer = None;
    }
}

fn mark(list: &mut Vec<Key>, key: Key, open: bool) {
    match list.iter().position(|k| *k == key) {
        Some(i) if !open => {
            list.remove(i);
        }
        None if open => list.push(key),
        _ => {}
    }
}

pub(super) fn is_open(ui: &mut Ui, key: Key) -> bool {
    router(ui).gestures.contains(&key)
}

pub(super) fn mark_gesture(ui: &mut Ui, key: Key, open: bool) {
    mark(&mut router(ui).gestures, key, open);
}

pub(super) fn mark_layer(ui: &mut Ui, key: Key, open: bool) {
    mark(&mut router(ui).layers, key, open);
}

pub(super) fn has_slot_state(ui: &mut Ui, key: Key) -> bool {
    router(ui).tracked.contains(&key)
}

pub(super) fn mark_slot_state(ui: &mut Ui, key: Key, active: bool) {
    mark(&mut router(ui).tracked, key, active);
}

/// Tells the surfaces under a popup that this frame's Escape closed it, so that they stay open.
/// [`super::Cx::dismiss`] does this itself.
pub fn consume_escape(ui: &Ui) {
    let token = ui.memo_token();
    CONSUMED_ESCAPES.with(|list| {
        let mut list = list.borrow_mut();
        if !list.contains(&token) {
            if list.len() >= MAX_CONSUMED_ESCAPES {
                list.remove(0);
            }
            list.push(token);
        }
    });
}

/// Whether a popup, menu, or open gesture has used this frame's Escape.
#[must_use]
pub fn escape_consumed(ui: &Ui) -> bool {
    let token = ui.memo_token();
    CONSUMED_ESCAPES.with(|list| list.borrow().contains(&token))
}

/// Returns `true` if `Key::Escape` was pressed this frame and has not yet been consumed by a
/// higher-priority gesture, popup, menu, or text entry.
#[must_use]
pub fn unconsumed_escape(ui: &Ui) -> bool {
    !escape_consumed(ui) && ui.keys().iter().any(|k| k.key == MorfKey::Escape)
}

/// Claims this frame's `Key::Escape` if pressed and not yet consumed, returning `true` iff this
/// caller won Escape ownership for the frame.
pub fn take_escape(ui: &Ui) -> bool {
    if unconsumed_escape(ui) {
        consume_escape(ui);
        true
    } else {
        false
    }
}
