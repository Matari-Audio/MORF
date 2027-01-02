//! Two-dimensional spatial XY pad control driving two [`Value`] axes (`X` and `Y`) with atomic
//! simultaneous host gestures, fine drag (`Shift`), double-click / Alt-click reset, keyboard
//! nudges, hover/focus ring, and token-driven crosshair and puck rendering.

use std::fmt;

use morf::geometry::{Point, Rect as GeomRect};
use morf::prelude::{
    A11y, A11yRole, Button, Buttons, Cursor, El, FINE_DRAG, Id, Key, Len, Mods, Rect, Ui, Vec2,
};
use morf::raw::{CanvasKey, Cap, Draw, Path, StrokeStyle, canvas_keyed};
use morf_kit::behavior::{Behavior, Cx, Edit, Event, Flow, Geometry, Tx};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{RadiusRole, Tokens, Tone, Value, hover, press, snap};

/// Default keyboard nudge step in normalized `0..=1` units; `Shift` scales by [`FINE_DRAG`].
const DEFAULT_STEP: f64 = 0.05;

/// How the pointer press positions the puck on an [`XyPad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum XyDragMode {
    /// Primary press jumps the puck directly to the cursor and tracks 1:1 while dragged.
    #[default]
    Jump,
    /// Primary press drags relative to the current `(x, y)` coordinates without jumping.
    Relative,
}

/// Crosshair guide treatment rendered through the active puck on an [`XyPad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CrosshairStyle {
    /// Solid hairline crosshair spanning the full pad width and height.
    #[default]
    Solid,
    /// Dashed hairline crosshair spanning the full pad width and height.
    Dashed,
    /// No crosshair lines (puck and grid only).
    None,
}

/// Computed plot geometry for an [`XyPad`] inside its laid-out rectangle.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct XyPadMetrics {
    /// Full widget rectangle in canvas coordinates.
    pub outer: Rect,
    /// Inset active region where `(0..=1, 0..=1)` maps so the puck is never clipped at edges.
    pub inner: Rect,
    /// Puck radius in logical pixels.
    pub puck_radius: f32,
}

impl XyPadMetrics {
    /// Computes pad metrics for `rect` and `puck_radius`, returning `None` for empty, negative,
    /// or non-finite bounds.
    #[must_use]
    pub fn from_rect(rect: Rect, puck_radius: f32) -> Option<Self> {
        if !rect.x.is_finite()
            || !rect.y.is_finite()
            || !rect.w.is_finite()
            || !rect.h.is_finite()
            || rect.w <= 0.0
            || rect.h <= 0.0
        {
            return None;
        }
        let r = if puck_radius.is_finite() {
            puck_radius.max(0.0)
        } else {
            0.0
        };
        let max_inset = (rect.w.min(rect.h) * 0.25).max(0.0);
        let inset = (r + 2.0).min(max_inset);
        let inner = Rect::new(
            rect.x + inset,
            rect.y + inset,
            (rect.w - 2.0 * inset).max(0.0),
            (rect.h - 2.0 * inset).max(0.0),
        );
        Some(Self {
            outer: rect,
            inner,
            puck_radius: r,
        })
    }

    /// Maps normalized `(x, y)` in `[0.0, 1.0] × [0.0, 1.0]` (`y = 0` at bottom, `y = 1` at top)
    /// into canvas pixels inside [`Self::inner`].
    #[must_use]
    pub fn norm_to_px(self, x: f64, y: f64) -> Point {
        let nx = snap(x, 0) as f32;
        let ny = snap(y, 0) as f32;
        Point::new(
            self.inner.x + nx * self.inner.w,
            self.inner.y + (1.0 - ny) * self.inner.h,
        )
    }

    /// Maps canvas pixel position `pos` back into clamped normalized `(x, y)` coordinates
    /// (`y = 0` at bottom, `y = 1` at top).
    #[must_use]
    pub fn px_to_norm(self, pos: Vec2) -> (f64, f64) {
        let nx = if self.inner.w > 0.0 && pos.x.is_finite() {
            f64::from((pos.x - self.inner.x) / self.inner.w)
        } else {
            0.5
        };
        let ny = if self.inner.h > 0.0 && pos.y.is_finite() {
            f64::from(1.0 - (pos.y - self.inner.y) / self.inner.h)
        } else {
            0.5
        };
        (snap(nx, 0), snap(ny, 0))
    }
}

