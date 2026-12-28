//! The gesture engine: hit-testing, selection and marquee, group drags, bends and skews, pen
//! strokes, zoom and pan at the pointer, and an exact way back on Escape.
//! [`crate::CurveSurface`] feeds it from a real element.

use morf::geometry::{Point, Rect, Vec2};
use morf::prelude::Mods;

use crate::model::{
    CurveEdit, CurveModel, Knot, MAX_SKEW, SegmentMode, Tag, bend_at, half_cosine, shape, unshape,
};
use crate::tools::{CurveTool, GridSpec, fit_pen_stroke};

const KNOT_HIT_PX: f32 = 10.5;
const SEGMENT_HIT_PX: f32 = 11.5;
const MIN_SEG_WIDTH_PX: f32 = 40.0;
const MIN_SEG_HEIGHT_PX: f32 = 60.0;
/// Horizontal pixel deadzone before direct 2D segment drag begins skewing, so casual vertical bends
/// stay centered at their initial skew.
const SEGMENT_SKEW_DEADZONE_PX: f32 = 10.0;
/// Fine-precision sensitivity multiplier when holding Shift while bending/skewing a segment.
const SEGMENT_FINE_SCALE: f32 = 0.25;
const MIN_VIEW_SPAN: f32 = 0.02;
const PEN_SIMPLIFY_TOL: f32 = 0.015;
const PEN_MIN_STEP_PX: f32 = 2.0;

/// Output event emitted by [`CurveState::process_input`] and [`crate::CurveSurface`].
#[derive(Debug, Clone, PartialEq)]
pub enum CurveAction<T = ()> {
    /// No mutation occurred this frame.
    None,
    /// Active drag mutated the model live; undo history should wait for [`Self::Commit`] or
    /// [`Self::Cancel`].
    Preview(CurveEdit<T>),
    /// A gesture or discrete transform completed; push onto undo history.
    Commit(CurveEdit<T>),
    /// An active gesture was cancelled (e.g. Escape) and `restored` was written back to the model.
    Cancel { restored: CurveModel<T> },
}

/// Normalized viewport window inside the curve editor (`x` in `0..=1`, `y` normalized `0..=1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlotView {
    /// Visible normalized horizontal range `[left, right]`.
    pub x: [f32; 2],
    /// Visible normalized vertical range `[bottom, top]`.
    pub y: [f32; 2],
}

impl Default for PlotView {
    fn default() -> Self {
        Self {
            x: [0.0, 1.0],
            y: [0.0, 1.0],
        }
    }
}

impl PlotView {
    /// Resets zoom and pan to the full domain.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Zooms the horizontal view around `anchor_x` by `factor` (`< 1` zooms in, `> 1` zooms out).
    pub fn zoom_x(&mut self, anchor_x: f32, factor: f32) {
        self.x = zoom_axis(self.x, anchor_x, factor);
    }

    /// Zooms the vertical view around `anchor_y` by `factor` (`< 1` zooms in, `> 1` zooms out).
    pub fn zoom_y(&mut self, anchor_y: f32, factor: f32) {
        self.y = zoom_axis(self.y, anchor_y, factor);
    }

    /// Pans the horizontal view by normalized delta `dx`.
    pub fn pan_x(&mut self, dx: f32) {
        self.x = pan_axis(self.x, dx);
    }

    /// Pans the vertical view by normalized delta `dy`.
    pub fn pan_y(&mut self, dy: f32) {
        self.y = pan_axis(self.y, dy);
    }

    /// Plot body rectangle below the optional top ruler.
    #[must_use]
    pub fn plot_rect(rect: Rect, ruler_h: f32) -> Rect {
        let rh = ruler_h.max(0.0).min(rect.h * 0.4);
        Rect {
            x: rect.x,
            y: rect.y + rh,
            w: rect.w.max(1.0),
            h: (rect.h - rh).max(1.0),
        }
    }

    /// Projects normalized data coordinates `(x, y)` (with `y` in `y_range`) into local widget
    /// pixels inside `(0..rect.w, 0..rect.h)`.
    #[must_use]
    pub fn to_px(self, x: f32, y: f32, rect: Rect, y_range: [f32; 2], ruler_h: f32) -> Point {
        let rh = ruler_h.max(0.0).min(rect.h * 0.4);
        let plot_h = (rect.h - rh).max(1.0);
        let x_span = (self.x[1] - self.x[0]).max(1e-6);
        let y_span = (self.y[1] - self.y[0]).max(1e-6);
        let (ylo, yhi) = y_bounds(y_range);
        let y_norm = (y - ylo) / (yhi - ylo);
        let px = ((x - self.x[0]) / x_span) * rect.w.max(1.0);
        let py = rh + (1.0 - (y_norm - self.y[0]) / y_span) * plot_h;
        Point::new(px, py)
    }

