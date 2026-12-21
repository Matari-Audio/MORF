#![forbid(unsafe_code)]
//! `morf-kit-timeline`: generic timeline viewport transforms, adaptive ruler/grid engine,
//! interactive selection/trim/playhead/marker state with Escape cancel rollback, and borderless
//! tonal MORF 2 visual primitives.

mod ruler;
mod state;
mod view;
mod viewport;

pub use ruler::{
    RulerConfig, RulerTick, RulerTicks, SnapConfig, SnapResult, SnapTarget, TickKind,
    compute_ruler, format_beats, format_samples, format_seconds, resolve_snap,
};
pub use state::{
    DragMode, EditPhase, HitResult, HitZone, Marker, MarkerId, TimeSelection, TimelineEdit,
    TimelineEvent, TimelineState,
};
pub use view::{
    grid_layer, marker_layer, playhead_layer, ruler_strip, selection_layer, timeline_interact,
    timeline_overlay, timeline_view,
};
pub use viewport::{Orientation, TimeAxis, TimeUnit, TimelineViewport};