/// Output returned by [`XyPad::show`]: the rendered element alongside live normalized coordinates
/// and gesture state.
#[derive(Debug, Clone)]
pub struct XyPadResponse {
    /// Rendered pad element.
    pub el: El,
    /// Whether either axis changed this frame (including cancels and resets).
    pub changed: bool,
    /// Whether a pointer drag gesture is currently open.
    pub dragging: bool,
    /// Live normalized X coordinate (`0.0..=1.0`).
    pub x: f64,
    /// Live normalized Y coordinate (`0.0..=1.0`).
    pub y: f64,
}

type AxisSnap<'a> = &'a (dyn Fn(f64, Mods) -> Option<f64> + 'a);

struct XyDrag<'a> {
    mode: XyDragMode,
    puck_radius: f32,
    default: (f64, f64),
    steps: (usize, usize),
    step: f64,
    enabled: bool,
    snap_x: AxisSnap<'a>,
    snap_y: AxisSnap<'a>,
}

impl XyDrag<'_> {
    fn land_axis(raw: f64, steps: usize, snapper: AxisSnap<'_>, mods: Mods) -> f64 {
        let base = snap(raw, 0);
        let target = snapper(base, mods).unwrap_or(base);
        snap(target, steps)
    }

    fn land(&self, raw: (f64, f64), mods: Mods) -> (f64, f64) {
        (
            Self::land_axis(raw.0, self.steps.0, self.snap_x, mods),
            Self::land_axis(raw.1, self.steps.1, self.snap_y, mods),
        )
    }

    fn step_axis(
        current: f64,
        dir: f64,
        steps: usize,
        base_step: f64,
        snapper: AxisSnap<'_>,
        mods: Mods,
    ) -> f64 {
        let delta = if steps > 0 {
            dir / steps as f64
        } else if mods.shift {
            dir * base_step * f64::from(FINE_DRAG)
        } else {
            dir * base_step
        };
        let next = snap(snap(current, 0) + delta, 0);
        Self::land_axis(next, steps, snapper, mods)
    }

    fn is_shortcut(mods: Mods) -> bool {
        mods.alt || mods.command()
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
struct XyDragState {
    tx: Tx<(f64, f64)>,
    last: Vec2,
    last_mods: Mods,
    raw: (f64, f64),
}

impl XyDragState {
    fn live(&self) -> Option<(f64, f64)> {
        self.tx.live().copied()
    }
}

impl Behavior for XyDrag<'_> {
    type Value = (f64, f64);
    type State = XyDragState;
    type Out = Edit<(f64, f64)>;

    fn event(
        &self,
        s: &mut XyDragState,
        value: &mut (f64, f64),
        event: &Event<'_>,
        g: &Geometry,
    ) -> Flow<Edit<(f64, f64)>> {
        if !event.is_finite() {
            return Flow::default();
        }
        let open = s.tx.is_open();
        let mut out = Vec::new();
        match *event {
            _ if open
                && (event.cancels()
                    || !self.enabled
                    || matches!(
                        event,
                        Event::Blur
                            | Event::Press {
                                button: Button::Secondary,
                                ..
                            }
                    )) =>
            {
                s.tx.cancel(value, &mut out);
            }
            _ if !self.enabled => return Flow::default(),
            Event::Press {
                pos,
                button: Button::Primary,
                clicks,
                mods,
            } => {
                if clicks == 2 || mods.alt {
                    let target = (
                        snap(self.default.0, self.steps.0),
                        snap(self.default.1, self.steps.1),
                    );
                    s.tx.step(value, target, &mut out);
                    return Flow::used(out);
                }
                let start = (snap(value.0, 0), snap(value.1, 0));
                s.tx.begin(start, &mut out);
                s.last = pos;
                s.last_mods = mods;
                s.raw = start;
                if self.mode == XyDragMode::Jump
                    && let Some(m) = g
                        .area()
                        .and_then(|r| XyPadMetrics::from_rect(r, self.puck_radius))
                {
                    let jumped = m.px_to_norm(pos);
                    s.raw = jumped;
                    let landed = self.land(jumped, mods);
                    s.tx.preview(value, landed, &mut out);
                }
            }
            Event::Move { pos, mods } if open => {
                let mods_changed = mods != s.last_mods;
                let dx_px = pos.x - s.last.x;
                let dy_px = s.last.y - pos.y;
                s.last = pos;
                s.last_mods = mods;
                if let Some(m) = g
                    .area()
                    .and_then(|r| XyPadMetrics::from_rect(r, self.puck_radius))
                    && m.inner.w > 0.0
                    && m.inner.h > 0.0
                {
                    let scale = if mods.shift { FINE_DRAG } else { 1.0 };
                    let moved = dx_px != 0.0 || dy_px != 0.0;
                    if moved {
                        let nx = snap(s.raw.0 + f64::from((dx_px * scale) / m.inner.w), 0);
                        let ny = snap(s.raw.1 + f64::from((dy_px * scale) / m.inner.h), 0);
                        s.raw = (nx, ny);
                    }
                    if moved || mods_changed {
                        let landed = self.land(s.raw, mods);
                        s.tx.preview(value, landed, &mut out);
                    }
                }
            }
            Event::Release {
                button: Button::Primary,
                ..
            } if open => {
                s.tx.commit(&mut out);
            }
            Event::Key { press, .. } if !open && !Self::is_shortcut(press.mods) => {
                let cur = (snap(value.0, 0), snap(value.1, 0));
                let next = match press.key {
                    Key::Left => (
                        Self::step_axis(
                            cur.0,
                            -1.0,
                            self.steps.0,
                            self.step,
                            self.snap_x,
                            press.mods,
                        ),
                        cur.1,
                    ),
                    Key::Right => (
                        Self::step_axis(
                            cur.0,
                            1.0,
                            self.steps.0,
                            self.step,
                            self.snap_x,
                            press.mods,
                        ),
                        cur.1,
                    ),
                    Key::Up => (
                        cur.0,
                        Self::step_axis(
                            cur.1,
                            1.0,
                            self.steps.1,
                            self.step,
                            self.snap_y,
                            press.mods,
                        ),
                    ),
                    Key::Down => (
                        cur.0,
                        Self::step_axis(
                            cur.1,
                            -1.0,
                            self.steps.1,
                            self.step,
                            self.snap_y,
                            press.mods,
                        ),
                    ),
                    _ => return Flow::default(),
                };
                if next != cur {
                    s.tx.step(value, next, &mut out);
                }
            }
            _ => return Flow::default(),
        }
        Flow::used(out)
    }

    fn is_open(s: &XyDragState) -> bool {
        s.tx.is_open()
    }
}

