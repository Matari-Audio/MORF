//! Interactive gesture engine for [`crate::curve_editor`] and headless trace tests.
//!
//! Owns hit-testing, selection/marquee, multi-knot group drag, segment tension bend & skew,
//! pointer-following bends, freehand pen strokes, cell brush & step painting, cursor-anchored
//! wheel zoom/pan, copy/paste, and exact pre-drag rollback on Escape cancel.

use morf::geometry::{Point, Rect, Vec2};
use morf::prelude::Mods;

use crate::model::{
    CurveEdit, CurveModel, CurveParseError, Knot, MAX_SKEW, SegmentMode, bend_to_tension,
    tension_to_bend,
};
use crate::tools::{BrushShape, CurveTool, GridSpec, SnapGuides, fit_pen_stroke, paint_cells};

const KNOT_HIT_PX: f32 = 10.5;
const SEGMENT_HIT_PX: f32 = 11.5;
const SEGMENT_THROW_PX: f32 = 160.0;
const MIN_VIEW_SPAN: f32 = 0.02;
const PEN_SIMPLIFY_TOL: f32 = 0.015;
const PEN_MIN_STEP_PX: f32 = 2.0;

/// Output event emitted by [`CurveState::process_input`] and [`crate::curve_editor`].
#[derive(Debug, Clone, PartialEq)]
pub enum CurveAction {
    /// No mutation occurred this frame.
    None,
    /// Active drag mutated the model live; undo history should wait for [`Self::Commit`] or
    /// [`Self::Cancel`].
    Preview(CurveEdit),
    /// A gesture or discrete transform completed; push onto undo history.
    Commit(CurveEdit),
    /// An active gesture was cancelled (e.g. Escape) and `restored` was written back to the model.
    Cancel { restored: CurveModel },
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
/// Decoupling input from [`morf::Ui`] allows both the view builder and deterministic recorded
/// gesture-trace tests to run the exact same state machine.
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
    /// Delete or Backspace pressed this frame.
    pub delete: bool,
    /// Select-all shortcut (`Ctrl/Cmd+A`) pressed this frame.
    pub select_all: bool,
    /// Copy shortcut (`Ctrl/Cmd+C`) pressed this frame.
    pub copy: bool,
    /// Paste text supplied by `Ctrl/Cmd+V` this frame.
    pub paste: Option<String>,
}

enum Grab {
    Ignore,
    Points {
        before: CurveModel,
        base_knots: Vec<Knot>,
        anchor_idx: usize,
        anchor_data: [f32; 2],
        picked: Vec<usize>,
        changed: bool,
        label: &'static str,
    },
    Segment {
        before: CurveModel,
        index: usize,
        anchor_px: Point,
        start_knots: Vec<Knot>,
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
        before: CurveModel,
        samples: Vec<[f32; 2]>,
        last_px: Point,
        changed: bool,
    },
    Paint {
        before: CurveModel,
        shape: BrushShape,
        cells: Vec<Option<(BrushShape, f32, u64)>>,
        seed_base: u64,
        changed: bool,
    },
}

/// Persistent UI interaction state for a single [`crate::curve_editor`] instance.
pub struct CurveState {
    /// Active zoom/pan window.
    pub view: PlotView,
    /// Active editing tool.
    pub tool: CurveTool,
    /// Selected cell brush shape (used when `tool == CurveTool::Brush`).
    pub brush: BrushShape,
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
    /// Snap guide lines active ONLY during an active snapping drag.
    pub snap_guides: SnapGuides,
    /// Context menu target knot, if opened via secondary click.
    pub menu_knot: Option<usize>,
    /// Context menu target segment, if opened via secondary click.
    pub menu_segment: Option<usize>,
    /// Context menu anchor in local px when right-clicking empty ground.
    pub menu_ground: Option<Point>,
    /// Most recent serialized curve copied via [`Self::copy`].
    pub clipboard: Option<String>,
    /// Height of the top ruler strip in logical px (`0.0` hides the ruler).
    pub ruler_height: f32,
    /// Pointer-following bend mode (drag vertically so segment passes directly through pointer).
    pub pointer_follow_bend: bool,
    /// Douglas-Peucker simplification tolerance for the freehand `Pen` tool.
    pub pen_tolerance: f32,
    grab: Option<Grab>,
    middle: Option<(Point, PlotView, bool)>,
    middle_ignore: bool,
    stroke_counter: u64,
}

