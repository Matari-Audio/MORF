//! `morf-theme`: Perceptual colour science and hierarchical theme resolution.
//!
//! Computes OKLCH/OKLab gamut-mapped colours, APCA-W3 contrast-enforced ink,
//! seed-derived [`Palette`]s, and depth-based [`ResolvedSurface`] tokens from a
//! [`ThemeSeed`] and nesting depth `d = 0..=4`.

#![forbid(unsafe_code)]

pub mod apca;
pub mod hierarchy;
pub mod oklch;

pub use apca::{apca_lc, enforce_apca};
pub use hierarchy::{
    ControlVisualState, Corners, Look, Palette, Polarity, ResolvedSurface, SurfaceRole, Theme,
    ThemeSeed,
};
pub use oklch::{Color, LinearRgba, Oklch};