    /// Projects local widget pixels back into curve data coordinates `[x, y]`.
    #[must_use]
    pub fn from_px(self, p: Point, rect: Rect, y_range: [f32; 2], ruler_h: f32) -> [f32; 2] {
        let rh = ruler_h.max(0.0).min(rect.h * 0.4);
        let plot_h = (rect.h - rh).max(1.0);
        let x_span = (self.x[1] - self.x[0]).max(1e-6);
        let y_span = (self.y[1] - self.y[0]).max(1e-6);
        let (ylo, yhi) = y_bounds(y_range);
        let x = self.x[0] + (p.x / rect.w.max(1.0)) * x_span;
        let y_norm = self.y[0] + (1.0 - (p.y - rh) / plot_h) * y_span;
        let y = ylo + y_norm * (yhi - ylo);
        [x.clamp(0.0, 1.0), y.clamp(ylo, yhi)]
    }

    /// Whether a local pixel point sits inside the plot body.
    #[must_use]
    pub fn visible(self, p: Point, rect: Rect, ruler_h: f32) -> bool {
        let rh = ruler_h.max(0.0).min(rect.h * 0.4);
        p.x >= -1.0 && p.x <= rect.w + 1.0 && p.y >= rh - 1.0 && p.y <= rect.h + 1.0
    }
}

fn y_bounds(y_range: [f32; 2]) -> (f32, f32) {
    let lo = y_range[0];
    let hi = y_range[1];
    if hi > lo { (lo, hi) } else { (lo, lo + 1.0) }
}

fn zoom_axis(range: [f32; 2], about: f32, scale: f32) -> [f32; 2] {
    let cur = (range[1] - range[0]).max(MIN_VIEW_SPAN);
    let width = (cur * scale).clamp(MIN_VIEW_SPAN, 1.0);
    let part = ((about - range[0]) / cur).clamp(0.0, 1.0);
    let left = (about - width * part).clamp(0.0, 1.0 - width);
    [left, left + width]
}

fn pan_axis(range: [f32; 2], by: f32) -> [f32; 2] {
    let span = (range[1] - range[0]).clamp(MIN_VIEW_SPAN, 1.0);
    let left = (range[0] + by).clamp(0.0, 1.0 - span);
    [left, left + span]
}

/// Result of hit-testing a local pixel position against the curve plot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hit {
    Ground,
    Ruler,
    Knot(usize),
    Segment {
        index: usize,
        closest: Point,
        x: f32,
        y: f32,
    },
}

/// Normalized input snapshot consumed by [`CurveState::process_input`].
///
/// Apart from [`morf::Ui`], so a recorded trace runs the same state machine.
#[derive(Debug, Clone, Default)]
pub struct GestureInput {
    /// Local pointer position inside the editor rect, when present.
    pub pos: Option<Point>,
    /// Whether the pointer is currently hovering the editor.
    pub hovered: bool,
    /// Primary mouse button is held down.
    pub primary_down: bool,
    /// Primary mouse button transitioned down on this frame.
    pub primary_pressed: bool,
    /// Primary mouse button transitioned up on this frame.
    pub primary_released: bool,
    /// Secondary button clicked on this frame.
    pub secondary_clicked: bool,
    /// Middle mouse button is held down.
    pub middle_down: bool,
    /// Middle mouse button clicked on this frame without dragging.
    pub middle_clicked: bool,
    /// Primary double-click occurred on this frame.
    pub double_click: bool,
    /// Wheel scroll delta in logical px.
    pub wheel: Vec2,
    /// Active keyboard modifiers.
    pub mods: Mods,
    /// Escape pressed this frame.
    pub escape: bool,
}

enum Grab<T> {
    Ignore,
    Points {
        before: CurveModel<T>,
        base_knots: Vec<Knot<T>>,
        anchor_idx: usize,
        anchor_data: [f32; 2],
        picked: Vec<usize>,
        changed: bool,
        label: &'static str,
    },
    Segment {
        before: CurveModel<T>,
        index: usize,
        anchor_px: Point,
        start_knots: Vec<Knot<T>>,
        start_tension: f32,
        start_skew: f32,
        slope_sign: f32,
        changed: bool,
    },
    Marquee {
        start: Point,
        kept: Vec<usize>,
        prev_selected: Vec<usize>,
    },
    Pen {
        before: CurveModel<T>,
        samples: Vec<[f32; 2]>,
        last_px: Point,
        changed: bool,
    },
}

