//! Non-GPU integration tests, linked once.
//!
//! `gpu_art` keeps its own binary: it renders on real Vulkan hardware (`feature = "vulkan-ffi"`).

#[path = "../common/mod.rs"]
mod common;

mod art_primitives;
mod behavior;
mod behavior_ui;
mod card;
#[allow(clippy::unwrap_used)]
mod containers;
mod gesture;
mod music_art;
mod prim;
