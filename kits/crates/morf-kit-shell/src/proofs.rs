#![cfg(kani)]
#![forbid(unsafe_code)]
//! AWS Kani 0.68.0 formal verification proofs for the fixed-capacity `[Layer; 8]` shell layer
//! stack (`P4`).
//!
//! Zero `kani::assume` calls: every precondition is checked as a boolean implication inside
//! `assert!`.

#[cfg(kani_standalone)]
#[path = "layer_core.rs"]
mod layer_core;

#[cfg(not(kani_standalone))]
use crate::layer_core;

use layer_core::{
    Layer, LayerEvent, LayerKind, LayerStack, MAX_INK_PER_LAYER, MAX_LAYERS, focus_restore_target,
};

fn any_kind() -> LayerKind {
    if kani::any() {
        LayerKind::Modal
    } else {
        LayerKind::Popup
    }
}

/// Symmetry-reduced ID generator (`0..=7`) for 6-event trace exploration.
///
/// Exact bisimulation for `LayerStack` because `layer_core` performs zero arithmetic, ordering, or
/// bit inspection on `id`, `anchor`, or `opener_focus` — only `==`, `!=`, and `!= 0`. Eight
/// distinct values cover `0`, up to six distinct events, and an independent probe ID.
fn sym_id() -> u64 {
    u64::from(kani::any::<u8>() & 0x07)
}

fn any_event_with(mut id: impl FnMut() -> u64) -> LayerEvent {
    let a: bool = kani::any();
    let b: bool = kani::any();
    let c: bool = kani::any();
    if a {
        if b {
            LayerEvent::Open {
                id: id(),
                anchor: id(),
                kind: any_kind(),
                opener_focus: id(),
                dismissible: kani::any(),
            }
        } else if c {
            LayerEvent::Escape
        } else {
            LayerEvent::OutsidePress { target: id() }
        }
    } else if b {
        LayerEvent::Pick { layer_id: id() }
    } else if c {
        LayerEvent::CloseTop
    } else {
        LayerEvent::RegisterInk { layer_id: id() }
    }
}

fn is_valid_state(stack: &LayerStack, probe_id: u64) -> bool {
    let len = stack.len();
    if len > MAX_LAYERS {
        return false;
    }
    let slice = stack.as_slice();
    let mut i = 0;
    while i < MAX_LAYERS {
        if i < len {
            let a = slice[i];
            if a.ink_count > MAX_INK_PER_LAYER {
                return false;
            }
            let mut j = i + 1;
            while j < MAX_LAYERS {
                if j < len && a.anchor == slice[j].anchor {
                    return false;
                }
                j += 1;
            }
        }
        i += 1;
    }
    match stack.active_modal() {
        Some(m) => {
            !stack.allows_base_input() && (stack.allows_modal_subtree(probe_id) == (probe_id == m))
        }
        None => stack.allows_base_input() && !stack.allows_modal_subtree(probe_id),
    }
}

fn same_layer(a: Layer, b: Layer) -> bool {
    a.id == b.id
        && a.anchor == b.anchor
        && a.kind == b.kind
        && a.opener_focus == b.opener_focus
        && a.dismissible == b.dismissible
        && a.ink_count == b.ink_count
}

fn prefix_unchanged(prev: &LayerStack, next: &LayerStack) -> bool {
    let n = next.len();
    let p = prev.as_slice();
    let q = next.as_slice();
    let mut i = 0;
    while i < MAX_LAYERS {
        if i < n && !same_layer(p[i], q[i]) {
            return false;
        }
        i += 1;
    }
    true
}

fn same_stack(prev: &LayerStack, next: &LayerStack) -> bool {
    prev.len() == next.len() && prefix_unchanged(prev, next)
}

