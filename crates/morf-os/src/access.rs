//! The controls of a window as a screen reader sees them.
//!
//! The editor hands over a flat list after each frame, once [`crate::NativeWindow::access_requested`]
//! says that something reads it. What a screen reader does comes back as ordinary input events, so
//! a control needs no code for it.

#![cfg_attr(
    not(any(target_os = "windows", target_os = "macos")),
    allow(dead_code, reason = "only the Windows and macOS windows read the list")
)]

use crate::native_window::{NativeEvent, NativeInputQueue, NativeKey, NativeMods};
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
pub(crate) enum AccessAction {
    Press,
    Focus,
    Increment,
    Decrement,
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
                out.push(NativeEvent::PointerDown(1, x, y, mods));
                out.push(NativeEvent::PointerUp(1, x, y, mods));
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
        let (mut queue, mut events) = (NativeInputQueue::new(), Vec::new());
        AccessAction::Press.push_events(&node, &mut queue);
        queue.drain_into(&mut events);
        let inside = |x: f32, y: f32| {
            let [l, t, w, h] = node.rect;
            (l..l + w).contains(&x) && (t..t + h).contains(&y)
        };
        assert!(matches!(events[1], NativeEvent::PointerDown(1, x, y, _) if inside(x, y)));
        assert!(matches!(events[2], NativeEvent::PointerUp(1, x, y, _) if inside(x, y)));

        node.disabled = true;
        events.clear();
        AccessAction::Press.push_events(&node, &mut queue);
        queue.drain_into(&mut events);
        assert!(events.is_empty());
    }
}
