//! One behaviour engine for every interactive surface: eight gestures, one contract.
//!
//! A [`Behavior`] is a pure reducer from [`Event`]s to outputs. It never reads the `Ui`, so a
//! gesture trace tests it exactly; [`Cx`] is the only code that turns a frame into events.
//!
//! The contract every value-changing behaviour keeps, because all of them write through one
//! transaction type:
//! - each [`Edit::Begin`] is closed by exactly one [`Edit::Commit`] or [`Edit::Cancel`];
//! - Escape, or losing the pointer capture, cancels and restores the exact value from before;
//! - the behaviour writes the model itself, so the edits are a record, not a to-do list;
//! - non-finite input and out-of-order events do nothing.
//!
//! ```
//! use morf_kit::behavior::{BehaviorState, DragValue, Edit, Event, Geometry};
//! use morf::prelude::{Button, Key, Mods, Rect, Vec2};
//!
//! let (mut gain, mut state) = (0.5, BehaviorState::<DragValue>::default());
//! let (drag, g) = (DragValue::vertical(), Geometry::new(Rect::new(0.0, 0.0, 40.0, 100.0)));
//! let mods = Mods::default();
//! state.feed(&drag, &mut gain, &Event::press(Vec2::new(20.0, 50.0), Button::Primary, 1, mods), &g);
//! state.feed(&drag, &mut gain, &Event::Move { pos: Vec2::new(20.0, 25.0), mods }, &g);
//! assert_eq!(gain, 0.75);
//! let flow = state.feed(&drag, &mut gain, &Event::key(Key::Escape), &g);
//! assert_eq!(flow.out, [Edit::Cancel { restore: 0.5 }]);
//! assert_eq!(gain, 0.5);
//! ```

mod cx;
mod dismiss;
mod drag_drop;
mod drag_point;
mod drag_value;
mod edit;
mod event;
mod inline_edit;
mod marquee;
mod pan_zoom;
mod press;
mod reorder;
mod router;

pub use cx::{Action, Bind, Cx, Target};
pub use dismiss::{Dismiss, DismissCause};
pub use drag_drop::{Carry, Landing, carried, edge_scroll, landed, lift};
pub use drag_point::{DragPoint, DragPointState, Point};
pub use drag_value::{AltClick, DragInfo, DragMode, DragValue, DragValueState, Travel};
pub use edit::{Edit, Tx};
pub use event::{Event, Flow, Geometry};
pub use inline_edit::{InlineEdit, InlineEditState};
pub use marquee::{Marquee, MarqueeState, SelectMode};
pub use pan_zoom::{PanAxes, PanZoom, PanZoomState, Span, View};
pub use press::{Press, PressOut, PressState};
pub use reorder::{Reorder, ReorderState, landing, move_item, moved_index};
pub use router::{consume_escape, escape_consumed, prune_orphans, take_escape, unconsumed_escape};

/// One interaction, as a pure reducer. The implementing type is this frame's configuration;
/// what lasts between frames lives in [`Behavior::State`].
pub trait Behavior {
    /// The model this behaviour writes; `()` when it only reports.
    type Value;
    type State: Default + 'static;
    type Out;

    /// Applies one event to `state` and `value`.
    fn event(
        &self,
        state: &mut Self::State,
        value: &mut Self::Value,
        event: &Event<'_>,
        g: &Geometry,
    ) -> Flow<Self::Out>;

    /// Whether `state` holds an open gesture. An open gesture owns Escape ahead of any popover.
    fn is_open(state: &Self::State) -> bool;

    /// Whether `state` takes typed text now. [`Cx`] leaves text unread otherwise.
    fn wants_text(_state: &Self::State) -> bool {
        false
    }

    /// Takes any text copied or cut to the OS clipboard by `state` this frame.
    fn take_clipboard(_state: &mut Self::State) -> Option<String> {
        None
    }

    /// Returns `true` if `state` needs an on-demand OS clipboard read from the host
    /// (`Ui::request_clipboard`) and clears the pending request flag.
    fn take_clipboard_request(_state: &mut Self::State) -> bool {
        false
    }

    /// Whether `state` is awaiting an on-demand OS clipboard response (`Ui::take_clipboard_response`).
    fn wants_clipboard_response(_state: &Self::State) -> bool {
        false
    }

    /// Whether `state` is awaiting a native clipboard write acknowledgement
    /// (`Ui::take_clipboard_write_result`).
    fn wants_clipboard_write_result(_state: &Self::State) -> bool {
        false
    }

    /// Delivers the OS clipboard write acknowledgement to `state`.
    fn on_clipboard_write_result(
        &self,
        _state: &mut Self::State,
        _value: &mut Self::Value,
        _succeeded: bool,
    ) -> Flow<Self::Out> {
        Flow::default()
    }
}

/// A behaviour's lasting state, for driving it by hand: tests, or a surface with its own events.
/// [`Cx`] keeps one of these per id.
pub struct BehaviorState<B: Behavior>(B::State);

impl<B: Behavior> Default for BehaviorState<B> {
    fn default() -> Self {
        Self(B::State::default())
    }
}

impl<B: Behavior> std::fmt::Debug for BehaviorState<B>
where
    B::State: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl<B: Behavior> std::ops::Deref for BehaviorState<B> {
    type Target = B::State;
    fn deref(&self) -> &B::State {
        &self.0
    }
}

impl<B: Behavior> BehaviorState<B> {
    pub fn feed(
        &mut self,
        behavior: &B,
        value: &mut B::Value,
        event: &Event<'_>,
        g: &Geometry,
    ) -> Flow<B::Out> {
        behavior.event(&mut self.0, value, event, g)
    }

    #[must_use]
    pub fn is_open(&self) -> bool {
        B::is_open(&self.0)
    }
}
