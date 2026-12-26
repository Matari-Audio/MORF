//! Hands a window's controls to Windows screen readers through UI Automation.

use crate::access::{AccessAction, AccessNode, supported_actions};
use crate::native_window::NativeInputQueue;
use accesskit::{
    Action, ActionHandler, ActionRequest, ActivationHandler, Node, NodeId, Rect, Role, Toggled,
    TreeId, TreeInfo, TreeUpdate,
};
use accesskit_windows::{Adapter, HWND, LPARAM, LRESULT, WPARAM};
use morf_core::A11yRole;
use std::sync::{Arc, Mutex, PoisonError};

const ROOT: NodeId = NodeId(0);

type Requests = Arc<Mutex<Vec<(u64, AccessAction)>>>;

/// Answers screen readers for one window. Costs nothing until the first question.
#[derive(Default)]
pub(super) struct WindowAccess {
    adapter: Option<Adapter>,
    nodes: Vec<AccessNode>,
    requests: Requests,
}

struct Handler {
    requests: Requests,
    wake: Arc<super::win32::Win32Wake>,
}

impl ActionHandler for Handler {
    fn do_action(&mut self, request: ActionRequest) {
        let action = match request.action {
            Action::Click => AccessAction::Press,
            Action::Focus => AccessAction::Focus,
            Action::Increment => AccessAction::Increment,
            Action::Decrement => AccessAction::Decrement,
            _ => return,
        };
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((request.target_node.0, action));
        self.wake.wake();
    }
}

/// The next frame builds the controls. AccessKit answers with a placeholder until then.
struct NotYet;
impl ActivationHandler for NotYet {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        None
    }
}

impl WindowAccess {
    /// Answers `WM_GETOBJECT`. The caller turns the result into an `LRESULT` after its borrow of the
    /// window state has ended, because that call can send the window more messages.
    pub(super) fn get_object(
        &mut self,
        hwnd: *mut std::ffi::c_void,
        focused: bool,
        (wparam, lparam): (usize, isize),
        wake: &Arc<super::win32::Win32Wake>,
    ) -> Option<impl Into<LRESULT> + use<>> {
        let requests = &self.requests;
        let adapter = self.adapter.get_or_insert_with(|| {
            let handler = Handler {
                requests: Arc::clone(requests),
                wake: Arc::clone(wake),
            };
            Adapter::new(HWND(hwnd), focused, handler)
        });
        wake.wake();
        adapter.handle_wm_getobject(WPARAM(wparam), LPARAM(lparam), &mut NotYet)
    }

    pub(super) const fn requested(&self) -> bool {
        self.adapter.is_some()
    }

    /// Stores the new controls. The returned events must be raised after the caller's borrow of the
    /// window state has ended.
    pub(super) fn update(
        &mut self,
        nodes: Vec<AccessNode>,
        focused: bool,
    ) -> [Option<accesskit_windows::QueuedEvents>; 2] {
        let changed = nodes != self.nodes;
        self.nodes = nodes;
        let Some(adapter) = &mut self.adapter else {
            return [None, None];
        };
        let nodes = &self.nodes;
        [
            changed
                .then(|| adapter.update_if_active(|| tree(nodes)))
                .flatten(),
            adapter.update_window_focus_state(focused),
        ]
    }

    /// Turns what screen readers asked for into input.
    pub(super) fn drain_into(&self, out: &mut NativeInputQueue) {
        let asked =
            std::mem::take(&mut *self.requests.lock().unwrap_or_else(PoisonError::into_inner));
        for (id, action) in asked {
            if let Some(node) = self.nodes.iter().find(|n| n.id == id) {
                action.push_events(node, out);
            }
        }
    }
}

const fn role(role: A11yRole) -> Role {
    match role {
        A11yRole::Button => Role::Button,
        A11yRole::Checkbox => Role::CheckBox,
        A11yRole::ComboBox => Role::ComboBox,
        A11yRole::Dialog => Role::Dialog,
        A11yRole::Image => Role::Image,
        A11yRole::Label => Role::Label,
        A11yRole::Link => Role::Link,
        A11yRole::List => Role::List,
        A11yRole::ListBox => Role::ListBox,
        A11yRole::ListItem => Role::ListItem,
        A11yRole::Menu => Role::Menu,
        A11yRole::MenuItem => Role::MenuItem,
        A11yRole::MenuItemCheckbox => Role::MenuItemCheckBox,
        A11yRole::Meter => Role::Meter,
        A11yRole::Option => Role::ListBoxOption,
        A11yRole::ProgressBar => Role::ProgressIndicator,
        A11yRole::Radio => Role::RadioButton,
        A11yRole::Region => Role::Region,
        A11yRole::Separator => Role::Splitter,
        A11yRole::Slider => Role::Slider,
        A11yRole::SpinButton => Role::SpinButton,
        A11yRole::Status => Role::Status,
        A11yRole::Switch => Role::Switch,
        A11yRole::Tab => Role::Tab,
        A11yRole::TextBox => Role::TextInput,
        _ => Role::Group,
    }
}

fn tree(nodes: &[AccessNode]) -> TreeUpdate {
    let mut children: Vec<Vec<NodeId>> = vec![Vec::new(); nodes.len()];
    let mut top = Vec::new();
    for node in nodes {
        match node.parent {
            Some(p) => children[p].push(NodeId(node.id)),
            None => top.push(NodeId(node.id)),
        }
    }
    let mut root = Node::new(Role::Window);
    root.set_children(top);
    let mut out = Vec::with_capacity(nodes.len() + 1);
    out.push((ROOT, root));
    for (node, children) in nodes.iter().zip(children) {
        let mut n = Node::new(role(node.role));
        n.set_label(node.name.as_str());
        let [x, y, w, h] = node.rect.map(f64::from);
        n.set_bounds(Rect::new(x, y, x + w, y + h));
        n.set_children(children);
        match (node.toggled(), &node.value) {
            (Some(on), _) => n.set_toggled(if on { Toggled::True } else { Toggled::False }),
            (None, Some(value)) => n.set_value(value.as_str()),
            (None, None) => {}
        }
        if node.disabled {
            n.set_disabled();
        } else {
            for &action in supported_actions(node.role, node.focusable, node.disabled) {
                n.add_action(match action {
                    AccessAction::Press => Action::Click,
                    AccessAction::Focus => Action::Focus,
                    AccessAction::Increment => Action::Increment,
                    AccessAction::Decrement => Action::Decrement,
                });
            }
        }
        out.push((NodeId(node.id), n));
    }
    TreeUpdate {
        nodes: out,
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus: nodes
            .iter()
            .find(|n| n.focused)
            .map_or(ROOT, |n| NodeId(n.id)),
    }
}
