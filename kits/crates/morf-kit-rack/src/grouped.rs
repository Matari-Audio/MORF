//! Multi-group rack ordering, cross-group card moves, and new-group-on-drop transactions.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use morf::geometry::Point;
use morf::prelude::{Axis, Rect};
use morf_kit::behavior::{Edit, Tx};

use crate::model::{ModuleMeta, RackOrder, ReorderMode};
use crate::rack::GroupState;

/// Descriptor of a card move between (or within) rack groups.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MoveCard<G, K> {
    pub card: K,
    pub from_group: G,
    pub to_group: G,
    pub to_index: usize,
}

/// Candidate landing target during a cross-group card drag.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum DropTarget<G> {
    /// Insert the dragged card into existing `group` at slot `index` (clamped to `0..=group.len()`).
    GroupSlot { group: G, index: usize },
    /// Create a new group at `insert_group_index` (clamped to `0..=groups.len()`) and drop the
    /// card into it as its first member.
    NewGroup { insert_group_index: usize },
}

/// One ordered group inside a [`GroupedRackOrder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupEntry<G, K> {
    pub id: G,
    pub cards: RackOrder<K>,
    pub state: GroupState,
}

impl<G, K: Clone + Eq + Hash> GroupEntry<G, K> {
    #[must_use]
    pub fn new(id: G, cards: impl IntoIterator<Item = K>) -> Self {
        Self {
            id,
            cards: RackOrder::new(cards),
            state: GroupState::default(),
        }
    }
}

/// Ordered sequence of unique groups holding globally unique card keys.
///
/// Invariants preserved across every mutation:
/// - every group identifier `G` appears at most once;
/// - every card key `K` appears in at most one group and at most once inside that group;
/// - all slot and group insertion indices are clamped to legal bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupedRackOrder<G, K> {
    groups: Vec<GroupEntry<G, K>>,
}

impl<G, K> Default for GroupedRackOrder<G, K> {
    fn default() -> Self {
        Self { groups: Vec::new() }
    }
}

