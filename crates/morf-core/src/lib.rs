#![cfg_attr(kani, feature(never_type))]
//! `morf-core`: Pure hexagonal UI kernel for MORF Next.
//!
//! Zero GPU dependencies, zero OS dependencies, zero `unsafe` code.
//! Provides:
//! - Scale-free 2D geometry (`Rect`, `Size`)
//! - Compile-time widget identity hashing (`WidgetId`, `fnv1a_64`)
//! - Wait-free audio-to-UI telemetry (`AtomicParam`, `TripleBuffer`, `WakeFlag`)
//! - Hexagonal port traits (`RenderPort`, `SurfacePort`, `TextPort`, `AccessPort`)

pub mod geom;
pub mod id;
pub mod ports;
pub mod telemetry;

pub use geom::{Rect, Size};
pub use id::{WidgetId, fnv1a_64};
pub use ports::{
    A11yRole, AccessNodeDiff, AccessPort, FrameDamage, NativeSurfaceKind, NodeId, PopoverPlacement,
    PopoverSpec, RenderPort, SurfaceConfig, SurfaceId, SurfacePort, TextMeasure, TextPort,
};
pub use telemetry::{AtomicParam, EditBracket, TripleBuffer, WakeFlag};
