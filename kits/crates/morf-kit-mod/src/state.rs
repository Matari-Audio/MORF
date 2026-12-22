//! Headless modulation-graph interaction state machine.
//!
//! Owns drag-to-connect (with live compatibility highlighting, snap-to-port, and Escape cancel),
//! symmetric hover audition, inline depth drag (with Shift precision, smooth mid-drag Shift
//! transitions, double-click reset, polarity toggle, and Escape rollback), selection, solo, bypass,
//! delete, and route-inspector projection.

use morf::geometry::Point;
use morf::prelude::FINE_DRAG;

use crate::geometry::{PortAnchor, is_finite_point, snap_target_port};
use crate::model::{
    ModEdit, ModLegality, ModMode, ModPolarity, ModPortDesc, ModRemap, ModRoute, ModRouteDelta,
    ModRouteId, ModSourceId, ModTargetId, RouteInspectorRow, format_depth_percent,
};

/// Default pixel radius for snapping a dragged cable onto a compatible target port.
pub const DEFAULT_SNAP_RADIUS_PX: f32 = 24.0;
/// Canonical vertical throw (pixels) mapping to a full `1.0` depth sweep during inline drag.
pub const DEFAULT_DEPTH_DRAG_THROW_PX: f32 = 120.0;
/// Default depth assigned when a new drag-to-connect route is committed.
pub const DEFAULT_NEW_ROUTE_DEPTH: f32 = 0.5;
/// Default temporary preview offset applied while hovering a source or route.
pub const DEFAULT_AUDITION_OFFSET: f32 = 0.15;

/// Tunable interaction parameters for [`ModGraphState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ModGraphConfig {
    pub snap_radius_px: f32,
    pub depth_drag_throw_px: f32,
    pub new_route_depth: f32,
    pub default_audition_offset: f32,
    pub fine_drag_scale: f32,
    /// When `false` (default), dragging a source onto a target that already has a route from that
    /// source is rejected and re-selects the existing route on release.
    pub allow_duplicate_routes: bool,
}

impl Default for ModGraphConfig {
    fn default() -> Self {
        Self {
            snap_radius_px: DEFAULT_SNAP_RADIUS_PX,
            depth_drag_throw_px: DEFAULT_DEPTH_DRAG_THROW_PX,
            new_route_depth: DEFAULT_NEW_ROUTE_DEPTH,
            default_audition_offset: DEFAULT_AUDITION_OFFSET,
            fine_drag_scale: FINE_DRAG,
            allow_duplicate_routes: false,
        }
    }
}

/// Visual compatibility highlight for a port during drag-to-connect.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortHighlight {
    Neutral,
    SourceActive,
    Compatible,
    CompatibleSnapped,
    Incompatible,
}

/// Active drag-from-source-port cable gesture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragState {
    pub source: ModSourceId,
    pub origin: Point,
    pub pointer: Point,
    pub hovered_target: Option<ModTargetId>,
    pub snapped_target: Option<ModTargetId>,
    pub compatible: bool,
}

/// What a temporary hover audition is previewing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AuditionTarget {
    Source(ModSourceId),
    Route(ModRouteId),
}

/// Active temporary hover audition preview; cleared unconditionally on leave or cancel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HoverAudition {
    pub target: AuditionTarget,
    pub preview_offset: f32,
}

/// Active inline depth-drag gesture with full rollback snapshot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthDragState {
    pub route: ModRouteId,
    pub start_pointer_y: f32,
    pub start_depth: f32,
    pub start_polarity: ModPolarity,
    pub last_pointer_y: f32,
    anchor_y: f32,
    anchor_depth: f32,
    last_fine: bool,
    changed: bool,
}