/// Persistent UI interaction state for a single [`crate::CurveSurface`] instance.
pub struct CurveState<T = ()> {
    /// Active zoom/pan window.
    pub view: PlotView,
    /// Active editing tool.
    pub tool: CurveTool,
    /// Grid division and snap settings.
    pub grid: GridSpec,
    /// Sorted indices of currently selected knots.
    pub selected: Vec<usize>,
    /// Hovered knot index, if any.
    pub hot_knot: Option<usize>,
    /// Hovered segment index and closest curve point in local px, if any.
    pub hot_segment: Option<(usize, Point)>,
    /// Active marquee drag rectangle in local px (`(start, current)`).
    pub marquee: Option<(Point, Point)>,
    /// Context menu target knot, if opened via secondary click.
    pub menu_knot: Option<usize>,
    /// Context menu anchor in local px when right-clicking empty ground.
    pub menu_ground: Option<Point>,
    /// Height of the top ruler strip in logical px (`0.0` hides the ruler).
    pub ruler_height: f32,
    /// Optional neutral Y value used when double-clicking a pinned endpoint. When `None`,
    /// defaults to `0.0` clamped to `model.constraints().y_range`.
    pub endpoint_default_y: Option<f32>,
    grab: Option<Grab<T>>,
    middle: Option<(Point, PlotView, bool)>,
    middle_ignore: bool,
}

impl<T: Tag> std::fmt::Debug for CurveState<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurveState")
            .field("tool", &self.tool)
            .field("selected", &self.selected)
            .field("dragging", &self.grab.is_some())
            .finish_non_exhaustive()
    }
}

impl<T: Tag> Default for CurveState<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Tag> CurveState<T> {
    /// Creates a new curve editor state with default grid, `Points` tool, and full view.
    #[must_use]
    pub fn new() -> Self {
        Self {
            view: PlotView::default(),
            tool: CurveTool::Points,
            grid: GridSpec::default(),
            selected: Vec::new(),
            hot_knot: None,
            hot_segment: None,
            marquee: None,
            menu_knot: None,
            menu_ground: None,
            ruler_height: 20.0,
            endpoint_default_y: None,
            grab: None,
            middle: None,
            middle_ignore: false,
        }
    }

    /// Whether a pointer drag gesture is currently active.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// Drops the gesture and what it marked, and leaves the model as it is.
    pub(crate) fn let_go(&mut self) {
        (self.grab, self.middle, self.middle_ignore) = (None, None, false);
        (self.marquee, self.hot_knot, self.hot_segment) = (None, None, None);
        self.selected.clear();
        self.clear_menus();
    }

    /// Hit-tests local pixel `pos` against the ruler, knots, curve segments, or ground.
    #[must_use]
    pub fn hit_test(&self, model: &CurveModel<T>, rect: Rect, pos: Point) -> Hit {
        if self.ruler_height > 0.0 && pos.y < self.ruler_height {
            return Hit::Ruler;
        }
        let y_range = model.constraints().y_range;
        if let Some((idx, _)) = model
            .knots()
            .iter()
            .enumerate()
            .filter_map(|(i, k)| {
                let p = self.view.to_px(k.x, k.y, rect, y_range, self.ruler_height);
                self.view
                    .visible(p, rect, self.ruler_height)
                    .then(|| (i, (p.x - pos.x).hypot(p.y - pos.y)))
            })
            .filter(|(_, d)| *d <= KNOT_HIT_PX)
            .min_by(|a, b| a.1.total_cmp(&b.1))
        {
            return Hit::Knot(idx);
        }

        if model.len() < 2 {
            return Hit::Ground;
        }

        let [vx0, vx1] = self.view.x;
        let knots = model.knots();
        let mut best: Option<morf_kit::CurveHit> = None;
        let to_px = |x: f32, y: f32| self.view.to_px(x, y, rect, y_range, self.ruler_height);
        for (seg_idx, pair) in knots.windows(2).enumerate() {
            let x0 = pair[0].x.max(vx0);
            let x1 = pair[1].x.min(vx1);
            if x1 < x0 {
                continue;
            }
            let pa = to_px(x0, pair[0].y);
            let pb = to_px(x1, pair[1].y);
            let px_lo = pa.x.min(pb.x);
            let px_hi = pa.x.max(pb.x);
            if pos.x < px_lo - SEGMENT_HIT_PX || pos.x > px_hi + SEGMENT_HIT_PX {
                continue;
            }
            let (xa, xb) = if px_hi - px_lo > 2.6 * SEGMENT_HIT_PX {
                let lo_px = (pos.x - 1.3 * SEGMENT_HIT_PX).max(px_lo);
                let hi_px = (pos.x + 1.3 * SEGMENT_HIT_PX).min(px_hi);
                let u0 =
                    self.view
                        .from_px(Point::new(lo_px, pos.y), rect, y_range, self.ruler_height)[0]
                        .clamp(x0, x1);
                let u1 =
                    self.view
                        .from_px(Point::new(hi_px, pos.y), rect, y_range, self.ruler_height)[0]
                        .clamp(u0, x1);
                (u0, u1)
            } else {
                (x0, x1)
            };
            let radius = best.map_or(SEGMENT_HIT_PX, |b| b.distance);
            if let Some(hit) = morf_kit::closest_on_segment(
                seg_idx,
                xa,
                xb,
                xa,
                xb,
                48,
                |w| w,
                |x| model.eval(x),
                to_px,
                pos,
                radius,
            ) && best.is_none_or(|b| hit.distance < b.distance)
            {
                best = Some(hit);
            }
        }
        let mut test_shelf = |seg_idx: usize, x0: f32, x1: f32, y: f32| {
            if x1 <= x0 {
                return;
            }
            let pa = to_px(x0, y);
            let pb = to_px(x1, y);
            let cx = pos.x.clamp(pa.x.min(pb.x), pa.x.max(pb.x));
            let distance = (cx - pos.x).hypot(pa.y - pos.y);
            let radius = best.map_or(SEGMENT_HIT_PX, |b| b.distance);
            if distance <= radius && best.is_none_or(|b| distance < b.distance) {
                let x = self
                    .view
                    .from_px(Point::new(cx, pa.y), rect, y_range, self.ruler_height)[0]
                    .clamp(x0, x1);
                best = Some(morf_kit::CurveHit {
                    segment: seg_idx,
                    x,
                    y,
                    closest: Point::new(cx, pa.y),
                    distance,
                });
            }
        };
        let clamp_vx0 = vx0.clamp(0.0, 1.0);
        let clamp_vx1 = vx1.clamp(0.0, 1.0);
        test_shelf(0, clamp_vx0, knots[0].x.min(clamp_vx1), knots[0].y);
        let last = knots.len() - 1;
        test_shelf(
            knots.len() - 2,
            knots[last].x.max(clamp_vx0),
            clamp_vx1,
            knots[last].y,
        );
        if let Some(hit) = best {
            Hit::Segment {
                index: hit.segment,
                closest: hit.closest,
                x: hit.x,
                y: hit.y,
            }
        } else {
            Hit::Ground
        }
    }

