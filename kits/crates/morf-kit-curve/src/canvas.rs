//! Token-driven curve renderer and interactive canvas for [`CurveModel`] and [`CurveSurface`].
//!
//! [`CurveCanvas`] renders a curve inside a clipped tonal well (`Tone::Well`) with a configurable
//! authoring grid, reference baseline, smooth polyline and optional gradient/solid area fill,
//! optional playhead cursor, marquee selection box, and interactive knot handles aligned
//! pixel-for-pixel with [`PlotView`].

use morf::geometry::{Point, Rect};
use morf::prelude::{A11y, A11yRole, Button, Buttons, Color, Cursor, El, Id, IntoEl, Len, Ui};
use morf::raw::{CanvasKey, Cap, Draw, Join, Path, StrokeStyle, canvas_keyed};
use morf_kit::paint::{disc, linear_fade, linear_stops, solid, stroke};
use morf_kit::{RadiusRole, Tokens, Tone};

use crate::model::{CurveModel, SegmentMode, Tag};
use crate::state::{CurveState, PlotView};
use crate::surface::{CurveSurface, Edited, Place, PointSpec};
use crate::tools::{CurveTool, GridSpec};

/// Default number of uniform horizontal samples used to rasterize the curve across the visible
/// viewport width.
const DEFAULT_CURVE_SAMPLES: usize = 256;
/// Small horizontal pre-step epsilon so discontinuous `Hold` / `Step` / `Stairs` / `Pulse`
/// transitions render with crisp vertical edges.
const STEP_EDGE_EPS: f32 = 1e-4;
/// Minimum horizontal spacing between consecutive sampled points after deduplication.
const SAMPLE_DEDUP_EPS: f32 = 1e-6;

/// Area fill treatment rendered between the curve and its baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CurveFill {
    /// Vertical gradient fade from the curve accent toward the baseline.
    #[default]
    Gradient,
    /// Flat translucent accent wash between the curve and baseline.
    Solid,
    /// Stroke only, without area fill.
    None,
}

/// Controls when knot handles are drawn on a [`CurveCanvas`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HandleVisibility {
    /// Always render knot handles.
    #[default]
    Always,
    /// Render knot handles only while the canvas is hovered, focused, or dragging.
    Hover,
    /// Never render knot handles (read-only trace display).
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct KnotMarker {
    x: f32,
    y: f32,
    selected: bool,
    hovered: bool,
}

