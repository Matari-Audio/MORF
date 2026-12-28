//! Runs a curve on a real element. Owns the pointer, the keys and when to save; draws nothing.

use morf::geometry::{Point, Rect, Vec2};
use morf::prelude::{Button, Id, Key, Ui};

use crate::model::{CurveModel, SegmentMode, Tag};
use crate::state::{CurveAction, CurveState, GestureInput, Hit};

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
    drag_unsaved: bool,
    direct_unsaved: bool,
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
            drag_unsaved: false,
            direct_unsaved: false,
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
        std::mem::take(&mut self.drag_unsaved) | std::mem::take(&mut self.direct_unsaved)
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
        let id = id.into();
        let (at, mut input) = self.pointer(ui, id, at);
        let secondary_clicked = ui.clicked_with(id, Button::Secondary);
        let needs_hit =
            input.hovered || self.state.is_dragging() || input.primary_pressed || secondary_clicked;
        let hit = if needs_hit {
            at.map(|(pos, rect)| self.state.hit_test(model, rect, pos))
        } else {
            None
        };
        let pressed = input.primary_pressed;
        input.escape &= self.state.is_dragging();
        input.primary_pressed &= input.double_click || !matches!(hit, None | Some(Hit::Ground));
        if pressed && !input.primary_pressed {
            self.state.selected.clear();
        }
        let mut direct_changed = false;
        let mut reuse_hit = hit;
        if pressed
            && input.double_click
            && let Some(Hit::Segment { x, y, .. }) = hit
        {
            if model.insert(x, Some(y), spec.mode).is_some() {
                direct_changed = true;
                reuse_hit = None;
            }
            self.state.selected.clear();
            input.double_click = false;
        }
        let consumed_escape = at.is_some() && input.escape && self.state.is_dragging();
        let action = if let Some((_, rect)) = at {
            self.state
                .process_input_with_hit(model, rect, &input, reuse_hit)
        } else {
            CurveAction::None
        };
        if consumed_escape {
            morf_kit::behavior::consume_escape(ui);
        }
        let post_hit = if direct_changed { None } else { hit };
        direct_changed |= self.picked(ui, id, model, post_hit, secondary_clicked, spec);
        self.finish(ui, action, direct_changed)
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
        let id = id.into();
        let (at, input) = self.pointer(ui, id, at);
        let Some((_, rect)) = at else {
            return self.finish(ui, CurveAction::None, false);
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
        let consumed_escape = input.escape
            && (self.state.is_dragging()
                || self.state.menu_knot.is_some()
                || self.state.menu_ground.is_some());
        let action = self.state.process_input(model, rect, &input);
        if consumed_escape {
            morf_kit::behavior::consume_escape(ui);
        }
        self.finish(ui, action, false)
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
            escape: morf_kit::behavior::unconsumed_escape(ui),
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
        secondary_clicked: bool,
        spec: PointSpec,
    ) -> bool {
        let [right, up] = spec.step;
        let selected = &mut self.state.selected;
        selected.retain(|&i| i < model.len());
        self.keys = ui.focused(id) && !selected.is_empty();
        if self.state.is_dragging() {
            return false;
        }
        let mut changed = false;
        let selected = &mut self.state.selected;
        if secondary_clicked {
            match hit {
                Some(Hit::Knot(i)) if model.remove(i) => {
                    selected.clear();
                    changed = true;
                }
                Some(Hit::Segment { index, .. }) => {
                    if let Some(cycle) = spec.next_mode {
                        if let Some(k) = model.knots().get(index) {
                            let next = cycle(k.mode);
                            changed |= model.set_mode(index, next);
                        }
                    } else {
                        changed |= model.straighten(index);
                    }
                }
                _ => {}
            }
        }
        if !self.keys {
            return changed;
        }
        if ui.key_down(Key::Delete) || ui.key_down(Key::Backspace) {
            for i in std::mem::take(selected).into_iter().rev() {
                changed |= model.remove(i);
            }
            return changed;
        }
        let way =
            |to: Key, from: Key| f32::from(i8::from(ui.key_down(to)) - i8::from(ui.key_down(from)));
        let (dx, dy) = (
            right * way(Key::Right, Key::Left),
            up * way(Key::Up, Key::Down),
        );
        if dx != 0.0 || dy != 0.0 {
            let base = model.knots().to_vec();
            changed |= model.move_group(&base, selected, dx, dy);
        }
        changed
    }

    fn finish(&mut self, ui: &Ui, action: CurveAction<T>, direct_changed: bool) -> Edited {
        self.direct_unsaved |= direct_changed;
        let (changed, commit_save) = match action {
            CurveAction::Cancel { .. } => {
                // Restored pre-drag model: consume Escape so enclosing modals stay open and clear
                // drag-origin unsaved so Escape never triggers a spurious save.
                if ui.key_down(Key::Escape) {
                    morf_kit::behavior::consume_escape(ui);
                }
                let restored_drag = std::mem::take(&mut self.drag_unsaved);
                (restored_drag || direct_changed, false)
            }
            CurveAction::Preview(_) => {
                self.drag_unsaved = true;
                (true, false)
            }
            CurveAction::Commit(_) => {
                self.drag_unsaved = false;
                (true, true)
            }
            CurveAction::None => {
                if !self.state.is_dragging() {
                    self.drag_unsaved = false;
                }
                (direct_changed, false)
            }
        };
        let save = if !self.state.is_dragging() {
            commit_save | std::mem::take(&mut self.direct_unsaved)
        } else {
            false
        };
        Edited { changed, save }
    }
}
