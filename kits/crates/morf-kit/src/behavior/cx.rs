//! Behaviours on real elements: one call per control, no gesture bookkeeping in the caller.
//!
//! ```
//! use morf_kit::behavior::{Cx, DragPoint, Point, Span, Target};
//!
//! fn knot(ui: &mut morf::Ui, knot: &mut Point, undo: &mut Vec<(Point, Point)>) {
//!     let plot = DragPoint::new(Span::UNIT, Span::UNIT);
//!     let action = Cx::new(ui).run(Target::new("knot").area("plot"), &plot, knot);
//!     undo.extend(action.commits().map(|(before, after)| (*before, *after)));
//! }
//! ```

use std::any::TypeId;
use std::marker::PhantomData;

use morf::prelude::{Button, Key, Mods, Rect, Vec2};
use morf::{Edit as Capture, Id, Ui};

use super::router::{self, Turn};
use super::{
    Behavior, Dismiss, DismissCause, DragValue, DragValueState, Edit, Event, Flow, Geometry,
    InlineEditState, Press, PressOut,
};
use crate::value::{BindingKey, Value};

type OrphanCloser = Box<dyn FnOnce()>;
type ObservedBegin = (Option<BindingKey>, Option<OrphanCloser>);

/// Invokes `v.begin()` while observing any `moose_morf::Params` gestures opened on this thread,
/// returning the first captured [`BindingKey`] and an owner-backed closer that immediately ends
/// every observed gesture even if the control unmounts or `Ui` drops.
#[cfg(feature = "moose")]
fn observe_value_begin(v: &mut (impl Value + ?Sized)) -> ObservedBegin {
    let mut first_key: Option<BindingKey> = None;
    let mut closers: Vec<OrphanCloser> = Vec::new();
    moose_morf::with_param_begin_observer(
        &mut |store_id, param_index, closer| {
            if first_key.is_none() {
                first_key = Some(BindingKey::moose(store_id, param_index as u64));
            }
            closers.push(closer);
        },
        || v.begin(),
    );
    let closer = match closers.len() {
        0 => None,
        1 => closers.pop(),
        _ => Some(Box::new(move || {
            for close in closers {
                close();
            }
        }) as OrphanCloser),
    };
    (first_key, closer)
}

#[cfg(not(feature = "moose"))]
fn observe_value_begin(v: &mut (impl Value + ?Sized)) -> ObservedBegin {
    v.begin();
    (None, None)
}

struct PairBinding;

fn mix_binding_u64(lhs: u64, rhs: u64) -> u64 {
    lhs.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ rhs.rotate_left(29).wrapping_mul(0x517c_c1b7_2722_0a95)
}

fn combine_binding_keys(a: Option<BindingKey>, b: Option<BindingKey>) -> Option<BindingKey> {
    if a.is_none() && b.is_none() {
        return None;
    }
    let hash_type = |t: TypeId| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(&t, &mut h);
        std::hash::Hasher::finish(&h)
    };
    let (a_store, a_item) = a.map_or((0, 0), |k| {
        (mix_binding_u64(hash_type(k.kind), k.store), k.item)
    });
    let (b_store, b_item) = b.map_or((0, 0), |k| {
        (mix_binding_u64(hash_type(k.kind), k.store), k.item)
    });
    Some(BindingKey {
        kind: TypeId::of::<PairBinding>(),
        store: mix_binding_u64(a_store, b_store),
        item: mix_binding_u64(a_item, b_item),
    })
}

fn combine_closers(a: Option<OrphanCloser>, b: Option<OrphanCloser>) -> Option<OrphanCloser> {
    match (a, b) {
        (None, None) => None,
        (Some(f), None) | (None, Some(f)) => Some(f),
        (Some(fa), Some(fb)) => Some(Box::new(move || {
            fa();
            fb();
        })),
    }
}

/// The element a behaviour listens on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Target<'a> {
    id: Id,
    area: Id,
    handles: &'a [Id],
}