/// Samples `model` across the visible `view.x` range, merging uniform samples with exact knot
/// positions and discontinuous step edges so corners, staircases, and smooth splines all render
/// cleanly.
///
/// Returns an empty vector when `model` is empty or `view.x` is degenerate/non-finite.
#[must_use]
pub fn sample_curve<T: Tag>(model: &CurveModel<T>, view: PlotView, steps: usize) -> Vec<[f32; 2]> {
    if model.is_empty() {
        return Vec::new();
    }
    let vx0 = view.x[0];
    let vx1 = view.x[1];
    if !vx0.is_finite() || !vx1.is_finite() {
        return Vec::new();
    }
    let lo = vx0.min(vx1).clamp(0.0, 1.0);
    let hi = vx0.max(vx1).clamp(0.0, 1.0);
    let span = hi - lo;
    if span <= 1e-7 {
        let y = model.eval(lo);
        return if y.is_finite() {
            vec![[lo, y]]
        } else {
            Vec::new()
        };
    }

    let count = steps.clamp(2, 1024);
    let knots = model.knots();
    if knots.len() == 1 {
        let y = model.eval(lo);
        return if y.is_finite() {
            vec![[lo, y], [hi, y]]
        } else {
            Vec::new()
        };
    }

    let visible = lo..=hi;
    let mut xs = Vec::with_capacity(count + 1 + knots.len() * 2);
    for i in 0..=count {
        let u = i as f32 / count as f32;
        xs.push(lo + span * u);
    }

    for (idx, pair) in knots.windows(2).enumerate() {
        let k0 = pair[0];
        let k1 = pair[1];
        if idx == 0 && visible.contains(&k0.x) {
            xs.push(k0.x);
        }
        let seg_lo = k0.x.max(lo);
        let seg_hi = k1.x.min(hi);
        let seg_span = k1.x - k0.x;
        if seg_hi > seg_lo && seg_span > 1e-6 {
            match k0.mode {
                SegmentMode::Hold | SegmentMode::Step => {
                    let pre = (k1.x - STEP_EDGE_EPS).max(k0.x);
                    if visible.contains(&pre) {
                        xs.push(pre);
                    }
                }
                SegmentMode::Stairs(n) => {
                    let levels = usize::from(n.clamp(2, 32));
                    for s in 1..levels {
                        let edge = k0.x + seg_span * (s as f32 / levels as f32);
                        let pre = (edge - STEP_EDGE_EPS).max(k0.x);
                        if visible.contains(&pre) {
                            xs.push(pre);
                        }
                        if visible.contains(&edge) {
                            xs.push(edge);
                        }
                    }
                }
                SegmentMode::Pulse(n) => {
                    let edges = usize::from(n.clamp(1, 32)) * 2;
                    for s in 1..edges {
                        let edge = k0.x + seg_span * (s as f32 / edges as f32);
                        let pre = (edge - STEP_EDGE_EPS).max(k0.x);
                        if visible.contains(&pre) {
                            xs.push(pre);
                        }
                        if visible.contains(&edge) {
                            xs.push(edge);
                        }
                    }
                }
                SegmentMode::Triangle(n) => {
                    let vertices = usize::from(n.clamp(1, 32)) * 2;
                    for s in 1..vertices {
                        let v = k0.x + seg_span * (s as f32 / vertices as f32);
                        if visible.contains(&v) {
                            xs.push(v);
                        }
                    }
                }
                SegmentMode::Linear
                | SegmentMode::Smooth
                | SegmentMode::Spline
                | SegmentMode::SCurve
                | SegmentMode::Sine(_)
                | SegmentMode::Brush(_) => {}
            }
        }
        if visible.contains(&k1.x) {
            xs.push(k1.x);
        }
    }

    xs.sort_by(f32::total_cmp);
    let mut out = Vec::with_capacity(xs.len());
    let mut last_x: Option<f32> = None;
    for x in xs {
        if last_x.is_some_and(|prev| (x - prev).abs() < SAMPLE_DEDUP_EPS) {
            continue;
        }
        let y = model.eval(x);
        if x.is_finite() && y.is_finite() {
            out.push([x, y]);
            last_x = Some(x);
        }
    }
    out
}

/// Evaluates linearly interpolated Y along sorted `samples` at normalized `x`.
fn eval_samples(samples: &[[f32; 2]], x: f32) -> Option<f32> {
    if samples.is_empty() || !x.is_finite() {
        return None;
    }
    if x <= samples[0][0] {
        return Some(samples[0][1]);
    }
    let last = samples[samples.len() - 1];
    if x >= last[0] {
        return Some(last[1]);
    }
    let idx = samples.partition_point(|p| p[0] < x);
    if idx == 0 {
        return Some(samples[0][1]);
    }
    let a = samples[idx - 1];
    let b = samples[idx];
    let dx = b[0] - a[0];
    if dx <= 1e-7 {
        return Some(b[1]);
    }
    let frac = ((x - a[0]) / dx).clamp(0.0, 1.0);
    Some(a[1] + (b[1] - a[1]) * frac)
}

/// Default reference baseline for `y_range`: `0.0` when bipolar (`lo < 0 < hi`), else `lo`.
fn default_baseline(y_range: [f32; 2]) -> Option<f32> {
    let lo = y_range[0];
    let hi = y_range[1];
    if !lo.is_finite() || !hi.is_finite() {
        return None;
    }
    let (lo, hi) = if hi > lo { (lo, hi) } else { (lo, lo + 1.0) };
    if lo < 0.0 && hi > 0.0 {
        Some(0.0)
    } else {
        Some(lo)
    }
}

