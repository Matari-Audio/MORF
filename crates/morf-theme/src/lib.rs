//! `morf-theme`: Fail-safe hierarchical self-theming engine.
//!
//! Computes every surface, border, specular highlight, shadow, hover/press/focus
//! state, concentric corner radius, and APCA-guaranteed ink color mathematically
//! from a 3-parameter [`ThemeSeed`] and the node's nesting depth `d = 0..=4`.

#![forbid(unsafe_code)]

pub mod apca;
pub mod hierarchy;
pub mod oklch;

pub use apca::{apca_lc, enforce_apca};
pub use hierarchy::{
    ControlVisualState, Corners, Look, Polarity, ResolvedSurface, ShadowSpec, SurfaceRole, Theme,
    ThemeSeed,
};
pub use oklch::{Color, LinearRgba, Oklch};
