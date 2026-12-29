//! Non-GPU integration tests, linked once.
//!
//! Suites that render on a GPU, replace the global allocator, or are run by name in CI keep their own binary.

mod dock_tests;
mod geometry_lanes;
mod keyed_skip;
mod popup_window_host;
mod popup_window_pending;
