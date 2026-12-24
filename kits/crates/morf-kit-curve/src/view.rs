//! MORF 2 renderer and toolbar builders for [`CurveState`] and [`CurveModel`].
//!
//! Draws a borderless tonal well (`Tone::Well`) using `morf_kit::Tokens` exclusively (zero raw
//! hex colours), supporting optional `behind` underlay slots (e.g. live oscilloscopes), grid
//! lines, active-only snap guides, filled/stroked curve paths, knot handles, marquee selection,
//! and ruler ticks.

use morf::geometry::{Point, Rect, Vec2};
use morf::prelude::{
    A11y, Align, Button, Cursor, El, Id, IntoEl, Key, Len, Ui, col, row, spacer, stack,
};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{disc, linear_fade, solid, stroke};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, press};

use crate::model::{AxisScale, CurveModel, CurveShape};
use crate::state::{CurveAction, CurveState, GestureInput};
use crate::tools::{BrushShape, CurveTool, GRID_X_PRESETS, GridSpec, Tools};

/// One tick label displayed along the top X ruler or optional vertical Y ruler.
#[derive(Debug, Clone, PartialEq)]
pub struct RulerTick {
    /// Normalized axis position in `0.0..=1.0`.
    pub pos: f32,
    /// Short tick label text.
    pub label: String,
}

impl RulerTick {
    /// Builds a tick at normalized `pos` with `label`.
    #[must_use]
    pub fn new(pos: f32, label: impl Into<String>) -> Self {
        Self {
            pos,
            label: label.into(),
        }
    }
}

/// Interactive curve editor builder implementing [`IntoEl`].
pub struct CurveEditor<'a, 't> {
    ui: &'a mut Ui,
    t: &'t Tokens,
    id: Id,
    state: &'a mut CurveState,
    model: &'a mut CurveModel,
    tools: Tools,
    accent: Tone,
    fill_curve: bool,
    show_ruler: bool,
    axis_scale: AxisScale,
    ruler_ticks: Option<Vec<RulerTick>>,
    value_ticks: Option<Vec<RulerTick>>,
    behind: Option<El>,
    min_height: f32,
    action_out: Option<&'a mut CurveAction>,
}

impl std::fmt::Debug for CurveEditor<'_, '_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CurveEditor")
            .field("id", &self.id)
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

/// Creates a [`CurveEditor`] bound to `state` and `model`.
#[must_use]
pub fn curve_editor<'a, 't>(
    ui: &'a mut Ui,
    t: &'t Tokens,
    id: impl Into<Id>,
    state: &'a mut CurveState,
    model: &'a mut CurveModel,
) -> CurveEditor<'a, 't> {
    let min_height = (t.size.control * 5.0).max(t.space.xl * 6.0);
    CurveEditor {
        ui,
        t,
        id: id.into(),
        state,
        model,
        tools: Tools::all(),
        accent: Tone::Accent,
        fill_curve: true,
        show_ruler: true,
        axis_scale: AxisScale::Linear,
        ruler_ticks: None,
        value_ticks: None,
        behind: None,
        min_height,
        action_out: None,
    }
}

impl<'a, 't> CurveEditor<'a, 't> {
    /// Restricts which tools are active on this editor.
    #[must_use]
    pub fn tools(mut self, tools: Tools) -> Self {
        self.tools = tools;
        if !tools.contains(self.state.tool)
            && let Some(first) = tools.iter().first().copied()
        {
            self.state.tool = first;
        }
        self
    }

    /// Sets the authoring grid and snap rules.
    #[must_use]
    pub fn grid(self, grid: GridSpec) -> Self {
        self.state.grid = grid;
        self
    }

    /// Places an underlay element (such as a live oscilloscope) behind the curve path.
    #[must_use]
    pub fn behind(mut self, el: El) -> Self {
        self.behind = Some(el);
        self
    }

    /// Selects the semantic accent tone used for the curve stroke, fill, and active handles.
    #[must_use]
    pub fn accent(mut self, tone: Tone) -> Self {
        self.accent = tone;
        self
    }

    /// Enables or disables the translucent area fill under the curve.
    #[must_use]
    pub fn fill_curve(mut self, fill: bool) -> Self {
        self.fill_curve = fill;
        self
    }