    /// Cancels any active drag or pan/zoom and restores the exact pre-drag [`CurveModel<T>`].
    pub fn cancel_active(&mut self, model: &mut CurveModel<T>) -> CurveAction<T> {
        self.marquee = None;
        if let Some((_, base_view, _)) = self.middle.take() {
            self.view = base_view;
            self.middle_ignore = true;
        }
        let Some(grab) = self.grab.take() else {
            return CurveAction::None;
        };
        let restored = match grab {
            Grab::Points { before, .. }
            | Grab::Segment { before, .. }
            | Grab::Pen { before, .. } => {
                *model = before.clone();
                Some(before)
            }
            Grab::Marquee { prev_selected, .. } => {
                self.selected = prev_selected;
                None
            }
            Grab::Ignore => None,
        };
        self.selected.retain(|&i| i < model.len());
        restored.map_or(CurveAction::None, |restored| CurveAction::Cancel {
            restored,
        })
    }

    /// Processes one frame of pointer/key input and updates `model` and `self`.
    pub fn process_input(
        &mut self,
        model: &mut CurveModel<T>,
        rect: Rect,
        input: &GestureInput,
    ) -> CurveAction<T> {
        self.process_input_with_hit(model, rect, input, None)
    }

    /// Like [`Self::process_input`], reusing a precomputed [`Hit`] when the caller already
    /// hit-tested the same `(model, rect, pos)` this frame.
    pub(crate) fn process_input_with_hit(
        &mut self,
        model: &mut CurveModel<T>,
        rect: Rect,
        input: &GestureInput,
        precomputed_hit: Option<Hit>,
    ) -> CurveAction<T> {
        let y_range = model.constraints().y_range;

        if input.escape {
            if self.grab.is_some() || self.middle.is_some() {
                let action = self.cancel_active(model);
                if input.primary_down {
                    self.grab = Some(Grab::Ignore);
                }
                if !input.middle_down {
                    self.middle_ignore = false;
                }
                return action;
            }
            self.clear_menus();
            self.selected.clear();
            return CurveAction::None;
        }

        let pos = input.pos.unwrap_or(Point::new(-1000.0, -1000.0));
        let data_at = self.view.from_px(pos, rect, y_range, self.ruler_height);
        let hit = if let Some(h) = precomputed_hit {
            h
        } else if input.hovered || self.grab.is_some() {
            self.hit_test(model, rect, pos)
        } else {
            Hit::Ground
        };

        self.hot_knot = match hit {
            Hit::Knot(i) => Some(i),
            _ => None,
        };
        self.hot_segment = match hit {
            Hit::Segment { index, closest, .. } => Some((index, closest)),
            _ => None,
        };

        // Middle-button zoom/pan around cursor.
        if input.middle_down && !self.middle_ignore && (input.hovered || self.middle.is_some()) {
            let (start, base, moved) = self.middle.get_or_insert((pos, self.view, false));
            let (start, base) = (*start, *base);
            *moved |= (pos.x - start.x).hypot(pos.y - start.y) >= 4.0;
            let anchor = base.from_px(start, rect, y_range, self.ruler_height);
            let anchor_y_norm = norm_in(anchor[1], y_range);
            let dx = pos.x - start.x;
            let dy = pos.y - start.y;
            let scale = (dy * 0.008).exp();
            if input.mods.shift {
                self.view.y = zoom_axis(base.y, anchor_y_norm, scale);
                let span_x = base.x[1] - base.x[0];
                if span_x < 1.0 - 1e-5 {
                    self.view.x = pan_axis(base.x, -dx / rect.w.max(1.0) * span_x);
                }
            } else {
                let zoomed = zoom_axis(base.x, anchor[0], scale);
                let span_x = zoomed[1] - zoomed[0];
                self.view.x = if span_x < 1.0 - 1e-5 {
                    pan_axis(zoomed, -dx / rect.w.max(1.0) * span_x)
                } else {
                    zoomed
                };
            }
        } else if !input.middle_down {
            let moved = self.middle.take().is_some_and(|(_, _, m)| m);
            if input.middle_clicked && !moved && !self.middle_ignore {
                self.view.reset();
            }
            self.middle_ignore = false;
        }

        // Wheel: bend over knot/segment, or cursor-anchored zoom/pan over ground.
        if (input.wheel.x != 0.0 || input.wheel.y != 0.0) && input.hovered {
            let horizontal = input.wheel.x.abs() > input.wheel.y.abs();
            let along = if horizontal {
                input.wheel.x
            } else {
                input.wheel.y
            };
            let lean = input.mods.command() || input.mods.alt;
            let delta = (-along * 0.004).clamp(-0.25, 0.25);
            match hit {
                Hit::Segment { index, .. } if !input.mods.shift => {
                    if !is_bendable(model.knots()[index].mode) {
                        return CurveAction::None;
                    }
                    let before = model.clone();
                    let ok = if lean {
                        model.set_skew(index, model.knots()[index].skew + delta)
                    } else {
                        let sgn = seg_sign(model.knots(), index);
                        bend_seg(model, index, model.knots()[index].tension - sgn * delta)
                    };
                    if ok {
                        let label = if lean { "Skew segment" } else { "Bend segment" };
                        return commit_edit(before, model, label);
                    }
                }
                Hit::Knot(i) if !input.mods.shift => {
                    let before = model.clone();
                    let mut ok = false;
                    let last_seg = model.len().saturating_sub(1);
                    for j in i.saturating_sub(1)..(i + 1).min(last_seg) {
                        if !is_bendable(model.knots()[j].mode) {
                            continue;
                        }
                        if lean {
                            let d = if j < i { delta } else { -delta };
                            ok |= model.set_skew(j, model.knots()[j].skew + d);
                        } else {
                            let sgn = seg_sign(model.knots(), j);
                            ok |= bend_seg(model, j, model.knots()[j].tension - sgn * delta);
                        }
                    }
                    if ok {
                        return commit_edit(before, model, "Bend knot segments");
                    }
                }
                _ if input.mods.shift => {
                    self.view
                        .zoom_y(norm_in(data_at[1], y_range), (along * 0.003).exp());
                }
                _ if horizontal => {
                    let span = self.view.x[1] - self.view.x[0];
                    self.view.pan_x(input.wheel.x * span / rect.w.max(1.0));
                }
                _ => {
                    self.view.zoom_x(data_at[0], (along * 0.003).exp());
                }
            }
        }

        // Secondary-click context menu anchor.
        if input.secondary_clicked {
            match hit {
                Hit::Knot(i) => {
                    toggle_select(&mut self.selected, i, input.mods.shift);
                    self.menu_knot = Some(i);
                    self.menu_ground = None;
                }
                Hit::Segment { .. } => {
                    self.menu_knot = None;
                    self.menu_ground = None;
                }
                Hit::Ground | Hit::Ruler => {
                    self.menu_knot = None;
                    self.menu_ground = Some(pos);
                }
            }
        }

        // Primary press begins a grab.
        if input.primary_pressed && self.grab.is_none() {
            self.clear_menus();

            if input.double_click {
                return self.handle_double_click(model, hit, data_at, input.mods);
            }

            self.grab = Some(match self.tool {
                CurveTool::Points => match hit {
                    Hit::Knot(i) => {
                        toggle_select(&mut self.selected, i, input.mods.shift);
                        let picked = self.selected.clone();
                        Grab::Points {
                            before: model.clone(),
                            base_knots: model.knots().to_vec(),
                            anchor_idx: i,
                            anchor_data: data_at,
                            picked,
                            changed: false,
                            label: "Move knots",
                        }
                    }
                    Hit::Segment { index, .. } => {
                        let k = model.knots()[index];
                        let dy = model.knots().get(index + 1).map_or(0.0, |n| n.y - k.y);
                        Grab::Segment {
                            before: model.clone(),
                            index,
                            anchor_px: pos,
                            start_knots: model.knots().to_vec(),
                            start_tension: k.tension,
                            start_skew: k.skew,
                            slope_sign: if dy.abs() < 1e-5 { 1.0 } else { dy.signum() },
                            changed: false,
                        }
                    }
                    Hit::Ground => {
                        let prev_selected = self.selected.clone();
                        let kept = if input.mods.shift {
                            self.selected.clone()
                        } else {
                            self.selected.clear();
                            Vec::new()
                        };
                        Grab::Marquee {
                            start: pos,
                            kept,
                            prev_selected,
                        }
                    }
                    Hit::Ruler => Grab::Ignore,
                },
                CurveTool::Pen => match hit {
                    Hit::Ruler => Grab::Ignore,
                    _ => {
                        let before = model.clone();
                        let samples = vec![data_at];
                        Grab::Pen {
                            before,
                            samples,
                            last_px: pos,
                            changed: false,
                        }
                    }
                },
            });
        }

        // Active drag update.
        let mut preview_edit: Option<CurveEdit<T>> = None;
        if input.primary_down || input.primary_pressed {
            let bypass_snap = input.mods.command() || input.mods.alt;
            match &mut self.grab {
                Some(Grab::Points {
                    before,
                    base_knots,
                    anchor_idx,
                    anchor_data,
                    picked,
                    changed,
                    label,
                }) => {
                    let Some(base_anchor) = base_knots.get(*anchor_idx).copied() else {
                        return CurveAction::None;
                    };
                    let dx = data_at[0] - anchor_data[0];
                    let dy = data_at[1] - anchor_data[1];
                    let target = self.grid.snap(
                        [base_anchor.x + dx, base_anchor.y + dy],
                        y_range,
                        bypass_snap,
                    );
                    let snapped_dx = target[0] - base_anchor.x;
                    let snapped_dy = target[1] - base_anchor.y;
                    let moved = model.move_group(base_knots, picked, snapped_dx, snapped_dy);
                    if moved {
                        *changed = true;
                        preview_edit = Some(make_edit(before, model, label));
                    }
                }
                Some(Grab::Segment {
                    before,
                    index,
                    anchor_px,
                    start_knots,
                    start_tension,
                    start_skew,
                    slope_sign,
                    changed,
                }) => {
                    let j = *index;
                    let travel = Point::new(pos.x - anchor_px.x, pos.y - anchor_px.y);
                    let flat_seg = j + 1 < start_knots.len()
                        && (start_knots[j].y - start_knots[j + 1].y).abs() < 1e-4;
                    let skew_lock = input.mods.command() || input.mods.alt;
                    let updated = if input.mods.shift && flat_seg {
                        let base_y0 =
                            self.view
                                .from_px(*anchor_px, rect, y_range, self.ruler_height)[1];
                        let dy = data_at[1] - base_y0;
                        model.move_group(start_knots, &[j, j + 1], 0.0, dy)
                    } else if !is_bendable(model.knots()[j].mode) {
                        false
                    } else {
                        let scale = if input.mods.shift {
                            SEGMENT_FINE_SCALE
                        } else {
                            1.0
                        };
                        let k0 = &start_knots[j];
                        let k1 = &start_knots[(j + 1).min(start_knots.len() - 1)];
                        let p0 = self
                            .view
                            .to_px(k0.x, k0.y, rect, y_range, self.ruler_height);
                        let p1 = self
                            .view
                            .to_px(k1.x, k1.y, rect, y_range, self.ruler_height);
                        let seg_w = (p1.x - p0.x).abs().max(MIN_SEG_WIDTH_PX);
                        let seg_h = (p1.y - p0.y).abs().max(MIN_SEG_HEIGHT_PX);
                        let u_half0 = shape(0.5, *start_skew);
                        let mut ok = false;
                        if skew_lock {
                            // Pure-skew lock: preserve vertical bend and track the curve's visual
                            // horizontal midpoint 1:1 with the cursor across the segment width.
                            ok |= bend_seg(model, j, *start_tension);
                            let next_s = if travel.x.abs() < 1e-6 {
                                *start_skew
                            } else {
                                let u_half =
                                    (u_half0 + (travel.x * scale) / seg_w).clamp(0.02, 0.98);
                                bend_at(0.5, u_half).clamp(-MAX_SKEW, MAX_SKEW)
                            };
                            ok |= skew_seg(model, j, next_s);
                        } else {
                            // 1:1 cursor-following vertical bend at the grabbed phase along the
                            // segment, independent of horizontal skew so neither axis fights the
                            // other.
                            let next_t = if travel.y.abs() < 1e-6 {
                                *start_tension
                            } else {
                                let u_grab = if (p1.x - p0.x).abs() > 1.0 {
                                    ((anchor_px.x - p0.x) / (p1.x - p0.x)).clamp(0.15, 0.85)
                                } else {
                                    0.5
                                };
                                let u_s0 = if start_skew.abs() < 1e-6 {
                                    u_grab
                                } else {
                                    unshape(u_grab, *start_skew)
                                };
                                let mode = k0.mode;
                                let v0 = match mode {
                                    SegmentMode::SCurve => half_cosine(u_s0, *start_tension),
                                    _ => shape(u_s0, *start_tension),
                                };
                                let dy_sign = if (p1.y - p0.y).abs() > 1e-3 {
                                    (p1.y - p0.y).signum()
                                } else if *slope_sign == 0.0 {
                                    -1.0
                                } else {
                                    -*slope_sign
                                };
                                let v_target = (v0 + (travel.y * scale) / (seg_h * dy_sign))
                                    .clamp(0.005, 0.995);
                                match mode {
                                    SegmentMode::SCurve => {
                                        let phase =
                                            ((1.0 - 2.0 * v_target).clamp(-1.0, 1.0).acos()
                                                / std::f32::consts::PI)
                                                .clamp(0.002, 0.998);
                                        bend_at(u_s0, phase)
                                    }
                                    _ => bend_at(u_s0, v_target),
                                }
                            };
                            ok |= bend_seg(model, j, next_t);

                            let eff_dx = if travel.x.abs() <= SEGMENT_SKEW_DEADZONE_PX {
                                0.0
                            } else {
                                travel.x - travel.x.signum() * SEGMENT_SKEW_DEADZONE_PX
                            };
                            let next_s = if eff_dx.abs() < 1e-6 {
                                *start_skew
                            } else {
                                let u_half = (u_half0 + (eff_dx * scale) / seg_w).clamp(0.02, 0.98);
                                bend_at(0.5, u_half).clamp(-MAX_SKEW, MAX_SKEW)
                            };
                            ok |= skew_seg(model, j, next_s);
                        }
                        ok
                    };
                    if updated {
                        *changed = true;
                        let lbl = if input.mods.shift && flat_seg {
                            "Move segment"
                        } else if skew_lock {
                            "Skew segment"
                        } else {
                            "Bend segment"
                        };
                        preview_edit = Some(make_edit(before, model, lbl));
                    }
                }
                Some(Grab::Marquee { start, kept, .. }) => {
                    self.marquee = Some((*start, pos));
                    self.selected.clone_from(kept);
                    let (xr, yr) = (
                        start.x.min(pos.x)..=start.x.max(pos.x),
                        start.y.min(pos.y)..=start.y.max(pos.y),
                    );
                    for (i, k) in model.knots().iter().enumerate() {
                        let kp = self.view.to_px(k.x, k.y, rect, y_range, self.ruler_height);
                        if xr.contains(&kp.x)
                            && yr.contains(&kp.y)
                            && let Err(slot) = self.selected.binary_search(&i)
                        {
                            self.selected.insert(slot, i);
                        }
                    }
                }
                Some(Grab::Pen {
                    before,
                    samples,
                    last_px,
                    changed,
                }) => {
                    if (pos.x - last_px.x).hypot(pos.y - last_px.y) >= PEN_MIN_STEP_PX {
                        samples.push(data_at);
                        *last_px = pos;
                        *model = fit_pen_stroke(before, samples, PEN_SIMPLIFY_TOL);
                        *changed = true;
                        preview_edit = Some(make_edit(before, model, "Draw curve"));
                    }
                }
                Some(Grab::Ignore) | None => {}
            }
        }

        // Release commits any changed drag as a single atomic CurveEdit.
        if (input.primary_released || (!input.primary_down && !input.primary_pressed))
            && let Some(grab) = self.grab.take()
        {
            self.marquee = None;
            let mut out = (None, "");
            match grab {
                Grab::Points {
                    before,
                    changed,
                    label,
                    ..
                } => out = (changed.then_some(before), label),
                Grab::Segment {
                    before, changed, ..
                } => out = (changed.then_some(before), "Bend segment"),
                Grab::Pen {
                    before, changed, ..
                } => out = (changed.then_some(before), "Draw curve"),
                Grab::Marquee { .. } | Grab::Ignore => {}
            }
            let (commit_info, label) = out;
            if let Some(before) = commit_info
                && *model != before
            {
                return CurveAction::Commit(CurveEdit {
                    before,
                    after: model.clone(),
                    label,
                });
            }
            return CurveAction::None;
        }

        preview_edit.map_or(CurveAction::None, CurveAction::Preview)
    }

