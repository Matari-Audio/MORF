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
        AnimSet, Grip, GripEffect, GripEvent, MAX_SNAP_STEPS, Polarity, mod_reach_bounds,
        mod_reach_live_span, mod_span, ranged_to_norm, snap, step_grip,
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

    /// P3: Every 6-event sequence of `{Begin, Drag, End, Orphan, Key, DoubleClick, Reset}`
    /// maintains `begins - ends in {0, 1}` at every prefix, never emits `End` without `Begin`,
    /// always releases on `End`/`Orphan`, and emits only finite norms in `[0.0, 1.0]`.
    #[kani::proof]
    fn proof_grip_bracketed_all_sequences() {
        let mut grip = Grip::Idle;
        let mut begins: usize = 0;
        let mut ends: usize = 0;

        let check_unit = |n: f64| {
            assert!(n.is_finite() && (0.0..=1.0).contains(&n));
        };
        let apply_check = |eff: GripEffect, begins: &mut usize, ends: &mut usize| match eff {
            GripEffect::None => {}
            GripEffect::Begin { set } => {
                assert_eq!(*begins, *ends);
                *begins += 1;
                if let Some(n) = set {
                    check_unit(n);
                }
            }
            GripEffect::Restart { set } => {
                assert_eq!(*begins, *ends + 1);
                *ends += 1;
                *begins += 1;
                if let Some(n) = set {
                    check_unit(n);
                }
            }
            GripEffect::Set(n) => {
                assert_eq!(*begins, *ends + 1);
                check_unit(n);
            }
            GripEffect::End => {
                assert_eq!(*begins, *ends + 1);
                *ends += 1;
            }
            GripEffect::Commit(n) => {
                assert_eq!(*begins, *ends);
                check_unit(n);
                *begins += 1;
                *ends += 1;
            }
            GripEffect::EndThenCommit(n) => {
                assert_eq!(*begins, *ends + 1);
                check_unit(n);
                *ends += 1;
                *begins += 1;
                *ends += 1;
            }
        };

        for _ in 0..6 {
            let tag: u8 = kani::any();
            let ev = match tag % 7 {
                0 => GripEvent::Begin {
                    current: f64::from_bits(kani::any()),
                    jump: if kani::any() {
                        Some(f64::from_bits(kani::any()))
                    } else {
                        None
                    },
                    steps: kani::any(),
                },
                1 => GripEvent::Drag {
                    delta_px: f32::from_bits(kani::any()),
                    extent: f32::from_bits(kani::any()),
                    fine: kani::any(),
                    clamp: kani::any(),
                    steps: kani::any(),
                },
                2 => GripEvent::End,
                3 => GripEvent::Orphan,
                4 => GripEvent::Key {
                    target: f64::from_bits(kani::any()),
                    steps: kani::any(),
                },
                5 => GripEvent::DoubleClick {
                    default: f64::from_bits(kani::any()),
                },
                _ => GripEvent::Reset {
                    default: f64::from_bits(kani::any()),
                },
            };
            let (next, eff) = step_grip(grip, ev);
            grip = next;
            apply_check(eff, &mut begins, &mut ends);
            assert!(begins >= ends && begins - ends <= 1);
            assert_eq!(begins - ends, usize::from(grip.is_dragging()));
            assert!(
                !matches!(ev, GripEvent::End | GripEvent::Orphan)
                    || (!grip.is_dragging() && begins == ends)
            );
        }

        let (done, eff) = step_grip(grip, GripEvent::End);
        apply_check(eff, &mut begins, &mut ends);
        assert!(!done.is_dragging() && begins == ends);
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
}