    /// Shows or hides the top horizontal ruler strip.
    #[must_use]
    pub fn ruler(mut self, show: bool) -> Self {
        self.show_ruler = show;
        self
    }

    /// Configures the horizontal axis scaling (linear or logarithmic frequency in Hz).
    #[must_use]
    pub fn axis_scale(mut self, scale: AxisScale) -> Self {
        self.axis_scale = scale;
        self
    }

    /// Provides custom horizontal ruler tick labels.
    #[must_use]
    pub fn ruler_ticks(mut self, ticks: Vec<RulerTick>) -> Self {
        self.ruler_ticks = Some(ticks);
        self
    }

    /// Provides optional vertical Y-axis tick labels.
    #[must_use]
    pub fn value_ticks(mut self, ticks: Vec<RulerTick>) -> Self {
        self.value_ticks = Some(ticks);
        self
    }

    /// Sets the minimum plot height in logical px (defaults to a token-derived size).
    #[must_use]
    pub fn min_height(mut self, height: f32) -> Self {
        self.min_height = height.max(self.t.space.xl);
        self
    }

    /// Writes any [`CurveAction`] emitted during this frame into `out`.
    #[must_use]
    pub fn on_action(mut self, out: &'a mut CurveAction) -> Self {
        self.action_out = Some(out);
        self
    }

    /// Builds the element tree and returns the [`CurveAction`] emitted this frame.
    #[must_use]
    pub fn build(self) -> (El, CurveAction) {
        let Self {
            ui,
            t,
            id,
            state,
            model,
            tools: _,
            accent,
            fill_curve,
            show_ruler,
            axis_scale,
            ruler_ticks,
            value_ticks,
            behind,
            min_height,
            action_out,
        } = self;

        let ruler_h = if show_ruler {
            (t.text.micro + t.space.s).max(t.space.l + t.space.xs)
        } else {
            0.0
        };
        state.ruler_height = ruler_h;

        let action = if let Some(rect) = ui.rect(id) {
            let grect = Rect {
                x: rect.x,
                y: rect.y,
                w: rect.w,
                h: rect.h,
            };
            let local_pos = ui.local_pos(id).map(|v| Point::new(v.x, v.y));
            let mods = ui.mods();
            let buttons = ui.last_buttons();
            let keys = ui.keys();
            let shortcuts = ui.shortcuts();

            let has_key_focus = ui.focused(id) && !ui.focus_is_text();
            let ctrl_key = |ch: char| {
                has_key_focus
                    && keys.iter().any(|k| {
                        (k.mods.ctrl || k.mods.meta)
                            && matches!(k.key, Key::Char(c) if c.eq_ignore_ascii_case(&ch))
                    })
            };
            let escape = (state.is_dragging() || state.is_panning() || ui.focused(id))
                && (keys.iter().any(|k| k.key == Key::Escape)
                    || shortcuts.iter().any(|k| k.key == Key::Escape));
            let delete = has_key_focus
                && keys
                    .iter()
                    .any(|k| matches!(k.key, Key::Delete | Key::Backspace));
            let (select_all, copy, paste_req) = (ctrl_key('a'), ctrl_key('c'), ctrl_key('v'));
            let paste = if paste_req {
                ui.clipboard_in().or_else(|| state.clipboard.clone())
            } else {
                None
            };

            let was_dragging = state.is_dragging();
            let active = ui.active(id);
            let input = GestureInput {
                pos: local_pos,
                hovered: ui.hovered(id),
                primary_down: buttons.primary && (active || was_dragging),
                primary_pressed: active && !was_dragging && buttons.primary,
                primary_released: was_dragging && !buttons.primary,
                secondary_clicked: ui.clicked_with(id, Button::Secondary),
                middle_down: buttons.middle,
                middle_clicked: ui.clicked_with(id, Button::Middle),
                double_click: ui.double_click(id),
                wheel: {
                    let w = ui.wheel_over(id);
                    Vec2::new(w.x, w.y)
                },
                mods,
                escape,
                delete,
                select_all,
                copy,
                paste,
            };
            let act = state.process_input(model, grect, &input);
            if copy && let Some(ref clip) = state.clipboard {
                ui.set_clipboard(clip.clone());
            }
            act
        } else {
            CurveAction::None
        };

        if let Some(slot) = action_out {
            *slot = action.clone();
        }

        let focus_visible = ui.focus_visible(id);
        let plot_canvas = build_canvas(
            t,
            state,
            model,
            accent,
            fill_curve,
            show_ruler,
            axis_scale,
            ruler_ticks,
            value_ticks,
        );

        let mut layers: Vec<El> = Vec::with_capacity(2);
        if let Some(underlay) = behind {
            layers.push(underlay.full().pass_through());
        }
        layers.push(plot_canvas.full());

        let cursor = match state.tool {
            CurveTool::Points => {
                if state.is_dragging() {
                    Cursor::Grabbing
                } else if state.hot_knot.is_some() {
                    Cursor::Grab
                } else {
                    Cursor::Crosshair
                }
            }
            CurveTool::Pen | CurveTool::Brush | CurveTool::Step => Cursor::Crosshair,
        };

        let mut well = stack(layers)
            .min_h(min_height)
            .grow(1.0)
            .radius(t.radius.panel)
            .fill(t.tone(Tone::Well))
            .clip()
            .cursor(cursor)
            .focusable()
            .a11y(A11y::new("Curve editor", "slider"))
            .id(id);
        if focus_visible {
            well = well.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
        }

        (well, action)
    }
}

