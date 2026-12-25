#![forbid(unsafe_code)]
//! `morf-layout`: Scale-free layout utilities, device-pixel snapping, pins, and motion.
//!
//! Preserves MORF's scale contract: layout is bit-identical at 1x, 1.5x, and 2x;
//! snapping happens purely at the device-pixel grid boundary.

pub mod advanced;
pub mod motion;
pub use advanced::{Pin, PinAlign, PinAnchor, PinEdge, resolve_pin_rect};

/// Snap a logical coordinate onto the nearest physical device pixel.
#[inline]
pub fn snap_device(coord: f32, scale: f32) -> f32 {
    (coord * scale).round() / scale
}

/// Statistics from one incremental layout pass.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LayoutStats {
    pub visited: usize,
    pub skipped_subtrees: usize,
    pub pins_resolved: usize,
}