    fn handle_double_click(
        &mut self,
        model: &mut CurveModel<T>,
        hit: Hit,
        data_at: [f32; 2],
        mods: Mods,
    ) -> CurveAction<T> {
        let bypass = mods.command() || mods.alt;
        match hit {
            Hit::Knot(i) => {
                let before = model.clone();
                self.grab = Some(Grab::Ignore);
                if model.remove(i) {
                    self.selected.clear();
                    CurveAction::Commit(CurveEdit {
                        before,
                        after: model.clone(),
                        label: "Delete knot",
                    })
                } else if model.constraints().pinned_endpoints
                    && (i == 0 || i + 1 == model.len())
                    && let Some(knot) = model.knots().get(i).copied()
                {
                    let target_y = model
                        .constraints()
                        .clamp_y(self.endpoint_default_y.unwrap_or(0.0));
                    if model.move_knot(i, knot.x, target_y) {
                        self.selected = vec![i];
                        CurveAction::Commit(CurveEdit {
                            before,
                            after: model.clone(),
                            label: "Reset endpoint",
                        })
                    } else {
                        CurveAction::None
                    }
                } else {
                    CurveAction::None
                }
            }
            Hit::Segment { index, .. } => {
                let before = model.clone();
                self.grab = Some(Grab::Ignore);
                if model.straighten(index) {
                    CurveAction::Commit(CurveEdit {
                        before,
                        after: model.clone(),
                        label: "Straighten segment",
                    })
                } else {
                    CurveAction::None
                }
            }
            Hit::Ground => {
                let before = model.clone();
                let pt = self.grid.snap(data_at, model.constraints().y_range, bypass);
                if let Some(idx) = model.insert(pt[0], Some(pt[1]), SegmentMode::Spline) {
                    self.selected = vec![idx];
                    self.grab = Some(Grab::Points {
                        before: before.clone(),
                        base_knots: model.knots().to_vec(),
                        anchor_idx: idx,
                        anchor_data: pt,
                        picked: vec![idx],
                        changed: true,
                        label: "Add knot",
                    });
                    CurveAction::Preview(CurveEdit {
                        before,
                        after: model.clone(),
                        label: "Add knot",
                    })
                } else {
                    self.grab = Some(Grab::Ignore);
                    CurveAction::None
                }
            }
            Hit::Ruler => {
                self.view.reset();
                self.grab = Some(Grab::Ignore);
                CurveAction::None
            }
        }
    }
}

