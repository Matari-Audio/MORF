//! The controls of a window as a screen reader sees them.
//!
//! The editor hands over a flat list after each frame, once [`crate::NativeWindow::access_requested`]
//! says that something reads it. What a screen reader does comes back as ordinary input events, so
//! a control needs no code for it.

#![cfg_attr(
    not(any(target_os = "windows", target_os = "macos")),
    allow(dead_code, reason = "only the Windows and macOS windows read the list")
)]

use crate::native_window::{NativeButton, NativeEvent, NativeInputQueue, NativeKey, NativeMods};
use morf_core::A11yRole;

/// One named control.
#[derive(Debug, Clone, PartialEq)]
pub struct AccessNode {
    /// Stable for as long as the control exists. Never 0.
    pub id: u64,
    /// Index of the enclosing control, always lower than this one's.
    pub parent: Option<usize>,
    /// `[x, y, w, h]` in physical pixels from the window's top-left corner.
    pub rect: [f32; 4],
    pub name: String,
    pub role: A11yRole,
    pub value: Option<String>,
    pub focusable: bool,
    pub focused: bool,
    pub disabled: bool,
}

/// Ordered forest of controls. Parent indices point strictly backwards.
#[derive(Debug, Default)]
pub struct AccessTree(Vec<AccessNode>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessError {
    InvalidId(usize),
    Parent(usize),
    Bounds(usize),
    MultipleFocus,
}

impl AccessTree {
    pub fn new(nodes: Vec<AccessNode>) -> Result<Self, AccessError> {
        let mut ids = std::collections::HashSet::with_capacity(nodes.len());
        let mut focused = false;
        for (i, node) in nodes.iter().enumerate() {
            if node.id == 0 || !ids.insert(node.id) {
                return Err(AccessError::InvalidId(i));
            }
            if node.parent.is_some_and(|parent| parent >= i) {
                return Err(AccessError::Parent(i));
            }
            let [x, y, w, h] = node.rect;
            if w < 0. || h < 0. || ![x, y, w, h, x + w, y + h].into_iter().all(f32::is_finite) {
                return Err(AccessError::Bounds(i));
            }
            if node.focused && std::mem::replace(&mut focused, true) {
                return Err(AccessError::MultipleFocus);
            }
        }
        Ok(Self(nodes))
    }
    pub fn nodes(&self) -> &[AccessNode] {
        &self.0
    }
    pub fn into_nodes(self) -> Vec<AccessNode> {
        self.0
    }
    /// Translate only actions supported by a live, enabled control.
    pub fn dispatch(&self, id: u64, action: AccessAction, queue: &mut NativeInputQueue) -> bool {
        let Some(node) = self.0.iter().find(|n| n.id == id) else {
            return false;
        };
        if !supported_actions(node.role, node.focusable, node.disabled).contains(&action) {
            return false;
        }
        action.push_events(node, queue);
        true
    }
}

/// AT-SPI adapters publish snapshots and wake the window for queued actions.
/// Neither method may block on D-Bus.
pub trait AtSpiTransport {
    fn publish(&mut self, tree: &AccessTree);
    fn next_action(&mut self) -> Option<(u64, AccessAction)>;
}

impl AccessNode {
    /// On or off, for controls that have two states.
    pub(crate) fn toggled(&self) -> Option<bool> {
        matches!(
            self.role,
            A11yRole::Button
                | A11yRole::Checkbox
                | A11yRole::MenuItemCheckbox
                | A11yRole::Radio
                | A11yRole::Switch
        )
        .then_some(self.value.as_deref())
        .flatten()
        .and_then(|v| match v {
            "on" | "selected" => Some(true),
            "off" | "unselected" => Some(false),
            _ => None,
        })
    }
}

/// What a screen reader asked a control to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessAction {
    Press,
    Focus,
    Increment,
    Decrement,
}

/// Actions a screen reader should advertise for `role` given `focusable` and `disabled` state.
///
/// Range roles (`Slider`, `SpinButton`) expose `Increment` and `Decrement` alongside `Press`
/// (and `Focus` when focusable); disabled controls advertise no actions.
#[must_use]
pub(crate) const fn supported_actions(
    role: A11yRole,
    focusable: bool,
    disabled: bool,
) -> &'static [AccessAction] {
    if disabled {
        return &[];
    }
    let range = matches!(role, A11yRole::Slider | A11yRole::SpinButton);
    match (range, focusable) {
        (true, true) => &[
            AccessAction::Press,
            AccessAction::Focus,
            AccessAction::Increment,
            AccessAction::Decrement,
        ],
        (true, false) => &[
            AccessAction::Press,
            AccessAction::Increment,
            AccessAction::Decrement,
        ],
        (false, true) => &[AccessAction::Press, AccessAction::Focus],
        (false, false) => &[AccessAction::Press],
    }
}