impl IntoEl for CurveEditor<'_, '_> {
    fn into_el(self) -> El {
        self.build().0
    }
}

#[allow(clippy::too_many_arguments)]
fn build_canvas(
    t: &Tokens,
    state: &CurveState,
    model: &CurveModel,
    accent_tone: Tone,
    fill_curve: bool,
    show_ruler: bool,
    axis_scale: AxisScale,
    ruler_ticks: Option<Vec<RulerTick>>,
    value_ticks: Option<Vec<RulerTick>>,
) -> El {
    let accent = t.tone(accent_tone);
    let well = t.tone(Tone::Well);
    let grid_col = well.mix(t.tone(Tone::Hairline), 0.55);
    let guide_col = accent.mix(t.tone(Tone::Ink), 0.35);
    let ruler_bg = well.mix(t.tone(Tone::Surface), 0.35);
    let dim_ink = t.tone(Tone::Dim);
    let text_px = t.text.micro;
    let stroke_w = t.stroke.regular;
    let hair_w = t.stroke.hairline;
    let ruler_h = state.ruler_height;
    let view = state.view;
    let grid = state.grid;
    let snap_guides = state.snap_guides;
    let selected = state.selected.clone();
    let hot_knot = state.hot_knot;
    let hot_segment = state.hot_segment;
    let marquee = state.marquee;
    let model_snap = model.clone();
    let y_range = model.constraints().y_range;
    let is_bipolar = model.constraints().is_bipolar();
    let baseline_y = if is_bipolar {
        model.constraints().y_mid()
    } else {
        model.constraints().y_bounds().0
    };

    let mut key = [accent, well, grid_col, dim_ink]
        .into_iter()
        .fold(CanvasKey::new(0x6375_7276), CanvasKey::color);
    key = [
        view.x[0],
        view.x[1],
        view.y[0],
        view.y[1],
        y_range[0],
        y_range[1],
        ruler_h,
        text_px,
        stroke_w,
        hair_w,
        model_snap.phase_offset(),
    ]
    .into_iter()
    .fold(key, CanvasKey::f32)
    .bool(fill_curve)
    .bool(show_ruler)
    .u64(u64::from(grid.x_divs))
    .u64(u64::from(grid.y_divs))
    .opt_f32(snap_guides.x)
    .opt_f32(snap_guides.y)
    .u64(model_snap.len() as u64)
    .u64(selected.len() as u64)
    .u64(hot_knot.map_or(u64::MAX, |i| i as u64))
    .bool(hot_segment.is_some())
    .bool(marquee.is_some());

    key = match axis_scale {
        AxisScale::Linear => key.u64(0),
        AxisScale::LogFrequency { min_hz, max_hz } => key.u64(1).f32(min_hz).f32(max_hz),
    };

    for k in model_snap.knots() {
        key = key
            .f32(k.x)
            .f32(k.y)
            .f32(k.tension)
            .f32(k.skew)
            .u64(k.mode.cache_key());
    }
    for &s in &selected {
        key = key.u64(s as u64);
    }
    if let Some((a, b)) = marquee {
        key = key.f32(a.x).f32(a.y).f32(b.x).f32(b.y);
    }
    if let Some((_, p)) = hot_segment {
        key = key.f32(p.x).f32(p.y);
    }
    fn key_ticks(mut key: CanvasKey, ticks: &Option<Vec<RulerTick>>) -> CanvasKey {
        if let Some(list) = ticks {
            key = key.u64(list.len() as u64);
            for tk in list {
                key = key.f32(tk.pos).str(&tk.label);
            }
        }
        key
    }
    key = key_ticks(key, &ruler_ticks);
    key = key_ticks(key, &value_ticks);

    canvas_keyed(key.finish(), move |mrect| {
        let rect = Rect {
            x: mrect.x,
            y: mrect.y,
            w: mrect.w,
            h: mrect.h,
        };
        let mut ops: Vec<Draw> = Vec::with_capacity(32);
        let plot_y = ruler_h.min(rect.h * 0.4);
        let plot_h = (rect.h - plot_y).max(1.0);
        let plot_w = rect.w.max(1.0);

        // 1. Optional ruler strip background.
        if show_ruler && plot_y > 0.0 {
            let mut rpath = Path::new();
            rpath.rect(Rect {
                x: 0.0,
                y: 0.0,
                w: plot_w,
                h: plot_y,
            });
            ops.push(Draw::fill(rpath, solid(ruler_bg)));
        }

        // 2. Grid lines (subtle tonal hairlines).
        let mut grid_path = Path::new();
        for x in axis_scale.grid_positions(grid.x_divs) {
            if x > view.x[0] && x < view.x[1] {
                let px = view.to_px(x, baseline_y, rect, y_range, plot_y).x;
                grid_path.move_to(Point::new(px, plot_y));
                grid_path.line_to(Point::new(px, rect.h));
            }
        }
        let (ylo, yhi) = model_snap.constraints().y_bounds();
        for i in 1..grid.y_divs {
            let y = ylo + (yhi - ylo) * (f32::from(i) / f32::from(grid.y_divs));
            let py = view.to_px(view.x[0], y, rect, y_range, plot_y).y;
            if py > plot_y && py < rect.h {
                grid_path.move_to(Point::new(0.0, py));
                grid_path.line_to(Point::new(plot_w, py));
            }
        }
        if !grid_path.is_empty() {
            ops.push(Draw::stroke(
                grid_path,
                solid(grid_col),
                stroke(hair_w, false),
            ));
        }

        // Bipolar midline indicator.
        if is_bipolar {
            let mid_py = view.to_px(view.x[0], baseline_y, rect, y_range, plot_y).y;
            if mid_py > plot_y && mid_py < rect.h {
                ops.push(Draw::stroke(
                    line_path_2(Point::new(0.0, mid_py), Point::new(plot_w, mid_py)),
                    solid(well.mix(dim_ink, 0.35)),
                    stroke(hair_w, false),
                ));
            }
        }

        // 3. Active snap guides (ONLY while dragging and snapping).
        if let Some(sx) = snap_guides.x {
            let px = view.to_px(sx, baseline_y, rect, y_range, plot_y).x;
            ops.push(Draw::stroke(
                line_path_2(Point::new(px, plot_y), Point::new(px, rect.h)),
                solid(guide_col.with_alpha(0.6)),
                stroke(hair_w, false),
            ));
        }
        if let Some(sy) = snap_guides.y {
            let py = view.to_px(view.x[0], sy, rect, y_range, plot_y).y;
            ops.push(Draw::stroke(
                line_path_2(Point::new(0.0, py), Point::new(plot_w, py)),
                solid(guide_col.with_alpha(0.6)),
                stroke(hair_w, false),
            ));
        }

        // 4. Curve polyline + optional translucent fill to baseline.
        let samples = (plot_w.ceil() as usize).clamp(64, 512);
        let span_x = (view.x[1] - view.x[0]).max(1e-5);
        let mut line_path = Path::new();
        let mut fill_path = Path::new();
        let base_py = view
            .to_px(view.x[0], baseline_y, rect, y_range, plot_y)
            .y
            .clamp(plot_y, plot_y + plot_h);

        for i in 0..=samples {
            let x = (view.x[0] + span_x * (i as f32 / samples as f32)).clamp(0.0, 1.0);
            let y = model_snap.eval(x);
            let p = view.to_px(x, y, rect, y_range, plot_y);
            if i == 0 {
                line_path.move_to(p);
                fill_path.move_to(Point::new(p.x, base_py));
                fill_path.line_to(p);
            } else {
                line_path.line_to(p);
                fill_path.line_to(p);
            }
            if i == samples {
                fill_path.line_to(Point::new(p.x, base_py));
                fill_path.close();
            }
        }
        if fill_curve {
            let paint = linear_fade(
                Point::new(0.0, plot_y),
                Point::new(0.0, plot_y + plot_h),
                accent.with_alpha(0.24),
                accent.with_alpha(0.02),
            );
            ops.push(Draw::fill(fill_path, paint));
        }
        ops.push(Draw::stroke(
            line_path,
            solid(accent),
            stroke(stroke_w, true),
        ));

        // 5. Hovered segment indicator dot.
        if let Some((_, p)) = hot_segment {
            ops.push(Draw::fill(disc(p, 3.5), solid(accent.with_alpha(0.85))));
        }

        // 6. Knot handles.
        for (i, k) in model_snap.knots().iter().enumerate() {
            let p = view.to_px(k.x, k.y, rect, y_range, plot_y);
            if !view.visible(p, rect, plot_y) {
                continue;
            }
            let is_sel = selected.binary_search(&i).is_ok();
            let is_hot = hot_knot == Some(i);
            let r = if is_hot {
                5.5
            } else if is_sel {
                4.8
            } else {
                4.0
            };
            if is_hot || is_sel {
                ops.push(Draw::fill(disc(p, r + 3.0), solid(accent.with_alpha(0.22))));
            }
            if is_sel {
                ops.push(Draw::fill(disc(p, r), solid(accent)));
            } else {
                ops.push(Draw::fill(disc(p, r), solid(well)));
                ops.push(Draw::stroke(
                    disc(p, r),
                    solid(accent),
                    stroke(stroke_w, false),
                ));
            }
        }

        // 7. Marquee selection rect.
        if let Some((a, b)) = marquee {
            let mr = Rect {
                x: a.x.min(b.x),
                y: a.y.min(b.y),
                w: (b.x - a.x).abs(),
                h: (b.y - a.y).abs(),
            };
            let mut mp = Path::new();
            mp.rect(mr);
            ops.push(Draw::fill(mp.clone(), solid(accent.with_alpha(0.14))));
            ops.push(Draw::stroke(
                mp,
                solid(accent.with_alpha(0.7)),
                stroke(hair_w, false),
            ));
        }

        // 8. Ruler tick labels.
        if show_ruler && plot_y > 0.0 {
            let rgba = dim_ink.to_linear_rgba().to_array();
            let ticks: Vec<RulerTick> = ruler_ticks
                .clone()
                .unwrap_or_else(|| axis_scale.ruler_ticks());
            for tk in ticks {
                if tk.pos < view.x[0] - 1e-4 || tk.pos > view.x[1] + 1e-4 {
                    continue;
                }
                let px = view.to_px(tk.pos, baseline_y, rect, y_range, plot_y).x;
                let mut tick_line = Path::new();
                tick_line.move_to(Point::new(px, plot_y - 4.0));
                tick_line.line_to(Point::new(px, plot_y));
                ops.push(Draw::stroke(
                    tick_line,
                    solid(dim_ink.with_alpha(0.4)),
                    stroke(hair_w, false),
                ));
                let tx = (px + 2.0).min((plot_w - 28.0).max(2.0));
                ops.push(Draw::text(
                    Point::new(tx, (plot_y - text_px) * 0.5),
                    tk.label,
                    text_px,
                    rgba,
                ));
            }
        }
        if let Some(ref ticks) = value_ticks {
            let rgba = dim_ink.to_linear_rgba().to_array();
            let (ylo, yhi) = model_snap.constraints().y_bounds();
            for tk in ticks {
                let y = ylo + (yhi - ylo) * tk.pos.clamp(0.0, 1.0);
                let py = view.to_px(view.x[0], y, rect, y_range, plot_y).y;
                if py >= plot_y + 2.0 && py <= rect.h - text_px {
                    ops.push(Draw::text(
                        Point::new(4.0, py - text_px * 0.5),
                        tk.label.clone(),
                        text_px,
                        rgba,
                    ));
                }
            }
        }

        ops
    })
}

