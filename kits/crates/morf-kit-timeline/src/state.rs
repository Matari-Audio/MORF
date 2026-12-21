//! Interactive timeline state: selection, trim handles with inversion, playhead, markers,
//! snap resolution, and Escape rollback emitting `History`-ready edit phases.

use morf::geometry::Point;
use morf::{Mods, Rect};
use morf_kit::Tone;

use crate::ruler::{
    RulerConfig, RulerTicks, SnapConfig, SnapTarget, compute_ruler, resolve_snap_inner,
};
use crate::viewport::{TimelineViewport, clamp_time};

/// Opaque marker identifier scoped to a [`TimelineState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MarkerId(pub u64);

/// A named timeline marker colored by a design-system [`Tone`].
#[derive(Debug, Clone, PartialEq)]
pub struct Marker {
    /// Unique identifier within the owning [`TimelineState`].
    pub id: MarkerId,
    /// Position in world seconds.
    pub time: f64,
    /// Short display label.
    pub label: String,
    /// Semantic token tone (zero raw colors).
    pub tone: Tone,
}

/// Normalized time selection range with invariant `start <= end`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeSelection {
    /// Earlier edge (in seconds).
    pub start: f64,
    /// Later edge (in seconds).
    pub end: f64,
}

impl TimeSelection {
    /// Builds a selection normalizing `(a, b)` so `start <= end`.
    #[must_use]
    pub fn new(a: f64, b: f64) -> Self {
        let a = if a.is_finite() { a } else { 0.0 };
        let b = if b.is_finite() { b } else { 0.0 };
        if a <= b {
            Self { start: a, end: b }
        } else {
            Self { start: b, end: a }
        }
    }

    /// Duration in seconds.
    #[inline]
    #[must_use]
    pub fn len(&self) -> f64 {
        (self.end - self.start).max(0.0)
    }

    /// Returns `true` when the selection has zero width.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() <= 0.0
    }

    /// Returns `true` when `t` lies inside `[start, end]`.
    #[inline]
    #[must_use]
    pub fn contains(&self, t: f64) -> bool {
        t >= self.start && t <= self.end
    }

    /// Clamps both edges to `[0.0, total]`.
    #[must_use]
    pub fn clamped(self, total: f64) -> Self {
        Self::new(clamp_time(self.start, total), clamp_time(self.end, total))
    }
}

/// Lifecycle phase of a timeline gesture — maps 1:1 onto transaction-based undo/redo history.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EditPhase {
    /// Gesture started and a rollback snapshot was captured.
    Begin,
    /// Live in-flight update during pointer drag.
    Preview,
    /// Gesture completed and should be committed as one undo step.
    Commit,
    /// Gesture cancelled (e.g. `Escape`); state was restored to its pre-drag snapshot.
    Cancel,
}

/// Payload describing what changed in a [`TimelineEvent`].
#[derive(Debug, Clone, PartialEq)]
pub enum TimelineEdit {
    /// Selection range changed or finished.
    Selection { start: f64, end: f64 },
    /// Selection was cleared.
    SelectionCleared,
    /// Playhead moved.
    Playhead { time: f64 },
    /// Marker was added.
    MarkerAdded { marker: Marker },
    /// Marker was moved.
    MarkerMoved { id: MarkerId, time: f64 },
    /// Marker was renamed.
    MarkerRenamed { id: MarkerId, label: String },
    /// Marker was deleted.
    MarkerDeleted { id: MarkerId },
    /// Viewport pan changed (no undo history step needed).
    ViewportPan { start: f64 },
}

/// Emitted edit event combining a lifecycle [`EditPhase`] with its [`TimelineEdit`] payload.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineEvent {
    /// Begin, Preview, Commit, or Cancel.
    pub phase: EditPhase,
    /// Domain edit payload.
    pub edit: TimelineEdit,
}