impl AccessAction {
    /// The input a person would give for the same result.
    pub(crate) fn push_events(self, node: &AccessNode, out: &mut NativeInputQueue) {
        if node.disabled {
            return;
        }
        let mods = NativeMods::default();
        match self {
            Self::Press => {
                let [x, y, w, h] = node.rect;
                let (x, y) = (x + w * 0.5, y + h * 0.5);
                out.push(NativeEvent::PointerMove(x, y, mods));
                out.push(NativeEvent::PointerDown(NativeButton::Primary, x, y, mods));
                out.push(NativeEvent::PointerUp(NativeButton::Primary, x, y, mods));
                out.push(NativeEvent::PointerLeave);
            }
            Self::Focus => out.push(NativeEvent::FocusControl(node.id)),
            Self::Increment | Self::Decrement => {
                let key = if self == Self::Increment {
                    NativeKey::Up
                } else {
                    NativeKey::Down
                };
                out.push(NativeEvent::FocusControl(node.id));
                out.push(NativeEvent::KeyDown {
                    key,
                    code: None,
                    text: String::new(),
                    mods,
                    repeat: false,
                });
                out.push(NativeEvent::KeyUp {
                    key,
                    code: None,
                    mods,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_press_lands_inside_the_control_and_a_disabled_one_gets_nothing() {
        let mut node = AccessNode {
            id: 7,
            parent: None,
            rect: [10.0, 20.0, 30.0, 40.0],
            name: "Bypass".into(),
            role: A11yRole::Switch,
            value: Some("off".into()),
            focusable: true,
            focused: false,
            disabled: false,
        };
        assert_eq!(node.toggled(), Some(false));
        assert!(matches!(
            AccessTree::new(vec![node.clone(), node.clone()]),
            Err(AccessError::InvalidId(1))
        ));
        let mut child = node.clone();
        child.id = 8;
        child.parent = Some(0);
        assert!(matches!(
            AccessTree::new(vec![child.clone()]),
            Err(AccessError::Parent(0))
        ));
        let tree = AccessTree::new(vec![node.clone(), child.clone()]).expect("valid tree");
        child.rect[0] = f32::NAN;
        assert!(matches!(
            AccessTree::new(vec![node.clone(), child]),
            Err(AccessError::Bounds(1))
        ));
        let (mut queue, mut events) = (NativeInputQueue::new(), Vec::new());
        assert!(!tree.dispatch(9, AccessAction::Press, &mut queue));
        assert!(!tree.dispatch(7, AccessAction::Increment, &mut queue));
        assert!(tree.dispatch(7, AccessAction::Press, &mut queue));
        queue.drain_into(&mut events);
        let inside = |x: f32, y: f32| {
            let [l, t, w, h] = node.rect;
            (l..l + w).contains(&x) && (t..t + h).contains(&y)
        };
        assert!(matches!(
            events[1],
            NativeEvent::PointerDown(NativeButton::Primary, x, y, _) if inside(x, y)
        ));
        assert!(matches!(
            events[2],
            NativeEvent::PointerUp(NativeButton::Primary, x, y, _) if inside(x, y)
        ));

        node.disabled = true;
        events.clear();
        AccessAction::Press.push_events(&node, &mut queue);
        queue.drain_into(&mut events);
        assert!(events.is_empty());
    }

    #[test]
    fn supported_actions_advertises_increment_and_decrement_for_range_roles() {
        assert_eq!(
            supported_actions(A11yRole::Slider, true, false),
            &[
                AccessAction::Press,
                AccessAction::Focus,
                AccessAction::Increment,
                AccessAction::Decrement,
            ]
        );
        assert_eq!(
            supported_actions(A11yRole::SpinButton, false, false),
            &[
                AccessAction::Press,
                AccessAction::Increment,
                AccessAction::Decrement,
            ]
        );
        assert_eq!(
            supported_actions(A11yRole::Button, true, false),
            &[AccessAction::Press, AccessAction::Focus]
        );
        assert_eq!(
            supported_actions(A11yRole::Button, false, false),
            &[AccessAction::Press]
        );
        assert!(supported_actions(A11yRole::Slider, true, true).is_empty());
        assert!(supported_actions(A11yRole::Button, true, true).is_empty());
    }
}
