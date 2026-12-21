#![forbid(unsafe_code)]
//! `Ui` runtime with zero-lag `begin_frame`/`end_frame`, tree-ordered `PaintCmd`
//! emission, deferred overlay pass, scroll, focus cycling, and full interactive widgets.

use std::any::{Any, TypeId};
use std::sync::Arc;
use std::time::Duration;

use morf_core::{Rect, Size};
use morf_geometry::vector::{Draw, Paint};
use morf_theme::{AccentScope, Color, ColorTokens, Look, Plane, PlaneContext, PlaneRole, Theme};

use crate::dsl::{
    CanvasContent, CanvasKey, Cursor, El, ElKind, FastMap, Fill, Font, Id, IntoEl, Len, Radius,
    Role, SpacingToken, TextAlign, block, body, col, f32_bits, measure_text_with_face, stack,
};
use crate::layout_el::{
    LayoutCache, LayoutNode, hash_layout_subtree, layout_root, memo_meta, text_size_for,
};
use crate::renderer::{
    GroupSpan, PaintCmd, ResolvedScene, hash_group_span, intersect_core, to_core,
};
use crate::ux::{DEFAULT_TOOLTIP_DELAY_SECS, TooltipController};

pub use morf_interact::{
    Ancestry, Axis, Button, Buttons, DRAG_THRESHOLD, Edit, FINE_DRAG, FileDrag, Gesture, Ime,
    Input, InputState, Key, KeyPress, Mods, OutboundDragEvent, OutboundDragOutcome, PointerInput,
    Vec2,
};

/// Converts an OS-layer outbound file-drag event into the platform-independent [`OutboundDragEvent`].
#[must_use]
pub fn map_os_outbound_drag(ev: morf_os::dnd::OutboundDragEvent) -> OutboundDragEvent {
    use morf_os::dnd::{OutboundDragEvent as OsE, OutboundDragOutcome as OsO};
    match ev {
        OsE::Started => OutboundDragEvent::Started,
        OsE::Finished(o) => OutboundDragEvent::Finished(match o {
            OsO::Copied => OutboundDragOutcome::Copied,
            OsO::Cancelled => OutboundDragOutcome::Cancelled,
            OsO::Rejected => OutboundDragOutcome::Rejected,
            OsO::Indeterminate => OutboundDragOutcome::Indeterminate,
            OsO::Failed(s) => OutboundDragOutcome::Failed(s),
        }),
    }
}
/// Default maximum interval (seconds) between two primary presses to register a double-click.
///
/// Matches standard desktop OS defaults (500 ms on Windows/macOS/web, covering GTK's 400 ms).
pub const DEFAULT_DOUBLE_CLICK_MAX_SECS: f64 = 0.50;
/// Default maximum pointer travel (logical px) between two primary presses to register a double-click.
pub const DEFAULT_DOUBLE_CLICK_MAX_PX: f32 = 8.0;
const BLINK_INTERVAL_S: f64 = 0.53;
const SURFACE_FOCUSABLE: u8 = 1;
const SURFACE_DISABLED: u8 = 2;
const SCROLLBAR_VISUAL_THICKNESS: f32 = 4.0;
const SCROLLBAR_HOVER_THICKNESS: f32 = 6.0;
const SCROLLBAR_EDGE_MARGIN: f32 = 2.0;
const SCROLLBAR_HIT_GUTTER: f32 = 10.0;
const SCROLLBAR_MIN_THUMB: f32 = 16.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MotionPolicy {
    #[default]
    Full,
    Reduced,
    Off,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TipPolicy {
    #[default]
    Default,
    Immediate,
    Off,
}

pub trait Clipboard {
    fn get(&self) -> Option<String>;
    fn set(&mut self, text: &str);
}

#[derive(Debug)]
pub struct Frame<'a> {
    pub scene: &'a ResolvedScene,
    pub animating: bool,
    pub repaint_after: Option<Duration>,
    pub tip: Option<(String, Vec2)>,
    pub cursor: Cursor,
    pub edits: &'a [(Id, Edit)],
    pub clipboard: Option<String>,
    pub ime: Option<(Vec2, Size)>,
    pub file_drag: Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct ScrollBounds {
    content_w: f32,
    content_h: f32,
    inner_w: f32,
    inner_h: f32,
    scroll_x: bool,
    scroll_y: bool,
}

impl ScrollBounds {
    #[inline]
    fn max_x(self) -> f32 {
        if self.scroll_x {
            (self.content_w - self.inner_w).max(0.0)
        } else {
            0.0
        }
    }
    #[inline]
    fn max_y(self) -> f32 {
        if self.scroll_y {
            (self.content_h - self.inner_h).max(0.0)
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ScrollbarHit {
    scroll_id: Id,
    axis: Axis,
    track_start: f32,
    track_len: f32,
    thumb_start: f32,
    thumb_len: f32,
    content_len: f32,
    viewport_len: f32,
}

#[derive(Debug, Clone, Copy)]
struct ActiveScrollbar {
    scroll_id: Id,
    axis: Axis,
    drag_start_ptr: f32,
    drag_start_offset: f32,
    track_travel: f32,
    max_scroll: f32,
}

#[derive(Debug, Clone)]
struct HitEntry {
    id: Id,
    rect: Rect,
    path: Option<std::sync::Arc<morf_geometry::vector::Path>>,
    cursor: Cursor,
    tip: Option<std::sync::Arc<str>>,
    disabled: bool,
    in_overlay: bool,
    scrollbar: Option<ScrollbarHit>,
}

impl HitEntry {
    #[inline]
    fn contains(&self, p: Vec2) -> bool {
        if !rect_contains(self.rect, p) {
            return false;
        }
        self.path.as_deref().is_none_or(|path| {
            path.contains_point(
                morf_geometry::Point { x: p.x, y: p.y },
                morf_geometry::vector::FillRule::NonZero,
            )
        })
    }
}
#[derive(Debug, Clone)]
struct LastClick {
    id: Id,
    pos: Vec2,
    time_s: f64,
    count: u8,
}

pub struct Ui {
    theme: Theme,
    viewport: Size,
    viewport_state: crate::ViewportState,
    min_size: Size,
    preferred_size: Size,
    default_font: Option<Font>,
    default_font_primary_hash: Option<u64>,
    fallback_fonts: Vec<std::sync::Arc<morf_font::FontFace>>,
    /// Set by pointer-coordinate readers (`last_pointer`, `local_pos`, `reads_pointer` shaders)
    /// during a frame so intra-target hover skips never freeze coordinate-reactive views.
    pointer_pos_read: std::cell::Cell<bool>,
    clock_s: f64,
    last_dt: f32,
    hovered: Option<Id>,
    active: Option<Id>,
    held_by: [Option<Id>; 2],
    press_at: Option<Vec2>,
    focus_visible: bool,
    ancestry: Ancestry,
    gesture: Gesture,
    press_pos: Option<Vec2>,
    focused: Option<Id>,
    focus_order: Vec<Id>,
    text_input_ids: Vec<(Id, bool)>,
    last_pointer: Option<Vec2>,
    last_buttons: Buttons,
    last_click: Option<LastClick>,
    last_mods: Mods,
    last_keys: Vec<KeyPress>,
    last_keys_up: Vec<Key>,
    held_keys: Vec<Key>,
    last_wheel: Vec2,
    last_ime: Vec<Ime>,
    pending_clipboard: Option<String>,
    frame_clipboard_out: Option<String>,
    paste_text: Option<String>,
    input_clipboard: Option<String>,
    colors: ColorTokens,
    /// The plane and accent the element being emitted sits on.
    plane_ctx: PlaneContext,
    layout_cache: LayoutCache,
    rects: FastMap<Id, Rect>,
    surface_flags: FastMap<Id, u8>,
    disabled_ids: Vec<Id>,
    hit_entries: Vec<HitEntry>,
    overlay_rects: Vec<Rect>,
    scratch_overlay_cmds: Vec<PaintCmd>,
    scratch_overlay_hits: Vec<HitEntry>,
    scroll_offsets: FastMap<Id, Vec2>,
    scroll_bounds: FastMap<Id, ScrollBounds>,
    scroll_keys: FastMap<Id, u64>,
    hovered_scrollbar: Option<(Id, Axis)>,
    active_scrollbar: Option<ActiveScrollbar>,
    scroll_set_this_frame: Vec<Id>,
    scroll_clamped: bool,
    edits: Vec<(Id, Edit)>,
    drag_deltas_px: FastMap<Id, Vec2>,
    clicked_ids: Vec<(Id, Button)>,
    double_clicked_ids: Vec<Id>,
    triple_clicked_ids: Vec<Id>,
    double_click_max_secs: f64,
    double_click_max_px: f32,
    caret_blink_epoch_s: f64,
    dismissed_dialogs: Vec<Id>,
    text_buf: String,
    tooltip_ctrl: TooltipController,
    active_tooltip: Option<(String, Vec2)>,
    motion: MotionPolicy,
    tip_policy: TipPolicy,
    animating_requested: bool,
    accessibility: bool,
    last_scene: ResolvedScene,
    keyed: KeyedCanvases,
    sized: SizedCanvases,
    memos: MemoStore,
    memo_rec: MemoRecStack,
    layout_gen: u64,
    theme_gen: u64,
    scroll_gen: u64,
    scroll_gens: FastMap<Id, u64>,
    last_recover_layout_gen: u64,
    layout_passes: u64,
    retained_layout_ready: Option<RetainedLayoutReady>,
    layout_reads: std::cell::RefCell<LayoutReads>,
    stages: FrameStages,
    local_state: FastMap<(Id, TypeId), Box<dyn Any>>,
    files: Option<FileDrag>,
    last_outbound_drags: Vec<OutboundDragEvent>,
    pending_file_drag: Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)>,
    frame_file_drag_out: Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)>,
    layout_springs: FastMap<Id, LayoutSpringState>,
    viewport_managed: bool,
    grip_drag: Option<crate::grip::GripDragState>,
    pending_host_resize: Option<(u32, u32)>,
    grip_built_this_frame: bool,
    grip_ever_built: bool,
}

#[derive(Debug, Clone, Copy)]
struct LayoutSpringState {
    target: [f32; 2],
    offset: [f32; 2],
    vel: [f32; 2],
}

#[derive(Debug, Clone, Copy)]
struct RetainedLayoutReady {
    root_ptr: usize,
    memo_frame: u64,
    theme_gen: u64,
    scroll_gen: u64,
    viewport_bits: [u32; 2],
    min_sz: Size,
    pref_sz: Size,
}

/// Where the last [`Ui::end_frame`] spent its time, for profiling: walking the tree for scroll keys, laying it
/// out (reused or not), and emitting the scene (keyed draws recovered and replayed, hits and focus order).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FrameStages {
    pub scroll_keys: Duration,
    pub layout: Duration,
    pub emit: Duration,
}

/// Keyed canvases' draws kept across frames at local `(0, 0)` origin ([`crate::dsl::canvas_keyed`]), shared by
/// `Arc<[Draw]>` and shifted to each canvas's `(rect.x, rect.y)` at draw time. Neither a move nor two canvases with
/// the same `(key, w, h)` redraws or clones a draw.
#[derive(Default)]
struct KeyedCanvases {
    map: FastMap<u64, KeyedDraws>,
    /// Where this frame's keyed canvases sit in its commands: command index, whether it is still relative to the
    /// overlay list, and the drawing id ([`crate::KeyedSpan::drawing`]).
    spans: Vec<(usize, bool, u64)>,
    frame: u64,
}
/// `drawing` names `draws` ([`crate::KeyedSpan`]): it changes only when drawn afresh.
struct KeyedDraws {
    draws: Arc<[Draw]>,
    bounds: [f32; 4],
    used: u64,
    drawing: u64,
}
/// A keyed drawing unused for this many frames is dropped.
const KEYED_KEEP_FRAMES: u64 = 600;

fn draws_ink_bounds(draws: &[Draw]) -> [f32; 4] {
    let mut ink = Ink::EMPTY;
    for d in draws {
        if let Some(b) = d.fast_bounds() {
            ink.add(to_core(b));
        }
    }
    ink.b
}

impl KeyedCanvases {
    /// Starts a new frame's span list and periodically evicts drawings unused for [`KEYED_KEEP_FRAMES`].
    fn begin_frame(&mut self) {
        self.spans.clear();
        self.frame += 1;
        if self.frame.is_multiple_of(KEYED_KEEP_FRAMES) {
            let f = self.frame;
            self.map.retain(|_, e| f - e.used < KEYED_KEEP_FRAMES);
        }
    }
    /// Adds `by` to the spans' command indices (all of them, or only the overlay ones, which then become absolute).
    fn shift(&mut self, by: usize, overlay_only: bool) {
        for s in &mut self.spans {
            if !overlay_only || s.1 {
                (s.0, s.1) = (s.0 + by, false);
            }
        }
    }
    /// Writes the spans, as they now sit in the scene's commands, into `out`.
    fn publish(&self, out: &mut Vec<crate::KeyedSpan>) {
        out.clear();
        out.extend(
            self.spans
                .iter()
                .map(|&(start, _, drawing)| crate::KeyedSpan {
                    drawing,
                    start,
                    len: 1,
                }),
        );
    }
    fn emit(
        &mut self,
        key: u64,
        rect: Rect,
        plane_ctx: PlaneContext,
        cb: &crate::dsl::SizedCanvas,
        cmds: &mut Vec<PaintCmd>,
        overlay: bool,
    ) -> [f32; 4] {
        let (cache_key, start, frame) = (
            CanvasKey::new(key)
                .f32(rect.w)
                .f32(rect.h)
                .u64(plane_ctx.key())
                .finish(),
            cmds.len(),
            self.frame,
        );
        let e = self.map.entry(cache_key).or_insert_with(|| {
            let draws: Arc<[Draw]> = Arc::from((cb.0)(Rect {
                x: 0.0,
                y: 0.0,
                w: rect.w,
                h: rect.h,
            }));
            KeyedDraws {
                bounds: draws_ink_bounds(&draws),
                draws,
                used: frame,
                drawing: crate::KeyedSpan::fresh_drawing(),
            }
        });
        e.used = frame;
        cmds.push(PaintCmd::Draws {
            draws: Arc::clone(&e.draws),
            offset: [rect.x, rect.y],
        });
        self.spans.push((start, overlay, e.drawing));
        e.bounds
    }
    #[inline]
    fn push_span(&mut self, start: usize, overlay: bool, drawing: u64) {
        self.spans.push((start, overlay, drawing));
    }
}

/// Retained `canvas_sized` draws cached across pure resizes by `(Arc::as_ptr, rect_bits)` with a `Weak` guard
/// (holding the `ArcInner` address pinned so ABA pointer reuse is impossible). Cleared on every full `View::build`.
#[derive(Default)]
struct SizedCanvases {
    map: FastMap<(usize, [u32; 4], PlaneContext), SizedEntry>,
}
struct SizedEntry {
    weak: std::sync::Weak<dyn Fn(Rect) -> Vec<Draw> + Send + Sync>,
    draws: Arc<[Draw]>,
    bounds: [f32; 4],
    drawing: u64,
}
impl SizedCanvases {
    fn clear(&mut self) {
        self.map.clear();
    }
    fn emit(
        &mut self,
        cb: &crate::dsl::SizedCanvas,
        rect: Rect,
        plane_ctx: PlaneContext,
        cmds: &mut Vec<PaintCmd>,
        keyed: &mut KeyedCanvases,
        overlay: bool,
    ) -> [f32; 4] {
        let (ptr, rb, start) = (
            Arc::as_ptr(&cb.0) as *const () as usize,
            [
                f32_bits(rect.x),
                f32_bits(rect.y),
                f32_bits(rect.w),
                f32_bits(rect.h),
            ],
            cmds.len(),
        );
        let (draws, bounds, drawing) = if let Some(e) = self.map.get(&(ptr, rb, plane_ctx))
            && e.weak.strong_count() > 0
            && std::ptr::eq(
                e.weak.as_ptr() as *const (),
                Arc::as_ptr(&cb.0) as *const (),
            ) {
            (Arc::clone(&e.draws), e.bounds, e.drawing)
        } else {
            let draws: Arc<[Draw]> = Arc::from((cb.0)(rect));
            let (bounds, drawing) = (draws_ink_bounds(&draws), crate::KeyedSpan::fresh_drawing());
            self.map.insert(
                (ptr, rb, plane_ctx),
                SizedEntry {
                    weak: Arc::downgrade(&cb.0),
                    draws: Arc::clone(&draws),
                    bounds,
                    drawing,
                },
            );
            (draws, bounds, drawing)
        };
        cmds.push(PaintCmd::Draws {
            draws,
            offset: [0.0, 0.0],
        });
        keyed.push_span(start, overlay, drawing);
        bounds
    }
}

/// Retained subtrees for [`Ui::memo`] and [`crate::dsl::MemoToken::memo`]: caches the built `El`, its standalone
/// layout key, and its emitted scene span plus hit/focus/rect metadata.
pub(crate) struct MemoStore {
    ui_id: u64,
    entries: FastMap<u64, crate::dsl::MemoSlot>,
    /// Temporarily swapped in from thread-local `MEMO_SHARED` during `finish_layout_and_paint_inner`.
    shared: FastMap<(u64, u64), crate::dsl::MemoSlot>,
    /// Emitted scene/hit caches keyed by `(uid, id)` (`uid == 0` for `Ui::memo`, `uid == ui_id` for `MemoToken::memo`).
    emits: FastMap<(u64, u64), MemoEmit>,
    /// Parent memos that cannot record a single base span (contain overlays or nested memos), so their child memos record/replay directly.
    passthrough: FastMap<(u64, u64), ()>,
    /// Cold cross-`Ui` cloned elements (when a tree built with one `Ui` is cloned and framed on another `Ui`).
    cross_els: FastMap<(u64, u64), El>,
    /// Active memo spans sitting in `last_scene.commands` in strict preorder.
    spans: Vec<MemoSpan>,
    /// Reusable scratch flags for preorder span claiming in [`Self::recover`].
    claimed: Vec<bool>,
    /// Memo `(uid, id) -> LayoutNode index` (or `usize::MAX` if referenced multiple times), populated
    /// only on frames where `layout_gen` bumped so `recover` can validate per-memo layout hashes.
    memo_nodes: FastMap<(u64, u64), usize>,
    frame: u64,
}
impl Default for MemoStore {
    fn default() -> Self {
        static NEXT_UI_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            ui_id: NEXT_UI_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            entries: FastMap::default(),
            shared: FastMap::default(),
            emits: FastMap::default(),
            passthrough: FastMap::default(),
            cross_els: FastMap::default(),
            spans: Vec::new(),
            claimed: Vec::new(),
            memo_nodes: FastMap::default(),
            frame: 1,
        }
    }
}
#[derive(Clone, Copy)]
struct MemoSpan {
    key: (u64, u64),
    start: usize,
    len: usize,
    drawing: u64,
    parent: usize,
    top_level: bool,
}
#[derive(Clone, Copy)]
struct RelMemoSpan {
    key: (u64, u64),
    rel_start: usize,
    len: usize,
    drawing: u64,
    rel_parent: usize,
}
#[derive(Default)]
struct MemoEmit {
    drawing: u64,
    group_hash: u64,
    layout_gen: u64,
    layout_hash: u64,
    theme_gen: u64,
    plane_ctx: PlaneContext,
    scroll_gens: Vec<(Id, u64)>,
    own_rect: [u32; 4],
    parent: Option<Id>,
    parent_disabled: bool,
    clip_rect: Option<[u32; 4]>,
    node_count: usize,
    cmds: Vec<PaintCmd>,
    ready: bool,
    rects: Vec<(Id, Rect)>,
    disabled_ids: Vec<Id>,
    ancestry: Vec<(Id, Id)>,
    focus_order: Vec<Id>,
    text_input_ids: Vec<(Id, bool)>,
    scroll_bounds: Vec<(Id, ScrollBounds)>,
    hits: Vec<HitEntry>,
    ink: Ink,
    child_spans: Vec<RelMemoSpan>,
    nested_revs: Vec<((u64, u64), u64)>,
}
#[derive(Default)]
struct MemoRecFrame {
    has_live_time_shader: bool,
    has_overlay: bool,
    span_idx: usize,
    scroll_ids: Vec<Id>,
    rects: Vec<(Id, Rect)>,
    disabled_ids: Vec<Id>,
    ancestry: Vec<(Id, Id)>,
    scroll_bounds: Vec<(Id, ScrollBounds)>,
    nested_revs: Vec<((u64, u64), u64)>,
}
#[derive(Default)]
struct MemoRecStack {
    frames: Vec<MemoRecFrame>,
    depth: usize,
}
impl MemoRecStack {
    #[inline]
    fn is_active(&self) -> bool {
        self.depth > 0
    }
    #[inline]
    fn current_span(&self) -> usize {
        if self.depth > 0 {
            self.frames[self.depth - 1].span_idx
        } else {
            usize::MAX
        }
    }
    fn push(&mut self, span_idx: usize) {
        if self.depth == self.frames.len() {
            self.frames.push(MemoRecFrame::default());
        }
        let f = &mut self.frames[self.depth];
        (f.has_live_time_shader, f.has_overlay, f.span_idx) = (false, false, span_idx);
        f.scroll_ids.clear();
        f.rects.clear();
        f.disabled_ids.clear();
        f.ancestry.clear();
        f.scroll_bounds.clear();
        f.nested_revs.clear();
        self.depth += 1;
    }
    #[inline]
    fn top_mut(&mut self) -> &mut MemoRecFrame {
        &mut self.frames[self.depth - 1]
    }
    fn pop(&mut self) -> usize {
        self.depth -= 1;
        self.depth
    }
    fn merge_up(&mut self, popped: usize) {
        if popped == 0 {
            return;
        }
        let (lo, hi) = self.frames.split_at_mut(popped);
        let (p, c) = (&mut lo[popped - 1], &hi[0]);
        p.has_live_time_shader |= c.has_live_time_shader;
        p.has_overlay |= c.has_overlay;
        for &sid in &c.scroll_ids {
            if !p.scroll_ids.contains(&sid) {
                p.scroll_ids.push(sid);
            }
        }
        p.rects.extend_from_slice(&c.rects);
        p.disabled_ids.extend_from_slice(&c.disabled_ids);
        p.ancestry.extend_from_slice(&c.ancestry);
        p.scroll_bounds.extend_from_slice(&c.scroll_bounds);
        p.nested_revs.extend_from_slice(&c.nested_revs);
    }
}
#[derive(Default)]
struct LayoutReads {
    any_global: bool,
    rects: Vec<(Id, Option<Rect>)>,
    scratch: Vec<Option<Rect>>,
}

