#![forbid(unsafe_code)]
//! Retained `SlotTree` arena with generational [`SlotId`]s, per-slot [`DirtyFlags`],
//! relayout boundaries, double-buffered flat emit splicing, and budgeted end-of-frame eviction.

use std::collections::VecDeque;
use std::ops::Range;

use morf_core::{Rect, Size};
use morf_geometry::vector::{Draw, Gradient, Paint, Path, PathCmd};
use morf_interact::Vec2;
use morf_theme::{PlaneContext, Theme};

use crate::dsl::{
    BorderRamp, CanvasContent, CanvasKey, El, ElKind, ElRare, FastMap, Fill, Font, Id, Outline,
    Radius, Style, StyleExtra, f32_bits,
};
use crate::geometry_lane::{LaneBinding, LaneStore};
use crate::layout_el::{el_own_layout_key_parts, text_intrinsic_key};
use crate::renderer::{GroupSpan, PaintCmd};
use crate::runtime::{Axis, HitEntry, Ink, MemoStore, ScrollBounds};

/// Maximum number of detached slots reclaimed per frame (eliminates 600-frame burst sweeps).
const MAX_EVICT_PER_FRAME: usize = 64;

/// Generational handle identifying a retained node inside `SlotTree`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotId {
    index: u32,
    generation: u32,
}

impl SlotId {
    /// Returns the raw arena slot index.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self.index as usize
    }

    /// Returns the slot's generation counter.
    #[inline]
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

/// Stable reconciliation key matching an `El` to a retained `Slot` within its parent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotKey {
    /// Key kind (`0` = explicit `Id`, `1` = `Memo(uid, id)`, `2` = positional `(index, kind)`).
    pub tag: u8,
    /// Primary hash / discriminant.
    pub hash: u64,
    /// Disambiguation counter for duplicate sibling keys.
    pub occ: u32,
}

impl SlotKey {
    const TAG_ID: u8 = 0;
    const TAG_MEMO: u8 = 1;
    const TAG_POS: u8 = 2;

    #[inline]
    fn from_el(el: &El, pos: usize, occ: u32) -> Self {
        if let ElKind::Memo(uid, id) = el.kind {
            return Self {
                tag: Self::TAG_MEMO,
                hash: CanvasKey::new(0x4d45_4d4f_u64).u64(uid).u64(id).finish(),
                occ,
            };
        }
        if let Some(id) = el.id {
            return Self {
                tag: Self::TAG_ID,
                hash: CanvasKey::new(0x534c_4f54_u64).of(&id).finish(),
                occ,
            };
        }
        Self {
            tag: Self::TAG_POS,
            hash: ((pos as u64) << 8) | u64::from(el_kind_tag(&el.kind)),
            occ,
        }
    }
}

#[inline]
fn el_kind_tag(kind: &ElKind) -> u8 {
    match kind {
        ElKind::Col => 1,
        ElKind::Row => 2,
        ElKind::Stack => 3,
        ElKind::Grid(_) => 4,
        ElKind::Fits => 5,
        ElKind::Block => 6,
        ElKind::Spacer => 7,
        ElKind::Text(_) => 8,
        ElKind::Icon(_) => 9,
        ElKind::Image(_) => 10,
        ElKind::Canvas(_) => 11,
        ElKind::Memo(_, _) => 12,
        ElKind::GeometryLane(_) => 13,
    }
}

/// Per-slot invalidation bitflags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirtyFlags(u8);

impl DirtyFlags {
    /// No invalidation flags set.
    pub const NONE: Self = Self(0);
    /// This slot's own layout must be recomputed.
    pub const DIRTY_LAYOUT: Self = Self(1 << 0);
    /// This slot's own paint commands must be re-emitted.
    pub const DIRTY_PAINT: Self = Self(1 << 1);
    /// This slot's own hit-test entries must be re-emitted.
    pub const DIRTY_HIT: Self = Self(1 << 2);
    /// At least one descendant requires layout.
    pub const DIRTY_SUBTREE_LAYOUT: Self = Self(1 << 3);
    /// At least one descendant requires paint re-emission.
    pub const DIRTY_SUBTREE_PAINT: Self = Self(1 << 4);
    /// At least one descendant requires hit re-emission.
    pub const DIRTY_SUBTREE_HIT: Self = Self(1 << 5);
    /// All own dirty flags (`DIRTY_LAYOUT | DIRTY_PAINT | DIRTY_HIT`).
    pub const ALL_OWN: Self = Self(0b0000_0111);
    /// Any layout invalidation (self or subtree).
    pub const ANY_LAYOUT: Self = Self((1 << 0) | (1 << 3));
    /// Any emit invalidation (self or subtree layout/paint/hit).
    pub const ANY_EMIT: Self = Self(0b0011_1111);

    /// Returns `true` if no bits are set.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Returns `true` if all bits in `other` are set in `self`.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    /// Returns `true` if any bit in `other` is set in `self`.
    #[inline]
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Returns the bitwise OR of `self` and `other`.
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Sets all bits in `other`.
    #[inline]
    pub fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// Clears all bits in `other`.
    #[inline]
    pub fn remove(&mut self, other: Self) {
        self.0 &= !other.0;
    }
}

/// Per-frame telemetry counters reported by `SlotTree` for verification and profiling.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlotStats {
    /// Currently attached live slots in the retained tree.
    pub live_slots: usize,
    /// Total arena capacity (live + free slots).
    pub arena_len: usize,
    /// Newly allocated slots during the last frame.
    pub allocated_slots: usize,
    /// Detached slots reclaimed during the last frame.
    pub evicted_slots: usize,
    /// Slots whose layout was computed during the last frame.
    pub layout_computed_slots: usize,
    /// Slots whose retained layout was reused in O(1) without recomputing during the last frame.
    pub layout_reused_slots: usize,
    /// Slots whose display list / hit entries were re-emitted during the last frame.
    pub emitted_slots: usize,
    /// Clean subtrees spliced directly from the previous frame's flat emit arena.
    pub spliced_slots: usize,
    /// Relayout boundaries that halted upward `DIRTY_LAYOUT` propagation during the last frame.
    pub relayout_boundaries_hit: usize,
    /// Clean memo slots short-circuited in O(1) during reconcile.
    pub memo_reconcile_skips: usize,
}

/// Retained layout result owned directly by one [`Slot`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SlotLayoutNode {
    pub rect: Rect,
    pub content_w: f32,
    pub content_h: f32,
    pub fits_chosen: Option<usize>,
}

impl SlotLayoutNode {
    #[inline]
    pub(crate) fn bit_eq(&self, other: &Self) -> bool {
        self.fits_chosen == other.fits_chosen
            && f32_bits(self.content_w) == f32_bits(other.content_w)
            && f32_bits(self.content_h) == f32_bits(other.content_h)
            && f32_bits(self.rect.x) == f32_bits(other.rect.x)
            && f32_bits(self.rect.y) == f32_bits(other.rect.y)
            && f32_bits(self.rect.w) == f32_bits(other.rect.w)
            && f32_bits(self.rect.h) == f32_bits(other.rect.h)
    }
}

/// Incoming layout constraint tuple cached on each [`Slot`] for O(1) reuse checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SlotLayoutIn {
    pub rect: [u32; 4],
    pub c_avail: [u32; 2],
}

impl SlotLayoutIn {
    #[inline]
    pub(crate) fn new(rect: Rect, c_avail: Size) -> Self {
        Self {
            rect: [
                f32_bits(rect.x),
                f32_bits(rect.y),
                f32_bits(rect.w),
                f32_bits(rect.h),
            ],
            c_avail: [f32_bits(c_avail.w), f32_bits(c_avail.h)],
        }
    }

    #[inline]
    pub(crate) fn to_rect_and_c(self) -> (Rect, Size) {
        (
            Rect {
                x: f32::from_bits(self.rect[0]),
                y: f32::from_bits(self.rect[1]),
                w: f32::from_bits(self.rect[2]),
                h: f32::from_bits(self.rect[3]),
            },
            Size::new(
                f32::from_bits(self.c_avail[0]),
                f32::from_bits(self.c_avail[1]),
            ),
        )
    }
}

/// Top-level memo span recorded in [`EmitBuffers`] for publishing [`crate::KeyedSpan`]s.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MemoKeyedSpan {
    pub start: u32,
    pub len: u32,
    pub drawing: u64,
}