impl<G: Clone + Eq + Hash, K: Clone + Eq + Hash> GroupedRackOrder<G, K> {
    /// Builds a grouped order from `(group_id, cards)` pairs, discarding duplicate group IDs and
    /// globally deduplicating card keys (first occurrence wins).
    #[must_use]
    pub fn new<I, C>(entries: I) -> Self
    where
        I: IntoIterator<Item = (G, C)>,
        C: IntoIterator<Item = K>,
    {
        let mut seen_groups = HashSet::new();
        let mut seen_cards = HashSet::new();
        let mut groups = Vec::new();
        for (gid, cards) in entries {
            if !seen_groups.insert(gid.clone()) {
                continue;
            }
            let unique_cards: Vec<K> = cards
                .into_iter()
                .filter(|c| seen_cards.insert(c.clone()))
                .collect();
            groups.push(GroupEntry::new(gid, unique_cards));
        }
        Self { groups }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.groups.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    #[must_use]
    pub fn groups(&self) -> &[GroupEntry<G, K>] {
        &self.groups
    }

    #[must_use]
    pub fn group_index(&self, id: &G) -> Option<usize> {
        self.groups.iter().position(|g| &g.id == id)
    }

    #[must_use]
    pub fn group(&self, id: &G) -> Option<&GroupEntry<G, K>> {
        self.group_index(id).map(|i| &self.groups[i])
    }

    #[must_use]
    pub fn group_mut(&mut self, id: &G) -> Option<&mut GroupEntry<G, K>> {
        let idx = self.group_index(id)?;
        Some(&mut self.groups[idx])
    }

    /// Returns `(group_id, card_index)` for `card`, if present in any group.
    #[must_use]
    pub fn locate_card(&self, card: &K) -> Option<(&G, usize)> {
        for g in &self.groups {
            if let Some(idx) = g.cards.index_of(card) {
                return Some((&g.id, idx));
            }
        }
        None
    }

    #[must_use]
    pub fn contains_card(&self, card: &K) -> bool {
        self.locate_card(card).is_some()
    }

    /// Total number of cards across all groups.
    #[must_use]
    pub fn total_cards(&self) -> usize {
        self.groups.iter().map(|g| g.cards.len()).sum()
    }

    /// Inserts a new group at `index` (clamped to `0..=len`). Cards already present in another
    /// group are skipped to preserve global uniqueness. Returns `Some(actual_index)` on success,
    /// or `None` if `id` already exists.
    pub fn insert_group(
        &mut self,
        index: usize,
        id: G,
        cards: impl IntoIterator<Item = K>,
    ) -> Option<usize> {
        if self.group_index(&id).is_some() {
            return None;
        }
        let unique_cards: Vec<K> = cards
            .into_iter()
            .filter(|c| !self.contains_card(c))
            .collect();
        let at = index.min(self.groups.len());
        self.groups.insert(at, GroupEntry::new(id, unique_cards));
        Some(at)
    }

    /// Removes group `id`, returning `(former_index, entry)` if present.
    pub fn remove_group(&mut self, id: &G) -> Option<(usize, GroupEntry<G, K>)> {
        let idx = self.group_index(id)?;
        Some((idx, self.groups.remove(idx)))
    }

    /// Inserts `card` into `group` at `index` (clamped to `0..=group.len()`). Returns
    /// `Some(actual_index)` on success, or `None` if `group` is missing or `card` already exists
    /// anywhere in the rack.
    pub fn insert_card(&mut self, group: &G, index: usize, card: K) -> Option<usize> {
        if self.contains_card(&card) {
            return None;
        }
        let g = self.group_mut(group)?;
        let at = index.min(g.cards.len());
        if g.cards.insert_at(at, card) {
            Some(at)
        } else {
            None
        }
    }

    /// Removes `card` from whichever group owns it, returning `(group_id, former_index)`.
    pub fn remove_card(&mut self, card: &K) -> Option<(G, usize)> {
        for g in &mut self.groups {
            if let Some((idx, _)) = g.cards.remove(card) {
                return Some((g.id.clone(), idx));
            }
        }
        None
    }

    /// Reorders a group from `from` to `to` (both clamped/validated). Returns `true` if order
    /// changed.
    pub fn move_group(&mut self, from: usize, to: usize) -> bool {
        if from >= self.groups.len() || self.groups.is_empty() {
            return false;
        }
        let target = to.min(self.groups.len() - 1);
        if from == target {
            return false;
        }
        let entry = self.groups.remove(from);
        self.groups.insert(target, entry);
        true
    }

    /// Applies a validated intra-group or cross-group [`MoveCard`], clamping `to_index` to legal
    /// bounds. Returns `Some(actual_move)` when the card's position changed, or `None` if
    /// `from_group` does not own `card`, `to_group` does not exist, or the move is a no-op.
    pub fn move_card(&mut self, mv: MoveCard<G, K>) -> Option<MoveCard<G, K>> {
        let from_g_idx = self.group_index(&mv.from_group)?;
        let to_g_idx = self.group_index(&mv.to_group)?;
        let from_card_idx = self.groups[from_g_idx].cards.index_of(&mv.card)?;

        if from_g_idx == to_g_idx {
            let len = self.groups[from_g_idx].cards.len();
            let target = mv.to_index.min(len.saturating_sub(1));
            if from_card_idx == target {
                return None;
            }
            let moved = self.groups[from_g_idx].cards.move_to(from_card_idx, target);
            if !moved {
                return None;
            }
            return Some(MoveCard {
                card: mv.card,
                from_group: mv.from_group,
                to_group: mv.to_group,
                to_index: target,
            });
        }

        let (_, removed_card) = self.groups[from_g_idx].cards.remove(&mv.card)?;
        let target = mv.to_index.min(self.groups[to_g_idx].cards.len());
        let inserted = self.groups[to_g_idx].cards.insert_at(target, removed_card);
        debug_assert!(inserted, "card was just removed from another group");
        Some(MoveCard {
            card: mv.card,
            from_group: mv.from_group,
            to_group: mv.to_group,
            to_index: target,
        })
    }
}

/// Structured mutation emitted by [`GroupedRackState`].
#[derive(Debug, Clone, PartialEq)]
pub enum GroupedRackEdit<G, K> {
    /// Balanced drag transaction step (`Begin` -> `Preview*` -> `Commit` | `Cancel`).
    Transaction(Edit<GroupedRackOrder<G, K>>),
    /// Committed intra-group or cross-group card move.
    MoveCard {
        card: K,
        from_group: G,
        to_group: G,
        to_index: usize,
    },
    /// A new group was created (for example from [`DropTarget::NewGroup`]).
    GroupCreated { group: G, index: usize },
    /// A group was removed (explicitly or pruned when empty).
    GroupRemoved { group: G, index: usize },
    /// A group was reordered within the rack.
    GroupMoved { group: G, from: usize, to: usize },
    /// A card was inserted into a group.
    CardInserted { group: G, card: K, index: usize },
    /// A card was removed from a group.
    CardRemoved { group: G, card: K, index: usize },
    /// Card flags (`folded`, `bypassed`, `solo`, `muted`) changed.
    CardMeta { card: K, meta: ModuleMeta },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ActiveCardDrag<G, K> {
    card: K,
    from_group: G,
    from_index: usize,
    target: Option<DropTarget<G>>,
}

/// Pure headless state for a multi-group rack supporting cross-group card moves and
/// new-group-on-drop transactions with full rollback invariants.
#[derive(Debug, Clone)]
pub struct GroupedRackState<G, K> {
    order: GroupedRackOrder<G, K>,
    meta: HashMap<K, ModuleMeta>,
    pub reorder_mode: ReorderMode,
    pub prune_empty_groups: bool,
    tx: Tx<GroupedRackOrder<G, K>>,
    drag: Option<ActiveCardDrag<G, K>>,
}

impl<G: Clone + Eq + Hash, K: Clone + Eq + Hash> Default for GroupedRackState<G, K> {
    fn default() -> Self {
        Self::new()
    }
}

impl<G: Clone + Eq + Hash, K: Clone + Eq + Hash> GroupedRackState<G, K> {
    /// Creates an empty grouped rack state.
    #[must_use]
    pub fn new() -> Self {
        Self {
            order: GroupedRackOrder::default(),
            meta: HashMap::new(),
            reorder_mode: ReorderMode::default(),
            prune_empty_groups: false,
            tx: Tx::default(),
            drag: None,
        }
    }