/// Optional compact toolbar for switching [`CurveTool`], [`BrushShape`], grid divisions, and
/// applying built-in [`CurveShape`] presets or curve transforms.
pub fn curve_toolbar(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    state: &mut CurveState,
    model: &mut CurveModel,
    tools: Tools,
) -> (El, CurveAction) {
    let base = id.into();
    let mut action = CurveAction::None;
    let mut items: Vec<El> = Vec::new();

    for tool in tools.iter() {
        let (el, clicked) = tool_chip(
            ui,
            t,
            morf_kit::part_id(base.join("tool"), tool as usize),
            tool.label(),
            state.tool == tool,
        );
        if clicked {
            state.tool = tool;
        }
        items.push(el);
    }

    if state.tool == CurveTool::Brush {
        let (el, clicked) = tool_chip(ui, t, base.join("brush-cycle"), state.brush.label(), false);
        if clicked {
            state.brush = cycle_next(&BrushShape::ALL, state.brush);
        }
        items.push(el);
    }

    let grid_label = if state.grid.x_divs == 0 {
        "Grid Off".to_owned()
    } else {
        format!("Grid 1/{}", state.grid.x_divs)
    };
    let (grid_el, grid_clicked) = tool_chip(
        ui,
        t,
        base.join("grid-cycle"),
        &grid_label,
        state.grid.snap_x,
    );
    if grid_clicked {
        state.grid.x_divs = cycle_next(&GRID_X_PRESETS, state.grid.x_divs);
        state.grid.snap_x = state.grid.x_divs > 0;
    }
    items.extend([grid_el, spacer()]);

    let (inv_el, inv_clicked) = tool_chip(ui, t, base.join("invert"), "Invert", false);
    if inv_clicked {
        action = state.apply_transform(model, "Invert curve", CurveModel::invert);
    }
    let (rev_el, rev_clicked) = tool_chip(ui, t, base.join("reverse"), "Reverse", false);
    if rev_clicked {
        action = state.apply_transform(model, "Reverse curve", CurveModel::reverse);
    }
    let (pre_el, pre_clicked) = tool_chip(ui, t, base.join("preset-cycle"), "Shape", false);
    if pre_clicked {
        let shape =
            CurveShape::ALL[(state.stroke_preset_cursor(model) + 1) % CurveShape::ALL.len()];
        let c = model.constraints();
        action = state.apply_transform(model, "Apply shape preset", |m| {
            *m = CurveModel::preset(shape, c)
        });
    }
    items.extend([inv_el, rev_el, pre_el]);

    let bar = col([row(items).gap(t.space.xs).align(Align::Center)]).w(Len::Fill);
    (bar, action)
}