/// Events routed into [`ModGraphState::handle_event`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ModEvent {
    BeginDrag {
        source: ModSourceId,
        origin: Point,
    },
    DragMove {
        pointer: Point,
        targets: Vec<PortAnchor>,
    },
    EndDrag,
    HoverEnterSource {
        source: ModSourceId,
        preview_offset: Option<f32>,
    },
    HoverLeaveSource {
        source: ModSourceId,
    },
    HoverEnterRoute {
        route: ModRouteId,
        preview_offset: Option<f32>,
    },
    HoverLeaveRoute {
        route: ModRouteId,
    },
    ClearAudition,
    BeginDepthDrag {
        route: ModRouteId,
        pointer_y: f32,
        shift: bool,
    },
    DepthDragMove {
        pointer_y: f32,
        shift: bool,
    },
    EndDepthDrag,
    DoubleClickDepth {
        route: ModRouteId,
        default_depth: f32,
    },
    TogglePolarity {
        route: ModRouteId,
    },
    SetMode {
        route: ModRouteId,
        mode: ModMode,
    },
    ToggleMode {
        route: ModRouteId,
    },
    SetRemap {
        route: ModRouteId,
        remap: Option<ModRemap>,
    },
    ClearRemap {
        route: ModRouteId,
    },
    SelectRoute(Option<ModRouteId>),
    ToggleBypass {
        route: ModRouteId,
    },
    ToggleSolo {
        route: ModRouteId,
    },
    DeleteRoute {
        route: ModRouteId,
    },
    /// Cancels any active drag, depth edit, or hover audition and rolls back uncommitted changes.
    Cancel,
}

/// Complete interaction state for a generic modulation graph.
#[derive(Debug, Clone)]
pub struct ModGraphState {
    config: ModGraphConfig,
    routes: Vec<ModRoute>,
    next_route_id: u64,
    selected: Option<ModRouteId>,
    drag: Option<DragState>,
    depth_drag: Option<DepthDragState>,
    audition: Option<HoverAudition>,
}

impl Default for ModGraphState {
    fn default() -> Self {
        Self::new()
    }
}

impl ModGraphState {
    /// Creates an empty modulation graph with default interaction settings.
    #[must_use]
    pub fn new() -> Self {
        Self::with_config(ModGraphConfig::default())
    }

    /// Creates an empty modulation graph with custom interaction settings.
    #[must_use]
    pub fn with_config(config: ModGraphConfig) -> Self {
        Self {
            config,
            routes: Vec::new(),
            next_route_id: 1,
            selected: None,
            drag: None,
            depth_drag: None,
            audition: None,
        }
    }

    /// Returns the active configuration.
    #[must_use]
    pub const fn config(&self) -> ModGraphConfig {
        self.config
    }

    /// Returns all committed and currently previewed routes.
    #[must_use]
    pub fn routes(&self) -> &[ModRoute] {
        &self.routes
    }

    /// Looks up a route by its stable identifier.
    #[must_use]
    pub fn route(&self, id: ModRouteId) -> Option<&ModRoute> {
        self.routes.iter().find(|r| r.id == id)
    }

    /// Inserts a pre-existing route (for example when loading a preset or syncing from state).
    ///
    /// Advances the internal route ID counter past `route.id` so future drag-created routes stay
    /// unique.
    pub fn insert_route(&mut self, route: ModRoute) {
        if route.id.0 >= self.next_route_id {
            self.next_route_id = route.id.0.saturating_add(1);
        }
        if let Some(existing) = self.routes.iter_mut().find(|r| r.id == route.id) {
            *existing = route;
        } else {
            self.routes.push(route);
        }
    }

    /// Returns `true` if at least one route has solo enabled.
    #[must_use]
    pub fn any_solo(&self) -> bool {
        self.routes.iter().any(|r| r.solo)
    }

    /// Currently selected route identifier, if any.
    #[must_use]
    pub const fn selected(&self) -> Option<ModRouteId> {
        self.selected
    }

    /// Active drag-to-connect gesture, if any.
    #[must_use]
    pub const fn drag(&self) -> Option<&DragState> {
        self.drag.as_ref()
    }

    /// Active inline depth-drag gesture, if any.
    #[must_use]
    pub const fn depth_drag(&self) -> Option<&DepthDragState> {
        self.depth_drag.as_ref()
    }

    /// Active hover audition state, if any.
    #[must_use]
    pub const fn audition(&self) -> Option<&HoverAudition> {
        self.audition.as_ref()
    }

