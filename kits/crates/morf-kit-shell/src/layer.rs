//! Thin `morf::Ui` host adapter over the pure fixed-capacity [`LayerStack`] state machine.

use morf::Ui;
use morf::prelude::Id;

pub use crate::layer_core::{
    AnchorId, FocusId, Layer, LayerEffect, LayerEvent, LayerId, LayerKind, LayerStack,
    MAX_INK_PER_LAYER, MAX_LAYERS, focus_restore_target,
};

/// Shared anchor reserved for the active shell modal slot (ensuring exclusive modal replacement).
pub(crate) const SHELL_MODAL_ANCHOR: AnchorId = 1;

/// Anchor reserved for a hoisted floating popup belonging to the active shell modal.
pub(crate) const SHELL_POPUP_ANCHOR: AnchorId = 2;

/// Layer ID assigned to a hoisted floating popup belonging to the active shell modal.
pub(crate) const SHELL_POPUP_LAYER_ID: LayerId = 100;

/// Persistent MORF `Ui` state wrapping [`LayerStack`] and a fixed-capacity `[Option<Id>; 8]`
/// focus table mapping `morf::Id` focus targets to opaque [`FocusId`] values with zero heap
/// allocations.
#[derive(Debug, Default)]
pub struct LayerHost {
    stack: LayerStack,
    focus_ids: [Option<Id>; MAX_LAYERS],
    suppress_scrim_click: bool,
}

impl LayerHost {
    /// Creates an empty [`LayerHost`].
    #[must_use]
    pub const fn new() -> Self {
        Self {
            stack: LayerStack::new(),
            focus_ids: [None; MAX_LAYERS],
            suppress_scrim_click: false,
        }
    }

    /// Underlying pure [`LayerStack`].
    #[must_use]
    pub const fn stack(&self) -> &LayerStack {
        &self.stack
    }

    /// Returns the ID of the topmost active modal, if any.
    #[must_use]
    pub const fn active_modal(&self) -> Option<LayerId> {
        self.stack.active_modal()
    }

    /// Number of currently stacked layers.
    #[must_use]
    pub const fn depth(&self) -> usize {
        self.stack.len()
    }

    /// Returns `true` when base editor input, capture, and wheel events are permitted.
    #[must_use]
    pub const fn allows_base_input(&self) -> bool {
        self.stack.allows_base_input()
    }

    /// Captures the currently focused `morf::Id` into the fixed-capacity focus table as a nonzero
    /// [`FocusId`] (`0` if unfocused or table full).
    pub fn capture_focus(&mut self, ui: &Ui) -> FocusId {
        let Some(key) = ui.focus_key() else {
            return 0;
        };
        let id = Id::of(key);
        if let Some(idx) = self.focus_ids.iter().position(|&slot| slot == Some(id)) {
            return (idx + 1) as FocusId;
        }
        if let Some(idx) = self.focus_ids.iter().position(Option::is_none) {
            self.focus_ids[idx] = Some(id);
            return (idx + 1) as FocusId;
        }
        0
    }

    /// Resolves a previously captured [`FocusId`] back to its `morf::Id`.
    #[must_use]
    pub fn resolve_focus(&self, focus: FocusId) -> Option<Id> {
        let idx = usize::try_from(focus.checked_sub(1)?).ok()?;
        *self.focus_ids.get(idx)?
    }

    /// Applies a [`LayerEvent`] to the underlying [`LayerStack`].
    pub fn apply(&mut self, event: LayerEvent) -> LayerEffect {
        self.stack.apply(event)
    }

    /// Restores keyboard focus in `ui` when `focus` resolves to a captured element ID.
    pub fn restore_focus(&self, ui: &mut Ui, focus: Option<FocusId>) {
        if let Some(id) = focus.and_then(|f| self.resolve_focus(f)) {
            ui.focus(id);
        }
    }

    pub(crate) fn had_popup(&self) -> bool {
        self.stack
            .top()
            .is_some_and(|l| l.kind == LayerKind::Popup && l.anchor == SHELL_POPUP_ANCHOR)
    }

    pub(crate) fn sync_popup(&mut self, ui: &Ui, open: bool) {
        let has_popup = self.had_popup();
        if open && !has_popup {
            let opener = self.capture_focus(ui);
            let _ = self.stack.apply(LayerEvent::Open {
                id: SHELL_POPUP_LAYER_ID,
                anchor: SHELL_POPUP_ANCHOR,
                kind: LayerKind::Popup,
                opener_focus: opener,
                dismissible: true,
            });
        } else if !open && has_popup {
            let _ = self.stack.apply(LayerEvent::CloseTop);
            self.gc_focus_ids();
        }
    }

    fn gc_focus_ids(&mut self) {
        for (idx, slot) in self.focus_ids.iter_mut().enumerate() {
            let fid = (idx + 1) as FocusId;
            if !self.stack.as_slice().iter().any(|l| l.opener_focus == fid) {
                *slot = None;
            }
        }
    }

    pub(crate) fn scrim_suppressed(&mut self, scrim_pressed: bool, scrim_active: bool) -> bool {
        if self.had_popup() && scrim_pressed {
            self.suppress_scrim_click = true;
        }
        let suppressed = self.suppress_scrim_click;
        if !scrim_active {
            self.suppress_scrim_click = false;
        }
        suppressed
    }

    pub(crate) fn clear_stack(&mut self) {
        while !self.stack.is_empty() {
            let _ = self.stack.apply(LayerEvent::CloseTop);
        }
        self.suppress_scrim_click = false;
    }

    pub(crate) fn close_all(&mut self, ui: &mut Ui) {
        let mut modal_restore = None;
        while let Some(top) = self.stack.top() {
            let is_modal = top.kind == LayerKind::Modal;
            let eff = self.stack.apply(LayerEvent::CloseTop);
            if is_modal {
                modal_restore = eff.restore_focus;
            }
        }
        self.restore_focus(ui, modal_restore);
        self.focus_ids = [None; MAX_LAYERS];
        self.suppress_scrim_click = false;
    }
}
