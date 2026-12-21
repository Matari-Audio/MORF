//! A typed payload carried from one element to another.

use morf::Id;
use morf::prelude::{Button, DRAG_THRESHOLD, Rect, Vec2};

use super::event::distance;
use super::{Behavior, Edit, Event, Flow, Geometry, Tx};

/// Somewhere a payload may land. Later zones lie on top of earlier ones.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Zone {
    pub id: Id,
    pub rect: Rect,
}

/// A payload in flight, and the zone under it that accepts it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Carry<T> {
    pub payload: T,
    pub over: Option<Id>,
}

/// Whether a zone takes a payload.
type Accepts<'a, T> = dyn Fn(&T, Id) -> bool + 'a;

/// The source of a drag. It opens once the press travels past
/// [`DRAG_THRESHOLD`], so the source can still be clicked. The commit's `after.over` is always the
/// target; a release anywhere else cancels.
#[derive(Clone, Copy)]
pub struct DragDrop<'a, T> {
    payload: &'a T,
    zones: &'a [Zone],
    accepts: Option<&'a Accepts<'a, T>>,
}

impl<T: std::fmt::Debug> std::fmt::Debug for DragDrop<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragDrop")
            .field("payload", &self.payload)
            .field("zones", &self.zones)
            .finish_non_exhaustive()
    }
}

impl<'a, T> DragDrop<'a, T> {
    /// Carries `payload` to one of `zones`; see [`super::Cx::zones`].
    #[must_use]
    pub const fn new(payload: &'a T, zones: &'a [Zone]) -> Self {
        Self {
            payload,
            zones,
            accepts: None,
        }
    }

    /// Lets each zone refuse. A refusing zone does not hide an accepting one beneath it.
    #[must_use]
    pub const fn accepts(mut self, accepts: &'a Accepts<'a, T>) -> Self {
        self.accepts = Some(accepts);
        self
    }

    fn target(&self, payload: &T, pos: Vec2) -> Option<Id> {
        self.zones
            .iter()
            .rev()
            .find(|z| {
                z.rect.contains(pos.x, pos.y) && self.accepts.is_none_or(|f| f(payload, z.id))
            })
            .map(|z| z.id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DragDropState<T> {
    pressed: Option<Vec2>,
    at: Vec2,
    tx: Tx<Carry<T>>,
}

impl<T> Default for DragDropState<T> {
    fn default() -> Self {
        Self {
            pressed: None,
            at: Vec2::ZERO,
            tx: Tx::default(),
        }
    }
}

impl<T: Clone + PartialEq> DragDropState<T> {
    /// What is in flight and where the pointer is: what a drag ghost draws.
    #[must_use]
    pub fn ghost(&self) -> Option<(&Carry<T>, Vec2)> {
        self.tx.live().map(|c| (c, self.at))
    }
}

impl<T: Clone + PartialEq + 'static> Behavior for DragDrop<'_, T> {
    type Value = ();
    type State = DragDropState<T>;
    type Out = Edit<Carry<T>>;

    fn event(
        &self,
        s: &mut DragDropState<T>,
        (): &mut (),
        event: &Event<'_>,
        _g: &Geometry,
    ) -> Flow<Edit<Carry<T>>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let mut out = Vec::new();
        match *event {
            _ if event.cancels() && s.pressed.is_some() => {
                s.pressed = None;
                self.drop_it(s, &mut out);
            }
            Event::Press {
                pos,
                button: Button::Primary,
                ..
            } => {
                self.drop_it(s, &mut out);
                (s.pressed, s.at) = (Some(pos), pos);
            }
            Event::Move { pos, .. } => {
                let Some(from) = s.pressed else {
                    return Flow::default();
                };
                s.at = pos;
                if !s.tx.is_open() && distance(pos, from) > DRAG_THRESHOLD {
                    let before = Carry {
                        payload: self.payload.clone(),
                        over: None,
                    };
                    s.tx.begin(before, &mut out);
                }
                if let Some(live) = s.tx.live().cloned() {
                    let over = self.target(&live.payload, pos);
                    let next = Carry { over, ..live };
                    s.tx.preview(&mut next.clone(), next, &mut out);
                }
            }
            Event::Release {
                button: Button::Primary,
                ..
            } if s.pressed.take().is_some() => {
                if s.tx.live().is_some_and(|c| c.over.is_some()) {
                    s.tx.commit(&mut out);
                } else {
                    self.drop_it(s, &mut out);
                }
            }
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &DragDropState<T>) -> bool {
        s.pressed.is_some()
    }
}

impl<T: Clone + PartialEq> DragDrop<'_, T> {
    /// Ends the flight without landing.
    fn drop_it(&self, s: &mut DragDropState<T>, out: &mut Vec<Edit<Carry<T>>>) {
        if let Some(mut live) = s.tx.live().cloned() {
            s.tx.cancel(&mut live, out);
        }
    }
}
