//! Hands a window's controls to VoiceOver as `NSAccessibilityElement` objects.
//!
//! `accesskit_macos` registers Objective-C classes under fixed names, so two plugins in one host
//! would clash. This module registers one class per plugin image, like the window's own view.

use super::macos::{
    ensure_unique_class, screen_rect, view_of_access_element, with_view, with_view_access,
};
use crate::access::{AccessAction, AccessNode, supported_actions};
use morf_core::A11yRole;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
use objc2::{msg_send, sel};
use objc2_app_kit::NSView;
use objc2_foundation::{NSArray, NSNumber, NSPoint, NSRect, NSString};
use std::collections::HashMap;

/// What VoiceOver knows about one view.
#[derive(Default)]
pub(super) struct ViewAccess {
    pub(super) requested: bool,
    pub(super) nodes: Vec<AccessNode>,
    /// Kept by id, so VoiceOver's cursor stays on a control from frame to frame.
    pub(super) elements: HashMap<u64, Retained<AnyObject>>,
}

unsafe extern "C" {
    fn NSAccessibilityPostNotification(element: *const AnyObject, name: *const NSString);
}

const fn role_name(role: A11yRole) -> &'static str {
    match role {
        A11yRole::Button | A11yRole::Tab => "AXButton",
        A11yRole::Checkbox | A11yRole::Switch => "AXCheckBox",
        A11yRole::ComboBox => "AXPopUpButton",
        A11yRole::Image => "AXImage",
        A11yRole::Label | A11yRole::Status | A11yRole::ListItem => "AXStaticText",
        A11yRole::Link => "AXLink",
        A11yRole::Menu => "AXMenu",
        A11yRole::MenuItem | A11yRole::MenuItemCheckbox | A11yRole::Option => "AXMenuItem",
        A11yRole::Meter => "AXLevelIndicator",
        A11yRole::ProgressBar => "AXProgressIndicator",
        A11yRole::Radio => "AXRadioButton",
        A11yRole::Separator => "AXSplitter",
        A11yRole::Slider | A11yRole::SpinButton => "AXSlider",
        A11yRole::TextBox => "AXTextField",
        _ => "AXGroup",
    }
}

/// The controls VoiceOver steps through: all of them, except containers around other controls.
fn stops(nodes: &[AccessNode]) -> impl Iterator<Item = &AccessNode> {
    let mut is_parent = vec![false; nodes.len()];
    for p in nodes.iter().filter_map(|n| n.parent) {
        is_parent[p] = true;
    }
    nodes.iter().zip(is_parent).filter_map(|(n, is_parent)| {
        let container = matches!(role_name(n.role), "AXGroup" | "AXMenu");
        (!(is_parent && container)).then_some(n)
    })
}

/// The view behind an element and the control it stands for, looked up when VoiceOver asks.
fn with_node<T>(element: *const AnyObject, f: impl FnOnce(&NSView, &AccessNode) -> T) -> Option<T> {
    // SAFETY: AppKit calls these methods on a live element.
    let element = unsafe { element.as_ref() }?;
    let view = view_of_access_element(element)?;
    // SAFETY: `accessibilityIdentifier` returns a string or nil.
    let id: Option<Retained<NSString>> = unsafe { msg_send![element, accessibilityIdentifier] };
    let id: u64 = id?.to_string().parse().ok()?;
    let node = with_view_access(&view, |a| a.nodes.iter().find(|n| n.id == id).cloned())??;
    Some(f(&view, &node))
}

fn act(element: *const AnyObject, action: AccessAction) -> Bool {
    let done = with_node(element, |view, node| {
        if !supported_actions(node.role, node.focusable, node.disabled).contains(&action) {
            return false;
        }
        with_view(view, |q| action.push_events(node, &mut q.events));
        true
    });
    Bool::new(done.unwrap_or(false))
}

extern "C-unwind" fn frame_imp(element: *const AnyObject, _cmd: Sel) -> NSRect {
    with_node(element, |view, node| screen_rect(view, node.rect)).unwrap_or_default()
}
extern "C-unwind" fn press_imp(element: *const AnyObject, _cmd: Sel) -> Bool {
    act(element, AccessAction::Press)
}
extern "C-unwind" fn increment_imp(element: *const AnyObject, _cmd: Sel) -> Bool {
    act(element, AccessAction::Increment)
}
extern "C-unwind" fn decrement_imp(element: *const AnyObject, _cmd: Sel) -> Bool {
    act(element, AccessAction::Decrement)
}
extern "C-unwind" fn focused_imp(element: *const AnyObject, _cmd: Sel) -> Bool {
    Bool::new(with_node(element, |_, node| node.focused).unwrap_or(false))
}
extern "C-unwind" fn set_focused_imp(element: *const AnyObject, _cmd: Sel, on: Bool) {
    if on.as_bool() {
        act(element, AccessAction::Focus);
    }
}

