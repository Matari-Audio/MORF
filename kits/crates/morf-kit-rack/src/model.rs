//! Pure headless rack ordering, module flags, keyboard reorder, and drag transaction model.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use morf::prelude::{Axis, Key, KeyPress};
use morf_kit::behavior::{BehaviorState, Edit, Event, Geometry, Reorder, Tx, move_item};

/// Whether a drag previews the reordered modules live in flow or shows only an insertion marker
/// until commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReorderMode {
    /// Modules glide into preview positions as the pointer crosses slot midpoints; `Cancel`
    /// restores the exact pre-drag snapshot.
    #[default]
    LivePreview,
    /// Modules hold their laid-out slots until commit while the insertion indicator tracks the
    /// candidate landing index.
    IndicatorOnly,
}

/// Solo toggling semantics across a rack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SoloMode {
    /// Multiple modules may be soloed simultaneously.
    #[default]
    Multi,
    /// Soloing one module clears solo on all others.
    Exclusive,
}

/// Ordered sequence of unique module keys.
///
/// Enforces uniqueness on construction and insertion so every key has at most one slot index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RackOrder<K> {
    keys: Vec<K>,
}

impl<K> Default for RackOrder<K> {
    fn default() -> Self {
        Self { keys: Vec::new() }
    }
}

impl<K: Clone + Eq + Hash> RackOrder<K> {
    /// Creates an order from `items`, keeping the first occurrence of any duplicate key.
    #[must_use]
    pub fn new(items: impl IntoIterator<Item = K>) -> Self {
        let mut seen = HashSet::new();
        let mut keys = Vec::new();
        for item in items {
            if seen.insert(item.clone()) {
                keys.push(item);
            }
        }
        Self { keys }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    #[must_use]
    pub fn keys(&self) -> &[K] {
        &self.keys
    }

    pub fn iter(&self) -> std::slice::Iter<'_, K> {
        self.keys.iter()
    }

    #[must_use]
    pub fn get(&self, index: usize) -> Option<&K> {
        self.keys.get(index)
    }

    #[must_use]
    pub fn index_of(&self, key: &K) -> Option<usize> {
        self.keys.iter().position(|k| k == key)
    }

    #[must_use]
    pub fn contains(&self, key: &K) -> bool {
        self.index_of(key).is_some()
    }

    /// Inserts `key` at `index` (clamped to `0..=len`). Returns `false` if `key` is already
    /// present.
    pub fn insert_at(&mut self, index: usize, key: K) -> bool {
        if self.contains(&key) {
            return false;
        }
        let at = index.min(self.keys.len());
        self.keys.insert(at, key);
        true
    }

    /// Appends `key` at the end. Returns `false` if `key` is already present.
    pub fn push(&mut self, key: K) -> bool {
        self.insert_at(self.keys.len(), key)
    }

    /// Removes `key`, returning its former index and key if present.
    pub fn remove(&mut self, key: &K) -> Option<(usize, K)> {
        let idx = self.index_of(key)?;
        Some((idx, self.keys.remove(idx)))
    }

    /// Removes the key at `index`, returning `None` if out of bounds.
    pub fn remove_at(&mut self, index: usize) -> Option<K> {
        (index < self.keys.len()).then(|| self.keys.remove(index))
    }

    /// Moves the key at `from` to `to` using [`move_item`]. Returns `true` if the order changed.
    pub fn move_to(&mut self, from: usize, to: usize) -> bool {
        if from >= self.keys.len() || to >= self.keys.len() || from == to {
            return false;
        }
        move_item(&mut self.keys, from, to);
        true
    }

    /// Moves `key` to index `to` (clamped to the last valid slot). Returns `true` if it moved.
    pub fn move_key(&mut self, key: &K, to: usize) -> bool {
        let Some(from) = self.index_of(key) else {
            return false;
        };
        if self.keys.is_empty() {
            return false;
        }
        let clamped = to.min(self.keys.len() - 1);
        self.move_to(from, clamped)
    }

