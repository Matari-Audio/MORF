#![forbid(unsafe_code)]
//! Zero-dependency incremental accessibility tree for MORF audio-plugin UIs.
//! Emits minimal deltas so screen readers never thrash at 60 Hz when idle.

pub mod publisher;

use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct A11yId(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum A11yRole {
    Window, Panel, Button, Toggle, Slider, Knob, TextInput, Label,
    List, ListItem, Menu, MenuItem, Dialog, Tab, TabList, Meter, Group,
}

#[derive(Debug, Clone, PartialEq)]
pub struct A11yNode {
    pub id: A11yId,
    pub role: A11yRole,
    pub name: String,
    pub description: String,
    pub bounds: [f32; 4],
    pub value_num: Option<f64>,
    pub value_min: Option<f64>,
    pub value_max: Option<f64>,
    pub value_text: Option<String>,
    pub checked: Option<bool>,
    pub disabled: bool,
    pub focused: bool,
    pub children: Vec<A11yId>,
}

impl A11yNode {
    pub fn new(id: A11yId, role: A11yRole, name: impl Into<String>) -> Self {
        Self {
            id, role, name: name.into(), description: String::new(), bounds: [0.0; 4],
            value_num: None, value_min: None, value_max: None, value_text: None,
            checked: None, disabled: false, focused: false, children: Vec::new(),
        }
    }
    pub fn with_description(mut self, d: impl Into<String>) -> Self { self.description = d.into(); self }
    pub fn with_bounds(mut self, b: [f32; 4]) -> Self { self.bounds = b; self }
    pub fn with_range(mut self, val: f64, min: f64, max: f64) -> Self {
        self.value_num = Some(val); self.value_min = Some(min); self.value_max = Some(max); self
    }
    pub fn with_value_text(mut self, t: impl Into<String>) -> Self { self.value_text = Some(t.into()); self }
    pub fn with_checked(mut self, c: bool) -> Self { self.checked = Some(c); self }
    pub fn with_disabled(mut self, d: bool) -> Self { self.disabled = d; self }
    pub fn with_focused(mut self, f: bool) -> Self { self.focused = f; self }
    pub fn with_children(mut self, c: Vec<A11yId>) -> Self { self.children = c; self }

    fn snapshot_eq(&self, other: &Self) -> bool {
        let eq_f64 = |a: Option<f64>, b: Option<f64>| a.map(f64::to_bits) == b.map(f64::to_bits);
        self.id == other.id
            && self.role == other.role
            && self.name == other.name
            && self.description == other.description
            && self.bounds.map(f32::to_bits) == other.bounds.map(f32::to_bits)
            && eq_f64(self.value_num, other.value_num)
            && eq_f64(self.value_min, other.value_min)
            && eq_f64(self.value_max, other.value_max)
            && self.value_text == other.value_text
            && self.checked == other.checked
            && self.disabled == other.disabled
            && self.focused == other.focused
            && self.children == other.children
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum A11yAction {
    Focus(A11yId), Click(A11yId), Increment(A11yId), Decrement(A11yId),
    SetValue(A11yId, f64), SetText(A11yId, String),
}

impl A11yAction {
    pub const fn target(&self) -> A11yId {
        match self {
            Self::Focus(id) | Self::Click(id) | Self::Increment(id)
            | Self::Decrement(id) | Self::SetValue(id, _) | Self::SetText(id, _) => *id,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct A11yDiff {
    pub root_changed: Option<A11yId>,
    pub added: Vec<A11yNode>,
    pub updated: Vec<A11yNode>,
    pub removed: Vec<A11yId>,
    pub focus_changed: Option<Option<A11yId>>,
}

impl A11yDiff {
    pub fn is_empty(&self) -> bool {
        self.root_changed.is_none() && self.added.is_empty() && self.updated.is_empty()
            && self.removed.is_empty() && self.focus_changed.is_none()
    }
}

pub trait A11ySink {
    fn apply_diff(&mut self, diff: &A11yDiff);
    fn poll_actions(&mut self) -> Vec<A11yAction> { Vec::new() }
}

#[derive(Debug, Default)]
pub struct A11yTree {
    root: Option<A11yId>,
    nodes: BTreeMap<A11yId, A11yNode>,
    focused: Option<A11yId>,
    pending_actions: Vec<A11yAction>,
}

impl A11yTree {
    pub fn new() -> Self { Self::default() }
    pub fn root(&self) -> Option<A11yId> { self.root }
    pub fn focused(&self) -> Option<A11yId> { self.focused }
    pub fn get(&self, id: A11yId) -> Option<&A11yNode> { self.nodes.get(&id) }
    pub fn len(&self) -> usize { self.nodes.len() }
    pub fn is_empty(&self) -> bool { self.nodes.is_empty() }

    pub fn commit_snapshot(&mut self, root: A11yId, nodes: impl IntoIterator<Item = A11yNode>) -> A11yDiff {
        let next: BTreeMap<A11yId, A11yNode> = nodes.into_iter().map(|n| (n.id, n)).collect();
        let mut diff = A11yDiff::default();
        if self.root != Some(root) { diff.root_changed = Some(root); }
        for (id, node) in &next {
            match self.nodes.get(id) {
                None => diff.added.push(node.clone()),
                Some(prev) if !prev.snapshot_eq(node) => diff.updated.push(node.clone()),
                Some(_) => {}
            }
        }
        diff.removed.extend(self.nodes.keys().copied().filter(|id| !next.contains_key(id)));
        let next_focus = next.values().find(|n| n.focused).map(|n| n.id);
        if next_focus != self.focused { diff.focus_changed = Some(next_focus); }
        self.root = Some(root);
        self.nodes = next;
        self.focused = next_focus;
        diff
    }

    pub fn sync_to_sink(&mut self, root: A11yId, nodes: impl IntoIterator<Item = A11yNode>, sink: &mut impl A11ySink) -> bool {
        let diff = self.commit_snapshot(root, nodes);
        let changed = !diff.is_empty();
        if changed { sink.apply_diff(&diff); }
        self.pending_actions.extend(sink.poll_actions());
        changed
    }

    pub fn enqueue_action(&mut self, action: A11yAction) { self.pending_actions.push(action); }
    pub fn drain_actions(&mut self) -> Vec<A11yAction> { std::mem::take(&mut self.pending_actions) }
}

#[cfg(feature = "macos-a11y")]
pub mod macos_a11y {
    use super::{A11yDiff, A11yRole, A11ySink};
    pub const fn ax_role(r: A11yRole) -> &'static str {
        match r {
            A11yRole::Window => "AXWindow", A11yRole::Panel | A11yRole::Group => "AXGroup",
            A11yRole::Button => "AXButton", A11yRole::Toggle => "AXCheckBox",
            A11yRole::Slider | A11yRole::Knob => "AXSlider", A11yRole::TextInput => "AXTextField",
            A11yRole::Label => "AXStaticText", A11yRole::List => "AXList",
            A11yRole::ListItem => "AXRow", A11yRole::Menu => "AXMenu",
            A11yRole::MenuItem => "AXMenuItem", A11yRole::Dialog => "AXSheet",
            A11yRole::Tab => "AXRadioButton", A11yRole::TabList => "AXTabGroup",
            A11yRole::Meter => "AXLevelIndicator",
        }
    }
    #[derive(Debug, Default)]
    pub struct MacOsA11ySink { pub notifications_posted: usize }
    impl A11ySink for MacOsA11ySink {
        fn apply_diff(&mut self, d: &A11yDiff) { if !d.is_empty() { self.notifications_posted += 1; } }
    }
}

#[cfg(feature = "unix-atspi")]
pub mod unix_atspi {
    use super::{A11yDiff, A11yRole, A11ySink};
    pub const fn atspi_role(r: A11yRole) -> &'static str {
        match r {
            A11yRole::Window => "frame", A11yRole::Panel | A11yRole::Group => "panel",
            A11yRole::Button => "push-button", A11yRole::Toggle => "toggle-button",
            A11yRole::Slider | A11yRole::Knob => "dial", A11yRole::TextInput => "text",
            A11yRole::Label => "label", A11yRole::List => "list",
            A11yRole::ListItem => "list-item", A11yRole::Menu => "menu",
            A11yRole::MenuItem => "menu-item", A11yRole::Dialog => "dialog",
            A11yRole::Tab => "page-tab", A11yRole::TabList => "page-tab-list",
            A11yRole::Meter => "level-bar",
        }
    }
    #[derive(Debug, Default)]
    pub struct AtSpiSink { pub events_emitted: usize }
    impl A11ySink for AtSpiSink {
        fn apply_diff(&mut self, d: &A11yDiff) { if !d.is_empty() { self.events_emitted += 1; } }
    }
}

#[cfg(feature = "win32-uia")]
pub mod win32_uia {
    use super::{A11yDiff, A11yRole, A11ySink};
    pub const fn uia_control_type(r: A11yRole) -> u32 {
        match r {
            A11yRole::Window | A11yRole::Dialog => 50032, A11yRole::Panel => 50033,
            A11yRole::Button => 50000, A11yRole::Toggle => 50002,
            A11yRole::Slider | A11yRole::Knob => 50015, A11yRole::TextInput => 50004,
            A11yRole::Label => 50020, A11yRole::List => 50008, A11yRole::ListItem => 50007,
            A11yRole::Menu => 50009, A11yRole::MenuItem => 50011, A11yRole::Tab => 50019,
            A11yRole::TabList => 50018, A11yRole::Meter => 50012, A11yRole::Group => 50026,
        }
    }
    #[derive(Debug, Default)]
    pub struct Win32UiaSink { pub events_raised: usize }
    impl A11ySink for Win32UiaSink {
        fn apply_diff(&mut self, d: &A11yDiff) { if !d.is_empty() { self.events_raised += 1; } }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct CountingSink { diffs: Vec<A11yDiff>, queued: Vec<A11yAction> }
    impl A11ySink for CountingSink {
        fn apply_diff(&mut self, diff: &A11yDiff) { self.diffs.push(diff.clone()); }
        fn poll_actions(&mut self) -> Vec<A11yAction> { std::mem::take(&mut self.queued) }
    }

    #[test]
    fn steady_state_frames_emit_no_diff() {
        let (mut tree, mut sink, root, knob) = (A11yTree::new(), CountingSink::default(), A11yId(1), A11yId(2));
        let frame = || [
            A11yNode::new(root, A11yRole::Window, "Sampler").with_children(vec![knob]),
            A11yNode::new(knob, A11yRole::Knob, "Cutoff").with_bounds([12.0, 24.0, 48.0, 48.0])
                .with_range(0.5, 0.0, 1.0).with_focused(true),
        ];
        assert!(tree.sync_to_sink(root, frame(), &mut sink));
        for _ in 0..60 { assert!(!tree.sync_to_sink(root, frame(), &mut sink)); }
        assert_eq!(sink.diffs.len(), 1);
    }

    #[test]
    fn incremental_add_update_remove_and_focus() {
        let mut tree = A11yTree::new();
        let (root, cutoff, bypass, meter) = (A11yId(1), A11yId(2), A11yId(3), A11yId(4));
        tree.commit_snapshot(root, [
            A11yNode::new(root, A11yRole::Window, "Synth").with_children(vec![cutoff, bypass]),
            A11yNode::new(cutoff, A11yRole::Knob, "Cutoff").with_range(0.25, 0.0, 1.0).with_focused(true),
            A11yNode::new(bypass, A11yRole::Toggle, "Bypass").with_checked(false),
        ]);
        let diff = tree.commit_snapshot(root, [
            A11yNode::new(root, A11yRole::Window, "Synth").with_children(vec![cutoff, meter]),
            A11yNode::new(cutoff, A11yRole::Knob, "Cutoff").with_range(0.75, 0.0, 1.0).with_value_text("75%"),
            A11yNode::new(meter, A11yRole::Meter, "Output").with_focused(true),
        ]);
        assert_eq!(diff.added.len(), 1);
        assert_eq!(diff.updated.len(), 2);
        assert_eq!(diff.removed, vec![bypass]);
        assert_eq!(diff.focus_changed, Some(Some(meter)));
    }
}