/// Contiguous slice ranges inside [`EmitBuffers`] owned by one retained [`Slot`].
#[derive(Debug, Clone, Default)]
pub(crate) struct EmitRanges {
    pub cmds: Range<u32>,
    pub hits: Range<u32>,
    pub rects: Range<u32>,
    pub disabled: Range<u32>,
    pub ancestry: Range<u32>,
    pub focus: Range<u32>,
    pub text_inputs: Range<u32>,
    pub scroll_bounds: Range<u32>,
    pub groups: Range<u32>,
    pub lanes: Range<u32>,
    pub memo_spans: Range<u32>,
}

/// Lazy signed offset delta accumulated on a spliced parent slot and pushed down only if descended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct EmitShift {
    pub cmds: i64,
    pub hits: i64,
    pub rects: i64,
    pub disabled: i64,
    pub ancestry: i64,
    pub focus: i64,
    pub text_inputs: i64,
    pub scroll_bounds: i64,
    pub groups: i64,
    pub lanes: i64,
    pub memo_spans: i64,
}

impl EmitShift {
    #[inline]
    pub(crate) const fn is_zero(&self) -> bool {
        self.cmds == 0
            && self.hits == 0
            && self.rects == 0
            && self.disabled == 0
            && self.ancestry == 0
            && self.focus == 0
            && self.text_inputs == 0
            && self.scroll_bounds == 0
            && self.groups == 0
            && self.lanes == 0
            && self.memo_spans == 0
    }

    #[inline]
    pub(crate) fn add_assign(&mut self, other: Self) {
        self.cmds += other.cmds;
        self.hits += other.hits;
        self.rects += other.rects;
        self.disabled += other.disabled;
        self.ancestry += other.ancestry;
        self.focus += other.focus;
        self.text_inputs += other.text_inputs;
        self.scroll_bounds += other.scroll_bounds;
        self.groups += other.groups;
        self.lanes += other.lanes;
        self.memo_spans += other.memo_spans;
    }

    #[inline]
    pub(crate) fn apply_to(&self, r: &mut EmitRanges) {
        shift_range(&mut r.cmds, self.cmds);
        shift_range(&mut r.hits, self.hits);
        shift_range(&mut r.rects, self.rects);
        shift_range(&mut r.disabled, self.disabled);
        shift_range(&mut r.ancestry, self.ancestry);
        shift_range(&mut r.focus, self.focus);
        shift_range(&mut r.text_inputs, self.text_inputs);
        shift_range(&mut r.scroll_bounds, self.scroll_bounds);
        shift_range(&mut r.groups, self.groups);
        shift_range(&mut r.lanes, self.lanes);
        shift_range(&mut r.memo_spans, self.memo_spans);
    }
}

#[inline]
fn shift_range(r: &mut Range<u32>, delta: i64) {
    if delta != 0 {
        r.start = (i64::from(r.start) + delta).max(0) as u32;
        r.end = (i64::from(r.end) + delta).max(0) as u32;
    }
}

/// Retained emission metadata for one [`Slot`].
#[derive(Debug, Clone, Default)]
pub(crate) struct SlotEmitSpan {
    pub ranges: EmitRanges,
    pub emit_frame: u64,
    pub drawing: u64,
    pub node_count: u32,
    pub ink: Ink,
    pub parent_id: Option<Id>,
    pub parent_disabled: bool,
    pub clip_bits: Option<[u32; 4]>,
    pub theme_gen: u64,
    pub plane_ctx: PlaneContext,
    pub valid: bool,
    pub has_overlay: bool,
    pub has_live_shader: bool,
    pub inside_memo: bool,
}

/// Flat double-buffered emission tables shared across all slots in a frame (zero per-slot `Vec` allocs).
#[derive(Default)]
pub(crate) struct EmitBuffers {
    pub cmds: Vec<PaintCmd>,
    pub hits: Vec<HitEntry>,
    pub rects: Vec<(Id, Rect)>,
    pub disabled: Vec<Id>,
    pub ancestry: Vec<(Id, Id)>,
    pub focus: Vec<Id>,
    pub text_inputs: Vec<(Id, bool)>,
    pub scroll_bounds: Vec<(Id, ScrollBounds)>,
    pub groups: Vec<GroupSpan>,
    pub lanes: Vec<LaneBinding>,
    pub memo_spans: Vec<MemoKeyedSpan>,
}

impl EmitBuffers {
    pub(crate) fn clear(&mut self) {
        self.cmds.clear();
        self.hits.clear();
        self.rects.clear();
        self.disabled.clear();
        self.ancestry.clear();
        self.focus.clear();
        self.text_inputs.clear();
        self.scroll_bounds.clear();
        self.groups.clear();
        self.lanes.clear();
        self.memo_spans.clear();
    }

    #[inline]
    pub(crate) fn snapshot_starts(&self) -> EmitRanges {
        EmitRanges {
            cmds: self.cmds.len() as u32..self.cmds.len() as u32,
            hits: self.hits.len() as u32..self.hits.len() as u32,
            rects: self.rects.len() as u32..self.rects.len() as u32,
            disabled: self.disabled.len() as u32..self.disabled.len() as u32,
            ancestry: self.ancestry.len() as u32..self.ancestry.len() as u32,
            focus: self.focus.len() as u32..self.focus.len() as u32,
            text_inputs: self.text_inputs.len() as u32..self.text_inputs.len() as u32,
            scroll_bounds: self.scroll_bounds.len() as u32..self.scroll_bounds.len() as u32,
            groups: self.groups.len() as u32..self.groups.len() as u32,
            lanes: self.lanes.len() as u32..self.lanes.len() as u32,
            memo_spans: self.memo_spans.len() as u32..self.memo_spans.len() as u32,
        }
    }

    #[inline]
    pub(crate) fn finish_ranges(&self, starts: EmitRanges) -> EmitRanges {
        EmitRanges {
            cmds: starts.cmds.start..self.cmds.len() as u32,
            hits: starts.hits.start..self.hits.len() as u32,
            rects: starts.rects.start..self.rects.len() as u32,
            disabled: starts.disabled.start..self.disabled.len() as u32,
            ancestry: starts.ancestry.start..self.ancestry.len() as u32,
            focus: starts.focus.start..self.focus.len() as u32,
            text_inputs: starts.text_inputs.start..self.text_inputs.len() as u32,
            scroll_bounds: starts.scroll_bounds.start..self.scroll_bounds.len() as u32,
            groups: starts.groups.start..self.groups.len() as u32,
            lanes: starts.lanes.start..self.lanes.len() as u32,
            memo_spans: starts.memo_spans.start..self.memo_spans.len() as u32,
        }
    }
}

/// One retained node in [`SlotTree`].
pub(crate) struct Slot {
    pub parent: Option<SlotId>,
    pub key: SlotKey,
    pub children: Vec<SlotId>,
    pub attached: bool,
    pub dirty: DirtyFlags,
    pub is_relayout_boundary: bool,
    pub had_child_floor: bool,
    pub sub_floor_w: bool,
    pub sub_floor_h: bool,
    pub sub_content_floor_h: bool,
    pub has_overlay_descendant: bool,
    pub has_spring_descendant: bool,
    pub has_dynamic_descendant: bool,
    pub is_memo: bool,
    pub memo_key: Option<(u64, u64)>,
    pub memo_rev: u64,
    pub is_fits: bool,
    pub is_weld: bool,
    pub el_id: Option<Id>,
    pub layout_props_hash: u64,
    pub paint_props_hash: u64,
    pub hit_props_hash: u64,
    pub text_non_str_layout_hash: u64,
    pub cached_text_intrinsic: Option<[u32; 3]>,
    pub dep_theme_gen: u64,
    pub dep_env_text_key: u64,
    pub layout: SlotLayoutNode,
    pub target_rect: Rect,
    pub layout_in: Option<SlotLayoutIn>,
    pub floor_cache: Option<Size>,
    pub measure_cache: [Option<([u32; 4], Size)>; 2],
    pub emit: SlotEmitSpan,
    pub child_shift: EmitShift,
    pub propagated_frame: Option<u64>,
}