impl TimelineEvent {
    /// Returns `true` if this event commits an undoable edit.
    #[inline]
    #[must_use]
    pub const fn is_commit(&self) -> bool {
        matches!(self.phase, EditPhase::Commit)
    }

    /// Returns `true` if this event cancelled and rolled back an in-flight edit.
    #[inline]
    #[must_use]
    pub const fn is_cancel(&self) -> bool {
        matches!(self.phase, EditPhase::Cancel)
    }
}

/// Which surface of a timeline received a pointer interaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HitZone {
    /// Ruler strip: empty presses scrub the playhead.
    Ruler,
    /// Timeline lane body: empty presses create/replace a range selection.
    #[default]
    Body,
}

/// Hit-test classification at a pointer position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HitResult {
    /// Within [`TimelineState::marker_hit_px`] of a marker.
    Marker(MarkerId),
    /// Within [`TimelineState::handle_hit_px`] of the selection start edge.
    SelectionStart,
    /// Within [`TimelineState::handle_hit_px`] of the selection end edge.
    SelectionEnd,
    /// Inside the body of the selection (away from edges).
    SelectionBody,
    /// Within [`TimelineState::handle_hit_px`] of the playhead.
    Playhead,
    /// Open background space.
    Empty,
}

/// Active pointer gesture mode.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum DragMode {
    /// Idle (no gesture active).
    #[default]
    None,
    /// Dragging out a new range selection from `anchor_time`.
    SelectRange { anchor_time: f64 },
    /// Dragging the start edge while `fixed_end` stays anchored (inverts seamlessly if crossed).
    TrimStart { fixed_end: f64 },
    /// Dragging the end edge while `fixed_start` stays anchored (inverts seamlessly if crossed).
    TrimEnd { fixed_start: f64 },
    /// Scrubbing the playhead.
    ScrubPlayhead,
    /// Dragging a marker along the time axis.
    DragMarker { id: MarkerId },
    /// Panning the viewport from a screen anchor.
    Pan { anchor_px: f64, start_time: f64 },
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct UndoSnapshot {
    selection: Option<TimeSelection>,
    playhead: f64,
    marker: Option<(MarkerId, f64)>,
    viewport_start: f64,
}

/// Wheel zoom exponential factor per scroll unit.
const WHEEL_ZOOM_RATE: f64 = 0.18;
/// Wheel pan fraction of visible span per scroll unit.
const WHEEL_PAN_FRAC: f64 = 0.12;

/// Self-contained timeline interaction model owning viewport, selection, playhead, and markers.
#[derive(Debug, Clone, PartialEq)]
pub struct TimelineState {
    /// Viewport transform, orientation, tempo, and display unit.
    pub viewport: TimelineViewport,
    /// Current playhead position (seconds).
    pub playhead: f64,
    /// Optional active time range selection (`start <= end`).
    pub selection: Option<TimeSelection>,
    /// User markers sorted by time or insertion order.
    pub markers: Vec<Marker>,
    /// Snap-to-grid and snap-to-marker settings.
    pub snap: SnapConfig,
    /// Adaptive ruler layout settings.
    pub ruler_cfg: RulerConfig,
    /// Pixel hit radius for selection edge handles and the playhead.
    pub handle_hit_px: f64,
    /// Pixel hit radius for marker flags and lines.
    pub marker_hit_px: f64,
    next_marker_id: u64,
    drag: DragMode,
    drag_zone: Option<HitZone>,
    cancelled_zone: Option<HitZone>,
    snapshot: Option<UndoSnapshot>,
    active_snap: Option<SnapTarget>,
    selected_marker: Option<MarkerId>,
}

impl Default for TimelineState {
    fn default() -> Self {
        Self::new(TimelineViewport::default())
    }
}