    /// Creates a grouped rack state populated from `(group_id, cards)` pairs.
    #[must_use]
    pub fn from_groups<I, C>(entries: I) -> Self
    where
        I: IntoIterator<Item = (G, C)>,
        C: IntoIterator<Item = K>,
    {
        let order = GroupedRackOrder::new(entries);
        let mut meta = HashMap::with_capacity(order.total_cards());
        for g in order.groups() {
            for k in g.cards.iter() {
                meta.insert(k.clone(), ModuleMeta::default());
            }
        }
        Self {
            order,
            meta,
            reorder_mode: ReorderMode::default(),
            prune_empty_groups: false,
            tx: Tx::default(),
            drag: None,
        }
    }

    /// When enabled, moving the last card out of a group automatically removes the empty source
    /// group and adjusts downstream group indices cleanly.
    #[must_use]
    pub const fn with_prune_empty_groups(mut self, prune: bool) -> Self {
        self.prune_empty_groups = prune;
        self
    }

    #[must_use]
    pub const fn with_reorder_mode(mut self, mode: ReorderMode) -> Self {
        self.reorder_mode = mode;
        self
    }

    #[must_use]
    pub const fn order(&self) -> &GroupedRackOrder<G, K> {
        &self.order
    }

    #[must_use]
    pub fn groups(&self) -> &[GroupEntry<G, K>] {
        self.order.groups()
    }

    #[must_use]
    pub fn group(&self, id: &G) -> Option<&GroupEntry<G, K>> {
        self.order.group(id)
    }