    /// Computes `(from, to)` for stepping `key` by `delta` slots, clamped to bounds.
    #[must_use]
    pub fn step_target(&self, key: &K, delta: isize) -> Option<(usize, usize)> {
        let from = self.index_of(key)?;
        let last = self.keys.len().saturating_sub(1);
        let to = (from as isize)
            .saturating_add(delta)
            .clamp(0, last as isize) as usize;
        Some((from, to))
    }

    /// Replaces the current sequence with a deduplicated copy of `snapshot`.
    pub fn restore(&mut self, snapshot: &[K]) {
        *self = Self::new(snapshot.iter().cloned());
    }
}

/// Per-module flags tracked by [`RackState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModuleMeta {
    pub folded: bool,
    pub bypassed: bool,
    pub solo: bool,
    pub muted: bool,
    pub accent_slot: Option<u8>,
}

impl ModuleMeta {
    #[must_use]
    pub const fn with_accent_slot(mut self, slot: u8) -> Self {
        self.accent_slot = Some(slot);
        self
    }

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

    #[must_use]
    pub const fn solo(mut self, solo: bool) -> Self {
        self.solo = solo;
        self
    }

    #[must_use]
    pub const fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }
}

/// Structured record of every mutation or reorder transaction emitted by [`RackState`].
#[derive(Debug, Clone, PartialEq)]
pub enum RackEdit<K> {
    /// A balanced reorder transaction step (`Begin` -> `Preview*` -> `Commit` | `Cancel`).
    Reorder(Edit<RackOrder<K>>),
    Inserted {
        key: K,
        index: usize,
    },
    Removed {
        key: K,
        index: usize,
    },
    Folded {
        key: K,
        folded: bool,
    },
    Bypassed {
        key: K,
        bypassed: bool,
    },
    Solo {
        key: K,
        solo: bool,
    },
    Muted {
        key: K,
        muted: bool,
    },
}

