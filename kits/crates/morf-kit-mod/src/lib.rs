#![forbid(unsafe_code)]
//! `morf-kit-mod`: generic drag-to-route modulation graph primitives for MORF 2.
//!
//! Plugins supply their own source/target identifiers and a [`ModLegality`] predicate; this crate
//! stays completely domain-agnostic while owning drag-to-connect, hover audition, inline depth
//! editing with Escape rollback, smooth cubic Bézier cables, depth rings, port badges, and
//! borderless tonal route-inspector rows.

pub mod geometry;
pub mod model;
pub mod state;
pub mod view;

pub use geometry::{
    CableCurve, PortAnchor, cable_curve, is_finite_point, pie_arc_angles, ring_arc_angles,
    snap_target_port,
};
pub use model::{
    AllowAllLegality, FnLegality, ModConnectionStatus, ModEdit, ModLegality, ModMode, ModPolarity,
    ModPortDesc, ModRemap, ModRoute, ModRouteDelta, ModRouteId, ModSourceId, ModTargetId,
    RouteInspectorRow,
};
pub use state::{
    AuditionTarget, DepthDragState, DragState, HoverAudition, ModEvent, ModGraphConfig,
    ModGraphState, PortHighlight,
};
pub use view::{
    CablePreview, CableVisual, DepthRingSpec, ModInspectorAction, PortBadgeSpec, PortKind,
    cable_overlay, mod_depth_ring, mod_inspector, mod_inspector_row, mod_port_badge,
    mod_reach_for_route, route_accent,
};
