//! Who owns Escape and outside presses this frame.
//!
//! The owner is fixed once per frame, from what was open when the frame began. That is what stops
//! a cascade: closing the top layer cannot hand the same Escape to the layer under it, whatever
//! order the widgets are built in.

use std::any::TypeId;

use morf::prelude::Buttons;
use morf::raw::MemoToken;
use morf::{Id, Ui};

/// One behaviour on one element.
pub(super) type Key = (Id, TypeId);

#[derive(Debug, Default)]
pub(super) struct Router {
    token: Option<MemoToken>,
    /// Open gestures and layers, oldest first.
    gestures: Vec<Key>,
    layers: Vec<Key>,
    /// Behaviours holding non-default slot state (`focused` / `primary` / `other`) even when closed.
    tracked: Vec<Key>,
    buttons: Buttons,
    frame: Turn,
    escape_used: Option<MemoToken>,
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

/// This frame's owners, settled on the first call of the frame.
pub(super) fn turn(ui: &mut Ui) -> Turn {
    let (token, now) = (ui.memo_token(), ui.last_buttons());
    if router(ui).token == Some(token) {
        return router(ui).frame;
    }
    let mut r = std::mem::take(router(ui));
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
pub fn consume_escape(ui: &mut Ui) {
    let token = ui.memo_token();
    router(ui).escape_used = Some(token);
}

/// Whether a popup has used this frame's Escape.
pub fn escape_consumed(ui: &mut Ui) -> bool {
    let token = ui.memo_token();
    router(ui).escape_used == Some(token)
}
