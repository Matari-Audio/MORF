//! Closing a popover, menu or modal from outside it.

use morf::prelude::Key;

use super::event::is_shortcut;
use super::{Behavior, Event, Flow, Geometry};

/// What closed the layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DismissCause {
    Escape,
    Outside,
}

/// Closes an open layer; the value is whether it is open. It uses one Escape or one outside press
/// and leaves every other event to whoever else wants it. [`super::Cx::dismiss`] offers each
/// event to the topmost layer only, so nested layers close one at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dismiss {
    escape: bool,
    outside: bool,
}

impl Default for Dismiss {
    fn default() -> Self {
        Self::new()
    }
}

impl Dismiss {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            escape: true,
            outside: true,
        }
    }
    /// A modal: a stray press outside does not lose the work in it.
    #[must_use]
    pub const fn modal() -> Self {
        Self {
            escape: true,
            outside: false,
        }
    }
    /// A layer that must finish first. It still keeps Escape from the layers under it.
    #[must_use]
    pub const fn locked() -> Self {
        Self {
            escape: false,
            outside: false,
        }
    }
}

impl Behavior for Dismiss {
    type Value = bool;
    type State = ();
    type Out = DismissCause;

    fn event(
        &self,
        (): &mut (),
        open: &mut bool,
        event: &Event<'_>,
        _g: &Geometry,
    ) -> Flow<DismissCause> {
        let cause = match event {
            Event::Key { press, .. }
                if self.escape && press.key == Key::Escape && !is_shortcut(press.mods) =>
            {
                DismissCause::Escape
            }
            Event::Outside if self.outside => DismissCause::Outside,
            _ => return Flow::default(),
        };
        if !std::mem::take(open) {
            return Flow::default();
        }
        Flow::used(vec![cause])
    }

    fn is_open((): &()) -> bool {
        false
    }
}