impl<'a> Target<'a> {
    #[must_use]
    pub fn new(id: impl Into<Id>) -> Self {
        let id = id.into();
        Self {
            id,
            area: id,
            handles: &[],
        }
    }
    /// Measures against `area` instead: the plot a handle moves in.
    #[must_use]
    pub fn area(mut self, area: impl Into<Id>) -> Self {
        self.area = area.into();
        self
    }
    /// Takes presses on `handles` instead of on the element itself: the rows of a list.
    #[must_use]
    pub const fn handles(mut self, handles: &'a [Id]) -> Self {
        self.handles = handles;
        self
    }
    fn owns(&self, id: Id) -> bool {
        if self.handles.is_empty() {
            self.id == id
        } else {
            self.handles.contains(&id)
        }
    }
}

impl<T: Into<Id>> From<T> for Target<'_> {
    fn from(id: T) -> Self {
        Self::new(id)
    }
}

/// What a behaviour did this frame, and how its element should look.
#[derive(Debug, Clone, PartialEq)]
pub struct Action<O> {
    pub out: Vec<O>,
    /// Whether the behaviour used any input this frame.
    pub consumed: bool,
    /// Whether a gesture is open.
    pub open: bool,
    pub hovered: bool,
    /// Whether to draw the keyboard focus ring.
    pub focus_ring: bool,
}

impl<O> Action<O> {
    fn with<U>(self, out: Vec<U>) -> Action<U> {
        Action {
            out,
            consumed: self.consumed,
            open: self.open,
            hovered: self.hovered,
            focus_ring: self.focus_ring,
        }
    }
}

impl<O: PartialEq> Action<O> {
    #[must_use]
    pub fn has(&self, out: &O) -> bool {
        self.out.contains(out)
    }
}

impl<T: PartialEq> Action<Edit<T>> {
    /// The finished changes, `(before, after)`: one undo step each.
    pub fn commits(&self) -> impl Iterator<Item = (&T, &T)> {
        self.out.iter().filter_map(Edit::committed)
    }
    /// Whether the value moved this frame, a cancel's restore included.
    #[must_use]
    pub fn changed(&self) -> bool {
        self.out
            .iter()
            .any(|e| matches!(e, Edit::Preview { .. } | Edit::Cancel { .. }))
    }
}

/// A behaviour's state on one element, and what that element holds of the pointer.
#[derive(Default)]
struct Slot<S> {
    state: S,
    primary: Option<Id>,
    other: Option<(Button, Id)>,
    at: Vec2,
    focused: bool,
    pending_clipboard_token: Option<crate::ClipboardWriteToken>,
}

/// The value from before a [`Bind`] gesture, in the model's own type.
struct Saved<P, S>(Option<P>, PhantomData<fn() -> S>);

impl<P, S> Default for Saved<P, S> {
    fn default() -> Self {
        Self(None, PhantomData)
    }
}

#[derive(Debug, Default)]
struct QueuedEditSlot {
    pending: Option<QueuedEdit>,
}

#[derive(Debug)]
struct QueuedEdit {
    id: Id,
    seed: String,
    frame: u64,
}

/// Runs behaviours on this frame's `Ui`. It holds nothing itself, so make one wherever it helps.
#[derive(Debug)]
pub struct Cx<'u> {
    ui: &'u mut Ui,
}

impl<'u> Cx<'u> {
    #[must_use]
    pub const fn new(ui: &'u mut Ui) -> Self {
        Self { ui }
    }

    #[must_use]
    pub const fn ui(&mut self) -> &mut Ui {
        self.ui
    }

