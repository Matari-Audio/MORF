#![forbid(unsafe_code)]
//! `morf-kit-curve`: generic interactive curve editor built on MORF 2 and [`morf_kit::Tokens`].
//!
//! Combines exact point/segment manipulation (hit-testing, marquee multi-select, group move,
//! tension bend and skew, cursor-anchored wheel zoom/pan, ruler ticks) with brush and step
//! painting tools, author grids, active snap guides, copy/paste serialization, preset shapes,
//! and transactional [`CurveEdit`] / [`CurveAction`] events ready to bind to an external undo
//! history.

mod model;
mod state;
mod tools;
mod view;

pub use model::{
    AxisScale, CLIPBOARD_HEADER, CurveConstraints, CurveEdit, CurveModel, CurveParseError,
    CurveShape, DEFAULT_SEGMENT_STEPS, Knot, MAX_SEGMENT_STEPS, MAX_SKEW, MIN_SEGMENT_STEPS,
    SegmentMode, bend_at, bend_to_tension, douglas_peucker, half_cosine, shape, shape2,
    tension_to_bend, unshape, wrap_phase,
};
pub use state::{CurveAction, CurveState, GestureInput, Hit, PlotView};
pub use tools::{
    BrushShape, CurveTool, GRID_X_PRESETS, GRID_Y_PRESETS, GridSpec, SnapGuides, Tools,
    fit_pen_stroke, paint_cells,
};
pub use view::{CurveEditor, RulerTick, curve_editor, curve_toolbar};