    /// Returns the live audition offset applying to `route_id` / `source_id`, or `0.0` if none.
    #[must_use]
    pub fn audition_offset_for(&self, route_id: ModRouteId, source_id: ModSourceId) -> f32 {
        match self.audition {
            Some(HoverAudition {
                target: AuditionTarget::Route(id),
                preview_offset,
            }) if id == route_id && preview_offset.is_finite() => preview_offset,
            Some(HoverAudition {
                target: AuditionTarget::Source(src),
                preview_offset,
            }) if src == source_id && preview_offset.is_finite() => preview_offset,
            _ => 0.0,
        }
    }

    /// Returns `true` if `route_id` or its source is currently being hover-auditioned.
    #[must_use]
    pub fn is_route_auditioning(&self, route_id: ModRouteId, source_id: ModSourceId) -> bool {
        matches!(
            self.audition,
            Some(HoverAudition {
                target: AuditionTarget::Route(id),
                ..
            }) if id == route_id
        ) || matches!(
            self.audition,
            Some(HoverAudition {
                target: AuditionTarget::Source(src),
                ..
            }) if src == source_id
        )
    }

    /// Returns the highlight state for a source port given current drag state.
    #[must_use]
    pub fn source_highlight(&self, source: ModSourceId) -> PortHighlight {
        if self.drag.is_some_and(|d| d.source == source) {
            PortHighlight::SourceActive
        } else {
            PortHighlight::Neutral
        }
    }

    /// Returns `true` if a route from `source` to `target` already exists.
    #[must_use]
    pub fn has_route(&self, source: ModSourceId, target: ModTargetId) -> bool {
        self.routes
            .iter()
            .any(|r| r.source == source && r.target == target)
    }

    fn can_connect_route(
        &self,
        source: ModSourceId,
        target: ModTargetId,
        legality: &impl ModLegality,
    ) -> bool {
        legality.can_connect(source, target)
            && (self.config.allow_duplicate_routes || !self.has_route(source, target))
    }

    /// Returns the highlight state for a target port given current drag state and `legality`.
    #[must_use]
    pub fn target_highlight(
        &self,
        target: ModTargetId,
        legality: &impl ModLegality,
    ) -> PortHighlight {
        let Some(drag) = self.drag else {
            return PortHighlight::Neutral;
        };
        if !self.can_connect_route(drag.source, target, legality) {
            return PortHighlight::Incompatible;
        }
        if drag.snapped_target == Some(target) {
            PortHighlight::CompatibleSnapped
        } else {
            PortHighlight::Compatible
        }
    }