fn element_class() -> Option<&'static AnyClass> {
    ensure_unique_class(
        "MorfAccessElement",
        AnyClass::get(c"NSAccessibilityElement")?,
        press_imp as *const () as usize,
        |builder| {
            // SAFETY: each signature matches the `NSAccessibility` method it overrides.
            unsafe {
                builder.add_method(
                    sel!(accessibilityFrame),
                    frame_imp as extern "C-unwind" fn(*const AnyObject, Sel) -> NSRect,
                );
                builder.add_method(
                    sel!(accessibilityPerformPress),
                    press_imp as extern "C-unwind" fn(*const AnyObject, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(accessibilityPerformIncrement),
                    increment_imp as extern "C-unwind" fn(*const AnyObject, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(accessibilityPerformDecrement),
                    decrement_imp as extern "C-unwind" fn(*const AnyObject, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(isAccessibilityFocused),
                    focused_imp as extern "C-unwind" fn(*const AnyObject, Sel) -> Bool,
                );
                builder.add_method(
                    sel!(setAccessibilityFocused:),
                    set_focused_imp as extern "C-unwind" fn(*const AnyObject, Sel, Bool),
                );
            }
        },
    )
}

fn new_element(view: &NSView, id: u64) -> Option<Retained<AnyObject>> {
    let class = element_class()?;
    // SAFETY: `new` returns an owned element. The setters take the object types they document, and
    // the parent is held weakly.
    unsafe {
        let element: Option<Retained<AnyObject>> = msg_send![class, new];
        let element = element?;
        let _: () = msg_send![&*element, setAccessibilityParent: view];
        let _: () =
            msg_send![&*element, setAccessibilityIdentifier: &*NSString::from_str(&id.to_string())];
        Some(element)
    }
}

fn describe(element: &AnyObject, node: &AccessNode) {
    let value: Option<Retained<AnyObject>> = match (node.toggled(), &node.value) {
        (Some(on), _) => Some(NSNumber::new_isize(isize::from(on)).into()),
        (None, Some(v)) => Some(NSString::from_str(v).into()),
        (None, None) => None,
    };
    // SAFETY: the setters take the object types they document.
    unsafe {
        let _: () =
            msg_send![element, setAccessibilityRole: &*NSString::from_str(role_name(node.role))];
        let _: () = msg_send![element, setAccessibilityLabel: &*NSString::from_str(&node.name)];
        let _: () = msg_send![element, setAccessibilityValue: value.as_deref()];
        let _: () = msg_send![element, setAccessibilityEnabled: Bool::new(!node.disabled)];
    }
}

/// Replaces the controls of `view` and tells VoiceOver what changed. No borrow of the view state is
/// held while AppKit is called, because AppKit asks the elements questions in return.
pub(super) fn set_nodes(view: &NSView, nodes: Vec<AccessNode>) {
    let Some(Some((old, mut elements))) = with_view_access(view, |a| {
        (a.nodes != nodes).then(|| {
            let old = std::mem::replace(&mut a.nodes, nodes.clone());
            (old, std::mem::take(&mut a.elements))
        })
    }) else {
        return;
    };
    let before: HashMap<u64, &AccessNode> = old.iter().map(|n| (n.id, n)).collect();
    let mut kept = HashMap::with_capacity(nodes.len());
    let mut news: Vec<(Retained<AnyObject>, &str)> = Vec::new();
    for node in stops(&nodes) {
        let had = before.get(&node.id).copied();
        let Some(element) = elements
            .remove(&node.id)
            .or_else(|| new_element(view, node.id))
        else {
            continue;
        };
        if had != Some(node) {
            describe(&element, node);
        }
        if node.focused && !had.is_some_and(|n| n.focused) {
            news.push((element.clone(), "AXFocusedUIElementChanged"));
        } else if node.focused && had.is_some_and(|n| n.value != node.value) {
            news.push((element.clone(), "AXValueChanged"));
        }
        kept.insert(node.id, element);
    }
    let layout_changed = !elements.is_empty() || kept.len() != before.len();
    with_view_access(view, |a| a.elements = kept);
    if layout_changed {
        post(view, "AXLayoutChanged");
    }
    for (element, name) in news {
        post(&element, name);
    }
}

fn post(element: &AnyObject, name: &str) {
    // SAFETY: both objects are live for the call.
    unsafe { NSAccessibilityPostNotification(element, &*NSString::from_str(name)) };
}

/// `accessibilityChildren` of the view. The first call makes the next frame build the controls.
pub(super) fn children(view: &NSView) -> Retained<NSArray<AnyObject>> {
    let list = with_view_access(view, |a| {
        a.requested = true;
        stops(&a.nodes)
            .filter_map(|n| a.elements.get(&n.id).cloned())
            .collect::<Vec<_>>()
    })
    .unwrap_or_default();
    NSArray::from_retained_slice(&list)
}

/// The control at a point on the screen, plus `true` if accessibility just transitioned to requested.
pub(super) fn hit(view: &NSView, at: NSPoint) -> (Option<Retained<AnyObject>>, bool) {
    let Some((nodes, newly_requested)) = with_view_access(view, |a| {
        let newly_requested = !std::mem::replace(&mut a.requested, true);
        let nodes = stops(&a.nodes)
            .filter_map(|n| Some((n.rect, a.elements.get(&n.id)?.clone())))
            .collect::<Vec<_>>();
        (nodes, newly_requested)
    }) else {
        return (None, false);
    };
    let found = nodes.into_iter().rev().find_map(|(rect, element)| {
        let r = screen_rect(view, rect);
        let inside = (r.origin.x..r.origin.x + r.size.width).contains(&at.x)
            && (r.origin.y..r.origin.y + r.size.height).contains(&at.y);
        inside.then_some(element)
    });
    (found, newly_requested)
}

/// The control that has the keyboard.
pub(super) fn focused(view: &NSView) -> Option<Retained<AnyObject>> {
    with_view_access(view, |a| {
        let node = a.nodes.iter().find(|n| n.focused)?;
        a.elements.get(&node.id).cloned()
    })?
}
