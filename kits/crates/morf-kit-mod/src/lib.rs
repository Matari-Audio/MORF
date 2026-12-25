#![forbid(unsafe_code)]
//! `morf-kit-mod`: how a modulation route looks. Cables, ring arcs and the route inspector row.
//! Which routes exist, and what a drag does to them, is the plugin's own.

mod geometry;
mod model;
mod view;

pub use geometry::{CableCurve, cable_curve, is_finite_point, ring_arc_angles};
pub use model::{ModMode, ModPolarity, ModRouteId, RouteInspectorRow, format_depth_percent};
pub use view::{CablePreview, CableVisual, ModInspectorAction, cable_overlay, mod_inspector_row};