impl Slot {
    fn new(parent: Option<SlotId>, key: SlotKey) -> Self {
        Self {
            parent,
            key,
            children: Vec::new(),
            attached: true,
            dirty: DirtyFlags::ALL_OWN,
            is_relayout_boundary: false,
            had_child_floor: false,
            sub_floor_w: false,
            sub_floor_h: false,
            sub_content_floor_h: false,
            has_overlay_descendant: false,
            has_spring_descendant: false,
            has_dynamic_descendant: false,
            is_memo: false,
            memo_key: None,
            memo_rev: 0,
            is_fits: false,
            is_weld: false,
            el_id: None,
            layout_props_hash: 0,
            paint_props_hash: 0,
            hit_props_hash: 0,
            text_non_str_layout_hash: 0,
            cached_text_intrinsic: None,
            dep_theme_gen: u64::MAX,
            dep_env_text_key: u64::MAX,
            layout: SlotLayoutNode::default(),
            target_rect: Rect::default(),
            layout_in: None,
            floor_cache: None,
            measure_cache: [None; 2],
            emit: SlotEmitSpan::default(),
            child_shift: EmitShift::default(),
            propagated_frame: None,
        }
    }

    #[inline]
    pub(crate) fn clear_layout_caches(&mut self) {
        self.floor_cache = None;
        self.measure_cache = [None; 2];
    }

    #[inline]
    pub(crate) fn lookup_measure(&self, key: [u32; 4]) -> Option<Size> {
        if let Some((k, s)) = self.measure_cache[0]
            && k == key
        {
            return Some(s);
        }
        if let Some((k, s)) = self.measure_cache[1]
            && k == key
        {
            return Some(s);
        }
        None
    }

    #[inline]
    pub(crate) fn store_measure(&mut self, key: [u32; 4], size: Size) {
        if self.measure_cache[0].is_some_and(|(k, _)| k == key) {
            self.measure_cache[0] = Some((key, size));
            return;
        }
        self.measure_cache[1] = self.measure_cache[0];
        self.measure_cache[0] = Some((key, size));
    }
}

struct SlotEntry {
    generation: u32,
    slot: Option<Slot>,
}

/// Environment passed into [`SlotTree::reconcile`].
pub(crate) struct ReconcileEnv<'a> {
    pub memos: &'a MemoStore,
    pub lanes: &'a LaneStore,
    pub rects: &'a FastMap<Id, Rect>,
    pub scroll_offsets: &'a FastMap<Id, Vec2>,
    pub hovered_scrollbar: Option<(Id, Axis)>,
    pub active_scrollbar: Option<(Id, Axis)>,
    pub default_font: Option<&'a Font>,
    pub theme: &'a Theme,
    pub theme_gen: u64,
    pub env_text_key: u64,
    pub cache_sized: bool,
}

#[derive(Clone, Copy)]
struct ReconcileOut {
    propagates_layout: bool,
    subtree_layout: bool,
    subtree_paint: bool,
    subtree_hit: bool,
    has_overlay: bool,
    has_spring: bool,
    has_dynamic: bool,
    floor_w: bool,
    floor_h: bool,
    content_floor_h: bool,
}

/// Generational retained slot arena owning node identity, per-slot dirty bitflags,
/// retained layout geometry, and double-buffered flat emit slices.
#[derive(Default)]
pub(crate) struct SlotTree {
    entries: Vec<SlotEntry>,
    free_indices: Vec<u32>,
    detached: VecDeque<SlotId>,
    root: Option<SlotId>,
    live_count: usize,
    pub(crate) emit_frame: u64,
    pub(crate) last_viewport: Option<[u32; 2]>,
    pub(crate) last_env_text_key: u64,
    pub(crate) last_root_sizes: (Size, Size),
    pub(crate) prev_emit: EmitBuffers,
    pub(crate) curr_emit: EmitBuffers,
    pub(crate) stats: SlotStats,
    /// Scratch map reused when reconciling containers with > 8 children.
    key_scratch: FastMap<SlotKey, SlotId>,
    /// Scratch map counting duplicate sibling `(tag, hash)` occurrences during reconcile.
    occ_scratch: FastMap<(u8, u64), u32>,
    /// Reusable index map for `Id -> SlotId` lookup during diagnostics / tests.
    id_index: FastMap<Id, SlotId>,
    /// Reusable scratch stack for `push_down_shift` (zero per-frame heap allocations).
    shift_scratch: Vec<SlotId>,
}

impl SlotTree {
    #[inline]
    pub(crate) fn stats(&self) -> SlotStats {
        SlotStats {
            live_slots: self.live_count,
            arena_len: self.entries.len(),
            ..self.stats
        }
    }

    #[inline]
    pub(crate) fn live_slots(&self) -> usize {
        self.live_count
    }

    #[inline]
    pub(crate) fn slot_id_of(&self, id: Id) -> Option<SlotId> {
        let &sid = self.id_index.get(&id)?;
        self.get(sid).filter(|s| s.attached).map(|_| sid)
    }

    #[inline]
    pub(crate) fn get(&self, id: SlotId) -> Option<&Slot> {
        let e = self.entries.get(id.index as usize)?;
        (e.generation == id.generation)
            .then_some(e.slot.as_ref())
            .flatten()
    }

    #[inline]
    pub(crate) fn get_mut(&mut self, id: SlotId) -> Option<&mut Slot> {
        let e = self.entries.get_mut(id.index as usize)?;
        (e.generation == id.generation)
            .then_some(e.slot.as_mut())
            .flatten()
    }

    #[inline]
    pub(crate) fn slot(&self, id: SlotId) -> &Slot {
        self.get(id).expect("live SlotId")
    }

    #[inline]
    pub(crate) fn slot_mut(&mut self, id: SlotId) -> &mut Slot {
        self.get_mut(id).expect("live SlotId")
    }

    fn alloc(&mut self, parent: Option<SlotId>, key: SlotKey) -> SlotId {
        self.live_count += 1;
        self.stats.allocated_slots += 1;
        if let Some(idx) = self.free_indices.pop() {
            let entry = &mut self.entries[idx as usize];
            entry.generation = entry.generation.wrapping_add(1).max(1);
            let id = SlotId {
                index: idx,
                generation: entry.generation,
            };
            entry.slot = Some(Slot::new(parent, key));
            id
        } else {
            let idx = self.entries.len() as u32;
            let id = SlotId {
                index: idx,
                generation: 1,
            };
            self.entries.push(SlotEntry {
                generation: 1,
                slot: Some(Slot::new(parent, key)),
            });
            id
        }
    }

    fn detach(&mut self, id: SlotId) {
        if let Some(s) = self.get_mut(id)
            && s.attached
        {
            s.attached = false;
            s.parent = None;
            s.emit.valid = false;
            self.detached.push_back(id);
        }
    }

    /// Reclaims up to [`MAX_EVICT_PER_FRAME`] detached slots and queues their children for smooth
    /// budgeted cleanup without frame spikes.
    pub(crate) fn evict_budgeted(&mut self) {
        let mut evicted = 0usize;
        while evicted < MAX_EVICT_PER_FRAME {
            let Some(id) = self.detached.pop_front() else {
                break;
            };
            let idx = id.index as usize;
            let Some(entry) = self.entries.get_mut(idx) else {
                continue;
            };
            if entry.generation != id.generation {
                continue;
            }
            let Some(slot) = entry.slot.as_ref() else {
                continue;
            };
            if slot.attached {
                continue;
            }
            let mut slot = entry.slot.take().expect("checked is_some");
            if let Some(el_id) = slot.el_id
                && self.id_index.get(&el_id) == Some(&id)
            {
                self.id_index.remove(&el_id);
            }
            for child_id in slot.children.drain(..) {
                self.detach(child_id);
            }
            self.free_indices.push(id.index);
            self.live_count = self.live_count.saturating_sub(1);
            evicted += 1;
        }
        self.stats.evicted_slots = evicted;
    }

    /// Resets per-frame telemetry counters at the start of a frame.
    pub(crate) fn begin_frame_stats(&mut self) {
        self.stats = SlotStats::default();
    }

    /// Marks `id` and its ancestor chain dirty with `subtree_flags`.
    pub(crate) fn mark_ancestors(&mut self, mut id: Option<SlotId>, subtree_flags: DirtyFlags) {
        while let Some(cur) = id {
            let Some(s) = self.get_mut(cur) else { break };
            if s.dirty.contains(subtree_flags) {
                break;
            }
            s.dirty.insert(subtree_flags);
            if subtree_flags.intersects(DirtyFlags::DIRTY_SUBTREE_LAYOUT) {
                s.clear_layout_caches();
            }
            id = s.parent;
        }
    }

