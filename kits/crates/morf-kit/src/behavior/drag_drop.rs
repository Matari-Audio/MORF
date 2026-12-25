//! Something carried from one element to another, on the runtime's own drag.
//!
//! Each source calls [`lift`] every frame. What draws or reacts to the flight reads [`carried`].
//! One owner calls [`landed`] every frame and applies the result: that is the one undo step.

use morf::prelude::Vec2;
use morf::{Edit, Id, Ui};

/// What the hand carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Carry<T> {
    pub item: T,
    /// Ctrl or Cmd was down at the press: the drop leaves the original where it is.
    pub copy: bool,
}

/// How a flight ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Landing<T> {
    /// The hand let go.
    Dropped(Carry<T>),
    /// Escape or a lost pointer: put back whatever the flight already moved.
    Cancelled(Carry<T>),
}

#[derive(Default)]
struct PressedToCopy(bool);

struct InFlight<T>(Option<Carry<T>>);

impl<T> Default for InFlight<T> {
    fn default() -> Self {
        Self(None)
    }
}

/// Lets the press on `id` carry `item` once it moves past the drag threshold, so `id` stays
/// clickable. True on the frame it lifts.
pub fn lift<T: Clone + Send + 'static>(ui: &mut Ui, id: impl Into<Id>, item: T) -> bool {
    let id = id.into();
    if ui.edit(id) == Some(Edit::Begin) {
        let mods = ui.mods();
        ui.local::<PressedToCopy>(Id::default()).0 = mods.command();
    }
    if !ui.dragged(id) || carried::<T>(ui).is_some() {
        return false;
    }
    let copy = ui.local::<PressedToCopy>(Id::default()).0;
    let carry = Carry { item, copy };
    ui.local::<InFlight<T>>(Id::default()).0 = Some(carry.clone());
    ui.start_drag(id, carry);
    true
}

/// What is in flight, if it is a `T`.
#[must_use]
pub fn carried<T: 'static>(ui: &Ui) -> Option<&Carry<T>> {
    ui.dragging::<Carry<T>>()
}

/// The flight that ended since the last call.
pub fn landed<T: Clone + Send + 'static>(ui: &mut Ui) -> Option<Landing<T>> {
    if carried::<T>(ui).is_some() {
        return None;
    }
    let carry = ui.local::<InFlight<T>>(Id::default()).0.take()?;
    // The runtime drops the payload on Escape, with the button still down.
    Some(if ui.last_buttons().primary {
        Landing::Cancelled(carry)
    } else {
        Landing::Dropped(carry)
    })
}

/// Scrolls `list` while a drag at `at` is within `reach` px of its top or bottom edge, up to
/// `step` px a frame. `None` away from the edges, else whether it moved: ask for a frame then.
pub fn edge_scroll(
    ui: &mut Ui,
    list: impl Into<Id>,
    at: Vec2,
    reach: f32,
    step: f32,
) -> Option<bool> {
    let list = list.into();
    let r = ui.rect(list)?;
    let bottom = r.y + r.h;
    let beside = at.x >= r.x && at.x <= r.x + r.w;
    let near = at.y >= r.y - reach && at.y <= bottom + reach;
    let into = |gap: f32| (1.0 - gap / reach).clamp(0.0, 1.0);
    let by = step * (into(bottom - at.y) - into(at.y - r.y));
    if !beside || !near || by == 0.0 {
        return None;
    }
    let before = ui.scroll_y(list);
    ui.set_scroll_y(list, before + by);
    Some((ui.scroll_y(list) - before).abs() > 1e-4)
}
