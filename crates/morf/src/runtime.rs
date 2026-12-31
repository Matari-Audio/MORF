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
    A11y, A11yRole, CanvasContent, CanvasKey, Cursor, El, ElKind, FastMap, Fill, Font, Id, IntoEl,
    Len, Radius, Role, SpacingToken, TextAlign, block, body, col, f32_bits, measure_text_with_face,
    stack,
};
use crate::layout_el::{
    LayoutScratch, env_text_key, layout_slots, memo_has_scroll_key, text_size_for,
};
use crate::renderer::{
    GroupSpan, PaintCmd, ResolvedScene, hash_group_span, intersect_core, to_core,
};
use crate::slot_tree::{
    DirtyFlags, EmitBuffers, EmitShift, MemoKeyedSpan, ReconcileEnv, SlotId, SlotStats, SlotTree,
};
use crate::ux::{DEFAULT_TOOLTIP_DELAY_SECS, TooltipController};

pub use morf_core::{
    ClipboardImage, ClipboardImageDelivery, ClipboardImageFormat, ClipboardImageOutcome,
    ClipboardImageRequest, ClipboardImageRequestId, DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES,
};
pub use morf_interact::{
    Ancestry, Axis, Button, Buttons, DRAG_THRESHOLD, Edit, FINE_DRAG, FileDrag, Gesture, Ime,
    Input, InputState, Key, KeyEvent, KeyPress, Mods, OutboundDragEvent, OutboundDragOutcome,
    PhysicalKey, PointerInput, Vec2,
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
    /// `true` iff the view called [`Ui::request_clipboard`] during this frame and expects
    /// the host to read the OS clipboard and deliver it on the next frame.
    pub request_clipboard: bool,
    /// Explicit, user-initiated clipboard image read request queued by [`Ui::request_clipboard_image`]
    /// during this frame.
    pub request_clipboard_image: Option<ClipboardImageRequest>,
    pub ime: Option<(Vec2, Size)>,
    pub file_drag: Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(crate) struct ScrollBounds {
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

#[inline]
fn axis_get(v: Vec2, axis: Axis) -> f32 {
    match axis {
        Axis::X => v.x,
        Axis::Y => v.y,
    }
}

#[inline]
fn axis_mut(v: &mut Vec2, axis: Axis) -> &mut f32 {
    match axis {
        Axis::X => &mut v.x,
        Axis::Y => &mut v.y,
    }
}

#[inline]
fn consume_scroll_axis(cur: &mut f32, rem: &mut f32, max: f32) -> bool {
    if rem.abs() <= 1e-4 || max <= 0.0 {
        return false;
    }
    let prev = cur.clamp(0.0, max);
    let next = (prev + *rem).clamp(0.0, max);
    let consumed = next - prev;
    if consumed.abs() <= 1e-4 {
        return false;
    }
    *cur = next;
    *rem -= consumed;
    true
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

/// One control as a screen reader sees it. See [`Ui::access_nodes`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AccessNode<'a> {
    pub id: Id,
    /// Index of the enclosing control in the same list.
    pub parent: Option<usize>,
    pub rect: Rect,
    pub a11y: &'a A11y,
    pub focusable: bool,
    pub disabled: bool,
}

/// One enabled, pointer-reachable interactive control in the current frame.
///
/// Returned topmost-first by [`Ui::hit_targets`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitTarget {
    pub id: Id,
    pub at: Vec2,
    pub rect: Rect,
    pub in_overlay: bool,
    pub scrolls: bool,
}

/// Result of probing the topmost primary-button hit entry at a layout coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrimaryHitProbe {
    pub id: Id,
    pub interactive: bool,
    pub disabled: bool,
    /// True when the control declares an already-selected/checked idempotent state
    /// (`Tab`, `Radio`, or `Option` with a selected/checked value), so clicking it again is an
    /// intentional no-op rather than a dead click.
    pub already_selected: bool,
    /// Resting visual/a11y content hash of this hit entry's emitted commands.
    pub visual_hash: u64,
}

#[derive(Debug, Clone)]
pub(crate) struct HitEntry {
    id: Id,
    rect: Rect,
    path: Option<std::sync::Arc<morf_geometry::vector::Path>>,
    cursor: Cursor,
    tip: Option<std::sync::Arc<str>>,
    disabled: bool,
    already_selected: bool,
    visual_hash: u64,
    overlay_order: u32,
    scrollbar: Option<ScrollbarHit>,
    capture_buttons: Option<Buttons>,
    pass_through_buttons: Buttons,
    /// Focusable, or has its own cursor or button mask: keeps the pointer from its parents.
    takes_input: bool,
}

#[derive(Debug, Clone, Copy)]
struct OverlayRect {
    rect: Rect,
    pass_through_buttons: Buttons,
    order: u32,
}

