//! Non-GPU integration tests, linked once.
//!
//! `signal_scope` keeps its own binary: it renders on real Vulkan hardware against the CPU renderer.

mod common;

mod data;
mod heatmap;
mod keyed;
mod meter;
#[allow(clippy::unwrap_used)]
mod phosphor_persistence;
mod signal_plot;
#[allow(clippy::unwrap_used)]
mod surfaces;
mod visual_primitives;