    /// Pushes accumulated lazy `child_shift` & `propagated_frame` from `parent_id` to its direct
    /// children when descending into a previously spliced subtree.
    pub(crate) fn push_down_shift(&mut self, parent_id: SlotId) {
        let base = self.shift_scratch.len();
        let (mut shift, prop_frame, is_fits, fits_chosen, is_memo) = {
            let s = self.slot_mut(parent_id);
            if s.child_shift.is_zero() && s.propagated_frame.is_none() {
                return;
            }
            let sh = std::mem::take(&mut s.child_shift);
            let pf = s.propagated_frame.take();
            (sh, pf, s.is_fits, s.layout.fits_chosen, s.is_memo)
        };
        if is_memo {
            // A memo boundary owns its own collapsed `MemoKeyedSpan`; its outer
            // memo_spans offset delta does not apply to inner child ranges.
            shift.memo_spans = 0;
        }
        let n = self.slot(parent_id).children.len();
        self.shift_scratch.reserve(n);
        for i in 0..n {
            let cid = self.slot(parent_id).children[i];
            self.shift_scratch.push(cid);
        }
        for idx in 0..n {
            let child_id = self.shift_scratch[base + idx];
            if let Some(c) = self.get_mut(child_id) {
                if is_fits && fits_chosen != Some(idx) {
                    c.emit.valid = false;
                    continue;
                }
                c.child_shift.add_assign(shift);
                if c.emit.valid {
                    shift.apply_to(&mut c.emit.ranges);
                    if let Some(pf) = prop_frame {
                        c.emit.emit_frame = pf;
                        c.propagated_frame = Some(pf);
                    }
                }
            }
        }
        self.shift_scratch.truncate(base);
    }

    /// Shifts the root emit command span by `by` (O(1) adjustment for `clip_scene_to`).
    pub(crate) fn shift_root_cmds(&mut self, by: usize) {
        let delta = by as i64;
        for l in &mut self.prev_emit.lanes {
            l.cmd_idx = (i64::from(l.cmd_idx) + delta).max(0) as u32;
        }
        for ms in &mut self.prev_emit.memo_spans {
            ms.start = (i64::from(ms.start) + delta).max(0) as u32;
        }
        let Some(root_id) = self.root else { return };
        if let Some(r) = self.get_mut(root_id) {
            r.child_shift.cmds += delta;
            if r.emit.valid {
                shift_range(&mut r.emit.ranges.cmds, delta);
            }
        }
    }

    /// Reconciles `root` into the retained [`SlotTree`], computing exact per-slot [`DirtyFlags`]
    /// and stopping upward `DIRTY_LAYOUT` propagation at relayout boundaries.
    pub(crate) fn reconcile(&mut self, root: &El, env: &ReconcileEnv<'_>) -> SlotId {
        let root_key = SlotKey::from_el(root, 0, 0);
        let existing_root = self.root.filter(|&rid| {
            self.get(rid)
                .is_some_and(|s| s.attached && s.key == root_key)
        });
        let root_id = match existing_root {
            Some(rid) => rid,
            None => {
                if let Some(old) = self.root.take() {
                    self.detach(old);
                }
                let nid = self.alloc(None, root_key);
                self.root = Some(nid);
                nid
            }
        };
        let out = self.reconcile_node(root, root_id, existing_root.is_none(), env);
        if out.propagates_layout || out.subtree_layout {
            let s = self.slot_mut(root_id);
            if out.propagates_layout {
                s.dirty.insert(DirtyFlags::DIRTY_LAYOUT);
                s.clear_layout_caches();
            } else {
                s.dirty.insert(DirtyFlags::DIRTY_SUBTREE_LAYOUT);
            }
        }
        self.root = Some(root_id);
        root_id
    }

