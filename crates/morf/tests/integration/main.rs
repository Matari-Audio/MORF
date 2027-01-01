//! Integration tests, linked once.
//!
//! `resize_alloc` keeps its own binary: it installs a process-wide counting allocator.

mod auto_damaged_rebuilds;
mod c1b_damage_and_dsl;
mod canvas_keyed;
mod dropin_compat;
mod frame_stages;
mod interaction;
mod layers_effects;
mod memo;
mod overhaul_tests;
mod planes;
mod renderer_regressions;
mod retained_slot_tree_and_lanes;
mod scrollbars_and_wheel;
mod shader_fill;
mod surgical_damage;
mod ux_proptests;
mod ux_tests;
mod v2_tdd_gates;
mod wave11_parity;
mod wave17_regressions;
mod wave7_regressions;