/// Computes local pointer coordinates inside `id` only when the surface is actively hovered,
/// held, clicked, wheeled, dragging, or showing a context menu, preserving MORF's 0-Hz idle
/// `skip_hover` fast path.
fn pointer_place<T: Tag>(ui: &Ui, id: Id, surface: &CurveSurface<T>) -> Option<Place> {
    let needs_pointer = ui.hovered(id)
        || ui.active(id)
        || ui.active_with(id, Button::Middle)
        || ui.clicked(id)
        || ui.clicked_with(id, Button::Secondary)
        || ui.clicked_with(id, Button::Middle)
        || ui.wheel_over(id) != morf::prelude::Vec2::ZERO
        || surface.state.is_dragging()
        || surface.state.menu_knot.is_some()
        || surface.state.menu_ground.is_some();
    if !needs_pointer {
        return None;
    }
    let rect = ui
        .rect(id)
        .filter(|r| r.w.is_finite() && r.h.is_finite() && r.w > 0.0 && r.h > 0.0)?;
    let p = ui.last_pointer()?;
    if !p.x.is_finite() || !p.y.is_finite() {
        return None;
    }
    Some((
        Point::new(p.x - rect.x, p.y - rect.y),
        Rect::new(0.0, 0.0, rect.w, rect.h),
    ))
}

/// Token-driven curve renderer element clipped cleanly inside a tonal well.
///
/// Construct with [`CurveCanvas::new`] for read-only display, [`CurveCanvas::with_state`] to
/// render an externally driven [`CurveState`], or [`CurveCanvas::interactive`] /
/// [`CurveCanvas::interactive_lane`] to drive a [`CurveSurface`] and render it in one call.
#[derive(Debug, Clone)]
#[must_use]
pub struct CurveCanvas<'t> {
    t: &'t Tokens,
    id: Option<Id>,
    name: String,
    tone: Tone,
    fill: CurveFill,
    handles: HandleVisibility,
    grid: GridSpec,
    show_grid: bool,
    baseline: Option<f32>,
    playhead: Option<f32>,
    min_size: (f32, f32),
    size: Option<(f32, f32)>,
    view: PlotView,
    ruler_height: f32,
    y_range: [f32; 2],
    knots: Vec<KnotMarker>,
    samples: Vec<[f32; 2]>,
    hot_segment: Option<(usize, Point)>,
    marquee: Option<(Point, Point)>,
    hovered: bool,
    dragging: bool,
    focus_visible: bool,
    pen_mode: bool,
    cursor_override: Option<Cursor>,
}

/// Builds a read-only [`CurveCanvas`] for `model` styled from `t`.
pub fn curve_canvas<'t, T: Tag>(t: &'t Tokens, model: &CurveModel<T>) -> CurveCanvas<'t> {
    CurveCanvas::new(t, model)
}

/// Runs [`CurveSurface::points`] on `id` and builds an interactive [`CurveCanvas`] reflecting the
/// updated `model` and `surface.state`.
pub fn curve_canvas_interactive<'t, T: Tag>(
    ui: &mut Ui,
    t: &'t Tokens,
    id: impl Into<Id>,
    surface: &mut CurveSurface<T>,
    model: &mut CurveModel<T>,
    spec: PointSpec,
) -> (CurveCanvas<'t>, Edited) {
    CurveCanvas::interactive(ui, t, id, surface, model, spec)
}

impl<'t> CurveCanvas<'t> {
    /// Creates a read-only curve canvas over the full unit domain with default visual grid lines.
    pub fn new<T: Tag>(t: &'t Tokens, model: &CurveModel<T>) -> Self {
        let view = PlotView::default();
        let y_range = model.constraints().y_range;
        let knots = model
            .knots()
            .iter()
            .map(|k| KnotMarker {
                x: k.x,
                y: k.y,
                selected: false,
                hovered: false,
            })
            .collect();
        let samples = sample_curve(model, view, DEFAULT_CURVE_SAMPLES);
        Self {
            t,
            id: None,
            name: String::from("Curve"),
            tone: Tone::Accent,
            fill: CurveFill::Gradient,
            handles: HandleVisibility::Always,
            grid: GridSpec::visual_only(8, 4),
            show_grid: true,
            baseline: default_baseline(y_range),
            playhead: None,
            min_size: (t.size.knob * 3.0, t.size.knob * 2.0),
            size: None,
            view,
            ruler_height: 0.0,
            y_range,
            knots,
            samples,
            hot_segment: None,
            marquee: None,
            hovered: false,
            dragging: false,
            focus_visible: false,
            pen_mode: false,
            cursor_override: None,
        }
    }