impl TimelineState {
    /// Creates a new timeline state around `viewport`.
    #[must_use]
    pub fn new(viewport: TimelineViewport) -> Self {
        Self {
            viewport,
            playhead: 0.0,
            selection: None,
            markers: Vec::new(),
            snap: SnapConfig::default(),
            ruler_cfg: RulerConfig::default(),
            handle_hit_px: 8.0,
            marker_hit_px: 10.0,
            next_marker_id: 1,
            drag: DragMode::None,
            drag_zone: None,
            cancelled_zone: None,
            snapshot: None,
            active_snap: None,
            selected_marker: None,
        }
    }

    /// Returns `true` while a pointer gesture is active.
    #[inline]
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        !matches!(self.drag, DragMode::None)
    }

    /// Current pointer drag mode.
    #[inline]
    #[must_use]
    pub const fn drag_mode(&self) -> DragMode {
        self.drag
    }

    /// Zone that owns the active drag, if any.
    #[inline]
    #[must_use]
    pub const fn drag_zone(&self) -> Option<HitZone> {
        self.drag_zone
    }

    /// Zone whose drag was cancelled by `Escape` while the pointer remained held.
    #[inline]
    #[must_use]
    pub const fn cancelled_zone(&self) -> Option<HitZone> {
        self.cancelled_zone
    }

    /// Clears the post-`Escape` latch for `zone` once the pointer is released.
    #[inline]
    pub fn clear_cancelled_zone(&mut self, zone: HitZone) {
        if self.cancelled_zone == Some(zone) {
            self.cancelled_zone = None;
        }
    }

    /// Currently snapped guide target during an active drag, if any.
    #[inline]
    #[must_use]
    pub const fn active_snap(&self) -> Option<SnapTarget> {
        self.active_snap
    }

    /// Currently selected marker, if any.
    #[inline]
    #[must_use]
    pub const fn selected_marker(&self) -> Option<MarkerId> {
        self.selected_marker
    }

    /// Looks up a marker by ID.
    #[must_use]
    pub fn marker(&self, id: MarkerId) -> Option<&Marker> {
        self.markers.iter().find(|m| m.id == id)
    }

    /// Computes adaptive ruler ticks for `rect` along the active orientation.
    #[must_use]
    pub fn ticks_for(&self, rect: Rect) -> RulerTicks {
        compute_ruler(
            &self.viewport,
            self.viewport.orientation.time_span(rect),
            &self.ruler_cfg,
        )
    }

    /// Adds a marker clamped to `[0.0, total]` and returns its ID and commit event.
    pub fn add_marker(
        &mut self,
        time: f64,
        label: impl Into<String>,
        tone: Tone,
    ) -> (MarkerId, TimelineEvent) {
        let id = MarkerId(self.next_marker_id);
        self.next_marker_id = self.next_marker_id.saturating_add(1);
        let t = clamp_time(time, self.viewport.time.total);
        let marker = Marker {
            id,
            time: t,
            label: label.into(),
            tone,
        };
        self.markers.push(marker.clone());
        self.selected_marker = Some(id);
        (
            id,
            TimelineEvent {
                phase: EditPhase::Commit,
                edit: TimelineEdit::MarkerAdded { marker },
            },
        )
    }

    /// Renames marker `id` and returns a commit event when found.
    pub fn rename_marker(
        &mut self,
        id: MarkerId,
        label: impl Into<String>,
    ) -> Option<TimelineEvent> {
        let label = label.into();
        let m = self.markers.iter_mut().find(|m| m.id == id)?;
        m.label.clone_from(&label);
        Some(TimelineEvent {
            phase: EditPhase::Commit,
            edit: TimelineEdit::MarkerRenamed { id, label },
        })
    }

    /// Deletes marker `id` and returns a commit event when found.
    pub fn delete_marker(&mut self, id: MarkerId) -> Option<TimelineEvent> {
        let pos = self.markers.iter().position(|m| m.id == id)?;
        self.markers.remove(pos);
        if self.selected_marker == Some(id) {
            self.selected_marker = None;
        }
        if matches!(self.drag, DragMode::DragMarker { id: mid } if mid == id) {
            self.drag = DragMode::None;
            self.drag_zone = None;
            self.snapshot = None;
            self.active_snap = None;
        }
        Some(TimelineEvent {
            phase: EditPhase::Commit,
            edit: TimelineEdit::MarkerDeleted { id },
        })
    }

    /// Clears the current selection if present.
    pub fn clear_selection(&mut self) -> Option<TimelineEvent> {
        self.selection.take()?;
        Some(TimelineEvent {
            phase: EditPhase::Commit,
            edit: TimelineEdit::SelectionCleared,
        })
    }

    /// Hit-tests `pos` inside `rect` in priority order: markers, selection edges, playhead,
    /// selection body, empty.
    #[must_use]
    pub fn hit_test(&self, pos: Point, rect: Rect) -> HitResult {
        let px = self.viewport.point_time_px(pos);

        // 1. Markers (closest within marker_hit_px wins).
        let mut best_marker: Option<(MarkerId, f64)> = None;
        for m in &self.markers {
            let mpx = self.viewport.time_to_px(m.time, rect);
            let d = (px - mpx).abs();
            if d <= self.marker_hit_px && best_marker.is_none_or(|(_, bd)| d < bd) {
                best_marker = Some((m.id, d));
            }
        }
        if let Some((id, _)) = best_marker {
            return HitResult::Marker(id);
        }

        // 2. Selection trim edge handles (closest edge wins when selection is narrow).
        if let Some(sel) = self.selection {
            let spx = self.viewport.time_to_px(sel.start, rect);
            let epx = self.viewport.time_to_px(sel.end, rect);
            let ds = (px - spx).abs();
            let de = (px - epx).abs();
            let hs = ds <= self.handle_hit_px;
            let he = de <= self.handle_hit_px;
            if hs && he {
                return if ds <= de {
                    HitResult::SelectionStart
                } else {
                    HitResult::SelectionEnd
                };
            }
            if hs {
                return HitResult::SelectionStart;
            }
            if he {
                return HitResult::SelectionEnd;
            }
        }

        // 3. Playhead.
        let ppx = self.viewport.time_to_px(self.playhead, rect);
        if (px - ppx).abs() <= self.handle_hit_px {
            return HitResult::Playhead;
        }

        // 4. Inside selection body.
        if let Some(sel) = self.selection {
            let t = self.viewport.px_to_time(px, rect);
            if !sel.is_empty() && sel.contains(t) {
                return HitResult::SelectionBody;
            }
        }

        HitResult::Empty
    }

    /// Begins a pointer interaction inside `rect` and captures a rollback snapshot.
    pub fn begin_pointer(
        &mut self,
        pos: Point,
        rect: Rect,
        mods: Mods,
        zone: HitZone,
    ) -> Option<TimelineEvent> {
        if !pos.x.is_finite()
            || !pos.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
        {
            return None;
        }
        let hit = self.hit_test(pos, rect);
        let raw_t = clamp_time(
            self.viewport.point_to_time(pos, rect),
            self.viewport.time.total,
        );
        let snapped_t = if mods.alt {
            raw_t
        } else {
            self.resolve_time(raw_t, rect, None).0
        };

        let marker_snap = match hit {
            HitResult::Marker(id) => self.marker(id).map(|m| (id, m.time)),
            _ => None,
        };
        self.snapshot = Some(UndoSnapshot {
            selection: self.selection,
            playhead: self.playhead,
            marker: marker_snap,
            viewport_start: self.viewport.time.start,
        });
        self.active_snap = None;

        match hit {
            HitResult::Marker(id) => {
                self.selected_marker = Some(id);
                self.drag = DragMode::DragMarker { id };
                self.drag_zone = Some(zone);
                let t = self.marker(id).map_or(raw_t, |m| m.time);
                Some(TimelineEvent {
                    phase: EditPhase::Begin,
                    edit: TimelineEdit::MarkerMoved { id, time: t },
                })
            }
            HitResult::SelectionStart => {
                let sel = self.selection?;
                self.drag = DragMode::TrimStart { fixed_end: sel.end };
                self.drag_zone = Some(zone);
                Some(TimelineEvent {
                    phase: EditPhase::Begin,
                    edit: TimelineEdit::Selection {
                        start: sel.start,
                        end: sel.end,
                    },
                })
            }
            HitResult::SelectionEnd => {
                let sel = self.selection?;
                self.drag = DragMode::TrimEnd {
                    fixed_start: sel.start,
                };
                self.drag_zone = Some(zone);
                Some(TimelineEvent {
                    phase: EditPhase::Begin,
                    edit: TimelineEdit::Selection {
                        start: sel.start,
                        end: sel.end,
                    },
                })
            }
            HitResult::Playhead if zone == HitZone::Ruler => {
                self.drag = DragMode::ScrubPlayhead;
                self.drag_zone = Some(zone);
                self.playhead = snapped_t;
                Some(TimelineEvent {
                    phase: EditPhase::Begin,
                    edit: TimelineEdit::Playhead {
                        time: self.playhead,
                    },
                })
            }
            _ => match zone {
                HitZone::Ruler => {
                    self.drag = DragMode::ScrubPlayhead;
                    self.drag_zone = Some(zone);
                    self.playhead = snapped_t;
                    Some(TimelineEvent {
                        phase: EditPhase::Begin,
                        edit: TimelineEdit::Playhead {
                            time: self.playhead,
                        },
                    })
                }
                HitZone::Body => {
                    self.selected_marker = None;
                    self.drag = DragMode::SelectRange {
                        anchor_time: snapped_t,
                    };
                    self.drag_zone = Some(zone);
                    let sel = TimeSelection::new(snapped_t, snapped_t);
                    self.selection = Some(sel);
                    Some(TimelineEvent {
                        phase: EditPhase::Begin,
                        edit: TimelineEdit::Selection {
                            start: sel.start,
                            end: sel.end,
                        },
                    })
                }
            },
        }
    }

    /// Begins an explicit viewport pan gesture (e.g. middle-mouse drag).
    pub fn begin_pan(&mut self, pos: Point) -> TimelineEvent {
        self.snapshot = Some(UndoSnapshot {
            selection: self.selection,
            playhead: self.playhead,
            marker: None,
            viewport_start: self.viewport.time.start,
        });
        self.drag = DragMode::Pan {
            anchor_px: self.viewport.point_time_px(pos),
            start_time: self.viewport.time.start,
        };
        self.drag_zone = None;
        TimelineEvent {
            phase: EditPhase::Begin,
            edit: TimelineEdit::ViewportPan {
                start: self.viewport.time.start,
            },
        }
    }

    /// Updates an active pointer drag to `pos` inside `rect`.
    ///
    /// Selection edge trim drags seamlessly invert when dragged past the opposite edge.
    pub fn update_pointer(
        &mut self,
        pos: Point,
        rect: Rect,
        bypass_snap: bool,
    ) -> Option<TimelineEvent> {
        let drag = self.drag;
        if matches!(drag, DragMode::None) {
            return None;
        }
        if !pos.x.is_finite()
            || !pos.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
        {
            return None;
        }
        if let DragMode::Pan {
            anchor_px,
            start_time,
        } = drag
        {
            let cur_px = self.viewport.point_time_px(pos);
            let extent = self.viewport.orientation.time_span(rect);
            if !extent.is_finite() || extent <= 0.0 {
                return None;
            }
            let delta_px = cur_px - anchor_px;
            let delta_norm = match self.viewport.orientation {
                crate::viewport::Orientation::Horizontal
                | crate::viewport::Orientation::VerticalTopDown => -delta_px / extent,
                crate::viewport::Orientation::VerticalBottomUp => delta_px / extent,
            };
            self.viewport.time.start = start_time + delta_norm * self.viewport.time.span;
            self.viewport.time.clamp();
            return Some(TimelineEvent {
                phase: EditPhase::Preview,
                edit: TimelineEdit::ViewportPan {
                    start: self.viewport.time.start,
                },
            });
        }

        let raw_t = clamp_time(
            self.viewport.point_to_time(pos, rect),
            self.viewport.time.total,
        );
        let exclude = match drag {
            DragMode::DragMarker { id } => Some(id),
            _ => None,
        };
        let (t, target) = if bypass_snap {
            (raw_t, None)
        } else {
            self.resolve_time(raw_t, rect, exclude)
        };
        self.active_snap = target;

        match drag {
            DragMode::SelectRange { anchor_time } => {
                let sel = TimeSelection::new(anchor_time, t).clamped(self.viewport.time.total);
                self.selection = Some(sel);
                Some(TimelineEvent {
                    phase: EditPhase::Preview,
                    edit: TimelineEdit::Selection {
                        start: sel.start,
                        end: sel.end,
                    },
                })
            }
            DragMode::TrimStart { fixed_end } => {
                // Dragging past fixed_end automatically inverts start and end.
                let sel = TimeSelection::new(t, fixed_end).clamped(self.viewport.time.total);
                self.selection = Some(sel);
                Some(TimelineEvent {
                    phase: EditPhase::Preview,
                    edit: TimelineEdit::Selection {
                        start: sel.start,
                        end: sel.end,
                    },
                })
            }
            DragMode::TrimEnd { fixed_start } => {
                // Dragging past fixed_start automatically inverts start and end.
                let sel = TimeSelection::new(fixed_start, t).clamped(self.viewport.time.total);
                self.selection = Some(sel);
                Some(TimelineEvent {
                    phase: EditPhase::Preview,
                    edit: TimelineEdit::Selection {
                        start: sel.start,
                        end: sel.end,
                    },
                })
            }
            DragMode::ScrubPlayhead => {
                self.playhead = t;
                Some(TimelineEvent {
                    phase: EditPhase::Preview,
                    edit: TimelineEdit::Playhead { time: t },
                })
            }
            DragMode::DragMarker { id } => {
                if let Some(m) = self.markers.iter_mut().find(|m| m.id == id) {
                    m.time = t;
                    Some(TimelineEvent {
                        phase: EditPhase::Preview,
                        edit: TimelineEdit::MarkerMoved { id, time: t },
                    })
                } else {
                    None
                }
            }
            DragMode::None | DragMode::Pan { .. } => None,
        }
    }

    /// Ends the active pointer drag and emits [`EditPhase::Commit`].
    pub fn end_pointer(&mut self) -> Option<TimelineEvent> {
        let drag = std::mem::take(&mut self.drag);
        self.drag_zone = None;
        self.snapshot = None;
        self.active_snap = None;

        match drag {
            DragMode::None => None,
            DragMode::SelectRange { .. }
            | DragMode::TrimStart { .. }
            | DragMode::TrimEnd { .. } => {
                let sel = self.selection?;
                Some(TimelineEvent {
                    phase: EditPhase::Commit,
                    edit: TimelineEdit::Selection {
                        start: sel.start,
                        end: sel.end,
                    },
                })
            }
            DragMode::ScrubPlayhead => Some(TimelineEvent {
                phase: EditPhase::Commit,
                edit: TimelineEdit::Playhead {
                    time: self.playhead,
                },
            }),
            DragMode::DragMarker { id } => {
                let time = self.marker(id)?.time;
                Some(TimelineEvent {
                    phase: EditPhase::Commit,
                    edit: TimelineEdit::MarkerMoved { id, time },
                })
            }
            DragMode::Pan { .. } => Some(TimelineEvent {
                phase: EditPhase::Commit,
                edit: TimelineEdit::ViewportPan {
                    start: self.viewport.time.start,
                },
            }),
        }
    }

    /// Cancels the active drag (typically on `Escape`), restoring the exact pre-drag snapshot.
    pub fn cancel_drag(&mut self) -> Option<TimelineEvent> {
        let drag = std::mem::take(&mut self.drag);
        let zone = self.drag_zone.take();
        let snap = self.snapshot.take();
        self.active_snap = None;
        if matches!(drag, DragMode::None) {
            return None;
        }
        self.cancelled_zone = zone;
        let snap = snap?;
        match drag {
            DragMode::SelectRange { .. }
            | DragMode::TrimStart { .. }
            | DragMode::TrimEnd { .. } => {
                self.selection = snap.selection;
                Some(TimelineEvent {
                    phase: EditPhase::Cancel,
                    edit: match snap.selection {
                        Some(sel) => TimelineEdit::Selection {
                            start: sel.start,
                            end: sel.end,
                        },
                        None => TimelineEdit::SelectionCleared,
                    },
                })
            }
            DragMode::ScrubPlayhead => {
                self.playhead = snap.playhead;
                Some(TimelineEvent {
                    phase: EditPhase::Cancel,
                    edit: TimelineEdit::Playhead {
                        time: self.playhead,
                    },
                })
            }
            DragMode::DragMarker { id } => {
                let restored = if let Some((mid, time)) = snap.marker
                    && mid == id
                    && let Some(m) = self.markers.iter_mut().find(|m| m.id == id)
                {
                    m.time = time;
                    time
                } else {
                    self.marker(id).map_or(0.0, |m| m.time)
                };
                Some(TimelineEvent {
                    phase: EditPhase::Cancel,
                    edit: TimelineEdit::MarkerMoved { id, time: restored },
                })
            }
            DragMode::Pan { .. } => {
                self.viewport.time.start = snap.viewport_start;
                self.viewport.time.clamp();
                Some(TimelineEvent {
                    phase: EditPhase::Cancel,
                    edit: TimelineEdit::ViewportPan {
                        start: self.viewport.time.start,
                    },
                })
            }
            DragMode::None => None,
        }
    }

    /// Processes a scroll-wheel event for cursor-anchored zoom or horizontal/vertical pan.
    ///
    /// Returns `true` when the viewport changed.
    pub fn handle_wheel(
        &mut self,
        delta_x: f64,
        delta_y: f64,
        anchor_pos: Point,
        rect: Rect,
        mods: Mods,
        zone: HitZone,
    ) -> bool {
        if !delta_x.is_finite()
            || !delta_y.is_finite()
            || !anchor_pos.x.is_finite()
            || !anchor_pos.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
        {
            return false;
        }
        let zoom_gesture = mods.ctrl || mods.meta || (zone == HitZone::Ruler && !mods.shift);
        if zoom_gesture && delta_y.abs() > 0.0 {
            let factor = (delta_y * WHEEL_ZOOM_RATE).exp();
            return self.viewport.zoom_at_point(anchor_pos, rect, factor);
        }
        let pan_delta = if delta_x.abs() > 0.0 {
            -delta_x
        } else if mods.shift || zone == HitZone::Body {
            -delta_y
        } else {
            0.0
        };
        if pan_delta.abs() > 0.0 {
            return self
                .viewport
                .time
                .pan_by_units(pan_delta * self.viewport.time.span * WHEEL_PAN_FRAC);
        }
        false
    }

    fn resolve_time(
        &self,
        raw_time: f64,
        rect: Rect,
        exclude_marker: Option<MarkerId>,
    ) -> (f64, Option<SnapTarget>) {
        if !self.snap.enabled {
            return (raw_time, None);
        }
        let extent = self.viewport.orientation.time_span(rect);
        let ticks = compute_ruler(&self.viewport, extent, &self.ruler_cfg);
        let res = resolve_snap_inner(
            raw_time,
            &self.viewport,
            extent,
            &ticks,
            &self.markers,
            exclude_marker,
            &self.snap,
        );
        (res.time, res.target)
    }
}