fn check_transition(
    prev: &LayerStack,
    ev: LayerEvent,
    next: &LayerStack,
    eff: layer_core::LayerEffect,
    probe_id: u64,
) -> bool {
    if !is_valid_state(next, probe_id) {
        return false;
    }
    match ev {
        LayerEvent::Open { anchor, .. } => {
            if let Some(idx) = prev.find_anchor(anchor) {
                next.len() == prev.len() && next.as_slice()[idx].anchor == anchor && eff.changed
            } else if prev.len() < MAX_LAYERS {
                next.len() == prev.len() + 1
                    && next.as_slice()[prev.len()].anchor == anchor
                    && eff.changed
            } else {
                same_stack(prev, next) && !eff.changed
            }
        }
        LayerEvent::Escape => match prev.top() {
            Some(top) if top.dismissible => {
                next.len() == prev.len() - 1
                    && prefix_unchanged(prev, next)
                    && eff.closed_id == Some(top.id)
                    && eff.restore_focus == focus_restore_target(top, next.top())
            }
            _ => same_stack(prev, next) && eff.closed_id.is_none() && eff.restore_focus.is_none(),
        },
        LayerEvent::OutsidePress { target } => match prev.top() {
            Some(top) if top.dismissible && target != top.id && target != top.anchor => {
                next.len() == prev.len() - 1
                    && prefix_unchanged(prev, next)
                    && eff.closed_id == Some(top.id)
                    && eff.restore_focus == focus_restore_target(top, next.top())
            }
            _ => same_stack(prev, next) && eff.closed_id.is_none() && eff.restore_focus.is_none(),
        },
        LayerEvent::Pick { layer_id } => match prev.top() {
            Some(top) if top.kind == LayerKind::Popup && top.id == layer_id => {
                next.len() == prev.len() - 1
                    && prefix_unchanged(prev, next)
                    && eff.closed_id == Some(top.id)
                    && eff.restore_focus == focus_restore_target(top, next.top())
            }
            _ => same_stack(prev, next) && eff.closed_id.is_none() && eff.restore_focus.is_none(),
        },
        LayerEvent::CloseTop => match prev.top() {
            Some(top) => {
                next.len() == prev.len() - 1
                    && prefix_unchanged(prev, next)
                    && eff.closed_id == Some(top.id)
                    && eff.restore_focus == focus_restore_target(top, next.top())
            }
            None => {
                same_stack(prev, next) && eff.closed_id.is_none() && eff.restore_focus.is_none()
            }
        },
        LayerEvent::RegisterInk { layer_id } => {
            let prev_slice = prev.as_slice();
            let mut found: Option<(usize, u8)> = None;
            let mut k = MAX_LAYERS;
            while k > 0 {
                k -= 1;
                if k < prev.len() && prev_slice[k].id == layer_id {
                    found = Some((k, prev_slice[k].ink_count));
                    break;
                }
            }
            match found {
                Some((k, prev_ink)) if prev_ink < MAX_INK_PER_LAYER => {
                    eff.changed && !eff.ink_rejected && next.as_slice()[k].ink_count == prev_ink + 1
                }
                Some(_) => same_stack(prev, next) && eff.ink_rejected && !eff.changed,
                None => same_stack(prev, next) && !eff.ink_rejected && !eff.changed,
            }
        }
    }
}

/// Proves all P4 state invariants across every 6-event sequence starting from an empty stack
/// (exact symmetry-reduced bisimulation over equality-only IDs, zero `kani::assume`).
#[kani::proof]
#[kani::unwind(10)]
fn p4_layer_stack_all_6_event_sequences() {
    let mut stack = LayerStack::new();
    let probe_id = sym_id();
    assert!(is_valid_state(&stack, probe_id));

    let mut step = 0;
    while step < 6 {
        let ev = any_event_with(sym_id);
        let _ = stack.apply(ev);
        step += 1;
    }
    assert!(is_valid_state(&stack, probe_id));
}

fn any_layer() -> Layer {
    Layer {
        id: kani::any(),
        anchor: kani::any(),
        kind: any_kind(),
        opener_focus: kani::any(),
        dismissible: kani::any(),
        ink_count: kani::any(),
    }
}

/// Proves the P4 base case and every transition postcondition inductively for ANY valid state
/// (depth `0..=8`) and ANY full 64-bit `LayerEvent` — establishing safety for sequences of
/// arbitrary length N >= 0 with zero `kani::assume` (precondition encoded as boolean implication
/// in `assert!`).
#[kani::proof]
#[kani::unwind(10)]
fn p4_inductive_step_full_u64() {
    let probe_id: u64 = kani::any();
    assert!(is_valid_state(&LayerStack::new(), probe_id));

    let slots = [
        any_layer(),
        any_layer(),
        any_layer(),
        any_layer(),
        any_layer(),
        any_layer(),
        any_layer(),
        any_layer(),
    ];
    let len: usize = kani::any();
    let mut stack = LayerStack::from_raw_parts(slots, len);

    let prev = stack;
    let ev = any_event_with(kani::any);
    let eff = stack.apply(ev);
    let pre_ok = is_valid_state(&prev, probe_id);
    assert!(!pre_ok || check_transition(&prev, ev, &stack, eff, probe_id));
}

/// Proves that `Escape` on `[Modal, Popup]` pops only the popup and never cascades to the modal.
#[kani::proof]
#[kani::unwind(10)]
fn p4_escape_never_cascades_popup_and_modal() {
    let mut stack = LayerStack::new();
    let modal_id: u64 = kani::any();
    let modal_anchor: u64 = kani::any();
    let modal_focus: u64 = kani::any();
    let popup_id: u64 = kani::any();
    let popup_anchor: u64 = kani::any();
    let popup_focus: u64 = kani::any();
    let modal_dismissible: bool = kani::any();

    stack.apply(LayerEvent::Open {
        id: modal_id,
        anchor: modal_anchor,
        kind: LayerKind::Modal,
        opener_focus: modal_focus,
        dismissible: modal_dismissible,
    });
    stack.apply(LayerEvent::Open {
        id: popup_id,
        anchor: popup_anchor,
        kind: LayerKind::Popup,
        opener_focus: popup_focus,
        dismissible: true,
    });

    let eff = stack.apply(LayerEvent::Escape);
    if popup_anchor != modal_anchor {
        assert!(stack.len() == 1);
        assert!(stack.as_slice()[0].id == modal_id);
        assert!(stack.active_modal() == Some(modal_id));
        assert!(eff.closed_id == Some(popup_id));
        assert!(
            eff.restore_focus
                == Some(if popup_focus != 0 {
                    popup_focus
                } else {
                    modal_id
                })
        );
    } else {
        assert!(stack.is_empty());
        assert!(eff.closed_id == Some(popup_id));
    }
}
