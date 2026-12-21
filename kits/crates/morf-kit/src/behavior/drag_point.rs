//! A point dragged in two dimensions: curve knots, XY pads, graph nodes.

use morf::prelude::{Button, Key, Vec2};

use super::event::{hold, is_shortcut};
use super::{Behavior, Edit, Event, Flow, Geometry, Span, Tx};

/// A position in the plot's own units.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    #[must_use]
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite()
    }
}

/// Part of the range one arrow key moves the point; Shift moves a tenth.
const NUDGE: f64 = 0.01;

/// Drags a [`Point`] over a plot that shows `x` left to right and `y` bottom to top. The geometry
/// is the plot, not the handle. Shift locks the drag to the axis travelled furthest.
#[derive(Clone, Copy)]
pub struct DragPoint<'a> {
    x: Span,
    y: Span,
    snap: Option<&'a dyn Fn(Point) -> Point>,
}

impl std::fmt::Debug for DragPoint<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DragPoint")
            .field("x", &self.x)
            .field("y", &self.y)
            .field("snap", &self.snap.is_some())
            .finish()
    }
}

impl<'a> DragPoint<'a> {
    /// The plot shows `x` by `y`, and the point stays inside both.
    #[must_use]
    pub const fn new(x: Span, y: Span) -> Self {
        Self { x, y, snap: None }
    }

    /// Moves each position to a grid or guide. The bounds still hold.
    #[must_use]
    pub const fn snap(mut self, snap: &'a dyn Fn(Point) -> Point) -> Self {
        self.snap = Some(snap);
        self
    }

    fn held(&self, p: Point) -> Point {
        Point::new(
            hold(p.x, self.x.lo, self.x.hi),
            hold(p.y, self.y.lo, self.y.hi),
        )
    }

    /// `p` inside the bounds and on the grid: held first, so past an edge it takes the last grid
    /// line inside, and again after, because the grid need not know the bounds.
    fn settle(&self, p: Point) -> Point {
        let p = self.held(p);
        match self.snap.map(|f| f(p)) {
            Some(q) if q.is_finite() => self.held(q),
            _ => p,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct DragPointState {
    tx: Tx<Point>,
    at: Vec2,
}

impl Behavior for DragPoint<'_> {
    type Value = Point;
    type State = DragPointState;
    type Out = Edit<Point>;

    fn event(
        &self,
        s: &mut DragPointState,
        value: &mut Point,
        event: &Event<'_>,
        g: &Geometry,
    ) -> Flow<Edit<Point>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let before = s.tx.before().copied();
        let mut out = Vec::new();
        match (*event, before) {
            (_, Some(_)) if event.cancels() => s.tx.cancel(value, &mut out),
            (
                Event::Press {
                    pos,
                    button: Button::Primary,
                    ..
                },
                _,
            ) => {
                s.tx.begin(*value, &mut out);
                s.at = pos;
            }
            (Event::Move { pos, mods }, Some(from)) => {
                let Some(r) = g.area() else {
                    return Flow::used(out);
                };
                let (mut dx, mut dy) = (pos.x - s.at.x, s.at.y - pos.y);
                if mods.shift {
                    if dx.abs() >= dy.abs() {
                        dy = 0.0;
                    } else {
                        dx = 0.0;
                    }
                }
                let next = if dx == 0.0 && dy == 0.0 {
                    from
                } else {
                    self.settle(Point::new(
                        from.x + f64::from(dx / r.w) * self.x.len(),
                        from.y + f64::from(dy / r.h) * self.y.len(),
                    ))
                };
                if next.is_finite() {
                    s.tx.preview(value, next, &mut out);
                }
            }
            (
                Event::Release {
                    button: Button::Primary,
                    ..
                },
                Some(_),
            ) => s.tx.commit(&mut out),
            (Event::Key { press, .. }, None) if !is_shortcut(press.mods) => {
                let n = if press.mods.shift {
                    NUDGE / 10.0
                } else {
                    NUDGE
                };
                let (dx, dy) = match press.key {
                    Key::Left => (-n, 0.0),
                    Key::Right => (n, 0.0),
                    Key::Up => (0.0, n),
                    Key::Down => (0.0, -n),
                    _ => return Flow::default(),
                };
                // A grid coarser than one nudge still moves: go on to the first new position.
                let next = (1..=100)
                    .map(|k| {
                        self.settle(Point::new(
                            value.x + f64::from(k) * dx * self.x.len(),
                            value.y + f64::from(k) * dy * self.y.len(),
                        ))
                    })
                    .find(|p| p.is_finite() && p != value);
                if let Some(next) = next {
                    s.tx.step(value, next, &mut out);
                }
            }
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &DragPointState) -> bool {
        s.tx.is_open()
    }
}
