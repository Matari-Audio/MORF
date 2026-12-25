#![forbid(unsafe_code)]
//! Pure, allocation-free, fixed-capacity `[Layer; 8]` shell layer stack state machine.
//!
//! Zero external dependencies so AWS Kani can verify every invariant across unbounded IDs and
//! event sequences without `kani::assume`.

/// Maximum number of simultaneously active shell layers (modals and hoisted popups).
pub const MAX_LAYERS: usize = 8;

/// Maximum primary Ink actions allowed on any single layer.
pub const MAX_INK_PER_LAYER: u8 = 1;

/// Opaque layer identifier.
pub type LayerId = u64;

/// Opaque anchor identifier (at most one layer may exist per anchor).
pub type AnchorId = u64;

/// Opaque focus target identifier (`0` means no captured focus target).
pub type FocusId = u64;

/// Layer stacking category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayerKind {
    #[default]
    Popup,
    Modal,
}

/// One entry in [`LayerStack`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Layer {
    pub id: LayerId,
    pub anchor: AnchorId,
    pub kind: LayerKind,
    pub opener_focus: FocusId,
    pub dismissible: bool,
    pub ink_count: u8,
}

/// Events accepted by [`LayerStack::apply`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayerEvent {
    Open {
        id: LayerId,
        anchor: AnchorId,
        kind: LayerKind,
        opener_focus: FocusId,
        dismissible: bool,
    },
    Escape,
    OutsidePress {
        target: LayerId,
    },
    Pick {
        layer_id: LayerId,
    },
    CloseTop,
    RegisterInk {
        layer_id: LayerId,
    },
}

/// Observable result of applying a [`LayerEvent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LayerEffect {
    pub changed: bool,
    pub closed_id: Option<LayerId>,
    pub restore_focus: Option<FocusId>,
    pub ink_rejected: bool,
}

/// Returns the focus target to restore after popping `popped` above `below`.
#[must_use]
pub const fn focus_restore_target(popped: Layer, below: Option<Layer>) -> Option<FocusId> {
    if popped.opener_focus != 0 {
        Some(popped.opener_focus)
    } else if let Some(b) = below {
        Some(b.id)
    } else {
        None
    }
}

/// Fixed-capacity stack of up to [`MAX_LAYERS`] shell layers.
///
/// Invariants:
/// - `len <= MAX_LAYERS`.
/// - At most one layer exists per `anchor`.
/// - Every active layer maintains `ink_count <= MAX_INK_PER_LAYER`.
/// - `Escape`, `OutsidePress`, and `Pick` pop at most the single top layer (never cascading).
/// - Closing the top layer reports focus restoration to `opener_focus` (or the next layer below).
/// - When any modal is active, input/capture/wheel routing targets only the topmost modal subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerStack {
    slots: [Layer; MAX_LAYERS],
    len: usize,
}

impl Default for LayerStack {
    fn default() -> Self {
        Self::new()
    }
}