/// A 2D spatial control driving two [`Value`] axes (`X` horizontally, `Y` vertically bottom-to-top).
///
/// Supports direct jump or relative drag, `Shift` fine drag, double-click / Alt-click reset to both
/// axes' defaults, `Escape` / secondary-click cancel, arrow-key nudges (`Shift` for fine), and
/// token-driven crosshair, grid, hover, focus ring, and puck rendering.
#[must_use]
pub struct XyPad<'a> {
    id: Id,
    x: &'a mut dyn Value,
    y: &'a mut dyn Value,
    tone: Tone,
    grid: (u16, u16),
    crosshair: CrosshairStyle,
    drag_mode: XyDragMode,
    step: f64,
    enabled: bool,
    name: Option<String>,
    min_size: Option<(f32, f32)>,
    size: Option<(f32, f32)>,
}

impl fmt::Debug for XyPad<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("XyPad")
            .field("id", &self.id)
            .field("x_norm", &self.x.norm())
            .field("y_norm", &self.y.norm())
            .field("tone", &self.tone)
            .field("grid", &self.grid)
            .field("crosshair", &self.crosshair)
            .field("drag_mode", &self.drag_mode)
            .field("step", &self.step)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

/// Builds a 2D [`XyPad`] driving `x` (left-to-right) and `y` (bottom-to-top).
pub fn xy_pad<'a>(id: impl Into<Id>, x: &'a mut dyn Value, y: &'a mut dyn Value) -> XyPad<'a> {
    XyPad::new(id, x, y)
}