    fn reconcile_node(
        &mut self,
        raw_el: &El,
        slot_id: SlotId,
        is_new: bool,
        env: &ReconcileEnv<'_>,
    ) -> ReconcileOut {
        // Memo O(1) short-circuit: when a memo slot is unchanged and has no dynamic descendants,
        // skip reconciling its entire subtree.
        let (is_memo, memo_key, memo_rev, memo_dirty) = if let ElKind::Memo(uid, id) = raw_el.kind {
            if env.memos.owns(uid) {
                let (rev, dirty) = env
                    .memos
                    .slot(uid, id)
                    .map_or((0, true), |m| (m.rev, m.dirty));
                (true, Some((uid, id)), rev, dirty)
            } else {
                (false, None, 0, true)
            }
        } else {
            (false, None, 0, false)
        };

        if is_memo && !is_new && !memo_dirty {
            let short = {
                let s = self.slot(slot_id);
                (s.is_memo
                    && s.memo_key == memo_key
                    && s.memo_rev == memo_rev
                    && !s.has_dynamic_descendant
                    && s.dep_theme_gen == env.theme_gen
                    && s.dep_env_text_key == env.env_text_key
                    && s.dirty.is_empty())
                .then_some((
                    s.has_overlay_descendant,
                    s.has_spring_descendant,
                    s.sub_floor_w,
                    s.sub_floor_h,
                    s.sub_content_floor_h,
                ))
            };
            if let Some((has_overlay, has_spring, floor_w, floor_h, content_floor_h)) = short {
                self.stats.memo_reconcile_skips += 1;
                return ReconcileOut {
                    propagates_layout: false,
                    subtree_layout: false,
                    subtree_paint: false,
                    subtree_hit: false,
                    has_overlay,
                    has_spring,
                    has_dynamic: false,
                    floor_w,
                    floor_h,
                    content_floor_h,
                };
            }
        }

        let el = env.memos.resolve(raw_el);
        let cross_memo = matches!(raw_el.kind, ElKind::Memo(uid, _) if !env.memos.owns(uid));

        // 1. Hash own layout, paint, and hit properties exhaustively.
        let layout_parts = el_own_layout_key_parts(
            el,
            env.rects,
            env.scroll_offsets,
            env.default_font,
            env.theme,
        );
        let (paint_hash, always_dirty_paint, has_live_shader) = hash_el_paint_own(el, env);
        let (hit_hash, always_dirty_hit) = hash_el_hit_own(el, env.cache_sized);

        // Text relayout-boundary optimization: if non-text layout properties are unchanged and
        // measured (eff_w, eff_h, floor_h) did not change, avoid setting DIRTY_LAYOUT!
        let (mut own_layout_changed, new_text_intrinsic) = if is_new {
            let ti = text_intrinsic_key(el, env.default_font, env.theme);
            (true, ti)
        } else {
            let s = self.slot(slot_id);
            let env_changed = s.dep_env_text_key != env.env_text_key;
            if env_changed {
                let ti = text_intrinsic_key(el, env.default_font, env.theme);
                (true, ti)
            } else if layout_parts.is_plain_text
                && s.text_non_str_layout_hash == layout_parts.non_text_hash
                && s.cached_text_intrinsic.is_some()
            {
                if s.layout_props_hash == layout_parts.full_hash {
                    (false, s.cached_text_intrinsic)
                } else {
                    let ti = text_intrinsic_key(el, env.default_font, env.theme);
                    (ti != s.cached_text_intrinsic, ti)
                }
            } else {
                let ti = text_intrinsic_key(el, env.default_font, env.theme);
                (s.layout_props_hash != layout_parts.full_hash, ti)
            }
        };

        let (own_paint_changed, own_hit_changed, prev_el_id) = if is_new {
            (true, true, None)
        } else {
            let s = self.slot(slot_id);
            let theme_changed = s.dep_theme_gen != env.theme_gen;
            (
                always_dirty_paint
                    || theme_changed
                    || s.paint_props_hash != paint_hash
                    || s.is_memo != is_memo
                    || s.memo_key != memo_key,
                always_dirty_hit || s.hit_props_hash != hit_hash,
                s.el_id,
            )
        };

        if prev_el_id != el.id {
            if let Some(old_id) = prev_el_id
                && self.id_index.get(&old_id) == Some(&slot_id)
            {
                self.id_index.remove(&old_id);
            }
            if let Some(new_id) = el.id {
                self.id_index.insert(new_id, slot_id);
            }
        } else if is_new && let Some(new_id) = el.id {
            self.id_index.insert(new_id, slot_id);
        }

        // 2. Reconcile children against previous `slot.children` (zero-alloc steady fast path).
        let child_count = el.children.len();
        let in_order_match = {
            let old = &self.slot(slot_id).children;
            if old.len() != child_count {
                false
            } else if child_count == 0 {
                true
            } else {
                let mut ok = true;
                // Because `old` was built with canonical occurrence counts per `(tag, hash)`,
                // an element-for-element match on `(tag, hash)` guarantees every `got.occ` is
                // already exact — including when duplicate sibling `Id`s are present.
                for (pos, (child_el, &old_cid)) in el.children.iter().zip(old.iter()).enumerate() {
                    let want = SlotKey::from_el(child_el, pos, 0);
                    let got = self.slot(old_cid).key;
                    if got.tag != want.tag || got.hash != want.hash {
                        ok = false;
                        break;
                    }
                }
                ok
            }
        };

        let mut new_flags: Vec<bool> = Vec::new();
        if !in_order_match {
            let old_children = std::mem::take(&mut self.slot_mut(slot_id).children);
            let mut new_children: Vec<SlotId> = Vec::with_capacity(child_count);
            new_flags.reserve(child_count);

            if child_count == 0 {
                for old_c in old_children {
                    self.detach(old_c);
                }
            } else if old_children.is_empty() {
                let use_occ_map = child_count > 8;
                if use_occ_map {
                    self.occ_scratch.clear();
                }
                for (pos, child_el) in el.children.iter().enumerate() {
                    let mut key = SlotKey::from_el(child_el, pos, 0);
                    if key.tag != SlotKey::TAG_POS {
                        let occ = if use_occ_map {
                            let c = self.occ_scratch.entry((key.tag, key.hash)).or_insert(0);
                            let v = *c;
                            *c += 1;
                            v
                        } else {
                            new_children
                                .iter()
                                .filter(|&&cid| {
                                    let k = self.slot(cid).key;
                                    k.tag == key.tag && k.hash == key.hash
                                })
                                .count() as u32
                        };
                        key.occ = occ;
                    }
                    let cid = self.alloc(Some(slot_id), key);
                    new_children.push(cid);
                    new_flags.push(true);
                }
            } else {
                // General keyed/positional reconciliation.
                let use_map = old_children.len() > 8 || child_count > 8;
                if use_map {
                    self.key_scratch.clear();
                    self.occ_scratch.clear();
                    for &old_cid in &old_children {
                        let k = self.slot(old_cid).key;
                        self.key_scratch.insert(k, old_cid);
                    }
                }
                let mut used_old: Vec<bool> = if use_map {
                    Vec::new()
                } else {
                    vec![false; old_children.len()]
                };
                for (pos, child_el) in el.children.iter().enumerate() {
                    let mut key = SlotKey::from_el(child_el, pos, 0);
                    if key.tag != SlotKey::TAG_POS {
                        let occ = if use_map {
                            let c = self.occ_scratch.entry((key.tag, key.hash)).or_insert(0);
                            let v = *c;
                            *c += 1;
                            v
                        } else {
                            new_children
                                .iter()
                                .filter(|&&cid| {
                                    let k = self.slot(cid).key;
                                    k.tag == key.tag && k.hash == key.hash
                                })
                                .count() as u32
                        };
                        key.occ = occ;
                    }
                    let matched = if use_map {
                        self.key_scratch.remove(&key)
                    } else {
                        old_children
                            .iter()
                            .enumerate()
                            .find(|&(i, &cid)| !used_old[i] && self.slot(cid).key == key)
                            .map(|(i, &cid)| {
                                used_old[i] = true;
                                cid
                            })
                    };
                    if let Some(cid) = matched {
                        new_children.push(cid);
                        new_flags.push(false);
                    } else {
                        let cid = self.alloc(Some(slot_id), key);
                        new_children.push(cid);
                        new_flags.push(true);
                    }
                }
                if use_map {
                    let leftover: Vec<SlotId> = self.key_scratch.drain().map(|(_, v)| v).collect();
                    for old_cid in leftover {
                        self.detach(old_cid);
                    }
                } else {
                    for (i, &old_cid) in old_children.iter().enumerate() {
                        if !used_old[i] {
                            self.detach(old_cid);
                        }
                    }
                }
            }
            self.slot_mut(slot_id).children = new_children;
            own_layout_changed = true;
        }

        // 3. Recurse into children and aggregate bottom-up flags.
        let mut any_child_prop_layout = false;
        let mut any_child_subtree_layout = false;
        let mut any_child_subtree_paint = false;
        let mut any_child_subtree_hit = false;
        let mut any_child_floor_w = false;
        let mut any_child_floor_h = false;
        let mut any_child_content_floor_h = false;
        let mut has_overlay = layout_parts.has_overlay_self;
        let mut has_spring = layout_parts.has_spring_self;
        let mut has_dynamic = layout_parts.is_dynamic_self
            || always_dirty_paint
            || always_dirty_hit
            || has_live_shader
            || cross_memo
            || matches!(el.kind, ElKind::GeometryLane(_));

        for (i, child_el) in el.children.iter().enumerate() {
            let cid = self.slot(slot_id).children[i];
            let child_is_new = new_flags.get(i).copied().unwrap_or(false);
            let co = self.reconcile_node(child_el, cid, child_is_new, env);
            any_child_prop_layout |= co.propagates_layout;
            any_child_subtree_layout |= co.subtree_layout;
            any_child_subtree_paint |= co.subtree_paint;
            any_child_subtree_hit |= co.subtree_hit;
            any_child_floor_w |= co.floor_w;
            any_child_floor_h |= co.floor_h;
            any_child_content_floor_h |= co.content_floor_h;
            has_overlay |= co.has_overlay;
            has_spring |= co.has_spring;
            has_dynamic |= co.has_dynamic;
        }

        // 4. Update this slot's state and compute relayout boundary stop.
        let child_contributes_floor =
            (!layout_parts.scroll_x && !layout_parts.has_min_w && any_child_floor_w)
                || (!layout_parts.scroll_y
                    && !layout_parts.has_min_h
                    && (any_child_floor_h || any_child_content_floor_h));
        let sub_floor_w = layout_parts.own_floor_w
            || (!layout_parts.scroll_x && !layout_parts.has_min_w && any_child_floor_w);
        let sub_floor_h = layout_parts.own_floor_h
            || (!layout_parts.scroll_y && !layout_parts.has_min_h && any_child_floor_h);
        let sub_content_floor_h = layout_parts.own_content_floor_h
            || (!layout_parts.scroll_y && !layout_parts.has_min_h && any_child_content_floor_h);

        let prev_had_child_floor = self.slot(slot_id).had_child_floor;
        let is_relayout_boundary = layout_parts.fixed_outer
            && !has_overlay
            && !has_spring
            && !prev_had_child_floor
            && !child_contributes_floor;

        let slot = self.slot_mut(slot_id);
        slot.el_id = el.id;
        slot.is_memo = is_memo;
        slot.memo_key = memo_key;
        slot.memo_rev = memo_rev;
        slot.is_fits = matches!(el.kind, ElKind::Fits);
        slot.is_weld = layout_parts.is_weld_self;
        slot.has_overlay_descendant = has_overlay;
        slot.has_spring_descendant = has_spring;
        slot.has_dynamic_descendant = has_dynamic;
        slot.had_child_floor = child_contributes_floor;
        slot.sub_floor_w = sub_floor_w;
        slot.sub_floor_h = sub_floor_h;
        slot.sub_content_floor_h = sub_content_floor_h;
        slot.is_relayout_boundary = is_relayout_boundary;
        slot.layout_props_hash = layout_parts.full_hash;
        slot.text_non_str_layout_hash = layout_parts.non_text_hash;
        slot.cached_text_intrinsic = new_text_intrinsic;
        slot.paint_props_hash = paint_hash;
        slot.hit_props_hash = hit_hash;
        slot.dep_theme_gen = env.theme_gen;
        slot.dep_env_text_key = env.env_text_key;

        let mut layout_dirty_here = own_layout_changed || any_child_prop_layout;
        if slot.is_weld && (any_child_prop_layout || any_child_subtree_layout) {
            slot.dirty.insert(DirtyFlags::DIRTY_PAINT);
        }
        if layout_dirty_here {
            slot.dirty.insert(DirtyFlags::ALL_OWN);
            slot.clear_layout_caches();
        } else if any_child_subtree_layout {
            slot.dirty.insert(DirtyFlags::DIRTY_SUBTREE_LAYOUT);
        }
        if own_paint_changed || has_live_shader {
            slot.dirty.insert(DirtyFlags::DIRTY_PAINT);
        }
        if own_hit_changed {
            slot.dirty.insert(DirtyFlags::DIRTY_HIT);
        }
        if any_child_subtree_paint {
            slot.dirty.insert(DirtyFlags::DIRTY_SUBTREE_PAINT);
        }
        if any_child_subtree_hit {
            slot.dirty.insert(DirtyFlags::DIRTY_SUBTREE_HIT);
        }

        // Relayout boundary check: if only descendants caused layout dirty (our own outer
        // layout props did NOT change) and we are a relayout boundary with an existing layout_in,
        // halt upward DIRTY_LAYOUT propagation here!
        let propagates_layout = if own_layout_changed || is_new {
            true
        } else if any_child_prop_layout {
            if is_relayout_boundary && slot.layout_in.is_some() {
                layout_dirty_here = true;
                self.stats.relayout_boundaries_hit += 1;
                false
            } else {
                true
            }
        } else {
            false
        };

        let s_dirty = self.slot(slot_id).dirty;
        ReconcileOut {
            propagates_layout,
            subtree_layout: layout_dirty_here
                || any_child_subtree_layout
                || s_dirty.intersects(DirtyFlags::ANY_LAYOUT),
            subtree_paint: s_dirty
                .intersects(DirtyFlags::DIRTY_PAINT.union(DirtyFlags::DIRTY_SUBTREE_PAINT)),
            subtree_hit: s_dirty
                .intersects(DirtyFlags::DIRTY_HIT.union(DirtyFlags::DIRTY_SUBTREE_HIT)),
            has_overlay,
            has_spring,
            has_dynamic,
            floor_w: sub_floor_w,
            floor_h: sub_floor_h,
            content_floor_h: sub_content_floor_h,
        }
    }
}