impl CurveState {
    fn stroke_preset_cursor(&self, model: &CurveModel) -> usize {
        let c = model.constraints();
        CurveShape::ALL
            .iter()
            .position(|&s| CurveModel::preset(s, c) == *model)
            .unwrap_or(0)
    }
}

fn cycle_next<T: Copy + PartialEq>(slice: &[T], current: T) -> T {
    let idx = slice.iter().position(|&v| v == current).unwrap_or(0);
    slice[(idx + 1) % slice.len()]
}

fn line_path_2(a: Point, b: Point) -> Path {
    let mut p = Path::new();
    p.move_to(a);
    p.line_to(b);
    p
}

fn tool_chip(ui: &mut Ui, t: &Tokens, id: Id, label: &str, active: bool) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let tc = t.chrome.toggle;
    let base_fill = if active {
        t.tone(tc.active_fill)
    } else {
        t.tone(tc.fill)
    };
    let fill = base_fill
        .mix(t.tone(tc.hover_fill), h * if active { 0.25 } else { 1.0 })
        .mix(t.tone(Tone::Well), p * 0.2);
    let ink = if active {
        t.tone(tc.active_ink)
    } else {
        t.tone(tc.ink)
    };
    let mut el = row([ink_text(t, label, Type::Caption, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .h(t.size.control)
        .pad((t.space.s, 0.0))
        .radius(t.radius.control)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(label, "button"))
        .focusable()
        .id(id);
    if ui.focus_visible(id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    }
    (el, clicked)
}