#[inline]
fn rect_bits(r: Option<Rect>) -> Option<[u32; 4]> {
    r.map(|r| [f32_bits(r.x), f32_bits(r.y), f32_bits(r.w), f32_bits(r.h)])
}

impl MemoStore {
    #[inline]
    fn owns(&self, uid: u64) -> bool {
        uid == 0 || uid == self.ui_id
    }
    #[inline]
    fn slot(&self, uid: u64, id: u64) -> Option<&crate::dsl::MemoSlot> {
        if uid == 0 {
            self.entries.get(&id)
        } else {
            self.shared.get(&(uid, id))
        }
    }
    #[inline]
    fn slot_mut(&mut self, uid: u64, id: u64) -> Option<&mut crate::dsl::MemoSlot> {
        if uid == 0 {
            self.entries.get_mut(&id)
        } else {
            self.shared.get_mut(&(uid, id))
        }
    }
    #[inline]
    fn take_slot(&mut self, uid: u64, id: u64) -> Option<crate::dsl::MemoSlot> {
        if uid == 0 {
            self.entries.remove(&id)
        } else {
            self.shared.remove(&(uid, id))
        }
    }
    #[inline]
    fn put_slot(&mut self, uid: u64, id: u64, s: crate::dsl::MemoSlot) {
        if uid == 0 {
            self.entries.insert(id, s);
        } else {
            self.shared.insert((uid, id), s);
        }
    }

    #[inline]
    pub(crate) fn resolve<'a>(&'a self, mut el: &'a El) -> &'a El {
        while let ElKind::Memo(uid, id) = el.kind {
            if !self.owns(uid)
                && let Some(c) = self.cross_els.get(&(uid, id))
            {
                el = c;
                continue;
            }
            let Some(m) = self.slot(uid, id) else { break };
            el = &m.el;
        }
        el
    }
    #[inline]
    pub(crate) fn layout_info(&self, uid: u64, id: u64) -> Option<(u64, bool, &El)> {
        if self.owns(uid) {
            self.slot(uid, id)
                .map(|m| (m.layout_key, m.dynamic_layout, &m.el))
        } else {
            self.cross_els
                .get(&(uid, id))
                .or_else(|| self.shared.get(&(uid, id)).map(|m| &m.el))
                .map(|e| (0, true, e))
        }
    }
    /// Prepares shared memos (computing `memo_meta` on misses), synchronizes chained outer modifiers,
    /// and touches nested memos inside hit passthrough parents so `recover` marks their spans ready.
    fn sync_tree(&mut self, el: &El) {
        self.sync_tree_inner(el, false);
    }
    fn sync_tree_inner(&mut self, el: &El, parent_hit: bool) {
        if let ElKind::Memo(uid, id) = el.kind {
            if self.owns(uid) {
                let (cur, key) = (self.frame, (uid, id));
                let is_pass = self.passthrough.contains_key(&key) || !self.emits.contains_key(&key);
                let (recurse, child_hit, check_dyn) =
                    self.slot_mut(uid, id).map_or((false, false, false), |m| {
                        if parent_hit && m.built_frame < cur {
                            (m.built_frame, m.dirty) = (cur, false);
                        }
                        let changed = sync_slot_outer(m, el);
                        (m.dirty || is_pass, !m.dirty, changed || m.dirty)
                    });
                if recurse && let Some(mut m) = self.take_slot(uid, id) {
                    if matches!(m.el.kind, ElKind::Memo(_, _)) {
                        self.sync_tree_inner(&m.el, child_hit);
                    } else {
                        for c in &m.el.children {
                            self.sync_tree_inner(c, child_hit);
                        }
                    }
                    if check_dyn {
                        m.emit_dyn_layout = subtree_emit_dyn_layout(&m.el, self);
                    }
                    self.put_slot(uid, id, m);
                }
            } else if el.has_overrides()
                && let Some(m) = self.shared.get(&(uid, id))
            {
                let mut cloned = m.el.clone();
                if let Some(base) = &m.outer_base {
                    cloned.copy_header_from(base);
                }
                cloned.apply_overrides(el);
                self.cross_els.insert((uid, id), cloned);
            }
            return;
        }
        for c in &el.children {
            self.sync_tree_inner(c, parent_hit);
        }
    }
    /// Records every memo's laid-out `LayoutNode` index for scoped per-memo layout validation.
    fn index_memo_nodes(&mut self, root: &El, nodes: &[LayoutNode]) {
        fn walk(
            el: &El,
            idx: usize,
            store: &MemoStore,
            nodes: &[LayoutNode],
            out: &mut FastMap<(u64, u64), usize>,
        ) {
            if let ElKind::Memo(uid, id) = el.kind {
                if store.owns(uid) {
                    out.entry((uid, id))
                        .and_modify(|slot| *slot = usize::MAX)
                        .or_insert(idx);
                }
                let inner = store.resolve(el);
                if !std::ptr::eq(inner, el) {
                    walk(inner, idx, store, nodes, out);
                }
                return;
            }
            let Some(n) = nodes.get(idx) else {
                return;
            };
            let first = n.first_child as usize;
            for (i, c) in el.children.iter().enumerate() {
                walk(c, first + i, store, nodes, out);
            }
        }
        let mut map = std::mem::take(&mut self.memo_nodes);
        map.clear();
        walk(root, 0, self, nodes, &mut map);
        self.memo_nodes = map;
    }
    /// Moves last frame's valid memo spans out of `cmds` for zero-copy replay (preorder: outer claims whole slice,
    /// dirty outer lets clean nested child spans claim their sub-slices independently).
    fn recover(
        &mut self,
        cmds: &mut [PaintCmd],
        nodes: &[LayoutNode],
        layout_gen: u64,
        theme_gen: u64,
        scroll_gens: &FastMap<Id, u64>,
    ) {
        let cur = self.frame;
        self.claimed.clear();
        self.claimed.resize(self.spans.len(), false);
        for i in 0..self.spans.len() {
            let s = self.spans[i];
            if s.parent != usize::MAX && self.claimed[s.parent] {
                self.claimed[i] = true;
                continue;
            }
            if s.key == (0, 0) && s.len == 0 {
                continue;
            }
            let Some(src) = cmds.get_mut(s.start..s.start + s.len) else {
                continue;
            };
            let Some(m) = self.slot(s.key.0, s.key.1) else {
                continue;
            };
            let (bf, dirty, dyn_layout) = (m.built_frame, m.dirty, m.emit_dyn_layout);
            let revs_ok = self.emits.get(&s.key).is_some_and(|e| {
                e.nested_revs.iter().all(|&(ck, rev)| {
                    self.slot(ck.0, ck.1)
                        .is_some_and(|cm| cm.rev == rev && !cm.dirty)
                })
            });
            let nidx_opt = self.memo_nodes.get(&s.key).copied();
            let Some(e) = self.emits.get_mut(&s.key) else {
                continue;
            };
            e.cmds.clear();
            let layout_ok = if !dyn_layout || e.layout_gen == layout_gen {
                true
            } else if let Some(nidx) = nidx_opt
                && nidx != usize::MAX
            {
                hash_layout_subtree(nodes, nidx) == e.layout_hash
            } else {
                false
            };
            let scroll_ok = e
                .scroll_gens
                .iter()
                .all(|&(sid, g)| scroll_gens.get(&sid).copied().unwrap_or(0) == g);
            e.ready = bf == cur
                && !dirty
                && revs_ok
                && layout_ok
                && e.theme_gen == theme_gen
                && scroll_ok;
            if e.ready {
                e.cmds.extend(
                    src.iter_mut()
                        .map(|c| std::mem::replace(c, PaintCmd::PopClip)),
                );
                self.claimed[i] = true;
            }
        }
        self.spans.clear();
    }
    fn shift(&mut self, by: usize) {
        for s in &mut self.spans {
            s.start += by;
        }
    }
    fn publish(&self, out: &mut Vec<crate::KeyedSpan>) {
        out.extend(
            self.spans
                .iter()
                .filter(|s| s.top_level && s.len > 0)
                .map(|s| crate::KeyedSpan {
                    drawing: s.drawing,
                    start: s.start,
                    len: s.len,
                }),
        );
    }
    fn touch_all(&mut self) {
        let (cur, uid) = (self.frame, self.ui_id);
        for m in self.entries.values_mut() {
            m.built_frame = cur;
        }
        for (&(u, _), m) in &mut self.shared {
            if u == uid {
                m.built_frame = cur;
            }
        }
    }
    fn end_frame(&mut self) {
        self.frame += 1;
        self.cross_els.clear();
        if self.frame.is_multiple_of(KEYED_KEEP_FRAMES) {
            let (f, uid) = (self.frame, self.ui_id);
            let mut work: Vec<((u64, u64), u64)> = self
                .entries
                .iter()
                .filter_map(|(&id, m)| {
                    (f - m.built_frame < KEYED_KEEP_FRAMES).then_some(((0, id), m.built_frame))
                })
                .chain(self.shared.iter().filter_map(|(&k, m)| {
                    (k.0 == uid && f - m.built_frame < KEYED_KEEP_FRAMES)
                        .then_some((k, m.built_frame))
                }))
                .collect();
            let mut refs = Vec::new();
            while let Some(((u, id), pf)) = work.pop() {
                if let Some(m) = self.slot(u, id) {
                    collect_memo_refs(&m.el, uid, &mut refs);
                }
                for (cu, cid) in refs.drain(..) {
                    if let Some(child) = self.slot_mut(cu, cid)
                        && child.built_frame < pf
                    {
                        child.built_frame = pf;
                        work.push(((cu, cid), pf));
                    }
                }
            }
            let (emits, passthrough) = (&mut self.emits, &mut self.passthrough);
            let mut keep = |key: (u64, u64), m: &mut crate::dsl::MemoSlot| {
                if f - m.built_frame < KEYED_KEEP_FRAMES {
                    return true;
                }
                emits.remove(&key);
                passthrough.remove(&key);
                crate::dsl::recycle_el(std::mem::replace(&mut m.el, El::empty()));
                false
            };
            self.entries.retain(|&id, m| keep((0, id), m));
            self.shared
                .retain(|&(u, id), m| u != uid || keep((u, id), m));
        }
    }
}

fn collect_memo_refs(el: &El, uid: u64, out: &mut Vec<(u64, u64)>) {
    if let ElKind::Memo(u, id) = el.kind
        && (u == 0 || u == uid)
    {
        out.push((u, id));
    }
    for c in &el.children {
        collect_memo_refs(c, uid, out);
    }
}

fn subtree_emit_dyn_layout(el: &El, store: &MemoStore) -> bool {
    if let ElKind::Memo(uid, id) = el.kind {
        return if store.owns(uid) {
            store.slot(uid, id).is_none_or(|m| m.emit_dyn_layout)
        } else {
            true
        };
    }
    if (el.scroll && el.id.is_some())
        || matches!(el.width, Len::Container(_))
        || matches!(el.height, Len::Container(_))
        || el
            .rare
            .as_deref()
            .is_some_and(|r| r.pin_to.is_some() || r.layout_spring.is_some())
    {
        return true;
    }
    el.children
        .iter()
        .any(|c| subtree_emit_dyn_layout(c, store))
}

fn sync_slot_outer(m: &mut crate::dsl::MemoSlot, outer: &El) -> bool {
    let mut changed = !m.meta_valid;
    m.meta_valid = true;
    if outer.has_overrides() {
        let ok = outer.override_key();
        if m.dirty || ok.is_none() || m.outer_key != ok {
            match m.outer_base.as_deref() {
                Some(base) => m.el.copy_header_from(base),
                None => m.outer_base = Some(Box::new(m.el.clone_header())),
            }
            m.el.apply_overrides(outer);
            (m.outer_key, m.dirty, m.rev, changed) = (ok, true, crate::dsl::next_memo_rev(), true);
        }
    } else if let Some(base) = m.outer_base.take() {
        m.el.copy_header_from(&base);
        (m.outer_key, m.dirty, m.rev, changed) = (None, true, crate::dsl::next_memo_rev(), true);
    }
    if changed {
        (m.layout_key, m.dynamic_layout, m.has_scroll_key) = memo_meta(&m.el);
        m.emit_dyn_layout = m.dynamic_layout || subtree_has_spring(&m.el);
    }
    changed
}

fn subtree_has_spring(el: &El) -> bool {
    el.rare
        .as_deref()
        .is_some_and(|r| r.layout_spring.is_some())
        || el.children.iter().any(subtree_has_spring)
}

impl std::fmt::Debug for Ui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ui")
            .field("viewport", &self.viewport)
            .field("hovered", &self.hovered)
            .field("active", &self.active)
            .field("focused", &self.focused)
            .field("node_count", &self.last_scene.node_count)
            .finish()
    }
}
impl Default for Ui {
    fn default() -> Self {
        Self::new(Look::StudioDark)
    }
}
impl Drop for Ui {
    fn drop(&mut self) {
        crate::dsl::memo_shared_clear_ui(self.memos.ui_id);
        crate::dsl::keyed_fns_clear();
        crate::dsl::child_lists_clear();
    }
}

impl Ui {
    pub fn new(look: Look) -> Self {
        let theme = Theme::from_look(look);
        Self {
            theme,
            colors: morf_theme::derive(&look.spec()),
            plane_ctx: PlaneContext::default(),
            layout_cache: LayoutCache::default(),
            viewport: Size::new(960.0, 600.0),
            viewport_state: crate::ViewportState::default(),
            min_size: Size::new(0.0, 0.0),
            preferred_size: Size::new(0.0, 0.0),
            default_font: None,
            default_font_primary_hash: None,
            fallback_fonts: Vec::new(),
            pointer_pos_read: std::cell::Cell::new(false),
            clock_s: 0.0,
            last_dt: 0.0,
            hovered: None,
            active: None,
            held_by: [None, None],
            press_at: None,
            focus_visible: false,
            ancestry: Ancestry::default(),
            gesture: Gesture::default(),
            press_pos: None,
            focused: None,
            focus_order: Vec::new(),
            text_input_ids: Vec::new(),
            last_pointer: None,
            last_buttons: Buttons::default(),
            last_click: None,
            last_mods: Mods::default(),
            last_keys: Vec::new(),
            last_keys_up: Vec::new(),
            held_keys: Vec::new(),
            last_wheel: Vec2::ZERO,
            last_ime: Vec::new(),
            pending_clipboard: None,
            frame_clipboard_out: None,
            paste_text: None,
            input_clipboard: None,
            rects: FastMap::default(),
            surface_flags: FastMap::default(),
            disabled_ids: Vec::new(),
            hit_entries: Vec::new(),
            overlay_rects: Vec::new(),
            scratch_overlay_cmds: Vec::new(),
            scratch_overlay_hits: Vec::new(),
            scroll_offsets: FastMap::default(),
            scroll_bounds: FastMap::default(),
            scroll_keys: FastMap::default(),
            hovered_scrollbar: None,
            active_scrollbar: None,
            scroll_set_this_frame: Vec::new(),
            scroll_clamped: false,
            edits: Vec::new(),
            drag_deltas_px: FastMap::default(),
            clicked_ids: Vec::new(),
            double_clicked_ids: Vec::new(),
            triple_clicked_ids: Vec::new(),
            double_click_max_secs: DEFAULT_DOUBLE_CLICK_MAX_SECS,
            double_click_max_px: DEFAULT_DOUBLE_CLICK_MAX_PX,
            caret_blink_epoch_s: 0.0,
            dismissed_dialogs: Vec::new(),
            text_buf: String::new(),
            tooltip_ctrl: TooltipController::new(),
            active_tooltip: None,
            motion: MotionPolicy::Full,
            tip_policy: TipPolicy::Default,
            animating_requested: false,
            accessibility: false,
            last_scene: ResolvedScene::default(),
            keyed: KeyedCanvases::default(),
            sized: SizedCanvases::default(),
            memos: MemoStore::default(),
            memo_rec: MemoRecStack::default(),
            layout_gen: 0,
            theme_gen: 0,
            scroll_gen: 0,
            scroll_gens: FastMap::default(),
            last_recover_layout_gen: 0,
            layout_passes: 0,
            retained_layout_ready: None,
            layout_reads: std::cell::RefCell::new(LayoutReads::default()),
            stages: FrameStages::default(),
            local_state: FastMap::default(),
            files: None,
            last_outbound_drags: Vec::new(),
            pending_file_drag: None,
            frame_file_drag_out: None,
            layout_springs: FastMap::default(),
            viewport_managed: false,
            grip_drag: None,
            pending_host_resize: None,
            grip_built_this_frame: false,
            grip_ever_built: false,
        }
    }