impl<K> RackEdit<K> {
    /// Returns `(before, after)` when this edit is a committed reorder that changed order.
    #[must_use]
    pub fn committed_reorder(&self) -> Option<(&RackOrder<K>, &RackOrder<K>)>
    where
        K: PartialEq,
    {
        match self {
            Self::Reorder(edit) => edit.committed(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct DragMeta<K> {
    key: K,
    from: usize,
    insertion: usize,
    travel: f32,
}

/// Pure headless state for a reorderable rack of modules keyed by `K`.
///
/// Guarantees:
/// - `order` never contains duplicate keys;
/// - every [`Edit::Begin`] in [`RackEdit::Reorder`] is closed by exactly one [`Edit::Commit`]
///   or [`Edit::Cancel`];
/// - cancelling a drag (via Escape, lost capture, or [`RackState::cancel_drag`]) restores the
///   exact pre-drag order snapshot;
/// - external structural mutations (insert/remove/restore) cancel any open drag first so no
///   stale snapshot can linger.
#[derive(Debug, Clone)]
pub struct RackState<K> {
    order: RackOrder<K>,
    meta: HashMap<K, ModuleMeta>,
    /// Stable bounded UI slot IDs per key so animations, focus, and hover follow modules across
    /// live reorders.
    ui_slots: HashMap<K, usize>,
    free_slots: Vec<usize>,
    next_slot: usize,
    pub reorder_mode: ReorderMode,
    pub solo_mode: SoloMode,
    tx: Tx<RackOrder<K>>,
    drag: Option<DragMeta<K>>,
}

impl<K: Clone + Eq + Hash> Default for RackState<K> {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl<K: Clone + Eq + Hash> RackState<K> {
    /// Creates a rack with the given unique initial module order and default metadata.
    #[must_use]
    pub fn new(items: impl IntoIterator<Item = K>) -> Self {
        let order = RackOrder::new(items);
        let mut meta = HashMap::with_capacity(order.len());
        let mut ui_slots = HashMap::with_capacity(order.len());
        let mut next_slot = 0usize;
        for key in order.iter() {
            meta.insert(key.clone(), ModuleMeta::default());
            ui_slots.insert(key.clone(), next_slot);
            next_slot += 1;
        }
        Self {
            order,
            meta,
            ui_slots,
            free_slots: Vec::new(),
            next_slot,
            reorder_mode: ReorderMode::default(),
            solo_mode: SoloMode::default(),
            tx: Tx::default(),
            drag: None,
        }
    }

    fn alloc_slot(&mut self, key: &K) -> usize {
        if let Some(&slot) = self.ui_slots.get(key) {
            return slot;
        }
        let slot = self.free_slots.pop().unwrap_or_else(|| {
            let s = self.next_slot;
            self.next_slot += 1;
            s
        });
        self.ui_slots.insert(key.clone(), slot);
        slot
    }

    fn free_slot(&mut self, key: &K) {
        if let Some(slot) = self.ui_slots.remove(key) {
            self.free_slots.push(slot);
        }
    }

    /// Stable UI slot index assigned to `key` (reused from a bounded free-list on removal).
    #[must_use]
    pub fn ui_slot(&self, key: &K) -> Option<usize> {
        self.order
            .contains(key)
            .then(|| self.ui_slots.get(key).copied())
            .flatten()
    }

    #[must_use]
    pub const fn with_reorder_mode(mut self, mode: ReorderMode) -> Self {
        self.reorder_mode = mode;
        self
    }

    #[must_use]
    pub const fn with_solo_mode(mut self, mode: SoloMode) -> Self {
        self.solo_mode = mode;
        self
    }

    #[must_use]
    pub const fn order(&self) -> &RackOrder<K> {
        &self.order
    }

    #[must_use]
    pub fn keys(&self) -> &[K] {
        self.order.keys()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.order.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    #[must_use]
    pub fn contains(&self, key: &K) -> bool {
        self.order.contains(key)
    }

    #[must_use]
    pub fn meta(&self, key: &K) -> Option<&ModuleMeta> {
        self.order
            .contains(key)
            .then(|| self.meta.get(key))
            .flatten()
    }

    #[must_use]
    pub fn is_folded(&self, key: &K) -> bool {
        self.meta(key).is_some_and(|m| m.folded)
    }

    #[must_use]
    pub fn is_bypassed(&self, key: &K) -> bool {
        self.meta(key).is_some_and(|m| m.bypassed)
    }

    #[must_use]
    pub fn is_solo(&self, key: &K) -> bool {
        self.meta(key).is_some_and(|m| m.solo)
    }

    #[must_use]
    pub fn is_muted(&self, key: &K) -> bool {
        self.meta(key).is_some_and(|m| m.muted)
    }

    #[must_use]
    pub fn has_any_solo(&self) -> bool {
        self.order
            .iter()
            .any(|k| self.meta.get(k).is_some_and(|m| m.solo))
    }

    /// True when a module should render as silenced: bypassed, muted, or excluded by another
    /// module's solo.
    #[must_use]
    pub fn is_effectively_muted(&self, key: &K) -> bool {
        let Some(m) = self.meta(key) else {
            return false;
        };
        m.bypassed || m.muted || (self.has_any_solo() && !m.solo)
    }

    /// Whether a reorder drag transaction is currently open.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.tx.is_open()
    }

    /// Active drag metadata: `(key, origin_index, travel_px)`.
    #[must_use]
    pub fn dragged(&self) -> Option<(&K, usize, f32)> {
        self.drag.as_ref().map(|d| (&d.key, d.from, d.travel))
    }

    /// Candidate landing slot index during an open drag.
    #[must_use]
    pub fn insertion_slot(&self) -> Option<usize> {
        self.drag.as_ref().map(|d| d.insertion)
    }

    /// The order snapshot captured when the active drag began, if any.
    #[must_use]
    pub fn pre_drag_order(&self) -> Option<&RackOrder<K>> {
        self.tx.before()
    }

    /// Sets the pointer travel in logical px for the active drag (ignores non-finite values).
    pub fn set_drag_travel(&mut self, travel: f32) {
        if travel.is_finite()
            && let Some(drag) = &mut self.drag
        {
            drag.travel = travel;
        }
    }

    /// Inserts `key` with `meta` at `index` (clamped). Cancels any open drag first.
    pub fn insert_with_meta(
        &mut self,
        index: usize,
        key: K,
        meta: ModuleMeta,
        out: &mut Vec<RackEdit<K>>,
    ) -> bool {
        if self.order.contains(&key) {
            return false;
        }
        self.cancel_drag(out);
        let at = index.min(self.order.len());
        if !self.order.insert_at(at, key.clone()) {
            return false;
        }
        self.meta.insert(key.clone(), meta);
        let _ = self.alloc_slot(&key);
        out.push(RackEdit::Inserted { key, index: at });
        true
    }

    /// Inserts `key` with default metadata at `index`.
    pub fn insert_at(&mut self, index: usize, key: K, out: &mut Vec<RackEdit<K>>) -> bool {
        self.insert_with_meta(index, key, ModuleMeta::default(), out)
    }

    /// Appends `key` with default metadata at the end.
    pub fn push(&mut self, key: K, out: &mut Vec<RackEdit<K>>) -> bool {
        self.insert_at(self.order.len(), key, out)
    }

    /// Removes `key` and its metadata. Cancels any open drag first.
    pub fn remove(&mut self, key: &K, out: &mut Vec<RackEdit<K>>) -> Option<(usize, K)> {
        if !self.order.contains(key) {
            return None;
        }
        self.cancel_drag(out);
        let (index, removed) = self.order.remove(key)?;
        self.meta.remove(&removed);
        self.free_slot(&removed);
        out.push(RackEdit::Removed {
            key: removed.clone(),
            index,
        });
        Some((index, removed))
    }

    /// Replaces the current order with `snapshot` (preserving metadata for existing keys).
    pub fn restore_order(&mut self, snapshot: &[K], out: &mut Vec<RackEdit<K>>) {
        self.cancel_drag(out);
        let next = RackOrder::new(snapshot.iter().cloned());
        if next == self.order {
            return;
        }
        let before = self.order.clone();
        self.meta.retain(|k, _| next.contains(k));
        let stale: Vec<K> = self
            .ui_slots
            .keys()
            .filter(|k| !next.contains(k))
            .cloned()
            .collect();
        for k in stale {
            self.free_slot(&k);
        }
        for k in next.iter() {
            self.meta.entry(k.clone()).or_default();
            let _ = self.alloc_slot(k);
        }
        self.order = next.clone();
        out.push(RackEdit::Reorder(Edit::Begin {
            before: before.clone(),
        }));
        out.push(RackEdit::Reorder(Edit::Preview {
            value: next.clone(),
        }));
        out.push(RackEdit::Reorder(Edit::Commit {
            before,
            after: next,
        }));
    }

    /// Sets the fold flag for `key`. Returns `true` if the flag changed.
    pub fn set_folded(&mut self, key: &K, folded: bool, out: &mut Vec<RackEdit<K>>) -> bool {
        if !self.order.contains(key) {
            return false;
        }
        let entry = self.meta.entry(key.clone()).or_default();
        if entry.folded == folded {
            return false;
        }
        entry.folded = folded;
        out.push(RackEdit::Folded {
            key: key.clone(),
            folded,
        });
        true
    }

    pub fn toggle_folded(&mut self, key: &K, out: &mut Vec<RackEdit<K>>) -> bool {
        let next = !self.is_folded(key);
        self.set_folded(key, next, out)
    }

    /// Sets the bypass flag for `key`. Returns `true` if the flag changed.
    pub fn set_bypassed(&mut self, key: &K, bypassed: bool, out: &mut Vec<RackEdit<K>>) -> bool {
        if !self.order.contains(key) {
            return false;
        }
        let entry = self.meta.entry(key.clone()).or_default();
        if entry.bypassed == bypassed {
            return false;
        }
        entry.bypassed = bypassed;
        out.push(RackEdit::Bypassed {
            key: key.clone(),
            bypassed,
        });
        true
    }

    pub fn toggle_bypassed(&mut self, key: &K, out: &mut Vec<RackEdit<K>>) -> bool {
        let next = !self.is_bypassed(key);
        self.set_bypassed(key, next, out)
    }

    /// Sets the mute flag for `key`. Returns `true` if the flag changed.
    pub fn set_muted(&mut self, key: &K, muted: bool, out: &mut Vec<RackEdit<K>>) -> bool {
        if !self.order.contains(key) {
            return false;
        }
        let entry = self.meta.entry(key.clone()).or_default();
        if entry.muted == muted {
            return false;
        }
        entry.muted = muted;
        out.push(RackEdit::Muted {
            key: key.clone(),
            muted,
        });
        true
    }

    pub fn toggle_muted(&mut self, key: &K, out: &mut Vec<RackEdit<K>>) -> bool {
        let next = !self.is_muted(key);
        self.set_muted(key, next, out)
    }

    /// Sets the solo flag for `key`, respecting [`Self::solo_mode`].
    pub fn set_solo(&mut self, key: &K, solo: bool, out: &mut Vec<RackEdit<K>>) -> bool {
        if !self.order.contains(key) {
            return false;
        }
        let mut changed = false;
        if solo && self.solo_mode == SoloMode::Exclusive {
            for k in self.order.keys().to_vec() {
                if &k != key {
                    let entry = self.meta.entry(k.clone()).or_default();
                    if entry.solo {
                        entry.solo = false;
                        out.push(RackEdit::Solo {
                            key: k,
                            solo: false,
                        });
                        changed = true;
                    }
                }
            }
        }
        let entry = self.meta.entry(key.clone()).or_default();
        if entry.solo != solo {
            entry.solo = solo;
            out.push(RackEdit::Solo {
                key: key.clone(),
                solo,
            });
            changed = true;
        }
        changed
    }

    pub fn toggle_solo(&mut self, key: &K, out: &mut Vec<RackEdit<K>>) -> bool {
        let next = !self.is_solo(key);
        self.set_solo(key, next, out)
    }

    /// Exclusively solos `key`, or clears all solos if `key` is already the sole soloed module.
    pub fn toggle_solo_exclusive(&mut self, key: &K, out: &mut Vec<RackEdit<K>>) -> bool {
        if !self.order.contains(key) {
            return false;
        }
        let only_this_solo = self.is_solo(key)
            && self
                .order
                .iter()
                .all(|k| k == key || !self.meta.get(k).is_some_and(|m| m.solo));
        let mut changed = false;
        for k in self.order.keys().to_vec() {
            let want = !only_this_solo && &k == key;
            let entry = self.meta.entry(k.clone()).or_default();
            if entry.solo != want {
                entry.solo = want;
                out.push(RackEdit::Solo { key: k, solo: want });
                changed = true;
            }
        }
        changed
    }

    /// Sets the optional palette accent slot on `key`.
    pub fn set_accent_slot(&mut self, key: &K, slot: Option<u8>) -> bool {
        if !self.order.contains(key) {
            return false;
        }
        self.meta.entry(key.clone()).or_default().accent_slot = slot;
        true
    }

    /// Applies one [`Edit<usize>`] produced by [`Reorder`], translating it into balanced
    /// [`RackEdit::Reorder`] transactions with exact snapshot rollback on cancel.
    ///
    /// Hostile or out-of-order edits are handled totally: stray previews/commits/cancels do
    /// nothing, out-of-range begins are ignored, and a second `Begin` cancels any open drag
    /// before starting the new one.
    pub fn apply_reorder_edit(&mut self, edit: Edit<usize>, out: &mut Vec<RackEdit<K>>) {
        let mut raw = Vec::new();
        match edit {
            Edit::Begin { before } => {
                if self.tx.is_open() {
                    self.cancel_drag(out);
                }
                let Some(key) = self.order.get(before).cloned() else {
                    return;
                };
                self.drag = Some(DragMeta {
                    key,
                    from: before,
                    insertion: before,
                    travel: 0.0,
                });
                self.tx.begin(self.order.clone(), &mut raw);
            }
            Edit::Preview { value: target } => {
                let (Some(snap), Some(drag)) = (self.tx.before().cloned(), self.drag.as_mut())
                else {
                    return;
                };
                if snap.is_empty() {
                    return;
                }
                let clamped = target.min(snap.len() - 1);
                drag.insertion = clamped;
                let mut next = snap;
                next.move_to(drag.from, clamped);
                match self.reorder_mode {
                    ReorderMode::LivePreview => {
                        self.tx.preview(&mut self.order, next, &mut raw);
                    }
                    ReorderMode::IndicatorOnly => {
                        let mut preview_copy = next.clone();
                        self.tx.preview(&mut preview_copy, next, &mut raw);
                    }
                }
            }
            Edit::Commit { .. } => {
                if !self.tx.is_open() {
                    return;
                }
                let live = self.tx.live().cloned();
                self.drag = None;
                self.tx.commit(&mut raw);
                if self.reorder_mode == ReorderMode::IndicatorOnly
                    && let Some(after) = live
                {
                    self.order = after;
                }
            }
            Edit::Cancel { .. } => {
                if !self.tx.is_open() {
                    return;
                }
                self.drag = None;
                self.tx.cancel(&mut self.order, &mut raw);
            }
        }
        out.extend(raw.into_iter().map(RackEdit::Reorder));
    }

    /// Cancels an active reorder drag and restores the exact pre-drag order snapshot.
    pub fn cancel_drag(&mut self, out: &mut Vec<RackEdit<K>>) {
        if self.tx.is_open() {
            let mut raw = Vec::new();
            self.drag = None;
            self.tx.cancel(&mut self.order, &mut raw);
            out.extend(raw.into_iter().map(RackEdit::Reorder));
        }
    }

    /// Feeds one [`Event`] directly into a headless [`BehaviorState<Reorder>`] and applies all
    /// resulting edits to this rack.
    pub fn feed_reorder_event<'a>(
        &mut self,
        behavior_state: &mut BehaviorState<Reorder<'a>>,
        behavior: &Reorder<'a>,
        event: &Event<'_>,
        geometry: &Geometry,
        out: &mut Vec<RackEdit<K>>,
    ) -> bool {
        let flow = behavior_state.feed(behavior, &mut (), event, geometry);
        if let Some((_, travel)) = behavior_state.dragged() {
            self.set_drag_travel(travel);
        }
        for edit in flow.out {
            self.apply_reorder_edit(edit, out);
        }
        flow.consumed
    }

    /// Moves `key` to `to` as one atomic `Begin -> Preview -> Commit` transaction.
    pub fn move_key_atomic(&mut self, key: &K, to: usize, out: &mut Vec<RackEdit<K>>) -> bool {
        self.cancel_drag(out);
        let Some(from) = self.order.index_of(key) else {
            return false;
        };
        if self.order.is_empty() {
            return false;
        }
        let target = to.min(self.order.len() - 1);
        if from == target {
            return false;
        }
        self.apply_reorder_edit(Edit::Begin { before: from }, out);
        self.apply_reorder_edit(Edit::Preview { value: target }, out);
        self.apply_reorder_edit(
            Edit::Commit {
                before: from,
                after: target,
            },
            out,
        );
        true
    }

    /// Steps `key` by `delta` slots as one atomic reorder transaction.
    pub fn step_key(&mut self, key: &K, delta: isize, out: &mut Vec<RackEdit<K>>) -> bool {
        let Some((_, to)) = self.order.step_target(key, delta) else {
            return false;
        };
        self.move_key_atomic(key, to, out)
    }

    /// Handles keyboard reorder (`Alt+Left/Right` for horizontal racks, `Alt+Up/Down` for
    /// vertical racks) and `Escape` drag cancellation.
    pub fn handle_key(
        &mut self,
        key: &K,
        press: KeyPress,
        axis: Axis,
        out: &mut Vec<RackEdit<K>>,
    ) -> bool {
        if press.key == Key::Escape {
            if self.is_dragging() {
                self.cancel_drag(out);
                return true;
            }
            return false;
        }
        if !press.mods.alt || press.mods.ctrl || press.mods.meta || self.is_dragging() {
            return false;
        }
        let delta = match (axis, press.key) {
            (Axis::X, Key::Left) | (Axis::Y, Key::Up) => -1,
            (Axis::X, Key::Right) | (Axis::Y, Key::Down) => 1,
            _ => return false,
        };
        if !self.order.contains(key) {
            return false;
        }
        let _ = self.step_key(key, delta, out);
        true
    }
}