/// Exhaustively hashes every paint-affecting property of `el`.
/// Returns `(paint_hash, always_dirty, has_live_shader)`.
fn hash_el_paint_own(el: &El, env: &ReconcileEnv<'_>) -> (u64, bool, bool) {
    let El {
        kind,
        id,
        children: _,
        style,
        gap: _,
        pad: _,
        width: _,
        height: _,
        grow: _,
        shrink: _,
        basis: _,
        align: _,
        align_self: _,
        justify: _,
        scroll,
        clip,
        disabled,
        focusable: _,
        pass_through: _,
        overlay,
        plane,
        accent,
        tip: _,
        a11y: _,
        rare,
    } = el;
    let mut k = CanvasKey::new(0x5041_494e_u64)
        .bool(*scroll)
        .bool(*clip)
        .bool(*disabled)
        .bool(*overlay)
        .u64(*plane as u64)
        .u64(accent.map_or(0, |a| a as u64 + 1));
    let mut always_dirty = false;
    let mut has_live_shader = false;

    match kind {
        ElKind::Col => k = k.u64(1),
        ElKind::Row => k = k.u64(2),
        ElKind::Stack => k = k.u64(3),
        ElKind::Grid(n) => k = k.u64(4).u64(*n as u64),
        ElKind::Fits => k = k.u64(5),
        ElKind::Block => k = k.u64(6),
        ElKind::Spacer => k = k.u64(7),
        ElKind::Text(t) => k = k.u64(8).str(t),
        ElKind::Icon(ch) => k = k.u64(9).u64(u64::from(*ch)),
        ElKind::Image(img) => {
            let ramp = img.ramp();
            k = k.u64(10).u64(img.content_hash()).u64(ramp.len() as u64);
            for st in ramp {
                k = k
                    .f32(st.offset)
                    .f32(st.rgba[0])
                    .f32(st.rgba[1])
                    .f32(st.rgba[2])
                    .f32(st.rgba[3]);
            }
        }
        ElKind::Canvas(content) => {
            k = k.u64(11);
            match content {
                CanvasContent::Fixed(draws) => {
                    k = hash_draws_key(k.u64(1), draws);
                }
                CanvasContent::Unit(draws) => {
                    k = hash_draws_key(k.u64(2), draws);
                }
                CanvasContent::Sized(cb) => {
                    k = k
                        .u64(3)
                        .u64(std::sync::Arc::as_ptr(&cb.0) as *const () as usize as u64);
                    if !env.cache_sized {
                        always_dirty = true;
                    }
                }
                CanvasContent::Keyed(key, _) => {
                    k = k.u64(4).u64(*key);
                }
            }
        }
        ElKind::Memo(u, id) => {
            k = k.u64(12).u64(*u).u64(*id);
        }
        ElKind::GeometryLane(lane_id) => {
            k = k.u64(13).u64(lane_id.raw()).u64(env.lanes.rev(*lane_id));
        }
    }

    k = hash_style_key(k, style, &mut has_live_shader);

    if let Some(r) = rare.as_deref() {
        let ElRare {
            min_w: _,
            min_h: _,
            max_w: _,
            max_h: _,
            text_size,
            text_align,
            wrap_text,
            max_lines,
            scroll_key: _,
            scroll_axis,
            wrap: _,
            aspect: _,
            weld_k,
            cursor: _,
            centered: _,
            font,
            axes,
            overlay_pos: _,
            pin_to: _,
            min_col: _,
            grid_tracks: _,
            reserve: _,
            reserve_all: _,
            line_gap: _,
            rotation,
            no_scrollbar,
            layout_spring: _,
            anchor: _,
            union_weld,
            concave_radius,
            nudge: _,
            outline,
            capture_buttons: _,
            pass_through_buttons: _,
        } = r;
        k = k
            .u64(1)
            .opt_f32_norm(*text_size)
            .u64(*text_align as u64)
            .bool(*wrap_text)
            .u64(max_lines.map_or(0, |n| n as u64 + 1))
            .u64(*scroll_axis as u64)
            .opt_f32_norm(*weld_k)
            .font(font.as_ref())
            .opt_f32_norm(*rotation)
            .bool(*no_scrollbar)
            .bool(*union_weld)
            .opt_f32_norm(*concave_radius)
            .u64(axes.len() as u64);
        for (tag, v) in axes {
            k = k.u64(u64::from(u32::from_le_bytes(*tag))).f32_norm(*v);
        }
        match outline {
            None => k = k.u64(0),
            Some(Outline::Path(p)) => k = hash_path_key(k.u64(1), p),
            Some(Outline::Sized(f)) => {
                k = k
                    .u64(2)
                    .u64(std::sync::Arc::as_ptr(f) as *const () as usize as u64);
                if !env.cache_sized {
                    always_dirty = true;
                }
            }
        }
    } else {
        k = k.u64(0);
    }

    if *scroll && let Some(id) = id {
        let off = env.scroll_offsets.get(id).copied().unwrap_or(Vec2::ZERO);
        let hov_x = env.hovered_scrollbar == Some((*id, Axis::X));
        let hov_y = env.hovered_scrollbar == Some((*id, Axis::Y));
        let act_x = env.active_scrollbar == Some((*id, Axis::X));
        let act_y = env.active_scrollbar == Some((*id, Axis::Y));
        k = k
            .of(id)
            .f32_norm(off.x)
            .f32_norm(off.y)
            .bool(hov_x)
            .bool(hov_y)
            .bool(act_x)
            .bool(act_y);
    }

    (k.finish(), always_dirty, has_live_shader)
}