fn toggle_select(selected: &mut Vec<usize>, idx: usize, additive: bool) {
    match selected.binary_search(&idx) {
        Ok(slot) if additive => {
            selected.remove(slot);
        }
        Ok(_) => {}
        Err(slot) if additive => selected.insert(slot, idx),
        Err(_) => *selected = vec![idx],
    }
}

fn norm_in(v: f32, range: [f32; 2]) -> f32 {
    let (lo, hi) = y_bounds(range);
    ((v - lo) / (hi - lo)).clamp(0.0, 1.0)
}

fn is_bendable(mode: SegmentMode) -> bool {
    matches!(
        mode,
        SegmentMode::Linear | SegmentMode::Smooth | SegmentMode::Spline | SegmentMode::SCurve
    )
}

fn seg_sign<T: Tag>(knots: &[Knot<T>], j: usize) -> f32 {
    let dy = knots.get(j + 1).map_or(0.0, |k| k.y - knots[j].y);
    if dy.abs() < 1e-5 { 1.0 } else { dy.signum() }
}

fn bend_seg<T: Tag>(model: &mut CurveModel<T>, j: usize, next_t: f32) -> bool {
    let promoted = model.knots()[j].mode == SegmentMode::Linear
        && next_t.is_finite()
        && next_t.abs() > 1e-5
        && model.set_mode(j, SegmentMode::Smooth);
    model.set_tension(j, next_t) || promoted
}

fn skew_seg<T: Tag>(model: &mut CurveModel<T>, j: usize, next_s: f32) -> bool {
    let promoted = model.knots()[j].mode == SegmentMode::Linear
        && next_s.is_finite()
        && next_s.abs() > 1e-5
        && model.set_mode(j, SegmentMode::Smooth);
    model.set_skew(j, next_s) || promoted
}

fn make_edit<T: Tag>(
    before: &CurveModel<T>,
    model: &CurveModel<T>,
    label: &'static str,
) -> CurveEdit<T> {
    CurveEdit {
        before: before.clone(),
        after: model.clone(),
        label,
    }
}

fn commit_edit<T: Tag>(
    before: CurveModel<T>,
    model: &CurveModel<T>,
    label: &'static str,
) -> CurveAction<T> {
    CurveAction::Commit(make_edit(&before, model, label))
}

impl<T: Tag> CurveState<T> {
    fn clear_menus(&mut self) {
        self.menu_knot = None;
        self.menu_ground = None;
    }
}