    /// Runs `behavior` on `target`, writing `value` as the hand moves. Call it every frame the
    /// element is built; an element nobody touches costs a few lookups.
    pub fn run<'a, B: Behavior>(
        &mut self,
        target: impl Into<Target<'a>>,
        behavior: &B,
        value: &mut B::Value,
    ) -> Action<B::Out> {
        let target = target.into();
        let (ui, id) = (&mut *self.ui, target.id);
        for &handle in target.handles {
            ui.listen(handle);
        }
        ui.listen(id);
        let key = (id, TypeId::of::<B::State>());
        let turn = router::turn(ui);
        let mut action = Action {
            out: Vec::new(),
            consumed: false,
            open: router::is_open(ui, key),
            hovered: ui.hovered_id().is_some_and(|h| target.owns(h)),
            focus_ring: ui.focus_visible(id),
        };
        let touched = action.open
            || action.hovered
            || ui.focused(id)
            || ui.hovered_within(id)
            || router::has_slot_state(ui, key)
            || ui.edits().iter().any(|(k, _)| target.owns(*k));
        if !touched {
            return action;
        }

        let mut slot = std::mem::take(ui.local::<Slot<B::State>>(id));
        if B::wants_clipboard_write_result(&slot.state) {
            if let Some(token) = slot.pending_clipboard_token {
                match crate::take_clipboard_write_result_for(ui, token) {
                    crate::ClipboardWriteStatus::Pending => {}
                    crate::ClipboardWriteStatus::Superseded => {
                        slot.pending_clipboard_token = None;
                        let Flow {
                            out,
                            consumed,
                            wake,
                        } = behavior.on_clipboard_write_result(&mut slot.state, value, false);
                        action.out.extend(out);
                        action.consumed |= consumed;
                        if wake {
                            ui.request_frame();
                        }
                    }
                    crate::ClipboardWriteStatus::Completed(succeeded) => {
                        slot.pending_clipboard_token = None;
                        let Flow {
                            out,
                            consumed,
                            wake,
                        } = behavior.on_clipboard_write_result(&mut slot.state, value, succeeded);
                        action.out.extend(out);
                        action.consumed |= consumed;
                        if wake {
                            ui.request_frame();
                        }
                    }
                }
            }
        } else {
            slot.pending_clipboard_token = None;
        }
        let (text, paste_text, empty_clip_response) = if B::wants_text(&slot.state) {
            let typed = ui.take_text(id).unwrap_or_default();
            let mut pasted = ui.focused(id).then(|| ui.take_paste()).flatten();
            let mut empty_resp = false;
            if pasted.is_none() && ui.focused(id) {
                if B::wants_clipboard_response(&slot.state)
                    && let Some(clip_opt) = ui.take_clipboard_response()
                {
                    if let Some(clip) = clip_opt {
                        pasted = Some(clip);
                    } else {
                        empty_resp = true;
                    }
                } else if let Some(clip) = ui.clipboard_in()
                    && ui.keys().iter().any(|k| {
                        (k.mods.command() && matches!(k.key, Key::Char('v' | 'V')))
                            || (k.key == Key::Insert
                                && k.mods.shift
                                && !k.mods.ctrl
                                && !k.mods.alt
                                && !k.mods.meta)
                    })
                {
                    pasted = Some(clip);
                }
            }
            (typed, pasted, empty_resp)
        } else {
            (String::new(), None, false)
        };
        let paste_arg = paste_text
            .as_deref()
            .or_else(|| empty_clip_response.then_some(""));
        let g = Geometry::new(ui.rect(target.area).unwrap_or_default());
        let had_escape = ui.keys().iter().any(|k| k.key == Key::Escape);
        let owns_escape = turn.escape == Some(key) && !router::escape_consumed(ui);
        for event in events(ui, &target, &mut slot, turn, owns_escape, &text, paste_arg) {
            let Flow {
                out,
                consumed,
                wake,
            } = behavior.event(&mut slot.state, value, &event, &g);
            action.out.extend(out);
            action.consumed |= consumed;
            if wake {
                ui.request_frame();
            }
        }
        if owns_escape && had_escape && action.consumed {
            router::consume_escape(ui);
        }
        if let Some(clip) = B::take_clipboard(&mut slot.state) {
            let token = crate::write_clipboard(ui, clip);
            slot.pending_clipboard_token =
                B::wants_clipboard_write_result(&slot.state).then_some(token);
        } else if !B::wants_clipboard_write_result(&slot.state) {
            slot.pending_clipboard_token = None;
        }
        if B::take_clipboard_request(&mut slot.state) {
            ui.request_clipboard();
        }
        action.open = B::is_open(&slot.state);
        router::mark_gesture(ui, key, action.open);
        router::mark_slot_state(
            ui,
            key,
            slot.focused
                || slot.primary.is_some()
                || slot.other.is_some()
                || slot.pending_clipboard_token.is_some(),
        );
        *ui.local::<Slot<B::State>>(id) = slot;
        action
    }

    /// The state [`Cx::run`] keeps for `B` on `id`: a marquee's box, a drag's ghost, a draft.
    pub fn state<B: Behavior>(&mut self, id: impl Into<Id>) -> &B::State {
        &self.ui.local::<Slot<B::State>>(id).state
    }

    /// A button.
    pub fn press<'a>(&mut self, target: impl Into<Target<'a>>, press: &Press) -> Action<PressOut> {
        self.run(target, press, &mut ())
    }

    /// Drags a control's [`Value`], such as a bound plugin param, with whole host gestures. The
    /// value supplies the id, the default and the steps; Escape puts its old value back.
    pub fn value(&mut self, v: &mut impl Value, drag: &DragValue<'_>) -> Action<Edit<f64>> {
        let id = v.hit_id();
        let key = (id, TypeId::of::<DragValueState>());
        // Settle the frame turn and prune disappeared controls first.
        let _ = router::turn(self.ui);
        let binding_key = v.binding_key();
        router::evict_if_binding_changed(self.ui, key, binding_key);
        let action = {
            let snap = |norm, mods| v.snapped(norm, mods);
            let drag = drag.default(v.default_norm()).steps(v.steps()).snap(&snap);
            self.run(id, &drag, &mut v.norm())
        };
        let mut opened = false;
        let mut closed = false;
        let mut observed_key = None;
        let mut observed_closer = None;
        for edit in &action.out {
            match *edit {
                Edit::Begin { .. } => {
                    let (key_cap, closer_cap) = observe_value_begin(v);
                    observed_key = key_cap;
                    observed_closer = closer_cap;
                    opened = true;
                    closed = false;
                }
                Edit::Preview { value } => v.set(value),
                Edit::Commit { .. } => {
                    v.end();
                    closed = true;
                }
                Edit::Cancel { restore } => {
                    v.set(restore);
                    v.end();
                    closed = true;
                }
            }
        }
        if opened && !closed {
            let reg_key = binding_key.or(observed_key);
            let reg_closer = observed_closer.or_else(|| v.orphan_closer());
            router::register_active_edit(
                self.ui,
                key,
                reg_key,
                reset_slot::<DragValueState>,
                reg_closer,
            );
        } else if closed {
            router::clear_active_edit(self.ui, key);
        }
        action
    }

    /// [`Self::value`], returning what to draw: the hand's value while held, else the value's own.
    pub fn drag(&mut self, v: &mut impl Value, drag: &DragValue<'_>) -> f64 {
        let _ = self.value(v, drag);
        self.state::<DragValue<'_>>(v.hit_id())
            .live()
            .unwrap_or_else(|| v.norm())
    }

    /// Drives a two-axis [`Behavior`] (`Value = (f64, f64)`, `Out = Edit<(f64, f64)>`, state `S`)
    /// bound to two [`Value`] axes (`x` and `y`) on `id`.
    ///
    /// The closure `run` receives shared references to `x` and `y` so the behavior can query
    /// [`Value::snapped`] during input reduction; all mutable `begin`/`set`/`end` calls happen
    /// after `run` returns.
    ///
    /// Multi-frame drags open and close atomic `begin`/`set`/`end` host gestures on both axes
    /// simultaneously (and register combined orphan closers if the control unmounts mid-drag).
    /// Single-frame atomic steps (such as keyboard nudges along one axis or double-click resets)
    /// bracket only the axes whose values actually change.
    pub fn value_pair<S: Default + 'static>(
        &mut self,
        id: impl Into<Id>,
        x: &mut dyn Value,
        y: &mut dyn Value,
        run: impl FnOnce(
            &mut Self,
            Id,
            &dyn Value,
            &dyn Value,
            &mut (f64, f64),
        ) -> Action<Edit<(f64, f64)>>,
    ) -> Action<Edit<(f64, f64)>> {
        let id = id.into();
        let key = (id, TypeId::of::<S>());
        let _ = router::turn(self.ui);
        let binding_key = combine_binding_keys(x.binding_key(), y.binding_key());
        router::evict_if_binding_changed(self.ui, key, binding_key);
        let mut pair = (x.norm(), y.norm());
        let action = run(self, id, &*x, &*y, &mut pair);

        // Single-frame closed edits (keyboard nudge or reset) only bracket the changed axis(es).
        if !action.open
            && let (Some(Edit::Begin { before }), Some(Edit::Commit { after, .. })) =
                (action.out.first(), action.out.last())
            && action
                .out
                .iter()
                .filter(|e| matches!(e, Edit::Begin { .. }))
                .count()
                == 1
            && !action.out.iter().any(|e| matches!(e, Edit::Cancel { .. }))
        {
            let dx = (after.0 - before.0).abs() > 0.0;
            let dy = (after.1 - before.1).abs() > 0.0;
            if dx {
                x.begin();
            }
            if dy {
                y.begin();
            }
            if dx {
                x.set(after.0);
            }
            if dy {
                y.set(after.1);
            }
            if dx {
                x.end();
            }
            if dy {
                y.end();
            }
            router::clear_active_edit(self.ui, key);
            return action;
        }

        let mut opened = false;
        let mut closed = false;
        let mut observed_key = None;
        let mut observed_closer = None;
        for edit in &action.out {
            match *edit {
                Edit::Begin { .. } => {
                    let (kx, cx) = observe_value_begin(x);
                    let (ky, cy) = observe_value_begin(y);
                    observed_key = combine_binding_keys(kx, ky);
                    observed_closer = combine_closers(cx, cy);
                    opened = true;
                    closed = false;
                }
                Edit::Preview { value: (nx, ny) } => {
                    x.set(nx);
                    y.set(ny);
                }
                Edit::Commit { .. } => {
                    x.end();
                    y.end();
                    closed = true;
                }
                Edit::Cancel { restore: (rx, ry) } => {
                    x.set(rx);
                    y.set(ry);
                    x.end();
                    y.end();
                    closed = true;
                }
            }
        }
        if opened && !closed {
            let reg_key = binding_key.or(observed_key);
            let reg_closer =
                observed_closer.or_else(|| combine_closers(x.orphan_closer(), y.orphan_closer()));
            router::register_active_edit(self.ui, key, reg_key, reset_slot::<S>, reg_closer);
        } else if closed {
            router::clear_active_edit(self.ui, key);
        }
        action
    }

    /// Whether the user asked to type the value of `id`: Enter on it, or an Alt-click under
    /// [`super::AltClick::Type`].
    #[must_use]
    pub fn asks_to_type(&self, id: impl Into<Id>) -> bool {
        let (ui, id) = (&*self.ui, id.into());
        ui.edit(id) == Some(Capture::Begin) && ui.mods().alt
            || ui.focused(id) && ui.keys().iter().any(|k| k.key == Key::Enter)
    }

    /// Opens an [`super::InlineEdit`] on `id` from elsewhere, a readout's own click or the knob over it,
    /// and moves the focus there. Run the behaviour on `id` from the next frame on.
    pub fn open_edit(&mut self, id: impl Into<Id>, value: &str) {
        let id = id.into();
        let mut out = Vec::new();
        let slot = self.ui.local::<Slot<InlineEditState>>(id);
        slot.state.open(value, &mut out);
        let key = (id, TypeId::of::<InlineEditState>());
        router::mark_gesture(self.ui, key, true);
        self.ui.focus(id);
        self.ui.request_frame();
    }

    /// Queues an [`super::InlineEdit`] open on `id` for the next frame (or later in the current frame)
    /// and wakes the UI with [`Ui::request_frame`].
    ///
    /// Use this instead of [`Self::open_edit`] when triggering inline editing *after* the target
    /// control has already been built in the current frame (for example from a root context menu
    /// mounted after its controls). For `ValueControl` widgets, pass the inline-edit field id
    /// (`hit_id.join("value")`), matching [`Self::open_edit`].
    ///
    /// The queued entry strictly expires after 1 frame if the target control is not mounted on the
    /// next frame, so stale triggers never leak across tab or mode switches.
    pub fn queue_edit(&mut self, id: impl Into<Id>, seed: impl Into<String>) {
        let frame = self.ui.memo_token().frame();
        self.ui.local::<QueuedEditSlot>(Id::default()).pending = Some(QueuedEdit {
            id: id.into(),
            seed: seed.into(),
            frame,
        });
        self.ui.request_frame();
    }

    /// Consumes a queued inline-edit seed for `id` stored by [`Self::queue_edit`] if it was queued
    /// in the current frame or the immediately preceding frame. Stale entries are cleared
    /// automatically.
    pub fn take_queued_edit(&mut self, id: impl Into<Id>) -> Option<String> {
        let frame = self.ui.memo_token().frame();
        let slot = self.ui.local::<QueuedEditSlot>(Id::default());
        let pending = slot.pending.as_ref()?;
        if frame.saturating_sub(pending.frame) > 1 {
            slot.pending = None;
            return None;
        }
        if pending.id == id.into() {
            return slot.pending.take().map(|p| p.seed);
        }
        None
    }

    /// Closes the open layer `id` on Escape or a press outside it and `keep`, which names the
    /// button that toggles it. Only the topmost open layer hears either, and an open gesture
    /// hears Escape first. Call it every frame, open or not.
    pub fn dismiss(
        &mut self,
        id: impl Into<Id>,
        keep: &[&str],
        layer: &Dismiss,
        open: &mut bool,
    ) -> Option<DismissCause> {
        let (ui, id) = (&mut *self.ui, id.into());
        let key = (id, TypeId::of::<Dismiss>());
        let turn = router::turn(ui);
        let mut cause = None;
        if *open {
            let escape = (!router::escape_consumed(ui))
                .then(|| ui.keys().iter().find(|k| k.key == Key::Escape))
                .flatten();
            let event = if let Some(&press) = escape.filter(|_| turn.escape == Some(key)) {
                Some(Event::Key { press, ring: false })
            } else {
                let ids: Vec<&str> = std::iter::once(id.as_str())
                    .chain(keep.iter().copied())
                    .collect();
                (turn.top_layer == Some(key) && ui.clicked_outside(&ids)).then_some(Event::Outside)
            };
            if let Some(event) = event {
                let flow = layer.event(&mut (), open, &event, &Geometry::default());
                cause = flow.out.first().copied();
                if cause == Some(DismissCause::Escape) {
                    router::consume_escape(ui);
                }
            }
        }
        router::mark_layer(ui, key, *open);
        cause
    }

    /// The rects of `ids` from the last paint, for [`super::Reorder`]. One not painted is empty,
    /// so the indices still match.
    #[must_use]
    pub fn rects(&self, ids: &[Id]) -> Vec<Rect> {
        ids.iter()
            .map(|id| self.ui.rect(*id).unwrap_or_default())
            .collect()
    }
}

