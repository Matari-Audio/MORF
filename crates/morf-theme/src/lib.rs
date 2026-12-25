//! `morf-theme`: Perceptual colour science and hierarchical theme resolution.
//!
//! A [`ThemeSpec`] derives one set of [`ColorTokens`] with [`derive()`]: five tonal [`Plane`]s, inks at
//! WCAG AA and accents at 3:1 on every plane. [`Theme::resolve`] is the older depth-based resolver.

#![forbid(unsafe_code)]

pub mod apca;
pub mod contrast;
pub mod hierarchy;
pub mod oklch;
pub mod plane;
pub mod spec;

pub use apca::{apca_lc, enforce_apca};
pub use contrast::{contrast_ratio, ink_on, readable};
pub use hierarchy::{
    ControlVisualState, Corners, Look, Polarity, ResolvedSurface, SurfaceRole, Theme, ThemeSeed,
};
pub use oklch::{Color, LinearRgba, Oklch};
pub use plane::{AccentScope, Plane, PlaneContext, PlaneRole};
pub use spec::{Accent, ColorTokens, MIN_PLANE_STEP, ThemeSpec, derive, wash};
