//! A selection box dragged over empty space.

use std::collections::BTreeSet;

use morf::prelude::{Button, DRAG_THRESHOLD, Mods, Rect, Vec2};

use super::event::distance;
use super::{Behavior, Edit, Event, Flow, Geometry, Tx};

/// How the box meets the selection it started from. Fixed by the modifiers at the press.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SelectMode {
    #[default]
    Replace,
    /// Shift: the old selection and the box.
    Add,
    /// Ctrl or Cmd: the box flips what it covers.
    Toggle,
}

impl SelectMode {
    #[must_use]
    pub const fn from_mods(m: Mods) -> Self {
        if m.ctrl || m.meta {
            Self::Toggle
        } else if m.shift {
            Self::Add
        } else {
            Self::Replace
        }
    }

    /// The selection after the box covers `hit`.
    #[must_use]
    pub fn combine<K: Ord + Clone>(self, base: &BTreeSet<K>, hit: &BTreeSet<K>) -> BTreeSet<K> {
        match self {
            Self::Replace => hit.clone(),
            Self::Add => base | hit,
            Self::Toggle => base ^ hit,
        }
    }
}

/// Selects the `items` whose rects the box touches; the value is the selected keys. A click on
/// empty space without travel covers nothing, so it clears a plain selection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Marquee<'a, K> {
    items: &'a [(K, Rect)],
}

impl<'a, K> Marquee<'a, K> {
    /// `items` are in the pointer's space, like [`Geometry::rect`].
    #[must_use]
    pub const fn new(items: &'a [(K, Rect)]) -> Self {
        Self { items }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MarqueeState<K> {
    tx: Tx<BTreeSet<K>>,
    mode: SelectMode,
    from: Vec2,
    to: Vec2,
    dragged: bool,
}

impl<K> Default for MarqueeState<K> {
    fn default() -> Self {
        Self {
            tx: Tx::default(),
            mode: SelectMode::Replace,
            from: Vec2::ZERO,
            to: Vec2::ZERO,
            dragged: false,
        }
    }
}

impl<K: Clone + PartialEq + Ord> MarqueeState<K> {
    /// The box to draw, once the press has travelled.
    #[must_use]
    pub fn area(&self) -> Option<Rect> {
        (self.tx.is_open() && self.dragged).then(|| {
            let (x, y) = (self.from.x.min(self.to.x), self.from.y.min(self.to.y));
            let (r, b) = (self.from.x.max(self.to.x), self.from.y.max(self.to.y));
            Rect::new(x, y, r - x, b - y)
        })
    }
}

/// Whether `a` and `b` share a point; a zero-size box still touches what it lies in.
fn touches(a: Rect, b: Rect) -> bool {
    a.x <= b.x + b.w && b.x <= a.x + a.w && a.y <= b.y + b.h && b.y <= a.y + a.h
}

impl<K: Ord + Clone + 'static> Behavior for Marquee<'_, K> {
    type Value = BTreeSet<K>;
    type State = MarqueeState<K>;
    type Out = Edit<BTreeSet<K>>;

    fn event(
        &self,
        s: &mut MarqueeState<K>,
        value: &mut BTreeSet<K>,
        event: &Event<'_>,
        _g: &Geometry,
    ) -> Flow<Edit<BTreeSet<K>>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let open = s.tx.is_open();
        let mut out = Vec::new();
        match *event {
            _ if event.cancels() && open => s.tx.cancel(value, &mut out),
            Event::Press {
                pos,
                button: Button::Primary,
                mods,
                ..
            } => {
                s.tx.begin(value.clone(), &mut out);
                (s.from, s.to, s.dragged) = (pos, pos, false);
                s.mode = SelectMode::from_mods(mods);
            }
            Event::Move { pos, .. } if open => {
                s.to = pos;
                s.dragged |= distance(s.from, pos) > DRAG_THRESHOLD;
                if let (Some(area), Some(base)) = (s.area(), s.tx.before()) {
                    let hit = self
                        .items
                        .iter()
                        .filter(|(_, r)| touches(area, *r))
                        .map(|(k, _)| k.clone())
                        .collect();
                    let next = s.mode.combine(base, &hit);
                    s.tx.preview(value, next, &mut out);
                }
            }
            Event::Release {
                button: Button::Primary,
                ..
            } if open => {
                if !s.dragged && s.mode == SelectMode::Replace {
                    s.tx.preview(value, BTreeSet::new(), &mut out);
                }
                s.tx.commit(&mut out);
            }
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &MarqueeState<K>) -> bool {
        s.tx.is_open()
    }
}
