//! Runs a curve on a real element. Owns the pointer, the keys and when to save; draws nothing.

use morf::geometry::{Point, Rect, Vec2};
use morf::prelude::{Button, Id, Key, Ui};

use crate::model::{CurveModel, SegmentMode, Tag};
use crate::state::{CurveState, GestureInput, Hit};

/// Where the pointer is on the curve, and the room of the curve, both in px of the curve.
/// The caller turns its own axes (mirrored, warped, one half of a picture) into this.
pub type Place = (Point, Rect);

/// What one frame did to the curve.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Edited {
    /// The model is not what it was: hand it on.
    pub changed: bool,
    /// The edit is over: the project has something to save.
    pub save: bool,
}

/// How [`CurveSurface::points`] adds and moves points.
#[derive(Debug, Clone, Copy)]
pub struct PointSpec {
    /// The segment that a new point starts.
    pub mode: SegmentMode,
    /// How far an arrow key moves the picked points, to the right and up.
    pub step: [f32; 2],
    /// Optional segment mode cycler on secondary click; `None` straightens the segment.
    pub next_mode: Option<fn(SegmentMode) -> SegmentMode>,
}

/// The hand on one curve.
#[derive(Debug)]
pub struct CurveSurface<T: Tag = ()> {
    pub state: CurveState<T>,
    /// The generation of the stored curve that the model is from.
    pub seen: u32,
    held: Option<Place>,
    down: bool,
    unsaved: bool,
    keys: bool,
}

impl<T: Tag> CurveSurface<T> {
    #[must_use]
    pub fn new(state: CurveState<T>, seen: u32) -> Self {
        Self {
            state,
            seen,
            held: None,
            down: false,
            unsaved: false,
            keys: false,
        }
    }

    /// Whether the stored curve is newer than the model. Never during a drag, so a reload cannot
    /// pull the curve out of the hand.
    #[must_use]
    pub const fn stale(&self, generation: u32) -> bool {
        !self.state.is_dragging() && generation != self.seen
    }

    /// Whether `key` is for the curve and not for the host.
    #[must_use]
    pub const fn claims(&self, key: &Key) -> bool {
        match key {
            Key::Escape => self.state.is_dragging(),
            Key::Delete | Key::Backspace | Key::Left | Key::Right | Key::Up | Key::Down => {
                self.keys
            }
            _ => false,
        }
    }

    /// Lets go, as when the window closes. Says whether an edit is still to be saved.
    pub fn close(&mut self) -> bool {
        self.state.let_go();
        (self.down, self.held, self.keys) = (false, None, false);
        std::mem::take(&mut self.unsaved)
    }

    /// A curve of points and bends. A double click on the line adds a point, on a point removes
    /// it; a secondary click removes a point or a bend; the keys move or remove the picked ones.
    pub fn points(
        &mut self,
        ui: &Ui,
        id: impl Into<Id>,
        model: &mut CurveModel<T>,
        at: Option<Place>,
        spec: PointSpec,
    ) -> Edited {
        let (id, old) = (id.into(), model.clone());
        let (at, mut input) = self.pointer(ui, id, at);
        let hit = at.map(|(pos, rect)| self.state.hit_test(model, rect, pos));
        let pressed = input.primary_pressed;
        input.escape &= self.state.is_dragging();
        input.primary_pressed &= input.double_click || !matches!(hit, None | Some(Hit::Ground));
        if pressed && !input.primary_pressed {
            self.state.selected.clear();
        }
        if pressed
            && input.double_click
            && let Some(Hit::Segment { x, y, .. }) = hit
        {
            model.insert(x, Some(y), spec.mode);
            self.state.selected.clear();
            input.double_click = false;
        }
        if let Some((_, rect)) = at {
            self.state.process_input(model, rect, &input);
        }
        self.picked(ui, id, model, hit, spec);
        self.end(*model != old)
    }

    /// A lane with everything: also a marquee, the pen, zoom and pan, and menus, which open where
    /// `state.menu_knot` and `state.menu_ground` say.
    pub fn lane(
        &mut self,
        ui: &Ui,
        id: impl Into<Id>,
        model: &mut CurveModel<T>,
        at: Option<Place>,
    ) -> Edited {
        let (id, old) = (id.into(), model.clone());
        let (at, input) = self.pointer(ui, id, at);
        let Some((_, rect)) = at else {
            return self.end(false);
        };
        let wheel = ui.wheel_over(id);
        let input = GestureInput {
            secondary_clicked: ui.clicked_with(id, Button::Secondary),
            middle_down: ui.active_with(id, Button::Middle),
            middle_clicked: ui.clicked_with(id, Button::Middle),
            wheel: Vec2::new(wheel.x, wheel.y),
            mods: ui.mods(),
            ..input
        };
        self.state.process_input(model, rect, &input);
        self.end(*model != old)
    }

    /// The primary button on the curve. A release or Escape also counts away from it, where the
    /// pointer was last.
    fn pointer(&mut self, ui: &Ui, id: Id, at: Option<Place>) -> (Option<Place>, GestureInput) {
        let down = ui.active(id) && ui.last_buttons().primary;
        let (pressed, released) = (down && !self.down, self.down && !down);
        self.down = down;
        let at = at.or(self.held);
        self.held = at.filter(|_| down);
        let input = GestureInput {
            pos: at.map(|(pos, _)| pos),
            hovered: ui.hovered(id),
            primary_down: down,
            primary_pressed: pressed,
            primary_released: released,
            double_click: pressed && ui.double_click(id),
            escape: ui.key_down(Key::Escape),
            ..GestureInput::default()
        };
        (at, input)
    }

    fn picked(
        &mut self,
        ui: &Ui,
        id: Id,
        model: &mut CurveModel<T>,
        hit: Option<Hit>,
        spec: PointSpec,
    ) {
        let [right, up] = spec.step;
        let selected = &mut self.state.selected;
        selected.retain(|&i| i < model.len());
        self.keys = ui.focused(id) && !selected.is_empty();
        if self.state.is_dragging() {
            return;
        }
        let selected = &mut self.state.selected;
        if ui.clicked_with(id, Button::Secondary) {
            match hit {
                Some(Hit::Knot(i)) if model.remove(i) => selected.clear(),
                Some(Hit::Segment { index, .. }) => {
                    if let Some(cycle) = spec.next_mode {
                        if let Some(k) = model.knots().get(index) {
                            let next = cycle(k.mode);
                            model.set_mode(index, next);
                        }
                    } else {
                        model.straighten(index);
                    }
                }
                _ => {}
            }
        }
        if !self.keys {
            return;
        }
        if ui.key_down(Key::Delete) || ui.key_down(Key::Backspace) {
            for i in std::mem::take(selected).into_iter().rev() {
                model.remove(i);
            }
            return;
        }
        let way =
            |to: Key, from: Key| f32::from(i8::from(ui.key_down(to)) - i8::from(ui.key_down(from)));
        let (dx, dy) = (
            right * way(Key::Right, Key::Left),
            up * way(Key::Up, Key::Down),
        );
        if dx != 0.0 || dy != 0.0 {
            let base = model.knots().to_vec();
            model.move_group(&base, selected, dx, dy);
        }
    }

    fn end(&mut self, changed: bool) -> Edited {
        self.unsaved |= changed;
        let save = self.unsaved && !self.state.is_dragging();
        self.unsaved &= !save;
        Edited { changed, save }
    }
}
