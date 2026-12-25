#![forbid(unsafe_code)]
//! `morf-kit-curve`: curve data and curve editing for MORF 2.
//!
//! [`CurveModel`] is the curve, [`CurveSurface`] the hand on it, and [`CurveBank`] the way to the
//! audio thread. None of them draws: every editor has its own picture.

mod bank;
pub mod envelope;
mod model;
pub mod pchip;
mod state;
mod surface;
mod tools;

pub use bank::CurveBank;
pub use envelope::{
    ENVELOPE_VIEWPORT_KNEE, EnvelopeGrab, EnvelopeInput, EnvelopeStep, EnvelopeSurface,
    EnvelopeViewport, format_duration, gesture_position, gesture_seconds, snap_bend, snap_level,
    snap_seconds,
};
pub use model::{
    CLIPBOARD_HEADER, CurveConstraints, CurveEdit, CurveModel, CurveParseError,
    DEFAULT_SEGMENT_STEPS, Knot, MAX_SEGMENT_STEPS, MAX_SKEW, MIN_SEGMENT_STEPS, SegmentMode, Tag,
    bend_at, bend_to_tension, douglas_peucker, half_cosine, segment_shape, shape, shape2,
    tension_to_bend, unshape, wrap_phase,
};
pub use pchip::{
    PCHIP_DEEPEST_DB, PCHIP_PRESETS, PchipKnots, PchipPlot, PchipPlotPalette, draw_pchip_plot,
    eval_pchip, pchip_norm_from_point, pchip_plot_canvas, pchip_plot_point, pchip_plot_rect,
};
pub use state::{CurveAction, CurveState, GestureInput, Hit, PlotView};
pub use surface::{CurveSurface, Edited, Place, PointSpec};
pub use tools::{BrushShape, CurveTool, GRID_X_PRESETS, GRID_Y_PRESETS, GridSpec};