#[inline]
const fn button_slot(b: Button) -> usize {
    match b {
        Button::Primary => 0,
        Button::Secondary => 1,
        Button::Middle => 2,
    }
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

/// One frame's hit entries, indexed for many probes. Answers exactly what [`Ui::hit_at`] and
/// [`Ui::receiver`] answer, without walking every entry's full record per probe.
struct HitIndex<'a> {
    ui: &'a Ui,
    /// Entries a probe can land on, topmost first, with the fields that reject most of them inline.
    reachable: Vec<(Rect, u32, &'a HitEntry)>,
    topmost: FastMap<Id, &'a HitEntry>,
}

impl<'a> HitIndex<'a> {
    fn new(ui: &'a Ui) -> Self {
        let reachable = ui
            .hit_entries
            .iter()
            .rev()
            .filter(|e| !e.disabled && (e.id.is_named() || e.scrollbar.is_some()))
            .map(|e| (e.rect, e.overlay_order, e))
            .collect();
        // Later entries paint over earlier ones, so the last insert per id is the topmost.
        let topmost = ui.hit_entries.iter().map(|e| (e.id, e)).collect();
        Self {
            ui,
            reachable,
            topmost,
        }
    }
    fn hit_at(&self, p: Vec2) -> Option<&'a HitEntry> {
        let min_order = self.ui.top_overlay_order(p, None);
        self.reachable
            .iter()
            .find(|(rect, order, e)| {
                *order >= min_order && rect_contains(*rect, p) && e.contains(p)
            })
            .map(|&(_, _, e)| e)
    }
    fn receiver(&self, hit: &'a HitEntry) -> &'a HitEntry {
        self.ui
            .receiver_by(hit, |id| self.topmost.get(&id).copied())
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
    /// Ids whose pointer state the view has asked for. A press on any other id goes to the
    /// nearest listening parent.
    listening: std::cell::RefCell<std::collections::HashSet<Id, crate::dsl::FastBuildHasher>>,
    hovered: Option<Id>,
    /// The exact element under the pointer. Drops start here and walk up, so a target that is
    /// first asked about on the drop frame still gets it.
    pointed: Option<Id>,
    active: Option<Id>,
    active_button: Option<Button>,
    default_capture_buttons: Buttons,
    held_by: [Option<Id>; 3],
    press_at: Option<Vec2>,
    focus_visible: bool,
    ancestry: Ancestry,
    gesture: Gesture,
    press_pos: Option<Vec2>,
    focused: Option<Id>,
    focus_order: Vec<Id>,
    focus_traps: Vec<Id>,
    pending_focus_traps: Vec<Id>,
    text_input_ids: Vec<(Id, bool)>,
    pending_ime_rect: Option<(Id, Rect)>,
    frame_ime_rect: Option<(Id, Rect)>,
    last_pointer: Option<Vec2>,
    last_buttons: Buttons,
    last_click: Option<LastClick>,
    last_mods: Mods,
    last_keys: Vec<KeyPress>,
    last_key_events: Vec<KeyEvent>,
    last_keys_up: Vec<Key>,
    last_keys_up_codes: Vec<PhysicalKey>,
    held_keys: Vec<Key>,
    held_physical_keys: Vec<PhysicalKey>,
    last_wheel: Vec2,
    last_wheel_raw: Vec2,
    wheel_consumed_by_scroll: bool,
    last_wheel_momentum: bool,
    last_wheel_inverted: bool,
    last_ime: Vec<Ime>,
    clipboard_write_seq: u64,
    pending_clipboard_write_result: Option<bool>,
    clipboard_write_result: Option<bool>,
    pending_clipboard: Option<String>,
    frame_clipboard_out: Option<String>,
    pending_clipboard_request: bool,
    frame_clipboard_request: bool,
    clipboard_image_req_seq: u64,
    active_clipboard_image_request: Option<ClipboardImageRequestId>,
    pending_clipboard_image_request: Option<ClipboardImageRequest>,
    frame_clipboard_image_request: Option<ClipboardImageRequest>,
    pending_clipboard_image_delivery: Option<ClipboardImageDelivery>,
    paste_text: Option<String>,
    input_clipboard: Option<String>,
    input_clipboard_ready: bool,
    input_clipboard_image: Option<ClipboardImageDelivery>,
    colors: ColorTokens,
    /// The plane and accent the element being emitted sits on.
    plane_ctx: PlaneContext,
    slots: SlotTree,
    layout_scratch: LayoutScratch,
    rects: FastMap<Id, Rect>,
    surface_flags: FastMap<Id, u8>,
    disabled_ids: Vec<Id>,
    hit_entries: Vec<HitEntry>,
    overlay_rects: Vec<OverlayRect>,
    scratch_overlay: OverlayLayer,
    scratch_overlay_pool: Vec<OverlayLayer>,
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
    text_edit_consumed: std::cell::Cell<bool>,
    tooltip_ctrl: TooltipController,
    tooltip_deadline_s: Option<f64>,
    tooltip_last_clock_s: f64,
    active_tooltip: Option<(String, Vec2)>,
    motion: MotionPolicy,
    system_reduced_motion: bool,
    system_high_contrast: bool,
    tip_policy: TipPolicy,
    animating_requested: bool,
    accessibility: bool,
    last_scene: ResolvedScene,
    keyed: KeyedCanvases,
    sized: SizedCanvases,
    memos: MemoStore,
    layout_gen: u64,
    theme_gen: u64,
    scroll_gen: u64,
    scroll_gens: FastMap<Id, u64>,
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
    prev_frame_viewport: Option<Size>,
    viewport_changed_this_frame: bool,
    rect_read_stale_after_resize: bool,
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
    root_slot: SlotId,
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
    /// Advances the frame clock and periodically evicts drawings unused for [`KEYED_KEEP_FRAMES`].
    fn begin_frame(&mut self) {
        self.frame += 1;
        if self.frame.is_multiple_of(KEYED_KEEP_FRAMES) {
            let f = self.frame;
            self.map.retain(|_, e| f - e.used < KEYED_KEEP_FRAMES);
        }
    }
    fn emit(
        &mut self,
        key: u64,
        rect: Rect,
        plane_ctx: PlaneContext,
        cb: &crate::dsl::SizedCanvas,
        cmds: &mut Vec<PaintCmd>,
    ) -> ([f32; 4], u64) {
        let (cache_key, frame) = (
            CanvasKey::new(key)
                .f32(rect.w)
                .f32(rect.h)
                .u64(plane_ctx.key())
                .finish(),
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
        (e.bounds, e.drawing)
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
    ) -> ([f32; 4], u64) {
        let (ptr, rb) = (
            Arc::as_ptr(&cb.0) as *const () as usize,
            [
                f32_bits(rect.x),
                f32_bits(rect.y),
                f32_bits(rect.w),
                f32_bits(rect.h),
            ],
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
        (bounds, drawing)
    }
}

/// Retained `El`-build cache for [`Ui::memo`] and [`crate::dsl::MemoToken::memo`].
/// Layout and display-list retention are owned uniformly by [`SlotTree`].
pub(crate) struct MemoStore {
    ui_id: u64,
    entries: FastMap<u64, crate::dsl::MemoSlot>,
    /// Temporarily swapped in from thread-local `MEMO_SHARED` during `finish_layout_and_paint_inner`.
    shared: FastMap<(u64, u64), crate::dsl::MemoSlot>,
    /// Cold cross-`Ui` cloned elements (when a tree built with one `Ui` is cloned and framed on another `Ui`).
    cross_els: FastMap<(u64, u64), El>,
    /// Memo slots marked dirty during this frame's `sync_tree`, cleared once reconciled into `SlotTree`.
    dirty_keys: Vec<(u64, u64)>,
    frame: u64,
}
impl Default for MemoStore {
    fn default() -> Self {
        static NEXT_UI_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            ui_id: NEXT_UI_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            entries: FastMap::default(),
            shared: FastMap::default(),
            cross_els: FastMap::default(),
            dirty_keys: Vec::new(),
            frame: 1,
        }
    }
}
#[derive(Default)]
struct LayoutReads {
    any_global: bool,
    rects: Vec<(Id, Option<Rect>)>,
    scratch: Vec<Option<Rect>>,
}

#[inline]
pub(crate) fn rect_bits(r: Option<Rect>) -> Option<[u32; 4]> {
    r.map(|r| [f32_bits(r.x), f32_bits(r.y), f32_bits(r.w), f32_bits(r.h)])
}

impl MemoStore {
    #[inline]
    pub(crate) fn owns(&self, uid: u64) -> bool {
        uid == 0 || uid == self.ui_id
    }
    #[inline]
    pub(crate) fn slot(&self, uid: u64, id: u64) -> Option<&crate::dsl::MemoSlot> {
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

    /// Synchronizes chained outer modifiers on memo wrappers and records dirty slots for reconciliation.
    fn sync_tree(&mut self, el: &El) {
        self.dirty_keys.clear();
        self.sync_tree_inner(el, false);
    }
    fn sync_tree_inner(&mut self, el: &El, parent_hit: bool) {
        if let ElKind::Memo(uid, id) = el.kind {
            if self.owns(uid) {
                let (cur, key) = (self.frame, (uid, id));
                let (is_dirty, child_hit) = self.slot_mut(uid, id).map_or((false, false), |m| {
                    if parent_hit && m.built_frame < cur {
                        (m.built_frame, m.dirty) = (cur, false);
                    }
                    sync_slot_outer(m, el);
                    (m.dirty, !m.dirty)
                });
                if is_dirty {
                    self.dirty_keys.push(key);
                }
                if is_dirty && let Some(m) = self.take_slot(uid, id) {
                    if matches!(m.el.kind, ElKind::Memo(_, _)) {
                        self.sync_tree_inner(&m.el, child_hit);
                    } else {
                        for c in &m.el.children {
                            self.sync_tree_inner(c, child_hit);
                        }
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

    /// Clears `dirty` on memos reconciled into [`SlotTree`] this frame.
    fn clear_dirty_flags(&mut self) {
        let keys = std::mem::take(&mut self.dirty_keys);
        for (uid, id) in keys {
            if let Some(m) = self.slot_mut(uid, id) {
                m.dirty = false;
            }
        }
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
            let keep = |m: &mut crate::dsl::MemoSlot| {
                if f - m.built_frame < KEYED_KEEP_FRAMES {
                    return true;
                }
                crate::dsl::recycle_el(std::mem::replace(&mut m.el, El::empty()));
                false
            };
            self.entries.retain(|_, m| keep(m));
            self.shared.retain(|&(u, _), m| u != uid || keep(m));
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

fn sync_slot_outer(m: &mut crate::dsl::MemoSlot, outer: &El) {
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
        m.has_scroll_key = memo_has_scroll_key(&m.el);
    }
}

impl std::fmt::Debug for Ui {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ui")
            .field("viewport", &self.viewport)
            .field("hovered", &self.hovered)
            .field("active", &self.active)
            .field("active_button", &self.active_button)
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
            slots: SlotTree::default(),
            layout_scratch: LayoutScratch::default(),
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
            pointed: None,
            active: None,
            active_button: None,
            default_capture_buttons: Buttons::PRIMARY,
            held_by: [None; 3],
            press_at: None,
            focus_visible: false,
            ancestry: Ancestry::default(),
            gesture: Gesture::default(),
            press_pos: None,
            focused: None,
            focus_order: Vec::new(),
            focus_traps: Vec::new(),
            pending_focus_traps: Vec::new(),
            text_input_ids: Vec::new(),
            pending_ime_rect: None,
            frame_ime_rect: None,
            last_pointer: None,
            last_buttons: Buttons::default(),
            last_click: None,
            last_mods: Mods::default(),
            last_keys: Vec::new(),
            last_key_events: Vec::new(),
            last_keys_up: Vec::new(),
            last_keys_up_codes: Vec::new(),
            held_keys: Vec::new(),
            held_physical_keys: Vec::new(),
            last_wheel: Vec2::ZERO,
            last_wheel_raw: Vec2::ZERO,
            wheel_consumed_by_scroll: false,
            last_wheel_momentum: false,
            last_wheel_inverted: false,
            last_ime: Vec::new(),
            clipboard_write_seq: 0,
            pending_clipboard_write_result: None,
            clipboard_write_result: None,
            pending_clipboard: None,
            frame_clipboard_out: None,
            pending_clipboard_request: false,
            frame_clipboard_request: false,
            clipboard_image_req_seq: 0,
            active_clipboard_image_request: None,
            pending_clipboard_image_request: None,
            frame_clipboard_image_request: None,
            pending_clipboard_image_delivery: None,
            paste_text: None,
            input_clipboard: None,
            input_clipboard_ready: false,
            input_clipboard_image: None,
            rects: FastMap::default(),
            surface_flags: FastMap::default(),
            disabled_ids: Vec::new(),
            listening: std::cell::RefCell::default(),
            hit_entries: Vec::new(),
            overlay_rects: Vec::new(),
            scratch_overlay: OverlayLayer::default(),
            scratch_overlay_pool: Vec::new(),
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
            text_edit_consumed: std::cell::Cell::new(false),
            tooltip_ctrl: TooltipController::new(),
            tooltip_deadline_s: None,
            tooltip_last_clock_s: 0.0,
            active_tooltip: None,
            motion: MotionPolicy::Full,
            system_reduced_motion: false,
            system_high_contrast: false,
            tip_policy: TipPolicy::Default,
            animating_requested: false,
            accessibility: false,
            last_scene: ResolvedScene::default(),
            keyed: KeyedCanvases::default(),
            sized: SizedCanvases::default(),
            memos: MemoStore::default(),
            layout_gen: 0,
            theme_gen: 0,
            scroll_gen: 0,
            scroll_gens: FastMap::default(),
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
            prev_frame_viewport: None,
            viewport_changed_this_frame: false,
            rect_read_stale_after_resize: false,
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
        let colors = if self.system_high_contrast {
            colors.high_contrast()
        } else {
            *colors
        };
        if self.colors != colors {
            self.colors = colors;
            self.theme_gen += 1;
        }
    }
    /// The system asks for more contrast. Secondary text then reads as strongly as the main text,
    /// and every plane and faint line gets a solid edge. Set it before the first frame.
    pub fn set_system_high_contrast(&mut self) {
        if !self.system_high_contrast {
            self.system_high_contrast = true;
            self.colors = self.colors.high_contrast();
            self.theme_gen += 1;
        }
    }
    /// The edge that high contrast gives `el` when it has none of its own. The page is the window
    /// itself, so it needs none.
    fn high_contrast_edge(&self, el: &El) -> Option<morf_geometry::Border> {
        (self.system_high_contrast && !matches!(el.plane, PlaneRole::Inherit | PlaneRole::Page))
            .then(|| morf_geometry::Border {
                paint: Paint::Solid(self.colors.edge.to_linear_rgba().to_array()),
                width: 1.0,
                align: morf_geometry::BorderAlign::default(),
            })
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
    fn top_overlay_order(&self, p: Vec2, btn: Option<Button>) -> u32 {
        self.overlay_rects.iter().fold(0u32, |max_o, or| {
            if or.order > max_o
                && btn.is_none_or(|b| !or.pass_through_buttons.contains(b))
                && rect_contains(or.rect, p)
            {
                or.order
            } else {
                max_o
            }
        })
    }
    /// The topmost entry under `p` that overlays, disabled state, naming, and per-button
    /// pass-through masks let through.
    fn hit_at_for(&self, p: Vec2, btn: Option<Button>) -> Option<&HitEntry> {
        let min_order = self.top_overlay_order(p, btn);
        self.hit_entries.iter().rev().find(|e| {
            !e.disabled
                && (e.id.is_named() || e.scrollbar.is_some())
                && e.overlay_order >= min_order
                && btn.is_none_or(|b| !e.pass_through_buttons.contains(b))
                && e.contains(p)
        })
    }
    /// The topmost entry under `p` that overlays, disabled state and naming let through.
    fn hit_at(&self, p: Vec2) -> Option<&HitEntry> {
        self.hit_at_for(p, None)
    }
    /// The entry that gets the pointer when `hit` is on top: `hit` itself, or its nearest
    /// listening parent. A name alone never takes a press from the control around it.
    fn receiver<'a>(&'a self, hit: &'a HitEntry) -> &'a HitEntry {
        self.receiver_by(hit, |id| self.hit_entries.iter().rev().find(|e| e.id == id))
    }
    /// [`Self::receiver`] with the caller's lookup of the topmost entry named by an id.
    fn receiver_by<'a>(
        &self,
        hit: &'a HitEntry,
        topmost: impl Fn(Id) -> Option<&'a HitEntry>,
    ) -> &'a HitEntry {
        let listening = self.listening.borrow();
        if hit.takes_input || hit.scrollbar.is_some() || listening.contains(&hit.id) {
            return hit;
        }
        let mut at = hit.id;
        // Duplicate ids can make the parent links a cycle; no real tree is this deep.
        for _ in 0..64 {
            let Some(parent) = self.ancestry.parent(at) else {
                break;
            };
            if let Some(e) = topmost(parent)
                && (e.takes_input || listening.contains(&parent))
            {
                return e;
            }
            at = parent;
        }
        hit
    }
    /// Marks `id` as one that wants the pointer. Every question about its hover, press or drag
    /// does this already; call it when the view compares [`Ui::hovered_id`] or [`Ui::active_id`]
    /// itself.
    #[inline]
    pub fn listen(&self, id: impl Into<Id>) -> Id {
        let id = id.into();
        self.listening.borrow_mut().insert(id);
        id
    }
    #[inline]
    pub(crate) fn resize_grip_hover_would_change(&self, pos: Option<Vec2>) -> bool {
        if !self.grip_ever_built {
            return false;
        }
        let prev_grip = self.hovered.is_some_and(crate::grip::is_grip_id);
        let next_grip = pos
            .and_then(|p| self.hit_at(p))
            .map(|e| self.receiver(e).id)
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
        if !lr.rects.iter().any(|&(k, _)| k == id) {
            lr.rects.push((id, rect));
        }
    }
    #[inline]
    pub(crate) fn rect_read_stale_after_resize(&self) -> bool {
        self.rect_read_stale_after_resize
    }
    #[inline]
    pub(crate) fn viewport_would_change(&self, viewport: Size) -> bool {
        self.prev_frame_viewport
            .is_some_and(|p| (p.w - viewport.w).abs() > 1e-3 || (p.h - viewport.h).abs() > 1e-3)
    }
    #[inline]
    pub(crate) fn has_layout_reads(&self) -> bool {
        let lr = self.layout_reads.borrow();
        lr.any_global || !lr.rects.is_empty()
    }
    /// Reconciles and lays out retained `root` at `viewport` without ticking `dt`.
    fn layout_retained_tree(&mut self, root: &El, viewport: Size) -> (SlotId, Size, Size) {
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
        let et_key = env_text_key(ui.default_font.as_ref(), &ui.theme);
        ui.slots.begin_frame_stats();
        let root_slot = {
            let rec_env = ReconcileEnv {
                memos: &ui.memos,
                rects: &ui.rects,
                scroll_offsets: &ui.scroll_offsets,
                hovered_scrollbar: ui.hovered_scrollbar,
                active_scrollbar: ui.active_scrollbar.map(|s| (s.scroll_id, s.axis)),
                default_font: ui.default_font.as_ref(),
                theme: &ui.theme,
                theme_gen: ui.theme_gen,
                env_text_key: et_key,
                cache_sized: true,
            };
            ui.slots.reconcile(root, &rec_env)
        };
        ui.memos.clear_dirty_flags();
        let ((min_sz, pref_sz), geom_changed, ran_layout) = layout_slots(
            &mut ui.slots,
            &mut ui.layout_scratch,
            root,
            root_slot,
            &ui.memos,
            viewport,
            ui.default_font.as_ref(),
            &ui.theme,
            &ui.scroll_offsets,
            &ui.rects,
        );
        if ran_layout {
            ui.layout_passes += 1;
        }
        if geom_changed {
            ui.layout_gen += 1;
        }
        (root_slot, min_sz, pref_sz)
    }
    /// Refreshes `self.rects` from the retained tree laid out at the new `viewport` before
    /// `View::build` runs on a resize frame (R3), eliminating 1-frame stale `ui.rect()` reads
    /// during continuous drag while still allowing `rect_read_stale_after_resize` to catch
    /// structural layout changes caused by `View::build`.
    pub(crate) fn refresh_retained_rects_for_resize(&mut self, root: &El, viewport: Size) {
        let (root_slot, _, _) = self.layout_retained_tree(root, viewport);
        self.rects.clear();
        collect_all_slot_rects(root, root_slot, &self.memos, &self.slots, &mut self.rects);
        self.retained_layout_ready = None;
    }
    /// Runs layout for retained `root` at `viewport` and verifies every `ui.rect`/`ui.surface_flags` read during the
    /// last `View::build` still resolves to the exact same `Option<Rect>`. Zero allocs once warm; never ticks `dt`.
    /// When watched rects changed, updates `self.rects` from the freshly computed layout so the
    /// ensuing `View::build` sees the new viewport-adjusted rects on the very first frame (R3).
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
        let (root_slot, min_sz, pref_sz) = self.layout_retained_tree(root, viewport);
        let mut lr = self.layout_reads.borrow_mut();
        let LayoutReads { rects, scratch, .. } = &mut *lr;
        scratch.clear();
        scratch.resize(rects.len(), None);
        collect_watched_slot_rects(root, root_slot, &self.memos, &self.slots, rects, scratch);
        let same = rects
            .iter()
            .zip(scratch.iter())
            .all(|(&(_, prev), &cur)| rect_bits(prev) == rect_bits(cur));
        drop(lr);
        if !same {
            self.rects.clear();
            collect_all_slot_rects(root, root_slot, &self.memos, &self.slots, &mut self.rects);
        }
        self.retained_layout_ready = same.then_some(RetainedLayoutReady {
            root_ptr: std::ptr::from_ref(root) as usize,
            root_slot,
            memo_frame: self.memos.frame,
            theme_gen: self.theme_gen,
            scroll_gen: self.scroll_gen,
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
            pos.and_then(|p| self.hit_at(p))
                .and_then(|e| e.scrollbar.map(|sb| (sb.scroll_id, sb.axis)))
        };
        next != self.hovered_scrollbar
    }
    #[inline]
    pub(crate) fn hover_target_would_change(&self, pos: Option<Vec2>) -> bool {
        if self.active_tooltip.is_some() || self.tooltip_ctrl.is_pending() {
            return true;
        }
        let top_hit = pos.and_then(|p| self.hit_at(p));
        let (now_sb, now_id) = if let Some(s) = self.active_scrollbar {
            (Some((s.scroll_id, s.axis)), None)
        } else if let Some(sb) = top_hit.and_then(|e| e.scrollbar) {
            (Some((sb.scroll_id, sb.axis)), None)
        } else {
            (None, top_hit.map(|e| self.receiver(e).id))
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
                let min_order = self.top_overlay_order(p, None);
                self.hit_entries
                    .iter()
                    .rev()
                    .find(|e| !e.disabled && e.overlay_order >= min_order && e.contains(p))
                    .map(|e| self.receiver(e).cursor)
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
        let top = self.hit_at(p);
        let now_sb = top.and_then(|e| e.scrollbar.map(|sb| (sb.scroll_id, sb.axis)));
        let now_id = if now_sb.is_some() {
            None
        } else {
            top.map(|e| self.receiver(e).id)
        };
        now_id != self.hovered || now_sb != self.hovered_scrollbar
    }
    /// Returns `true` if any widget in the current frame queried pointer coordinates
    /// (`last_pointer`, `local_pos`, or a pointer-reading shader), which disables hover-skip
    /// optimization for stationary-target pointer motion.
    #[inline]
    #[must_use]
    pub fn has_pointer_pos_consumer(&self) -> bool {
        self.pointer_pos_read.get()
    }
    /// Returns `true` while any pointer capture (active control, scrollbar thumb, resize grip,
    /// or held button receiver) is currently latched in this [`Ui`].
    #[inline]
    #[must_use]
    pub fn has_pointer_capture(&self) -> bool {
        self.active.is_some()
            || self.active_scrollbar.is_some()
            || self.grip_drag.is_some()
            || self.held_by.iter().any(Option::is_some)
    }
    /// Returns `true` while an interactive window resize grip drag is active.
    #[inline]
    #[must_use]
    pub const fn is_grip_dragging(&self) -> bool {
        self.grip_drag.is_some()
    }
    /// Number of active overlay layers (popups, menus, modals) built in the latest frame.
    #[inline]
    #[must_use]
    pub fn overlay_count(&self) -> u32 {
        u32::try_from(self.overlay_rects.len()).unwrap_or(u32::MAX)
    }
    /// Probes the topmost named/scrollbar hit entry at `p` for primary-button interaction
    /// without mutating runtime state or recording layout reads.
    ///
    /// Unlike internal dispatch hit-testing, a disabled topmost entry is reported with
    /// `disabled: true` instead of falling through to an ancestor beneath it.
    #[must_use]
    pub fn probe_primary_hit(&self, p: Vec2) -> Option<PrimaryHitProbe> {
        let min_order = self.top_overlay_order(p, Some(Button::Primary));
        let top = self.hit_entries.iter().rev().find(|e| {
            (e.id.is_named() || e.scrollbar.is_some())
                && e.overlay_order >= min_order
                && !e.pass_through_buttons.contains(Button::Primary)
                && e.contains(p)
        })?;
        if top.disabled {
            let id = if top.id.is_named() {
                top.id
            } else {
                top.scrollbar.map_or(top.id, |sb| sb.scroll_id)
            };
            return Some(PrimaryHitProbe {
                id,
                interactive: false,
                disabled: true,
                already_selected: top.already_selected,
                visual_hash: top.visual_hash,
            });
        }
        let recv = self.receiver(top);
        let id = if recv.id.is_named() {
            recv.id
        } else {
            recv.scrollbar.map_or(recv.id, |sb| sb.scroll_id)
        };
        if !id.is_named() {
            return None;
        }
        let interactive = !recv.disabled
            && (recv.takes_input
                || recv.scrollbar.is_some()
                || self.listening.borrow().contains(&id)
                || self.focus_order.contains(&id));
        Some(PrimaryHitProbe {
            id,
            interactive,
            disabled: recv.disabled,
            already_selected: recv.already_selected,
            visual_hash: recv.visual_hash,
        })
    }
    /// Iterates `(id, visual_hash)` for every named hit entry in the latest frame (topmost last).
    pub fn hit_visual_hashes(&self) -> impl DoubleEndedIterator<Item = (Id, u64)> + '_ {
        self.hit_entries
            .iter()
            .filter(|e| e.id.is_named())
            .map(|e| (e.id, e.visual_hash))
    }
    /// True if a double-click or triple-click was classified during the latest frame.
    #[inline]
    #[must_use]
    pub fn had_multi_click(&self) -> bool {
        !self.double_clicked_ids.is_empty() || !self.triple_clicked_ids.is_empty()
    }
    /// True if the focused text control actually consumed typed text or an explicit paste edit
    /// during the latest build (`take_text` or `take_paste`). Generic clipboard reads
    /// (`take_clipboard` / `take_clipboard_response`) do NOT set this flag.
    #[inline]
    #[must_use]
    pub fn text_edit_consumed(&self) -> bool {
        self.text_edit_consumed.get()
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
                && f32_bits(cur.size_px) == f32_bits(font.size_px)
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
    /// Whether two pointer positions route wheel events to the exact same hit and scroll-container target.
    pub(crate) fn same_wheel_target(&self, a: Option<Vec2>, b: Option<Vec2>) -> bool {
        let (Some(pa), Some(pb)) = (a, b) else {
            return a == b;
        };
        if self.hit_entries.is_empty() {
            return false;
        }
        let top_at = |p: Vec2| {
            let min_order = self.top_overlay_order(p, None);
            let top = self
                .hit_entries
                .iter()
                .rev()
                .find(|e| !e.disabled && e.overlay_order >= min_order && e.contains(p))
                .map(|e| {
                    (
                        e.id,
                        e.overlay_order,
                        e.scrollbar.map(|sb| (sb.scroll_id, sb.axis)),
                    )
                });
            (min_order, top)
        };
        let (min_a, top_a) = top_at(pa);
        let (min_b, top_b) = top_at(pb);
        if min_a != min_b || top_a != top_b {
            return false;
        }
        let scroll_iter = |p: Vec2, min_order: u32| {
            self.hit_entries.iter().rev().filter_map(move |e| {
                (!e.disabled
                    && e.id.is_named()
                    && e.overlay_order >= min_order
                    && e.contains(p)
                    && self.scroll_bounds.contains_key(&e.id))
                .then_some(e.id)
            })
        };
        scroll_iter(pa, min_a).eq(scroll_iter(pb, min_b))
    }

    /// An accessibility client is attached (the host says so): controls then build their accessible names and
    /// values every frame. Off, they may skip text only assistive tech reads.
    #[inline]
    pub fn set_accessibility(&mut self, on: bool) {
        if self.accessibility != on {
            self.accessibility = on;
            self.slots.prev_emit.access.clear();
            // Retained elements were emitted without their names.
            self.theme_gen += 1;
        }
    }
    /// The named controls of the last frame, parents before children, for a screen reader.
    #[must_use]
    pub fn access_nodes(&self) -> Vec<AccessNode<'_>> {
        let mut by_id: FastMap<Id, &A11y> = FastMap::with_capacity_and_hasher(
            self.slots.prev_emit.access.len(),
            Default::default(),
        );
        for (id, a11y) in &self.slots.prev_emit.access {
            by_id.insert(*id, a11y);
        }
        let mut nodes: Vec<AccessNode<'_>> = Vec::with_capacity(by_id.len());
        let mut at: FastMap<Id, usize> = FastMap::default();
        for &(id, _) in &self.slots.prev_emit.rects {
            let (Some(&a11y), Some(&rect)) = (by_id.get(&id), self.rects.get(&id)) else {
                continue;
            };
            if at.contains_key(&id) {
                continue;
            }
            let mut parent = self.ancestry.parent(id);
            let mut hops = 0;
            while let Some(p) = parent
                && !at.contains_key(&p)
                && hops < 64
            {
                (parent, hops) = (self.ancestry.parent(p), hops + 1);
            }
            at.insert(id, nodes.len());
            nodes.push(AccessNode {
                id,
                parent: parent.and_then(|p| at.get(&p).copied()),
                rect,
                a11y,
                focusable: self.focus_order.contains(&id),
                disabled: self.disabled_ids.contains(&id),
            });
        }
        nodes
    }

    /// The solved nested surface hierarchy of the last frame in preorder, constructed on demand
    /// from the live retained slots. Disable the feature to omit metadata storage.
    #[cfg(feature = "surface-tree")]
    #[must_use]
    pub fn surface_tree(&self) -> Vec<crate::SurfaceNode> {
        crate::surface::collect_surface_tree(&self.slots)
    }
    #[inline]
    #[must_use]
    pub const fn accessibility(&self) -> bool {
        self.accessibility
    }
    #[inline]
    pub fn set_motion_policy(&mut self, policy: MotionPolicy) {
        self.motion = if self.system_reduced_motion && policy == MotionPolicy::Full {
            MotionPolicy::Reduced
        } else {
            policy
        };
    }
    /// The system asks for less motion. [`MotionPolicy::Full`] then means [`MotionPolicy::Reduced`].
    pub fn set_system_reduced_motion(&mut self, on: bool) {
        self.system_reduced_motion = on;
        self.set_motion_policy(self.motion);
    }
    /// How soon tooltips show, or that none do.
    #[inline]
    pub fn set_tip_policy(&mut self, policy: TipPolicy) {
        self.tip_policy = policy;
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
    fn set_scroll_axis(&mut self, id: Id, axis: Axis, val: f32) {
        let nv = if val.is_finite() { val.max(0.0) } else { 0.0 };
        self.scroll_set_this_frame.push(id);
        let off = self.scroll_offsets.entry(id).or_insert(Vec2::ZERO);
        let slot = axis_mut(off, axis);
        let changed = (*slot - nv).abs() > 1e-4;
        *slot = nv;
        if changed {
            self.bump_scroll_id(id);
        }
    }
    /// Programmatically sets horizontal scroll offset for `id` (clamped to `>= 0.0` now, and to real bounds after layout).
    pub fn set_scroll_x(&mut self, id: impl Into<Id>, x: f32) {
        self.set_scroll_axis(id.into(), Axis::X, x);
    }
    /// Programmatically sets vertical scroll offset for `id` (clamped to `>= 0.0` now, and to real bounds after layout).
    pub fn set_scroll_y(&mut self, id: impl Into<Id>, y: f32) {
        self.set_scroll_axis(id.into(), Axis::Y, y);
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
    /// Returns enabled interactive controls the pointer can reach right now, topmost first.
    ///
    /// Probes the center and four inset points of each hit entry with the rules of `Self::hit_at` and
    /// `Self::receiver` so occlusion, clip paths, and overlays follow exact pointer-dispatch
    /// rules. Does not record layout reads or mutate runtime state.
    #[must_use]
    pub fn hit_targets(&self) -> Vec<HitTarget> {
        const INSET_FRAC: f32 = 0.2;
        #[inline]
        fn probe_points(r: Rect) -> [Vec2; 5] {
            let ix = r.w * INSET_FRAC;
            let iy = r.h * INSET_FRAC;
            [
                Vec2::new(r.x + r.w * 0.5, r.y + r.h * 0.5),
                Vec2::new(r.x + ix, r.y + iy),
                Vec2::new(r.x + r.w - ix, r.y + iy),
                Vec2::new(r.x + ix, r.y + r.h - iy),
                Vec2::new(r.x + r.w - ix, r.y + r.h - iy),
            ]
        }

        let index = HitIndex::new(self);
        let mut out = Vec::new();
        let mut seen: std::collections::HashSet<Id, crate::dsl::FastBuildHasher> =
            std::collections::HashSet::default();
        // Verified reachable points discovered on topmost child or scrollbar entries, keyed by
        // receiver or scroll container `Id`, so parent containers keep their true z-order.
        let mut fallback_at: FastMap<Id, Vec2> = FastMap::default();
        let mut scrollbar_at: FastMap<Id, Vec2> = FastMap::default();

        for e in self.hit_entries.iter().rev() {
            if e.disabled || e.rect.w <= 0.0 || e.rect.h <= 0.0 {
                continue;
            }
            if let Some(sb) = e.scrollbar {
                if sb.scroll_id.is_named() && !scrollbar_at.contains_key(&sb.scroll_id) {
                    for p in probe_points(e.rect) {
                        if let Some(hit) = index.hit_at(p)
                            && hit.scrollbar.is_some_and(|h| h.scroll_id == sb.scroll_id)
                        {
                            scrollbar_at.insert(sb.scroll_id, p);
                            break;
                        }
                    }
                }
                continue;
            }
            if !e.id.is_named() || seen.contains(&e.id) {
                continue;
            }

            let scrolls = self
                .scroll_bounds
                .get(&e.id)
                .is_some_and(|b| b.max_x() > 1e-4 || b.max_y() > 1e-4);
            let is_interactive =
                e.takes_input || scrolls || self.listening.borrow().contains(&e.id);

            let mut direct_at = None;
            let mut scroll_descendant_at = None;
            for p in probe_points(e.rect) {
                let Some(hit) = index.hit_at(p) else {
                    continue;
                };
                let recv = index.receiver(hit);
                if recv.disabled {
                    continue;
                }
                if recv.id == e.id {
                    direct_at = Some(p);
                    break;
                }
                if hit.id == e.id && recv.id.is_named() {
                    fallback_at.entry(recv.id).or_insert(p);
                }
                if scrolls
                    && scroll_descendant_at.is_none()
                    && e.contains(p)
                    && e.overlay_order >= self.top_overlay_order(p, None)
                    && hit.id.is_named()
                    && self.ancestry.within(Some(hit.id), e.id)
                {
                    scroll_descendant_at = Some(p);
                }
            }

            if !is_interactive {
                continue;
            }

            let at = direct_at
                .or_else(|| fallback_at.get(&e.id).copied())
                .or_else(|| scrolls.then(|| scrollbar_at.get(&e.id).copied()).flatten())
                .or(scroll_descendant_at);

            if let Some(at) = at {
                seen.insert(e.id);
                out.push(HitTarget {
                    id: e.id,
                    at,
                    rect: e.rect,
                    in_overlay: e.overlay_order > 0,
                    scrolls,
                });
            }
        }
        out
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
            .get(&self.listen(id))
            .copied()
            .unwrap_or(Vec2::ZERO)
    }
    /// Whether this frame's primary press on `id` was the second of a double click.
    #[inline]
    pub fn double_click(&self, id: impl Into<Id>) -> bool {
        self.double_clicked_ids.contains(&self.listen(id))
    }
    #[inline]
    pub fn triple_clicked(&self, id: impl Into<Id>) -> bool {
        self.triple_clicked_ids.contains(&self.listen(id))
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
        self.slots.shift_root_cmds(1);
        for k in &mut self.last_scene.keyed {
            k.start += 1;
        }
        for g in &mut self.last_scene.groups {
            g.start += 1;
        }
    }

    /// Returns per-frame retained `SlotTree` statistics (live slots, reused layout slots, spliced subtrees, relayout boundaries).
    #[inline]
    #[must_use]
    pub fn slot_stats(&self) -> SlotStats {
        self.slots.stats()
    }

    /// Returns the number of currently attached live slots in the retained `SlotTree`.
    #[inline]
    #[must_use]
    pub fn live_slots(&self) -> usize {
        self.slots.live_slots()
    }

    /// Returns the generational [`SlotId`] currently bound to `id`, if present.
    #[inline]
    #[must_use]
    pub fn slot_id_of(&self, id: impl Into<Id>) -> Option<SlotId> {
        self.slots.slot_id_of(id.into())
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
        crate::dsl::MemoToken::new(self.memos.ui_id, self.memos.frame, self.theme_gen)
    }

    pub fn memo(&mut self, id: u64, key: u64, build: impl FnOnce(&mut Self) -> El) -> El {
        let cur = self.memos.frame;
        let theme_gen = self.theme_gen;
        if let Some(m) = self.memos.entries.get_mut(&id) {
            if m.built_frame == cur {
                return build(self);
            }
            if m.key == key && m.theme_gen == theme_gen {
                (m.built_frame, m.dirty) = (cur, false);
                return El::new(ElKind::Memo(0, id));
            }
            m.built_frame = cur;
            crate::dsl::recycle_el(std::mem::replace(&mut m.el, El::empty()));
        }
        let el = build(self);
        let sk = memo_has_scroll_key(&el);
        let mut slot = crate::dsl::MemoSlot::new(key, cur, theme_gen, true, el);
        slot.has_scroll_key = sk;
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
        self.tooltip_deadline_s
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
        let id = self.listen(id);
        if self.wheel_consumed_by_scroll {
            return Vec2::ZERO;
        }
        let Some(p) = self.last_pointer else {
            return Vec2::ZERO;
        };
        let Some(hit) = self.hit_entries.iter().rev().find(|e| e.id == id) else {
            return Vec2::ZERO;
        };
        if !hit.contains(p) {
            return Vec2::ZERO;
        }
        if hit.overlay_order < self.top_overlay_order(p, None) {
            return Vec2::ZERO;
        }
        self.last_wheel
    }

    /// Whether the pointer is hovering `id`, any descendant nested under `id`, or a scrollbar
    /// owned by `id` (or a descendant), respecting z-order, clipping, and overlays.
    #[inline]
    #[must_use]
    pub fn hovered_within(&self, id: impl Into<Id>) -> bool {
        let id = self.listen(id);
        self.ancestry.within(self.hovered, id)
            || self
                .hovered_scrollbar
                .is_some_and(|(sid, _)| self.ancestry.within(Some(sid), id))
    }

    /// Scroll wheel delta for this frame when the pointer hovers `id` or any descendant
    /// nested under `id` (including scrollbars in the subtree), respecting z-order and overlays.
    ///
    /// Matching [`Ui::wheel_over`], returns [`Vec2::ZERO`] when a built-in `.scroll()` container
    /// already consumed this frame's wheel delta so scrolling a panel over inner controls never
    /// mutates both the scroll offset and a control simultaneously. Use [`Ui::wheel`] for the
    /// unarbitrated non-momentum wheel delta, or [`Ui::wheel_raw`] for the raw delta including OS
    /// inertial trackpad coasting.
    #[inline]
    #[must_use]
    pub fn wheel_in(&self, id: impl Into<Id>) -> Vec2 {
        let hovered = self.hovered_within(id);
        if self.wheel_consumed_by_scroll || !hovered {
            Vec2::ZERO
        } else {
            self.last_wheel
        }
    }

    #[inline]
    pub fn clicked(&self, id: impl Into<Id>) -> bool {
        self.clicked_with(id, Button::Primary)
    }
    /// Clicked (pressed and released over `id` without dragging) by one particular button.
    #[inline]
    pub fn clicked_with(&self, id: impl Into<Id>, button: Button) -> bool {
        let id = self.listen(id);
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
        let id = self.listen(id);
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
        let id = self.listen(id);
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
        let id = self.listen(id);
        self.files
            .as_ref()
            .filter(|_| self.ancestry.within(self.pointed, id))
    }
    /// Take the OS file paths dropped this frame over `id` or anything nested under it. Exactly once; ask inner targets first.
    pub fn dropped_files(&mut self, id: impl Into<Id>) -> Option<Vec<std::path::PathBuf>> {
        let id = self.listen(id);
        if self.files.as_ref().is_some_and(|f| f.dropped) && self.ancestry.within(self.pointed, id)
        {
            self.files.take().map(|f| f.paths)
        } else {
            None
        }
    }
    /// Whether `id` holds the pointer and has moved it past [`DRAG_THRESHOLD`].
    #[inline]
    pub fn dragged(&self, id: impl Into<Id>) -> bool {
        let id = self.listen(id);
        self.gesture.dragged(id)
    }
    /// Whether `id` holds pointer capture initiated by `button` and has moved past [`DRAG_THRESHOLD`].
    #[inline]
    pub fn dragged_with(&self, id: impl Into<Id>, button: Button) -> bool {
        let id = self.listen(id);
        self.gesture.dragged_with(id, button)
    }
    /// The pointer button that initiated `id`'s active or just-released gesture; readable on the release frame.
    #[inline]
    pub fn drag_button(&self, id: impl Into<Id>) -> Option<Button> {
        let id = self.listen(id);
        self.gesture.button_of(id)
    }
    /// The keyboard modifiers held when `id`'s active or just-released gesture began; readable on the release frame.
    #[inline]
    pub fn press_mods(&self, id: impl Into<Id>) -> Option<Mods> {
        let id = self.listen(id);
        self.gesture.press_mods(id)
    }
    /// Travel since `id`'s press, `fine` applied only to the stretches moved under Shift; readable on the release frame.
    #[inline]
    pub fn drag_travel(&self, id: impl Into<Id>, fine: f32) -> Vec2 {
        let id = self.listen(id);
        self.gesture.travel_of(id, fine)
    }
    /// The axis `id`'s drag has travelled furthest along; `None` until it moves past the threshold.
    #[inline]
    pub fn drag_axis(&self, id: impl Into<Id>) -> Option<Axis> {
        let id = self.listen(id);
        self.gesture.axis(id)
    }
    /// Whether the pointer is over group `id` or anything nested under it (from the last paint).
    #[inline]
    pub fn group_hovered(&self, id: impl Into<Id>) -> bool {
        let id = self.listen(id);
        self.ancestry.within(self.hovered, id)
    }
    /// Whether group `id` or a descendant owns the active pointer capture.
    #[inline]
    pub fn group_held(&self, id: impl Into<Id>) -> bool {
        let id = self.listen(id);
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
        self.hovered == Some(self.listen(id))
    }
    /// The currently hovered surface id, if any (O(1)).
    #[inline]
    pub fn hovered_id(&self) -> Option<Id> {
        self.hovered
    }
    #[inline]
    pub fn active(&self, id: impl Into<Id>) -> bool {
        self.active == Some(self.listen(id))
    }
    /// The currently captured surface id, if any (O(1)).
    #[inline]
    #[must_use]
    pub const fn active_id(&self) -> Option<Id> {
        self.active
    }
    /// The pointer button that initiated the current active capture, if any.
    #[inline]
    #[must_use]
    pub const fn active_button(&self) -> Option<Button> {
        self.active_button
    }
    /// Whether `id` holds active pointer capture initiated by `button`.
    #[inline]
    pub fn active_with(&self, id: impl Into<Id>, button: Button) -> bool {
        self.active == Some(self.listen(id)) && self.active_button == Some(button)
    }
    /// Fallback pointer capture buttons for elements without an explicit [`El::capture_buttons`] mask.
    ///
    /// Defaults to [`Buttons::PRIMARY`].
    #[inline]
    #[must_use]
    pub const fn default_capture_buttons(&self) -> Buttons {
        self.default_capture_buttons
    }
    /// Configures the fallback pointer capture buttons for elements without an explicit [`El::capture_buttons`] mask.
    #[inline]
    pub fn set_default_capture_buttons(&mut self, buttons: impl Into<Buttons>) {
        self.default_capture_buttons = buttons.into();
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
    /// The [`Id`] currently holding keyboard focus, if any.
    #[inline]
    #[must_use]
    pub const fn focused_id(&self) -> Option<Id> {
        self.focused
    }
    /// True when `id` is registered as keyboard-focusable in the latest frame's focus order.
    #[inline]
    #[must_use]
    pub fn is_focusable(&self, id: Id) -> bool {
        self.focus_order.contains(&id)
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
    /// Traps `Tab` / `Shift+Tab` keyboard traversal inside the element subtree rooted at `scope`
    /// for this frame. When multiple live scopes are registered, the last (topmost) one wins.
    #[inline]
    pub fn trap_focus(&mut self, scope: impl Into<Id>) {
        self.pending_focus_traps.push(scope.into());
    }
    /// Returns the topmost live focus-trap scope root from the last emitted frame, if any.
    #[inline]
    #[must_use]
    pub(crate) fn active_focus_trap(&self) -> Option<Id> {
        self.focus_traps
            .iter()
            .rev()
            .copied()
            .find(|id| self.rects.contains_key(id))
    }
    /// Publishes an explicit IME caret/composition rectangle relative to `id`'s top-left corner
    /// (in UI layout coordinates) for the focused text control `id` on this frame. Resolved
    /// against `id`'s newly laid-out rect during `end_frame` so position changes never lag a frame.
    #[inline]
    pub fn set_ime_local_rect(&mut self, id: impl Into<Id>, local_rect: Rect) {
        self.pending_ime_rect = Some((id.into(), local_rect));
    }
    #[inline]
    pub fn keys(&self) -> &[KeyPress] {
        &self.last_keys
    }
    /// Full key press events delivered this frame, including hardware [`PhysicalKey`] and repeat state.
    #[inline]
    pub fn key_events(&self) -> &[KeyEvent] {
        &self.last_key_events
    }
    /// Keys released this frame (`NativeEvent::KeyUp`).
    #[inline]
    pub fn keys_up(&self) -> &[Key] {
        &self.last_keys_up
    }
    /// Hardware [`PhysicalKey`] scancodes released this frame.
    #[inline]
    pub fn keys_up_codes(&self) -> &[PhysicalKey] {
        &self.last_keys_up_codes
    }
    /// Whether `key` was pressed this frame.
    #[inline]
    pub fn key_down(&self, key: Key) -> bool {
        self.last_keys.iter().any(|k| k.key == key)
    }
    /// Whether `code` was pressed this frame (layout-independent hardware scancode).
    #[inline]
    pub fn physical_key_down(&self, code: PhysicalKey) -> bool {
        self.last_key_events.iter().any(|k| k.code == Some(code))
    }
    /// Whether `key` is currently held down (cleared on `KeyUp` and on focus loss / `cancel()`).
    #[inline]
    pub fn key_held(&self, key: Key) -> bool {
        self.held_keys.contains(&key)
    }
    /// Whether `code` is currently held down (cleared on `KeyUp` and on focus loss / `cancel()`).
    #[inline]
    pub fn physical_key_held(&self, code: PhysicalKey) -> bool {
        self.held_physical_keys.contains(&code)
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
    /// Rich key events for global shortcuts (with [`PhysicalKey`] and `repeat`); empty while a text input has focus.
    #[inline]
    pub fn shortcut_events(&self) -> &[KeyEvent] {
        if self.focus_is_text() {
            &[]
        } else {
            &self.last_key_events
        }
    }
    /// Non-momentum frame scroll wheel delta (`Vec2::ZERO` during OS inertial trackpad coasting so
    /// knobs/sliders do not spin after fingers lift). Use [`Ui::wheel_raw`] in custom scroll views
    /// that want inertial momentum deltas.
    #[inline]
    pub fn wheel(&self) -> Vec2 {
        self.last_wheel
    }
    /// Raw frame scroll wheel delta including OS inertial trackpad momentum coasting, for custom
    /// scrollable views implemented outside built-in `.scroll()` containers.
    #[inline]
    pub fn wheel_raw(&self) -> Vec2 {
        self.last_wheel_raw
    }
    /// True when the current frame's scroll input came from OS inertial momentum coasting
    /// (e.g. macOS trackpad `NSEvent.momentumPhase != None`).
    #[inline]
    pub fn wheel_momentum(&self) -> bool {
        self.last_wheel_momentum
    }
    /// True when the OS reports inverted/natural scroll direction (`isDirectionInvertedFromDevice`).
    #[inline]
    pub fn wheel_direction_inverted(&self) -> bool {
        self.last_wheel_inverted
    }
    /// Queues a host clipboard write and returns its non-zero sequence number.
    ///
    /// Advances the write sequence and discards any buffered or pending acknowledgement from an
    /// earlier write so a superseded caller cannot observe another writer's result.
    #[inline]
    #[must_use]
    pub fn set_clipboard_tracked(&mut self, text: impl Into<String>) -> u64 {
        let next = self.clipboard_write_seq.wrapping_add(1);
        self.clipboard_write_seq = if next == 0 { 1 } else { next };
        self.clipboard_write_result = None;
        self.pending_clipboard_write_result = None;
        self.pending_clipboard = Some(text.into());
        self.clipboard_write_seq
    }

    #[inline]
    pub fn set_clipboard(&mut self, text: impl Into<String>) {
        let _ = self.set_clipboard_tracked(text);
    }

    /// Sequence number of the most recent clipboard write (`0` if none has been queued).
    #[inline]
    #[must_use]
    pub fn clipboard_write_seq(&self) -> u64 {
        self.clipboard_write_seq
    }

    /// Host acknowledgement for the most recent clipboard write. Never retains clipboard data.
    ///
    /// Ignored while a newer write is still queued and unflushed to the host.
    pub fn acknowledge_clipboard_write(&mut self, success: bool) {
        if self.pending_clipboard.is_none() {
            self.pending_clipboard_write_result = Some(success);
        }
    }

    /// Consumes the native write result during the first build after acknowledgement.
    pub fn take_clipboard_write_result(&mut self) -> Option<bool> {
        self.clipboard_write_result.take()
    }

    /// Consumes the native write result only if `seq` is still the latest clipboard write.
    ///
    /// Returns `None` without consuming the stored result when `seq == 0` or a newer write has
    /// superseded `seq`.
    #[inline]
    pub fn take_clipboard_write_result_for(&mut self, seq: u64) -> Option<bool> {
        if seq == 0 || seq != self.clipboard_write_seq {
            return None;
        }
        self.clipboard_write_result.take()
    }
    /// Request an on-demand OS clipboard read from the host (delivered on the next frame via
    /// [`Self::clipboard_in`], [`Self::take_clipboard`], or [`Self::take_clipboard_response`]).
    #[inline]
    pub fn request_clipboard(&mut self) {
        self.pending_clipboard_request = true;
    }

    /// Queues a completed OS clipboard image response to be surfaced on the next frame via
    /// [`Self::clipboard_image_in`], [`Self::take_clipboard_image`], or
    /// [`Self::take_clipboard_image_for`].
    ///
    /// Rejects stale, invalidated, or superseded deliveries whose `id` does not match the
    /// currently active request (or while a newer unflushed request is pending). Returns `true`
    /// when the delivery was accepted.
    #[inline]
    pub fn deliver_clipboard_image(&mut self, delivery: ClipboardImageDelivery) -> bool {
        if !delivery.id.is_valid()
            || self.pending_clipboard_image_request.is_some()
            || self.active_clipboard_image_request != Some(delivery.id)
        {
            return false;
        }
        self.pending_clipboard_image_delivery = Some(delivery);
        true
    }

    /// Invalidates all active, pending, and queued clipboard image requests and deliveries
    /// (called on focus loss, close, cancel, or other staleness boundaries).
    #[inline]
    pub fn invalidate_clipboard_image_requests(&mut self) {
        self.invalidate_clipboard_image_requests_except(None);
    }

    #[inline]
    pub(crate) fn active_clipboard_image_request(&self) -> Option<ClipboardImageRequestId> {
        self.active_clipboard_image_request
    }

    /// Invalidates queued/active clipboard image deliveries while optionally preserving `keep`
    /// as the active request ID when a brand-new request was just emitted on the current frame.
    #[inline]
    pub fn invalidate_clipboard_image_requests_except(
        &mut self,
        keep: Option<ClipboardImageRequestId>,
    ) {
        let keep = keep.filter(|id| id.is_valid());
        self.active_clipboard_image_request = keep;
        if self
            .pending_clipboard_image_request
            .is_some_and(|req| Some(req.id) != keep)
        {
            self.pending_clipboard_image_request = None;
        }
        if self
            .frame_clipboard_image_request
            .is_some_and(|req| Some(req.id) != keep)
        {
            self.frame_clipboard_image_request = None;
        }
        if self
            .pending_clipboard_image_delivery
            .as_ref()
            .is_some_and(|d| Some(d.id) != keep)
        {
            self.pending_clipboard_image_delivery = None;
        }
        if self
            .input_clipboard_image
            .as_ref()
            .is_some_and(|d| Some(d.id) != keep)
        {
            self.input_clipboard_image = None;
        }
    }

    /// Requests an explicit, user-initiated OS clipboard image read using the default `16 MiB`
    /// transfer limit ([`DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES`]).
    ///
    /// Returns a monotonic non-zero [`ClipboardImageRequestId`] that is echoed back in
    /// [`Self::take_clipboard_image`] / [`Self::take_clipboard_image_for`] so callers can drop
    /// stale or superseded responses deterministically.
    #[inline]
    pub fn request_clipboard_image(&mut self) -> ClipboardImageRequestId {
        self.request_clipboard_image_with_limit(DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES)
    }

    /// Requests an explicit, user-initiated OS clipboard image read with a custom maximum encoded
    /// transfer byte limit (`max_bytes`).
    #[inline]
    pub fn request_clipboard_image_with_limit(
        &mut self,
        max_bytes: usize,
    ) -> ClipboardImageRequestId {
        let next = self.clipboard_image_req_seq.wrapping_add(1);
        self.clipboard_image_req_seq = if next == 0 { 1 } else { next };
        let id = ClipboardImageRequestId::new(self.clipboard_image_req_seq);
        self.active_clipboard_image_request = Some(id);
        self.pending_clipboard_image_delivery = None;
        self.input_clipboard_image = None;
        self.pending_clipboard_image_request = Some(ClipboardImageRequest { id, max_bytes });
        id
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
        self.clipboard_write_result = self.pending_clipboard_write_result.take();
        self.last_dt = dt.max(0.0) as f32;
        self.clock_s += dt.max(0.0);
        let prev_vp = self.prev_frame_viewport.replace(viewport);
        self.viewport_changed_this_frame = prev_vp
            .is_some_and(|p| (p.w - viewport.w).abs() > 1e-3 || (p.h - viewport.h).abs() > 1e-3);
        self.rect_read_stale_after_resize = false;
        self.viewport = viewport;
        self.pending_host_resize = None;
        self.grip_built_this_frame = false;
        if !self.viewport_managed
            && viewport.w.is_finite()
            && viewport.h.is_finite()
            && viewport.w > 0.0
            && viewport.h > 0.0
        {
            self.viewport_state.host_logical = (viewport.w, viewport.h);
        }
        self.edits.clear();
        if input.pointer_cancel {
            self.cancel();
        }
        self.drag_deltas_px.clear();
        self.clicked_ids.clear();
        self.double_clicked_ids.clear();
        self.scroll_set_this_frame.clear();
        self.press_at = input.pointer.pressed.and(input.pointer.pos);
        self.gesture.new_frame();
        self.triple_clicked_ids.clear();
        self.dismissed_dialogs.clear();
        self.text_buf.clear();
        self.text_edit_consumed.set(false);
        self.animating_requested = false;
        self.pointer_pos_read.set(false);
        // `key_events` is canonical whenever populated; `keys` is always derived from it so the
        // two views (`Ui::key_events` and `Ui::keys`) can never disagree.
        let key_events = input.resolved_key_events();
        let keys: Vec<KeyPress> = key_events.iter().copied().map(KeyPress::from).collect();
        (
            self.last_keys,
            self.last_key_events,
            self.last_keys_up,
            self.last_keys_up_codes,
            self.last_wheel,
            self.last_mods,
        ) = (
            keys,
            key_events,
            input.keys_up,
            input.keys_up_codes,
            input.wheel,
            input.pointer.mods,
        );
        for ev in &self.last_key_events {
            if !self.held_keys.contains(&ev.key) {
                self.held_keys.push(ev.key);
            }
            if let Some(code) = ev.code
                && !self.held_physical_keys.contains(&code)
            {
                self.held_physical_keys.push(code);
            }
        }
        for k in &self.last_keys_up {
            self.held_keys.retain(|h| h != k);
        }
        for code in &self.last_keys_up_codes {
            self.held_physical_keys.retain(|h| h != code);
        }
        if let Some(prev) = self.input_clipboard_image.take()
            && self.active_clipboard_image_request == Some(prev.id)
        {
            self.active_clipboard_image_request = None;
        }
        let next_clipboard_image = self
            .pending_clipboard_image_delivery
            .take()
            .filter(|d| d.id.is_valid() && self.active_clipboard_image_request == Some(d.id));
        (
            self.paste_text,
            self.input_clipboard,
            self.input_clipboard_ready,
            self.input_clipboard_image,
        ) = (
            input.paste,
            input.clipboard,
            input.clipboard_ready,
            next_clipboard_image,
        );
        (self.last_ime, self.last_outbound_drags) = (input.ime, input.outbound_drags);
        match input.files {
            Some(f) => self.files = f.is_active().then_some(f),
            None if self.files.as_ref().is_some_and(|f| f.dropped) => self.files = None,
            None => {}
        }

        let pos = input.pointer.pos;
        let hit_btn = input.pointer.pressed.or(input.pointer.released);
        let top_hit = pos.and_then(|p| self.hit_at_for(p, hit_btn));
        let top_scrollbar = top_hit.and_then(|e| e.scrollbar);
        let pointed = top_hit.filter(|_| top_scrollbar.is_none()).map(|e| e.id);
        let raw_tip = top_hit.and_then(|e| Some((e.id, e.tip.clone()?)));
        let top_hit = top_hit.map(|e| self.receiver(e));
        let top_named = if top_scrollbar.is_some() {
            None
        } else {
            top_hit.map(|e| e.id)
        };
        let top_capture_buttons = top_hit
            .and_then(|e| e.capture_buttons)
            .unwrap_or(self.default_capture_buttons);
        self.pointed = pointed;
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
        let hov_tip = raw_tip
            .as_ref()
            .filter(|_| self.hovered.is_some())
            .map(|(id, t)| (id.as_str(), t.as_ref()))
            .or(hov_tip);
        let tip_elapsed = (self.clock_s - self.tooltip_last_clock_s).max(0.0);
        self.tooltip_last_clock_s = self.clock_s;
        let tip_txt = if self.tip_policy == TipPolicy::Off {
            self.tooltip_ctrl.update(None, 0.0, true);
            self.tooltip_deadline_s = None;
            None
        } else {
            let down = !input.pointer.down.is_empty();
            let eff_dt = match self.tip_policy {
                TipPolicy::Off => 0.0,
                TipPolicy::Immediate => DEFAULT_TOOLTIP_DELAY_SECS,
                TipPolicy::Default => {
                    let same_target =
                        hov_tip.is_some_and(|(id, _)| self.tooltip_ctrl.hovered_id() == Some(id));
                    if hov_tip.is_none() || same_target {
                        tip_elapsed as f32
                    } else {
                        let prior_dt = (tip_elapsed - dt).max(0.0) as f32;
                        if prior_dt > 0.0 && self.tooltip_ctrl.hovered_id().is_none() {
                            self.tooltip_ctrl.update(None, prior_dt, false);
                        }
                        dt as f32
                    }
                }
            };
            let txt = self
                .tooltip_ctrl
                .update(hov_tip, eff_dt, down)
                .map(str::to_owned);
            self.tooltip_deadline_s = self
                .tooltip_ctrl
                .remaining_delay_s()
                .map(|rem| self.clock_s + f64::from(rem));
            txt
        };
        self.active_tooltip = tip_txt.zip(pos);

        self.wheel_consumed_by_scroll = false;
        self.last_wheel_raw = input.wheel;
        self.last_wheel_momentum = input.wheel_momentum;
        self.last_wheel_inverted = input.wheel_inverted;
        if input.wheel_momentum {
            // Inertial trackpad coasting scrolls containers smoothly below via `input.wheel`
            // (and remains readable via `Ui::wheel_raw()` for custom scrollers),
            // but must not spin knobs/sliders reading `Ui::wheel()`.
            self.last_wheel = Vec2::ZERO;
        }
        let plain_vertical_wheel = !input.pointer.mods.shift && input.wheel.x.abs() <= 1e-4;
        let (mut rem_x, mut rem_y) = if input.pointer.mods.shift && input.wheel.x.abs() <= 1e-4 {
            (input.wheel.y, 0.0)
        } else {
            (input.wheel.x, input.wheel.y)
        };
        if (rem_x.abs() > 0.0 || rem_y.abs() > 0.0)
            && let Some(p) = pos
        {
            let min_order = self.top_overlay_order(p, None);
            let mut any_scrolled = false;
            let mut has_vertical_scrollable = false;
            for e in self.hit_entries.iter().rev() {
                if rem_x.abs() <= 1e-4 && rem_y.abs() <= 1e-4 {
                    break;
                }
                if e.disabled || !e.id.is_named() || !e.contains(p) {
                    continue;
                }
                if e.overlay_order < min_order {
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
                if bounds.scroll_x {
                    changed |= consume_scroll_axis(&mut cur.x, &mut rem_x, bounds.max_x());
                }
                if bounds.scroll_y {
                    changed |= consume_scroll_axis(&mut cur.y, &mut rem_y, bounds.max_y());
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
                    if e.overlay_order < min_order {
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
                self.wheel_consumed_by_scroll = true;
                self.scroll_gen += 1;
            }
        }

        if self.last_keys.iter().any(|k| k.key == Key::Escape) {
            self.cancel();
        }
        if input.pointer.pressed.is_some() {
            self.focus_visible = false;
        }
        let active_trap = self.active_focus_trap();
        for kp in &self.last_keys {
            if kp.key == Key::Tab && !self.focus_order.is_empty() {
                let next = if let Some(scope) = active_trap {
                    let scoped: Vec<Id> = self
                        .focus_order
                        .iter()
                        .copied()
                        .filter(|&id| self.ancestry.within(Some(id), scope))
                        .collect();
                    step_focus_order(&scoped, self.focused, kp.mods.shift)
                } else {
                    step_focus_order(&self.focus_order, self.focused, kp.mods.shift)
                };
                if let Some(id) = next {
                    (self.focused, self.focus_visible) = (Some(id), true);
                }
            }
        }

        let mut just_pressed_active = false;
        let mut just_pressed_scrollbar = false;
        if let Some(pressed_btn) = input.pointer.pressed {
            if pressed_btn == Button::Primary
                && let (Some(sb), Some(p)) = (top_scrollbar, pos)
            {
                self.press_pos = pos;
                just_pressed_scrollbar = true;
                let ptr_coord = axis_get(p, sb.axis);
                let max_scroll = (sb.content_len - sb.viewport_len).max(0.0);
                let track_travel = (sb.track_len - sb.thumb_len).max(0.0);
                let on_thumb =
                    ptr_coord >= sb.thumb_start && ptr_coord <= sb.thumb_start + sb.thumb_len;
                let cur_vec = self
                    .scroll_offsets
                    .get(&sb.scroll_id)
                    .copied()
                    .unwrap_or(Vec2::ZERO);
                let cur_off = axis_get(cur_vec, sb.axis).clamp(0.0, max_scroll);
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
                        *axis_mut(off, sb.axis) = target;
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
                if pressed_btn == Button::Primary
                    && let Some(old_sb) = self.active_scrollbar.take()
                {
                    self.bump_scroll_id(old_sb.scroll_id);
                }
                if self.active.is_some() && self.active_button != Some(pressed_btn) {
                    // Another button already holds pointer capture; ignore additional presses.
                } else {
                    if let Some(old_id) = self.active.take() {
                        self.active_button = None;
                        self.edits.push((old_id, Edit::End));
                        self.gesture.cancel();
                        self.press_pos = None;
                    }
                    if let Some(id) = self.hovered {
                        if top_capture_buttons.contains(pressed_btn) {
                            self.press_pos = pos;
                            (self.active, self.active_button, just_pressed_active) =
                                (Some(id), Some(pressed_btn), true);
                            self.held_by = [None; 3];
                            self.edits.push((id, Edit::Begin));
                            self.gesture.press_with(id, pressed_btn, input.pointer.mods);
                            if pressed_btn == Button::Primary {
                                self.focused = Some(id);
                                self.caret_blink_epoch_s = self.clock_s;
                                if let Some(p) = pos {
                                    let count = self.last_click.as_ref().map_or(1, |lc| {
                                        if lc.id == id
                                            && (self.clock_s - lc.time_s)
                                                <= self.double_click_max_secs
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
                                self.last_click = None;
                            }
                        } else {
                            self.held_by[button_slot(pressed_btn)] = Some(id);
                            self.last_click = None;
                        }
                    } else {
                        if pressed_btn == Button::Primary {
                            self.focused = None;
                        }
                        self.last_click = None;
                    }
                }
            }
        }
        if let Some(released_btn) = input.pointer.released
            && self.active_button != Some(released_btn)
            && let Some(id) = self.held_by[button_slot(released_btn)].take()
            && self.hovered == Some(id)
        {
            self.clicked_ids.push((id, released_btn));
        }

        if !just_pressed_scrollbar && let Some(drag) = self.active_scrollbar {
            if input.pointer.down.primary
                && let Some(cur) = pos
                && drag.track_travel > 0.0
                && drag.max_scroll > 0.0
            {
                let ptr_coord = axis_get(cur, drag.axis);
                let new_off = (drag.drag_start_offset
                    + (ptr_coord - drag.drag_start_ptr) * (drag.max_scroll / drag.track_travel))
                    .clamp(0.0, drag.max_scroll);
                let off = self
                    .scroll_offsets
                    .entry(drag.scroll_id)
                    .or_insert(Vec2::ZERO);
                let slot = axis_mut(off, drag.axis);
                if (new_off - *slot).abs() > 1e-4 {
                    *slot = new_off;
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
            && let (Some(active_id), Some(active_btn), Some(cur), Some(prev)) =
                (&self.active, self.active_button, pos, self.last_pointer)
            && input.pointer.down.contains(active_btn)
        {
            self.gesture
                .travel_trail(prev, &input.trail, cur, input.pointer.mods.shift);
            let (dx, dy) = (cur.x - prev.x, cur.y - prev.y);
            if dx.abs() > 0.0 || dy.abs() > 0.0 {
                let e = self.drag_deltas_px.entry(*active_id).or_insert(Vec2::ZERO);
                e.x += dx;
                e.y += dy;
            }
        }
        if self.active.is_some()
            && let Some(pp) = self.press_pos
        {
            for p in input.trail.iter().copied().chain(pos) {
                self.gesture
                    .record_excursion((p.x - pp.x).hypot(p.y - pp.y));
            }
        }

        if let Some(active_btn) = self.active_button
            && input.pointer.released == Some(active_btn)
            && let Some(active_id) = self.active.take()
        {
            self.active_button = None;
            self.edits.push((active_id, Edit::End));
            self.gesture.release(self.pointed);
            let within = !self.gesture.ever_dragged();
            if self.hovered == Some(active_id) && within {
                self.clicked_ids.push((active_id, active_btn));
            } else if active_btn == Button::Primary {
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
        crate::dsl::recycle_el(root);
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
        let reuse_pre_laid = pre_laid.filter(|p| {
            cache_sized
                && p.root_ptr == std::ptr::from_ref(root) as usize
                && p.memo_frame == self.memos.frame
                && p.theme_gen == self.theme_gen
                && p.scroll_gen == self.scroll_gen
                && p.viewport_bits == [f32_bits(self.viewport.w), f32_bits(self.viewport.h)]
                && self.scroll_set_this_frame.is_empty()
                && self.slots.get(p.root_slot).is_some()
        });
        let (root_slot, min_sz, pref_sz) = if let Some(p) = reuse_pre_laid {
            (p.root_slot, p.min_sz, p.pref_sz)
        } else {
            self.slots.begin_frame_stats();
            let et_key = env_text_key(self.default_font.as_ref(), &self.theme);
            let root_slot = {
                let rec_env = ReconcileEnv {
                    memos: &self.memos,
                    rects: &self.rects,
                    scroll_offsets: &self.scroll_offsets,
                    hovered_scrollbar: self.hovered_scrollbar,
                    active_scrollbar: self.active_scrollbar.map(|s| (s.scroll_id, s.axis)),
                    default_font: self.default_font.as_ref(),
                    theme: &self.theme,
                    theme_gen: self.theme_gen,
                    env_text_key: et_key,
                    cache_sized,
                };
                self.slots.reconcile(root, &rec_env)
            };
            self.memos.clear_dirty_flags();
            let ((min_sz, pref_sz), geom_changed, ran_layout) = layout_slots(
                &mut self.slots,
                &mut self.layout_scratch,
                root,
                root_slot,
                &self.memos,
                self.viewport,
                self.default_font.as_ref(),
                &self.theme,
                &self.scroll_offsets,
                &self.rects,
            );
            if ran_layout {
                self.layout_passes += 1;
            }
            if geom_changed {
                self.layout_gen += 1;
            }
            (root_slot, min_sz, pref_sz)
        };
        if self.apply_layout_springs(root, root_slot) {
            self.layout_gen += 1;
            self.animating_requested = true;
        }
        (self.min_size, self.preferred_size) = (min_sz, pref_sz);
        let t2 = std::time::Instant::now();

        self.overlay_rects.clear();
        self.last_scene.node_count = 0;

        self.slots.emit_frame += 1;
        let curr_emit_frame = self.slots.emit_frame;
        let prev_emit_frame = curr_emit_frame - 1;

        let mut prev_emit = std::mem::take(&mut self.slots.prev_emit);
        prev_emit.cmds = std::mem::take(&mut self.last_scene.commands);
        prev_emit.hits = std::mem::take(&mut self.hit_entries);
        prev_emit.groups = std::mem::take(&mut self.last_scene.groups);

        let mut curr_emit = std::mem::take(&mut self.slots.curr_emit);
        curr_emit.clear();
        let mut overlay = std::mem::take(&mut self.scratch_overlay);
        overlay.clear();
        let layer_pool = std::mem::take(&mut self.scratch_overlay_pool);

        self.keyed.begin_frame();
        crate::dsl::keyed_fns_frame();

        let mut ctx = EmitCtx {
            cache_sized,
            prev: prev_emit,
            curr: curr_emit,
            overlay,
            nested_stack: Vec::new(),
            deferred_overlays: Vec::new(),
            layer_pool,
            next_overlay_order: 1,
        };
        let mut root_ink = Ink::EMPTY;
        self.plane_ctx = PlaneContext::default();
        self.emit_slot(
            root,
            owned,
            root_slot,
            None,
            0,
            false,
            None,
            false,
            prev_emit_frame,
            curr_emit_frame,
            &mut ctx,
            &mut root_ink,
        );
        let EmitCtx {
            mut prev,
            mut curr,
            mut overlay,
            nested_stack,
            deferred_overlays,
            layer_pool,
            ..
        } = ctx;
        debug_assert!(nested_stack.is_empty());
        debug_assert!(deferred_overlays.is_empty());

        // Populate interaction & layout lookup tables from the compact flat `curr` emit buffers.
        self.rects.clear();
        self.rects.extend(curr.rects.iter().copied());
        // If a full build during a viewport-changed frame read any `ui.rect()`/`ui.surface_flags()`
        // whose laid-out rect changed after layout, request ONE bounded corrective frame without
        // replaying input or rebuilding twice inside a single tick.
        if !cache_sized && self.viewport_changed_this_frame {
            let lr = self.layout_reads.borrow();
            self.rect_read_stale_after_resize = lr
                .rects
                .iter()
                .any(|&(id, prev)| rect_bits(prev) != rect_bits(self.rects.get(&id).copied()));
        }
        self.disabled_ids.clear();
        self.disabled_ids.extend_from_slice(&curr.disabled);
        self.ancestry.clear();
        for &(c, p) in &curr.ancestry {
            self.ancestry.link(c, p);
        }
        self.focus_order.clear();
        self.focus_order.extend_from_slice(&curr.focus);
        self.text_input_ids.clear();
        self.text_input_ids.extend_from_slice(&curr.text_inputs);
        self.scroll_bounds.clear();
        self.scroll_bounds
            .extend(curr.scroll_bounds.iter().copied());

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

        let base_cmd_len = curr.cmds.len();
        self.last_scene.keyed.clear();
        for ms in &curr.memo_spans {
            self.last_scene.keyed.push(crate::KeyedSpan {
                drawing: ms.drawing,
                start: ms.start as usize,
                len: ms.len as usize,
            });
        }
        for ms in overlay.keyed.drain(..) {
            self.last_scene.keyed.push(crate::KeyedSpan {
                drawing: ms.drawing,
                start: ms.start as usize + base_cmd_len,
                len: ms.len as usize,
            });
        }
        #[cfg(feature = "surface-tree")]
        {
            self.slots.overlay_base = base_cmd_len;
            for (slot, range) in overlay.drawn.drain(..) {
                self.slots.slot_mut(slot).overlay_cmds = Some(range);
            }
        }
        curr.cmds.append(&mut overlay.cmds);
        curr.hits.append(&mut overlay.hits);

        // Paint active tooltip above all overlay depths.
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
            curr.cmds.push(PaintCmd::Quad {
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
            curr.cmds.push(PaintCmd::Text {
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
                features: Vec::new(),
                align: TextAlign::Start,
                max_lines: None,
                wrap: false,
            });
        }
        (
            self.last_scene.commands,
            self.last_scene.groups,
            self.hit_entries,
        ) = (
            std::mem::take(&mut curr.cmds),
            std::mem::take(&mut curr.groups),
            std::mem::take(&mut curr.hits),
        );
        // Double-buffer swap: `curr` (with side-table slices intact) becomes next frame's `prev_emit`,
        // and cleared `prev` is retained as next frame's scratch `curr_emit` (zero reallocations).
        prev.clear();
        self.slots.prev_emit = curr;
        self.slots.curr_emit = prev;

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
        if !cache_sized {
            self.focus_traps.clear();
            self.focus_traps.append(&mut self.pending_focus_traps);
            self.frame_ime_rect = self.pending_ime_rect.take();
        }
        // Prune keyboard focus if the focused element was not emitted in this frame or became disabled.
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
        // Evict focus held outside a live modal focus trap so Enter/text cannot leak behind it:
        // redirect to the first focusable control inside the trap (preserving `focus_visible`),
        // or clear focus if the trap contains zero focusable controls.
        if let Some(scope) = self.active_focus_trap()
            && let Some(focused_id) = self.focused
            && !self.ancestry.within(Some(focused_id), scope)
        {
            match self
                .focus_order
                .iter()
                .copied()
                .find(|&id| self.ancestry.within(Some(id), scope))
            {
                Some(id) => self.focused = Some(id),
                None => (self.focused, self.focus_visible) = (None, false),
            }
        }
        self.slots.evict_budgeted();
        self.memos.end_frame();
        self.clipboard_write_result = None;
        self.stages = FrameStages {
            scroll_keys: t1 - t0,
            layout: t2 - t1,
            emit: t2.elapsed(),
        };
        (
            self.scratch_overlay,
            self.scratch_overlay_pool,
            self.frame_clipboard_out,
            self.frame_clipboard_request,
            self.frame_clipboard_image_request,
            self.frame_file_drag_out,
        ) = (
            overlay,
            layer_pool,
            self.pending_clipboard.take(),
            std::mem::take(&mut self.pending_clipboard_request),
            self.pending_clipboard_image_request.take(),
            self.pending_file_drag.take(),
        );
    }

    #[inline]
    pub(crate) fn take_frame_clipboard(&mut self) -> Option<String> {
        self.frame_clipboard_out.take()
    }
    #[inline]
    pub(crate) fn take_frame_clipboard_request(&mut self) -> bool {
        std::mem::take(&mut self.frame_clipboard_request)
    }
    #[inline]
    pub(crate) fn take_frame_clipboard_image_request(&mut self) -> Option<ClipboardImageRequest> {
        self.frame_clipboard_image_request.take()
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
        request_clipboard: bool,
        request_clipboard_image: Option<ClipboardImageRequest>,
        file_drag: Option<(Vec<std::path::PathBuf>, Option<morf_os::dnd::DragPreview>)>,
    ) {
        let request_clipboard_image = request_clipboard_image
            .filter(|req| req.id.is_valid() && self.active_clipboard_image_request == Some(req.id));
        (
            self.edits,
            self.frame_clipboard_out,
            self.frame_clipboard_request,
            self.frame_clipboard_image_request,
            self.frame_file_drag_out,
        ) = (
            edits,
            clipboard,
            request_clipboard,
            request_clipboard_image,
            file_drag,
        );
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
                        let min_order = self.top_overlay_order(p, None);
                        let e = self.hit_entries.iter().rev().find(|e| {
                            !e.disabled && e.overlay_order >= min_order && e.contains(p)
                        })?;
                        Some(self.receiver(e))
                    })
                })
                .map_or(Cursor::Default, |e| e.cursor)
        };
        let ime = self.focused.and_then(|focused_id| {
            if let Some((ime_id, local)) = self.frame_ime_rect
                && ime_id == focused_id
                && local.x.is_finite()
                && local.y.is_finite()
                && local.w.is_finite()
                && local.h.is_finite()
                && let Some(host) = self
                    .rects
                    .get(&focused_id)
                    .copied()
                    .or_else(|| find_hit(focused_id).map(|e| e.rect))
            {
                let w = local.w.max(1.0).min(host.w.max(1.0));
                let h = local.h.max(1.0).min(host.h.max(1.0));
                let max_x = (host.x + host.w - w).max(host.x);
                let max_y = (host.y + host.h - h).max(host.y);
                let x = (host.x + local.x).clamp(host.x, max_x);
                let y = (host.y + local.y).clamp(host.y, max_y);
                return Some((Vec2::new(x, y), Size::new(w, h)));
            }
            if !self.focus_is_text() {
                return None;
            }
            find_hit(focused_id)
                .map(|e| (Vec2::new(e.rect.x, e.rect.y), Size::new(e.rect.w, e.rect.h)))
        });
        let animating = self.is_animating();
        let repaint_after = if animating {
            Some(Duration::from_millis(16))
        } else {
            [self.next_blink_deadline(), self.next_tooltip_deadline()]
                .into_iter()
                .flatten()
                .reduce(f64::min)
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
            request_clipboard: self.frame_clipboard_request,
            request_clipboard_image: self.frame_clipboard_image_request,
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

    fn stamp_effect_time(&mut self, effects: &mut crate::EffectChain) -> bool {
        if !effects.reads_time() {
            return false;
        }
        self.animating_requested = true;
        let t = self.clock_s as f32;
        for ef in &mut effects.effects {
            if let crate::Effect::Custom { effect, time, .. } = ef
                && effect.reads_time
            {
                *time = t;
            }
        }
        true
    }

    /// Emits `slot_id`, splicing directly from `ctx.prev` in O(1) when the entire subtree is clean,
    /// or re-emitting only dirty slots along the dirty path.
    /// Returns `(has_overlay, has_live_shader)` for upward propagation.
    #[allow(clippy::too_many_arguments)]
    fn emit_slot(
        &mut self,
        el: &mut El,
        owned: bool,
        slot_id: SlotId,
        parent: Option<Id>,
        overlay_order: u32,
        parent_disabled: bool,
        clip_rect: Option<Rect>,
        inside_memo: bool,
        prev_emit_frame: u64,
        curr_emit_frame: u64,
        ctx: &mut EmitCtx,
        parent_ink: &mut Ink,
    ) -> (bool, bool) {
        let clip_bits = rect_bits(clip_rect);
        // Fast path: clean retained subtree splices directly from `ctx.prev` into `ctx.curr` in O(1).
        let can_splice = {
            let s = self.slots.slot(slot_id);
            !s.dirty.intersects(DirtyFlags::ANY_EMIT)
                && s.emit.valid
                && s.emit.emit_frame == prev_emit_frame
                && !s.emit.has_overlay
                && !s.emit.has_live_shader
                && overlay_order == 0
                && s.emit.parent_id == parent
                && s.emit.parent_disabled == parent_disabled
                && s.emit.clip_bits == clip_bits
                && s.emit.theme_gen == self.theme_gen
                && s.emit.plane_ctx == self.plane_ctx
                && s.emit.inside_memo == inside_memo
        };
        if can_splice {
            let (old_ranges, drawing, node_count, ink, is_memo) = {
                let s = self.slots.slot(slot_id);
                (
                    s.emit.ranges.clone(),
                    s.emit.drawing,
                    s.emit.node_count,
                    s.emit.ink,
                    s.is_memo,
                )
            };
            let (new_ranges, delta) =
                ctx.curr
                    .splice_from(&mut ctx.prev, &old_ranges, inside_memo, is_memo, drawing);
            {
                let s = self.slots.slot_mut(slot_id);
                s.emit.ranges = new_ranges;
                s.emit.emit_frame = curr_emit_frame;
                s.child_shift.add_assign(delta);
                s.propagated_frame = Some(curr_emit_frame);
            }
            self.last_scene.node_count += node_count as usize;
            parent_ink.merge(ink);
            self.slots.stats.spliced_slots += 1;
            return (false, false);
        }

        // Dirty path: lazily push down any accumulated shift from previous spliced frames.
        self.slots.push_down_shift(slot_id);

        if let ElKind::Memo(uid, id) = el.kind {
            if self.memos.owns(uid) {
                let Some(mut entry) = self.memos.take_slot(uid, id) else {
                    return (false, false);
                };
                let res = self.emit_slot_resolved(
                    &mut entry.el,
                    false,
                    slot_id,
                    true,
                    parent,
                    overlay_order,
                    parent_disabled,
                    clip_rect,
                    inside_memo,
                    prev_emit_frame,
                    curr_emit_frame,
                    ctx,
                    parent_ink,
                );
                self.memos.put_slot(uid, id, entry);
                return res;
            }
            if let Some(mut cloned) = self.memos.cross_els.remove(&(uid, id)) {
                let res = self.emit_slot_resolved(
                    &mut cloned,
                    false,
                    slot_id,
                    false,
                    parent,
                    overlay_order,
                    parent_disabled,
                    clip_rect,
                    inside_memo,
                    prev_emit_frame,
                    curr_emit_frame,
                    ctx,
                    parent_ink,
                );
                self.memos.cross_els.insert((uid, id), cloned);
                return res;
            }
            if let Some(mut entry) = self.memos.shared.remove(&(uid, id)) {
                let res = self.emit_slot_resolved(
                    &mut entry.el,
                    false,
                    slot_id,
                    false,
                    parent,
                    overlay_order,
                    parent_disabled,
                    clip_rect,
                    inside_memo,
                    prev_emit_frame,
                    curr_emit_frame,
                    ctx,
                    parent_ink,
                );
                self.memos.shared.insert((uid, id), entry);
                return res;
            }
            return (false, false);
        }

        self.emit_slot_resolved(
            el,
            owned,
            slot_id,
            false,
            parent,
            overlay_order,
            parent_disabled,
            clip_rect,
            inside_memo,
            prev_emit_frame,
            curr_emit_frame,
            ctx,
            parent_ink,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_slot_resolved(
        &mut self,
        el: &mut El,
        owned: bool,
        slot_id: SlotId,
        slot_is_memo: bool,
        parent: Option<Id>,
        overlay_order: u32,
        parent_disabled: bool,
        clip_rect: Option<Rect>,
        inside_memo: bool,
        prev_emit_frame: u64,
        curr_emit_frame: u64,
        ctx: &mut EmitCtx,
        parent_ink: &mut Ink,
    ) -> (bool, bool) {
        if let ElKind::Memo(_, _) = el.kind {
            return self.emit_slot(
                el,
                owned,
                slot_id,
                parent,
                overlay_order,
                parent_disabled,
                clip_rect,
                inside_memo,
                prev_emit_frame,
                curr_emit_frame,
                ctx,
                parent_ink,
            );
        }
        let outer_plane_ctx = self.plane_ctx;
        self.plane_ctx = outer_plane_ctx.enter(el.plane, el.accent);

        let starts = ctx.curr.snapshot_starts();
        let (nc0, ov_cmd0, ov_hit0, ov_rect0) = (
            self.last_scene.node_count,
            ctx.overlay.cmds.len(),
            ctx.overlay.hits.len(),
            self.overlay_rects.len(),
        );
        let slot_has_overlay_desc = self.slots.slot(slot_id).has_overlay_descendant;
        let publish_memo_here =
            slot_is_memo && !inside_memo && overlay_order == 0 && !slot_has_overlay_desc;
        let child_inside_memo = inside_memo || publish_memo_here;
        self.last_scene.node_count += 1;
        let laid = self.slots.slot(slot_id).layout;
        let is_nested_overlay = overlay_order > 0 && el.overlay;
        let order = if el.overlay {
            if is_nested_overlay {
                ctx.push_nested_layer();
            }
            ctx.alloc_overlay_order()
        } else {
            overlay_order
        };
        let deferred_mark = ctx.deferred_overlays.len();
        #[cfg(feature = "surface-tree")]
        let overlay_start = ctx.active_overlay_mut().cmds.len() as u32;
        let (is_overlay, is_disabled, is_text, rect) = (
            order > 0,
            parent_disabled || el.disabled,
            matches!(
                el.kind,
                ElKind::Text(_) | ElKind::Icon(_) | ElKind::Image(_)
            ),
            laid.rect,
        );
        let eff_clip = if el.overlay { None } else { clip_rect };
        let pass_through_buttons = el
            .rare
            .as_deref()
            .and_then(|r| r.pass_through_buttons)
            .unwrap_or_default();
        if el.overlay && !el.pass_through && rect.w > 0.0 && rect.h > 0.0 {
            self.overlay_rects.push(OverlayRect {
                rect,
                pass_through_buttons,
                order,
            });
        }
        let mut has_live_shader = false;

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
                collect_union_slot_rects(el, slot_id, &self.memos, &self.slots, &mut union_rects);
                let convex = resolve_radii(el.style.radius, rect)[0];
                let concave = r.concave_radius.unwrap_or(0.0);
                let Some(p) = morf_geometry::vector::Path::union_rects_filleted_if_compound(
                    &union_rects,
                    convex,
                    concave,
                ) else {
                    union_rects.clear();
                    return None;
                };
                is_union_outline = true;
                Some(std::sync::Arc::new(p))
            });
        let shape_rect = outline_path
            .as_deref()
            .map_or(rect, |p| to_core(p.bounds()));
        let el_cursor = el.rare.as_ref().and_then(|r| r.cursor);
        let already_selected = el.a11y.as_deref().is_some_and(|a| {
            matches!(a.role, A11yRole::Tab | A11yRole::Radio | A11yRole::Option)
                && a.value.as_deref().is_some_and(|v| {
                    v.eq_ignore_ascii_case("selected")
                        || v.eq_ignore_ascii_case("checked")
                        || v.eq_ignore_ascii_case("true")
                })
        });
        let push_hit = |ctx: &mut EmitCtx, id: Id, cursor: Cursor, el: &mut El| -> Option<usize> {
            let capture_buttons = el.rare.as_deref().and_then(|r| r.capture_buttons);
            let hit_rect = eff_clip.map_or(shape_rect, |c| intersect_core(shape_rect, c));
            if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                let tip = if owned {
                    el.tip.take().map(std::sync::Arc::<str>::from)
                } else {
                    el.tip.as_deref().map(std::sync::Arc::<str>::from)
                };
                let hits = ctx.hits(is_overlay);
                let idx = hits.len();
                hits.push(HitEntry {
                    id,
                    rect: hit_rect,
                    path: outline_path.clone(),
                    cursor,
                    tip,
                    disabled: is_disabled,
                    already_selected,
                    visual_hash: 0,
                    overlay_order: order,
                    scrollbar: None,
                    capture_buttons,
                    pass_through_buttons,
                    takes_input: el.focusable || el_cursor.is_some() || capture_buttons.is_some(),
                });
                Some(idx)
            } else {
                None
            }
        };
        let mut pushed_hit_idx = None;
        let (scroll_x, scroll_y) = el.resolved_scroll_axes();
        if let Some(id) = el.id {
            ctx.curr.rects.push((id, rect));
            if is_disabled {
                ctx.curr.disabled.push(id);
            }
            if let Some(p) = parent {
                ctx.curr.ancestry.push((id, p));
            }
            if el.focusable && !is_disabled {
                ctx.curr.focus.push(id);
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
                ctx.curr.scroll_bounds.push((id, bounds));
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
                pushed_hit_idx = push_hit(
                    ctx,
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
            pushed_hit_idx = push_hit(ctx, Id::default(), cursor, el);
        }
        if self.accessibility
            && let (Some(id), Some(a)) = (el.id, &el.a11y)
        {
            ctx.curr.access.push((id, (**a).clone()));
        }
        if let (Some(id), Some(a)) = (el.id, &el.a11y)
            && matches!(a.role, A11yRole::TextBox | A11yRole::SpinButton)
            && !is_disabled
        {
            ctx.curr
                .text_inputs
                .push((id, a.role == A11yRole::SpinButton));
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
        let start = ctx.curr.cmds.len();
        let group_slot =
            (!is_overlay && !clipped_out && !has_layer && (el.children.len() >= 4 || slot_is_memo))
                .then(|| {
                    let idx = ctx.curr.groups.len();
                    ctx.curr.groups.push(GroupSpan {
                        start,
                        len: 0,
                        bounds: Rect::default(),
                        hash: 0,
                    });
                    idx
                });
        let mut slot_ink = Ink::EMPTY;
        let outer_ink: &mut Ink = &mut slot_ink;
        if !clipped_out
            && !is_text
            && ex_opt.is_none_or(|e| e.opacity.unwrap_or(1.0) > 0.0)
            && rect.w > 0.0
            && rect.h > 0.0
        {
            if let Some(blur_px) = ex_opt.and_then(|e| e.backdrop_blur)
                && blur_px > 0.0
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
            {
                outer_ink.open = true;
                let mut effects = chain.clone();
                if self.stamp_effect_time(&mut effects) {
                    has_live_shader = true;
                }
                ctx.cmds(is_overlay).push(PaintCmd::BackdropEffect {
                    rect,
                    radius: rads,
                    effects,
                    tint: Color::from_rgba8(0, 0, 0, 0),
                });
            }
        }
        if has_layer && let Some(ex) = ex_opt {
            outer_ink.open = true;
            let mut effects = ex.effects.clone().unwrap_or_default();
            if self.stamp_effect_time(&mut effects) {
                has_live_shader = true;
            }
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

        #[cfg(feature = "surface-tree")]
        let mut surface_cap = crate::surface::SurfaceCapture::new(el);

        if !clipped_out
            && let Some(k) = el.rare.as_ref().and_then(|r| r.weld_k)
            && !el.children.is_empty()
        {
            let child_slots = &self.slots.slot(slot_id).children;
            let plates: Vec<(Rect, f32)> = el
                .children
                .iter()
                .enumerate()
                .filter(|(_, c)| !self.memos.resolve(c).overlay)
                .map(|(i, c)| {
                    let cr = self.slots.slot(child_slots[i]).layout.rect;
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
            #[cfg(feature = "surface-tree")]
            {
                surface_cap.record_color(fill, true);
                surface_cap.record_border(stroke.as_ref(), bounds);
            }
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
            let stroke = self
                .resolve_border(&el.style, rect)
                .or_else(|| self.high_contrast_edge(el));
            #[cfg(feature = "surface-tree")]
            {
                surface_cap.record_fill(fill.as_ref(), rect);
                surface_cap.record_border(stroke.as_ref(), rect);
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
                if sp.shader.reads_time || sp.shader.reads_pointer {
                    has_live_shader = true;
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
        #[cfg(feature = "surface-tree")]
        surface_cap.record_border(late_union_stroke.as_ref(), rect);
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
                    #[cfg(feature = "surface-tree")]
                    surface_cap.record_text(&text, color);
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
                    let (axes, features, align, max_lines, wrap) = el.rare.as_mut().map_or(
                        (Vec::new(), Vec::new(), TextAlign::Start, None, false),
                        |r| {
                            (
                                if owned {
                                    std::mem::take(&mut r.axes)
                                } else {
                                    r.axes.clone()
                                },
                                if owned {
                                    std::mem::take(&mut r.features)
                                } else {
                                    r.features.clone()
                                },
                                r.text_align,
                                if is_icon { None } else { r.max_lines },
                                !is_icon && r.wrap_text,
                            )
                        },
                    );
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
                            &features,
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
                            features,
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
                    let cmd_start = ctx.cmds(is_overlay).len() as u32;
                    let mut keyed_drawing = None;
                    match content {
                        CanvasContent::Fixed(draws) => {
                            let cmds = ctx.cmds(is_overlay);
                            for d in draws.iter() {
                                let d = d.transform(1.0, 1.0, rect.x, rect.y);
                                let d = if let Some(a) = rot {
                                    d.rotate_around(cx, cy, a)
                                } else {
                                    d
                                };
                                if let Some(b) = d.fast_bounds() {
                                    inner_ink.add(to_core(b));
                                }
                                cmds.push(PaintCmd::Draw(d));
                            }
                        }
                        CanvasContent::Unit(draws) => {
                            let cmds = ctx.cmds(is_overlay);
                            for d in draws.iter() {
                                let d = d.transform(rect.w, rect.h, rect.x, rect.y);
                                let d = if let Some(a) = rot {
                                    d.rotate_around(cx, cy, a)
                                } else {
                                    d
                                };
                                if let Some(b) = d.fast_bounds() {
                                    inner_ink.add(to_core(b));
                                }
                                cmds.push(PaintCmd::Draw(d));
                            }
                        }
                        CanvasContent::Sized(cb) => {
                            if !owned && cache_sized && rot.is_none() {
                                let cmds = ctx.cmds(is_overlay);
                                let (b, drawing) = self.sized.emit(cb, rect, plane_ctx, cmds);
                                inner_ink.add_shifted(b, 0.0, 0.0);
                                keyed_drawing = Some(drawing);
                            } else {
                                let cmds = ctx.cmds(is_overlay);
                                for d in (cb.0)(rect) {
                                    let d = if let Some(a) = rot {
                                        d.rotate_around(cx, cy, a)
                                    } else {
                                        d
                                    };
                                    if let Some(b) = d.fast_bounds() {
                                        inner_ink.add(to_core(b));
                                    }
                                    cmds.push(PaintCmd::Draw(d));
                                }
                            }
                        }
                        CanvasContent::Keyed(key, cb) => {
                            if let Some(a) = rot {
                                let cmds = ctx.cmds(is_overlay);
                                for d in (cb.0)(rect) {
                                    let d = d
                                        .transform(1.0, 1.0, rect.x, rect.y)
                                        .rotate_around(cx, cy, a);
                                    if let Some(b) = d.fast_bounds() {
                                        inner_ink.add(to_core(b));
                                    }
                                    cmds.push(PaintCmd::Draw(d));
                                }
                            } else {
                                let cmds = ctx.cmds(is_overlay);
                                let (b, drawing) = self.keyed.emit(*key, rect, plane_ctx, cb, cmds);
                                inner_ink.add_shifted(b, rect.x, rect.y);
                                keyed_drawing = Some(drawing);
                            }
                        }
                    }
                    if let Some(drawing) = keyed_drawing {
                        let span = MemoKeyedSpan {
                            start: cmd_start,
                            len: 1,
                            drawing,
                        };
                        if is_overlay {
                            ctx.push_overlay_keyed(span);
                        } else if !child_inside_memo {
                            ctx.curr.memo_spans.push(span);
                        }
                    }
                }
                _ => {}
            }
        }

        let (child_clip, next_parent) = (
            if el.clip {
                Some(eff_clip.map_or(rect, |c| intersect_core(rect, c)))
            } else {
                eff_clip
            },
            el.id.or(parent),
        );
        let mut child_has_overlay = false;
        if is_fits {
            if let Some(idx) = laid.fits_chosen
                && let Some(cid) = self.slots.slot(slot_id).children.get(idx).copied()
            {
                let (ov, ls) = self.emit_slot(
                    &mut el.children[idx],
                    owned,
                    cid,
                    next_parent,
                    order,
                    is_disabled,
                    child_clip,
                    child_inside_memo,
                    prev_emit_frame,
                    curr_emit_frame,
                    ctx,
                    inner_ink,
                );
                child_has_overlay |= ov;
                has_live_shader |= ls;
            }
        } else {
            for (i, child) in el.children.iter_mut().enumerate() {
                let cid = self.slots.slot(slot_id).children[i];
                let (ov, ls) = self.emit_slot(
                    child,
                    owned,
                    cid,
                    next_parent,
                    order,
                    is_disabled,
                    child_clip,
                    child_inside_memo,
                    prev_emit_frame,
                    curr_emit_frame,
                    ctx,
                    inner_ink,
                );
                child_has_overlay |= ov;
                has_live_shader |= ls;
            }
        }

        let no_scrollbar = el.rare.as_deref().is_some_and(|r| r.no_scrollbar);
        if !clipped_out && el.scroll && !no_scrollbar {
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

            let axes = [
                (
                    show_v,
                    Axis::Y,
                    rect.y + pad_top,
                    inner_h,
                    laid.content_h,
                    raw_off.y,
                ),
                (
                    show_h,
                    Axis::X,
                    rect.x + pad_left,
                    inner_w,
                    laid.content_w,
                    raw_off.x,
                ),
            ];
            for (show, axis, track_start, viewport_len, content_len, off) in axes {
                if !show {
                    continue;
                }
                let track_len = (viewport_len - corner).max(0.0);
                if track_len <= 4.0 {
                    continue;
                }
                let max_scroll = (content_len - viewport_len).max(0.0);
                let clamped = off.clamp(0.0, max_scroll);
                let thumb_len = (track_len * (viewport_len / content_len).clamp(0.0, 1.0))
                    .max(SCROLLBAR_MIN_THUMB.min(track_len))
                    .min(track_len);
                let travel = (track_len - thumb_len).max(0.0);
                let thumb_start = track_start
                    + if max_scroll > 0.0 {
                        (clamped / max_scroll).clamp(0.0, 1.0) * travel
                    } else {
                        0.0
                    };
                let is_drag = el.id.is_some_and(|id| {
                    self.active_scrollbar
                        .is_some_and(|s| s.scroll_id == id && s.axis == axis)
                });
                let is_hov = el
                    .id
                    .is_some_and(|id| self.hovered_scrollbar == Some((id, axis)));
                let thick = if is_drag || is_hov {
                    SCROLLBAR_HOVER_THICKNESS
                } else {
                    SCROLLBAR_VISUAL_THICKNESS
                };
                let bar_rect =
                    |along_start: f32, along_len: f32, cross_len: f32, inset: f32| match axis {
                        Axis::Y => Rect {
                            x: rect.x + rect.w - inset - cross_len,
                            y: along_start,
                            w: cross_len,
                            h: along_len,
                        },
                        Axis::X => Rect {
                            x: along_start,
                            y: rect.y + rect.h - inset - cross_len,
                            w: along_len,
                            h: cross_len,
                        },
                    };
                if is_drag || is_hov {
                    let track_vis = bar_rect(track_start, track_len, thick, SCROLLBAR_EDGE_MARGIN);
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
                let tr = bar_rect(thumb_start, thumb_len, thick, SCROLLBAR_EDGE_MARGIN);
                inner_ink.add(tr);
                ctx.cmds(is_overlay).push(PaintCmd::Quad {
                    rect: tr,
                    radius: [thick * 0.5; 4],
                    squircle_n: 2.0,
                    fill: Some(Paint::Solid(thumb_color.to_linear_rgba().to_array())),
                    stroke: None,
                });
                if let Some(id) = el.id {
                    let cross_bound = match axis {
                        Axis::Y => rect.w,
                        Axis::X => rect.h,
                    };
                    let gutter = bar_rect(
                        track_start,
                        track_len,
                        SCROLLBAR_HIT_GUTTER.min(cross_bound),
                        0.0,
                    );
                    let hit_rect = eff_clip.map_or(gutter, |c| intersect_core(gutter, c));
                    if hit_rect.w > 0.0 && hit_rect.h > 0.0 {
                        ctx.hits(is_overlay).push(HitEntry {
                            id: Id::default(),
                            rect: hit_rect,
                            path: None,
                            cursor: Cursor::Pointer,
                            tip: None,
                            disabled: is_disabled,
                            already_selected: false,
                            visual_hash: 0,
                            overlay_order: order,
                            scrollbar: Some(ScrollbarHit {
                                scroll_id: id,
                                axis,
                                track_start,
                                track_len,
                                thumb_start,
                                thumb_len,
                                content_len,
                                viewport_len,
                            }),
                            capture_buttons: None,
                            pass_through_buttons: Buttons::default(),
                            takes_input: true,
                        });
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

        #[cfg(feature = "surface-tree")]
        if is_overlay {
            let layer = ctx.active_overlay_mut();
            let end = layer.cmds.len() as u32;
            layer.drawn.push((slot_id, overlay_start..end));
        }

        if el.overlay {
            ctx.finish_overlay_context(is_nested_overlay, deferred_mark);
        }

        let has_overlay = is_overlay
            || child_has_overlay
            || ctx.overlay.cmds.len() > ov_cmd0
            || ctx.overlay.hits.len() > ov_hit0
            || self.overlay_rects.len() > ov_rect0;
        let cmd_len = ctx.curr.cmds.len() - start;

        if let Some(hit_idx) = pushed_hit_idx {
            let mut vh = crate::draw_hash::Mix64::new();
            vh.u32(u32::from(is_disabled) | (u32::from(already_selected) << 1));
            if let Some(entry) = ctx.hits(is_overlay).get(hit_idx) {
                vh.rect(entry.rect);
            }
            if let Some(a) = el.a11y.as_deref() {
                vh.bytes(a.name.as_bytes());
                vh.bytes(a.role.as_str().as_bytes());
                if let Some(v) = a.value.as_deref() {
                    vh.bytes(v.as_bytes());
                }
            }
            let cmd_slice = if is_overlay {
                &ctx.overlay.cmds[ov_cmd0..]
            } else {
                &ctx.curr.cmds[start..]
            };
            for cmd in cmd_slice {
                vh.u64(crate::renderer::hash_cmd(cmd));
            }
            if let Some(entry) = ctx.hits(is_overlay).get_mut(hit_idx) {
                entry.visual_hash = vh.finish();
            }
        }

        if let Some(gslot) = group_slot
            && !has_overlay
            && !has_live_shader
            && cmd_len >= 4
            && let Some(bounds) = slot_ink.rect()
        {
            let hash = hash_group_span(
                &ctx.curr.cmds,
                &ctx.curr.groups,
                gslot + 1,
                start,
                cmd_len,
                bounds,
            );
            ctx.curr.groups[gslot] = GroupSpan {
                start,
                len: cmd_len,
                bounds,
                hash,
            };
        }

        let drawing = crate::KeyedSpan::fresh_drawing();
        if publish_memo_here && !has_overlay && !has_live_shader {
            ctx.curr
                .memo_spans
                .truncate(starts.memo_spans_start() as usize);
            if cmd_len > 0 {
                ctx.curr.memo_spans.push(MemoKeyedSpan {
                    start: starts.cmds_start(),
                    len: cmd_len as u32,
                    drawing,
                });
            }
        }

        #[cfg(feature = "surface-tree")]
        let surface_plane = self.plane_ctx.plane;

        self.plane_ctx = outer_plane_ctx;
        let ranges = ctx.curr.finish_ranges(starts);
        let node_count = (self.last_scene.node_count - nc0) as u32;
        {
            let s = self.slots.slot_mut(slot_id);
            s.emit.ranges = ranges;
            s.emit.emit_frame = curr_emit_frame;
            s.emit.drawing = drawing;
            s.emit.node_count = node_count;
            s.emit.ink = slot_ink;
            s.emit.parent_id = parent;
            s.emit.parent_disabled = parent_disabled;
            s.emit.clip_bits = rect_bits(clip_rect);
            s.emit.theme_gen = self.theme_gen;
            s.emit.plane_ctx = outer_plane_ctx;
            s.emit.valid = overlay_order == 0 && !has_overlay && !has_live_shader;
            s.emit.has_overlay = has_overlay;
            s.emit.has_live_shader = has_live_shader;
            s.emit.inside_memo = inside_memo;
            #[cfg(feature = "surface-tree")]
            surface_cap.write_to_slot(s, el, owned, is_disabled, is_overlay, surface_plane, rads);
            #[cfg(feature = "surface-tree")]
            {
                s.overlay_cmds = None;
            }
            s.child_shift = EmitShift::default();
            s.propagated_frame = None;
            s.dirty = DirtyFlags::NONE;
        }
        self.slots.stats.emitted_slots += 1;
        if !is_overlay && !clipped_out {
            parent_ink.merge(slot_ink);
        }
        (has_overlay, has_live_shader)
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
            paint: match s {
                // A see-through line is decoration; under high contrast it becomes an edge.
                Fill::Color(c) if self.system_high_contrast && c.0.a > 0.0 && c.0.a < 1.0 => {
                    Paint::Solid(self.colors.edge.to_linear_rgba().to_array())
                }
                _ => self.resolve_fill(s, rect),
            },
            width: ex.stroke_width.unwrap_or(1.0),
            align: ex.border_align.unwrap_or_default(),
        })
    }

    pub fn edit(&self, id: impl Into<Id>) -> Option<Edit> {
        let t = self.listen(id);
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
        self.gesture.cancel();
        if let Some(id) = self.active.take() {
            self.edits.push((id, Edit::End));
        }
        self.active_button = None;
        self.press_pos = None;
        (
            self.hovered,
            self.focused,
            self.focus_visible,
            self.active_scrollbar,
            self.hovered_scrollbar,
        ) = (None, None, false, None, None);
        self.held_by = [None; 3];
        self.last_click = None;
        (self.grip_drag, self.pending_host_resize) = (None, None);
        self.edits.clone()
    }
    pub fn cancel(&mut self) {
        self.invalidate_clipboard_image_requests();
        self.gesture.cancel();
        self.held_keys.clear();
        self.held_physical_keys.clear();
        (self.focused, self.focus_visible) = (None, false);
        self.held_by = [None; 3];
        self.last_click = None;
        self.press_pos = None;
        self.active_button = None;
        self.last_buttons = Buttons::default();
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
        let taken = (self.focused == Some(id.into()) && !self.text_buf.is_empty())
            .then(|| std::mem::take(&mut self.text_buf));
        if taken.is_some() && self.focus_is_text() {
            self.text_edit_consumed.set(true);
        }
        taken
    }
    /// Take this frame's paste (the host's paste event). Exactly once.
    #[inline]
    pub fn take_paste(&mut self) -> Option<String> {
        let taken = self.paste_text.take();
        if taken.as_deref().is_some_and(|s| !s.is_empty()) && self.focus_is_text() {
            self.text_edit_consumed.set(true);
        }
        taken
    }
    /// The clipboard text the host offered with this frame's input (from Ctrl/Cmd+V or an
    /// on-demand [`Self::request_clipboard`] response).
    #[inline]
    pub fn clipboard_in(&self) -> Option<String> {
        self.input_clipboard.clone()
    }
    /// Take this frame's incoming clipboard text (from Ctrl/Cmd+V or an on-demand
    /// [`Self::request_clipboard`] response). Exactly once.
    #[inline]
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.input_clipboard_ready = false;
        self.input_clipboard.take()
    }
    /// Take the completed response to an on-demand [`Self::request_clipboard`], returning
    /// `Some(Some(text))` when text was available, `Some(None)` when the OS clipboard was
    /// empty or non-text, or `None` if no clipboard response arrived this frame.
    #[inline]
    pub fn take_clipboard_response(&mut self) -> Option<Option<String>> {
        if self.input_clipboard_ready {
            self.input_clipboard_ready = false;
            Some(self.input_clipboard.take())
        } else {
            None
        }
    }

    /// Borrows this frame's incoming clipboard image delivery, if any.
    #[inline]
    #[must_use]
    pub fn clipboard_image_in(&self) -> Option<&ClipboardImageDelivery> {
        self.input_clipboard_image
            .as_ref()
            .filter(|d| d.id.is_valid() && self.active_clipboard_image_request == Some(d.id))
    }

    /// Consumes this frame's incoming clipboard image delivery, if any.
    #[inline]
    pub fn take_clipboard_image(&mut self) -> Option<ClipboardImageDelivery> {
        let delivery = self
            .input_clipboard_image
            .take()
            .filter(|d| d.id.is_valid() && self.active_clipboard_image_request == Some(d.id));
        if delivery.is_some() {
            self.active_clipboard_image_request = None;
        }
        delivery
    }

    /// Consumes this frame's incoming clipboard image outcome ONLY when its request identifier
    /// matches `id` (and `id.is_valid()`). Leaves deliveries for other request IDs untouched.
    #[inline]
    pub fn take_clipboard_image_for(
        &mut self,
        id: ClipboardImageRequestId,
    ) -> Option<ClipboardImageOutcome> {
        if !id.is_valid()
            || self.active_clipboard_image_request != Some(id)
            || self
                .input_clipboard_image
                .as_ref()
                .is_none_or(|d| d.id != id)
        {
            return None;
        }
        self.active_clipboard_image_request = None;
        self.input_clipboard_image.take().map(|d| d.outcome)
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
        let root_id = key.join("overlay");
        ui.trap_focus(root_id);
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
        .id(root_id)
        .full()
        .center()
        .overlay()
    } else {
        El::empty().overlay()
    }
}

#[inline]
fn step_focus_order(order: &[Id], focused: Option<Id>, reverse: bool) -> Option<Id> {
    if order.is_empty() {
        return None;
    }
    let len = order.len();
    let idx = match focused.and_then(|f| order.iter().position(|&id| id == f)) {
        Some(i) if reverse => (i + len - 1) % len,
        Some(i) => (i + 1) % len,
        None if reverse => len - 1,
        None => 0,
    };
    Some(order[idx])
}
#[derive(Default)]
struct OverlayLayer {
    cmds: Vec<PaintCmd>,
    hits: Vec<HitEntry>,
    keyed: Vec<MemoKeyedSpan>,
    #[cfg(feature = "surface-tree")]
    drawn: Vec<(SlotId, std::ops::Range<u32>)>,
}
impl OverlayLayer {
    #[inline]
    fn clear(&mut self) {
        self.cmds.clear();
        self.hits.clear();
        self.keyed.clear();
        #[cfg(feature = "surface-tree")]
        self.drawn.clear();
    }
    #[inline]
    fn is_empty(&self) -> bool {
        self.cmds.is_empty() && self.hits.is_empty() && self.keyed.is_empty()
    }
    fn append_from(&mut self, child: &mut Self) {
        if child.is_empty() {
            return;
        }
        let base = self.cmds.len() as u32;
        for mut ms in child.keyed.drain(..) {
            ms.start = ms.start.saturating_add(base);
            self.keyed.push(ms);
        }
        #[cfg(feature = "surface-tree")]
        self.drawn.extend(
            child
                .drawn
                .drain(..)
                .map(|(slot, r)| (slot, r.start + base..r.end + base)),
        );
        self.cmds.append(&mut child.cmds);
        self.hits.append(&mut child.hits);
    }
}
struct EmitCtx {
    cache_sized: bool,
    prev: EmitBuffers,
    curr: EmitBuffers,
    overlay: OverlayLayer,
    nested_stack: Vec<OverlayLayer>,
    deferred_overlays: Vec<OverlayLayer>,
    layer_pool: Vec<OverlayLayer>,
    next_overlay_order: u32,
}
impl EmitCtx {
    #[inline]
    fn alloc_overlay_order(&mut self) -> u32 {
        let order = self.next_overlay_order;
        self.next_overlay_order = self.next_overlay_order.saturating_add(1);
        order
    }
    #[inline]
    fn push_nested_layer(&mut self) {
        let mut layer = self.layer_pool.pop().unwrap_or_default();
        layer.clear();
        self.nested_stack.push(layer);
    }
    #[inline]
    fn finish_overlay_context(&mut self, is_nested: bool, deferred_mark: usize) {
        if is_nested {
            let mut my_layer = self
                .nested_stack
                .pop()
                .expect("nested overlay stack balanced");
            for mut child in self.deferred_overlays.drain(deferred_mark..) {
                my_layer.append_from(&mut child);
                self.layer_pool.push(child);
            }
            if my_layer.is_empty() {
                self.layer_pool.push(my_layer);
            } else {
                self.deferred_overlays.push(my_layer);
            }
        } else if self.deferred_overlays.len() > deferred_mark {
            for mut child in self.deferred_overlays.drain(deferred_mark..) {
                self.overlay.append_from(&mut child);
                self.layer_pool.push(child);
            }
        }
    }
    #[inline]
    fn active_overlay_mut(&mut self) -> &mut OverlayLayer {
        self.nested_stack.last_mut().unwrap_or(&mut self.overlay)
    }
    #[inline]
    fn cmds(&mut self, is_overlay: bool) -> &mut Vec<PaintCmd> {
        if is_overlay {
            &mut self.active_overlay_mut().cmds
        } else {
            &mut self.curr.cmds
        }
    }
    #[inline]
    fn hits(&mut self, is_overlay: bool) -> &mut Vec<HitEntry> {
        if is_overlay {
            &mut self.active_overlay_mut().hits
        } else {
            &mut self.curr.hits
        }
    }
    #[inline]
    fn push_overlay_keyed(&mut self, span: MemoKeyedSpan) {
        self.active_overlay_mut().keyed.push(span);
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Ink {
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

fn collect_all_slot_rects(
    el: &El,
    slot_id: SlotId,
    memos: &MemoStore,
    slots: &SlotTree,
    out: &mut std::collections::HashMap<Id, Rect, crate::dsl::FastBuildHasher>,
) {
    let el = memos.resolve(el);
    let Some(s) = slots.get(slot_id) else {
        return;
    };
    if let Some(id) = el.id {
        out.insert(id, s.layout.rect);
    }
    if matches!(el.kind, ElKind::Fits) {
        if let Some(idx) = s.layout.fits_chosen
            && let Some(&cid) = s.children.get(idx)
        {
            collect_all_slot_rects(&el.children[idx], cid, memos, slots, out);
        }
    } else {
        for (i, c) in el.children.iter().enumerate() {
            if let Some(&cid) = s.children.get(i) {
                collect_all_slot_rects(c, cid, memos, slots, out);
            }
        }
    }
}

fn collect_watched_slot_rects(
    el: &El,
    slot_id: SlotId,
    memos: &MemoStore,
    slots: &SlotTree,
    watched: &[(Id, Option<Rect>)],
    found: &mut [Option<Rect>],
) {
    let el = memos.resolve(el);
    let Some(s) = slots.get(slot_id) else {
        return;
    };
    if let Some(id) = el.id {
        for (i, &(wid, _)) in watched.iter().enumerate() {
            if wid == id {
                found[i] = Some(s.layout.rect);
            }
        }
    }
    if matches!(el.kind, ElKind::Fits) {
        if let Some(idx) = s.layout.fits_chosen
            && let Some(&cid) = s.children.get(idx)
        {
            collect_watched_slot_rects(&el.children[idx], cid, memos, slots, watched, found);
        }
    } else {
        for (i, c) in el.children.iter().enumerate() {
            if let Some(&cid) = s.children.get(i) {
                collect_watched_slot_rects(c, cid, memos, slots, watched, found);
            }
        }
    }
}

fn collect_union_slot_rects(
    el: &El,
    slot_id: SlotId,
    memos: &MemoStore,
    slots: &SlotTree,
    out: &mut Vec<morf_geometry::Rect>,
) {
    let children = &slots.slot(slot_id).children;
    for (i, c) in el.children.iter().enumerate() {
        let mc = memos.resolve(c);
        if mc.overlay {
            continue;
        }
        let Some(&cid) = children.get(i) else {
            continue;
        };
        let cr = slots.slot(cid).layout.rect;
        if cr.w <= 0.0 || cr.h <= 0.0 {
            continue;
        }
        if mc.rare.as_deref().is_some_and(|r| r.union_weld) && !mc.children.is_empty() {
            collect_union_slot_rects(mc, cid, memos, slots, out);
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
    features: &[([u8; 4], bool)],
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
    let shaped = face.shape_text_with_fallbacks_and_features(text, size_px, axis_pairs, features);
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
    fn apply_layout_springs(&mut self, root: &El, root_slot: SlotId) -> bool {
        if !self.slots.slot(root_slot).has_spring_descendant {
            return false;
        }
        let dt = self.last_dt.clamp(0.0, 0.05);
        // Snap layout springs cleanly during viewport resizes so widgets track the new window
        // geometry without horizontal rubber-banding, while preserving normal spring animations.
        let motion_on = self.motion != MotionPolicy::Off && !self.viewport_changed_this_frame;
        let mut any_moving = false;
        let memos = &self.memos;
        let slots = &mut self.slots;
        let springs = &mut self.layout_springs;

        fn shift_slot_subtree(slots: &mut SlotTree, slot_id: SlotId, dx: f32, dy: f32) {
            let (changed, parent, child_len) = {
                let s = slots.slot_mut(slot_id);
                let new_x = s.target_rect.x + dx;
                let new_y = s.target_rect.y + dy;
                let changed = f32_bits(s.layout.rect.x) != f32_bits(new_x)
                    || f32_bits(s.layout.rect.y) != f32_bits(new_y);
                s.layout.rect.x = new_x;
                s.layout.rect.y = new_y;
                if changed {
                    s.dirty
                        .insert(DirtyFlags::DIRTY_PAINT.union(DirtyFlags::DIRTY_HIT));
                }
                (changed, s.parent, s.children.len())
            };
            if changed {
                slots.mark_ancestors(
                    parent,
                    DirtyFlags::DIRTY_SUBTREE_PAINT.union(DirtyFlags::DIRTY_SUBTREE_HIT),
                );
            }
            for i in 0..child_len {
                let cid = slots.slot(slot_id).children[i];
                shift_slot_subtree(slots, cid, dx, dy);
            }
        }

        #[expect(
            clippy::too_many_arguments,
            reason = "internal tree walk borrows disjoint Ui fields"
        )]
        fn walk_springs(
            el: &El,
            slot_id: SlotId,
            memos: &MemoStore,
            slots: &mut SlotTree,
            springs: &mut FastMap<Id, LayoutSpringState>,
            dt: f32,
            motion_on: bool,
            any_moving: &mut bool,
        ) {
            if !slots.slot(slot_id).has_spring_descendant {
                return;
            }
            let el = memos.resolve(el);
            if let Some(id) = el.id
                && let Some((period_s, damping)) = el.rare.as_deref().and_then(|r| r.layout_spring)
            {
                let tr = slots.slot(slot_id).target_rect;
                let target = [tr.x, tr.y];
                if !motion_on {
                    springs.insert(
                        id,
                        LayoutSpringState {
                            target,
                            offset: [0.0; 2],
                            vel: [0.0; 2],
                        },
                    );
                    shift_slot_subtree(slots, slot_id, 0.0, 0.0);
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
                    let omega = std::f32::consts::TAU / period_s.max(0.01);
                    let stiffness = omega * omega;
                    let damping_ratio = damping.clamp(0.1, 4.0);
                    let mut moving = false;
                    for axis in 0..2 {
                        let mut sp = morf_layout::motion::Spring {
                            value: st.offset[axis],
                            target: 0.0,
                            velocity: st.vel[axis],
                            stiffness,
                            damping_ratio,
                            pos_eps: 0.25,
                            vel_eps: 0.5,
                        };
                        let axis_moving = if dt > 0.0 {
                            sp.step(dt)
                        } else {
                            !sp.is_settled()
                        };
                        st.offset[axis] = sp.value;
                        st.vel[axis] = sp.velocity;
                        moving |= axis_moving;
                    }
                    if moving {
                        shift_slot_subtree(slots, slot_id, st.offset[0], st.offset[1]);
                        *any_moving = true;
                    } else {
                        st.offset = [0.0; 2];
                        st.vel = [0.0; 2];
                        shift_slot_subtree(slots, slot_id, 0.0, 0.0);
                    }
                }
            }
            for (i, child) in el.children.iter().enumerate() {
                let cid = slots.slot(slot_id).children[i];
                walk_springs(child, cid, memos, slots, springs, dt, motion_on, any_moving);
            }
        }
        walk_springs(
            root,
            root_slot,
            memos,
            slots,
            springs,
            dt,
            motion_on,
            &mut any_moving,
        );
        any_moving
    }
}

#[cfg(test)]
mod focus_trap_and_ime_tests {
    use super::*;
    use crate::dsl::{A11y, block, col, stack};

    fn tab_input(shift: bool) -> Input {
        Input {
            keys: vec![KeyPress {
                key: Key::Tab,
                mods: Mods {
                    shift,
                    ..Mods::default()
                },
            }],
            ..Input::default()
        }
    }

    #[test]
    fn nested_focus_traps_prioritize_topmost_and_release_in_order() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);
        let build = |ui: &mut Ui, outer_open: bool, inner_open: bool| {
            let mut layers = vec![col([
                block(80.0, 24.0)
                    .control(A11y::new("Bg A", "button"))
                    .id("bg.a"),
                block(80.0, 24.0)
                    .control(A11y::new("Bg B", "button"))
                    .id("bg.b"),
            ])];
            if outer_open {
                ui.trap_focus("trap.outer");
                layers.push(
                    col([
                        block(80.0, 24.0)
                            .control(A11y::new("Outer 1", "button"))
                            .id("outer.1"),
                        block(80.0, 24.0)
                            .control(A11y::new("Outer 2", "button"))
                            .id("outer.2"),
                    ])
                    .id("trap.outer"),
                );
            }
            if inner_open {
                ui.trap_focus("trap.inner");
                layers.push(
                    col([
                        block(80.0, 24.0)
                            .control(A11y::new("Inner 1", "button"))
                            .id("inner.1"),
                        block(80.0, 24.0)
                            .control(A11y::new("Inner 2", "button"))
                            .id("inner.2"),
                    ])
                    .id("trap.inner"),
                );
            }
            stack(layers).full()
        };

        // Prime both outer and inner traps.
        let el = build(&mut ui, true, true);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();
        assert_eq!(ui.active_focus_trap(), Some(Id::of("trap.inner")));

        // Tab & Shift+Tab stay inside the topmost (inner) trap.
        for (shift, want) in [
            (false, "inner.1"),
            (false, "inner.2"),
            (false, "inner.1"),
            (true, "inner.2"),
        ] {
            ui.begin_frame(tab_input(shift), vp, 0.016);
            let el = build(&mut ui, true, true);
            let _ = ui.end_frame(el);
            assert_eq!(ui.focus_key(), Some(want));
        }

        // Closing inner trap falls back to outer trap.
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, true, false);
        let _ = ui.end_frame(el);
        assert_eq!(ui.active_focus_trap(), Some(Id::of("trap.outer")));

        for (shift, want) in [(false, "outer.1"), (false, "outer.2"), (false, "outer.1")] {
            ui.begin_frame(tab_input(shift), vp, 0.016);
            let el = build(&mut ui, true, false);
            let _ = ui.end_frame(el);
            assert_eq!(ui.focus_key(), Some(want));
        }

        // Closing outer trap restores full focus traversal to background controls.
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, false, false);
        let _ = ui.end_frame(el);
        assert_eq!(ui.active_focus_trap(), None);

        ui.begin_frame(tab_input(false), vp, 0.016);
        let el = build(&mut ui, false, false);
        let _ = ui.end_frame(el);
        assert_eq!(ui.focus_key(), Some("bg.a"));
    }

    #[test]
    fn ime_rect_suppresses_non_text_controls_and_resolves_local_caret_without_frame_lag() {
        let mut ui = Ui::default();
        let vp = Size::new(320.0, 240.0);
        let build = |ui: &mut Ui, top_pad: f32, explicit_local: Option<Rect>| {
            if let Some(r) = explicit_local {
                ui.set_ime_local_rect("field", r);
            }
            col([
                block(160.0, 28.0)
                    .control(A11y::new("Name", "textbox"))
                    .id("field"),
                block(80.0, 28.0)
                    .control(A11y::new("OK", "button"))
                    .id("btn"),
            ])
            .pad((top_pad, 0.0, 0.0, 0.0))
        };

        // Focused button must NOT emit an IME cursor rect.
        ui.focus("btn");
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, 14.0, None);
        assert_eq!(ui.end_frame(el).ime, None);

        // Focused textbox without explicit caret falls back to textbox bounds.
        ui.focus("field");
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, 14.0, None);
        let fallback = ui.end_frame(el).ime.expect("textbox fallback IME rect");
        assert!((fallback.0.y - 14.0).abs() < 1e-3);
        assert!((fallback.1.w - 160.0).abs() < 1e-3);

        // Explicit local caret rect resolves against THIS frame's laid-out origin.
        let caret = Rect {
            x: 42.0,
            y: 4.0,
            w: 1.5,
            h: 20.0,
        };
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, 14.0, Some(caret));
        assert_eq!(
            ui.end_frame(el).ime,
            Some((Vec2::new(42.0, 18.0), Size::new(1.5, 20.0)))
        );

        // Moving the field from y=14 -> y=110 updates frame.ime on the SAME frame (zero lag).
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, 110.0, Some(caret));
        assert_eq!(
            ui.end_frame(el).ime,
            Some((Vec2::new(42.0, 114.0), Size::new(1.5, 20.0)))
        );

        // Explicit caret for "field" is ignored once focus moves to "btn".
        ui.focus("btn");
        ui.begin_frame(Input::default(), vp, 0.016);
        let el = build(&mut ui, 110.0, Some(caret));
        assert_eq!(ui.end_frame(el).ime, None);
    }
}

#[cfg(test)]
mod hit_targets_tests {
    use super::*;
    use crate::dsl::{A11y, Len, block, col, stack};

    fn btn(w: f32, h: f32, id: &str) -> El {
        block(w, h).control(A11y::new(id, "button")).id(id)
    }

    fn click_at(ui: &mut Ui, vp: Size, pos: Vec2, mut build: impl FnMut(&mut Ui) -> El) {
        let press = Input {
            pointer: PointerInput {
                pos: Some(pos),
                pressed: Some(Button::Primary),
                down: Buttons::PRIMARY,
                ..PointerInput::default()
            },
            ..Input::default()
        };
        ui.begin_frame(press, vp, 0.016);
        let el = build(ui);
        let _ = ui.end_frame(el);

        let release = Input {
            pointer: PointerInput {
                pos: Some(pos),
                released: Some(Button::Primary),
                ..PointerInput::default()
            },
            ..Input::default()
        };
        ui.begin_frame(release, vp, 0.016);
        let el = build(ui);
        let _ = ui.end_frame(el);
    }

    #[test]
    fn hit_targets_orders_topmost_first_and_respects_occlusion_insets_and_disabled() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);

        let build = |_ui: &mut Ui| {
            stack([
                // Bottom control: fully occluded by `opaque.cover` below.
                btn(80.0, 40.0, "btn.occluded").pad((0.0, 0.0, 0.0, 0.0)),
                // Non-interactive opaque block completely covering `btn.occluded` (0..80, 0..40)
                // and partially covering `btn.partial` (60..160, 0..40) across its center (110, 20)
                // and left insets (80, 8), (80, 32), leaving right insets (140, 8) / (140, 32) open.
                btn(100.0, 40.0, "btn.partial").nudge(60.0, 0.0),
                block(125.0, 40.0).id("opaque.cover"),
                // Disabled button must never be returned.
                btn(80.0, 40.0, "btn.disabled").nudge(0.0, 60.0).disabled(),
                // Lower enabled button.
                btn(80.0, 40.0, "btn.lower").nudge(0.0, 120.0),
                // Upper enabled button painted later in the same layer.
                btn(80.0, 40.0, "btn.upper").nudge(120.0, 120.0),
                // Overlay control sits above everything and must report `in_overlay: true`.
                btn(90.0, 36.0, "btn.overlay").overlay_at(220.0, 20.0),
            ])
            .full()
        };

        let el = build(&mut ui);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        let targets = ui.hit_targets();
        let ids: Vec<Id> = targets.iter().map(|t| t.id).collect();
        assert_eq!(
            ids,
            vec![
                Id::of("btn.overlay"),
                Id::of("btn.upper"),
                Id::of("btn.lower"),
                Id::of("btn.partial"),
            ],
            "expected overlay first, then topmost-first enabled unoccluded controls; got {targets:?}"
        );

        let overlay = &targets[0];
        assert!(overlay.in_overlay, "overlay control must set in_overlay");
        assert!(!overlay.scrolls);

        let upper = &targets[1];
        assert!(!upper.in_overlay);

        let partial = targets
            .iter()
            .find(|t| t.id == Id::of("btn.partial"))
            .expect("partially occluded control must remain reachable via inset probe");
        assert!(
            partial.at.x > 125.0,
            "inset probe point {:?} must lie outside opaque.cover (0..125)",
            partial.at
        );

        // Verify clicking at the reported inset probe point actually dispatches to `btn.partial`.
        let mut clicked_partial = false;
        click_at(&mut ui, vp, partial.at, |ui| {
            if ui.clicked("btn.partial") {
                clicked_partial = true;
            }
            build(ui)
        });
        assert!(
            clicked_partial,
            "clicking HitTarget::at for partially occluded control must deliver click"
        );
    }

    #[test]
    fn hit_targets_marks_scrollable_containers_and_handles_child_covered_scrollers() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);

        let build = |_ui: &mut Ui| {
            stack([
                // Overflowing vertical scroll container with exposed body.
                col([block(100.0, 240.0)])
                    .w(Len::Px(120.0))
                    .h(Len::Px(80.0))
                    .scroll_y()
                    .id("scroll.exposed"),
                // Overflowing scroll container completely filled with interactive rows.
                col([
                    btn(120.0, 60.0, "row.0"),
                    btn(120.0, 60.0, "row.1"),
                    btn(120.0, 60.0, "row.2"),
                ])
                .w(Len::Px(120.0))
                .h(Len::Px(80.0))
                .scroll_y()
                .nudge(150.0, 0.0)
                .id("scroll.filled"),
                // Scroll container whose content fits without overflow (`scrolls: false`).
                col([block(80.0, 30.0)])
                    .w(Len::Px(100.0))
                    .h(Len::Px(80.0))
                    .scroll_y()
                    .control(A11y::new("fit", "region"))
                    .nudge(0.0, 120.0)
                    .id("scroll.fits"),
            ])
            .full()
        };

        let el = build(&mut ui);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        let targets = ui.hit_targets();
        let exposed = targets
            .iter()
            .find(|t| t.id == Id::of("scroll.exposed"))
            .expect("overflowing scroll container must be returned");
        assert!(exposed.scrolls);
        assert!(!exposed.in_overlay);

        let filled = targets
            .iter()
            .find(|t| t.id == Id::of("scroll.filled"))
            .expect("child-covered overflowing scroll container must remain reachable");
        assert!(filled.scrolls);

        let fits = targets
            .iter()
            .find(|t| t.id == Id::of("scroll.fits"))
            .expect("focusable non-overflowing container is still a target");
        assert!(
            !fits.scrolls,
            "non-overflowing scroll container must report scrolls: false"
        );
    }

    #[test]
    fn hit_index_answers_every_probe_like_pointer_dispatch() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);
        let _ = ui.clicked("card");
        let el = stack([
            col([
                block(90.0, 30.0).id("card.label"),
                btn(90.0, 30.0, "card.button"),
                btn(90.0, 30.0, "card.off").disabled(),
            ])
            .id("card"),
            // Two elements share a name: dispatch resolves it to the topmost one.
            btn(60.0, 30.0, "twin").nudge(100.0, 0.0),
            col([block(60.0, 30.0).id("twin.label")])
                .id("twin")
                .nudge(130.0, 10.0),
            col([btn(80.0, 60.0, "row.0"), btn(80.0, 60.0, "row.1")])
                .w(Len::Px(100.0))
                .h(Len::Px(70.0))
                .scroll_y()
                .nudge(200.0, 0.0)
                .id("list"),
            btn(120.0, 80.0, "menu").overlay_at(60.0, 40.0),
            block(40.0, 40.0).id("bare").nudge(300.0, 200.0),
        ])
        .full();
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        let index = HitIndex::new(&ui);
        let same = |a: Option<&HitEntry>, b: Option<&HitEntry>| match (a, b) {
            (Some(a), Some(b)) => std::ptr::eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let (mut hits, mut redirected) = (0, 0);
        for x in 0..80 {
            for y in 0..60 {
                let p = Vec2::new(x as f32 * 5.0 + 0.5, y as f32 * 5.0 + 0.5);
                let (want, got) = (ui.hit_at(p), index.hit_at(p));
                assert!(same(want, got), "hit at {p:?}: {want:?} vs {got:?}");
                if let Some(hit) = want {
                    let (want, got) = (ui.receiver(hit), index.receiver(hit));
                    assert!(std::ptr::eq(want, got), "receiver at {p:?}");
                    hits += 1;
                    redirected += usize::from(want.id != hit.id);
                }
            }
        }
        assert!(hits > 0 && redirected > 0, "the scene must exercise both");
    }

    #[test]
    fn hit_targets_deduplicates_receiver_and_does_not_mutate_layout_reads() {
        let mut ui = Ui::default();
        let vp = Size::new(320.0, 200.0);

        let build = |ui: &mut Ui| {
            let _ = ui.clicked("parent.card");
            stack([
                // Listening parent containing a non-listening named child:
                // receiver() must map child hits to `parent.card` and deduplicate by Id.
                col([block(100.0, 40.0).id("child.label")])
                    .w(Len::Px(100.0))
                    .h(Len::Px(40.0))
                    .id("parent.card"),
                // Clipped container hiding an off-viewport child button.
                stack([
                    btn(80.0, 30.0, "clip.visible"),
                    btn(80.0, 30.0, "clip.hidden").nudge(0.0, 40.0),
                ])
                .w(Len::Px(80.0))
                .h(Len::Px(30.0))
                .clip()
                .nudge(140.0, 0.0),
            ])
            .full()
        };

        let el = build(&mut ui);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        // Reset layout read tracking and verify hit_targets() leaves it untouched.
        ui.reset_layout_read();
        assert!(!ui.layout_read_global());

        let targets = ui.hit_targets();
        assert!(
            !ui.layout_read_global(),
            "hit_targets() must NOT set layout_reads.any_global"
        );
        assert!(
            ui.layout_reads.borrow().rects.is_empty(),
            "hit_targets() must NOT record per-id layout reads"
        );

        let ids: Vec<Id> = targets.iter().map(|t| t.id).collect();
        assert!(ids.contains(&Id::of("parent.card")));
        assert!(!ids.contains(&Id::of("child.label")));
        assert!(ids.contains(&Id::of("clip.visible")));
        assert!(
            !ids.contains(&Id::of("clip.hidden")),
            "clipped-out button must be excluded"
        );
        assert_eq!(
            ids.iter()
                .filter(|&&id| id == Id::of("parent.card"))
                .count(),
            1,
            "targets must be deduplicated by Id"
        );

        // Contrast: surfaces() DOES set layout_reads.any_global = true.
        let _ = ui.surfaces().count();
        assert!(ui.layout_read_global());
    }
}

#[cfg(test)]
mod nested_overlay_tests {
    use super::*;
    use crate::dsl::{A11y, CanvasKey, Len, Pin, block, canvas_keyed, col, stack};

    fn btn(w: f32, h: f32, id: &str) -> El {
        block(w, h).control(A11y::new(id, "button")).id(id)
    }

    fn pointer_click(
        ui: &mut Ui,
        vp: Size,
        pos: Vec2,
        button: Button,
        mut build: impl FnMut(&mut Ui) -> El,
    ) {
        let mask = match button {
            Button::Primary => Buttons::PRIMARY,
            Button::Secondary => Buttons::SECONDARY,
            Button::Middle => Buttons::MIDDLE,
        };
        let press = Input {
            pointer: PointerInput {
                pos: Some(pos),
                pressed: Some(button),
                down: mask,
                ..PointerInput::default()
            },
            ..Input::default()
        };
        ui.begin_frame(press, vp, 0.016);
        let el = build(ui);
        let _ = ui.end_frame(el);

        let release = Input {
            pointer: PointerInput {
                pos: Some(pos),
                released: Some(button),
                ..PointerInput::default()
            },
            ..Input::default()
        };
        ui.begin_frame(release, vp, 0.016);
        let el = build(ui);
        let _ = ui.end_frame(el);
    }

    fn quad_index_with_color(cmds: &[PaintCmd], color: Color) -> Option<usize> {
        let want = color.to_linear_rgba().to_array();
        cmds.iter().position(|cmd| match cmd {
            PaintCmd::Quad {
                fill: Some(Paint::Solid(got)),
                ..
            } => (0..4).all(|i| (got[i] - want[i]).abs() < 1e-4),
            _ => false,
        })
    }

    #[test]
    fn nested_overlay_scrim_blocks_later_outer_overlay_sibling_and_paints_above() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);
        let outer_btn_color = Color::from_rgba8(210, 30, 40, 255);
        let nested_card_color = Color::from_rgba8(20, 190, 60, 255);

        let build = |_ui: &mut Ui| {
            let scrim = block(Len::Fill, Len::Fill)
                .capture_buttons(Buttons::PRIMARY | Buttons::MIDDLE)
                .pass_through_buttons(Buttons::SECONDARY)
                .id("nested.scrim");
            let popup_card = col([btn(110.0, 32.0, "nested.item")])
                .fill(nested_card_color)
                .id("nested.card")
                .overlay_at(240.0, 40.0);
            let nested_overlay = stack([scrim, popup_card])
                .full()
                .overlay()
                .pass_through_buttons(Buttons::SECONDARY);

            let mut trigger = btn(120.0, 30.0, "outer.trigger");
            trigger.children.push(nested_overlay);

            let later_outer_btn = btn(160.0, 40.0, "outer.later_btn").fill(outer_btn_color);

            let outer_modal = col([trigger, later_outer_btn])
                .gap(16.0)
                .pad(12.0)
                .overlay_at(20.0, 20.0);

            stack([btn(400.0, 300.0, "base.bg"), outer_modal]).full()
        };

        // Prime layout & emit scene.
        let el = build(&mut ui);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        // 1. Paint z-order: nested overlay card must appear AFTER later_outer_btn.
        let cmds = &ui.last_scene.commands;
        let outer_idx = quad_index_with_color(cmds, outer_btn_color)
            .expect("outer.later_btn quad must be emitted");
        let nested_idx = quad_index_with_color(cmds, nested_card_color)
            .expect("nested.card quad must be emitted");
        assert!(
            nested_idx > outer_idx,
            "nested overlay paint command (idx {nested_idx}) must appear after later outer overlay sibling (idx {outer_idx})"
        );

        // 2. Hit-testing: primary click over later_outer_btn must hit nested.scrim, NOT later_outer_btn.
        let later_rect = ui.rect("outer.later_btn").expect("outer.later_btn rect");
        let later_center = Vec2::new(
            later_rect.x + later_rect.w * 0.5,
            later_rect.y + later_rect.h * 0.5,
        );
        let mut scrim_began = false;
        let mut later_clicked = false;
        let mut later_active = false;
        pointer_click(&mut ui, vp, later_center, Button::Primary, |ui| {
            if ui.edit("nested.scrim") == Some(Edit::Begin) {
                scrim_began = true;
            }
            if ui.clicked("outer.later_btn") {
                later_clicked = true;
            }
            if ui.active("outer.later_btn") {
                later_active = true;
            }
            build(ui)
        });
        assert!(
            scrim_began,
            "clicking later_outer_btn while nested scrim is open must press nested.scrim"
        );
        assert!(
            !later_clicked && !later_active,
            "dismissing click on nested scrim must NOT activate or click later_outer_btn"
        );

        // 3. Secondary click passes through nested.scrim (pass_through_buttons(SECONDARY))
        //    to depth-1 outer.later_btn, while still blocking depth-0 base.bg.
        let mut later_right_clicked = false;
        let mut base_right_clicked = false;
        pointer_click(&mut ui, vp, later_center, Button::Secondary, |ui| {
            if ui.clicked_with("outer.later_btn", Button::Secondary) {
                later_right_clicked = true;
            }
            if ui.clicked_with("base.bg", Button::Secondary) {
                base_right_clicked = true;
            }
            build(ui)
        });
        assert!(
            later_right_clicked,
            "secondary click must pass through nested.scrim to depth-1 outer.later_btn"
        );
        assert!(
            !base_right_clicked,
            "secondary click on outer overlay must not leak to depth-0 base.bg"
        );

        // 4. Clicking nested.item (depth 3 inside nested.card) succeeds.
        let item_rect = ui.rect("nested.item").expect("nested.item rect");
        let item_center = Vec2::new(
            item_rect.x + item_rect.w * 0.5,
            item_rect.y + item_rect.h * 0.5,
        );
        let mut item_clicked = false;
        pointer_click(&mut ui, vp, item_center, Button::Primary, |ui| {
            if ui.clicked("nested.item") {
                item_clicked = true;
            }
            build(ui)
        });
        assert!(
            item_clicked,
            "nested.item inside nested.card must be clickable"
        );
    }

    #[test]
    fn nested_overlay_escapes_scrollable_outer_overlay_clip() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);
        let popup_color = Color::from_rgba8(30, 120, 230, 255);

        let build = |_ui: &mut Ui| {
            // Positioned at (20, 140), completely outside the outer scroll viewport (20..140, 20..80).
            let nested_popup = col([btn(120.0, 36.0, "nested.outside_btn")])
                .fill(popup_color)
                .pad(4.0)
                .id("nested.popup")
                .overlay_at(20.0, 140.0);

            let mut trigger = btn(100.0, 30.0, "scroll.trigger");
            trigger.children.push(nested_popup);

            let scrollable_outer = col([trigger, block(100.0, 80.0), block(100.0, 80.0)])
                .w(120.0)
                .h(60.0)
                .scroll_y()
                .id("outer.scroll")
                .overlay_at(20.0, 20.0);

            stack([block(400.0, 300.0), scrollable_outer]).full()
        };

        let el = build(&mut ui);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        // Verify clip stack depth at nested.popup's PaintCmd is 0 (escaped outer scroll PushClip).
        let mut clip_depth = 0i32;
        let mut popup_clip_depth = None;
        let want = popup_color.to_linear_rgba().to_array();
        for cmd in &ui.last_scene.commands {
            match cmd {
                PaintCmd::PushClip(_)
                | PaintCmd::PushRoundedClip { .. }
                | PaintCmd::PushPathClip { .. } => clip_depth += 1,
                PaintCmd::PopClip => clip_depth -= 1,
                PaintCmd::Quad {
                    fill: Some(Paint::Solid(got)),
                    ..
                } if (0..4).all(|i| (got[i] - want[i]).abs() < 1e-4) => {
                    popup_clip_depth = Some(clip_depth);
                }
                _ => {}
            }
        }
        assert_eq!(clip_depth, 0, "clip stack must be balanced at end of scene");
        assert_eq!(
            popup_clip_depth,
            Some(0),
            "nested overlay inside scrollable outer overlay must paint outside outer clip"
        );

        // Verify hit-testing is NOT clipped to the outer scroll viewport (20..140, 20..80).
        let outside_rect = ui
            .rect("nested.outside_btn")
            .expect("nested.outside_btn rect");
        assert!(
            outside_rect.y >= 140.0,
            "nested button must lay out outside outer scroll rect, got {outside_rect:?}"
        );
        let center = Vec2::new(
            outside_rect.x + outside_rect.w * 0.5,
            outside_rect.y + outside_rect.h * 0.5,
        );
        let mut clicked = false;
        pointer_click(&mut ui, vp, center, Button::Primary, |ui| {
            if ui.clicked("nested.outside_btn") {
                clicked = true;
            }
            build(ui)
        });
        assert!(
            clicked,
            "nested overlay button outside outer scroll clip must remain clickable"
        );
    }

    #[test]
    fn unnamed_nested_overlay_blocks_outer_and_base_and_supports_pin_layout() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);

        let build = |_ui: &mut Ui| {
            // Unnamed depth-2 overlay panel pinned directly below `outer.anchor`, overlapping
            // both `outer.later_btn` (depth 1) and protruding past the outer modal over `base.bg` (depth 0).
            let pinned_panel = col([btn(80.0, 24.0, "nested.pinned_btn")])
                .w(260.0)
                .h(80.0)
                .pad(12.0)
                .pin(Pin::to("outer.anchor").below().gap(4.0));

            let mut anchor = btn(100.0, 28.0, "outer.anchor");
            anchor.children.push(pinned_panel);

            let outer_modal = col([anchor, btn(100.0, 40.0, "outer.later_btn")])
                .w(140.0)
                .h(120.0)
                .gap(8.0)
                .pad(8.0)
                .overlay_at(20.0, 20.0);

            stack([btn(400.0, 300.0, "base.bg"), outer_modal]).full()
        };

        // Frame 1 establishes `outer.anchor` rect; Frame 2 pins against it.
        for _ in 0..2 {
            let el = build(&mut ui);
            let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();
        }

        // Verify pinned button laid out cleanly below `outer.anchor` (anchor y=28..56, gap=4 -> panel y=60, pad=12 -> btn y=72).
        let anchor_rect = ui.rect("outer.anchor").expect("outer.anchor rect");
        let pinned_btn_rect = ui
            .rect("nested.pinned_btn")
            .expect("nested.pinned_btn rect");
        assert!(
            pinned_btn_rect.y >= anchor_rect.y + anchor_rect.h,
            "pinned nested overlay must lay out below anchor: anchor={anchor_rect:?}, btn={pinned_btn_rect:?}"
        );

        // 1. Clicking empty padding inside the unnamed depth-2 panel directly over `outer.later_btn`
        //    must NOT leak through to depth-1 `outer.later_btn`.
        let later_rect = ui.rect("outer.later_btn").expect("outer.later_btn rect");
        let pad_over_later = Vec2::new(
            later_rect.x + later_rect.w - 4.0,
            later_rect.y + later_rect.h - 4.0,
        );
        let mut later_clicked = false;
        pointer_click(&mut ui, vp, pad_over_later, Button::Primary, |ui| {
            if ui.clicked("outer.later_btn") {
                later_clicked = true;
            }
            build(ui)
        });
        assert!(
            !later_clicked,
            "unnamed depth-2 overlay rect must block clicks to depth-1 outer.later_btn underneath"
        );

        // 2. Clicking the protruding part of the depth-2 panel outside the outer modal (x=240, y=100)
        //    must NOT leak through to depth-0 `base.bg`.
        let protruding = Vec2::new(240.0, 100.0);
        let mut base_clicked = false;
        pointer_click(&mut ui, vp, protruding, Button::Primary, |ui| {
            if ui.clicked("base.bg") {
                base_clicked = true;
            }
            build(ui)
        });
        assert!(
            !base_clicked,
            "protruding depth-2 overlay rect must block clicks to depth-0 base.bg underneath"
        );

        // 3. Clicking the pinned button itself succeeds.
        let btn_center = Vec2::new(
            pinned_btn_rect.x + pinned_btn_rect.w * 0.5,
            pinned_btn_rect.y + pinned_btn_rect.h * 0.5,
        );
        let mut pinned_clicked = false;
        pointer_click(&mut ui, vp, btn_center, Button::Primary, |ui| {
            if ui.clicked("nested.pinned_btn") {
                pinned_clicked = true;
            }
            build(ui)
        });
        assert!(pinned_clicked, "pinned nested button must be clickable");
    }

    #[test]
    fn nested_overlay_keyed_canvas_indices_align() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);

        let build = || {
            let nested =
                col([canvas_keyed(CanvasKey::new(42).finish(), |_r| Vec::new()).size(60.0, 20.0)])
                    .overlay_at(100.0, 100.0);

            let outer = col([
                block(60.0, 20.0).fill(Color::from_rgba8(50, 50, 50, 255)),
                canvas_keyed(CanvasKey::new(41).finish(), |_r| Vec::new()).size(60.0, 20.0),
                nested,
                block(60.0, 20.0).fill(Color::from_rgba8(90, 90, 90, 255)),
            ])
            .overlay_at(10.0, 10.0);

            stack([
                block(400.0, 300.0).fill(Color::from_rgba8(15, 15, 15, 255)),
                outer,
            ])
            .full()
        };

        let _ = ui
            .frame(build(), Some(vp), Input::default(), 0.016)
            .unwrap();

        // Verify both depth-1 and depth-2 keyed canvas spans point to in-bounds PaintCmd::Draws
        // in exact stacking order: outer_keyed < later_outer_sibling < nested_keyed.
        let later_outer_idx =
            quad_index_with_color(&ui.last_scene.commands, Color::from_rgba8(90, 90, 90, 255))
                .expect("later depth-1 sibling quad must be emitted");
        assert_eq!(
            ui.last_scene.keyed.len(),
            2,
            "expected both depth-1 and depth-2 keyed canvas spans, got {:?}",
            ui.last_scene.keyed
        );
        let outer_keyed = ui.last_scene.keyed[0];
        let nested_keyed = ui.last_scene.keyed[1];
        assert!(
            outer_keyed.start < later_outer_idx,
            "depth-1 keyed span (start {}) must appear before later depth-1 sibling (idx {later_outer_idx})",
            outer_keyed.start
        );
        assert!(
            nested_keyed.start > later_outer_idx,
            "depth-2 keyed span (start {}) must appear after later depth-1 sibling (idx {later_outer_idx})",
            nested_keyed.start
        );
        for (label, span) in [("depth-1", outer_keyed), ("depth-2", nested_keyed)] {
            assert!(
                span.start + span.len <= ui.last_scene.commands.len(),
                "{label} keyed span {span:?} out of bounds for {} cmds",
                ui.last_scene.commands.len()
            );
            assert!(
                matches!(ui.last_scene.commands[span.start], PaintCmd::Draws { .. }),
                "{label} keyed span must point to its PaintCmd::Draws, got {:?}",
                ui.last_scene.commands[span.start]
            );
        }
    }

    #[test]
    fn sibling_modal_overlay_paints_above_and_blocks_earlier_nested_popup_scrim() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);
        let popup_card_color = Color::from_rgba8(20, 190, 60, 255);
        let submenu_color = Color::from_rgba8(230, 170, 20, 255);
        let modal_scrim_color = Color::from_rgba8(180, 40, 200, 255);

        let build = |_ui: &mut Ui| {
            // Earlier overlay A (`popup_scrim`-shaped): depth-1 scrim wrapper containing a
            // nested depth-2 `popup.card` which itself contains a nested depth-3 `popup.submenu`.
            let submenu = col([btn(80.0, 28.0, "popup.sub_item")])
                .fill(submenu_color)
                .id("popup.submenu")
                .overlay_at(160.0, 40.0);

            let mut popup_item = btn(110.0, 36.0, "popup.item");
            popup_item.children.push(submenu);

            let popup_card = col([popup_item])
                .fill(popup_card_color)
                .id("popup.card")
                .overlay_at(40.0, 40.0);

            let popup_scrim = block(Len::Fill, Len::Fill)
                .capture_buttons(Buttons::PRIMARY | Buttons::MIDDLE)
                .pass_through_buttons(Buttons::SECONDARY)
                .id("popup.scrim");

            let earlier_popup = stack([popup_scrim, popup_card])
                .full()
                .overlay()
                .pass_through_buttons(Buttons::SECONDARY);

            // Later sibling depth-1 overlay B: full-viewport modal scrim + card away from popup rects.
            let modal_scrim = block(Len::Fill, Len::Fill)
                .fill(modal_scrim_color)
                .capture_buttons(Buttons::PRIMARY)
                .id("modal.scrim");
            let modal_card = block(140.0, 80.0).nudge(220.0, 180.0).id("modal.card");
            let later_modal = stack([modal_scrim, modal_card]).full().overlay();

            stack([btn(400.0, 300.0, "base.bg"), earlier_popup, later_modal]).full()
        };

        let el = build(&mut ui);
        let _ = ui.frame(el, Some(vp), Input::default(), 0.016).unwrap();

        // 1. Paint z-order: later sibling modal.scrim MUST paint AFTER earlier popup's
        //    depth-2 popup.card AND depth-3 popup.submenu.
        let cmds = &ui.last_scene.commands;
        let popup_card_idx =
            quad_index_with_color(cmds, popup_card_color).expect("popup.card quad");
        let submenu_idx = quad_index_with_color(cmds, submenu_color).expect("popup.submenu quad");
        let modal_scrim_idx =
            quad_index_with_color(cmds, modal_scrim_color).expect("modal.scrim quad");
        assert!(
            submenu_idx > popup_card_idx,
            "depth-3 submenu (idx {submenu_idx}) must paint after its depth-2 parent popup.card (idx {popup_card_idx})"
        );
        assert!(
            modal_scrim_idx > popup_card_idx && modal_scrim_idx > submenu_idx,
            "later sibling modal.scrim (idx {modal_scrim_idx}) must paint after earlier popup.card (idx {popup_card_idx}) and popup.submenu (idx {submenu_idx})"
        );

        // 2. Hit-testing: clicking over earlier popup.item (depth 2) must hit modal.scrim,
        //    NOT leak through the modal to activate popup.item.
        let item_rect = ui.rect("popup.item").expect("popup.item rect");
        let item_center = Vec2::new(
            item_rect.x + item_rect.w * 0.5,
            item_rect.y + item_rect.h * 0.5,
        );
        let mut modal_clicked = false;
        let mut popup_item_clicked = false;
        pointer_click(&mut ui, vp, item_center, Button::Primary, |ui| {
            if ui.clicked("modal.scrim") {
                modal_clicked = true;
            }
            if ui.clicked("popup.item") {
                popup_item_clicked = true;
            }
            build(ui)
        });
        assert!(
            modal_clicked,
            "clicking over earlier popup.item under later sibling modal must hit modal.scrim"
        );
        assert!(
            !popup_item_clicked,
            "click must NOT leak through later sibling modal to earlier depth-2 popup.item"
        );

        // 3. Hit-testing: clicking over earlier popup.sub_item (depth 3) must ALSO hit modal.scrim.
        let sub_rect = ui.rect("popup.sub_item").expect("popup.sub_item rect");
        let sub_center = Vec2::new(sub_rect.x + sub_rect.w * 0.5, sub_rect.y + sub_rect.h * 0.5);
        let mut modal_clicked_sub = false;
        let mut sub_item_clicked = false;
        pointer_click(&mut ui, vp, sub_center, Button::Primary, |ui| {
            if ui.clicked("modal.scrim") {
                modal_clicked_sub = true;
            }
            if ui.clicked("popup.sub_item") {
                sub_item_clicked = true;
            }
            build(ui)
        });
        assert!(
            modal_clicked_sub,
            "clicking over earlier depth-3 popup.sub_item under later sibling modal must hit modal.scrim"
        );
        assert!(
            !sub_item_clicked,
            "click must NOT leak through later sibling modal to earlier depth-3 popup.sub_item"
        );
    }

    #[test]
    fn later_decorative_sibling_overlay_blocks_unless_pass_through() {
        let mut ui = Ui::default();
        let vp = Size::new(400.0, 300.0);

        let build = |decorative_pass_through: bool| {
            let earlier_btn = btn(120.0, 40.0, "earlier.overlay_btn").overlay_at(40.0, 40.0);
            let mut decorative = block(400.0, 300.0).overlay_at(0.0, 0.0);
            if decorative_pass_through {
                decorative = decorative.pass_through();
            }
            stack([block(400.0, 300.0), earlier_btn, decorative]).full()
        };

        // (a) Without `.pass_through()`, the later unnamed decorative overlay blocks clicks
        //     to the earlier sibling `.overlay()` button underneath it.
        let _ = ui
            .frame(build(false), Some(vp), Input::default(), 0.016)
            .unwrap();
        let btn_rect = ui
            .rect("earlier.overlay_btn")
            .expect("earlier.overlay_btn rect");
        let center = Vec2::new(btn_rect.x + btn_rect.w * 0.5, btn_rect.y + btn_rect.h * 0.5);
        let mut clicked_blocked = false;
        pointer_click(&mut ui, vp, center, Button::Primary, |ui| {
            if ui.clicked("earlier.overlay_btn") {
                clicked_blocked = true;
            }
            build(false)
        });
        assert!(
            !clicked_blocked,
            "later decorative sibling overlay without pass_through must block clicks to earlier sibling overlay"
        );

        // (b) With `.pass_through()`, clicks reach the earlier sibling `.overlay()` button.
        let _ = ui
            .frame(build(true), Some(vp), Input::default(), 0.016)
            .unwrap();
        let mut clicked_through = false;
        pointer_click(&mut ui, vp, center, Button::Primary, |ui| {
            if ui.clicked("earlier.overlay_btn") {
                clicked_through = true;
            }
            build(true)
        });
        assert!(
            clicked_through,
            "later decorative sibling overlay with pass_through must allow clicks to reach earlier sibling overlay"
        );
    }

    #[test]
    fn layout_spring_snaps_on_viewport_resize_while_preserving_normal_springs() {
        use crate::dsl::{row, spacer};
        let mut ui = Ui::new(Look::default());
        let build = |shifted: bool| {
            let mut items = Vec::new();
            if shifted {
                items.push(block(80.0, 20.0));
            }
            items.push(
                block(40.0, 20.0)
                    .id("spring_box")
                    .animate_layout_spring(0.25, 0.9),
            );
            row(items).full()
        };

        // Frame 0: establish initial spring target at x = 0 inside 300x100 viewport.
        let _ = ui
            .frame(
                build(false),
                Some(Size::new(300.0, 100.0)),
                Input::default(),
                0.016,
            )
            .unwrap();
        assert!((ui.rect("spring_box").expect("r0").x - 0.0).abs() < 1e-3);

        // Frame 1: normal layout shift at SAME viewport -> spring animates smoothly (does not snap).
        let _ = ui
            .frame(
                build(true),
                Some(Size::new(300.0, 100.0)),
                Input::default(),
                0.016,
            )
            .unwrap();
        let mid_x = ui.rect("spring_box").expect("r1").x;
        assert!(
            ui.is_animating(),
            "normal non-resize layout change must animate spring"
        );
        assert!(
            mid_x > 0.0 && mid_x < 79.0,
            "normal spring step should be mid-flight between 0 and 80, got {mid_x}"
        );

        // Frame 2: viewport resize -> spring snaps immediately to its new target with zero rubber-band.
        let build_right_aligned = || {
            row([
                spacer(),
                block(40.0, 20.0)
                    .id("spring_box")
                    .animate_layout_spring(0.25, 0.9),
            ])
            .full()
        };
        let _ = ui
            .frame(
                build_right_aligned(),
                Some(Size::new(500.0, 100.0)),
                Input::default(),
                0.016,
            )
            .unwrap();
        let snapped_x = ui.rect("spring_box").expect("r2").x;
        assert!(
            (snapped_x - 460.0).abs() < 1e-3,
            "viewport resize must snap layout_spring immediately to target x=460, got {snapped_x}"
        );
        assert!(
            !ui.is_animating(),
            "viewport resize snap must settle spring velocity/offset without lingering animation"
        );
    }

    #[test]
    fn rect_read_change_during_viewport_resize_requests_single_bounded_corrective_frame() {
        use crate::dsl::row;
        use crate::host::{Driver, View};
        struct RectReaderView {
            builds: usize,
            seen_widths: Vec<Option<f32>>,
        }
        impl View for RectReaderView {
            fn build(&mut self, ui: &mut Ui) -> El {
                self.builds += 1;
                let w = ui.rect("flex_panel").map(|r| r.w);
                self.seen_widths.push(w);
                if ui.viewport().host_logical.0 >= 400.0 {
                    // Structural breakpoint: adds a 120px sidebar beside flex_panel, so post-build
                    // layout narrows flex_panel from the pre-laid 500.0 to 380.0.
                    row([
                        block(120.0, 60.0),
                        block(0.0, 60.0).flex(1.0).id("flex_panel"),
                    ])
                    .full()
                } else {
                    block(0.0, 60.0).full().id("flex_panel")
                }
            }
        }

        let mut ui = Ui::new(Look::default());
        ui.set_motion_policy(MotionPolicy::Off);
        let mut driver = Driver::new(
            RectReaderView {
                builds: 0,
                seen_widths: Vec::new(),
            },
            ui,
            Size::new(300.0, 200.0),
            1.0,
        );

        // Frame 0: initial build sees None -> populates 300.0.
        assert!(driver.advance(1.0 / 60.0).is_some());
        assert_eq!(driver.view().builds, 1);
        assert_eq!(driver.view().seen_widths, vec![None]);
        assert!(!driver.wants_frame());

        // Resize to 500x200: pre-build retained layout immediately updates flex_panel to 500.0
        // (no stale 300.0 lag), full build runs ONCE and introduces a 120px sidebar (structural
        // change -> 380.0), requesting ONE bounded corrective frame (even under MotionPolicy::Off).
        driver.resize(500.0, 200.0, 1.0);
        assert!(driver.advance(1.0 / 60.0).is_some());
        assert_eq!(
            driver.view().builds,
            2,
            "resize tick must run View::build once, not twice in one tick"
        );
        assert_eq!(driver.view().seen_widths, vec![None, Some(500.0)]);
        assert!(
            driver.wants_frame(),
            "structural ui.rect() change during viewport resize must request a corrective frame"
        );

        // Next advance runs the single bounded corrective frame with the fresh 380.0 rect,
        // then settles cleanly with wants_frame() == false.
        assert!(driver.advance(1.0 / 60.0).is_some());
        assert_eq!(driver.view().builds, 3);
        assert_eq!(
            driver.view().seen_widths,
            vec![None, Some(500.0), Some(380.0)]
        );
        assert!(
            !driver.wants_frame(),
            "corrective frame must be strictly bounded to 1 frame"
        );
        assert!(driver.advance(1.0 / 60.0).is_none());
    }
}

#[cfg(test)]
mod clipboard_write_seq_tests {
    use super::*;
    use crate::dsl::block;

    #[test]
    fn set_clipboard_advances_seq_and_invalidates_prior_tracked_writer() {
        let mut ui = Ui::default();
        let vp = Size::new(200.0, 100.0);
        assert_eq!(ui.clipboard_write_seq(), 0);

        ui.begin_frame(Input::default(), vp, 0.016);
        let seq_a = ui.set_clipboard_tracked("cut text");
        assert!(seq_a >= 1);
        assert_eq!(ui.clipboard_write_seq(), seq_a);
        ui.set_clipboard("other text");
        let seq_b = ui.clipboard_write_seq();
        assert_ne!(seq_b, seq_a);
        assert!(seq_b >= 1);
        assert_eq!(
            ui.end_frame(block(10.0, 10.0)).clipboard.as_deref(),
            Some("other text")
        );

        ui.acknowledge_clipboard_write(true);
        ui.begin_frame(Input::default(), vp, 0.016);
        assert_eq!(ui.take_clipboard_write_result_for(seq_a), None);
        assert_eq!(ui.take_clipboard_write_result_for(seq_b), Some(true));
        assert_eq!(ui.take_clipboard_write_result_for(seq_b), None);
    }

    #[test]
    fn take_clipboard_write_result_for_does_not_steal_newer_writers_ack() {
        let mut ui = Ui::default();
        let vp = Size::new(200.0, 100.0);

        ui.begin_frame(Input::default(), vp, 0.016);
        let seq_a = ui.set_clipboard_tracked("widget_a");
        let seq_b = ui.set_clipboard_tracked("widget_b");
        assert_ne!(seq_a, seq_b);
        assert_eq!(
            ui.end_frame(block(10.0, 10.0)).clipboard.as_deref(),
            Some("widget_b")
        );

        ui.acknowledge_clipboard_write(true);
        ui.begin_frame(Input::default(), vp, 0.016);
        assert_eq!(ui.take_clipboard_write_result_for(seq_a), None);
        assert_eq!(ui.take_clipboard_write_result_for(0), None);
        assert_eq!(ui.take_clipboard_write_result_for(seq_b), Some(true));
        assert_eq!(ui.take_clipboard_write_result_for(seq_b), None);
    }

    #[test]
    fn superseded_write_clears_stale_pending_ack() {
        let mut ui = Ui::default();
        let vp = Size::new(200.0, 100.0);

        ui.begin_frame(Input::default(), vp, 0.016);
        let seq_a = ui.set_clipboard_tracked("first");
        let _ = ui.end_frame(block(10.0, 10.0));
        ui.acknowledge_clipboard_write(true);

        // Superseding write before next frame clears the pending ack for `seq_a`.
        let seq_b = ui.set_clipboard_tracked("second");
        // Late host ack arriving while `seq_b` is still unflushed must be ignored.
        ui.acknowledge_clipboard_write(true);

        ui.begin_frame(Input::default(), vp, 0.016);
        assert_eq!(ui.take_clipboard_write_result_for(seq_a), None);
        assert_eq!(ui.take_clipboard_write_result_for(seq_b), None);
        assert_eq!(ui.take_clipboard_write_result(), None);
        assert_eq!(
            ui.end_frame(block(10.0, 10.0)).clipboard.as_deref(),
            Some("second")
        );

        // Once flushed, the host's acknowledgement belongs to `seq_b`.
        ui.acknowledge_clipboard_write(false);
        ui.begin_frame(Input::default(), vp, 0.016);
        assert_eq!(ui.take_clipboard_write_result_for(seq_a), None);
        assert_eq!(ui.take_clipboard_write_result_for(seq_b), Some(false));
    }

    #[test]
    fn clipboard_image_request_ids_are_monotonic_and_isolated() {
        let mut ui = Ui::default();
        let vp = Size::new(200.0, 100.0);

        ui.begin_frame(Input::default(), vp, 0.016);
        let id_a = ui.request_clipboard_image();
        assert!(id_a.is_valid());
        let frame_a = ui.end_frame(block(10.0, 10.0));
        assert_eq!(
            frame_a.request_clipboard_image,
            Some(ClipboardImageRequest {
                id: id_a,
                max_bytes: DEFAULT_CLIPBOARD_IMAGE_MAX_BYTES,
            })
        );

        ui.begin_frame(Input::default(), vp, 0.016);
        let id_b = ui.request_clipboard_image_with_limit(2048);
        assert!(id_b > id_a);
        let frame_b = ui.end_frame(block(10.0, 10.0));
        assert_eq!(
            frame_b.request_clipboard_image,
            Some(ClipboardImageRequest {
                id: id_b,
                max_bytes: 2048,
            })
        );

        // Stale delivery for superseded `id_a` must be rejected at delivery time.
        assert!(!ui.deliver_clipboard_image(ClipboardImageDelivery {
            id: id_a,
            outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(vec![9, 9, 9])),
        }));

        // Delivery for active `id_b` is accepted, and must NOT be consumed by stale `id_a` or 0.
        assert!(ui.deliver_clipboard_image(ClipboardImageDelivery {
            id: id_b,
            outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(vec![1, 2, 3])),
        }));
        ui.begin_frame(Input::default(), vp, 0.016);
        assert_eq!(
            ui.take_clipboard_image_for(ClipboardImageRequestId::new(0)),
            None
        );
        assert_eq!(ui.take_clipboard_image_for(id_a), None);
        assert_eq!(
            ui.take_clipboard_image_for(id_b),
            Some(ClipboardImageOutcome::Image(ClipboardImage::Png(vec![
                1, 2, 3
            ])))
        );
        assert_eq!(ui.take_clipboard_image_for(id_b), None);

        // Invalidation clears an already-queued delivery before begin_frame can surface it.
        let id_c = ui.request_clipboard_image();
        let _ = ui.end_frame(block(10.0, 10.0));
        assert!(ui.deliver_clipboard_image(ClipboardImageDelivery {
            id: id_c,
            outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(vec![4, 5, 6])),
        }));
        ui.invalidate_clipboard_image_requests();
        ui.begin_frame(Input::default(), vp, 0.016);
        assert_eq!(ui.clipboard_image_in(), None);
        assert_eq!(ui.take_clipboard_image(), None);
        assert!(!ui.deliver_clipboard_image(ClipboardImageDelivery {
            id: id_c,
            outcome: ClipboardImageOutcome::Image(ClipboardImage::Png(vec![4, 5, 6])),
        }));
    }
}