    /// Processes one [`ModEvent`], updating state and returning any `History`-ready [`ModEdit`].
    pub fn handle_event(
        &mut self,
        event: ModEvent,
        legality: &impl ModLegality,
    ) -> Option<ModEdit> {
        match event {
            ModEvent::BeginDrag { source, origin } => {
                // Cancel any active depth drag before starting a cable drag.
                self.rollback_depth_drag();
                self.audition = None;
                let safe_origin = if is_finite_point(origin) {
                    origin
                } else {
                    Point::new(0.0, 0.0)
                };
                self.drag = Some(DragState {
                    source,
                    origin: safe_origin,
                    pointer: safe_origin,
                    hovered_target: None,
                    snapped_target: None,
                    compatible: false,
                });
                Some(ModEdit::Begin {
                    label: "Connect route",
                })
            }
            ModEvent::DragMove { pointer, targets } => {
                let mut drag = self.drag?;
                if is_finite_point(pointer) {
                    drag.pointer = pointer;
                }
                let candidate =
                    snap_target_port(drag.pointer, &targets, self.config.snap_radius_px);
                drag.hovered_target = candidate;
                match candidate {
                    Some(target) if self.can_connect_route(drag.source, target, legality) => {
                        drag.snapped_target = Some(target);
                        drag.compatible = true;
                    }
                    Some(_) | None => {
                        drag.snapped_target = None;
                        drag.compatible = false;
                    }
                }
                self.drag = Some(drag);
                None
            }
            ModEvent::EndDrag => {
                let drag = self.drag.take()?;
                self.audition = None;
                if let Some(target) = drag.snapped_target
                    && self.can_connect_route(drag.source, target, legality)
                {
                    let id = self.alloc_route_id();
                    let route = ModRoute::new(
                        id,
                        drag.source,
                        target,
                        self.config.new_route_depth,
                        ModPolarity::Unipolar,
                    );
                    self.routes.push(route.clone());
                    self.selected = Some(id);
                    Some(ModEdit::Commit(ModRouteDelta::Connect { route }))
                } else {
                    // When duplicates are disallowed, releasing over an existing legal route
                    // re-selects it cleanly instead of silently failing.
                    if let Some(target) = drag.hovered_target
                        && !self.config.allow_duplicate_routes
                        && legality.can_connect(drag.source, target)
                        && let Some(existing) = self
                            .routes
                            .iter()
                            .find(|r| r.source == drag.source && r.target == target)
                    {
                        self.selected = Some(existing.id);
                    }
                    Some(ModEdit::Cancel)
                }
            }
            ModEvent::HoverEnterSource {
                source,
                preview_offset,
            } => {
                if self.drag.is_some() || self.depth_drag.is_some() {
                    return None;
                }
                let offset = self.sanitize_audition_offset(preview_offset);
                self.audition = Some(HoverAudition {
                    target: AuditionTarget::Source(source),
                    preview_offset: offset,
                });
                None
            }
            ModEvent::HoverLeaveSource { source } => {
                if matches!(
                    self.audition,
                    Some(HoverAudition {
                        target: AuditionTarget::Source(s),
                        ..
                    }) if s == source
                ) {
                    self.audition = None;
                }
                None
            }
            ModEvent::HoverEnterRoute {
                route,
                preview_offset,
            } => {
                if self.drag.is_some() || self.depth_drag.is_some() {
                    return None;
                }
                if self.route(route).is_some() {
                    let offset = self.sanitize_audition_offset(preview_offset);
                    self.audition = Some(HoverAudition {
                        target: AuditionTarget::Route(route),
                        preview_offset: offset,
                    });
                }
                None
            }
            ModEvent::HoverLeaveRoute { route } => {
                if matches!(
                    self.audition,
                    Some(HoverAudition {
                        target: AuditionTarget::Route(r),
                        ..
                    }) if r == route
                ) {
                    self.audition = None;
                }
                None
            }
            ModEvent::ClearAudition => {
                self.audition = None;
                None
            }
            ModEvent::BeginDepthDrag {
                route,
                pointer_y,
                shift,
            } => {
                // Validate the target route before disturbing any active drag or audition,
                // then roll back any active drag BEFORE snapshotting committed start values.
                let _ = self.route(route)?;
                self.drag = None;
                self.rollback_depth_drag();
                self.audition = None;
                let target = self.route(route)?;
                let (start_depth, start_polarity) = (target.depth, target.polarity);
                let py = if pointer_y.is_finite() {
                    pointer_y
                } else {
                    0.0
                };
                self.selected = Some(route);
                self.depth_drag = Some(DepthDragState {
                    route,
                    start_pointer_y: py,
                    start_depth,
                    start_polarity,
                    last_pointer_y: py,
                    anchor_y: py,
                    anchor_depth: start_depth,
                    last_fine: shift,
                    changed: false,
                });
                Some(ModEdit::Begin {
                    label: "Adjust modulation depth",
                })
            }
            ModEvent::DepthDragMove { pointer_y, shift } => {
                if !pointer_y.is_finite() {
                    return None;
                }
                let throw = self.config.depth_drag_throw_px.max(1.0);
                let fine_scale = if self.config.fine_drag_scale.is_finite() {
                    self.config.fine_drag_scale.max(0.0)
                } else {
                    FINE_DRAG
                };
                let (route_id, prev_depth, prev_polarity, new_depth, polarity) = {
                    let drag = self.depth_drag.as_mut()?;
                    let route = self.routes.iter_mut().find(|r| r.id == drag.route)?;
                    // Re-anchor when Shift toggles mid-drag so depth never jumps discontinuously.
                    if shift != drag.last_fine {
                        drag.anchor_y = pointer_y;
                        drag.anchor_depth = route.depth;
                        drag.last_fine = shift;
                    }
                    drag.last_pointer_y = pointer_y;
                    let dy = drag.anchor_y - pointer_y;
                    let scale = if shift { fine_scale } else { 1.0 };
                    let raw = drag.anchor_depth + (dy / throw) * scale;
                    let clamped = route.polarity.clamp_depth(raw);
                    if (clamped - route.depth).abs() > f32::EPSILON {
                        drag.changed = true;
                    }
                    route.depth = clamped;
                    (
                        route.id,
                        drag.start_depth,
                        drag.start_polarity,
                        clamped,
                        route.polarity,
                    )
                };
                Some(ModEdit::Preview(ModRouteDelta::SetDepth {
                    route: route_id,
                    prev_depth,
                    prev_polarity,
                    depth: new_depth,
                    polarity,
                }))
            }
            ModEvent::EndDepthDrag => {
                let drag = self.depth_drag.take()?;
                let Some(route) = self.route(drag.route) else {
                    return Some(ModEdit::Cancel);
                };
                let depth_changed = (route.depth - drag.start_depth).abs() > f32::EPSILON;
                let polarity_changed = route.polarity != drag.start_polarity;
                if drag.changed || depth_changed || polarity_changed {
                    Some(ModEdit::Commit(ModRouteDelta::SetDepth {
                        route: route.id,
                        prev_depth: drag.start_depth,
                        prev_polarity: drag.start_polarity,
                        depth: route.depth,
                        polarity: route.polarity,
                    }))
                } else {
                    Some(ModEdit::Cancel)
                }
            }
            ModEvent::DoubleClickDepth {
                route,
                default_depth,
            } => {
                self.route(route)?;
                if self.depth_drag.is_some_and(|d| d.route == route) {
                    self.rollback_depth_drag();
                }
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                let (prev_depth, prev_polarity) = (target.depth, target.polarity);
                let clamped = target.polarity.clamp_depth(default_depth);
                target.depth = clamped;
                self.selected = Some(route);
                Some(ModEdit::Commit(ModRouteDelta::SetDepth {
                    route,
                    prev_depth,
                    prev_polarity,
                    depth: clamped,
                    polarity: target.polarity,
                }))
            }
            ModEvent::TogglePolarity { route } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                let (prev_polarity, prev_depth) = (target.polarity, target.depth);
                let next_polarity = prev_polarity.toggle();
                let next_depth = next_polarity.clamp_depth(prev_depth);
                target.polarity = next_polarity;
                target.depth = next_depth;
                self.selected = Some(route);
                let delta = ModRouteDelta::TogglePolarity {
                    route,
                    prev_polarity,
                    prev_depth,
                    polarity: next_polarity,
                    depth: next_depth,
                };
                if let Some(drag) = self.depth_drag.as_mut()
                    && drag.route == route
                {
                    drag.anchor_depth = next_depth;
                    drag.anchor_y = drag.last_pointer_y;
                    drag.changed = true;
                    // Stay inside the active drag transaction until EndDepthDrag or Cancel.
                    Some(ModEdit::Preview(delta))
                } else {
                    Some(ModEdit::Commit(delta))
                }
            }
            ModEvent::SetMode { route, mode } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                let prev_mode = target.mode;
                if prev_mode == mode {
                    return None;
                }
                target.mode = mode;
                self.selected = Some(route);
                Some(ModEdit::Commit(ModRouteDelta::SetMode {
                    route,
                    prev_mode,
                    mode,
                }))
            }
            ModEvent::ToggleMode { route } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                let prev_mode = target.mode;
                let mode = prev_mode.toggle();
                target.mode = mode;
                self.selected = Some(route);
                Some(ModEdit::Commit(ModRouteDelta::SetMode {
                    route,
                    prev_mode,
                    mode,
                }))
            }
            ModEvent::SetRemap { route, remap } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                let sanitized =
                    remap.map(|r| ModRemap::new(r.in_min, r.in_max, r.out_min, r.out_max, r.curve));
                let prev_remap = target.remap;
                if prev_remap == sanitized {
                    return None;
                }
                target.remap = sanitized;
                self.selected = Some(route);
                Some(ModEdit::Commit(ModRouteDelta::SetRemap {
                    route,
                    prev_remap,
                    remap: sanitized,
                }))
            }
            ModEvent::ClearRemap { route } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                let prev_remap = target.remap.take()?;
                self.selected = Some(route);
                Some(ModEdit::Commit(ModRouteDelta::SetRemap {
                    route,
                    prev_remap: Some(prev_remap),
                    remap: None,
                }))
            }
            ModEvent::SelectRoute(route) => {
                self.selected = route.filter(|id| self.route(*id).is_some());
                None
            }
            ModEvent::ToggleBypass { route } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                target.bypassed = !target.bypassed;
                let bypassed = target.bypassed;
                Some(ModEdit::Commit(ModRouteDelta::SetBypass {
                    route,
                    bypassed,
                }))
            }
            ModEvent::ToggleSolo { route } => {
                let target = self.routes.iter_mut().find(|r| r.id == route)?;
                target.solo = !target.solo;
                let solo = target.solo;
                Some(ModEdit::Commit(ModRouteDelta::SetSolo { route, solo }))
            }
            ModEvent::DeleteRoute { route } => {
                let idx = self.routes.iter().position(|r| r.id == route)?;
                let removed = self.routes.remove(idx);
                if self.selected == Some(route) {
                    self.selected = None;
                }
                if self.depth_drag.is_some_and(|d| d.route == route) {
                    self.depth_drag = None;
                }
                if matches!(
                    self.audition,
                    Some(HoverAudition {
                        target: AuditionTarget::Route(r),
                        ..
                    }) if r == route
                ) {
                    self.audition = None;
                }
                Some(ModEdit::Commit(ModRouteDelta::Delete { removed }))
            }
            ModEvent::Cancel => {
                let had_drag = self.drag.take().is_some();
                let had_depth = self.rollback_depth_drag();
                self.audition = None;
                // Hover audition never emits Begin, so clearing audition alone must not emit Cancel.
                if had_drag || had_depth {
                    Some(ModEdit::Cancel)
                } else {
                    None
                }
            }
        }
    }

    /// Builds borderless inspector view-model rows for all routes using plugin-supplied port names.
    #[must_use]
    pub fn inspector_rows(
        &self,
        sources: &[ModPortDesc<ModSourceId>],
        targets: &[ModPortDesc<ModTargetId>],
    ) -> Vec<RouteInspectorRow> {
        let any_solo = self.any_solo();
        self.routes
            .iter()
            .map(|r| {
                let src_desc = sources.iter().find(|s| s.id == r.source);
                let dst_desc = targets.iter().find(|t| t.id == r.target);
                let source_label = src_desc
                    .map(|s| s.label.clone())
                    .unwrap_or_else(|| r.source.to_string());
                let target_label = dst_desc
                    .map(|t| t.label.clone())
                    .unwrap_or_else(|| r.target.to_string());
                let audition_offset = self.audition_offset_for(r.id, r.source);
                let display_depth =
                    if audition_offset.abs() > f32::EPSILON && r.is_audible(any_solo) {
                        r.polarity.clamp_depth(r.depth + audition_offset)
                    } else {
                        r.depth
                    };
                RouteInspectorRow {
                    id: r.id,
                    source: r.source,
                    target: r.target,
                    source_label,
                    target_label,
                    caption: r.label.clone(),
                    depth: display_depth,
                    depth_text: format_depth_percent(display_depth, r.polarity),
                    polarity: r.polarity,
                    mode: r.mode,
                    remap: r.remap,
                    has_remap: r.remap.is_some(),
                    bypassed: r.bypassed,
                    solo: r.solo,
                    audible: r.is_audible(any_solo),
                    selected: self.selected == Some(r.id),
                    auditioning: self.is_route_auditioning(r.id, r.source),
                    accent_slot: src_desc.and_then(|s| s.accent_slot),
                }
            })
            .collect()
    }

    fn alloc_route_id(&mut self) -> ModRouteId {
        let id = ModRouteId(self.next_route_id);
        self.next_route_id = self.next_route_id.saturating_add(1);
        id
    }

    fn rollback_depth_drag(&mut self) -> bool {
        let Some(drag) = self.depth_drag.take() else {
            return false;
        };
        if let Some(route) = self.routes.iter_mut().find(|r| r.id == drag.route) {
            route.depth = drag.start_depth;
            route.polarity = drag.start_polarity;
        }
        true
    }

    fn sanitize_audition_offset(&self, requested: Option<f32>) -> f32 {
        let val = requested.unwrap_or(self.config.default_audition_offset);
        if val.is_finite() {
            val.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }
}