/// Exhaustively hashes every hit-test, focus, tooltip, and a11y property of `el`.
fn hash_el_hit_own(el: &El, cache_sized: bool) -> (u64, bool) {
    let mut k = CanvasKey::new(0x4849_5453_u64)
        .bool(el.scroll)
        .bool(el.clip)
        .bool(el.disabled)
        .bool(el.focusable)
        .bool(el.pass_through)
        .bool(el.overlay)
        .u64(u64::from(el_kind_tag(&el.kind)));
    let mut always_dirty = false;
    if let Some(id) = el.id {
        k = k.u64(1).of(&id);
    } else {
        k = k.u64(0);
    }
    if let Some(tip) = el.tip.as_deref() {
        k = k.u64(1).str(tip);
    } else {
        k = k.u64(0);
    }
    if let Some(a11y) = el.a11y.as_deref() {
        k = k.u64(1).str(&a11y.name).str(a11y.role.as_str());
        if let Some(v) = a11y.value.as_deref() {
            k = k.u64(1).str(v);
        } else {
            k = k.u64(0);
        }
    } else {
        k = k.u64(0);
    }
    if let Some(r) = el.rare.as_deref() {
        k = k
            .u64(r.cursor.map_or(0, |c| c as u64 + 1))
            .bool(r.no_scrollbar)
            .u64(r.scroll_axis as u64)
            .u64(r.capture_buttons.map_or(0, |b| u64::from(b.to_bits()) + 1))
            .u64(
                r.pass_through_buttons
                    .map_or(0, |b| u64::from(b.to_bits()) + 1),
            );
        match &r.outline {
            None => k = k.u64(0),
            Some(Outline::Path(p)) => k = hash_path_key(k.u64(1), p),
            Some(Outline::Sized(f)) => {
                k = k
                    .u64(2)
                    .u64(std::sync::Arc::as_ptr(f) as *const () as usize as u64);
                if !cache_sized {
                    always_dirty = true;
                }
            }
        }
    }
    (k.finish(), always_dirty)
}

fn hash_style_key(mut k: CanvasKey, style: &Style, has_live_shader: &mut bool) -> CanvasKey {
    let Style {
        fill,
        radius,
        extra,
    } = style;
    k = match fill {
        None => k.u64(0),
        Some(f) => hash_fill_key(k.u64(1), f),
    };
    k = match radius {
        None => k.u64(0),
        Some(Radius::Px(r)) => k.u64(1).f32_norm(*r),
        Some(Radius::Corners(c)) => k
            .u64(2)
            .f32_norm(c[0])
            .f32_norm(c[1])
            .f32_norm(c[2])
            .f32_norm(c[3]),
        Some(Radius::Pill) => k.u64(3),
    };
    if let Some(ex) = extra.as_deref() {
        let StyleExtra {
            stroke,
            stroke_width,
            border_align,
            border_ramp,
            squircle_n,
            shadows,
            backdrop_blur,
            image_fit,
            image_filter,
            image_tint,
            image_nine_slice,
            shader,
            opacity,
            blend,
            alpha_mask,
            effects,
            backdrop_effects,
        } = ex;
        k = k
            .u64(1)
            .opt_f32_norm(*stroke_width)
            .u64(border_align.map_or(0, |a| a as u64 + 1))
            .opt_f32_norm(*squircle_n)
            .opt_f32_norm(*backdrop_blur)
            .u64(image_fit.map_or(0, |f| f as u64 + 1))
            .u64(image_filter.map_or(0, |f| f as u64 + 1))
            .opt_f32_norm(*opacity)
            .u64(blend.map_or(0, |b| b as u64 + 1));
        k = match stroke {
            None => k.u64(0),
            Some(f) => hash_fill_key(k.u64(1), f),
        };
        k = match border_ramp {
            None => k.u64(0),
            Some(BorderRamp {
                from,
                to,
                align,
                start,
                end,
            }) => {
                let k = hash_fill_key(k.u64(1), &from.0).f32_norm(from.1);
                hash_fill_key(k, &to.0)
                    .f32_norm(to.1)
                    .u64(*align as u64)
                    .f32_norm(*start)
                    .f32_norm(*end)
            }
        };
        k = match shadows {
            None => k.u64(0),
            Some(list) => {
                let mut k = k.u64(1).u64(list.len() as u64);
                for sh in list.as_slice() {
                    k = hash_fill_key(
                        k.f32_norm(sh.offset[0])
                            .f32_norm(sh.offset[1])
                            .f32_norm(sh.blur)
                            .f32_norm(sh.spread)
                            .bool(sh.inset),
                        &sh.color,
                    );
                }
                k
            }
        };
        k = match image_tint {
            None => k.u64(0),
            Some(f) => hash_fill_key(k.u64(1), f),
        };
        k = match image_nine_slice {
            None => k.u64(0),
            Some(ins) => k
                .u64(1)
                .f32_norm(ins[0])
                .f32_norm(ins[1])
                .f32_norm(ins[2])
                .f32_norm(ins[3]),
        };
        k = match shader {
            None => k.u64(0),
            Some(sp) => {
                if sp.shader.reads_time || sp.shader.reads_pointer {
                    *has_live_shader = true;
                }
                let mut k = k.u64(1).u64(sp.shader.id).u64(sp.params.len() as u64);
                for &p in &sp.params {
                    k = k.f32(p);
                }
                k = match &sp.data {
                    None => k.u64(0),
                    Some(d) => k.u64(1).u64(d.content_hash()),
                };
                k = match &sp.image {
                    None => k.u64(0),
                    Some(img) => k.u64(1).u64(img.content_hash()),
                };
                k = match &sp.ramp {
                    None => k.u64(0),
                    Some(stops) => {
                        let mut k = k.u64(1).u64(stops.len() as u64);
                        for st in stops {
                            k = k
                                .f32(st.offset)
                                .f32(st.rgba[0])
                                .f32(st.rgba[1])
                                .f32(st.rgba[2])
                                .f32(st.rgba[3]);
                        }
                        k
                    }
                };
                k
            }
        };
        k = match alpha_mask {
            None => k.u64(0),
            Some(p) => hash_paint_key(k.u64(1), p),
        };
        k = match effects {
            None => k.u64(0),
            Some(ch) => {
                if ch.reads_time() {
                    *has_live_shader = true;
                }
                hash_effects_key(k.u64(1), ch)
            }
        };
        k = match backdrop_effects {
            None => k.u64(0),
            Some(ch) => {
                if ch.reads_time() {
                    *has_live_shader = true;
                }
                hash_effects_key(k.u64(1), ch)
            }
        };
    } else {
        k = k.u64(0);
    }
    k
}

fn hash_fill_key(k: CanvasKey, fill: &Fill) -> CanvasKey {
    match fill {
        Fill::Color(c) => k.u64(1).color(*c),
        Fill::Role(r) => k.u64(2).of(r),
        Fill::Paint(p) => hash_paint_key(k.u64(3), p),
    }
}

fn hash_effects_key(mut k: CanvasKey, chain: &crate::EffectChain) -> CanvasKey {
    k = k.u64(chain.effects.len() as u64);
    for ef in &chain.effects {
        k = match ef {
            crate::Effect::Blur { radius } => k.u64(1).f32_norm(*radius),
            crate::Effect::Bloom {
                threshold,
                radius,
                intensity,
            } => k
                .u64(2)
                .f32_norm(*threshold)
                .f32_norm(*radius)
                .f32_norm(*intensity),
            crate::Effect::Glow {
                color,
                radius,
                intensity,
            } => k
                .u64(3)
                .color(*color)
                .f32_norm(*radius)
                .f32_norm(*intensity),
            crate::Effect::Shadow {
                offset,
                radius,
                color,
            } => k
                .u64(4)
                .f32_norm(offset[0])
                .f32_norm(offset[1])
                .f32_norm(*radius)
                .color(*color),
            crate::Effect::ColorMatrix(m) => {
                let mut k = k.u64(5);
                for &v in m {
                    k = k.f32(v);
                }
                k
            }
            crate::Effect::Custom {
                effect,
                params,
                time,
            } => {
                let mut k = k.u64(6).u64(effect.id).f32(*time).u64(params.len() as u64);
                for &p in params {
                    k = k.f32(p);
                }
                k
            }
        };
    }
    k
}