impl std::fmt::Debug for CurveState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurveState")
            .field("tool", &self.tool)
            .field("selected", &self.selected)
            .field("dragging", &self.grab.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for CurveState {
    fn default() -> Self {
        Self::new()
    }
}

impl CurveState {
    /// Creates a new curve editor state with default grid, `Points` tool, and full view.
    #[must_use]
    pub fn new() -> Self {
        Self {
            view: PlotView::default(),
            tool: CurveTool::Points,
            brush: BrushShape::Flat,
            grid: GridSpec::default(),
            selected: Vec::new(),
            hot_knot: None,
            hot_segment: None,
            marquee: None,
            snap_guides: SnapGuides::default(),
            menu_knot: None,
            menu_segment: None,
            menu_ground: None,
            clipboard: None,
            ruler_height: 20.0,
            pointer_follow_bend: false,
            pen_tolerance: PEN_SIMPLIFY_TOL,
            grab: None,
            middle: None,
            middle_ignore: false,
            stroke_counter: 1,
        }
    }

    /// Whether a pointer drag gesture is currently active.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.grab.is_some()
    }

    /// Whether a middle-button pan/zoom gesture is currently active.
    #[must_use]
    pub const fn is_panning(&self) -> bool {
        self.middle.is_some()
    }

    /// Hit-tests local pixel `pos` against the ruler, knots, curve segments, or ground.
    #[must_use]
    pub fn hit_test(&self, model: &CurveModel, rect: Rect, pos: Point) -> Hit {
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

        let samples = 128usize;
        let mut best: Option<(usize, Point, f32, f32, f32)> = None;
        let [x0, x1] = self.view.x;
        let span = (x1 - x0).max(1e-5);
        for i in 0..=samples {
            let x = (x0 + span * (i as f32 / samples as f32)).clamp(0.0, 1.0);
            let y = model.eval(x);
            let p = self.view.to_px(x, y, rect, y_range, self.ruler_height);
            let d = (p.x - pos.x).hypot(p.y - pos.y);
            if d <= SEGMENT_HIT_PX && best.is_none_or(|b| d < b.4) {
                best = Some((model.segment_at(x), p, x, y, d));
            }
        }
        if let Some((index, closest, x, y, _)) = best {
            Hit::Segment {
                index,
                closest,
                x,
                y,
            }
        } else {
            Hit::Ground
        }
    }

    /// Cancels any active drag or pan/zoom and restores the exact pre-drag [`CurveModel`].
    pub fn cancel_active(&mut self, model: &mut CurveModel) -> CurveAction {
        self.marquee = None;
        self.snap_guides.clear();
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
            | Grab::Pen { before, .. }
            | Grab::Paint { before, .. } => {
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

    /// Serializes `model` to clipboard text and caches it in [`Self::clipboard`].
    pub fn copy(&mut self, model: &CurveModel) -> String {
        let text = model.to_clipboard_text();
        self.clipboard = Some(text.clone());
        text
    }

    /// Parses and applies serialized clipboard text as a single committed [`CurveEdit`].
    ///
    /// # Errors
    /// Returns [`CurveParseError`] if `text` is invalid.
    pub fn paste(
        &mut self,
        model: &mut CurveModel,
        text: &str,
    ) -> Result<CurveAction, CurveParseError> {
        let next = CurveModel::from_clipboard_text(text, model.constraints())?;
        if next == *model {
            return Ok(CurveAction::None);
        }
        let before = model.clone();
        *model = next.clone();
        self.selected.retain(|&i| i < model.len());
        Ok(CurveAction::Commit(CurveEdit {
            before,
            after: next,
            label: "Paste curve",
        }))
    }

    /// Applies a discrete curve transform and emits a committed [`CurveEdit`] if anything changed.
    pub fn apply_transform(
        &mut self,
        model: &mut CurveModel,
        label: &'static str,
        f: impl FnOnce(&mut CurveModel),
    ) -> CurveAction {
        let before = model.clone();
        f(model);
        self.selected.retain(|&i| i < model.len());
        if *model == before {
            CurveAction::None
        } else {
            CurveAction::Commit(CurveEdit {
                before,
                after: model.clone(),
                label,
            })
        }
    }

    /// Processes one frame of pointer/key input and updates `model` and `self`.
    pub fn process_input(
        &mut self,
        model: &mut CurveModel,
        rect: Rect,
        input: &GestureInput,
    ) -> CurveAction {
        self.snap_guides.clear();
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

        if input.select_all {
            self.selected = (0..model.len()).collect();
        }
        if input.copy {
            let _ = self.copy(model);
        }
        if let Some(ref text) = input.paste
            && let Ok(action) = self.paste(model, text)
            && !matches!(action, CurveAction::None)
        {
            return action;
        }
        if input.delete && !self.selected.is_empty() && self.grab.is_none() {
            let before = model.clone();
            let mut removed = false;
            for &i in self.selected.iter().rev() {
                removed |= model.remove(i);
            }
            self.selected.clear();
            if removed {
                return CurveAction::Commit(CurveEdit {
                    before,
                    after: model.clone(),
                    label: "Delete knots",
                });
            }
        }

        let pos = input.pos.unwrap_or(Point::new(-1000.0, -1000.0));
        let data_at = self.view.from_px(pos, rect, y_range, self.ruler_height);
        let hit = if input.hovered || self.grab.is_some() {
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
            let lean = input.mods.ctrl || input.mods.meta || input.mods.alt;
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
                    self.menu_segment = None;
                    self.menu_ground = None;
                }
                Hit::Segment { index, .. } => {
                    self.menu_knot = None;
                    self.menu_segment = Some(index);
                    self.menu_ground = None;
                }
                Hit::Ground | Hit::Ruler => {
                    self.menu_knot = None;
                    self.menu_segment = None;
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
                CurveTool::Brush | CurveTool::Step => match hit {
                    Hit::Ruler => Grab::Ignore,
                    _ => {
                        let shape = if self.tool == CurveTool::Step {
                            BrushShape::Flat
                        } else {
                            self.brush
                        };
                        let seed_base = self.stroke_counter;
                        self.stroke_counter = self.stroke_counter.wrapping_add(1);
                        let cells = vec![None; self.grid.paint_cells()];
                        Grab::Paint {
                            before: model.clone(),
                            shape,
                            cells,
                            seed_base,
                            changed: false,
                        }
                    }
                },
            });
        }

        // Active drag update.
        let mut preview_edit: Option<CurveEdit> = None;
        if input.primary_down || input.primary_pressed {
            let bypass_snap = input.mods.alt || input.mods.ctrl || input.mods.meta;
            let base_y = if model.constraints().is_bipolar() {
                model.constraints().y_mid()
            } else {
                model.constraints().y_bounds().0
            };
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
                    let (target, guides) = self.grid.snap(
                        [base_anchor.x + dx, base_anchor.y + dy],
                        y_range,
                        bypass_snap,
                    );
                    self.snap_guides = guides;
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
                    let lean = input.mods.ctrl || input.mods.meta || input.mods.alt;
                    let updated = if input.mods.shift && j + 1 < start_knots.len() {
                        let base_y0 =
                            self.view
                                .from_px(*anchor_px, rect, y_range, self.ruler_height)[1];
                        let dy = data_at[1] - base_y0;
                        model.move_group(start_knots, &[j, j + 1], 0.0, dy)
                    } else if !is_bendable(model.knots()[j].mode) {
                        false
                    } else if self.pointer_follow_bend && !lean {
                        model.bend_through(j, data_at[0], data_at[1])
                    } else {
                        let tau0 = bend_to_tension(*start_tension);
                        let sgn = if *slope_sign == 0.0 { 1.0 } else { *slope_sign };
                        let next_t = tension_to_bend(tau0 + (travel.y / SEGMENT_THROW_PX) * sgn);
                        let mut ok = bend_seg(model, j, next_t);
                        if lean {
                            let next_s = (*start_skew + travel.x / SEGMENT_THROW_PX)
                                .clamp(-MAX_SKEW, MAX_SKEW);
                            ok |= model.set_skew(j, next_s);
                        }
                        ok
                    };
                    if updated {
                        *changed = true;
                        let lbl = if input.mods.shift {
                            "Move segment"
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
                        *model = fit_pen_stroke(before, samples, self.pen_tolerance);
                        *changed = true;
                        preview_edit = Some(make_edit(before, model, "Draw curve"));
                    }
                }
                Some(Grab::Paint {
                    before,
                    shape,
                    cells,
                    seed_base,
                    changed,
                }) => {
                    let n = self.grid.paint_cells();
                    let cell_idx = ((data_at[0] * n as f32).floor() as isize)
                        .clamp(0, n.saturating_sub(1) as isize)
                        as usize;
                    let bypass_y = input.mods.alt;
                    let (_, guides) = self.grid.snap(data_at, y_range, bypass_y);
                    let cell_y = if !bypass_y && self.grid.snap_y && self.grid.y_divs > 0 {
                        guides.y.unwrap_or(data_at[1])
                    } else {
                        data_at[1]
                    };
                    self.snap_guides = SnapGuides {
                        x: Some(self.grid.cell_bounds(cell_idx)[0]),
                        y: if bypass_y { None } else { guides.y },
                    };
                    let seed = seed_base.wrapping_mul(131).wrapping_add(cell_idx as u64);
                    cells[cell_idx] = Some((*shape, cell_y, seed));
                    if let Some(next) = paint_cells(before, cells, self.grid, base_y) {
                        *model = next;
                        *changed = true;
                        let lbl = if self.tool == CurveTool::Step {
                            "Paint step"
                        } else {
                            "Paint brush"
                        };
                        preview_edit = Some(make_edit(before, model, lbl));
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
            let lbl = if self.tool == CurveTool::Step {
                "Paint step"
            } else {
                "Paint brush"
            };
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
                Grab::Paint {
                    before, changed, ..
                } => out = (changed.then_some(before), lbl),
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
        model: &mut CurveModel,
        hit: Hit,
        data_at: [f32; 2],
        mods: Mods,
    ) -> CurveAction {
        let bypass = mods.alt || mods.ctrl || mods.meta;
        match hit {
            Hit::Knot(i) => {
                let before = model.clone();
                if model.remove(i) {
                    self.selected.clear();
                    self.grab = Some(Grab::Ignore);
                    CurveAction::Commit(CurveEdit {
                        before,
                        after: model.clone(),
                        label: "Delete knot",
                    })
                } else {
                    self.grab = Some(Grab::Ignore);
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
                let (pt, _) = self.grid.snap(data_at, model.constraints().y_range, bypass);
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

fn seg_sign(knots: &[Knot], j: usize) -> f32 {
    let dy = knots.get(j + 1).map_or(0.0, |k| k.y - knots[j].y);
    if dy.abs() < 1e-5 { 1.0 } else { dy.signum() }
}

fn bend_seg(model: &mut CurveModel, j: usize, next_t: f32) -> bool {
    let promoted = model.knots()[j].mode == SegmentMode::Linear
        && next_t.is_finite()
        && next_t.abs() > 1e-5
        && model.set_mode(j, SegmentMode::Smooth);
    model.set_tension(j, next_t) || promoted
}

fn make_edit(before: &CurveModel, model: &CurveModel, label: &'static str) -> CurveEdit {
    CurveEdit {
        before: before.clone(),
        after: model.clone(),
        label,
    }
}

fn commit_edit(before: CurveModel, model: &CurveModel, label: &'static str) -> CurveAction {
    CurveAction::Commit(make_edit(&before, model, label))
}

impl CurveState {
    fn clear_menus(&mut self) {
        self.menu_knot = None;
        self.menu_segment = None;
        self.menu_ground = None;
    }
}