impl<'a> XyPad<'a> {
    /// Creates a new [`XyPad`] bound to `x` and `y` on hit id `id`.
    pub fn new(id: impl Into<Id>, x: &'a mut dyn Value, y: &'a mut dyn Value) -> Self {
        Self {
            id: id.into(),
            x,
            y,
            tone: Tone::Accent,
            grid: (4, 4),
            crosshair: CrosshairStyle::Solid,
            drag_mode: XyDragMode::Jump,
            step: DEFAULT_STEP,
            enabled: true,
            name: None,
            min_size: None,
            size: None,
        }
    }

    /// Sets the semantic accent tone for the puck and crosshair.
    pub const fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// Sets the `(x_divs, y_divs)` background grid divisions (`0` disables that axis).
    pub const fn grid(mut self, x_divs: u16, y_divs: u16) -> Self {
        self.grid = (x_divs, y_divs);
        self
    }

    /// Hides the background grid lines.
    pub const fn no_grid(mut self) -> Self {
        self.grid = (0, 0);
        self
    }

    /// Chooses the crosshair rendering style.
    pub const fn crosshair(mut self, style: CrosshairStyle) -> Self {
        self.crosshair = style;
        self
    }

    /// Sets whether primary press jumps to the cursor or drags relatively.
    pub const fn drag_mode(mut self, mode: XyDragMode) -> Self {
        self.drag_mode = mode;
        self
    }

    /// Uses relative pointer dragging (no jump on press).
    pub const fn relative(mut self) -> Self {
        self.drag_mode = XyDragMode::Relative;
        self
    }

    /// Sets the normalized step size for keyboard arrow nudges (default `0.05`).
    pub fn step(mut self, step: f64) -> Self {
        if step.is_finite() && step > 0.0 {
            self.step = step.min(1.0);
        }
        self
    }

    /// Disables pointer and keyboard interaction, cancelling any open gesture and dimming the pad.
    pub const fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    /// Sets the accessible name announced to screen readers (defaults to `"<x>, <y>"`).
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Sets the minimum intrinsic size in logical pixels when flexing inside a container.
    pub fn min_size(mut self, w: f32, h: f32) -> Self {
        self.min_size = Some((
            if w.is_finite() { w.max(0.0) } else { 0.0 },
            if h.is_finite() { h.max(0.0) } else { 0.0 },
        ));
        self
    }

    /// Fixes the pad to an explicit `(w, h)` size in logical pixels.
    pub fn size(mut self, w: f32, h: f32) -> Self {
        self.size = Some((
            if w.is_finite() { w.max(0.0) } else { 0.0 },
            if h.is_finite() { h.max(0.0) } else { 0.0 },
        ));
        self
    }

    /// Runs interaction on `ui` and renders the pad, returning only the [`El`].
    #[must_use]
    pub fn el(self, ui: &mut Ui, t: &Tokens) -> El {
        self.show(ui, t).el
    }