    #[must_use]
    pub fn group_index(&self, id: &G) -> Option<usize> {
        self.order.group_index(id)
    }

    #[must_use]
    pub fn locate_card(&self, card: &K) -> Option<(&G, usize)> {
        self.order.locate_card(card)
    }

    #[must_use]
    pub fn card_meta(&self, card: &K) -> Option<&ModuleMeta> {
        self.order
            .contains_card(card)
            .then(|| self.meta.get(card))
            .flatten()
    }

    /// Whether a cross-group card drag transaction is currently open.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.tx.is_open()
    }

    /// Active dragged card info `(card, origin_group, origin_index)`.
    #[must_use]
    pub fn dragged_card(&self) -> Option<(&K, &G, usize)> {
        self.drag
            .as_ref()
            .map(|d| (&d.card, &d.from_group, d.from_index))
    }

    /// Currently previewed drop target during an open drag.
    #[must_use]
    pub fn active_drop_target(&self) -> Option<&DropTarget<G>> {
        self.drag.as_ref().and_then(|d| d.target.as_ref())
    }

    /// Exact pre-drag grouped order snapshot captured when the active drag started.
    #[must_use]
    pub fn pre_drag_order(&self) -> Option<&GroupedRackOrder<G, K>> {
        self.tx.before()
    }