impl LayerStack {
    /// Creates an empty layer stack.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [Layer {
                id: 0,
                anchor: 0,
                kind: LayerKind::Popup,
                opener_focus: 0,
                dismissible: false,
                ink_count: 0,
            }; MAX_LAYERS],
            len: 0,
        }
    }

    /// Direct constructor for Kani inductive verification over arbitrary valid states.
    #[cfg(kani)]
    #[must_use]
    pub(crate) const fn from_raw_parts(slots: [Layer; MAX_LAYERS], len: usize) -> Self {
        Self { slots, len }
    }

    /// Number of active layers.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` when no layers are active.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the active slice of layers from bottom to top.
    #[must_use]
    pub fn as_slice(&self) -> &[Layer] {
        let end = if self.len <= MAX_LAYERS {
            self.len
        } else {
            MAX_LAYERS
        };
        &self.slots[..end]
    }

    /// Returns the topmost active layer, if any.
    #[must_use]
    pub const fn top(&self) -> Option<Layer> {
        if self.len == 0 || self.len > MAX_LAYERS {
            None
        } else {
            Some(self.slots[self.len - 1])
        }
    }

    /// Finds the stack index of a layer bound to `anchor`.
    #[must_use]
    pub const fn find_anchor(&self, anchor: AnchorId) -> Option<usize> {
        let mut i = 0;
        while i < MAX_LAYERS {
            if i < self.len && self.slots[i].anchor == anchor {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    /// Returns the ID of the topmost active modal, if any.
    #[must_use]
    pub const fn active_modal(&self) -> Option<LayerId> {
        let mut i = MAX_LAYERS;
        while i > 0 {
            i -= 1;
            if i < self.len && matches!(self.slots[i].kind, LayerKind::Modal) {
                return Some(self.slots[i].id);
            }
        }
        None
    }

    /// Returns `true` when no modal is active and base editor input/capture/wheel is permitted.
    #[must_use]
    pub const fn allows_base_input(&self) -> bool {
        self.active_modal().is_none()
    }

    /// Returns `true` iff `modal_id` is the topmost active modal (exclusively owning input,
    /// capture, and wheel routing while any modal is active).
    #[must_use]
    pub const fn allows_modal_subtree(&self, modal_id: LayerId) -> bool {
        matches!(self.active_modal(), Some(top) if top == modal_id)
    }

    /// Applies a single [`LayerEvent`] and returns its observable [`LayerEffect`].
    pub fn apply(&mut self, event: LayerEvent) -> LayerEffect {
        match event {
            LayerEvent::Open {
                id,
                anchor,
                kind,
                opener_focus,
                dismissible,
            } => {
                let incoming = Layer {
                    id,
                    anchor,
                    kind,
                    opener_focus,
                    dismissible,
                    ink_count: 0,
                };
                if let Some(idx) = self.find_anchor(anchor) {
                    self.slots[idx] = incoming;
                    LayerEffect {
                        changed: true,
                        ..LayerEffect::default()
                    }
                } else if self.len < MAX_LAYERS {
                    self.slots[self.len] = incoming;
                    self.len += 1;
                    LayerEffect {
                        changed: true,
                        ..LayerEffect::default()
                    }
                } else {
                    LayerEffect::default()
                }
            }
            LayerEvent::Escape => match self.top() {
                Some(top) if top.dismissible => self.pop_top(),
                _ => LayerEffect::default(),
            },
            LayerEvent::OutsidePress { target } => match self.top() {
                Some(top) if top.dismissible && target != top.id && target != top.anchor => {
                    self.pop_top()
                }
                _ => LayerEffect::default(),
            },
            LayerEvent::Pick { layer_id } => match self.top() {
                Some(top) if top.kind == LayerKind::Popup && top.id == layer_id => self.pop_top(),
                _ => LayerEffect::default(),
            },
            LayerEvent::CloseTop => self.pop_top(),
            LayerEvent::RegisterInk { layer_id } => {
                let mut i = MAX_LAYERS;
                while i > 0 {
                    i -= 1;
                    if i < self.len && self.slots[i].id == layer_id {
                        if self.slots[i].ink_count < MAX_INK_PER_LAYER {
                            self.slots[i].ink_count += 1;
                            return LayerEffect {
                                changed: true,
                                ..LayerEffect::default()
                            };
                        }
                        return LayerEffect {
                            ink_rejected: true,
                            ..LayerEffect::default()
                        };
                    }
                }
                LayerEffect::default()
            }
        }
    }

    fn pop_top(&mut self) -> LayerEffect {
        if self.len == 0 || self.len > MAX_LAYERS {
            return LayerEffect::default();
        }
        self.len -= 1;
        let popped = self.slots[self.len];
        self.slots[self.len] = Layer::default();
        let restore_focus = focus_restore_target(popped, self.top());
        LayerEffect {
            changed: true,
            closed_id: Some(popped.id),
            restore_focus,
            ink_rejected: false,
        }
    }
}