    /// Creates a curve canvas synchronized with an existing [`CurveState`] (zoom/pan viewport,
    /// authoring grid, ruler height, hovered/selected knots, hovered segment, and marquee).
    pub fn with_state<T: Tag>(t: &'t Tokens, model: &CurveModel<T>, state: &CurveState<T>) -> Self {
        let view = state.view;
        let y_range = model.constraints().y_range;
        let knots = model
            .knots()
            .iter()
            .enumerate()
            .map(|(i, k)| KnotMarker {
                x: k.x,
                y: k.y,
                selected: state.selected.contains(&i),
                hovered: state.hot_knot == Some(i),
            })
            .collect();
        let samples = sample_curve(model, view, DEFAULT_CURVE_SAMPLES);
        Self {
            t,
            id: None,
            name: String::from("Curve"),
            tone: Tone::Accent,
            fill: CurveFill::Gradient,
            handles: HandleVisibility::Always,
            grid: state.grid,
            show_grid: state.grid.x_divs > 0 || state.grid.y_divs > 0,
            baseline: default_baseline(y_range),
            playhead: None,
            min_size: (t.size.knob * 3.0, t.size.knob * 2.0),
            size: None,
            view,
            ruler_height: if state.ruler_height.is_finite() {
                state.ruler_height.max(0.0)
            } else {
                0.0
            },
            y_range,
            knots,
            samples,
            hot_segment: state.hot_segment,
            marquee: state.marquee,
            hovered: state.hot_knot.is_some() || state.hot_segment.is_some(),
            dragging: state.is_dragging(),
            focus_visible: false,
            pen_mode: state.tool == CurveTool::Pen,
            cursor_override: None,
        }
    }

    /// Drives `surface` via [`CurveSurface::points`] on `id` and returns the rendered
    /// [`CurveCanvas`] alongside its [`Edited`] flags.
    pub fn interactive<T: Tag>(
        ui: &mut Ui,
        t: &'t Tokens,
        id: impl Into<Id>,
        surface: &mut CurveSurface<T>,
        model: &mut CurveModel<T>,
        spec: PointSpec,
    ) -> (Self, Edited) {
        let id = id.into();
        let place = pointer_place(ui, id, surface);
        let edited = surface.points(ui, id, model, place, spec);
        let mut canvas = Self::with_state(t, model, &surface.state);
        canvas.id = Some(id);
        canvas.hovered = ui.hovered(id);
        canvas.focus_visible = ui.focus_visible(id);
        (canvas, edited)
    }

    /// Drives `surface` via [`CurveSurface::lane`] (marquee, pen tool, wheel zoom/pan, menus) on
    /// `id` and returns the rendered [`CurveCanvas`] alongside its [`Edited`] flags.
    pub fn interactive_lane<T: Tag>(
        ui: &mut Ui,
        t: &'t Tokens,
        id: impl Into<Id>,
        surface: &mut CurveSurface<T>,
        model: &mut CurveModel<T>,
    ) -> (Self, Edited) {
        let id = id.into();
        let place = pointer_place(ui, id, surface);
        let edited = surface.lane(ui, id, model, place);
        let mut canvas = Self::with_state(t, model, &surface.state);
        canvas.id = Some(id);
        canvas.hovered = ui.hovered(id);
        canvas.focus_visible = ui.focus_visible(id);
        (canvas, edited)
    }

    /// Attaches an element id and enables keyboard focus and pointer capture on the canvas.
    pub fn id(mut self, id: impl Into<Id>) -> Self {
        self.id = Some(id.into());
        self
    }

    /// Sets the accessible name reported to assistive technologies (default `"Curve"`).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    /// Sets the semantic colour role used for the curve stroke, fill, and active handles.
    pub const fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// Configures grid divisions and enables grid rendering.
    pub const fn grid(mut self, grid: GridSpec) -> Self {
        self.grid = grid;
        self.show_grid = grid.x_divs > 0 || grid.y_divs > 0;
        self
    }

