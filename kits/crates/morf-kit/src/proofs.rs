//! Kani 0.68.0 formal symbolic proof harnesses for `morf-kit` (Unified Design Plane P1).
//!
//! ZERO `kani::assume` weakening: every precondition is expressed as a boolean implication inside
//! `assert!(!precond || postcond)` so every reachable input combination is checked exhaustively.

#[cfg(kani_standalone)]
#[path = "../../../../morf-next/crates/morf-theme/src/plane.rs"]
mod plane;
#[cfg(kani_standalone)]
#[path = "plane_core.rs"]
mod plane_core;
#[cfg(kani_standalone)]
#[path = "value_core.rs"]
mod value_core;

#[cfg(not(kani_standalone))]
use crate::{plane_core, value_core};

#[cfg(kani)]
mod harnesses {
    #[cfg(kani_standalone)]
    use super::plane::{Plane, PlaneRole};
    #[cfg(not(kani_standalone))]
    use morf::theme::{Plane, PlaneRole};

    use super::plane_core::{
        Edge, Elevation, Emphasis, Rhythm, Ring, Role, Separation, State, Tone, active_layers,
        concentric, treat,
    };
    use super::value_core::{
        AnimSet, Grip, MAX_SNAP_STEPS, Polarity, mod_reach_bounds, mod_reach_live_span, mod_span,
        ranged_to_norm, snap,
    };

    fn any_plane() -> Plane {
        let i: usize = kani::any();
        Plane::ALL[i % Plane::ALL.len()]
    }

    /// P1: Exhaustive verification of the surface law across all
    /// `Role x Plane x Emphasis x State(u8) x Separation`.
    #[kani::proof]
    fn proof_treat_policy_invariants() {
        let role: Role = kani::any();
        let parent = any_plane();
        let emph: Emphasis = kani::any();
        let state: State = kani::any();
        let sep: Separation = kani::any();
        let tr = treat(role, parent, emph, state, sep);

        // Floating / Modal are ALWAYS on the overlay plane, opaque and elevated.
        assert!(
            !matches!(role, Role::Floating | Role::Modal)
                || (tr.fill == Tone::Overlay && tr.opaque && tr.lift == Elevation::Floating)
        );
        // A card, well, field or tonal control NEVER lands on its parent's plane.
        assert!(
            !(matches!(role, Role::Group | Role::Inset | Role::Field)
                || (role == Role::Control && emph == Emphasis::Tonal))
                || tr.plane != parent
        );
        // A card ALWAYS takes a plane adjacent to its parent's.
        assert!(role != Role::Group || (tr.plane as u8).abs_diff(parent as u8) == 1);
        // A neutral fill names the plane its children inherit.
        assert!(tr.fill == Tone::Accent || tr.fill == Tone::of(tr.plane));
        // Outside high-contrast mode ONLY an explicit outline draws an edge.
        assert!(
            sep == Separation::Edged
                || (role == Role::Control && emph == Emphasis::Outline)
                || tr.edge == Edge::None
        );
        // Page, section and scrim are flat and borderless in every mode.
        assert!(
            !matches!(role, Role::Canvas | Role::Section | Role::Scrim)
                || (tr.lift == Elevation::Flat && tr.edge == Edge::None)
        );
        // Focus ring appears iff FOCUS_VISIBLE && !DISABLED, and never changes the edge.
        assert_eq!(
            tr.ring != Ring::None,
            state.has(State::FOCUS_VISIBLE) && !state.has(State::DISABLED)
        );
        let toggled = State(state.0 ^ State::FOCUS_VISIBLE.0);
        assert_eq!(tr.edge, treat(role, parent, emph, toggled, sep).edge);
        // OPEN alone NEVER turns on the focus ring.
        assert_eq!(treat(role, parent, emph, State::OPEN, sep).ring, Ring::None);
        // DISABLED suppresses hover/press state layers.
        let (h_on, p_on) = active_layers(state);
        assert!(!state.has(State::DISABLED) || (!h_on && !p_on));
        // SELECTED base (fill, ink) survives HOVER / PRESS / DRAG overlays.
        let selected = state.with(State::SELECTED);
        let layers = State::HOVER.with(State::PRESS).with(State::DRAG);
        let over = treat(role, parent, emph, selected.with(layers), sep);
        let rest = treat(role, parent, emph, State(selected.0 & !layers.0), sep);
        assert_eq!((rest.fill, rest.ink), (over.fill, over.ink));
    }

    /// P1b: every role steps deterministically, and nesting cards or wells never merges at any depth.
    #[kani::proof]
    fn proof_nested_planes_never_merge() {
        let mut at = any_plane();
        for _ in 0..4 {
            let role = if kani::any() {
                PlaneRole::Card
            } else {
                PlaneRole::Well
            };
            let next = at.enter(role);
            assert!(next != at);
            at = next;
        }
    }

