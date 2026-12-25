#![forbid(unsafe_code)]
//! `morf-kit-curve`: curve data and curve editing for MORF 2.
//!
//! [`CurveModel`] is the curve, [`CurveSurface`] the hand on it, and [`CurveBank`] the way to the
//! audio thread. None of them draws: every editor has its own picture.

mod bank;
mod model;
mod state;
mod surface;
mod tools;

pub use bank::CurveBank;
pub use model::{
    CLIPBOARD_HEADER, CurveConstraints, CurveEdit, CurveModel, CurveParseError,
    DEFAULT_SEGMENT_STEPS, Knot, MAX_SEGMENT_STEPS, MAX_SKEW, MIN_SEGMENT_STEPS, SegmentMode, Tag,
    bend_at, bend_to_tension, douglas_peucker, half_cosine, segment_shape, shape, shape2,
    tension_to_bend, unshape, wrap_phase,
};
pub use state::{CurveAction, CurveState, GestureInput, Hit, PlotView};
pub use surface::{CurveSurface, Edited, Place, PointSpec};
pub use tools::{BrushShape, CurveTool, GRID_X_PRESETS, GRID_Y_PRESETS, GridSpec};