fn hash_paint_key(k: CanvasKey, p: &Paint) -> CanvasKey {
    match p {
        Paint::Solid(c) => k.u64(1).f32(c[0]).f32(c[1]).f32(c[2]).f32(c[3]),
        Paint::Gradient(g) => {
            let hash_stops = |mut k: CanvasKey, stops: &[morf_geometry::vector::ColorStop]| {
                k = k.u64(stops.len() as u64);
                for s in stops {
                    k = k
                        .f32(s.offset)
                        .f32(s.rgba[0])
                        .f32(s.rgba[1])
                        .f32(s.rgba[2])
                        .f32(s.rgba[3]);
                }
                k
            };
            match g {
                Gradient::Linear { start, end, stops } => hash_stops(
                    k.u64(2).f32(start.x).f32(start.y).f32(end.x).f32(end.y),
                    stops,
                ),
                Gradient::Radial {
                    center,
                    radius,
                    stops,
                } => hash_stops(k.u64(3).f32(center.x).f32(center.y).f32(*radius), stops),
                Gradient::Conic {
                    center,
                    start_angle,
                    stops,
                } => hash_stops(
                    k.u64(4).f32(center.x).f32(center.y).f32(*start_angle),
                    stops,
                ),
                Gradient::LinearEx {
                    start,
                    end,
                    stops,
                    spread,
                } => hash_stops(
                    k.u64(5)
                        .f32(start.x)
                        .f32(start.y)
                        .f32(end.x)
                        .f32(end.y)
                        .u64(*spread as u64),
                    stops,
                ),
                Gradient::FocalRadial {
                    center,
                    radius,
                    focal,
                    focal_radius,
                    stops,
                    spread,
                } => hash_stops(
                    k.u64(6)
                        .f32(center.x)
                        .f32(center.y)
                        .f32(*radius)
                        .f32(focal.x)
                        .f32(focal.y)
                        .f32(*focal_radius)
                        .u64(*spread as u64),
                    stops,
                ),
                Gradient::ConicEx {
                    center,
                    start_angle,
                    sweep_angle,
                    stops,
                    spread,
                } => hash_stops(
                    k.u64(7)
                        .f32(center.x)
                        .f32(center.y)
                        .f32(*start_angle)
                        .f32(*sweep_angle)
                        .u64(*spread as u64),
                    stops,
                ),
                Gradient::BoxLinear { angle_deg, stops } => {
                    hash_stops(k.u64(8).f32(*angle_deg), stops)
                }
                Gradient::BoxRadial {
                    center,
                    radius,
                    stops,
                } => hash_stops(k.u64(9).f32(center.x).f32(center.y).f32(*radius), stops),
            }
        }
    }
}

fn hash_path_key(mut k: CanvasKey, path: &Path) -> CanvasKey {
    k = k.u64(path.cmds.len() as u64);
    for cmd in &path.cmds {
        k = match cmd {
            PathCmd::MoveTo(p) => k.u64(1).f32(p.x).f32(p.y),
            PathCmd::LineTo(p) => k.u64(2).f32(p.x).f32(p.y),
            PathCmd::QuadTo(c, p) => k.u64(3).f32(c.x).f32(c.y).f32(p.x).f32(p.y),
            PathCmd::CubicTo(c1, c2, p) => k
                .u64(4)
                .f32(c1.x)
                .f32(c1.y)
                .f32(c2.x)
                .f32(c2.y)
                .f32(p.x)
                .f32(p.y),
            PathCmd::Close => k.u64(5),
        };
    }
    k
}

fn hash_draws_key(mut k: CanvasKey, draws: &[Draw]) -> CanvasKey {
    k = k.u64(draws.len() as u64);
    for d in draws {
        k = match d {
            Draw::Fill { path, paint, rule } => {
                let k = hash_path_key(k.u64(1).u64(*rule as u64), path);
                hash_paint_key(k, paint)
            }
            Draw::Stroke { path, paint, style } => {
                let mut k = hash_path_key(k.u64(2), path);
                k = hash_paint_key(k, paint)
                    .f32(style.width)
                    .u64(style.cap as u64)
                    .u64(style.join as u64)
                    .f32(style.miter_limit)
                    .f32(style.dash_offset)
                    .u64(style.dash.len() as u64);
                for &v in &style.dash {
                    k = k.f32(v);
                }
                k
            }
            Draw::Polyline { points, cap, paint } => {
                let mut k =
                    hash_paint_key(k.u64(3).u64(*cap as u64), paint).u64(points.len() as u64);
                for &(pt, w) in points {
                    k = k.f32(pt.x).f32(pt.y).f32(w);
                }
                k
            }
            Draw::Clip { rect, ops } => hash_draws_key(
                k.u64(4).f32(rect.x).f32(rect.y).f32(rect.w).f32(rect.h),
                ops,
            ),
            Draw::ClipRounded {
                rect,
                radii,
                squircle_n,
                ops,
            } => hash_draws_key(
                k.u64(5)
                    .f32(rect.x)
                    .f32(rect.y)
                    .f32(rect.w)
                    .f32(rect.h)
                    .f32(radii[0])
                    .f32(radii[1])
                    .f32(radii[2])
                    .f32(radii[3])
                    .f32(*squircle_n),
                ops,
            ),
            Draw::ClipPath { path, rule, ops } => {
                let k = hash_path_key(k.u64(6).u64(*rule as u64), path);
                hash_draws_key(k, ops)
            }
            Draw::Columns {
                rect,
                spans,
                peak,
                rms,
            } => {
                let mut k = k
                    .u64(7)
                    .f32(rect.x)
                    .f32(rect.y)
                    .f32(rect.w)
                    .f32(rect.h)
                    .f32(peak[0])
                    .f32(peak[1])
                    .f32(peak[2])
                    .f32(peak[3])
                    .f32(rms[0])
                    .f32(rms[1])
                    .f32(rms[2])
                    .f32(rms[3])
                    .u64(spans.len() as u64);
                for sp in spans {
                    k = k.f32(sp[0]).f32(sp[1]).f32(sp[2]).f32(sp[3]);
                }
                k
            }
            Draw::Wedge {
                center,
                radius,
                start_angle,
                sweep,
                paint,
            } => hash_paint_key(
                k.u64(8)
                    .f32(center.x)
                    .f32(center.y)
                    .f32(*radius)
                    .f32(*start_angle)
                    .f32(*sweep),
                paint,
            ),
            Draw::GraphFill {
                rect,
                values,
                baseline,
                fill_pos,
                fill_neg,
            } => {
                let mut k = k
                    .u64(9)
                    .f32(rect.x)
                    .f32(rect.y)
                    .f32(rect.w)
                    .f32(rect.h)
                    .f32(*baseline)
                    .f32(fill_pos[0])
                    .f32(fill_pos[1])
                    .f32(fill_pos[2])
                    .f32(fill_pos[3])
                    .f32(fill_neg[0])
                    .f32(fill_neg[1])
                    .f32(fill_neg[2])
                    .f32(fill_neg[3])
                    .u64(values.len() as u64);
                for &v in values {
                    k = k.f32(v);
                }
                k
            }
            Draw::Image { rect, image, style } => {
                let ramp = image.ramp();
                let mut k = k
                    .u64(10)
                    .f32(rect.x)
                    .f32(rect.y)
                    .f32(rect.w)
                    .f32(rect.h)
                    .u64(image.content_hash())
                    .u64(ramp.len() as u64);
                for st in ramp {
                    k = k
                        .f32(st.offset)
                        .f32(st.rgba[0])
                        .f32(st.rgba[1])
                        .f32(st.rgba[2])
                        .f32(st.rgba[3]);
                }
                k = k
                    .u64(style.filter as u64)
                    .u64(style.fit as u64)
                    .f32(style.tint[0])
                    .f32(style.tint[1])
                    .f32(style.tint[2])
                    .f32(style.tint[3])
                    .f32(style.radii[0])
                    .f32(style.radii[1])
                    .f32(style.radii[2])
                    .f32(style.radii[3])
                    .f32(style.texel_scale);
                k = match style.nine_slice {
                    None => k.u64(0),
                    Some(ins) => k.u64(1).f32(ins[0]).f32(ins[1]).f32(ins[2]).f32(ins[3]),
                };
                match style.tone_map {
                    None => k.u64(0),
                    Some(tm) => k
                        .u64(1)
                        .f32(tm.cutoff)
                        .f32(tm.base)
                        .f32(tm.inv_span)
                        .f32(tm.gamma),
                }
            }
            Draw::Text(t) => {
                let mut k = k
                    .u64(11)
                    .str(&t.text)
                    .f32(t.rect.x)
                    .f32(t.rect.y)
                    .f32(t.rect.w)
                    .f32(t.rect.h)
                    .f32(t.size_px)
                    .f32(t.color[0])
                    .f32(t.color[1])
                    .f32(t.color[2])
                    .f32(t.color[3])
                    .u64(u64::from(t.weight))
                    .u64(t.align as u64);
                for (tag, v) in &t.axes {
                    k = k.u64(u64::from(u32::from_le_bytes(*tag))).f32(*v);
                }
                if let Some(c) = t.clip {
                    k = k.u64(1).f32(c.x).f32(c.y).f32(c.w).f32(c.h);
                }
                k
            }
            Draw::Hit { path, tag } => hash_path_key(k.u64(12).str(tag), path),
        };
    }
    k
}