    /// Hides the background authoring grid.
    pub const fn no_grid(mut self) -> Self {
        self.show_grid = false;
        self
    }

    /// Sets the Y value of the horizontal reference baseline and area-fill anchor.
    pub fn baseline(mut self, y: f32) -> Self {
        self.baseline = y.is_finite().then_some(y);
        self
    }

    /// Hides the horizontal reference baseline (area fill anchors to the bottom edge).
    pub const fn no_baseline(mut self) -> Self {
        self.baseline = None;
        self
    }

    /// Selects the area-fill treatment under/around the curve.
    pub const fn fill(mut self, fill: CurveFill) -> Self {
        self.fill = fill;
        self
    }

    /// Controls when knot handles are drawn.
    pub const fn handles(mut self, handles: HandleVisibility) -> Self {
        self.handles = handles;
        self
    }

    /// Draws an optional live playhead cursor at normalized X position `phase` (`0.0..=1.0`).
    pub fn playhead(mut self, phase: Option<f32>) -> Self {
        self.playhead = phase.filter(|p| p.is_finite()).map(|p| p.clamp(0.0, 1.0));
        self
    }

    /// Sets the minimum intrinsic size in logical pixels when flexing to fill its parent.
    pub fn min_size(mut self, w: f32, h: f32) -> Self {
        self.min_size = (
            if w.is_finite() { w.max(0.0) } else { 0.0 },
            if h.is_finite() { h.max(0.0) } else { 0.0 },
        );
        self
    }

    /// Fixes the canvas to an explicit `(w, h)` size in logical pixels.
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.size = Some((
            if w.is_finite() { w.max(0.0) } else { 0.0 },
            if h.is_finite() { h.max(0.0) } else { 0.0 },
        ));
        self
    }

    /// Marks the canvas as displaying its keyboard focus ring.
    pub const fn focused(mut self) -> Self {
        self.focus_visible = true;
        self
    }

    /// Overrides the pointer cursor shown while hovering this canvas.
    pub const fn cursor(mut self, cursor: Cursor) -> Self {
        self.cursor_override = Some(cursor);
        self
    }

    /// Finishes and returns the [`El`].
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }

    fn effective_cursor(&self) -> Cursor {
        if let Some(c) = self.cursor_override {
            return c;
        }
        if self.dragging {
            Cursor::Grabbing
        } else if self.pen_mode {
            Cursor::Crosshair
        } else if self.knots.iter().any(|k| k.hovered) || self.hot_segment.is_some() {
            Cursor::Grab
        } else {
            Cursor::Default
        }
    }

    fn show_handles_now(&self) -> bool {
        match self.handles {
            HandleVisibility::Always => true,
            HandleVisibility::Hover => self.hovered || self.dragging || self.focus_visible,
            HandleVisibility::Hidden => false,
        }
    }
}

#[derive(Clone, Copy)]
struct CurvePalette {
    well: Color,
    ruler: Color,
    grid: Color,
    baseline: Color,
    accent: Color,
    ink: Color,
    on_accent: Color,
    edge: Option<Color>,
    focus: Option<Color>,
}

impl CurvePalette {
    fn from_tokens(t: &Tokens, tone: Tone, focus_visible: bool) -> Self {
        let plot = t.color.plot_colors();
        Self {
            well: t.tone(Tone::Well),
            ruler: t.tone(Tone::Well).mix(t.tone(Tone::Surface), 0.45),
            grid: plot.grid,
            baseline: t.tone(Tone::Dim).with_alpha(0.45),
            accent: t.tone(tone),
            ink: t.tone(Tone::Ink),
            on_accent: t.tone(Tone::OnAccent),
            edge: t.edged().then(|| t.color.edge()),
            focus: focus_visible.then(|| t.tone(t.chrome.focus_ring)),
        }
    }

    fn key(self, k: CanvasKey) -> CanvasKey {
        k.color(self.well)
            .color(self.ruler)
            .color(self.grid)
            .color(self.baseline)
            .color(self.accent)
            .color(self.ink)
            .color(self.on_accent)
            .opt_color(self.edge)
            .opt_color(self.focus)
    }
}

