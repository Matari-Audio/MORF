#![forbid(unsafe_code)]
//! `morf-kit-mod`: unified modulation UI primitives — cables, endpoint projection, target range
//! summaries, depth pie badges, source/drop routing pills, and route inspector rows.

mod geometry;
mod model;
mod view;

pub use geometry::{
    CableCurve, PortAnchor, cable_curve, cable_endpoints_anchored, cable_endpoints_in,
    is_finite_point, ring_arc_angles,
};
pub use model::{
    ModMode, ModPolarity, ModReadout, ModRouteId, ModRouteSample, ModTargetSummary,
    RouteInspectorRow, format_depth_percent,
};
pub use view::{
    CablePreview, CableVisual, ModBadgeAction, ModDepthBadge, ModDropTarget, ModInspectorAction,
    ModInspectorRowConfig, ModSourceAction, ModSourcePill, active_mod_source, cable_overlay,
    clear_armed_mod_source, mod_depth_badge, mod_drop_target, mod_inspector_row,
    mod_inspector_row_interactive, mod_inspector_row_with, mod_source_pill,
};
