#![forbid(unsafe_code)]
//! Two-phase reentrancy-safe accessibility publisher.
//! Phase 1 prepares diffs under the model lock; Phase 2 publishes strictly unlocked
//! so synchronous Windows UIA / macOS NSAccessibility callbacks can never deadlock.

use crate::{A11yAction, A11yDiff, A11yId, A11yNode, A11ySink, A11yTree};

#[derive(Debug, Clone, PartialEq)]
pub struct PreparedA11yPublish { diff: A11yDiff }

impl PreparedA11yPublish {
    #[must_use]
    pub fn diff(&self) -> &A11yDiff { &self.diff }
}

/// Phase 1 (under model lock): commits snapshot and returns a token only if non-empty.
#[must_use]
pub fn prepare_under_lock(
    tree: &mut A11yTree,
    root: A11yId,
    nodes: impl IntoIterator<Item = A11yNode>,
) -> Option<PreparedA11yPublish> {
    let diff = tree.commit_snapshot(root, nodes);
    if diff.is_empty() { None } else { Some(PreparedA11yPublish { diff }) }
}

/// Phase 2 (outside model lock): pushes diff to OS sink and returns any queued actions.
#[must_use]
pub fn publish_unlocked(token: PreparedA11yPublish, sink: &mut impl A11ySink) -> Vec<A11yAction> {
    sink.apply_diff(&token.diff);
    sink.poll_actions()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::A11yRole;
    use std::sync::{Arc, Mutex};

    struct ReentrancyCheckingSink {
        model_lock: Arc<Mutex<A11yTree>>,
        publish_count: usize,
        queued_actions: Vec<A11yAction>,
    }

    impl A11ySink for ReentrancyCheckingSink {
        fn apply_diff(&mut self, _diff: &A11yDiff) {
            let guard = self.model_lock.try_lock().expect("model lock must be released before publish_unlocked");
            drop(guard);
            self.publish_count += 1;
        }
        fn poll_actions(&mut self) -> Vec<A11yAction> { std::mem::take(&mut self.queued_actions) }
    }

    #[test]
    fn empty_diff_skips_publish_and_non_empty_publishes_unlocked() {
        let root = A11yId(1);
        let node = A11yNode::new(root, A11yRole::Knob, "Main Gain");
        let model = Arc::new(Mutex::new(A11yTree::default()));
        let expected = A11yAction::Focus(root);
        let mut sink = ReentrancyCheckingSink {
            model_lock: Arc::clone(&model),
            publish_count: 0,
            queued_actions: vec![expected.clone()],
        };

        let token = {
            let mut tree = model.lock().expect("lock");
            prepare_under_lock(&mut tree, root, [node.clone()])
        }.expect("initial diff");
        let actions = publish_unlocked(token, &mut sink);
        assert_eq!(sink.publish_count, 1);
        assert_eq!(actions, vec![expected]);

        let idle = {
            let mut tree = model.lock().expect("lock");
            prepare_under_lock(&mut tree, root, [node])
        };
        assert!(idle.is_none());
        assert_eq!(sink.publish_count, 1);
    }
}