    /// Runs interaction on `ui` and renders the pad, returning the [`El`] plus live coordinates
    /// and gesture status.
    #[must_use]
    pub fn show(self, ui: &mut Ui, t: &Tokens) -> XyPadResponse {
        let id = self.id;
        let puck_r = t.space.s.clamp(4.5, 7.0);
        let default = (self.x.default_norm(), self.y.default_norm());
        let steps = (self.x.steps(), self.y.steps());
        let bipolar = (self.x.bipolar(), self.y.bipolar());
        let a11y_name = self
            .name
            .unwrap_or_else(|| format!("{}, {}", self.x.label(), self.y.label()));

        let (action, live) = {
            let mut cx = Cx::new(ui);
            let mode = self.drag_mode;
            let step = self.step;
            let enabled = self.enabled;
            let action = cx.value_pair::<XyDragState>(id, self.x, self.y, |cx, id, x, y, pair| {
                let snap_x = |norm, mods| x.snapped(norm, mods);
                let snap_y = |norm, mods| y.snapped(norm, mods);
                let drag = XyDrag {
                    mode,
                    puck_radius: puck_r,
                    default,
                    steps,
                    step,
                    enabled,
                    snap_x: &snap_x,
                    snap_y: &snap_y,
                };
                cx.run(id, &drag, pair)
            });
            let live = cx
                .state::<XyDrag<'_>>(id)
                .live()
                .unwrap_or_else(|| (snap(self.x.norm(), 0), snap(self.y.norm(), 0)));
            (action, live)
        };
        let a11y_value = format!(
            "{}, {}",
            self.x.format_at(live.0).unwrap_or_else(|| self.x.text()),
            self.y.format_at(live.1).unwrap_or_else(|| self.y.text())
        );

        let hover_t = if self.enabled { hover(ui, t, id) } else { 0.0 };
        let press_t = if self.enabled { press(ui, t, id) } else { 0.0 };
        let focus_visible = self.enabled && action.focus_ring;
        let dragging = action.open;
        let changed = action.changed();

        let plot_colors = t.color.plot_colors();
        let well_c = t.tone(Tone::Well);
        let wash_c = t.tone(Tone::Ink).with_alpha(0.03 * hover_t);
        let grid_c = plot_colors.grid;
        let axis_c = t.tone(Tone::Dim).with_alpha(0.42);
        let raw_accent = t.tone(self.tone);
        let accent_c = if self.enabled {
            raw_accent
        } else {
            t.tone(Tone::Dim).with_alpha(0.55)
        };
        let ink_c = if self.enabled {
            t.tone(Tone::Ink)
        } else {
            t.tone(Tone::Dim).with_alpha(0.6)
        };
        let on_accent_c = t.tone(Tone::OnAccent);
        let edge_c = t.edged().then(|| t.color.edge());
        let focus_c = focus_visible.then(|| t.tone(t.chrome.focus_ring));
        let hair_w = t.stroke.hairline;
        let bold_w = t.stroke.bold;
        let focus_w = t.chrome.focus_width;
        let radius = t.radius_for(RadiusRole::Container);
        let grid = self.grid;
        let crosshair = self.crosshair;
        let enabled = self.enabled;
        let (nx, ny) = (live.0 as f32, live.1 as f32);

        let key = CanvasKey::new(0x7879_7061)
            .f32(nx)
            .f32(ny)
            .f32(puck_r)
            .f32(hover_t)
            .f32(press_t)
            .bool(dragging)
            .bool(enabled)
            .bool(bipolar.0)
            .bool(bipolar.1)
            .u64(u64::from(grid.0))
            .u64(u64::from(grid.1))
            .u64(crosshair as u64)
            .color(well_c)
            .color(wash_c)
            .color(grid_c)
            .color(axis_c)
            .color(accent_c)
            .color(ink_c)
            .color(on_accent_c)
            .opt_color(edge_c)
            .opt_color(focus_c)
            .f32(hair_w)
            .f32(bold_w)
            .f32(focus_w)
            .finish();

        let canvas = canvas_keyed(key, move |b| {
            let Some(m) = XyPadMetrics::from_rect(b, puck_r) else {
                return Vec::new();
            };
            let mut out = Vec::new();

            // Hover ink wash inside the well.
            if hover_t > 0.001 {
                let mut r_path = Path::new();
                r_path.rect(GeomRect::new(b.x, b.y, b.w, b.h));
                out.push(Draw::fill(r_path, solid(wash_c)));
            }

            // Background grid lines across the active plot area.
            if grid.0 > 1 {
                for i in 1..grid.0 {
                    let fx = f32::from(i) / f32::from(grid.0);
                    let gx = m.inner.x + fx * m.inner.w;
                    out.push(Draw::stroke(
                        Path::polyline(&[Point::new(gx, b.y), Point::new(gx, b.y + b.h)]),
                        solid(grid_c),
                        stroke(hair_w, false),
                    ));
                }
            }
            if grid.1 > 1 {
                for j in 1..grid.1 {
                    let fy = f32::from(j) / f32::from(grid.1);
                    let gy = m.inner.y + fy * m.inner.h;
                    out.push(Draw::stroke(
                        Path::polyline(&[Point::new(b.x, gy), Point::new(b.x + b.w, gy)]),
                        solid(grid_c),
                        stroke(hair_w, false),
                    ));
                }
            }

            // Bipolar centre guides.
            if bipolar.0 {
                let cx = m.inner.x + m.inner.w * 0.5;
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(cx, b.y), Point::new(cx, b.y + b.h)]),
                    solid(axis_c),
                    stroke(hair_w, false),
                ));
            }
            if bipolar.1 {
                let cy = m.inner.y + m.inner.h * 0.5;
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(b.x, cy), Point::new(b.x + b.w, cy)]),
                    solid(axis_c),
                    stroke(hair_w, false),
                ));
            }

            // Live crosshair passing through the puck.
            let puck = m.norm_to_px(f64::from(nx), f64::from(ny));
            let cross_style = match crosshair {
                CrosshairStyle::Solid => Some(stroke(hair_w, false)),
                CrosshairStyle::Dashed => Some(StrokeStyle {
                    width: hair_w,
                    cap: Cap::Butt,
                    dash: vec![3.0, 3.0],
                    ..StrokeStyle::default()
                }),
                CrosshairStyle::None => None,
            };
            if let Some(cross_style) = cross_style {
                let cross_alpha = if enabled {
                    0.32 + 0.28 * hover_t.max(press_t)
                } else {
                    0.22
                };
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(puck.x, b.y), Point::new(puck.x, b.y + b.h)]),
                    solid(accent_c.with_alpha(cross_alpha)),
                    cross_style.clone(),
                ));
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(b.x, puck.y), Point::new(b.x + b.w, puck.y)]),
                    solid(accent_c.with_alpha(cross_alpha)),
                    cross_style,
                ));
            }

            // Puck hover/drag halo and main handle.
            let active_f = hover_t.max(press_t).max(if dragging { 1.0 } else { 0.0 });
            if enabled && active_f > 0.01 {
                let halo_r = puck_r + 3.0 + press_t * 2.0;
                out.push(Draw::fill(
                    disc(puck, halo_r),
                    solid(accent_c.with_alpha(0.20 * active_f)),
                ));
            }
            let r_now = puck_r + press_t * 0.75;
            if dragging || press_t > 0.5 {
                out.push(Draw::fill(disc(puck, r_now), solid(accent_c)));
                out.push(Draw::fill(
                    disc(puck, (r_now * 0.36).max(1.75)),
                    solid(on_accent_c),
                ));
            } else {
                out.push(Draw::fill(disc(puck, r_now), solid(well_c)));
                out.push(Draw::stroke(
                    disc(puck, r_now),
                    solid(accent_c),
                    stroke(bold_w, false),
                ));
                out.push(Draw::fill(
                    disc(puck, (r_now * 0.32).max(1.5)),
                    solid(ink_c),
                ));
            }

            // High-contrast perimeter edge.
            if let Some(ec) = edge_c {
                let half = hair_w * 0.5;
                let mut edge_p = Path::new();
                edge_p.rect(GeomRect::new(
                    b.x + half,
                    b.y + half,
                    (b.w - hair_w).max(0.0),
                    (b.h - hair_w).max(0.0),
                ));
                out.push(Draw::stroke(edge_p, solid(ec), stroke(hair_w, false)));
            }

            // Keyboard focus ring.
            if let Some(fc) = focus_c
                && focus_w > 0.0
            {
                let half = focus_w * 0.5;
                let mut fp = Path::new();
                fp.rect(GeomRect::new(
                    b.x + half,
                    b.y + half,
                    (b.w - focus_w).max(0.0),
                    (b.h - focus_w).max(0.0),
                ));
                out.push(Draw::stroke(fp, solid(fc), stroke(focus_w, false)));
            }

            out
        })
        .fill(well_c)
        .radius(radius)
        .clip();

        let default_min = t.size.knob * 3.0;
        let el = match self.size {
            Some((w, h)) => canvas.w(w).h(h),
            None => {
                let (mw, mh) = self.min_size.unwrap_or((default_min, default_min));
                canvas
                    .w(Len::Fill)
                    .h(Len::Fill)
                    .min_w(mw)
                    .min_h(mh)
                    .grow(1.0)
            }
        };
        let cursor = if !self.enabled {
            Cursor::Default
        } else if dragging {
            Cursor::Grabbing
        } else {
            Cursor::Crosshair
        };
        let mut el = el
            .control(A11y::new(a11y_name, A11yRole::Slider).value(a11y_value))
            .capture_buttons(Buttons::PRIMARY)
            .cursor(cursor)
            .id(id);
        if !self.enabled {
            el = el.disabled().opacity(0.42);
        }

        XyPadResponse {
            el,
            changed,
            dragging,
            x: live.0,
            y: live.1,
        }
    }
}