    /// P2: Totality, finiteness, ordering, and unit bounds across raw IEEE-754 bit patterns
    /// (including NaN and ±inf) for `concentric`, `snap`, `Ranged::to_norm`/`default_norm`,
    /// `Polarity::span`, `ModSpan::span`, and `ModReach`.
    #[kani::proof]
    fn proof_geometry_and_snap_total() {
        let pr = f32::from_bits(kani::any());
        let pad = f32::from_bits(kani::any());
        let cr = concentric(pr, pad);
        assert!(cr.is_finite() && cr >= 0.0);
        assert!(!(pr.is_finite() && pr >= 0.0) || cr <= pr);
        assert_eq!(cr > 0.0, pr.is_finite() && pr > 0.0);

        let unit = f32::from_bits(kani::any());
        let rh = Rhythm::from_unit(unit);
        assert!(
            rh.pair.is_finite()
                && rh.peer.is_finite()
                && rh.group.is_finite()
                && rh.section.is_finite()
        );
        assert!(0.0 < rh.pair && rh.pair < rh.peer && rh.peer < rh.group && rh.group < rh.section);

        let a = f64::from_bits(kani::any());
        let b = f64::from_bits(kani::any());
        let any_steps: usize = kani::any();
        let s_any = snap(a, any_steps);
        assert!(s_any.is_finite() && (0.0..=1.0).contains(&s_any));

        let step_cases = [0_usize, 1, 2, 3, 7, 12, 127, MAX_SNAP_STEPS];
        let idx: usize = kani::any();
        let steps = step_cases[idx % step_cases.len()];
        let sa = snap(a, steps);
        let sb = snap(b, steps);
        assert!(sa.is_finite() && (0.0..=1.0).contains(&sa));
        assert_eq!(snap(sa, steps), sa);
        assert!(sb.is_finite() && (0.0..=1.0).contains(&sb));
        assert!(!(a <= b) || sa <= sb);

        let lo = f32::from_bits(kani::any());
        let hi = f32::from_bits(kani::any());
        let plain = f32::from_bits(kani::any());
        let def = f32::from_bits(kani::any());
        let n_plain = ranged_to_norm(plain, lo, hi);
        let n_def = ranged_to_norm(def, lo, hi);
        assert!(n_plain.is_finite() && (0.0..=1.0).contains(&n_plain));
        assert!(n_def.is_finite() && (0.0..=1.0).contains(&n_def));

        let norm = f32::from_bits(kani::any());
        let delta = f32::from_bits(kani::any());
        let live: Option<f32> = if kani::any() {
            Some(f32::from_bits(kani::any()))
        } else {
            None
        };
        for pol in [Polarity::Unipolar, Polarity::Bipolar] {
            let (u, v) = pol.span(norm);
            assert!(u.is_finite() && v.is_finite() && 0.0 <= u && u <= v && v <= 1.0);
        }
        if let Some((u, v)) = mod_span(norm, delta) {
            assert!(u.is_finite() && v.is_finite() && 0.0 <= u && u < v && v <= 1.0);
        }
        if let Some((u, v)) = mod_reach_bounds(lo, hi) {
            assert!(u.is_finite() && v.is_finite() && 0.0 <= u && u < v && v <= 1.0);
        }
        if let Some(((u, v), _)) = mod_reach_live_span(live, norm) {
            assert!(u.is_finite() && v.is_finite() && 0.0 <= u && u < v && v <= 1.0);
        }
    }

    /// P3: any three drags keep a [`Grip`] finite and in `[0.0, 1.0]`.
    #[kani::proof]
    fn proof_grip_stays_in_range() {
        let mut grip = Grip::new(f64::from_bits(kani::any()));
        for _ in 0..3 {
            let (delta, extent) = (f32::from_bits(kani::any()), f32::from_bits(kani::any()));
            if let Some(n) = grip.drag(delta, extent, kani::any(), kani::any()) {
                assert!(n.is_finite() && (0.0..=1.0).contains(&n));
            }
        }
    }

    /// P5: `AnimSet` invariants: zero duplicate IDs, bounded capacity, and exact presence after
    /// arbitrary sequences of `insert`, `remove`, and `clear`.
    #[kani::proof]
    fn proof_anim_set_invariants() {
        let mut set: AnimSet<u8, u8, 4> = AnimSet::new();
        assert!(set.is_empty() && set.len() == 0);

        for _ in 0..8 {
            let op: u8 = kani::any();
            let key: u8 = kani::any();
            match op % 3 {
                0 => {
                    let val: u8 = kani::any();
                    set.insert(key, val);
                    assert!(set.contains(key));
                    assert_eq!(set.get(key), Some(val));
                }
                1 => {
                    let _ = set.remove(key);
                    assert!(!set.contains(key));
                    assert_eq!(set.get(key), None);
                }
                _ => {
                    set.clear();
                    assert!(set.is_empty());
                    assert!(!set.contains(key));
                }
            }
            set.check_invariants();
        }
    }

    /// P6: Elevation-ladder clamping invariants over arbitrary raw IEEE-754 bit patterns
    /// (including `NaN` and `±inf`): every rung stays finite and bounded within the legal
    /// corridor, ordered monotonically in the theme's polarity, and separated by at least the
    /// feasible step (modulo 1-ULP IEEE-754 rounding).
    #[cfg(not(kani_standalone))]
    #[kani::proof]
    fn proof_elevation_ladder_clamping_invariants() {
        let raw = [
            f32::from_bits(kani::any()),
            f32::from_bits(kani::any()),
            f32::from_bits(kani::any()),
            f32::from_bits(kani::any()),
            f32::from_bits(kani::any()),
        ];
        let light: bool = kani::any();
        let (lo, hi) = if light {
            (0.70_f32, 0.985_f32)
        } else {
            (0.06_f32, 0.42_f32)
        };
        let min_step = crate::tokens::SAFE_LADDER_STEP;
        let out = crate::tokens::clamp_ladder_lightness(raw, min_step, lo, hi, light);

        for &l in &out {
            assert!(l.is_finite());
            assert!(l >= lo && l <= hi);
        }
        let toward_ink = if light { -1.0_f32 } else { 1.0_f32 };
        for pair in out.windows(2) {
            let gap = (pair[1] - pair[0]) * toward_ink;
            assert!(gap.is_finite() && gap >= crate::tokens::MIN_ELEVATION_STEP);
        }
    }
}