/// Resets a disappeared behaviour slot so remounting the same control id starts clean.
fn reset_slot<S: Default + 'static>(ui: &mut Ui, id: Id) {
    *ui.local::<Slot<S>>(id) = Slot::default();
}

/// This frame's input as events for one element, in the order they must be heard.
fn events<'t, S>(
    ui: &Ui,
    target: &Target<'_>,
    slot: &mut Slot<S>,
    turn: Turn,
    owns_escape: bool,
    text: &'t str,
    paste: Option<&'t str>,
) -> Vec<Event<'t>> {
    let mut out = Vec::new();
    let mods: Mods = ui.mods();
    let hovered = ui.hovered_id();
    let edit_on = |want: Capture| {
        ui.edits()
            .iter()
            .find(|(k, e)| *e == want && target.owns(*k))
            .map(|(k, _)| *k)
    };
    let (began, ended) = (edit_on(Capture::Begin), edit_on(Capture::End));

    let focused = ui.focused(target.id);
    let escape = ui.keys().iter().find(|k| k.key == Key::Escape);
    if let Some(&press) = escape {
        // `Ui` drops the capture and the focus on Escape, whoever it was for.
        if owns_escape {
            out.push(Event::Key { press, ring: false });
        } else if slot.primary.is_some() || slot.other.is_some() {
            out.push(Event::Lost);
        } else if slot.focused && !focused {
            out.push(Event::Blur);
        }
        slot.primary = None;
        slot.other = None;
    } else {
        let held = |k| ui.active_with(k, Button::Primary) && turn.now.primary;
        if slot.primary.is_some_and(|k| ended != Some(k) && !held(k)) {
            out.push(Event::Lost);
            slot.primary = None;
        }
        if slot.focused && !focused {
            out.push(Event::Blur);
        }
    }
    slot.focused = focused;
    if !text.is_empty() {
        out.push(Event::Text(text));
    }
    if focused {
        let ring = ui.focus_visible(target.id);
        out.extend(
            ui.keys()
                .iter()
                .filter(|k| k.key != Key::Escape)
                .map(|&press| Event::Key { press, ring }),
        );
    }
    if let Some(pasted) = paste {
        out.push(Event::Paste(pasted));
    }

    // Read `ui.last_pointer()` lazily only when an interactive event actually needs the cursor
    // position; eager reads mark `pointer_pos_read = true` on every idle frame and defeat
    // `Driver::advance`'s `skip_hover` fast path across all kit controls.
    let mut read_pos = || -> Vec2 {
        if let Some(p) = ui.last_pointer() {
            slot.at = p;
        }
        slot.at
    };
    if let Some(k) = began.filter(|&k| {
        (turn.now.primary && ui.active_with(k, Button::Primary))
            || (ended == Some(k) && ui.clicked_with(k, Button::Primary))
    }) {
        slot.primary = Some(k);
        let pos = read_pos();
        let clicks = if ui.double_click(k) {
            2
        } else if ui.triple_clicked(k) {
            3
        } else {
            1
        };
        out.push(Event::press(pos, Button::Primary, clicks, mods));
    }
    for button in [Button::Secondary, Button::Middle] {
        // A middle press pans the surface under whatever it landed on; a menu is for one element.
        // While a primary drag is held, a secondary press anywhere cancels the drag (DAW UX).
        let here = hovered
            .filter(|h| target.owns(*h) || button == Button::Middle && ui.hovered_within(target.id))
            .or_else(|| {
                (button == Button::Secondary)
                    .then_some(slot.primary)
                    .flatten()
            });
        if turn.now.contains(button)
            && !turn.was.contains(button)
            && let Some(k) = here
        {
            slot.other = Some((button, k));
            let pos = read_pos();
            out.push(Event::press(pos, button, 1, mods));
        }
    }
    if slot.primary.is_some() || slot.other.is_some() {
        // Every frame, moved or not, so a modifier pressed at rest takes effect.
        let pos = read_pos();
        out.push(Event::Move { pos, mods });
        out.push(Event::Tick { now: ui.clock_s() });
    }
    let delta = ui.wheel_in(target.id);
    if delta != Vec2::ZERO {
        let pos = read_pos();
        out.push(Event::Wheel { pos, delta, mods });
    }
    if let Some(k) = slot.primary.filter(|k| ended == Some(*k)) {
        slot.primary = None;
        let pos = read_pos();
        out.push(Event::Release {
            pos,
            button: Button::Primary,
            over: hovered == Some(k),
            mods,
        });
    }
    if let Some((button, k)) = slot.other.filter(|(b, _)| !turn.now.contains(*b)) {
        slot.other = None;
        let pos = read_pos();
        let over = if button == Button::Secondary {
            ui.clicked_with(k, Button::Secondary)
        } else {
            hovered == Some(k)
        };
        out.push(Event::Release {
            pos,
            button,
            over,
            mods,
        });
    }
    out
}

