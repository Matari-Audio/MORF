//! Reusable studio drafting, acoustic geometry, and spatial microphone canvases for MORF 2.
#![allow(missing_debug_implementations, clippy::all)]

pub mod blueprint;
pub mod caliper;
pub mod faces;
pub mod glyphs;
pub mod meridian;
pub mod micplan;
pub mod theme;

/// Which 3D resonator body the acoustic stage / blueprint drafts (6 exhaustive pure continuum shapes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ResonatorBody {
    /// Sculpted cast bell of revolution (`StageProfile` + canons).
    #[default]
    Bell = 0,
    /// Hanging orchestral tubular chime beam / marimba bar.
    Tube = 1,
    /// Blown singing wine glass / crystal chalice.
    Vessel = 2,
    /// Suspended circular Chau / Tam-Tam / Opera gong with rolled rim and central boss.
    Gong = 3,
    /// Ancient Bianqing L-shaped bevelled stone chime.
    Stone = 4,
    /// Freestanding faceted mineral host matrix + radiating crystal spire cluster.
    Cluster = 5,
}
