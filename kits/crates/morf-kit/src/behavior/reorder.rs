//! Dragging one item of a row or column to another slot.

use morf::prelude::{Axis, Button, DRAG_THRESHOLD, Rect, Vec2};

use super::{Behavior, Edit, Event, Flow, Geometry, Tx};

/// Reorders the items laid out at `slots`, in order along the axis. The edits carry the held
/// item's index: `before` where it was, `after` where it goes. Apply a commit with [`move_item`].
/// The list may scroll under the hand. It opens once the press travels past [`DRAG_THRESHOLD`] along the axis, so items stay clickable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reorder<'a> {
    axis: Axis,
    slots: &'a [Rect],
}

impl<'a> Reorder<'a> {
    #[must_use]
    pub const fn new(axis: Axis, slots: &'a [Rect]) -> Self {
        Self { axis, slots }
    }
    #[must_use]
    pub const fn horizontal(slots: &'a [Rect]) -> Self {
        Self::new(Axis::X, slots)
    }
    #[must_use]
    pub const fn vertical(slots: &'a [Rect]) -> Self {
        Self::new(Axis::Y, slots)
    }

    const fn along(&self, p: Vec2) -> f32 {
        match self.axis {
            Axis::X => p.x,
            Axis::Y => p.y,
        }
    }

    fn start(&self) -> f32 {
        let first = self.slots.first().copied().unwrap_or_default();
        self.along(Vec2::new(first.x, first.y))
    }

    fn centre(&self, r: &Rect) -> f32 {
        self.along(Vec2::new(r.x + r.w / 2.0, r.y + r.h / 2.0))
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Held {
    index: usize,
    from: f32,
    travel: f32,
    /// Where the list began at the press: what it moved since is scrolling.
    start: f32,
    /// Slot centres at the press, so a list that moves its items live does not chase the pointer.
    centres: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReorderState {
    held: Option<Held>,
    tx: Tx<usize>,
}

impl ReorderState {
    /// The index the held item would land at: where to draw the gap.
    #[must_use]
    pub fn insertion(&self) -> Option<usize> {
        self.tx.live().copied()
    }

    /// The held item's index and its px of travel along the axis.
    #[must_use]
    pub fn dragged(&self) -> Option<(usize, f32)> {
        self.held
            .as_ref()
            .filter(|_| self.tx.is_open())
            .map(|h| (h.index, h.travel))
    }
}

impl Behavior for Reorder<'_> {
    type Value = ();
    type State = ReorderState;
    type Out = Edit<usize>;

    fn event(
        &self,
        s: &mut ReorderState,
        (): &mut (),
        event: &Event<'_>,
        _g: &Geometry,
    ) -> Flow<Edit<usize>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let mut out = Vec::new();
        match *event {
            _ if event.cancels() && s.held.is_some() => {
                s.held = None;
                s.tx.cancel(&mut 0, &mut out);
            }
            Event::Press {
                pos,
                button: Button::Primary,
                ..
            } => {
                s.tx.cancel(&mut 0, &mut out);
                s.held = self
                    .slots
                    .iter()
                    .position(|r| r.contains(pos.x, pos.y))
                    .map(|index| Held {
                        index,
                        from: self.along(pos),
                        travel: 0.0,
                        start: self.start(),
                        centres: self.slots.iter().map(|r| self.centre(r)).collect(),
                    });
                if s.held.is_none() {
                    return Flow {
                        out,
                        ..Flow::default()
                    };
                }
            }
            Event::Move { pos, .. } => {
                let Some(h) = &mut s.held else {
                    return Flow::default();
                };
                h.travel = self.along(pos) - h.from - (self.start() - h.start);
                if !s.tx.is_open() && h.travel.abs() > DRAG_THRESHOLD {
                    s.tx.begin(h.index, &mut out);
                }
                let centre = h.centres[h.index] + h.travel;
                // Passing a neighbour's centre takes its place, whichever way the item came.
                let others = h.centres.iter().enumerate().filter(|(i, _)| *i != h.index);
                let slot = others
                    .filter(|&(i, c)| *c < centre || i > h.index && *c == centre)
                    .count();
                s.tx.preview(&mut 0, slot, &mut out);
            }
            Event::Release {
                button: Button::Primary,
                ..
            } if s.held.take().is_some() => s.tx.commit(&mut out),
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &ReorderState) -> bool {
        s.held.is_some()
    }
}

/// The index `from` lands at when dropped before or after `target`, counted without it.
#[must_use]
pub const fn landing(from: usize, target: usize, after: bool) -> usize {
    let slot = target + after as usize;
    slot - (from < slot) as usize
}

/// Where the item at `index` is after [`move_item`]: how a selection follows its row.
#[must_use]
pub const fn moved_index(index: usize, from: usize, to: usize) -> usize {
    if index == from {
        to
    } else if from < index && index <= to {
        index - 1
    } else if to <= index && index < from {
        index + 1
    } else {
        index
    }
}

/// Moves `items[from]` to index `to`, keeping the others in order. An index past the end does
/// nothing, because the list may have shrunk under the drag.
pub fn move_item<T>(items: &mut [T], from: usize, to: usize) {
    if from >= items.len() || to >= items.len() {
        return;
    }
    if from <= to {
        items[from..=to].rotate_left(1);
    } else {
        items[to..=from].rotate_right(1);
    }
}