/// A model value seen through a mapping: a frequency dragged on a log scale, a number edited as
/// text. The edits come out in the model's own type, and a cancel restores the model's own value,
/// so a mapping that rounds loses nothing.
///
/// ```
/// use morf_kit::behavior::{Bind, Cx, DragValue};
///
/// fn cutoff(ui: &mut morf::Ui, hz: &mut f64) {
///     let (norm, plain) = (|hz: &f64| (hz / 20.0).log(1000.0), |n: &f64| 20.0 * 1000_f64.powf(*n));
///     Bind::new(hz, norm, plain).drive(&mut Cx::new(ui), "cutoff", &DragValue::vertical());
/// }
/// ```
#[derive(Debug)]
pub struct Bind<'a, P, V, M> {
    part: &'a mut P,
    view: V,
    model: M,
}

impl<'a, P: Clone + PartialEq + 'static, V, M> Bind<'a, P, V, M> {
    /// Shows `part` as `view(part)` and writes it back as `model(value)`.
    #[must_use]
    pub const fn new<T>(part: &'a mut P, view: V, model: M) -> Self
    where
        V: Fn(&P) -> T,
        M: Fn(&T) -> P,
    {
        Self { part, view, model }
    }

    /// Runs `behavior` on the mapped value.
    pub fn drive<'t, T, B>(
        self,
        cx: &mut Cx<'_>,
        target: impl Into<Target<'t>>,
        behavior: &B,
    ) -> Action<Edit<P>>
    where
        B: Behavior<Value = T, Out = Edit<T>>,
        V: Fn(&P) -> T,
        M: Fn(&T) -> P,
    {
        let target = target.into();
        let mut shown = (self.view)(self.part);
        let mut action = cx.run(target, behavior, &mut shown);
        if action.out.is_empty() {
            return action.with(Vec::new());
        }
        let saved = &mut cx.ui.local::<Saved<P, B::State>>(target.id).0;
        let edits = std::mem::take(&mut action.out)
            .into_iter()
            .map(|edit| match edit {
                Edit::Begin { .. } => {
                    *saved = Some(self.part.clone());
                    Edit::Begin {
                        before: self.part.clone(),
                    }
                }
                Edit::Preview { value } => {
                    *self.part = (self.model)(&value);
                    Edit::Preview {
                        value: self.part.clone(),
                    }
                }
                Edit::Commit { .. } => {
                    let after = self.part.clone();
                    Edit::Commit {
                        before: saved.take().unwrap_or_else(|| after.clone()),
                        after,
                    }
                }
                Edit::Cancel { .. } => {
                    if let Some(before) = saved.take() {
                        *self.part = before;
                    }
                    Edit::Cancel {
                        restore: self.part.clone(),
                    }
                }
            })
            .collect();
        action.with(edits)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::behavior::DragValue;
    use morf::prelude::{Buttons, Driver, El, Input, PointerInput, Size, View, block};

    struct DragView(f64);

    impl View for DragView {
        fn build(&mut self, ui: &mut Ui) -> El {
            let mut cx = Cx::new(ui);
            let _ = cx.run("drag", &DragValue::vertical(), &mut self.0);
            block(120.0, 40.0)
                .id("drag")
                .capture_buttons(Buttons::PRIMARY)
        }
    }

    #[test]
    fn idle_behavior_control_preserves_driver_skip_hover() {
        let mut drv = Driver::new(DragView(0.5), Ui::default(), Size::new(200.0, 100.0), 1.0);
        assert!(drv.advance(1.0 / 60.0).is_some());
        let hover = |x: f32| {
            Input::from(PointerInput {
                pos: Some(Vec2::new(x, 20.0)),
                down: Buttons::NONE,
                ..PointerInput::default()
            })
        };
        // First hover enters "drag" (hover target changes).
        drv.push_input(hover(20.0));
        let _ = drv.advance(1.0 / 60.0);
        // Intra-control hover within "drag" must skip frame rebuild via skip_hover.
        drv.push_input(hover(28.0));
        assert!(
            drv.advance(1.0 / 60.0).is_none(),
            "idle Cx::drive control must not read last_pointer() and defeat Driver skip_hover"
        );
    }
}