fn rect_path(x: f32, y: f32, w: f32, h: f32) -> Path {
    let mut p = Path::new();
    p.rect(Rect::new(x, y, w, h));
    p
}

impl IntoEl for CurveCanvas<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let pal = CurvePalette::from_tokens(t, self.tone, self.focus_visible);
        let radius = t.radius_for(RadiusRole::Container);
        let hair_w = t.stroke.hairline;
        let curve_w = if self.hot_segment.is_some() {
            t.stroke.bold
        } else {
            t.stroke.regular
        };
        let knot_r = (t.space.xs).clamp(3.5, 6.0);
        let focus_w = t.chrome.focus_width;
        let show_handles = self.show_handles_now();
        let cursor = self.effective_cursor();

        let key = {
            let k = pal
                .key(CanvasKey::new(0x6375_7276))
                .f32(hair_w)
                .f32(curve_w)
                .f32(knot_r)
                .f32(focus_w)
                .u64(self.fill as u64)
                .bool(show_handles)
                .bool(self.show_grid)
                .u64(u64::from(self.grid.x_divs))
                .u64(u64::from(self.grid.y_divs))
                .opt_f32(self.baseline)
                .opt_f32(self.playhead)
                .f32(self.ruler_height)
                .f32(self.view.x[0])
                .f32(self.view.x[1])
                .f32(self.view.y[0])
                .f32(self.view.y[1])
                .f32(self.y_range[0])
                .f32(self.y_range[1]);
            let k = self
                .samples
                .iter()
                .fold(k.u64(self.samples.len() as u64), |k, &[x, y]| {
                    k.f32(x).f32(y)
                });
            let k = self
                .knots
                .iter()
                .fold(k.u64(self.knots.len() as u64), |k, m| {
                    k.f32(m.x).f32(m.y).bool(m.selected).bool(m.hovered)
                });
            let k = match self.hot_segment {
                Some((idx, p)) => k.u64(1).u64(idx as u64).f32(p.x).f32(p.y),
                None => k.u64(0),
            };
            let k = match self.marquee {
                Some((a, b)) => k.u64(1).f32(a.x).f32(a.y).f32(b.x).f32(b.y),
                None => k.u64(0),
            };
            k.finish()
        };

        let samples = self.samples;
        let knots = self.knots;
        let view = self.view;
        let y_range = self.y_range;
        let ruler_height = self.ruler_height;
        let grid = self.grid;
        let show_grid = self.show_grid;
        let baseline = self.baseline;
        let fill_mode = self.fill;
        let hot_segment = self.hot_segment;
        let marquee = self.marquee;
        let playhead = self.playhead;

        let canvas = canvas_keyed(key, move |b| {
            if !b.w.is_finite() || !b.h.is_finite() || b.w <= 0.0 || b.h <= 0.0 {
                return Vec::new();
            }
            let local = Rect::new(0.0, 0.0, b.w, b.h);
            let rh = ruler_height.max(0.0).min(b.h * 0.4);
            let plot_top = b.y + rh;
            let plot_bottom = b.y + b.h;
            let to_canvas = |x: f32, y: f32| {
                let p = view.to_px(x, y, local, y_range, rh);
                Point::new(b.x + p.x, b.y + p.y)
            };

            let mut out = Vec::new();

            // Authoring grid lines.
            if show_grid {
                let (ylo, yhi) = if y_range[1] > y_range[0] {
                    (y_range[0], y_range[1])
                } else {
                    (y_range[0], y_range[0] + 1.0)
                };
                if grid.x_divs > 1 {
                    for i in 1..grid.x_divs {
                        let gx = f32::from(i) / f32::from(grid.x_divs);
                        if gx <= view.x[0] || gx >= view.x[1] {
                            continue;
                        }
                        let pt = to_canvas(gx, ylo);
                        out.push(Draw::stroke(
                            Path::polyline(&[
                                Point::new(pt.x, plot_top),
                                Point::new(pt.x, plot_bottom),
                            ]),
                            solid(pal.grid),
                            stroke(hair_w, false),
                        ));
                    }
                }
                if grid.y_divs > 1 {
                    for j in 1..grid.y_divs {
                        let gy = ylo + (yhi - ylo) * (f32::from(j) / f32::from(grid.y_divs));
                        let pt = to_canvas(view.x[0], gy);
                        if pt.y <= plot_top + 0.5 || pt.y >= plot_bottom - 0.5 {
                            continue;
                        }
                        out.push(Draw::stroke(
                            Path::polyline(&[Point::new(b.x, pt.y), Point::new(b.x + b.w, pt.y)]),
                            solid(pal.grid),
                            stroke(hair_w, false),
                        ));
                    }
                }
            }

            // Reference baseline.
            let anchor_y = baseline.map_or(plot_bottom, |by| {
                to_canvas(view.x[0], by).y.clamp(plot_top, plot_bottom)
            });
            if baseline.is_some() && anchor_y > plot_top + 0.5 && anchor_y < plot_bottom - 0.5 {
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(b.x, anchor_y), Point::new(b.x + b.w, anchor_y)]),
                    solid(pal.baseline),
                    stroke(hair_w, false),
                ));
            }

            // Area fill & smooth curve polyline.
            if samples.len() >= 2 {
                let pts: Vec<Point> = samples.iter().map(|&[x, y]| to_canvas(x, y)).collect();
                let area_paint = match fill_mode {
                    CurveFill::Gradient => {
                        let plot_h = (plot_bottom - plot_top).max(1.0);
                        let mid_frac = ((anchor_y - plot_top) / plot_h).clamp(0.0, 1.0);
                        Some(if mid_frac > 0.05 && mid_frac < 0.95 {
                            linear_stops(
                                Point::new(b.x, plot_top),
                                Point::new(b.x, plot_bottom),
                                &[
                                    (0.0, pal.accent.with_alpha(0.24)),
                                    (mid_frac, pal.accent.with_alpha(0.02)),
                                    (1.0, pal.accent.with_alpha(0.24)),
                                ],
                            )
                        } else {
                            linear_fade(
                                Point::new(b.x, plot_top),
                                Point::new(b.x, plot_bottom),
                                pal.accent.with_alpha(0.24),
                                pal.accent.with_alpha(0.02),
                            )
                        })
                    }
                    CurveFill::Solid => Some(solid(pal.accent.with_alpha(0.16))),
                    CurveFill::None => None,
                };
                if let Some(paint) = area_paint {
                    let mut poly = Path::new();
                    let first = pts[0];
                    let last = pts[pts.len() - 1];
                    poly.move_to(Point::new(first.x, anchor_y));
                    for &p in &pts {
                        poly.line_to(p);
                    }
                    poly.line_to(Point::new(last.x, anchor_y));
                    poly.close();
                    out.push(Draw::fill(poly, paint));
                }

                let line_style = StrokeStyle {
                    width: curve_w,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                };
                out.push(Draw::stroke(
                    Path::polyline(&pts),
                    solid(pal.accent),
                    line_style,
                ));
            }

            // Optional top ruler strip (painted after the curve so Y-zoomed segments stay
            // masked below the ruler).
            if rh > 0.5 {
                out.push(Draw::fill(rect_path(b.x, b.y, b.w, rh), solid(pal.ruler)));
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(b.x, plot_top), Point::new(b.x + b.w, plot_top)]),
                    solid(pal.grid),
                    stroke(hair_w, false),
                ));
                if grid.x_divs > 1 {
                    for i in 1..grid.x_divs {
                        let gx = f32::from(i) / f32::from(grid.x_divs);
                        if !(view.x[0]..=view.x[1]).contains(&gx) {
                            continue;
                        }
                        let pt = to_canvas(gx, y_range[0]);
                        out.push(Draw::stroke(
                            Path::polyline(&[
                                Point::new(pt.x, b.y + rh * 0.55),
                                Point::new(pt.x, plot_top),
                            ]),
                            solid(pal.baseline),
                            stroke(hair_w, false),
                        ));
                    }
                }
            }

            // Hovered segment bend preview dot.
            if show_handles && let Some((_, closest)) = hot_segment {
                let p = Point::new(b.x + closest.x, b.y + closest.y);
                out.push(Draw::fill(
                    disc(p, (knot_r * 0.7).max(2.5)),
                    solid(pal.accent.with_alpha(0.85)),
                ));
            }

            // Interactive knot handles.
            if show_handles {
                for m in &knots {
                    let local_p = view.to_px(m.x, m.y, local, y_range, rh);
                    if !view.visible(local_p, local, rh) {
                        continue;
                    }
                    let pt = Point::new(b.x + local_p.x, b.y + local_p.y);
                    if m.hovered || m.selected {
                        out.push(Draw::fill(
                            disc(pt, knot_r + 3.0),
                            solid(pal.accent.with_alpha(0.22)),
                        ));
                    }
                    if m.selected {
                        out.push(Draw::fill(disc(pt, knot_r), solid(pal.accent)));
                        out.push(Draw::stroke(
                            disc(pt, knot_r),
                            solid(pal.on_accent),
                            stroke(hair_w, false),
                        ));
                    } else if m.hovered {
                        out.push(Draw::fill(disc(pt, knot_r + 0.5), solid(pal.ink)));
                        out.push(Draw::stroke(
                            disc(pt, knot_r + 0.5),
                            solid(pal.accent),
                            stroke(curve_w, false),
                        ));
                    } else {
                        out.push(Draw::fill(disc(pt, knot_r), solid(pal.well)));
                        out.push(Draw::stroke(
                            disc(pt, knot_r),
                            solid(pal.accent),
                            stroke(curve_w, false),
                        ));
                    }
                }
            }

            // Optional playhead cursor (drawn above hollow knots so the live dot stays legible).
            if let Some(phase) = playhead
                && (view.x[0]..=view.x[1]).contains(&phase)
            {
                let top = to_canvas(phase, y_range[1]);
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(top.x, plot_top), Point::new(top.x, plot_bottom)]),
                    solid(pal.ink.with_alpha(0.45)),
                    stroke(hair_w, false),
                ));
                if let Some(py) = eval_samples(&samples, phase) {
                    let on_curve = to_canvas(phase, py);
                    out.push(Draw::fill(
                        disc(on_curve, (knot_r * 0.8).max(3.0)),
                        solid(pal.ink),
                    ));
                }
            }

            // Marquee selection box.
            if let Some((a, c)) = marquee {
                let mx = b.x + a.x.min(c.x);
                let my = b.y + a.y.min(c.y);
                let mw = (a.x - c.x).abs();
                let mh = (a.y - c.y).abs();
                if mw > 0.5 && mh > 0.5 {
                    out.push(Draw::fill(
                        rect_path(mx, my, mw, mh),
                        solid(pal.accent.with_alpha(0.14)),
                    ));
                    out.push(Draw::stroke(
                        rect_path(mx, my, mw, mh),
                        solid(pal.accent),
                        stroke(hair_w, false),
                    ));
                }
            }

            // High-contrast perimeter edge.
            if let Some(ec) = pal.edge {
                let half = hair_w * 0.5;
                out.push(Draw::stroke(
                    rect_path(
                        b.x + half,
                        b.y + half,
                        (b.w - hair_w).max(0.0),
                        (b.h - hair_w).max(0.0),
                    ),
                    solid(ec),
                    stroke(hair_w, false),
                ));
            }

            // Keyboard focus ring.
            if let Some(fc) = pal.focus
                && focus_w > 0.0
            {
                let half = focus_w * 0.5;
                out.push(Draw::stroke(
                    rect_path(
                        b.x + half,
                        b.y + half,
                        (b.w - focus_w).max(0.0),
                        (b.h - focus_w).max(0.0),
                    ),
                    solid(fc),
                    stroke(focus_w, false),
                ));
            }

            out
        })
        .fill(pal.well)
        .radius(radius)
        .clip();

        let mut el = match self.size {
            Some((w, h)) => canvas.w(w).h(h),
            None => canvas
                .w(Len::Fill)
                .h(Len::Fill)
                .min_w(self.min_size.0)
                .min_h(self.min_size.1)
                .grow(1.0),
        };
        if let Some(id) = self.id {
            el = el
                .control(A11y::new(self.name, A11yRole::Region))
                .capture_buttons(Buttons::ALL)
                .cursor(cursor)
                .id(id);
        }
        el
    }
}