    /// Appends a new group at the end. Cancels any open drag first.
    pub fn add_group(
        &mut self,
        id: G,
        cards: impl IntoIterator<Item = K>,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> bool {
        self.insert_group(self.order.len(), id, cards, out)
    }

    /// Inserts a new group at `index` (clamped). Cancels any open drag first.
    pub fn insert_group(
        &mut self,
        index: usize,
        id: G,
        cards: impl IntoIterator<Item = K>,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> bool {
        if self.order.group_index(&id).is_some() {
            return false;
        }
        self.cancel_drag(out);
        let Some(at) = self.order.insert_group(index, id.clone(), cards) else {
            return false;
        };
        for k in self.order.groups()[at].cards.iter() {
            self.meta.entry(k.clone()).or_default();
        }
        out.push(GroupedRackEdit::GroupCreated {
            group: id,
            index: at,
        });
        true
    }

    /// Removes group `id` and all of its cards. Cancels any open drag first.
    pub fn remove_group(
        &mut self,
        id: &G,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> Option<GroupEntry<G, K>> {
        self.order.group_index(id)?;
        self.cancel_drag(out);
        let (idx, entry) = self.order.remove_group(id)?;
        for k in entry.cards.iter() {
            self.meta.remove(k);
        }
        out.push(GroupedRackEdit::GroupRemoved {
            group: entry.id.clone(),
            index: idx,
        });
        Some(entry)
    }

    /// Inserts `card` into `group` at `index` (clamped). Cancels any open drag first.
    pub fn insert_card(
        &mut self,
        group: &G,
        index: usize,
        card: K,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> bool {
        if self.order.group_index(group).is_none() || self.order.contains_card(&card) {
            return false;
        }
        self.cancel_drag(out);
        let Some(at) = self.order.insert_card(group, index, card.clone()) else {
            return false;
        };
        self.meta.insert(card.clone(), ModuleMeta::default());
        out.push(GroupedRackEdit::CardInserted {
            group: group.clone(),
            card,
            index: at,
        });
        true
    }

    /// Removes `card` from its owning group. Cancels any open drag first.
    pub fn remove_card(
        &mut self,
        card: &K,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> Option<(G, usize)> {
        if !self.order.contains_card(card) {
            return None;
        }
        self.cancel_drag(out);
        let (group, index) = self.order.remove_card(card)?;
        self.meta.remove(card);
        out.push(GroupedRackEdit::CardRemoved {
            group: group.clone(),
            card: card.clone(),
            index,
        });
        self.maybe_prune_group(&group, out);
        Some((group, index))
    }

    /// Reorders a group from `from` to `to` atomically.
    pub fn move_group(
        &mut self,
        from: usize,
        to: usize,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> bool {
        if from >= self.order.len() || self.order.is_empty() {
            return false;
        }
        let target = to.min(self.order.len() - 1);
        if from == target {
            return false;
        }
        self.cancel_drag(out);
        let gid = self.order.groups()[from].id.clone();
        if !self.order.move_group(from, target) {
            return false;
        }
        out.push(GroupedRackEdit::GroupMoved {
            group: gid,
            from,
            to: target,
        });
        true
    }

    /// Atomically moves a card within or across groups, clamping `to_index` to valid bounds and
    /// optionally pruning an emptied source group.
    pub fn move_card(
        &mut self,
        mv: MoveCard<G, K>,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> Option<MoveCard<G, K>> {
        self.cancel_drag(out);
        let before = self.order.clone();
        let actual = self.order.move_card(mv)?;
        let mut pruned: Option<(G, usize)> = None;
        if self.prune_empty_groups
            && actual.from_group != actual.to_group
            && self
                .order
                .group(&actual.from_group)
                .is_some_and(|g| g.cards.is_empty())
            && let Some((idx, entry)) = self.order.remove_group(&actual.from_group)
        {
            pruned = Some((entry.id, idx));
        }
        let after = self.order.clone();
        out.push(GroupedRackEdit::Transaction(Edit::Begin {
            before: before.clone(),
        }));
        out.push(GroupedRackEdit::Transaction(Edit::Preview {
            value: after.clone(),
        }));
        out.push(GroupedRackEdit::Transaction(Edit::Commit { before, after }));
        if let Some((group, index)) = pruned {
            out.push(GroupedRackEdit::GroupRemoved { group, index });
        }
        out.push(GroupedRackEdit::MoveCard {
            card: actual.card.clone(),
            from_group: actual.from_group.clone(),
            to_group: actual.to_group.clone(),
            to_index: actual.to_index,
        });
        Some(actual)
    }

    /// Updates card metadata flags (`folded`, `bypassed`, `solo`, `muted`).
    pub fn set_card_meta(
        &mut self,
        card: &K,
        meta: ModuleMeta,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> bool {
        if !self.order.contains_card(card) {
            return false;
        }
        let entry = self.meta.entry(card.clone()).or_default();
        if *entry == meta {
            return false;
        }
        *entry = meta;
        out.push(GroupedRackEdit::CardMeta {
            card: card.clone(),
            meta,
        });
        true
    }

    /// Starts a cross-group card drag transaction for `card`. Cancels any prior open drag first.
    pub fn begin_card_drag(&mut self, card: &K, out: &mut Vec<GroupedRackEdit<G, K>>) -> bool {
        let Some((from_group, from_index)) =
            self.order.locate_card(card).map(|(g, i)| (g.clone(), i))
        else {
            return false;
        };
        if self.tx.is_open() {
            self.cancel_drag(out);
        }
        let mut raw = Vec::new();
        self.tx.begin(self.order.clone(), &mut raw);
        self.drag = Some(ActiveCardDrag {
            card: card.clone(),
            from_group: from_group.clone(),
            from_index,
            target: Some(DropTarget::GroupSlot {
                group: from_group,
                index: from_index,
            }),
        });
        out.extend(raw.into_iter().map(GroupedRackEdit::Transaction));
        true
    }

    /// Updates the candidate landing target during an active card drag.
    ///
    /// - For [`DropTarget::GroupSlot`], validates the target group exists, clamps `index`, and
    ///   previews the move (live in `self.order` when [`ReorderMode::LivePreview`]).
    /// - For [`DropTarget::NewGroup`], clamps `insert_group_index` to `0..=groups.len()` and
    ///   holds the target until [`Self::commit_drop`] allocates the new group ID.
    pub fn preview_drop(
        &mut self,
        target: DropTarget<G>,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> bool {
        let (Some(snap), Some(drag)) = (self.tx.before().cloned(), self.drag.as_mut()) else {
            return false;
        };
        let mut raw = Vec::new();
        match target {
            DropTarget::GroupSlot { group, index } => {
                let Some(dest) = snap.group(&group) else {
                    return false;
                };
                let max_idx = if group == drag.from_group {
                    dest.cards.len().saturating_sub(1)
                } else {
                    dest.cards.len()
                };
                let clamped = index.min(max_idx);
                drag.target = Some(DropTarget::GroupSlot {
                    group: group.clone(),
                    index: clamped,
                });
                let mut preview = snap;
                let _ = preview.move_card(MoveCard {
                    card: drag.card.clone(),
                    from_group: drag.from_group.clone(),
                    to_group: group,
                    to_index: clamped,
                });
                match self.reorder_mode {
                    ReorderMode::LivePreview => {
                        self.tx.preview(&mut self.order, preview, &mut raw);
                    }
                    ReorderMode::IndicatorOnly => {
                        let mut scratch = preview.clone();
                        self.tx.preview(&mut scratch, preview, &mut raw);
                    }
                }
                out.extend(raw.into_iter().map(GroupedRackEdit::Transaction));
                true
            }
            DropTarget::NewGroup { insert_group_index } => {
                let clamped = insert_group_index.min(snap.len());
                drag.target = Some(DropTarget::NewGroup {
                    insert_group_index: clamped,
                });
                // Keep live order at the pre-drag snapshot while hovering a NewGroup zone so no
                // throwaway group ID is allocated before commit.
                if self.reorder_mode == ReorderMode::LivePreview {
                    self.tx.preview(&mut self.order, snap, &mut raw);
                    out.extend(raw.into_iter().map(GroupedRackEdit::Transaction));
                }
                true
            }
        }
    }

    /// Commits the active cross-group drag at its previewed [`DropTarget`].
    ///
    /// When the target is [`DropTarget::NewGroup`], `alloc_group_id` is called once to allocate
    /// the new group's identifier. If the drop results in no change or an invalid target, the
    /// transaction is cancelled and the exact pre-drag order is restored.
    pub fn commit_drop<F>(
        &mut self,
        alloc_group_id: F,
        out: &mut Vec<GroupedRackEdit<G, K>>,
    ) -> Option<MoveCard<G, K>>
    where
        F: FnOnce() -> G,
    {
        if !self.tx.is_open() {
            return None;
        }
        let snap = self.tx.before().cloned()?;
        let drag = self.drag.take()?;
        let Some(target) = drag.target else {
            self.cancel_open_tx(out);
            return None;
        };

        let mut next = snap.clone();
        let mut created_group: Option<(G, usize)> = None;
        let mut removed_group: Option<(G, usize)> = None;
        let actual_move: Option<MoveCard<G, K>> = match target {
            DropTarget::GroupSlot { group, index } => {
                let mv = next.move_card(MoveCard {
                    card: drag.card.clone(),
                    from_group: drag.from_group.clone(),
                    to_group: group,
                    to_index: index,
                });
                if let Some(ref actual) = mv
                    && self.prune_empty_groups
                    && actual.from_group != actual.to_group
                    && next
                        .group(&actual.from_group)
                        .is_some_and(|g| g.cards.is_empty())
                    && let Some((idx, entry)) = next.remove_group(&actual.from_group)
                {
                    removed_group = Some((entry.id, idx));
                }
                mv
            }
            DropTarget::NewGroup { insert_group_index } => {
                let new_id = alloc_group_id();
                if next.group_index(&new_id).is_some() {
                    self.cancel_open_tx(out);
                    return None;
                }
                let src_g_idx = next.group_index(&drag.from_group)?;
                let (_, _) = next.remove_card(&drag.card)?;
                let mut insert_at = insert_group_index.min(next.len());
                if self.prune_empty_groups
                    && next
                        .group(&drag.from_group)
                        .is_some_and(|g| g.cards.is_empty())
                    && let Some((idx, entry)) = next.remove_group(&drag.from_group)
                {
                    removed_group = Some((entry.id, idx));
                    if src_g_idx < insert_at {
                        insert_at = insert_at.saturating_sub(1);
                    }
                    insert_at = insert_at.min(next.len());
                }
                let actual_g_idx =
                    next.insert_group(insert_at, new_id.clone(), [drag.card.clone()])?;
                created_group = Some((new_id.clone(), actual_g_idx));
                Some(MoveCard {
                    card: drag.card.clone(),
                    from_group: drag.from_group.clone(),
                    to_group: new_id,
                    to_index: 0,
                })
            }
        };

        let Some(actual) = actual_move else {
            self.cancel_open_tx(out);
            return None;
        };

        let mut raw = Vec::new();
        self.tx.preview(&mut self.order, next, &mut raw);
        self.tx.commit(&mut raw);
        out.extend(raw.into_iter().map(GroupedRackEdit::Transaction));
        if let Some((group, index)) = removed_group {
            out.push(GroupedRackEdit::GroupRemoved { group, index });
        }
        if let Some((group, index)) = created_group {
            out.push(GroupedRackEdit::GroupCreated { group, index });
        }
        out.push(GroupedRackEdit::MoveCard {
            card: actual.card.clone(),
            from_group: actual.from_group.clone(),
            to_group: actual.to_group.clone(),
            to_index: actual.to_index,
        });
        Some(actual)
    }

    /// Cancels any open drag transaction and restores the exact pre-drag grouped order.
    pub fn cancel_drag(&mut self, out: &mut Vec<GroupedRackEdit<G, K>>) -> bool {
        if !self.tx.is_open() {
            self.drag = None;
            return false;
        }
        self.drag = None;
        self.cancel_open_tx(out);
        true
    }

    fn cancel_open_tx(&mut self, out: &mut Vec<GroupedRackEdit<G, K>>) {
        let mut raw = Vec::new();
        self.tx.cancel(&mut self.order, &mut raw);
        out.extend(raw.into_iter().map(GroupedRackEdit::Transaction));
    }

    fn maybe_prune_group(&mut self, group: &G, out: &mut Vec<GroupedRackEdit<G, K>>) {
        if self.prune_empty_groups
            && self.order.group(group).is_some_and(|g| g.cards.is_empty())
            && let Some((index, entry)) = self.order.remove_group(group)
        {
            out.push(GroupedRackEdit::GroupRemoved {
                group: entry.id,
                index,
            });
        }
    }
}

/// Laid-out bounds of a single group and its card slots for hit-testing cross-group drops.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupDropGeometry<G> {
    pub group: G,
    pub group_rect: Rect,
    pub card_rects: Vec<Rect>,
}

/// Resolves a pointer coordinate against explicit new-group drop zones and laid-out groups,
/// returning either [`DropTarget::NewGroup`] or [`DropTarget::GroupSlot`].
///
/// Explicit `new_group_zones` (`(insert_group_index, rect)`) are tested first so dedicated
/// between-group or trailing drop gutters take precedence over adjacent group bodies.
#[must_use]
pub fn resolve_drop_target<G: Clone>(
    pointer: Point,
    axis: Axis,
    groups: &[GroupDropGeometry<G>],
    new_group_zones: &[(usize, Rect)],
) -> Option<DropTarget<G>> {
    if !pointer.x.is_finite() || !pointer.y.is_finite() {
        return None;
    }
    for &(insert_group_index, rect) in new_group_zones {
        if rect_contains(rect, pointer) {
            return Some(DropTarget::NewGroup { insert_group_index });
        }
    }
    for g in groups {
        if !rect_contains(g.group_rect, pointer) {
            continue;
        }
        let mut index = g.card_rects.len();
        for (i, card_rect) in g.card_rects.iter().enumerate() {
            let mid = match axis {
                Axis::X => card_rect.x + card_rect.w * 0.5,
                Axis::Y => card_rect.y + card_rect.h * 0.5,
            };
            let coord = match axis {
                Axis::X => pointer.x,
                Axis::Y => pointer.y,
            };
            if coord < mid {
                index = i;
                break;
            }
        }
        return Some(DropTarget::GroupSlot {
            group: g.group.clone(),
            index,
        });
    }
    None
}

fn rect_contains(r: Rect, p: Point) -> bool {
    r.w > 0.0 && r.h > 0.0 && p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h
}