    #[inline]
    pub fn theme(&self) -> &Theme {
        &self.theme
    }
    /// The colours every [`Role`] resolves to.
    #[inline]
    #[must_use]
    pub const fn color_tokens(&self) -> &ColorTokens {
        &self.colors
    }
    /// Repaints with `colors` (from [`morf_theme::derive`]). Cheap to call every frame: only a change
    /// drops retained drawings.
    pub fn set_color_tokens(&mut self, colors: &ColorTokens) {
        if self.colors != *colors {
            self.colors = *colors;
            self.theme_gen += 1;
        }
    }
    /// Read-only view of the current centralized [`crate::ViewportState`] (DPI, resize policy, zoom, layout canvas).
    #[inline]
    #[must_use]
    pub fn viewport(&self) -> &crate::ViewportState {
        &self.viewport_state
    }
    /// Updates the centralized [`crate::ViewportState`] snapshot exposed via [`Self::viewport`].
    #[inline]
    pub fn set_viewport_state(&mut self, state: crate::ViewportState) {
        self.viewport_state = state;
        self.viewport_managed = true;
    }
    /// Host logical window resize `(width, height)` requested during this frame by [`crate::window_resize_grip`].
    #[inline]
    #[must_use]
    pub const fn pending_host_resize(&self) -> Option<(u32, u32)> {
        self.pending_host_resize
    }
    /// Takes and clears any host logical window resize `(width, height)` requested during this frame.
    #[inline]
    pub fn take_pending_host_resize(&mut self) -> Option<(u32, u32)> {
        self.pending_host_resize.take()
    }
    #[inline]
    pub(crate) fn set_pending_host_resize(&mut self, w: u32, h: u32) {
        self.pending_host_resize = Some((w, h));
    }
    #[inline]
    pub(crate) fn grip_drag_state_mut(&mut self) -> &mut Option<crate::grip::GripDragState> {
        &mut self.grip_drag
    }
    #[inline]
    pub(crate) fn mark_resize_grip_built(&mut self) {
        self.grip_built_this_frame = true;
        self.grip_ever_built = true;
    }
    #[inline]
    pub(crate) const fn resize_grip_built_this_frame(&self) -> bool {
        self.grip_built_this_frame
    }
    #[inline]
    pub(crate) const fn has_resize_grip(&self) -> bool {
        self.grip_ever_built
    }
    #[inline]
    pub(crate) fn visible_layout_viewport(&self) -> Size {
        if self.viewport_managed {
            self.viewport_state.layout_size()
        } else {
            self.viewport
        }
    }
    #[inline]
    pub(crate) fn grip_colors(&self) -> (Color, Color) {
        (
            self.colors.ink,
            self.colors.accent(AccentScope::Primary).fill,
        )
    }
    #[inline]
    pub(crate) fn resize_grip_hover_would_change(&self, pos: Option<Vec2>) -> bool {
        if !self.grip_ever_built {
            return false;
        }
        let prev_grip = self.hovered.is_some_and(crate::grip::is_grip_id);
        let next_grip = pos
            .and_then(|p| {
                let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
                self.hit_entries
                    .iter()
                    .rev()
                    .find(|e| {
                        !e.disabled
                            && e.id.is_named()
                            && (e.in_overlay || !over_overlay)
                            && e.contains(p)
                    })
                    .map(|e| e.id)
            })
            .is_some_and(crate::grip::is_grip_id);
        prev_grip != next_grip
    }
    #[inline]
    pub fn min_size(&self) -> Size {
        self.layout_reads.borrow_mut().any_global = true;
        self.min_size
    }
    #[inline]
    pub fn preferred_size(&self) -> Size {
        self.layout_reads.borrow_mut().any_global = true;
        self.preferred_size
    }
    #[inline]
    pub(crate) fn raw_min_size(&self) -> Size {
        self.min_size
    }
    #[inline]
    pub(crate) fn reset_layout_read(&self) {
        let mut lr = self.layout_reads.borrow_mut();
        lr.any_global = false;
        lr.rects.clear();
    }
    #[inline]
    pub(crate) fn layout_read_global(&self) -> bool {
        self.layout_reads.borrow().any_global
    }
    fn record_rect_read(&self, id: Id, rect: Option<Rect>) {
        let mut lr = self.layout_reads.borrow_mut();
        if !lr.any_global && !lr.rects.iter().any(|&(k, _)| k == id) {
            lr.rects.push((id, rect));
        }
    }
    /// Runs layout for retained `root` at `viewport` and verifies every `ui.rect`/`ui.surface_flags` read during the
    /// last `View::build` still resolves to the exact same `Option<Rect>`. Zero allocs once warm; never ticks `dt`.
    pub(crate) fn retained_layout_reads_unchanged(&mut self, root: &El, viewport: Size) -> bool {
        {
            let lr = self.layout_reads.borrow();
            if lr.any_global {
                return false;
            }
            if lr.rects.is_empty() {
                return true;
            }
        }
        struct SharedGuard<'a>(&'a mut Ui);
        impl Drop for SharedGuard<'_> {
            fn drop(&mut self) {
                crate::dsl::restore_memo_shared(std::mem::take(&mut self.0.memos.shared));
            }
        }
        self.memos.shared = crate::dsl::take_memo_shared();
        let guard = SharedGuard(self);
        let ui = &mut *guard.0;
        ui.memos.touch_all();
        ui.memos.sync_tree(root);
        let mut lc = std::mem::take(&mut ui.layout_cache);
        ui.layout_passes += 1;
        let (min_sz, pref_sz) = layout_root(
            &mut lc,
            root,
            &ui.memos,
            viewport,
            ui.default_font.as_ref(),
            &ui.theme,
            &ui.scroll_offsets,
            &ui.rects,
        );
        if lc.geometry_changed {
            ui.layout_gen += 1;
        }
        let mut lr = ui.layout_reads.borrow_mut();
        let LayoutReads { rects, scratch, .. } = &mut *lr;
        scratch.clear();
        scratch.resize(rects.len(), None);
        collect_watched_rects(root, 0, &ui.memos, &lc.nodes, rects, scratch);
        let same = rects
            .iter()
            .zip(scratch.iter())
            .all(|(&(_, prev), &cur)| rect_bits(prev) == rect_bits(cur));
        drop(lr);
        ui.layout_cache = lc;
        ui.retained_layout_ready = same.then_some(RetainedLayoutReady {
            root_ptr: std::ptr::from_ref(root) as usize,
            memo_frame: ui.memos.frame,
            theme_gen: ui.theme_gen,
            scroll_gen: ui.scroll_gen,
            viewport_bits: [f32_bits(viewport.w), f32_bits(viewport.h)],
            min_sz,
            pref_sz,
        });
        same
    }
    #[inline]
    pub(crate) fn clear_sized_cache(&mut self) {
        self.sized.clear();
        self.retained_layout_ready = None;
    }
    #[inline]
    pub(crate) fn scroll_clamped(&self) -> bool {
        self.scroll_clamped
    }
    #[inline]
    pub(crate) fn scrollbar_hover_would_change(&self, pos: Option<Vec2>) -> bool {
        let next = if let Some(s) = self.active_scrollbar {
            Some((s.scroll_id, s.axis))
        } else {
            pos.and_then(|p| {
                let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
                self.hit_entries
                    .iter()
                    .rev()
                    .find(|e| {
                        !e.disabled
                            && (e.id.is_named() || e.scrollbar.is_some())
                            && (e.in_overlay || !over_overlay)
                            && e.contains(p)
                    })
                    .and_then(|e| e.scrollbar.map(|sb| (sb.scroll_id, sb.axis)))
            })
        };
        next != self.hovered_scrollbar
    }
    #[inline]
    pub(crate) fn hover_target_would_change(&self, pos: Option<Vec2>) -> bool {
        if self.active_tooltip.is_some() || self.tooltip_ctrl.is_pending() {
            return true;
        }
        let top_hit = pos.and_then(|p| {
            let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
            self.hit_entries.iter().rev().find(|e| {
                !e.disabled
                    && (e.id.is_named() || e.scrollbar.is_some())
                    && (e.in_overlay || !over_overlay)
                    && e.contains(p)
            })
        });
        let (now_sb, now_id) = if let Some(s) = self.active_scrollbar {
            (Some((s.scroll_id, s.axis)), None)
        } else if let Some(sb) = top_hit.and_then(|e| e.scrollbar) {
            (Some((sb.scroll_id, sb.axis)), None)
        } else {
            (None, top_hit.map(|e| e.id))
        };
        if now_sb != self.hovered_scrollbar || now_id != self.hovered {
            return true;
        }
        if self.tip_policy != TipPolicy::Off && top_hit.is_some_and(|e| e.tip.is_some()) {
            return true;
        }
        let cursor_at = |pt: Option<Vec2>| -> Cursor {
            if self.active_scrollbar.is_some() {
                return Cursor::Pointer;
            }
            if let Some(id) = self.active {
                return self
                    .hit_entries
                    .iter()
                    .rev()
                    .find(|e| e.id == id)
                    .map_or(Cursor::Default, |e| e.cursor);
            }
            pt.and_then(|p| {
                let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
                self.hit_entries
                    .iter()
                    .rev()
                    .find(|e| !e.disabled && (e.in_overlay || !over_overlay) && e.contains(p))
                    .map(|e| e.cursor)
            })
            .unwrap_or(Cursor::Default)
        };
        cursor_at(pos) != cursor_at(self.last_pointer)
    }
    #[inline]
    pub(crate) fn hover_changed_at_last_pointer(&self) -> bool {
        let Some(p) = self.last_pointer else {
            return false;
        };
        let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
        let top = self.hit_entries.iter().rev().find(|e| {
            !e.disabled
                && (e.id.is_named() || e.scrollbar.is_some())
                && (e.in_overlay || !over_overlay)
                && e.contains(p)
        });
        let now_sb = top.and_then(|e| e.scrollbar.map(|sb| (sb.scroll_id, sb.axis)));
        let now_id = if now_sb.is_some() {
            None
        } else {
            top.map(|e| e.id)
        };
        now_id != self.hovered || now_sb != self.hovered_scrollbar
    }
    #[inline]
    pub(crate) fn has_pointer_pos_consumer(&self) -> bool {
        self.pointer_pos_read.get()
    }
    #[inline]
    pub(crate) fn has_active_interaction(&self) -> bool {
        self.active.is_some() || self.active_scrollbar.is_some() || !self.last_buttons.is_empty()
    }
    #[inline]
    pub(crate) fn has_last_pointer(&self) -> bool {
        self.last_pointer.is_some()
    }
    #[inline]
    pub(crate) fn last_pointer_silent(&self) -> Option<Vec2> {
        self.last_pointer
    }
    #[inline]
    pub(crate) fn set_last_pointer_silent(&mut self, pos: Option<Vec2>) {
        self.last_pointer = pos;
    }
    #[inline]
    pub(crate) fn set_pointer_pos_consumer(&self, read: bool) {
        self.pointer_pos_read.set(read);
    }
    pub fn set_default_font(&mut self, mut font: Font) {
        let incoming_hash = font.face.as_deref().map(morf_font::FontFace::content_hash);
        let unchanged = self.default_font.as_ref().is_some_and(|cur| {
            self.default_font_primary_hash == incoming_hash
                && cur.family == font.family
                && cur.size_px.to_bits() == font.size_px.to_bits()
                && cur.weight == font.weight
        });
        if unchanged {
            return;
        }
        if let Some(primary) = font.face.take() {
            let chained = self
                .fallback_fonts
                .iter()
                .fold((*primary).clone(), |acc, fb| {
                    acc.with_fallback(std::sync::Arc::clone(fb))
                });
            font.face = Some(std::sync::Arc::new(chained));
        }
        self.default_font_primary_hash = incoming_hash;
        self.default_font = Some(font);
        self.theme_gen += 1;
    }
    #[inline]
    pub fn font(&mut self, font: Font) -> &mut Self {
        self.set_default_font(font);
        self
    }
    /// Registers a fallback font used whenever the primary font lacks a glyph (e.g. `♯`, arrows, icons).
    pub fn fallback_font(&mut self, font: Font) -> &mut Self {
        if let Some(fb) = font.face {
            let hash = fb.content_hash();
            if self.fallback_fonts.iter().any(|existing| {
                std::sync::Arc::ptr_eq(existing, &fb) || existing.content_hash() == hash
            }) {
                return self;
            }
            self.fallback_fonts.push(std::sync::Arc::clone(&fb));
            if let Some(def) = &mut self.default_font
                && let Some(p) = &def.face
            {
                def.face = Some(std::sync::Arc::new(p.with_fallback(fb)));
            }
            self.theme_gen += 1;
        }
        self
    }
    #[inline]
    pub fn default_font(&self) -> Option<&Font> {
        self.default_font.as_ref()
    }
    /// Monotonic generation counter bumped whenever the theme, default font, or fallback chain changes.
    #[inline]
    #[must_use]
    pub const fn theme_gen(&self) -> u64 {
        self.theme_gen
    }
    #[inline]
    pub fn request_frame(&mut self) {
        self.animating_requested = true;
    }
    /// An accessibility client is attached (the host says so): controls then build their accessible names and
    /// values every frame. Off, they may skip text only assistive tech reads.
    #[inline]
    pub fn set_accessibility(&mut self, on: bool) {
        self.accessibility = on;
    }
    #[inline]
    #[must_use]
    pub const fn accessibility(&self) -> bool {
        self.accessibility
    }
    #[inline]
    pub fn set_motion_policy(&mut self, policy: MotionPolicy) {
        self.motion = policy;
    }
    #[inline]
    pub fn is_animating(&self) -> bool {
        self.motion != MotionPolicy::Off && self.animating_requested
    }
    #[inline]
    pub fn last_pointer(&self) -> Option<Vec2> {
        self.pointer_pos_read.set(true);
        self.last_pointer
    }
    pub fn rescale_pointer(&mut self, old_scale: f64, new_scale: f64) {
        if !old_scale.is_finite() || !new_scale.is_finite() || old_scale <= 0.0 || new_scale <= 0.0
        {
            return;
        }
        let r = (old_scale / new_scale) as f32;
        if let Some(p) = &mut self.last_pointer {
            *p = Vec2::new(p.x * r, p.y * r);
        }
        if let Some(p) = &mut self.press_pos {
            *p = Vec2::new(p.x * r, p.y * r);
        }
        if let Some(sb) = &mut self.active_scrollbar {
            sb.drag_start_ptr *= r;
            sb.track_travel *= r;
        }
    }
    #[inline]
    pub fn last_buttons(&self) -> Buttons {
        self.last_buttons
    }
    #[inline]
    pub fn focus_is_text(&self) -> bool {
        self.focused_field().is_some()
    }
    /// Whether the focused text field takes numbers only (a11y role `spinbutton`).
    #[inline]
    pub fn focus_is_numeric(&self) -> bool {
        self.focused_field() == Some(true)
    }
    #[inline]
    fn focused_field(&self) -> Option<bool> {
        let f = self.focused?;
        self.text_input_ids
            .iter()
            .find(|(id, _)| *id == f)
            .map(|&(_, numeric)| numeric)
    }
    #[inline]
    pub fn scroll_x(&self, id: impl Into<Id>) -> f32 {
        self.scroll_offsets.get(&id.into()).map_or(0.0, |v| v.x)
    }
    #[inline]
    pub fn scroll_y(&self, id: impl Into<Id>) -> f32 {
        self.scroll_offsets.get(&id.into()).map_or(0.0, |v| v.y)
    }
    /// Returns the 2D `(x, y)` scroll offset for `id`.
    #[inline]
    pub fn scroll_offset(&self, id: impl Into<Id>) -> Vec2 {
        self.scroll_offsets
            .get(&id.into())
            .copied()
            .unwrap_or(Vec2::ZERO)
    }
    #[inline]
    fn bump_scroll_id(&mut self, id: Id) {
        *self.scroll_gens.entry(id).or_insert(0) += 1;
        self.scroll_gen += 1;
    }
    /// Total number of `layout_root` passes executed by this `Ui` (for verifying single-layout reuse).
    #[inline]
    #[must_use]
    pub const fn layout_passes(&self) -> u64 {
        self.layout_passes
    }
    /// Monotonic generation counter incremented only when scroll offsets or scrollbar interaction state changes.
    #[inline]
    #[must_use]
    pub const fn scroll_gen(&self) -> u64 {
        self.scroll_gen
    }
    /// Programmatically sets horizontal scroll offset for `id` (clamped to `>= 0.0` now, and to real bounds after layout).
    pub fn set_scroll_x(&mut self, id: impl Into<Id>, x: f32) {
        let key = id.into();
        let nx = if x.is_finite() { x.max(0.0) } else { 0.0 };
        self.scroll_set_this_frame.push(key);
        let off = self.scroll_offsets.entry(key).or_insert(Vec2::ZERO);
        if (off.x - nx).abs() > 1e-4 {
            off.x = nx;
            self.bump_scroll_id(key);
        } else {
            off.x = nx;
        }
    }
    /// Programmatically sets vertical scroll offset for `id` (clamped to `>= 0.0` now, and to real bounds after layout).
    pub fn set_scroll_y(&mut self, id: impl Into<Id>, y: f32) {
        let key = id.into();
        let ny = if y.is_finite() { y.max(0.0) } else { 0.0 };
        self.scroll_set_this_frame.push(key);
        let off = self.scroll_offsets.entry(key).or_insert(Vec2::ZERO);
        if (off.y - ny).abs() > 1e-4 {
            off.y = ny;
            self.bump_scroll_id(key);
        } else {
            off.y = ny;
        }
    }
    /// Programmatically sets both horizontal and vertical scroll offsets for `id` (clamped to real bounds after layout).
    pub fn set_scroll_offset(&mut self, id: impl Into<Id>, offset: Vec2) {
        let key = id.into();
        let nx = if offset.x.is_finite() {
            offset.x.max(0.0)
        } else {
            0.0
        };
        let ny = if offset.y.is_finite() {
            offset.y.max(0.0)
        } else {
            0.0
        };
        self.scroll_set_this_frame.push(key);
        let off = self.scroll_offsets.entry(key).or_insert(Vec2::ZERO);
        if (off.x - nx).abs() > 1e-4 || (off.y - ny).abs() > 1e-4 {
            *off = Vec2::new(nx, ny);
            self.bump_scroll_id(key);
        } else {
            *off = Vec2::new(nx, ny);
        }
    }
    /// Resets both horizontal and vertical scroll offsets for `id` back to `0.0`.
    pub fn reset_scroll(&mut self, id: impl Into<Id>) {
        let key = id.into();
        self.scroll_set_this_frame.push(key);
        let prev = self
            .scroll_offsets
            .insert(key, Vec2::ZERO)
            .unwrap_or(Vec2::ZERO);
        if prev.x.abs() > 1e-4 || prev.y.abs() > 1e-4 {
            self.bump_scroll_id(key);
        }
    }
    #[inline]
    pub fn rect(&self, id: impl Into<Id>) -> Option<Rect> {
        let id = id.into();
        let r = self.rects.get(&id).copied();
        self.record_rect_read(id, r);
        r
    }
    /// O(1) lookup for a named surface's `(rect, focusable, disabled)` from the last frame.
    #[inline]
    pub fn surface_flags(&self, id: impl Into<Id>) -> Option<(Rect, bool, bool)> {
        let id = id.into();
        let rect = self.rects.get(&id).copied();
        self.record_rect_read(id, rect);
        let rect = rect?;
        let flags = self.surface_flags.get(&id).copied().unwrap_or(0);
        Some((
            rect,
            (flags & SURFACE_FOCUSABLE) != 0,
            (flags & SURFACE_DISABLED) != 0,
        ))
    }
    /// All laid-out named rects from the last frame: `(id, rect, focusable, disabled)`.
    pub fn surfaces(&self) -> impl Iterator<Item = (Id, Rect, bool, bool)> + '_ {
        self.layout_reads.borrow_mut().any_global = true;
        self.rects.iter().map(|(&id, &rect)| {
            let flags = self.surface_flags.get(&id).copied().unwrap_or(0);
            (
                id,
                rect,
                (flags & SURFACE_FOCUSABLE) != 0,
                (flags & SURFACE_DISABLED) != 0,
            )
        })
    }
    #[inline]
    pub fn local_pos(&self, id: impl Into<Id>) -> Option<Vec2> {
        self.pointer_pos_read.set(true);
        let p = self.last_pointer?;
        let r = self.rect(id)?;
        Some(Vec2::new(p.x - r.x, p.y - r.y))
    }
    #[inline]
    pub fn drag_delta_px(&self, id: impl Into<Id>) -> Vec2 {
        self.drag_deltas_px
            .get(&id.into())
            .copied()
            .unwrap_or(Vec2::ZERO)
    }
    /// Whether this frame's primary press on `id` was the second of a double click.
    #[inline]
    pub fn double_click(&self, id: impl Into<Id>) -> bool {
        self.double_clicked_ids.contains(&id.into())
    }
    #[inline]
    pub fn triple_clicked(&self, id: impl Into<Id>) -> bool {
        self.triple_clicked_ids.contains(&id.into())
    }
    /// Maximum interval (seconds) between consecutive primary presses to register a
    /// [`Ui::double_click`] or [`Ui::triple_clicked`].
    #[inline]
    #[must_use]
    pub const fn double_click_max_secs(&self) -> f64 {
        self.double_click_max_secs
    }
    /// Maximum pointer travel (logical px) between consecutive primary presses to register a
    /// [`Ui::double_click`] or [`Ui::triple_clicked`].
    #[inline]
    #[must_use]
    pub const fn double_click_max_px(&self) -> f32 {
        self.double_click_max_px
    }
    /// Configures the timing window (seconds) and spatial tolerance (logical px) shared by
    /// [`Ui::double_click`] and [`Ui::triple_clicked`] detection.
    ///
    /// Negative values clamp to `0.0`; non-finite inputs (`NaN`, `±INFINITY`) fall back to the
    /// defaults ([`DEFAULT_DOUBLE_CLICK_MAX_SECS`] / [`DEFAULT_DOUBLE_CLICK_MAX_PX`]).
    #[inline]
    pub fn set_double_click_thresholds(&mut self, max_secs: f64, max_px: f32) {
        self.double_click_max_secs = if max_secs.is_finite() {
            max_secs.max(0.0)
        } else {
            DEFAULT_DOUBLE_CLICK_MAX_SECS
        };
        self.double_click_max_px = if max_px.is_finite() {
            max_px.max(0.0)
        } else {
            DEFAULT_DOUBLE_CLICK_MAX_PX
        };
    }
    /// Seconds of frame time the UI has advanced: the sum of the `dt` of the frames that ran.
    #[inline]
    #[must_use]
    pub const fn clock_s(&self) -> f64 {
        self.clock_s
    }
    #[inline]
    pub(crate) fn clip_scene_to(&mut self, rect: Rect) {
        self.last_scene.commands.insert(0, PaintCmd::PushClip(rect));
        self.last_scene.commands.push(PaintCmd::PopClip);
        self.keyed.shift(1, false);
        self.memos.shift(1);
        self.keyed.publish(&mut self.last_scene.keyed);
        self.memos.publish(&mut self.last_scene.keyed);
        for g in &mut self.last_scene.groups {
            g.start += 1;
        }
    }

    /// Reuses `build`'s subtree, layout key and emitted commands/hits across frames while `key` is unchanged.
    ///
    /// `id` names the memo slot (distinct slots in one frame use distinct `id`s; a duplicate `id` in the same frame
    /// falls back to building unmemoized); `key` must cover everything `build` reads (values, state, theme colours,
    /// hover/focus). Place sizing and styling modifiers inside `build` rather than chaining them on the returned `El`.
    /// Returns a lightweight `Copy` [`crate::dsl::MemoToken`] bound to this `Ui`'s current frame, so pure builders
    /// (such as `morf-kits` controls whose `into_el` does not take `&mut Ui`) can memoize subtrees automatically.
    #[inline]
    #[must_use]
    pub fn memo_token(&self) -> crate::dsl::MemoToken {
        crate::dsl::MemoToken::new(self.memos.ui_id, self.memos.frame)
    }

    pub fn memo(&mut self, id: u64, key: u64, build: impl FnOnce(&mut Self) -> El) -> El {
        let cur = self.memos.frame;
        if let Some(m) = self.memos.entries.get_mut(&id) {
            if m.built_frame == cur {
                return build(self);
            }
            if m.key == key {
                (m.built_frame, m.dirty) = (cur, false);
                return El::new(ElKind::Memo(0, id));
            }
            m.built_frame = cur;
            crate::dsl::recycle_el(std::mem::replace(&mut m.el, El::empty()));
        }
        let el = build(self);
        let (lk, dl, sk) = memo_meta(&el);
        let mut slot = crate::dsl::MemoSlot::new(key, cur, true, el);
        (
            slot.layout_key,
            slot.dynamic_layout,
            slot.emit_dyn_layout,
            slot.has_scroll_key,
        ) = (lk, dl, dl, sk);
        self.memos.entries.insert(id, slot);
        El::new(ElKind::Memo(0, id))
    }
    pub fn next_blink_deadline(&self) -> Option<f64> {
        if !self.focus_is_text() || self.motion == MotionPolicy::Off {
            return None;
        }
        let phase =
            ((self.clock_s - self.caret_blink_epoch_s).max(0.0) / BLINK_INTERVAL_S).floor() as u64;
        Some(self.caret_blink_epoch_s + ((phase + 1) as f64) * BLINK_INTERVAL_S)
    }
    /// Next UI clock deadline at which a pending hover tooltip becomes visible, if any.
    #[inline]
    pub fn next_tooltip_deadline(&self) -> Option<f64> {
        if self.tip_policy == TipPolicy::Off {
            return None;
        }
        self.tooltip_ctrl
            .remaining_delay_s()
            .map(|rem| self.clock_s + f64::from(rem))
    }
    /// Whether a text caret shows this frame: it blinks from the last edit unless motion is off.
    #[inline]
    pub fn caret_visible(&self) -> bool {
        self.motion == MotionPolicy::Off
            || (((self.clock_s - self.caret_blink_epoch_s).max(0.0) / BLINK_INTERVAL_S).floor()
                as u64)
                .is_multiple_of(2)
    }
    #[inline]
    pub fn dialog_dismissed(&self, id: impl Into<Id>) -> bool {
        self.dismissed_dialogs.contains(&id.into())
    }

    #[inline]
    pub fn wheel_over(&self, id: impl Into<Id>) -> Vec2 {
        let id = id.into();
        let Some(p) = self.last_pointer else {
            return Vec2::ZERO;
        };
        let Some(hit) = self.hit_entries.iter().rev().find(|e| e.id == id) else {
            return Vec2::ZERO;
        };
        if !hit.contains(p) {
            return Vec2::ZERO;
        }
        if !hit.in_overlay && self.overlay_rects.iter().any(|&or| rect_contains(or, p)) {
            return Vec2::ZERO;
        }
        self.last_wheel
    }

    /// Whether the pointer is hovering `id`, any descendant nested under `id`, or a scrollbar
    /// owned by `id` (or a descendant), respecting z-order, clipping, and overlays.
    #[inline]
    #[must_use]
    pub fn hovered_within(&self, id: impl Into<Id>) -> bool {
        let id = id.into();
        self.ancestry.within(self.hovered, id)
            || self
                .hovered_scrollbar
                .is_some_and(|(sid, _)| self.ancestry.within(Some(sid), id))
    }

    /// Raw scroll wheel delta for this frame when the pointer hovers `id` or any descendant
    /// nested under `id` (including scrollbars in the subtree), respecting z-order and overlays.
    ///
    /// Matching [`Ui::wheel_over`], this returns the frame's raw `self.last_wheel` even if a
    /// built-in `.scroll()` container in the hit chain also consumed wheel delta this frame.
    #[inline]
    #[must_use]
    pub fn wheel_in(&self, id: impl Into<Id>) -> Vec2 {
        if self.hovered_within(id) {
            self.last_wheel
        } else {
            Vec2::ZERO
        }
    }

    #[inline]
    pub fn clicked(&self, id: impl Into<Id>) -> bool {
        self.clicked_with(id, Button::Primary)
    }
    /// Clicked (pressed and released over `id` without dragging) by one particular button.
    #[inline]
    pub fn clicked_with(&self, id: impl Into<Id>, button: Button) -> bool {
        let id = id.into();
        self.clicked_ids.contains(&(id, button))
    }
    /// A button went down this frame outside every one of `ids` and not on anything nested under them: what closes a popup.
    /// An id missing from the last paint is skipped, so the press that opened a popup does not close it; with none present, `false`.
    pub fn clicked_outside(&self, ids: &[&str]) -> bool {
        let Some(p) = self.press_at else {
            return false;
        };
        let present = ids.iter().filter_map(|&id| self.rect(id));
        let (mut any, mut inside) = (false, false);
        for r in present {
            any = true;
            inside |= rect_contains(r, p);
        }
        any && !inside && !ids.iter().any(|&g| self.ancestry.within(self.hovered, g))
    }
    /// [`Ui::clicked_outside`], or Escape this frame whatever holds the focus: everything that closes a popup.
    #[inline]
    pub fn dismissed(&self, ids: &[&str]) -> bool {
        self.clicked_outside(ids) || self.last_keys.iter().any(|k| k.key == Key::Escape)
    }
    /// Attach `payload` to the press `id` holds; the drop target gets it. A later call replaces it. A ghost is the caller's: an overlay at the pointer.
    #[inline]
    pub fn start_drag(&mut self, id: impl Into<Id>, payload: impl Any + Send) {
        self.gesture.carry(id, Box::new(payload));
    }
    /// The payload in flight while the press is held, if it is a `T`: for targets that light up only for what they accept.
    #[inline]
    pub fn dragging<T: Any>(&self) -> Option<&T> {
        self.gesture.carried()
    }
    /// Take the payload released this frame over `id` or anything nested under it. Exactly once; ask inner targets first.
    #[inline]
    pub fn dropped_on<T: Any>(&mut self, id: impl Into<Id>) -> Option<T> {
        let id = id.into();
        let a = &self.ancestry;
        self.gesture.take_drop(|t| a.within(Some(t), id))
    }
    /// The OS file drag anywhere over the window: hovering, or `dropped` on the frame the files are let go.
    #[inline]
    pub fn files(&self) -> Option<&FileDrag> {
        self.files.as_ref()
    }
    /// The OS file drag over `id` or anything nested under it: hovering, or `dropped` on the frame the files are let go.
    #[inline]
    pub fn files_over(&self, id: impl Into<Id>) -> Option<&FileDrag> {
        self.files
            .as_ref()
            .filter(|_| self.ancestry.within(self.hovered, id))
    }
    /// Take the OS file paths dropped this frame over `id` or anything nested under it. Exactly once; ask inner targets first.
    pub fn dropped_files(&mut self, id: impl Into<Id>) -> Option<Vec<std::path::PathBuf>> {
        if self.files.as_ref().is_some_and(|f| f.dropped) && self.ancestry.within(self.hovered, id)
        {
            self.files.take().map(|f| f.paths)
        } else {
            None
        }
    }
    /// Whether `id` holds the pointer and has moved it past [`DRAG_THRESHOLD`].
    #[inline]
    pub fn dragged(&self, id: impl Into<Id>) -> bool {
        self.gesture.dragged(id)
    }
    /// Travel since `id`'s press, `fine` applied only to the stretches moved under Shift; readable on the release frame.
    #[inline]
    pub fn drag_travel(&self, id: impl Into<Id>, fine: f32) -> Vec2 {
        self.gesture.travel_of(id, fine)
    }
    /// The axis `id`'s drag has travelled furthest along; `None` until it moves past the threshold.
    #[inline]
    pub fn drag_axis(&self, id: impl Into<Id>) -> Option<Axis> {
        self.gesture.axis(id)
    }
    /// Whether the pointer is over group `id` or anything nested under it (from the last paint).
    #[inline]
    pub fn group_hovered(&self, id: impl Into<Id>) -> bool {
        self.ancestry.within(self.hovered, id)
    }
    /// Whether group `id` or a descendant owns the primary press.
    #[inline]
    pub fn group_held(&self, id: impl Into<Id>) -> bool {
        self.ancestry.within(self.active, id)
    }
    /// Whether group `id` contains the focused element.
    #[inline]
    pub fn group_focused(&self, id: impl Into<Id>) -> bool {
        self.ancestry.within(self.focused, id)
    }
    /// [`Ui::group_focused`] under keyboard or programmatic focus: whether to light the group's ring.
    #[inline]
    pub fn group_focus_visible(&self, id: impl Into<Id>) -> bool {
        self.focus_visible && self.group_focused(id)
    }
    /// The modifiers held with this frame's pointer input: Shift fine-drag, Alt-click reset, Ctrl/Alt wheel axis.
    #[inline]
    pub fn mods(&self) -> Mods {
        self.last_mods
    }
    #[inline]
    pub fn hovered(&self, id: impl Into<Id>) -> bool {
        self.hovered == Some(id.into())
    }
    /// The currently hovered surface id, if any (O(1)).
    #[inline]
    pub fn hovered_id(&self) -> Option<Id> {
        self.hovered
    }
    #[inline]
    pub fn active(&self, id: impl Into<Id>) -> bool {
        self.active == Some(id.into())
    }
    #[inline]
    pub fn focused(&self, id: impl Into<Id>) -> bool {
        self.focused == Some(id.into())
    }
    /// Focus `id` from code; like Tab, this shows its focus ring.
    #[inline]
    pub fn focus(&mut self, id: impl Into<Id>) {
        (self.focused, self.focus_visible) = (Some(id.into()), true);
    }
    #[inline]
    pub fn blur(&mut self) {
        (self.focused, self.focus_visible) = (None, false);
    }
    /// The id holding the keyboard focus.
    #[inline]
    pub fn focus_key(&self) -> Option<&'static str> {
        self.focused.map(Id::as_str)
    }
    /// Whether `id` holds the focus and got it from the keyboard or [`Ui::focus`], not a click: whether to draw its ring.
    #[inline]
    pub fn focus_visible(&self, id: impl Into<Id>) -> bool {
        self.focus_visible && self.focused(id)
    }
    /// Whether any element holds keyboard-visible focus: a host keeps the keyboard from its parent while it does.
    #[inline]
    pub fn has_visible_focus(&self) -> bool {
        self.focus_visible && self.focused.is_some()
    }
    #[inline]
    pub fn keys(&self) -> &[KeyPress] {
        &self.last_keys
    }
    /// Keys released this frame (`NativeEvent::KeyUp`).
    #[inline]
    pub fn keys_up(&self) -> &[Key] {
        &self.last_keys_up
    }
    /// Whether `key` was pressed this frame.
    #[inline]
    pub fn key_down(&self, key: Key) -> bool {
        self.last_keys.iter().any(|k| k.key == key)
    }
    /// Whether `key` is currently held down (cleared on `KeyUp` and on focus loss / `cancel()`).
    #[inline]
    pub fn key_held(&self, key: Key) -> bool {
        self.held_keys.contains(&key)
    }
    /// Outbound OS file-drag lifecycle events delivered this frame.
    #[inline]
    pub fn outbound_drags(&self) -> &[OutboundDragEvent] {
        &self.last_outbound_drags
    }
    /// Every key this frame for global shortcuts; empty while a text input has the focus, so typing `z` is not undo.
    #[inline]
    pub fn shortcuts(&self) -> &[KeyPress] {
        if self.focus_is_text() {
            &[]
        } else {
            &self.last_keys
        }
    }
    #[inline]
    pub fn wheel(&self) -> Vec2 {
        self.last_wheel
    }
    #[inline]
    pub fn set_clipboard(&mut self, text: impl Into<String>) {
        self.pending_clipboard = Some(text.into());
    }
    /// Queue a native OS outbound file drag to the host DAW or desktop (delivered on frame end).
    #[inline]
    pub fn drag_files(&mut self, paths: impl IntoIterator<Item = std::path::PathBuf>) {
        self.pending_file_drag = Some((paths.into_iter().collect(), None));
    }
    /// Queue a native OS outbound file drag with an RGBA8 preview image.
    #[inline]
    pub fn drag_files_with_preview(
        &mut self,
        paths: impl IntoIterator<Item = std::path::PathBuf>,
        preview: morf_os::dnd::DragPreview,
    ) {
        self.pending_file_drag = Some((paths.into_iter().collect(), Some(preview)));
    }

    pub fn local<T: Default + 'static>(&mut self, id: impl Into<Id>) -> &mut T {
        let key = (id.into(), TypeId::of::<T>());
        self.local_state
            .entry(key)
            .or_insert_with(|| Box::new(T::default()))
            .downcast_mut::<T>()
            .expect("TypeId-keyed local state type mismatch")
    }

    /// Keyed critically-damped spring tween: first call seeds at `target`; retargets smoothly without restarting.
    pub fn tween(&mut self, id: impl Into<Id>, target: f32) -> f32 {
        self.tween_with(id, target, morf_layout::motion::Spring::snappy(target))
    }
    /// [`Ui::tween`] with a custom [`morf_layout::motion::Spring`].
    pub fn tween_with(
        &mut self,
        id: impl Into<Id>,
        target: f32,
        spring: morf_layout::motion::Spring,
    ) -> f32 {
        let (dt, reduced) = (self.last_dt, self.motion != MotionPolicy::Full);
        let s = self
            .local::<Option<morf_layout::motion::Spring>>(id)
            .get_or_insert(spring);
        s.set_target(target);
        let moving = if reduced {
            (s.value, s.velocity) = (target, 0.0);
            false
        } else if dt > 0.0 {
            s.step(dt)
        } else {
            !s.is_settled()
        };
        let val = s.value;
        if moving {
            self.request_frame();
        }
        val
    }
    /// Keyed timed transition with an [`morf_layout::motion::Ease`] curve; first call seeds at `target`.
    pub fn tween_ease(
        &mut self,
        id: impl Into<Id>,
        target: f32,
        duration_s: f32,
        ease: morf_layout::motion::Ease,
    ) -> f32 {
        let (dt, reduced) = (self.last_dt, self.motion != MotionPolicy::Full);
        let tw = self
            .local::<Option<morf_layout::motion::Tween>>(id)
            .get_or_insert_with(|| {
                morf_layout::motion::Tween::new(target, duration_s.max(0.0), ease)
            });
        tw.retarget(target, duration_s, ease);
        let moving = if reduced {
            tw.snap(target);
            false
        } else {
            tw.step(dt)
        };
        let val = tw.value;
        if moving {
            self.request_frame();
        }
        val
    }
    /// Smoothly morphs between `from` and `to` using a keyed spring driven by `on`.
    pub fn morph(&mut self, id: impl Into<Id>, from: Color, to: Color, on: bool) -> Color {
        from.mix(to, self.tween(id, if on { 1.0 } else { 0.0 }))
    }

    pub fn begin_frame(&mut self, input: Input, viewport: Size, dt: f64) {
        self.last_dt = dt.max(0.0) as f32;
        self.clock_s += dt.max(0.0);
        self.viewport = viewport;
        self.pending_host_resize = None;
        self.grip_built_this_frame = false;
        if !self.viewport_managed
            && viewport.w.is_finite()
            && viewport.h.is_finite()
            && viewport.w > 0.0
            && viewport.h > 0.0
        {
            self.viewport_state.base_size = (viewport.w, viewport.h);
            self.viewport_state.host_logical = (viewport.w, viewport.h);
        }
        self.edits.clear();
        self.drag_deltas_px.clear();
        self.clicked_ids.clear();
        self.double_clicked_ids.clear();
        self.scroll_set_this_frame.clear();
        self.press_at = input.pointer.pressed.and(input.pointer.pos);
        self.gesture.new_frame();
        self.triple_clicked_ids.clear();
        self.dismissed_dialogs.clear();
        self.text_buf.clear();
        self.animating_requested = false;
        self.pointer_pos_read.set(false);
        (
            self.last_keys,
            self.last_keys_up,
            self.last_wheel,
            self.last_mods,
        ) = (input.keys, input.keys_up, input.wheel, input.pointer.mods);
        for kp in &self.last_keys {
            if !self.held_keys.contains(&kp.key) {
                self.held_keys.push(kp.key);
            }
        }
        for k in &self.last_keys_up {
            self.held_keys.retain(|h| h != k);
        }
        (self.paste_text, self.input_clipboard) = (input.paste, input.clipboard);
        (self.last_ime, self.last_outbound_drags) = (input.ime, input.outbound_drags);
        match input.files {
            Some(f) => self.files = f.is_active().then_some(f),
            None if self.files.as_ref().is_some_and(|f| f.dropped) => self.files = None,
            None => {}
        }

        let pos = input.pointer.pos;
        let top_hit = pos.and_then(|p| {
            let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
            self.hit_entries.iter().rev().find(|e| {
                !e.disabled
                    && (e.id.is_named() || e.scrollbar.is_some())
                    && (e.in_overlay || !over_overlay)
                    && e.contains(p)
            })
        });
        let top_scrollbar = top_hit.and_then(|e| e.scrollbar);
        let top_named = if top_scrollbar.is_some() {
            None
        } else {
            top_hit.map(|e| e.id)
        };
        let prev_hov_sb = self.hovered_scrollbar;
        if let Some(drag) = self.active_scrollbar {
            self.hovered_scrollbar = Some((drag.scroll_id, drag.axis));
            self.hovered = None;
        } else if let Some(sb) = top_scrollbar {
            self.hovered_scrollbar = Some((sb.scroll_id, sb.axis));
            self.hovered = None;
        } else {
            self.hovered_scrollbar = None;
            self.hovered = top_named;
        }
        let hov_tip = self.hovered.and_then(|id| {
            self.hit_entries
                .iter()
                .rev()
                .find(|e| e.id == id)
                .and_then(|e| e.tip.as_deref().map(|t| (id.as_str(), t)))
        });
        let eff_dt = match self.tip_policy {
            TipPolicy::Off => 0.0,
            TipPolicy::Immediate => DEFAULT_TOOLTIP_DELAY_SECS,
            TipPolicy::Default => dt.max(0.0) as f32,
        };
        let tip_txt = if self.tip_policy == TipPolicy::Off {
            self.tooltip_ctrl.update(None, 0.0, true);
            None
        } else {
            self.tooltip_ctrl
                .update(hov_tip, eff_dt, !input.pointer.down.is_empty())
                .map(str::to_owned)
        };
        self.active_tooltip = tip_txt.zip(pos);

        let plain_vertical_wheel = !input.pointer.mods.shift && input.wheel.x.abs() <= 1e-4;
        let (mut rem_x, mut rem_y) = if input.pointer.mods.shift && input.wheel.x.abs() <= 1e-4 {
            (input.wheel.y, 0.0)
        } else {
            (input.wheel.x, input.wheel.y)
        };
        if (rem_x.abs() > 0.0 || rem_y.abs() > 0.0)
            && let Some(p) = pos
        {
            let over_overlay = self.overlay_rects.iter().any(|&or| rect_contains(or, p));
            let mut any_scrolled = false;
            let mut has_vertical_scrollable = false;
            for e in self.hit_entries.iter().rev() {
                if rem_x.abs() <= 1e-4 && rem_y.abs() <= 1e-4 {
                    break;
                }
                if e.disabled || !e.id.is_named() || !e.contains(p) {
                    continue;
                }
                if !e.in_overlay && over_overlay {
                    continue;
                }
                let Some(&bounds) = self.scroll_bounds.get(&e.id) else {
                    continue;
                };
                if bounds.scroll_y && bounds.max_y() > 1e-4 {
                    has_vertical_scrollable = true;
                }
                let sid = e.id;
                let mut cur = self.scroll_offsets.get(&sid).copied().unwrap_or(Vec2::ZERO);
                let mut changed = false;
                if rem_x.abs() > 1e-4 && bounds.scroll_x {
                    let max_x = bounds.max_x();
                    if max_x > 0.0 {
                        let prev = cur.x.clamp(0.0, max_x);
                        let next = (prev + rem_x).clamp(0.0, max_x);
                        let consumed = next - prev;
                        if consumed.abs() > 1e-4 {
                            cur.x = next;
                            rem_x -= consumed;
                            changed = true;
                        }
                    }
                }
                if rem_y.abs() > 1e-4 && bounds.scroll_y {
                    let max_y = bounds.max_y();
                    if max_y > 0.0 {
                        let prev = cur.y.clamp(0.0, max_y);
                        let next = (prev + rem_y).clamp(0.0, max_y);
                        let consumed = next - prev;
                        if consumed.abs() > 1e-4 {
                            cur.y = next;
                            rem_y -= consumed;
                            changed = true;
                        }
                    }
                }
                if changed {
                    self.scroll_offsets.insert(sid, cur);
                    *self.scroll_gens.entry(sid).or_insert(0) += 1;
                    any_scrolled = true;
                }
            }
            // Plain vertical wheel fallback: when no vertically-scrollable container exists in the
            // hit chain, route `rem_y` to horizontal-only scrollable containers
            // (`max_x > 0 && max_y == 0`) so mouse wheels scroll horizontal strips without Shift,
            // while overscrolling a nested vertical list at its boundary never yanks an outer
            // horizontal strip sideways.
            if plain_vertical_wheel && !has_vertical_scrollable && rem_y.abs() > 1e-4 {
                for e in self.hit_entries.iter().rev() {
                    if rem_y.abs() <= 1e-4 {
                        break;
                    }
                    if e.disabled || !e.id.is_named() || !e.contains(p) {
                        continue;
                    }
                    if !e.in_overlay && over_overlay {
                        continue;
                    }
                    let Some(&bounds) = self.scroll_bounds.get(&e.id) else {
                        continue;
                    };
                    let max_x = bounds.max_x();
                    if !(bounds.scroll_x && max_x > 0.0 && bounds.max_y() <= 1e-4) {
                        continue;
                    }
                    let sid = e.id;
                    let mut cur = self.scroll_offsets.get(&sid).copied().unwrap_or(Vec2::ZERO);
                    let prev = cur.x.clamp(0.0, max_x);
                    let next = (prev + rem_y).clamp(0.0, max_x);
                    let consumed = next - prev;
                    if consumed.abs() > 1e-4 {
                        cur.x = next;
                        rem_y -= consumed;
                        self.scroll_offsets.insert(sid, cur);
                        *self.scroll_gens.entry(sid).or_insert(0) += 1;
                        any_scrolled = true;
                    }
                }
            }
            if any_scrolled {
                self.scroll_gen += 1;
            }
        }

        if self.last_keys.iter().any(|k| k.key == Key::Escape) {
            self.cancel();
        }
        if input.pointer.pressed.is_some() {
            self.focus_visible = false;
        }
        for kp in &self.last_keys {
            if kp.key == Key::Tab && !self.focus_order.is_empty() {
                let len = self.focus_order.len();
                let next_idx = match self
                    .focused
                    .and_then(|f| self.focus_order.iter().position(|&id| id == f))
                {
                    Some(i) if kp.mods.shift => (i + len - 1) % len,
                    Some(i) => (i + 1) % len,
                    None if kp.mods.shift => len - 1,
                    None => 0,
                };
                (self.focused, self.focus_visible) = (Some(self.focus_order[next_idx]), true);
            }
        }

        let mut just_pressed_active = false;
        let mut just_pressed_scrollbar = false;
        if input.pointer.pressed == Some(Button::Primary) {
            self.press_pos = pos;
            if let (Some(sb), Some(p)) = (top_scrollbar, pos) {
                just_pressed_scrollbar = true;
                let ptr_coord = match sb.axis {
                    Axis::Y => p.y,
                    Axis::X => p.x,
                };
                let max_scroll = (sb.content_len - sb.viewport_len).max(0.0);
                let track_travel = (sb.track_len - sb.thumb_len).max(0.0);
                let on_thumb =
                    ptr_coord >= sb.thumb_start && ptr_coord <= sb.thumb_start + sb.thumb_len;
                let cur_vec = self
                    .scroll_offsets
                    .get(&sb.scroll_id)
                    .copied()
                    .unwrap_or(Vec2::ZERO);
                let cur_off = match sb.axis {
                    Axis::Y => cur_vec.y,
                    Axis::X => cur_vec.x,
                }
                .clamp(0.0, max_scroll);
                let start_off = if on_thumb {
                    cur_off
                } else if track_travel > 0.0 && max_scroll > 0.0 {
                    let target = (((ptr_coord - sb.track_start - sb.thumb_len * 0.5)
                        / track_travel)
                        .clamp(0.0, 1.0))
                        * max_scroll;
                    if (target - cur_off).abs() > 1e-4 {
                        let off = self
                            .scroll_offsets
                            .entry(sb.scroll_id)
                            .or_insert(Vec2::ZERO);
                        match sb.axis {
                            Axis::Y => off.y = target,
                            Axis::X => off.x = target,
                        }
                    }
                    target
                } else {
                    cur_off
                };
                self.active_scrollbar = Some(ActiveScrollbar {
                    scroll_id: sb.scroll_id,
                    axis: sb.axis,
                    drag_start_ptr: ptr_coord,
                    drag_start_offset: start_off,
                    track_travel,
                    max_scroll,
                });
                self.hovered_scrollbar = Some((sb.scroll_id, sb.axis));
                self.hovered = None;
                self.bump_scroll_id(sb.scroll_id);
            } else {
                if let Some(old_sb) = self.active_scrollbar.take() {
                    self.bump_scroll_id(old_sb.scroll_id);
                }
                if let Some(id) = self.hovered {
                    (self.active, just_pressed_active, self.focused) = (Some(id), true, Some(id));
                    self.edits.push((id, Edit::Begin));
                    self.gesture.press(id);
                    self.caret_blink_epoch_s = self.clock_s;
                    if let Some(p) = pos {
                        let count = self.last_click.as_ref().map_or(1, |lc| {
                            if lc.id == id
                                && (self.clock_s - lc.time_s) <= self.double_click_max_secs
                                && (p.x - lc.pos.x).hypot(p.y - lc.pos.y)
                                    <= self.double_click_max_px
                            {
                                lc.count.saturating_add(1)
                            } else {
                                1
                            }
                        });
                        if count == 2 {
                            self.double_clicked_ids.push(id);
                        }
                        if count >= 3 {
                            self.triple_clicked_ids.push(id);
                        }
                        self.last_click = Some(LastClick {
                            id,
                            pos: p,
                            time_s: self.clock_s,
                            count,
                        });
                    }
                } else {
                    self.focused = None;
                    self.last_click = None;
                }
            }
        }
        for (i, b) in [Button::Secondary, Button::Middle].into_iter().enumerate() {
            if input.pointer.pressed == Some(b) {
                self.held_by[i] = self.hovered;
                self.last_click = None;
            }
            if input.pointer.released == Some(b)
                && let Some(id) = self.held_by[i].take()
                && self.hovered == Some(id)
            {
                self.clicked_ids.push((id, b));
            }
        }

        if !just_pressed_scrollbar && let Some(drag) = self.active_scrollbar {
            if input.pointer.down.primary
                && let Some(cur) = pos
                && drag.track_travel > 0.0
                && drag.max_scroll > 0.0
            {
                let ptr_coord = match drag.axis {
                    Axis::Y => cur.y,
                    Axis::X => cur.x,
                };
                let new_off = (drag.drag_start_offset
                    + (ptr_coord - drag.drag_start_ptr) * (drag.max_scroll / drag.track_travel))
                    .clamp(0.0, drag.max_scroll);
                let off = self
                    .scroll_offsets
                    .entry(drag.scroll_id)
                    .or_insert(Vec2::ZERO);
                let old_off = match drag.axis {
                    Axis::Y => off.y,
                    Axis::X => off.x,
                };
                if (new_off - old_off).abs() > 1e-4 {
                    match drag.axis {
                        Axis::Y => off.y = new_off,
                        Axis::X => off.x = new_off,
                    }
                    self.bump_scroll_id(drag.scroll_id);
                }
            }
            if input.pointer.released == Some(Button::Primary) || !input.pointer.down.primary {
                self.active_scrollbar = None;
                self.hovered_scrollbar = top_scrollbar.map(|s| (s.scroll_id, s.axis));
                self.hovered = top_named;
                self.press_pos = None;
                self.bump_scroll_id(drag.scroll_id);
                if let Some((nid, _)) = self.hovered_scrollbar
                    && nid != drag.scroll_id
                {
                    self.bump_scroll_id(nid);
                }
            }
        }

        if self.hovered_scrollbar != prev_hov_sb {
            let old_id = prev_hov_sb.map(|(id, _)| id);
            let new_id = self.hovered_scrollbar.map(|(id, _)| id);
            if let Some(oid) = old_id {
                *self.scroll_gens.entry(oid).or_insert(0) += 1;
            }
            if let Some(nid) = new_id
                && Some(nid) != old_id
            {
                *self.scroll_gens.entry(nid).or_insert(0) += 1;
            }
            self.scroll_gen += 1;
        }

        if !just_pressed_active
            && let (Some(active_id), Some(cur), Some(prev)) = (&self.active, pos, self.last_pointer)
            && input.pointer.down.primary
        {
            let (dx, dy) = (cur.x - prev.x, cur.y - prev.y);
            if dx.abs() > 0.0 || dy.abs() > 0.0 {
                self.gesture
                    .travel(Vec2::new(dx, dy), input.pointer.mods.shift);
                let e = self.drag_deltas_px.entry(*active_id).or_insert(Vec2::ZERO);
                e.x += dx;
                e.y += dy;
            }
        }

        if input.pointer.released == Some(Button::Primary)
            && let Some(active_id) = self.active.take()
        {
            self.edits.push((active_id, Edit::End));
            self.gesture.release(self.hovered);
            let within = pos
                .zip(self.press_pos)
                .is_none_or(|(a, b)| (a.x - b.x).hypot(a.y - b.y) <= DRAG_THRESHOLD);
            if self.hovered == Some(active_id) && within {
                self.clicked_ids.push((active_id, Button::Primary));
            } else {
                self.last_click = None;
            }
            self.press_pos = None;
        }

        self.last_pointer = pos;
        self.last_buttons = input.pointer.down;
        if !input.text.is_empty() {
            self.text_buf.push_str(&input.text);
        }
        for ime in &self.last_ime {
            if let Ime::Commit(s) = ime {
                self.text_buf.push_str(s);
            }
        }
        if !input.text.is_empty() || !self.last_ime.is_empty() || !self.last_keys.is_empty() {
            self.last_click = None;
        }
        if self.focus_is_text()
            && (!self.last_keys.is_empty()
                || !self.text_buf.is_empty()
                || self.paste_text.is_some()
                || !self.last_ime.is_empty())
        {
            self.caret_blink_epoch_s = self.clock_s;
        }
    }

    fn sync_scroll_keys(
        el: &El,
        memos: &MemoStore,
        keys: &mut FastMap<Id, u64>,
        offsets: &mut FastMap<Id, Vec2>,
        set_this_frame: &[Id],
        scroll_gen: &mut u64,
        scroll_gens: &mut FastMap<Id, u64>,
    ) {
        if let ElKind::Memo(uid, id) = el.kind {
            let inner = if memos.owns(uid) {
                memos
                    .slot(uid, id)
                    .filter(|m| m.has_scroll_key)
                    .map(|m| &m.el)
            } else {
                memos
                    .cross_els
                    .get(&(uid, id))
                    .or_else(|| memos.shared.get(&(uid, id)).map(|m| &m.el))
            };
            if let Some(m_el) = inner {
                Self::sync_scroll_keys(
                    m_el,
                    memos,
                    keys,
                    offsets,
                    set_this_frame,
                    scroll_gen,
                    scroll_gens,
                );
            }
            return;
        }
        if el.scroll
            && let (Some(id), Some(k)) = (el.id, el.rare.as_ref().and_then(|r| r.scroll_key))
            && keys.insert(id, k).is_some_and(|prev| prev != k)
            && !set_this_frame.contains(&id)
        {
            offsets.insert(id, Vec2::ZERO);
            *scroll_gens.entry(id).or_insert(0) += 1;
            *scroll_gen += 1;
        }
        for c in &el.children {
            Self::sync_scroll_keys(
                c,
                memos,
                keys,
                offsets,
                set_this_frame,
                scroll_gen,
                scroll_gens,
            );
        }
    }

    pub(crate) fn finish_layout_and_paint(&mut self, mut root: El) {
        self.retained_layout_ready = None;
        self.finish_layout_and_paint_inner(&mut root, true, false);
    }

    pub(crate) fn finish_layout_and_paint_retained(&mut self, root: &mut El, cache_sized: bool) {
        self.finish_layout_and_paint_inner(root, false, cache_sized);
    }

    fn finish_layout_and_paint_inner(&mut self, root: &mut El, owned: bool, cache_sized: bool) {
        struct SharedGuard<'a>(&'a mut Ui);
        impl Drop for SharedGuard<'_> {
            fn drop(&mut self) {
                crate::dsl::restore_memo_shared(std::mem::take(&mut self.0.memos.shared));
            }
        }
        self.memos.shared = crate::dsl::take_memo_shared();
        let guard = SharedGuard(self);
        guard
            .0
            .finish_layout_and_paint_body(root, owned, cache_sized);
    }

    fn finish_layout_and_paint_body(&mut self, root: &mut El, owned: bool, cache_sized: bool) {
        let t0 = std::time::Instant::now();
        let pre_laid = self.retained_layout_ready.take();
        if cache_sized {
            self.memos.touch_all();
        }
        self.memos.sync_tree(root);
        Self::sync_scroll_keys(
            root,
            &self.memos,
            &mut self.scroll_keys,
            &mut self.scroll_offsets,
            &self.scroll_set_this_frame,
            &mut self.scroll_gen,
            &mut self.scroll_gens,
        );
        let t1 = std::time::Instant::now();
        let mut layout_cache = std::mem::take(&mut self.layout_cache);
        let reuse_pre_laid = pre_laid.filter(|p| {
            cache_sized
                && p.root_ptr == std::ptr::from_ref(root) as usize
                && p.memo_frame == self.memos.frame
                && p.theme_gen == self.theme_gen
                && p.scroll_gen == self.scroll_gen
                && p.viewport_bits == [f32_bits(self.viewport.w), f32_bits(self.viewport.h)]
                && self.scroll_set_this_frame.is_empty()
                && !layout_cache.nodes.is_empty()
        });
        let (min_sz, pref_sz) = if let Some(p) = reuse_pre_laid {
            (p.min_sz, p.pref_sz)
        } else {
            self.layout_passes += 1;
            layout_root(
                &mut layout_cache,
                root,
                &self.memos,
                self.viewport,
                self.default_font.as_ref(),
                &self.theme,
                &self.scroll_offsets,
                &self.rects,
            )
        };
        if self.apply_layout_springs(root, &mut layout_cache.nodes) {
            layout_cache.invalidate();
            self.layout_gen += 1;
            self.animating_requested = true;
        } else if reuse_pre_laid.is_none() && layout_cache.geometry_changed {
            self.layout_gen += 1;
        }
        (self.min_size, self.preferred_size) = (min_sz, pref_sz);
        let t2 = std::time::Instant::now();
        self.rects.clear();
        self.disabled_ids.clear();
        self.overlay_rects.clear();
        self.scroll_bounds.clear();
        self.focus_order.clear();
        self.text_input_ids.clear();
        self.ancestry.clear();
        self.last_scene.node_count = 0;

        let (mut base_cmds, mut overlay_cmds, mut groups) = (
            std::mem::take(&mut self.last_scene.commands),
            std::mem::take(&mut self.scratch_overlay_cmds),
            std::mem::take(&mut self.last_scene.groups),
        );
        let (mut base_hits, mut overlay_hits) = (
            std::mem::take(&mut self.hit_entries),
            std::mem::take(&mut self.scratch_overlay_hits),
        );
        self.keyed.begin_frame();
        if self.layout_gen != self.last_recover_layout_gen && !self.memos.spans.is_empty() {
            self.memos.index_memo_nodes(root, &layout_cache.nodes);
        }
        self.last_recover_layout_gen = self.layout_gen;
        self.memos.recover(
            &mut base_cmds,
            &layout_cache.nodes,
            self.layout_gen,
            self.theme_gen,
            &self.scroll_gens,
        );
        crate::dsl::keyed_fns_frame();
        base_cmds.clear();
        overlay_cmds.clear();
        base_hits.clear();
        overlay_hits.clear();
        groups.clear();

        let mut ctx = EmitCtx {
            cache_sized,
            nodes: &layout_cache.nodes,
            base_cmds,
            overlay_cmds,
            base_hits,
            overlay_hits,
            groups,
        };
        let mut root_ink = Ink::EMPTY;
        self.plane_ctx = PlaneContext::default();
        self.emit_tree(
            root,
            owned,
            0,
            None,
            false,
            false,
            None,
            0,
            &mut ctx,
            &mut root_ink,
        );
        let EmitCtx {
            mut base_cmds,
            mut overlay_cmds,
            mut base_hits,
            mut overlay_hits,
            groups,
            ..
        } = ctx;
        self.layout_cache = layout_cache;

        if let Some((tip_text, ptr)) = &self.active_tooltip
            && !tip_text.is_empty()
        {
            let (sz, face) = (
                12.0,
                self.default_font.as_ref().and_then(|f| f.face.as_deref()),
            );
            let m = measure_text_with_face(face, tip_text, sz, &[]);
            let (tw, th) = (m.w + 14.0, m.h + 8.0);
            let (tx, ty) = (
                (ptr.x + 12.0).clamp(0.0, (self.viewport.w - tw).max(0.0)),
                (ptr.y + 18.0).clamp(0.0, (self.viewport.h - th).max(0.0)),
            );
            overlay_cmds.push(PaintCmd::Quad {
                rect: Rect {
                    x: tx,
                    y: ty,
                    w: tw,
                    h: th,
                },
                radius: [6.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(
                    self.resolve_color(&Fill::Role(Role::Raised))
                        .to_linear_rgba()
                        .to_array(),
                )),
                stroke: Some(morf_geometry::Border::solid(
                    self.resolve_color(&Fill::Role(Role::Dim))
                        .to_linear_rgba()
                        .to_array(),
                    1.0,
                )),
            });
            overlay_cmds.push(PaintCmd::Text {
                rect: Rect {
                    x: tx + 7.0,
                    y: ty + 4.0,
                    w: m.w,
                    h: m.h,
                },
                text: crate::dsl::TextStr::from(tip_text.as_str()),
                size_px: sz,
                color: self.ink_color(),
                font: self.default_font.as_ref().and_then(|f| f.face.clone()),
                weight: 400,
                axes: Vec::new(),
                align: TextAlign::Start,
                max_lines: None,
                wrap: false,
            });
        }

        let mut clamped_any = false;
        for (&id, &b) in &self.scroll_bounds {
            if let Some(off) = self.scroll_offsets.get_mut(&id) {
                let cx = off.x.clamp(0.0, b.max_x());
                let cy = off.y.clamp(0.0, b.max_y());
                if (off.x - cx).abs() > 1e-4 || (off.y - cy).abs() > 1e-4 {
                    *off = Vec2::new(cx, cy);
                    *self.scroll_gens.entry(id).or_insert(0) += 1;
                    clamped_any = true;
                }
            }
        }
        self.scroll_clamped = clamped_any;
        if let Some(drag) = self.active_scrollbar
            && !self.scroll_bounds.contains_key(&drag.scroll_id)
        {
            self.active_scrollbar = None;
            if self.hovered_scrollbar == Some((drag.scroll_id, drag.axis)) {
                self.hovered_scrollbar = None;
            }
            self.bump_scroll_id(drag.scroll_id);
        }
        if clamped_any {
            self.scroll_gen += 1;
        }

        self.keyed.shift(base_cmds.len(), true);
        base_cmds.append(&mut overlay_cmds);
        base_hits.append(&mut overlay_hits);
        (
            self.last_scene.commands,
            self.last_scene.groups,
            self.hit_entries,
        ) = (base_cmds, groups, base_hits);
        self.surface_flags.clear();
        for &id in &self.focus_order {
            *self.surface_flags.entry(id).or_insert(0) |= SURFACE_FOCUSABLE;
        }
        for &id in &self.disabled_ids {
            *self.surface_flags.entry(id).or_insert(0) |= SURFACE_DISABLED;
        }
        for h in &self.hit_entries {
            if h.disabled && h.id.is_named() {
                *self.surface_flags.entry(h.id).or_insert(0) |= SURFACE_DISABLED;
            }
        }
        // Prune keyboard focus if the focused element was not emitted in this frame or became disabled.
        // Uses clip-independent emitted state (`focus_order` + `rects`/`surface_flags`) so scrolling
        // a focused control outside a scroll viewport clip rect preserves keyboard focus.
        if let Some(focused_id) = self.focused {
            let still_live = self.focus_order.contains(&focused_id)
                || (self.rects.contains_key(&focused_id)
                    && (self.surface_flags.get(&focused_id).copied().unwrap_or(0)
                        & SURFACE_DISABLED)
                        == 0);
            if !still_live {
                (self.focused, self.focus_visible) = (None, false);
            }
        }
        self.keyed.publish(&mut self.last_scene.keyed);
        self.memos.publish(&mut self.last_scene.keyed);
        self.memos.end_frame();
        self.stages = FrameStages {
            scroll_keys: t1 - t0,
            layout: t2 - t1,
            emit: t2.elapsed(),
        };
        (
            self.scratch_overlay_cmds,
            self.scratch_overlay_hits,
            self.frame_clipboard_out,
            self.frame_file_drag_out,
        ) = (
            overlay_cmds,
            overlay_hits,
            self.pending_clipboard.take(),
            self.pending_file_drag.take(),
        );
    }

    #[inline]
    pub(crate) fn take_frame_clipboard(&mut self) -> Option<String> {
        self.frame_clipboard_out.take()
    }
    #[inline]
    pub fn take_frame_file_drag(
        &mut self,
    ) -> Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)> {
        self.frame_file_drag_out.take()
    }
    #[inline]
    pub fn cursor(&self) -> Cursor {
        self.current_frame().cursor
    }
    #[inline]
    pub(crate) fn restore_batch_outputs(
        &mut self,
        edits: Vec<(Id, Edit)>,
        clipboard: Option<String>,
        file_drag: Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)>,
    ) {
        (
            self.edits,
            self.frame_clipboard_out,
            self.frame_file_drag_out,
        ) = (edits, clipboard, file_drag);
    }

    pub(crate) fn current_frame(&self) -> Frame<'_> {
        let find_hit = |id: Id| self.hit_entries.iter().rev().find(|e| e.id == id);
        let cursor = if self.active_scrollbar.is_some() {
            Cursor::Pointer
        } else {
            self.active
                .and_then(find_hit)
                .or_else(|| {
                    self.last_pointer.and_then(|p| {
                        let over_overlay = self.overlay_rects.iter().any(|&r| rect_contains(r, p));
                        self.hit_entries.iter().rev().find(|e| {
                            !e.disabled && (e.in_overlay || !over_overlay) && e.contains(p)
                        })
                    })
                })
                .map_or(Cursor::Default, |e| e.cursor)
        };
        let ime = self
            .focused
            .and_then(find_hit)
            .map(|e| (Vec2::new(e.rect.x, e.rect.y), Size::new(e.rect.w, e.rect.h)));
        let animating = self.is_animating();
        let repaint_after = if animating {
            Some(Duration::from_millis(16))
        } else {
            self.next_blink_deadline()
                .map(|dl| Duration::from_secs_f64((dl - self.clock_s).max(0.001)))
        };
        Frame {
            scene: &self.last_scene,
            animating,
            repaint_after,
            tip: self.active_tooltip.clone(),
            cursor,
            edits: &self.edits,
            clipboard: self.frame_clipboard_out.clone(),
            ime,
            file_drag: self.frame_file_drag_out.clone(),
        }
    }

    pub fn end_frame(&mut self, root: El) -> Frame<'_> {
        self.finish_layout_and_paint(root);
        self.current_frame()
    }
    pub fn frame(
        &mut self,
        root: impl IntoEl,
        viewport: Option<Size>,
        input: Input,
        dt: f32,
    ) -> Result<Frame<'_>, String> {
        self.begin_frame(input, viewport.unwrap_or(self.viewport), f64::from(dt));
        Ok(self.end_frame(root.into_el()))
    }

    fn stamp_effect_time(&mut self, effects: &mut crate::EffectChain, record_memo: bool) {
        if !effects.reads_time() {
            return;
        }
        self.animating_requested = true;
        if record_memo && self.memo_rec.is_active() {
            self.memo_rec.top_mut().has_live_time_shader = true;
        }
        let t = self.clock_s as f32;
        for ef in &mut effects.effects {
            if let crate::Effect::Custom { effect, time, .. } = ef
                && effect.reads_time
            {
                *time = t;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_memo(
        &mut self,
        uid: u64,
        id: u64,
        node_idx: usize,
        parent: Option<Id>,
        in_overlay: bool,
        parent_disabled: bool,
        clip_rect: Option<Rect>,
        memo_depth: usize,
        ctx: &mut EmitCtx<'_>,
        parent_ink: &mut Ink,
    ) {
        if !self.memos.owns(uid) {
            if let Some(mut cloned) = self.memos.cross_els.remove(&(uid, id)) {
                self.emit_tree(
                    &mut cloned,
                    false,
                    node_idx,
                    parent,
                    in_overlay,
                    parent_disabled,
                    clip_rect,
                    memo_depth + 1,
                    ctx,
                    parent_ink,
                );
                self.memos.cross_els.insert((uid, id), cloned);
            } else if let Some(mut entry) = self.memos.shared.remove(&(uid, id)) {
                self.emit_tree(
                    &mut entry.el,
                    false,
                    node_idx,
                    parent,
                    in_overlay,
                    parent_disabled,
                    clip_rect,
                    memo_depth + 1,
                    ctx,
                    parent_ink,
                );
                self.memos.shared.insert((uid, id), entry);
            }
            return;
        }
        let (key, clip_bits) = ((uid, id), rect_bits(clip_rect));
        let own_rect = ctx.nodes.get(node_idx).map_or([0; 4], |n| {
            [
                f32_bits(n.rect.x),
                f32_bits(n.rect.y),
                f32_bits(n.rect.w),
                f32_bits(n.rect.h),
            ]
        });
        let is_passthrough = self.memos.passthrough.contains_key(&key);
        let record_here = !in_overlay && !is_passthrough;
        let (dyn_layout, slot_rev) = self
            .memos
            .slot(uid, id)
            .map_or((true, 0), |m| (m.emit_dyn_layout, m.rev));
        if record_here
            && let Some(e) = self.memos.emits.get_mut(&key)
            && e.ready
            && e.own_rect == own_rect
            && e.plane_ctx == self.plane_ctx
            && (!dyn_layout
                || e.layout_gen == self.layout_gen
                || hash_layout_subtree(ctx.nodes, node_idx) == e.layout_hash)
            && e.parent == parent
            && e.parent_disabled == parent_disabled
            && e.clip_rect == clip_bits
        {
            e.layout_gen = self.layout_gen;
            self.last_scene.node_count += e.node_count;
            let (start, len) = (ctx.base_cmds.len(), e.cmds.len());
            ctx.base_cmds.append(&mut e.cmds);
            e.ready = false;
            self.rects.extend(e.rects.iter().copied());
            self.disabled_ids.extend_from_slice(&e.disabled_ids);
            for &(c, p) in &e.ancestry {
                self.ancestry.link(c, p);
            }
            self.focus_order.extend_from_slice(&e.focus_order);
            self.text_input_ids.extend_from_slice(&e.text_input_ids);
            self.scroll_bounds.extend(e.scroll_bounds.iter().copied());
            ctx.base_hits.extend(e.hits.iter().cloned());
            if len >= 4
                && let Some(bounds) = e.ink.rect()
            {
                ctx.groups.push(GroupSpan {
                    start,
                    len,
                    bounds,
                    hash: e.group_hash,
                });
            }
            parent_ink.merge(e.ink);
            let parent_span = self.memo_rec.current_span();
            let my_span = self.memos.spans.len();
            self.memos.spans.push(MemoSpan {
                key,
                start,
                len,
                drawing: e.drawing,
                parent: parent_span,
                top_level: parent_span == usize::MAX,
            });
            for cs in &e.child_spans {
                let p = if cs.rel_parent == usize::MAX {
                    my_span
                } else {
                    my_span + 1 + cs.rel_parent
                };
                self.memos.spans.push(MemoSpan {
                    key: cs.key,
                    start: start + cs.rel_start,
                    len: cs.len,
                    drawing: cs.drawing,
                    parent: p,
                    top_level: false,
                });
            }
            if self.memo_rec.is_active() {
                let top = self.memo_rec.top_mut();
                for &(sid, _) in &e.scroll_gens {
                    if !top.scroll_ids.contains(&sid) {
                        top.scroll_ids.push(sid);
                    }
                }
                top.rects.extend_from_slice(&e.rects);
                top.disabled_ids.extend_from_slice(&e.disabled_ids);
                top.ancestry.extend_from_slice(&e.ancestry);
                top.scroll_bounds.extend_from_slice(&e.scroll_bounds);
                top.nested_revs.push((key, slot_rev));
                top.nested_revs.extend_from_slice(&e.nested_revs);
            }
            return;
        }
        let Some(mut entry) = self.memos.take_slot(uid, id) else {
            return;
        };
        if let Some(e) = self.memos.emits.get_mut(&key)
            && e.ready
        {
            e.cmds.clear();
            e.ready = false;
        }
        let (nc0, cmd0, ov_cmd0, ov_rect0, ov_hit0, hit0, focus0, text0, keyed0) = (
            self.last_scene.node_count,
            ctx.base_cmds.len(),
            ctx.overlay_cmds.len(),
            self.overlay_rects.len(),
            ctx.overlay_hits.len(),
            ctx.base_hits.len(),
            self.focus_order.len(),
            self.text_input_ids.len(),
            self.keyed.spans.len(),
        );
        let mut memo_ink = Ink::EMPTY;
        let parent_span = self.memo_rec.current_span();
        let my_span = if record_here {
            let idx = self.memos.spans.len();
            self.memos.spans.push(MemoSpan {
                key: (0, 0),
                start: cmd0,
                len: 0,
                drawing: 0,
                parent: parent_span,
                top_level: false,
            });
            self.memo_rec.push(idx);
            idx
        } else {
            usize::MAX
        };
        let child_depth = if is_passthrough {
            memo_depth
        } else {
            memo_depth + 1
        };
        self.emit_tree(
            &mut entry.el,
            false,
            node_idx,
            parent,
            in_overlay,
            parent_disabled,
            clip_rect,
            child_depth,
            ctx,
            &mut memo_ink,
        );
        parent_ink.merge(memo_ink);
        if record_here {
            let popped = self.memo_rec.pop();
            let has_overlay = self.memo_rec.frames[popped].has_overlay
                || ctx.overlay_cmds.len() > ov_cmd0
                || ctx.overlay_hits.len() > ov_hit0
                || self.overlay_rects.len() > ov_rect0;
            let has_live = self.memo_rec.frames[popped].has_live_time_shader;
            self.memo_rec.frames[popped].has_overlay = has_overlay;
            if !has_overlay && !has_live {
                let f = &self.memo_rec.frames[popped];
                let cmd_len = ctx.base_cmds.len() - cmd0;
                let group_hash = if cmd_len >= 4
                    && let Some(bounds) = memo_ink.rect()
                {
                    let slot0 = ctx.groups.partition_point(|g| g.start < cmd0);
                    hash_group_span(&ctx.base_cmds, &ctx.groups, slot0, cmd0, cmd_len, bounds)
                } else {
                    0
                };
                let layout_hash = if dyn_layout {
                    hash_layout_subtree(ctx.nodes, node_idx)
                } else {
                    0
                };
                let scroll_gens = &self.scroll_gens;
                let e = self.memos.emits.entry(key).or_default();
                (e.ink, e.drawing, e.group_hash) =
                    (memo_ink, crate::KeyedSpan::fresh_drawing(), group_hash);
                (e.layout_gen, e.layout_hash, e.theme_gen, e.plane_ctx) =
                    (self.layout_gen, layout_hash, self.theme_gen, self.plane_ctx);
                e.scroll_gens.clear();
                for &sid in &f.scroll_ids {
                    e.scroll_gens
                        .push((sid, scroll_gens.get(&sid).copied().unwrap_or(0)));
                }
                (e.own_rect, e.parent, e.parent_disabled, e.clip_rect) =
                    (own_rect, parent, parent_disabled, clip_bits);
                (e.node_count, e.ready) = (self.last_scene.node_count - nc0, false);
                e.cmds.clear();
                e.rects.clone_from(&f.rects);
                e.disabled_ids.clone_from(&f.disabled_ids);
                e.ancestry.clone_from(&f.ancestry);
                e.scroll_bounds.clone_from(&f.scroll_bounds);
                e.nested_revs.clone_from(&f.nested_revs);
                e.focus_order.clear();
                e.focus_order.extend_from_slice(&self.focus_order[focus0..]);
                e.text_input_ids.clear();
                e.text_input_ids
                    .extend_from_slice(&self.text_input_ids[text0..]);
                e.hits.clear();
                e.hits.extend(ctx.base_hits[hit0..].iter().cloned());
                e.child_spans.clear();
                for cs in &mut self.memos.spans[my_span + 1..] {
                    cs.top_level = false;
                    let rel_parent = if cs.parent == my_span {
                        usize::MAX
                    } else {
                        cs.parent - (my_span + 1)
                    };
                    e.child_spans.push(RelMemoSpan {
                        key: cs.key,
                        rel_start: cs.start - cmd0,
                        len: cs.len,
                        drawing: cs.drawing,
                        rel_parent,
                    });
                }
                self.memos.spans[my_span] = MemoSpan {
                    key,
                    start: cmd0,
                    len: ctx.base_cmds.len() - cmd0,
                    drawing: e.drawing,
                    parent: parent_span,
                    top_level: parent_span == usize::MAX,
                };
                self.keyed.spans.truncate(keyed0);
                self.memo_rec.merge_up(popped);
                if self.memo_rec.is_active() {
                    self.memo_rec.top_mut().nested_revs.push((key, entry.rev));
                }
            } else {
                self.memos.emits.remove(&key);
                if has_overlay {
                    self.memos.passthrough.insert(key, ());
                }
                for cs in &mut self.memos.spans[my_span + 1..] {
                    if cs.parent == my_span {
                        cs.parent = parent_span;
                        cs.top_level = parent_span == usize::MAX;
                    }
                }
                self.memo_rec.merge_up(popped);
            }
        }
        entry.dirty = false;
        self.memos.put_slot(uid, id, entry);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_tree(
        &mut self,
        el: &mut El,
        owned: bool,
        node_idx: usize,
        parent: Option<Id>,
        in_overlay: bool,
        parent_disabled: bool,
        clip_rect: Option<Rect>,
        memo_depth: usize,
        ctx: &mut EmitCtx<'_>,
        parent_ink: &mut Ink,
    ) {
        if let ElKind::Memo(uid, id) = el.kind {
            self.emit_memo(
                uid,
                id,
                node_idx,
                parent,
                in_overlay,
                parent_disabled,
                clip_rect,
                memo_depth,
                ctx,
                parent_ink,
            );
            return;
        }
        let outer = self.plane_ctx;
        self.plane_ctx = outer.enter(el.plane, el.accent);
        self.emit_node(
            el,
            owned,
            node_idx,
            parent,
            in_overlay,
            parent_disabled,
            clip_rect,
            memo_depth,
            ctx,
            parent_ink,
        );
        self.plane_ctx = outer;
    }

    /// Emits one resolved element and its children on [`Self::plane_ctx`].
    #[allow(clippy::too_many_arguments)]
    fn emit_node(
        &mut self,
        el: &mut El,
        owned: bool,
        node_idx: usize,
        parent: Option<Id>,
        in_overlay: bool,
        parent_disabled: bool,
        clip_rect: Option<Rect>,
        memo_depth: usize,
        ctx: &mut EmitCtx<'_>,
        parent_ink: &mut Ink,
    ) {
        self.last_scene.node_count += 1;
        let laid = ctx.nodes[node_idx];
        let (is_overlay, is_disabled, is_text, rect) = (
            in_overlay || el.overlay,
            parent_disabled || el.disabled,
            matches!(
                el.kind,
                ElKind::Text(_) | ElKind::Icon(_) | ElKind::Image(_)
            ),
            laid.rect,
        );
        let eff_clip = if !in_overlay && el.overlay {
            None
        } else {
            clip_rect
        };
        if !in_overlay && el.overlay && !el.pass_through && rect.w > 0.0 && rect.h > 0.0 {
            self.overlay_rects.push(rect);
        }
        let rec = self.memo_rec.is_active();

        let mut union_rects: Vec<morf_geometry::Rect> = Vec::new();
        let mut is_union_outline = false;
        let outline_path = el
            .rare
            .as_ref()
            .and_then(|r| r.outline.as_ref())
            .map(|o| {
                std::sync::Arc::new(
                    o.resolve(Size::new(rect.w, rect.h))
                        .transform(1.0, 1.0, rect.x, rect.y),
                )
            })
            .or_else(|| {
                let r = el.rare.as_deref()?;
                if !r.union_weld || el.children.is_empty() {
                    return None;
                }
                collect_union_rects(el, node_idx, &self.memos, ctx.nodes, &mut union_rects);
                if union_rects.is_empty()
                    || morf_geometry::vector::Path::rects_cover_single_rect(&union_rects).is_some()
                {
                    union_rects.clear();
                    return None;
                }
                let convex = resolve_radii(el.style.radius, rect)[0];
                let concave = r.concave_radius.unwrap_or(0.0);
                let p = morf_geometry::vector::Path::union_rects_filleted(
                    &union_rects,
                    convex,
                    concave,
                );
                if p.cmds.is_empty() {
                    union_rects.clear();
                    return None;
                }
                is_union_outline = true;
                Some(std::sync::Arc::new(p))
            });
        let shape_rect = outline_path
            .as_deref()
            .map_or(rect, |p| to_core(p.bounds()));
        let el_cursor = el.rare.as_ref().and_then(|r| r.cursor);
        let mut push_hit = |id: Id, cursor: Cursor, el: &mut El| {
            let hit_rect = eff_clip.map_or(shape_rect, |c| intersect_core(shape_rect, c));
            if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                let tip = if owned {
                    el.tip.take().map(std::sync::Arc::<str>::from)
                } else {
                    el.tip.as_deref().map(std::sync::Arc::<str>::from)
                };
                ctx.hits(is_overlay).push(HitEntry {
                    id,
                    rect: hit_rect,
                    path: outline_path.clone(),
                    cursor,
                    tip,
                    disabled: is_disabled,
                    in_overlay: is_overlay,
                    scrollbar: None,
                });
            }
        };
        let (scroll_x, scroll_y) = el.resolved_scroll_axes();
        if let Some(id) = el.id {
            self.rects.insert(id, rect);
            if rec {
                self.memo_rec.top_mut().rects.push((id, rect));
            }
            if is_disabled {
                self.disabled_ids.push(id);
                if rec {
                    self.memo_rec.top_mut().disabled_ids.push(id);
                }
            }
            if let Some(p) = parent {
                self.ancestry.link(id, p);
                if rec {
                    self.memo_rec.top_mut().ancestry.push((id, p));
                }
            }
            if el.focusable && !is_disabled {
                self.focus_order.push(id);
            }
            if el.scroll {
                let inner_w = (rect.w - el.pad[1].max(0.0) - el.pad[3].max(0.0)).max(0.0);
                let inner_h = (rect.h - el.pad[0].max(0.0) - el.pad[2].max(0.0)).max(0.0);
                let bounds = ScrollBounds {
                    content_w: laid.content_w,
                    content_h: laid.content_h,
                    inner_w,
                    inner_h,
                    scroll_x,
                    scroll_y,
                };
                self.scroll_bounds.insert(id, bounds);
                if rec {
                    let t = self.memo_rec.top_mut();
                    t.scroll_bounds.push((id, bounds));
                    if !t.scroll_ids.contains(&id) {
                        t.scroll_ids.push(id);
                    }
                }
            }
            let interactive = el.focusable
                || el.scroll
                || el_cursor.is_some()
                || el.tip.is_some()
                || matches!(
                    el.kind,
                    ElKind::Block
                        | ElKind::Stack
                        | ElKind::Row
                        | ElKind::Col
                        | ElKind::Grid(_)
                        | ElKind::Canvas(_)
                );
            if !el.pass_through && interactive {
                push_hit(
                    id,
                    el_cursor.unwrap_or(if el.focusable {
                        Cursor::Pointer
                    } else {
                        Cursor::Default
                    }),
                    el,
                );
            }
        } else if !el.pass_through
            && let Some(cursor) = el_cursor
        {
            push_hit(Id::default(), cursor, el);
        }
        if let (Some(id), Some(a)) = (el.id, &el.a11y)
            && matches!(a.role.as_str(), "textbox" | "spinbutton")
            && !is_disabled
        {
            self.text_input_ids.push((id, a.role == "spinbutton"));
        }

        let (clipped_out, rads) = (
            !is_overlay && eff_clip.is_some_and(|c| c.w <= 0.0 || c.h <= 0.0),
            resolve_radii(el.style.radius, rect),
        );
        let ex_opt = el.style.extra.as_deref();
        let has_layer_extra = ex_opt.is_some_and(|e| {
            e.opacity.is_some_and(|o| o < 1.0)
                || e.alpha_mask.is_some()
                || e.effects.as_ref().is_some_and(|c| !c.is_empty())
        });
        let direct_blend = (!clipped_out
            && el.children.is_empty()
            && !has_layer_extra
            && !ex_opt.is_some_and(|e| e.shadows.as_ref().is_some_and(|s| !s.is_empty())))
        .then(|| ex_opt.and_then(|e| e.blend))
        .flatten()
        .filter(|&b| b != crate::BlendMode::SrcOver && b.gpu_supported());
        let has_layer = !clipped_out
            && direct_blend.is_none()
            && (has_layer_extra
                || ex_opt.is_some_and(|e| e.blend.is_some_and(|b| b != crate::BlendMode::SrcOver)));
        let start = ctx.base_cmds.len();
        let group_slot = (!is_overlay && !clipped_out && !has_layer && el.children.len() >= 4)
            .then(|| {
                let idx = ctx.groups.len();
                ctx.groups.push(GroupSpan {
                    start,
                    len: 0,
                    bounds: Rect::default(),
                    hash: 0,
                });
                idx
            });
        let mut scoped_ink = Ink::EMPTY;
        let outer_ink: &mut Ink = if is_overlay || clipped_out || group_slot.is_some() {
            &mut scoped_ink
        } else {
            parent_ink
        };
        if has_layer && let Some(ex) = ex_opt {
            outer_ink.open = true;
            let mut effects = ex.effects.clone().unwrap_or_default();
            self.stamp_effect_time(&mut effects, true);
            ctx.cmds(is_overlay).push(PaintCmd::PushLayer {
                bounds: rect,
                opacity: ex.opacity.unwrap_or(1.0).clamp(0.0, 1.0),
                blend: ex.blend.unwrap_or(crate::BlendMode::SrcOver),
                mask: ex
                    .alpha_mask
                    .as_ref()
                    .map(|m| m.resolve_in_rect(rect.x, rect.y, rect.w, rect.h)),
                effects,
            });
        }
        if !clipped_out && let Some(shadows) = ex_opt.and_then(|e| e.shadows.as_ref()) {
            for sh in shadows.iter().filter(|s| !s.inset) {
                let pad = sh.spread.max(0.0) + sh.blur.max(0.0) * 3.0 + 2.0;
                if is_union_outline && !union_rects.is_empty() {
                    let color = self.resolve_color(&sh.color);
                    for sr in &union_rects {
                        let cr = to_core(*sr);
                        outer_ink.add(Rect {
                            x: cr.x + sh.offset[0] - pad,
                            y: cr.y + sh.offset[1] - pad,
                            w: cr.w + 2.0 * pad,
                            h: cr.h + 2.0 * pad,
                        });
                        ctx.cmds(is_overlay).push(PaintCmd::Shadow {
                            rect: cr,
                            radius: rads,
                            offset: sh.offset,
                            blur: sh.blur,
                            spread: sh.spread,
                            color,
                            inset: false,
                        });
                    }
                } else {
                    outer_ink.add(Rect {
                        x: rect.x + sh.offset[0] - pad,
                        y: rect.y + sh.offset[1] - pad,
                        w: rect.w + 2.0 * pad,
                        h: rect.h + 2.0 * pad,
                    });
                    ctx.cmds(is_overlay).push(PaintCmd::Shadow {
                        rect,
                        radius: rads,
                        offset: sh.offset,
                        blur: sh.blur,
                        spread: sh.spread,
                        color: self.resolve_color(&sh.color),
                        inset: false,
                    });
                }
            }
        }

        if !clipped_out
            && let Some(k) = el.rare.as_ref().and_then(|r| r.weld_k)
            && !el.children.is_empty()
        {
            let first = laid.first_child as usize;
            let plates: Vec<(Rect, f32)> = el
                .children
                .iter()
                .enumerate()
                .filter(|(_, c)| !self.memos.resolve(c).overlay)
                .map(|(i, c)| {
                    let cr = ctx.nodes[first + i].rect;
                    (cr, resolve_radii(self.memos.resolve(c).style.radius, cr)[0])
                })
                .collect();
            let fill = el.style.fill.as_ref().map_or_else(
                || {
                    self.resolve_color(&Fill::Role(if el.plane == PlaneRole::Inherit {
                        Role::Surface
                    } else {
                        Role::Plane
                    }))
                },
                |f| self.resolve_color(f),
            );
            let bounds = plates
                .iter()
                .map(|(r, _)| *r)
                .reduce(|a, b| a.union(&b))
                .unwrap_or(rect);
            let stroke = self.resolve_border(&el.style, bounds);
            outer_ink.add(grow_core_rect(
                bounds,
                stroke.as_ref().map_or(0.0, |b| b.width.max(0.0)) + 1.0,
            ));
            ctx.cmds(is_overlay).push(PaintCmd::Weld {
                plates,
                k,
                fill,
                stroke,
            });
        } else if !clipped_out && !is_text {
            let fill = match &el.style.fill {
                Some(f) => Some(self.resolve_fill(f, rect)),
                None if el.plane != PlaneRole::Inherit
                    && ex_opt.is_none_or(|e| e.shader.is_none()) =>
                {
                    Some(self.resolve_fill(&Fill::Role(Role::Plane), rect))
                }
                None => None,
            };
            let stroke = self.resolve_border(&el.style, rect);
            if let Some(blur_px) = ex_opt.and_then(|e| e.backdrop_blur)
                && blur_px > 0.0
                && rect.w > 0.0
                && rect.h > 0.0
            {
                outer_ink.open = true;
                ctx.cmds(is_overlay).push(PaintCmd::BackdropBlur {
                    rect,
                    radius: rads,
                    blur_px,
                    tint: Color::from_rgba8(0, 0, 0, 0),
                });
            }
            if let Some(chain) = ex_opt.and_then(|e| e.backdrop_effects.as_ref())
                && !chain.is_empty()
                && rect.w > 0.0
                && rect.h > 0.0
            {
                outer_ink.open = true;
                let mut effects = chain.clone();
                self.stamp_effect_time(&mut effects, false);
                ctx.cmds(is_overlay).push(PaintCmd::BackdropEffect {
                    rect,
                    radius: rads,
                    effects,
                    tint: Color::from_rgba8(0, 0, 0, 0),
                });
            }
            if let Some(b) = direct_blend {
                ctx.cmds(is_overlay).push(PaintCmd::SetBlend(b));
            }
            if let Some(sp) = ex_opt.and_then(|e| e.shader.as_ref())
                && rect.w > 0.0
                && rect.h > 0.0
            {
                outer_ink.add(rect);
                if sp.shader.reads_time {
                    self.animating_requested = true;
                }
                if rec && (sp.shader.reads_time || sp.shader.reads_pointer) {
                    self.memo_rec.top_mut().has_live_time_shader = true;
                }
                let time = if sp.shader.reads_time {
                    self.clock_s as f32
                } else {
                    0.0
                };
                let (pointer, hovered) = if sp.shader.reads_pointer {
                    self.pointer_pos_read.set(true);
                    self.last_pointer.map_or(([0.0, 0.0], false), |p| {
                        ([p.x - rect.x, p.y - rect.y], rect_contains(rect, p))
                    })
                } else {
                    ([0.0, 0.0], false)
                };
                ctx.cmds(is_overlay).push(PaintCmd::Shader {
                    rect,
                    radii: rads,
                    shader: sp.shader,
                    params: sp.params.clone(),
                    time,
                    pointer,
                    hovered,
                    data: sp.data.clone(),
                    image: sp.image.clone(),
                    ramp: sp.ramp.clone(),
                });
            }
            let cmds = ctx.cmds(is_overlay);
            if let Some(path) = &outline_path {
                if let Some(pb) = path.control_bounds() {
                    outer_ink.add(grow_core_rect(
                        to_core(pb),
                        stroke.as_ref().map_or(0.0, |b| b.width.max(0.0) * 1.5),
                    ));
                }
                use morf_geometry::vector::{BorderAlign, Cap, FillRule, Join, StrokeStyle};
                let mk_stroke = |paint, w: f32| {
                    PaintCmd::Draw(Draw::Stroke {
                        path: (**path).clone(),
                        paint,
                        style: StrokeStyle {
                            width: w,
                            cap: Cap::Round,
                            join: Join::Round,
                            miter_limit: 4.0,
                            dash: Vec::new(),
                            dash_offset: 0.0,
                        },
                    })
                };
                let opaque_fill = matches!(&fill, Some(Paint::Solid(c)) if c[3] >= 1.0);
                if let Some(b) = &stroke
                    && b.width > 0.0
                    && b.align == BorderAlign::Outside
                    && opaque_fill
                {
                    cmds.push(mk_stroke(b.paint.clone(), b.width * 2.0));
                }
                if let Some(f) = fill {
                    cmds.push(PaintCmd::Draw(Draw::Fill {
                        path: (**path).clone(),
                        paint: f,
                        rule: FillRule::NonZero,
                    }));
                }
                if !is_union_outline
                    && let Some(b) = stroke
                    && b.width > 0.0
                {
                    match b.align {
                        BorderAlign::Inside => {
                            cmds.push(PaintCmd::PushPathClip {
                                path: (**path).clone(),
                                rule: FillRule::NonZero,
                            });
                            cmds.push(mk_stroke(b.paint, b.width * 2.0));
                            cmds.push(PaintCmd::PopClip);
                        }
                        BorderAlign::Center => cmds.push(mk_stroke(b.paint, b.width)),
                        BorderAlign::Outside if !opaque_fill => {
                            cmds.push(mk_stroke(b.paint, b.width))
                        }
                        BorderAlign::Outside => {}
                    }
                }
            } else if let Some(rot) = el.rare.as_deref().and_then(|r| r.rotation)
                && (fill.is_some() || stroke.is_some())
            {
                use morf_geometry::vector::{Cap, FillRule, Join, Path, StrokeStyle};
                let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
                let p = Path::rounded_rect_radii(
                    morf_geometry::Rect {
                        x: rect.x,
                        y: rect.y,
                        w: rect.w,
                        h: rect.h,
                    },
                    rads,
                )
                .rotate_around(cx, cy, rot);
                if let Some(pb) = p.control_bounds() {
                    outer_ink.add(grow_core_rect(
                        to_core(pb),
                        stroke.as_ref().map_or(0.0, |b| b.width.max(0.0)),
                    ));
                }
                if let Some(f) = fill {
                    cmds.push(PaintCmd::Draw(Draw::Fill {
                        path: p.clone(),
                        paint: f.rotate_around(cx, cy, rot),
                        rule: FillRule::NonZero,
                    }));
                }
                if let Some(b) = stroke
                    && b.width > 0.0
                {
                    cmds.push(PaintCmd::Draw(Draw::Stroke {
                        path: p,
                        paint: b.paint.rotate_around(cx, cy, rot),
                        style: StrokeStyle {
                            width: b.width,
                            cap: Cap::Round,
                            join: Join::Round,
                            miter_limit: 4.0,
                            dash: Vec::new(),
                            dash_offset: 0.0,
                        },
                    }));
                }
            } else if fill.is_some() || stroke.is_some() {
                outer_ink.add(grow_core_rect(
                    rect,
                    stroke.as_ref().map_or(0.0, |b| b.width.max(0.0)),
                ));
                cmds.push(PaintCmd::Quad {
                    rect,
                    radius: rads,
                    squircle_n: ex_opt.and_then(|e| e.squircle_n).unwrap_or(2.0),
                    fill,
                    stroke,
                });
            }
            if direct_blend.is_some() {
                cmds.push(PaintCmd::SetBlend(morf_gpu::BlendMode::SrcOver));
            }
            if ex_opt
                .and_then(|e| e.backdrop_blur)
                .is_some_and(|b| b > 0.0)
                && rect.w > 0.0
                && rect.h > 0.0
            {
                cmds.push(PaintCmd::TopSpecular {
                    rect,
                    radius: rads,
                    color: Color::from_rgba8(255, 255, 255, 45),
                });
            }
        }

        let late_union_stroke = if !clipped_out && is_union_outline {
            self.resolve_border(&el.style, rect)
                .filter(|b| b.width > 0.0)
        } else {
            None
        };
        if !clipped_out && let Some(shadows) = ex_opt.and_then(|e| e.shadows.as_ref()) {
            let has_inset = shadows.iter().any(|s| s.inset);
            if has_inset
                && is_union_outline
                && let Some(path) = &outline_path
            {
                outer_ink.add(rect);
                ctx.cmds(is_overlay).push(PaintCmd::PushPathClip {
                    path: (**path).clone(),
                    rule: morf_geometry::vector::FillRule::NonZero,
                });
                for sh in shadows.iter().filter(|s| s.inset) {
                    let color = self.resolve_color(&sh.color);
                    for sr in &union_rects {
                        ctx.cmds(is_overlay).push(PaintCmd::Shadow {
                            rect: to_core(*sr),
                            radius: rads,
                            offset: sh.offset,
                            blur: sh.blur,
                            spread: sh.spread,
                            color,
                            inset: true,
                        });
                    }
                }
                ctx.cmds(is_overlay).push(PaintCmd::PopClip);
            } else {
                for sh in shadows.iter().filter(|s| s.inset) {
                    outer_ink.add(rect);
                    ctx.cmds(is_overlay).push(PaintCmd::Shadow {
                        rect,
                        radius: rads,
                        offset: sh.offset,
                        blur: sh.blur,
                        spread: sh.spread,
                        color: self.resolve_color(&sh.color),
                        inset: true,
                    });
                }
            }
        }
        if !clipped_out && el.clip {
            ctx.cmds(is_overlay)
                .push(if let Some(path) = &outline_path {
                    PaintCmd::PushPathClip {
                        path: (**path).clone(),
                        rule: morf_geometry::vector::FillRule::NonZero,
                    }
                } else if rads.iter().any(|&r| r > 0.0) {
                    PaintCmd::PushRoundedClip {
                        rect,
                        radius: rads,
                        squircle_n: ex_opt.and_then(|e| e.squircle_n).unwrap_or(2.0),
                    }
                } else {
                    PaintCmd::PushClip(rect)
                });
        }

        let mut clip_ink = Ink::EMPTY;
        let inner_ink: &mut Ink = if el.clip {
            &mut clip_ink
        } else {
            &mut *outer_ink
        };
        let is_fits = matches!(el.kind, ElKind::Fits);
        if !clipped_out {
            match &mut el.kind {
                ElKind::Text(_) | ElKind::Icon(_) => {
                    inner_ink.open = true;
                    let (text, is_icon) = match &mut el.kind {
                        ElKind::Text(s) => {
                            (if owned { std::mem::take(s) } else { s.clone() }, false)
                        }
                        ElKind::Icon(ch) => (crate::dsl::TextStr::from(*ch), true),
                        _ => unreachable!(),
                    };
                    let size_px = text_size_for(el, self.default_font.as_ref(), &self.theme);
                    let color = el
                        .style
                        .fill
                        .as_ref()
                        .map_or_else(|| self.ink_color(), |f| self.resolve_color(f));
                    let (font, weight) = match if owned {
                        el.rare.as_mut().and_then(|r| r.font.take())
                    } else {
                        None
                    } {
                        Some(f) => (f.face, f.weight),
                        None => el
                            .rare
                            .as_ref()
                            .and_then(|r| r.font.as_ref())
                            .or(self.default_font.as_ref())
                            .map_or((None, 400), |f| (f.face.clone(), f.weight)),
                    };
                    let (axes, align, max_lines, wrap) =
                        el.rare
                            .as_mut()
                            .map_or((Vec::new(), TextAlign::Start, None, false), |r| {
                                (
                                    if owned {
                                        std::mem::take(&mut r.axes)
                                    } else {
                                        r.axes.clone()
                                    },
                                    r.text_align,
                                    if is_icon { None } else { r.max_lines },
                                    !is_icon && r.wrap_text,
                                )
                            });
                    let rot = el.rare.as_deref().and_then(|r| r.rotation);
                    if let Some(angle) = rot
                        && let Some(face) = font.as_deref()
                        && face.units_per_em > 0
                    {
                        if let Some(draw) = rotated_text_draw(
                            rect,
                            text.as_str(),
                            size_px,
                            color,
                            face,
                            weight,
                            &axes,
                            align,
                            angle,
                        ) {
                            ctx.cmds(is_overlay).push(PaintCmd::Draw(draw));
                        }
                    } else {
                        ctx.cmds(is_overlay).push(PaintCmd::Text {
                            rect,
                            text,
                            size_px,
                            color,
                            font,
                            weight,
                            axes,
                            align,
                            max_lines,
                            wrap,
                        });
                    }
                }
                ElKind::Image(image) => {
                    inner_ink.add(rect);
                    let style = crate::image::ImageStyle {
                        filter: ex_opt.and_then(|e| e.image_filter).unwrap_or_default(),
                        tint: ex_opt
                            .and_then(|e| e.image_tint.as_ref())
                            .map_or([1.0; 4], |f| {
                                self.resolve_color(f).to_linear_rgba().to_array()
                            }),
                        fit: ex_opt.and_then(|e| e.image_fit).unwrap_or_default(),
                        radii: rads,
                        nine_slice: ex_opt.and_then(|e| e.image_nine_slice),
                        texel_scale: 1.0,
                        tone_map: None,
                    };
                    let cmds = ctx.cmds(is_overlay);
                    if let Some(b) = direct_blend {
                        cmds.push(PaintCmd::SetBlend(b));
                    }
                    cmds.push(PaintCmd::Image {
                        rect,
                        image: image.clone(),
                        style,
                    });
                    if direct_blend.is_some() {
                        cmds.push(PaintCmd::SetBlend(morf_gpu::BlendMode::SrcOver));
                    }
                }
                ElKind::Canvas(content) => {
                    let cache_sized = ctx.cache_sized;
                    let plane_ctx = self.plane_ctx;
                    let _painting = crate::dsl::PaintingOn::enter(plane_ctx);
                    let rot = el.rare.as_deref().and_then(|r| r.rotation);
                    let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
                    let cmds = ctx.cmds(is_overlay);
                    let mut push_d = |d: Draw| {
                        let d = if let Some(a) = rot {
                            d.rotate_around(cx, cy, a)
                        } else {
                            d
                        };
                        if let Some(b) = d.fast_bounds() {
                            inner_ink.add(to_core(b));
                        }
                        cmds.push(PaintCmd::Draw(d));
                    };
                    match content {
                        CanvasContent::Fixed(draws) => {
                            for d in draws.iter() {
                                push_d(d.transform(1.0, 1.0, rect.x, rect.y));
                            }
                        }
                        CanvasContent::Unit(draws) => {
                            for d in draws.iter() {
                                push_d(d.transform(rect.w, rect.h, rect.x, rect.y));
                            }
                        }
                        CanvasContent::Sized(cb) => {
                            if !owned && cache_sized && rot.is_none() {
                                let b = self.sized.emit(
                                    cb,
                                    rect,
                                    plane_ctx,
                                    cmds,
                                    &mut self.keyed,
                                    is_overlay,
                                );
                                inner_ink.add_shifted(b, 0.0, 0.0);
                            } else {
                                for d in (cb.0)(rect) {
                                    push_d(d);
                                }
                            }
                        }
                        CanvasContent::Keyed(key, cb) => {
                            if let Some(a) = rot {
                                for d in (cb.0)(rect) {
                                    push_d(
                                        d.transform(1.0, 1.0, rect.x, rect.y)
                                            .rotate_around(cx, cy, a),
                                    );
                                }
                            } else {
                                let b =
                                    self.keyed.emit(*key, rect, plane_ctx, cb, cmds, is_overlay);
                                inner_ink.add_shifted(b, rect.x, rect.y);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        let (child_clip, first, parent) = (
            if el.clip {
                Some(eff_clip.map_or(rect, |c| intersect_core(rect, c)))
            } else {
                eff_clip
            },
            laid.first_child as usize,
            el.id.or(parent),
        );
        if is_fits {
            if let Some(idx) = laid.fits_chosen
                && laid.child_count > 0
            {
                self.emit_tree(
                    &mut el.children[idx],
                    owned,
                    first,
                    parent,
                    is_overlay,
                    is_disabled,
                    child_clip,
                    memo_depth,
                    ctx,
                    inner_ink,
                );
            }
        } else {
            for (i, c) in el.children.iter_mut().enumerate() {
                self.emit_tree(
                    c,
                    owned,
                    first + i,
                    parent,
                    is_overlay,
                    is_disabled,
                    child_clip,
                    memo_depth,
                    ctx,
                    inner_ink,
                );
            }
        }
        let no_scrollbar = el.rare.as_deref().is_some_and(|r| r.no_scrollbar);
        if owned {
            crate::dsl::recycle_children(std::mem::take(&mut el.children));
            if let Some(r) = el.rare.take() {
                crate::dsl::recycle_rare(r);
            }
            if let Some(Fill::Paint(p)) = el.style.fill.take() {
                crate::dsl::recycle_paint(p);
            }
            if let Some(e) = el.style.extra.take() {
                crate::dsl::recycle_style_extra(e);
            }
        }

        if !clipped_out && el.scroll && !no_scrollbar {
            if rec && let Some(id) = el.id {
                let t = self.memo_rec.top_mut();
                if !t.scroll_ids.contains(&id) {
                    t.scroll_ids.push(id);
                }
            }
            let pad_top = el.pad[0].max(0.0);
            let pad_left = el.pad[3].max(0.0);
            let inner_w = (rect.w - el.pad[1].max(0.0) - pad_left).max(0.0);
            let inner_h = (rect.h - pad_top - el.pad[2].max(0.0)).max(0.0);
            let show_v = scroll_y && laid.content_h > inner_h + 0.5 && inner_h > 4.0;
            let show_h = scroll_x && laid.content_w > inner_w + 0.5 && inner_w > 4.0;
            let corner = if show_v && show_h {
                SCROLLBAR_HIT_GUTTER
            } else {
                0.0
            };
            let raw_off = el
                .id
                .and_then(|id| self.scroll_offsets.get(&id).copied())
                .unwrap_or(Vec2::ZERO);

            if show_v {
                let track_len = (inner_h - corner).max(0.0);
                if track_len > 4.0 {
                    let max_y = (laid.content_h - inner_h).max(0.0);
                    let sy = raw_off.y.clamp(0.0, max_y);
                    let thumb_h = (track_len * (inner_h / laid.content_h).clamp(0.0, 1.0))
                        .max(SCROLLBAR_MIN_THUMB.min(track_len))
                        .min(track_len);
                    let travel = (track_len - thumb_h).max(0.0);
                    let track_y = rect.y + pad_top;
                    let thumb_y = track_y
                        + if max_y > 0.0 {
                            (sy / max_y).clamp(0.0, 1.0) * travel
                        } else {
                            0.0
                        };
                    let is_drag = el.id.is_some_and(|id| {
                        self.active_scrollbar
                            .is_some_and(|s| s.scroll_id == id && s.axis == Axis::Y)
                    });
                    let is_hov = el
                        .id
                        .is_some_and(|id| self.hovered_scrollbar == Some((id, Axis::Y)));
                    let thick = if is_drag || is_hov {
                        SCROLLBAR_HOVER_THICKNESS
                    } else {
                        SCROLLBAR_VISUAL_THICKNESS
                    };
                    let x = rect.x + rect.w - SCROLLBAR_EDGE_MARGIN - thick;
                    if is_drag || is_hov {
                        let track_vis = Rect {
                            x,
                            y: track_y,
                            w: thick,
                            h: track_len,
                        };
                        inner_ink.add(track_vis);
                        ctx.cmds(is_overlay).push(PaintCmd::Quad {
                            rect: track_vis,
                            radius: [thick * 0.5; 4],
                            squircle_n: 2.0,
                            fill: Some(Paint::Solid(
                                self.colors.ink.with_alpha(0.08).to_linear_rgba().to_array(),
                            )),
                            stroke: None,
                        });
                    }
                    let thumb_color = if is_drag {
                        self.colors.ink.with_alpha(0.80)
                    } else if is_hov {
                        self.colors.ink.with_alpha(0.55)
                    } else {
                        self.colors.dim.with_alpha(0.45)
                    };
                    let tr = Rect {
                        x,
                        y: thumb_y,
                        w: thick,
                        h: thumb_h,
                    };
                    inner_ink.add(tr);
                    ctx.cmds(is_overlay).push(PaintCmd::Quad {
                        rect: tr,
                        radius: [thick * 0.5; 4],
                        squircle_n: 2.0,
                        fill: Some(Paint::Solid(thumb_color.to_linear_rgba().to_array())),
                        stroke: None,
                    });
                    if let Some(id) = el.id {
                        let gutter_w = SCROLLBAR_HIT_GUTTER.min(rect.w);
                        let gutter = Rect {
                            x: rect.x + rect.w - gutter_w,
                            y: track_y,
                            w: gutter_w,
                            h: track_len,
                        };
                        let hit_rect = eff_clip.map_or(gutter, |c| intersect_core(gutter, c));
                        if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                            ctx.hits(is_overlay).push(HitEntry {
                                id: Id::default(),
                                rect: hit_rect,
                                path: None,
                                cursor: Cursor::Pointer,
                                tip: None,
                                disabled: is_disabled,
                                in_overlay: is_overlay,
                                scrollbar: Some(ScrollbarHit {
                                    scroll_id: id,
                                    axis: Axis::Y,
                                    track_start: track_y,
                                    track_len,
                                    thumb_start: thumb_y,
                                    thumb_len: thumb_h,
                                    content_len: laid.content_h,
                                    viewport_len: inner_h,
                                }),
                            });
                        }
                    }
                }
            }

            if show_h {
                let track_len = (inner_w - corner).max(0.0);
                if track_len > 4.0 {
                    let max_x = (laid.content_w - inner_w).max(0.0);
                    let sx = raw_off.x.clamp(0.0, max_x);
                    let thumb_w = (track_len * (inner_w / laid.content_w).clamp(0.0, 1.0))
                        .max(SCROLLBAR_MIN_THUMB.min(track_len))
                        .min(track_len);
                    let travel = (track_len - thumb_w).max(0.0);
                    let track_x = rect.x + pad_left;
                    let thumb_x = track_x
                        + if max_x > 0.0 {
                            (sx / max_x).clamp(0.0, 1.0) * travel
                        } else {
                            0.0
                        };
                    let is_drag = el.id.is_some_and(|id| {
                        self.active_scrollbar
                            .is_some_and(|s| s.scroll_id == id && s.axis == Axis::X)
                    });
                    let is_hov = el
                        .id
                        .is_some_and(|id| self.hovered_scrollbar == Some((id, Axis::X)));
                    let thick = if is_drag || is_hov {
                        SCROLLBAR_HOVER_THICKNESS
                    } else {
                        SCROLLBAR_VISUAL_THICKNESS
                    };
                    let y = rect.y + rect.h - SCROLLBAR_EDGE_MARGIN - thick;
                    if is_drag || is_hov {
                        let track_vis = Rect {
                            x: track_x,
                            y,
                            w: track_len,
                            h: thick,
                        };
                        inner_ink.add(track_vis);
                        ctx.cmds(is_overlay).push(PaintCmd::Quad {
                            rect: track_vis,
                            radius: [thick * 0.5; 4],
                            squircle_n: 2.0,
                            fill: Some(Paint::Solid(
                                self.colors.ink.with_alpha(0.08).to_linear_rgba().to_array(),
                            )),
                            stroke: None,
                        });
                    }
                    let thumb_color = if is_drag {
                        self.colors.ink.with_alpha(0.80)
                    } else if is_hov {
                        self.colors.ink.with_alpha(0.55)
                    } else {
                        self.colors.dim.with_alpha(0.45)
                    };
                    let tr = Rect {
                        x: thumb_x,
                        y,
                        w: thumb_w,
                        h: thick,
                    };
                    inner_ink.add(tr);
                    ctx.cmds(is_overlay).push(PaintCmd::Quad {
                        rect: tr,
                        radius: [thick * 0.5; 4],
                        squircle_n: 2.0,
                        fill: Some(Paint::Solid(thumb_color.to_linear_rgba().to_array())),
                        stroke: None,
                    });
                    if let Some(id) = el.id {
                        let gutter_h = SCROLLBAR_HIT_GUTTER.min(rect.h);
                        let gutter = Rect {
                            x: track_x,
                            y: rect.y + rect.h - gutter_h,
                            w: track_len,
                            h: gutter_h,
                        };
                        let hit_rect = eff_clip.map_or(gutter, |c| intersect_core(gutter, c));
                        if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                            ctx.hits(is_overlay).push(HitEntry {
                                id: Id::default(),
                                rect: hit_rect,
                                path: None,
                                cursor: Cursor::Pointer,
                                tip: None,
                                disabled: is_disabled,
                                in_overlay: is_overlay,
                                scrollbar: Some(ScrollbarHit {
                                    scroll_id: id,
                                    axis: Axis::X,
                                    track_start: track_x,
                                    track_len,
                                    thumb_start: thumb_x,
                                    thumb_len: thumb_w,
                                    content_len: laid.content_w,
                                    viewport_len: inner_w,
                                }),
                            });
                        }
                    }
                }
            }
        }
        if !clipped_out && el.clip {
            ctx.cmds(is_overlay).push(PaintCmd::PopClip);
            clip_ink.clamp_to(rect);
            outer_ink.merge(clip_ink);
        }
        if let Some(b) = late_union_stroke
            && let Some(path) = &outline_path
        {
            use morf_geometry::vector::{BorderAlign, Cap, FillRule, Join, StrokeStyle};
            let cmds = ctx.cmds(is_overlay);
            let mk_stroke = |paint, w: f32| {
                PaintCmd::Draw(Draw::Stroke {
                    path: (**path).clone(),
                    paint,
                    style: StrokeStyle {
                        width: w,
                        cap: Cap::Round,
                        join: Join::Round,
                        miter_limit: 4.0,
                        dash: Vec::new(),
                        dash_offset: 0.0,
                    },
                })
            };
            match b.align {
                BorderAlign::Inside => {
                    cmds.push(PaintCmd::PushPathClip {
                        path: (**path).clone(),
                        rule: FillRule::NonZero,
                    });
                    cmds.push(mk_stroke(b.paint, b.width * 2.0));
                    cmds.push(PaintCmd::PopClip);
                }
                BorderAlign::Center | BorderAlign::Outside => {
                    cmds.push(mk_stroke(b.paint, b.width))
                }
            }
        }
        if has_layer {
            ctx.cmds(is_overlay).push(PaintCmd::PopLayer);
        }
        if let Some(slot) = group_slot {
            let len = ctx.base_cmds.len() - start;
            if len >= 4
                && let Some(bounds) = scoped_ink.rect()
            {
                let hash =
                    hash_group_span(&ctx.base_cmds, &ctx.groups, slot + 1, start, len, bounds);
                ctx.groups[slot] = GroupSpan {
                    start,
                    len,
                    bounds,
                    hash,
                };
            }
            parent_ink.merge(scoped_ink);
        }
    }

    #[inline]
    fn ink_color(&self) -> Color {
        self.colors.ink
    }

    #[inline]
    const fn scoped_accent(&self) -> &morf_theme::Accent {
        self.colors.accent(self.plane_ctx.scope())
    }

    #[inline]
    fn resolve_color(&self, fill: &Fill) -> Color {
        match fill {
            Fill::Color(c) => *c,
            Fill::Paint(p) => match p.as_ref() {
                Paint::Solid(rgba) => Color::from_linear_rgba(morf_theme::LinearRgba::new(
                    rgba[0], rgba[1], rgba[2], rgba[3],
                )),
                Paint::Gradient(_) => self.colors.ink,
            },
            Fill::Role(role) => match role {
                Role::Background => self.colors.plane(Plane::Page),
                Role::Surface | Role::Level(..=1) | Role::Lift(..=1) => {
                    self.colors.plane(Plane::Panel)
                }
                Role::Raised | Role::Level(2) | Role::Lift(2) => self.colors.plane(Plane::Raised),
                Role::Secondary | Role::Tertiary | Role::Level(_) | Role::Lift(_) => {
                    self.colors.plane(Plane::Overlay)
                }
                Role::Field => self.colors.plane(Plane::Well),
                Role::Primary | Role::Accent => self.scoped_accent().fill,
                Role::AccentText => self.scoped_accent().text,
                Role::OnAccent => self.scoped_accent().on,
                Role::AccentWash(n) => self
                    .colors
                    .washed_accent(self.plane_ctx, f32::from(*n) / 255.0),
                Role::Plane => self.colors.plane(self.plane_ctx.plane),
                Role::Wash(n) => self
                    .colors
                    .washed_plane(self.plane_ctx, f32::from(*n) / 255.0),
                Role::Success => self.colors.accent(AccentScope::Positive).fill,
                Role::Warning => self.colors.accent(AccentScope::Warn).fill,
                Role::Danger => self.colors.accent(AccentScope::Danger).fill,
                Role::Ink => self.colors.ink,
                Role::Dim => self.colors.dim,
                Role::Edge => self.colors.edge,
            },
        }
    }

    fn resolve_fill(&self, fill: &Fill, rect: Rect) -> Paint {
        match fill {
            Fill::Paint(p) => p.resolve_in_rect(rect.x, rect.y, rect.w, rect.h),
            _ => Paint::Solid(self.resolve_color(fill).to_linear_rgba().to_array()),
        }
    }

    fn resolve_border(
        &self,
        style: &crate::dsl::Style,
        rect: Rect,
    ) -> Option<morf_geometry::Border> {
        let ex = style.extra.as_deref()?;
        if let Some(ramp) = &ex.border_ramp {
            let (s0, s1) = (ramp.start.clamp(0.0, 1.0), ramp.end.clamp(0.0, 1.0));
            let paint = Paint::Gradient(morf_geometry::Gradient::linear(
                morf_geometry::Point::new(rect.x + rect.w * s0, rect.y),
                morf_geometry::Point::new(rect.x + rect.w * s1, rect.y),
                [
                    morf_geometry::ColorStop {
                        offset: 0.0,
                        rgba: self.resolve_color(&ramp.from.0).to_linear_rgba().to_array(),
                    },
                    morf_geometry::ColorStop {
                        offset: 1.0,
                        rgba: self.resolve_color(&ramp.to.0).to_linear_rgba().to_array(),
                    },
                ],
            ));
            return Some(morf_geometry::Border {
                paint,
                width: ramp.from.1.max(ramp.to.1),
                align: ramp.align,
            });
        }
        ex.stroke.as_ref().map(|s| morf_geometry::Border {
            paint: self.resolve_fill(s, rect),
            width: ex.stroke_width.unwrap_or(1.0),
            align: ex.border_align.unwrap_or_default(),
        })
    }

    pub fn edit(&self, id: impl Into<Id>) -> Option<Edit> {
        let t = id.into();
        self.edits
            .iter()
            .rev()
            .find(|(k, _)| *k == t)
            .map(|(_, e)| *e)
    }
    pub fn edits(&self) -> &[(Id, Edit)] {
        &self.edits
    }
    pub fn close(&mut self) -> Vec<(Id, Edit)> {
        if let Some(id) = self.active.take() {
            self.edits.push((id, Edit::End));
        }
        (
            self.hovered,
            self.focused,
            self.focus_visible,
            self.active_scrollbar,
            self.hovered_scrollbar,
        ) = (None, None, false, None, None);
        self.held_by = [None; 2];
        self.last_click = None;
        (self.grip_drag, self.pending_host_resize) = (None, None);
        self.edits.clone()
    }
    pub fn cancel(&mut self) {
        self.gesture.cancel();
        self.held_keys.clear();
        (self.focused, self.focus_visible) = (None, false);
        self.held_by = [None; 2];
        self.last_click = None;
        (self.grip_drag, self.pending_host_resize) = (None, None);
        let act_sb = self.active_scrollbar.take();
        let hov_sb = self.hovered_scrollbar.take();
        if act_sb.is_some() || hov_sb.is_some() {
            let aid = act_sb.map(|s| s.scroll_id);
            let hid = hov_sb.map(|(id, _)| id);
            if let Some(id) = aid {
                *self.scroll_gens.entry(id).or_insert(0) += 1;
            }
            if let Some(id) = hid
                && Some(id) != aid
            {
                *self.scroll_gens.entry(id).or_insert(0) += 1;
            }
            self.scroll_gen += 1;
        }
        if let Some(id) = self.active.take() {
            self.edits.push((id, Edit::End));
        }
    }
    pub fn scene(&self) -> &ResolvedScene {
        &self.last_scene
    }
    /// Where the last frame spent its time ([`FrameStages`]).
    #[must_use]
    pub const fn stages(&self) -> FrameStages {
        self.stages
    }
    /// Take this frame's typed text (keys and IME commits) when `id` holds the focus. Exactly once.
    pub fn take_text(&mut self, id: impl Into<Id>) -> Option<String> {
        (self.focused == Some(id.into()) && !self.text_buf.is_empty())
            .then(|| std::mem::take(&mut self.text_buf))
    }
    /// Take this frame's paste (the host's paste event). Exactly once.
    #[inline]
    pub fn take_paste(&mut self) -> Option<String> {
        self.paste_text.take()
    }
    /// The clipboard text the host offered with this frame's input, for Ctrl/Cmd+V.
    #[inline]
    pub fn clipboard_in(&self) -> Option<String> {
        self.input_clipboard.clone()
    }
    /// This frame's IME events.
    #[inline]
    pub fn ime(&self) -> &[Ime] {
        &self.last_ime
    }
}

#[inline]
fn rect_contains(r: Rect, p: Vec2) -> bool {
    p.x >= r.x && p.y >= r.y && p.x <= r.x + r.w && p.y <= r.y + r.h
}
#[inline]
fn resolve_radii(rad: Option<Radius>, rect: Rect) -> [f32; 4] {
    match rad {
        None => [0.0; 4],
        Some(Radius::Px(v)) => [v; 4],
        Some(Radius::Pill) => [rect.w.min(rect.h) * 0.5; 4],
        Some(Radius::Corners(c)) => c,
    }
}

pub fn popover(_ui: &mut Ui, id: impl Into<Id>, open: bool, content: impl IntoEl) -> El {
    if open {
        col([content.into_el()])
            .id(id)
            .fill(Role::Raised)
            .radius(8.0)
            .overlay()
    } else {
        El::empty().overlay()
    }
}

#[derive(Default)]
struct DialogState {
    was_open: bool,
}

pub fn dialog(
    ui: &mut Ui,
    id: impl Into<Id>,
    title: impl Into<String>,
    open: bool,
    content: impl IntoEl,
) -> El {
    let id = id.into();
    let (key, esc) = (id, ui.keys().iter().any(|k| k.key == Key::Escape));
    let scrim_id = key.join("scrim");
    let scrim_clicked = ui.clicked(scrim_id);
    let dismissed = {
        let st = ui.local::<DialogState>(key);
        let d = open && st.was_open && (scrim_clicked || esc);
        st.was_open = open && !d;
        d
    };
    if dismissed {
        ui.dismissed_dialogs.push(key);
    }
    if open && !dismissed {
        let card = col([body(title), content.into_el()])
            .id(id)
            .fill(Role::Raised)
            .radius(10.0)
            .gap(SpacingToken::M)
            .pad(SpacingToken::L)
            .center();
        stack([
            block(Len::Fill, Len::Fill)
                .id(scrim_id)
                .fill(Color::from_rgba8(0, 0, 0, 150)),
            card,
        ])
        .full()
        .center()
        .overlay()
    } else {
        El::empty().overlay()
    }
}
struct EmitCtx<'a> {
    cache_sized: bool,
    nodes: &'a [LayoutNode],
    base_cmds: Vec<PaintCmd>,
    overlay_cmds: Vec<PaintCmd>,
    base_hits: Vec<HitEntry>,
    overlay_hits: Vec<HitEntry>,
    groups: Vec<GroupSpan>,
}
impl EmitCtx<'_> {
    #[inline]
    fn cmds(&mut self, ov: bool) -> &mut Vec<PaintCmd> {
        if ov {
            &mut self.overlay_cmds
        } else {
            &mut self.base_cmds
        }
    }
    #[inline]
    fn hits(&mut self, ov: bool) -> &mut Vec<HitEntry> {
        if ov {
            &mut self.overlay_hits
        } else {
            &mut self.base_hits
        }
    }
}

#[derive(Clone, Copy)]
struct Ink {
    b: [f32; 4],
    open: bool,
}
impl Default for Ink {
    fn default() -> Self {
        Self::EMPTY
    }
}
impl Ink {
    const EMPTY: Self = Self {
        b: [
            f32::INFINITY,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NEG_INFINITY,
        ],
        open: false,
    };
    #[inline]
    fn add(&mut self, r: Rect) {
        self.b = [
            self.b[0].min(r.x),
            self.b[1].min(r.y),
            self.b[2].max(r.x + r.w),
            self.b[3].max(r.y + r.h),
        ];
    }
    #[inline]
    fn add_shifted(&mut self, b: [f32; 4], dx: f32, dy: f32) {
        self.b = [
            self.b[0].min(b[0] + dx),
            self.b[1].min(b[1] + dy),
            self.b[2].max(b[2] + dx),
            self.b[3].max(b[3] + dy),
        ];
    }
    #[inline]
    fn merge(&mut self, o: Self) {
        self.open |= o.open;
        self.b = [
            self.b[0].min(o.b[0]),
            self.b[1].min(o.b[1]),
            self.b[2].max(o.b[2]),
            self.b[3].max(o.b[3]),
        ];
    }
    #[inline]
    fn clamp_to(&mut self, r: Rect) {
        if self.open {
            (self.open, self.b) = (false, [r.x, r.y, r.x + r.w, r.y + r.h]);
            return;
        }
        let (x0, y0, x1, y1) = (
            self.b[0].max(r.x),
            self.b[1].max(r.y),
            self.b[2].min(r.x + r.w),
            self.b[3].min(r.y + r.h),
        );
        self.b = if x1 > x0 && y1 > y0 {
            [x0, y0, x1, y1]
        } else {
            Self::EMPTY.b
        };
    }
    #[inline]
    fn rect(self) -> Option<Rect> {
        (!self.open
            && self.b[0].is_finite()
            && self.b[1].is_finite()
            && self.b[2].is_finite()
            && self.b[3].is_finite()
            && self.b[2] >= self.b[0]
            && self.b[3] >= self.b[1])
            .then(|| Rect {
                x: self.b[0],
                y: self.b[1],
                w: self.b[2] - self.b[0],
                h: self.b[3] - self.b[1],
            })
    }
}
#[inline]
fn grow_core_rect(r: Rect, p: f32) -> Rect {
    Rect {
        x: r.x - p,
        y: r.y - p,
        w: r.w + 2.0 * p,
        h: r.h + 2.0 * p,
    }
}

fn collect_watched_rects(
    el: &El,
    node_idx: usize,
    memos: &MemoStore,
    nodes: &[LayoutNode],
    watched: &[(Id, Option<Rect>)],
    found: &mut [Option<Rect>],
) {
    let el = memos.resolve(el);
    let Some(&laid) = nodes.get(node_idx) else {
        return;
    };
    if let Some(id) = el.id {
        for (i, &(wid, _)) in watched.iter().enumerate() {
            if wid == id {
                found[i] = Some(laid.rect);
            }
        }
    }
    let first = laid.first_child as usize;
    if matches!(el.kind, ElKind::Fits) {
        if let Some(idx) = laid.fits_chosen
            && laid.child_count > 0
        {
            collect_watched_rects(&el.children[idx], first, memos, nodes, watched, found);
        }
    } else {
        for (i, c) in el.children.iter().enumerate() {
            collect_watched_rects(c, first + i, memos, nodes, watched, found);
        }
    }
}

fn collect_union_rects(
    el: &El,
    node_idx: usize,
    memos: &MemoStore,
    nodes: &[crate::layout_el::LayoutNode],
    out: &mut Vec<morf_geometry::Rect>,
) {
    let first = nodes[node_idx].first_child as usize;
    for (i, c) in el.children.iter().enumerate() {
        let mc = memos.resolve(c);
        if mc.overlay {
            continue;
        }
        let idx = first + i;
        if idx >= nodes.len() {
            continue;
        }
        let cr = nodes[idx].rect;
        if cr.w <= 0.0 || cr.h <= 0.0 {
            continue;
        }
        if mc.rare.as_deref().is_some_and(|r| r.union_weld) && !mc.children.is_empty() {
            collect_union_rects(mc, idx, memos, nodes, out);
        } else {
            out.push(morf_geometry::Rect {
                x: cr.x,
                y: cr.y,
                w: cr.w,
                h: cr.h,
            });
        }
    }
}
#[expect(
    clippy::too_many_arguments,
    reason = "mirrors PaintCmd::Text fields plus rotation angle"
)]
fn rotated_text_draw(
    rect: Rect,
    text: &str,
    size_px: f32,
    color: Color,
    face: &morf_font::FontFace,
    weight: u16,
    axes: &[([u8; 4], f32)],
    align: TextAlign,
    angle: f32,
) -> Option<Draw> {
    use morf_geometry::Point;
    use morf_geometry::vector::{FillRule, Path};
    if text.is_empty() || !size_px.is_finite() || size_px <= 0.0 || face.units_per_em == 0 {
        return None;
    }
    let (mut axis_buf, mut axis_len) = ([("", 0.0f32); 4], 0usize);
    for (tag, val) in axes {
        if axis_len < 4
            && let Ok(t) = std::str::from_utf8(tag)
        {
            axis_buf[axis_len] = (t, *val);
            axis_len += 1;
        }
    }
    if weight != 400 && axis_len < 4 && !axis_buf[..axis_len].iter().any(|(t, _)| *t == "wght") {
        axis_buf[axis_len] = ("wght", f32::from(weight));
        axis_len += 1;
    }
    let axis_pairs = &axis_buf[..axis_len];
    let shaped = face.shape_text_with_fallbacks(text, size_px, axis_pairs);
    if shaped.is_empty() {
        return None;
    }
    let adv = shaped.last().map_or(0.0, |(_, g)| g.x_offset + g.x_advance);
    let sc0 = size_px / f32::from(face.units_per_em);
    let glyph_h = (f32::from(face.ascent) - f32::from(face.descent)) * sc0;
    let top_y = if rect.h > 0.0 {
        rect.y + (rect.h - glyph_h) * 0.5
    } else {
        rect.y
    };
    let lx = rect.x
        + match align {
            TextAlign::Start => 0.0,
            TextAlign::Center => ((rect.w - adv) * 0.5).max(0.0),
            TextAlign::End => (rect.w - adv).max(0.0),
        };
    let by = top_y + f32::from(face.ascent.max(0)) * sc0;
    let mut path = Path::new();
    for (fi, g) in &shaped {
        let gface = face.face_at(*fi);
        if gface.units_per_em == 0 {
            continue;
        }
        let gsc = size_px / f32::from(gface.units_per_em);
        let Ok(outline) = gface.outline_glyph_with_axes(g.glyph_id, axis_pairs) else {
            continue;
        };
        let ox = lx + g.x_offset;
        for c in &outline.contours {
            let at = |p: morf_font::Point| Point::new(ox + p.x * gsc, by - p.y * gsc);
            path.move_to(at(c.start));
            for seg in &c.segments {
                match *seg {
                    morf_font::Segment::Line { to } => {
                        path.line_to(at(to));
                    }
                    morf_font::Segment::Quad { ctrl, to } => {
                        path.quad_to(at(ctrl), at(to));
                    }
                }
            }
            path.close();
        }
    }
    let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
    Some(Draw::Fill {
        path: path.rotate_around(cx, cy, angle),
        paint: Paint::Solid(color.to_linear_rgba().to_array()),
        rule: FillRule::NonZero,
    })
}

impl Ui {
    fn apply_layout_springs(
        &mut self,
        root: &El,
        nodes: &mut [crate::layout_el::LayoutNode],
    ) -> bool {
        if nodes.is_empty() {
            return false;
        }
        let dt = self.last_dt.clamp(0.0, 0.05);
        let motion_on = self.motion != MotionPolicy::Off;
        let mut any_moving = false;
        let memos = &self.memos;
        let springs = &mut self.layout_springs;
        fn shift_subtree(nodes: &mut [crate::layout_el::LayoutNode], idx: usize, dx: f32, dy: f32) {
            let n = nodes[idx];
            nodes[idx].rect.x += dx;
            nodes[idx].rect.y += dy;
            let first = n.first_child as usize;
            let count = n.child_count as usize;
            for i in 0..count {
                if first + i < nodes.len() {
                    shift_subtree(nodes, first + i, dx, dy);
                }
            }
        }
        #[expect(
            clippy::too_many_arguments,
            reason = "internal tree walk borrows disjoint Ui fields"
        )]
        fn walk_springs(
            el: &El,
            idx: usize,
            memos: &MemoStore,
            nodes: &mut [crate::layout_el::LayoutNode],
            springs: &mut FastMap<Id, LayoutSpringState>,
            dt: f32,
            motion_on: bool,
            any_moving: &mut bool,
        ) {
            let el = memos.resolve(el);
            if idx >= nodes.len() {
                return;
            }
            if let Some(id) = el.id
                && let Some((period_s, damping)) = el.rare.as_deref().and_then(|r| r.layout_spring)
            {
                let target = [nodes[idx].rect.x, nodes[idx].rect.y];
                if !motion_on {
                    springs.insert(
                        id,
                        LayoutSpringState {
                            target,
                            offset: [0.0; 2],
                            vel: [0.0; 2],
                        },
                    );
                } else {
                    let st = springs.entry(id).or_insert(LayoutSpringState {
                        target,
                        offset: [0.0; 2],
                        vel: [0.0; 2],
                    });
                    let jump_x = st.target[0] - target[0];
                    let jump_y = st.target[1] - target[1];
                    if jump_x.abs() > 0.01 || jump_y.abs() > 0.01 {
                        st.offset[0] += jump_x;
                        st.offset[1] += jump_y;
                        st.target = target;
                    }
                    if st.offset[0].abs() > 0.25
                        || st.offset[1].abs() > 0.25
                        || st.vel[0].abs() > 0.5
                        || st.vel[1].abs() > 0.5
                    {
                        let omega = std::f32::consts::TAU / period_s.max(0.01);
                        let zeta = damping.clamp(0.1, 4.0);
                        for axis in 0..2 {
                            let acc = -omega * omega * st.offset[axis]
                                - 2.0 * zeta * omega * st.vel[axis];
                            st.vel[axis] += acc * dt;
                            st.offset[axis] += st.vel[axis] * dt;
                        }
                        if st.offset[0].abs() <= 0.25
                            && st.offset[1].abs() <= 0.25
                            && st.vel[0].abs() <= 0.5
                            && st.vel[1].abs() <= 0.5
                        {
                            st.offset = [0.0; 2];
                            st.vel = [0.0; 2];
                        } else {
                            shift_subtree(nodes, idx, st.offset[0], st.offset[1]);
                            *any_moving = true;
                        }
                    }
                }
            }
            let first = nodes[idx].first_child as usize;
            for (i, c) in el.children.iter().enumerate() {
                if first + i < nodes.len() {
                    walk_springs(
                        c,
                        first + i,
                        memos,
                        nodes,
                        springs,
                        dt,
                        motion_on,
                        any_moving,
                    );
                }
            }
        }
        walk_springs(
            root,
            0,
            memos,
            nodes,
            springs,
            dt,
            motion_on,
            &mut any_moving,
        );
        any_moving
    }
}
