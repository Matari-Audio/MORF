//! Shared informative plot primitives: frequency/dB axis tick builders, hover crosshairs,
//! cursor/corner readouts, non-occluding band-focus handle rails, and labeled reference guides.

use morf::geometry::{Point, Rect as GeoRect};
use morf::prelude::{
    A11y, Align, Color, Cursor, El, Font, Id, IntoEl, Len, Vec2, block, col, row, stack,
};
use morf::raw::{CanvasKey, Draw, Path, StrokeStyle, canvas_keyed};
use morf::{DrawFont, DrawText, DrawTextAlign};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{AxisScale, Face, Tokens, Tone, Type, container, ink_text};

/// Formats a frequency in Hz as a compact axis tick label (`"20"`, `"100"`, `"1k"`, `"2.5k"`,
/// `"10k"`), built on [`AxisScale::AUDIO`].
#[must_use]
pub fn format_hz(hz: f64) -> String {
    if !hz.is_finite() || hz <= 0.0 {
        return "0".to_string();
    }
    AxisScale::AUDIO.text(hz)
}

/// Builds logarithmic frequency `(place, label)` ticks across `min_hz..=max_hz` (typically
/// `20.0..=20_000.0`) using [`AxisScale::log`]. Places lie in `0.0..=1.0`.
#[must_use]
pub fn freq_axis(min_hz: f64, max_hz: f64) -> Vec<(f32, String)> {
    AxisScale::log(min_hz, max_hz).ticks()
}

/// Interior logarithmic frequency grid-line positions (`0.0..1.0`) for `ResponsePlotCanvas::grid`.
#[must_use]
pub fn freq_axis_grid(min_hz: f64, max_hz: f64) -> Vec<f64> {
    AxisScale::log(min_hz, max_hz)
        .grid(0)
        .into_iter()
        .map(f64::from)
        .collect()
}

fn format_db_tick(db: f64, show_plus: bool) -> String {
    // Normalize -0.0 to 0.0.
    let v = if db.abs() < 1e-6 { 0.0 } else { db };
    let sign = if show_plus && v > 0.0 { "+" } else { "" };
    if (v - v.round()).abs() < 0.005 {
        format!("{sign}{:.0}", v.round())
    } else {
        format!("{sign}{v:.1}")
    }
}

/// Builds linear dB `(place, label)` ticks from `top_db` (`place = 0.0`) to `floor_db`
/// (`place = 1.0`) in increments of `step_db`, aligned to `0 dB`.
///
/// Returns an empty list when `top_db` or `floor_db` is non-finite or degenerate, and falls back
/// to [`AxisScale::ticks`] when only `step_db` is non-positive or non-finite.
#[must_use]
pub fn db_axis(top_db: f64, floor_db: f64, step_db: f64) -> Vec<(f32, String)> {
    if !top_db.is_finite()
        || !floor_db.is_finite()
        || (top_db - floor_db).abs() <= f64::from(f32::EPSILON)
    {
        return Vec::new();
    }
    let scale = AxisScale::linear(top_db, floor_db);
    if !step_db.is_finite() || step_db <= 1e-6 {
        return scale.ticks();
    }
    let lo = top_db.min(floor_db);
    let hi = top_db.max(floor_db);
    let show_plus = hi > 0.0;
    let k_lo = (lo / step_db - 1e-9).ceil() as i64;
    let k_hi = (hi / step_db + 1e-9).floor() as i64;
    // Guard against absurdly fine step_db producing millions of ticks.
    if k_hi.saturating_sub(k_lo) > 512 {
        return scale.ticks();
    }
    let mut ticks: Vec<(f32, String)> = (k_lo..=k_hi)
        .map(|k| {
            let db = (k as f64) * step_db;
            let place = scale.place(db).clamp(0.0, 1.0) as f32;
            (place, format_db_tick(db, show_plus))
        })
        .collect();
    ticks.sort_by(|a, b| a.0.total_cmp(&b.0));
    ticks
}

/// Interior linear dB grid-line positions (`0.0 < y < 1.0`) for `ResponsePlotCanvas::grid`.
#[must_use]
pub fn db_axis_grid(top_db: f64, floor_db: f64, step_db: f64) -> Vec<f64> {
    db_axis(top_db, floor_db, step_db)
        .into_iter()
        .map(|(y, _)| f64::from(y))
        .filter(|y| (1e-5..1.0 - 1e-5).contains(y))
        .collect()
}

/// Hairline X/Y hover cursor overlay for any normalized (`0..=1`) plot area.
#[derive(Clone, Debug)]
pub struct PlotCrosshair {
    /// Normalized cursor position `(x, y)` in `0.0..=1.0` (`y = 0.0` at top).
    pub pos: (f32, f32),
    pub color: Color,
    pub width: f32,
    pub dashed: bool,
    pub dot_radius: f32,
    pub dot_color: Option<Color>,
}

impl PlotCrosshair {
    /// Creates a crosshair themed from `t` at normalized `(x, y)` inside the plot.
    #[must_use]
    pub fn from_tokens(t: &Tokens, pos: (f32, f32)) -> Self {
        Self {
            pos,
            color: t.tone(Tone::Dim).with_alpha(0.65),
            width: t.stroke.hairline,
            dashed: true,
            dot_radius: t.size.dot * 0.5,
            dot_color: Some(t.tone(Tone::Accent)),
        }
    }

    #[must_use]
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    #[must_use]
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    #[must_use]
    pub fn dashed(mut self, dashed: bool) -> Self {
        self.dashed = dashed;
        self
    }

    #[must_use]
    pub fn solid(mut self) -> Self {
        self.dashed = false;
        self
    }

    #[must_use]
    pub fn dot(mut self, radius: f32, color: Color) -> Self {
        self.dot_radius = radius;
        self.dot_color = Some(color);
        self
    }

    #[must_use]
    pub fn no_dot(mut self) -> Self {
        self.dot_color = None;
        self
    }

    #[must_use]
    pub fn key(&self) -> u64 {
        CanvasKey::new(0x504C_5848)
            .f32(self.pos.0)
            .f32(self.pos.1)
            .color(self.color)
            .f32(self.width)
            .bool(self.dashed)
            .f32(self.dot_radius)
            .opt_color(self.dot_color)
            .finish()
    }

    /// Renders the crosshair as a pass-through layer filling the plot.
    #[must_use]
    pub fn el(self) -> El {
        let key = self.key();
        canvas_keyed(key, move |r| {
            let (nx, ny) = self.pos;
            if r.w <= 0.0 || r.h <= 0.0 || !nx.is_finite() || !ny.is_finite() {
                return Vec::new();
            }
            let x = r.x + nx.clamp(0.0, 1.0) * r.w;
            let y = r.y + ny.clamp(0.0, 1.0) * r.h;
            let mut st = stroke(self.width, false);
            if self.dashed {
                st.dash = vec![4.0, 3.0];
            }
            let mut draws = Vec::with_capacity(3);
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(x, r.y), Point::new(x, r.y + r.h)]),
                solid(self.color),
                st.clone(),
            ));
            draws.push(Draw::stroke(
                Path::polyline(&[Point::new(r.x, y), Point::new(r.x + r.w, y)]),
                solid(self.color),
                st,
            ));
            if let Some(dot_ink) = self.dot_color
                && self.dot_radius > 0.0
            {
                draws.push(Draw::fill(
                    disc(Point::new(x, y), self.dot_radius),
                    solid(dot_ink),
                ));
            }
            draws
        })
        .full()
        .pass_through()
    }
}

impl IntoEl for PlotCrosshair {
    fn into_el(self) -> El {
        self.el()
    }
}

/// Placement for an [`AxisReadout`] pill over a plot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ReadoutAnchor {
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
    /// Floats beside normalized `pos` (`0..=1`) inside a plot of `size` logical px, flipping
    /// quadrant automatically so it stays inside the plot bounds.
    Cursor {
        pos: (f32, f32),
        size: Vec2,
    },
}

/// Formatted `(x_label, y_label)` readout pill for spectrum, EQ, dynamics, and envelope plots.
#[derive(Clone, Debug)]
pub struct AxisReadout<'t> {
    t: &'t Tokens,
    x_label: String,
    y_label: String,
    separator: &'static str,
    reserve: Option<String>,
    anchor: ReadoutAnchor,
}

impl<'t> AxisReadout<'t> {
    /// Creates a readout pill displaying `x_label` and `y_label` separated by `" · "`.
    #[must_use]
    pub fn new(t: &'t Tokens, x_label: impl Into<String>, y_label: impl Into<String>) -> Self {
        Self {
            t,
            x_label: x_label.into(),
            y_label: y_label.into(),
            separator: " · ",
            reserve: None,
            anchor: ReadoutAnchor::TopRight,
        }
    }

    #[must_use]
    pub const fn separator(mut self, sep: &'static str) -> Self {
        self.separator = sep;
        self
    }

    /// Reserves layout width for the widest expected string to prevent readout jitter.
    #[must_use]
    pub fn reserve(mut self, sample: impl Into<String>) -> Self {
        self.reserve = Some(sample.into());
        self
    }

    #[must_use]
    pub const fn anchor(mut self, anchor: ReadoutAnchor) -> Self {
        self.anchor = anchor;
        self
    }

    /// Anchors the pill beside the normalized cursor point `pos` inside a plot of `size` px.
    #[must_use]
    pub const fn at_cursor(mut self, pos: (f32, f32), size: Vec2) -> Self {
        self.anchor = ReadoutAnchor::Cursor { pos, size };
        self
    }

    /// Renders the readout pill as a pass-through overlay element.
    #[must_use]
    pub fn el(self) -> El {
        let t = self.t;
        let combined = match (self.x_label.is_empty(), self.y_label.is_empty()) {
            (false, false) => format!("{}{}{}", self.x_label, self.separator, self.y_label),
            (false, true) => self.x_label,
            (true, false) => self.y_label,
            (true, true) => String::new(),
        };
        let mut label = ink_text(t, combined, Type::Label, Face::Mono, t.tone(Tone::Ink)).lines(1);
        if let Some(sample) = &self.reserve {
            label = label.reserve(sample.as_str());
        }
        let (ax, ay, dx, dy) = match self.anchor {
            ReadoutAnchor::TopRight => (Align::End, Align::Start, -t.space.s, t.space.s),
            ReadoutAnchor::TopLeft => (Align::Start, Align::Start, t.space.s, t.space.s),
            ReadoutAnchor::BottomRight => (Align::End, Align::End, -t.space.s, -t.space.s),
            ReadoutAnchor::BottomLeft => (Align::Start, Align::End, t.space.s, -t.space.s),
            ReadoutAnchor::Cursor { pos: (x, y), size } => {
                let beside = |at: f32, len: f32| {
                    let at = if at.is_finite() {
                        at.clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let len = if len.is_finite() { len.max(0.0) } else { 0.0 };
                    if at < 0.5 {
                        (Align::Start, at * len + t.space.l)
                    } else {
                        (Align::End, (at - 1.0) * len - t.space.l)
                    }
                };
                let ((ax, dx), (ay, dy)) = (beside(x, size.x), beside(y, size.y));
                (ax, ay, dx, dy)
            }
        };
        container::frosted(t, 1.0, [label])
            .anchor_xy(ax, ay)
            .nudge(dx, dy)
            .pass_through()
    }
}

impl IntoEl for AxisReadout<'_> {
    fn into_el(self) -> El {
        self.el()
    }
}

/// Which edge outside a plot hosts the dedicated [`BandFocusOverlay`] handle rail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandRailEdge {
    Top,
    Bottom,
}

/// Dimmed outside-band curtains, boundary hairlines, and a dedicated top/bottom handle rail
/// positioned strictly outside the plot edge so boundary grips never occlude edge curve knots.
#[derive(Clone, Debug)]
pub struct BandFocusOverlay {
    /// Normalized active band `(lo, hi)` in `0.0..=1.0`.
    pub range: (f32, f32),
    pub curtain_color: Color,
    pub line_color: Color,
    pub hot_color: Color,
    pub hair_w: f32,
    pub lo_hot: bool,
    pub hi_hot: bool,
    pub rail_edge: BandRailEdge,
    pub rail_height: f32,
    pub grip_width: f32,
    pub lo_tip: Option<String>,
    pub hi_tip: Option<String>,
}

impl BandFocusOverlay {
    /// Creates a band-focus overlay themed from `t` for normalized band `(lo, hi)`.
    #[must_use]
    pub fn from_tokens(t: &Tokens, range: (f32, f32)) -> Self {
        let raw_lo = if range.0.is_finite() {
            range.0.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let raw_hi = if range.1.is_finite() {
            range.1.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let (lo, hi) = (raw_lo.min(raw_hi), raw_lo.max(raw_hi));
        Self {
            range: (lo, hi),
            curtain_color: t.tone(Tone::Canvas).with_alpha(0.54),
            line_color: t.tone(Tone::Dim).with_alpha(0.75),
            hot_color: t.tone(Tone::Accent),
            hair_w: t.stroke.hairline,
            lo_hot: false,
            hi_hot: false,
            rail_edge: BandRailEdge::Top,
            rail_height: t.size.line.max(14.0),
            grip_width: t.space.m.max(8.0),
            lo_tip: None,
            hi_tip: None,
        }
    }

    #[must_use]
    pub fn curtain_color(mut self, color: Color) -> Self {
        self.curtain_color = color;
        self
    }

    #[must_use]
    pub fn line_color(mut self, color: Color) -> Self {
        self.line_color = color;
        self
    }

    #[must_use]
    pub fn hot_color(mut self, color: Color) -> Self {
        self.hot_color = color;
        self
    }

    #[must_use]
    pub const fn hot(mut self, lo_hot: bool, hi_hot: bool) -> Self {
        self.lo_hot = lo_hot;
        self.hi_hot = hi_hot;
        self
    }

    #[must_use]
    pub const fn rail_edge(mut self, edge: BandRailEdge) -> Self {
        self.rail_edge = edge;
        self
    }

    #[must_use]
    pub fn rail_height(mut self, height: f32) -> Self {
        self.rail_height = height.max(8.0);
        self
    }

    #[must_use]
    pub fn grip_width(mut self, width: f32) -> Self {
        self.grip_width = width.max(4.0);
        self
    }

    #[must_use]
    pub fn tips(mut self, lo_tip: impl Into<String>, hi_tip: impl Into<String>) -> Self {
        self.lo_tip = Some(lo_tip.into());
        self.hi_tip = Some(hi_tip.into());
        self
    }

    #[must_use]
    pub fn key(&self) -> u64 {
        CanvasKey::new(0x424E_4446)
            .f32(self.range.0)
            .f32(self.range.1)
            .color(self.curtain_color)
            .color(self.line_color)
            .color(self.hot_color)
            .f32(self.hair_w)
            .bool(self.lo_hot)
            .bool(self.hi_hot)
            .finish()
    }

    /// Pass-through curtains and boundary hairlines to layer directly over the plot canvas.
    #[must_use]
    pub fn overlay_el(&self) -> El {
        let key = self.key();
        let raw_lo = if self.range.0.is_finite() {
            self.range.0.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let raw_hi = if self.range.1.is_finite() {
            self.range.1.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let (lo, hi) = (raw_lo.min(raw_hi), raw_lo.max(raw_hi));
        let curtain = self.curtain_color;
        let lo_col = if self.lo_hot {
            self.hot_color
        } else {
            self.line_color
        };
        let hi_col = if self.hi_hot {
            self.hot_color
        } else {
            self.line_color
        };
        let hair_w = self.hair_w;
        canvas_keyed(key, move |r| {
            if r.w <= 0.0 || r.h <= 0.0 {
                return Vec::new();
            }
            let mut draws = Vec::with_capacity(4);
            let lx = r.x + lo * r.w;
            let hx = r.x + hi * r.w;
            if lo > 1e-4 {
                let mut left = Path::new();
                left.rect(GeoRect::new(r.x, r.y, lx - r.x, r.h));
                draws.push(Draw::fill(left, solid(curtain)));
                draws.push(Draw::stroke(
                    Path::polyline(&[Point::new(lx, r.y), Point::new(lx, r.y + r.h)]),
                    solid(lo_col),
                    stroke(hair_w, false),
                ));
            }
            if hi < 1.0 - 1e-4 {
                let mut right = Path::new();
                right.rect(GeoRect::new(hx, r.y, (r.x + r.w - hx).max(0.0), r.h));
                draws.push(Draw::fill(right, solid(curtain)));
                draws.push(Draw::stroke(
                    Path::polyline(&[Point::new(hx, r.y), Point::new(hx, r.y + r.h)]),
                    solid(hi_col),
                    stroke(hair_w, false),
                ));
            }
            draws
        })
        .full()
        .pass_through()
    }

    /// Dedicated horizontal grip rail meant to sit outside the top or bottom edge of a plot so
    /// boundary handles never overlap edge curve knots.
    #[must_use]
    pub fn handle_rail(&self, t: &Tokens, lo_id: Id, hi_id: Id, width_px: f32) -> El {
        let raw_lo = if self.range.0.is_finite() {
            self.range.0.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let raw_hi = if self.range.1.is_finite() {
            self.range.1.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let (lo, hi) = (raw_lo.min(raw_hi), raw_lo.max(raw_hi));
        let w = if width_px.is_finite() {
            width_px.max(0.0)
        } else {
            0.0
        };
        let grip_w = self.grip_width;
        let rail_h = self.rail_height;
        let max_x = (w - grip_w).max(0.0);
        let lo_x = (lo * w - 0.5 * grip_w).clamp(0.0, max_x);
        let hi_x = (hi * w - 0.5 * grip_w).clamp(0.0, max_x);

        // Active span bar along the rail track.
        let share = |part: f32| block(0.0, Len::Fill).basis(0.0).grow(part.max(0.0));
        let span_bar = row([
            share(lo),
            share(hi - lo).fill(t.tone(Tone::Accent).with_alpha(0.32)),
            share(1.0 - hi),
        ])
        .align(Align::Stretch)
        .w(Len::Fill)
        .h(t.stroke.bold)
        .anchor_xy(Align::Start, Align::Center)
        .pass_through();

        let make_grip = |id: Id, x: f32, hot: bool, name: &'static str, tip: Option<&str>| {
            let ink = if hot { self.hot_color } else { self.line_color };
            let mut el = stack([block(t.stroke.bold, Len::Fill)
                .fill(ink)
                .anchor_xy(Align::Center, Align::Start)
                .pass_through()])
            .w(grip_w)
            .h(rail_h)
            .cursor(Cursor::EwResize)
            .a11y(A11y::new(name, "slider"))
            .id(id)
            .anchor_xy(Align::Start, Align::Start)
            .nudge(x, 0.0);
            if let Some(tip) = tip {
                el = el.tip(tip);
            }
            el
        };

        let lo_grip = make_grip(
            lo_id,
            lo_x,
            self.lo_hot,
            "Band low boundary",
            self.lo_tip.as_deref(),
        );
        let hi_grip = make_grip(
            hi_id,
            hi_x,
            self.hi_hot,
            "Band high boundary",
            self.hi_tip.as_deref(),
        );

        stack([span_bar, lo_grip, hi_grip])
            .fill(t.tone(Tone::Well))
            .w(Len::Fill)
            .h(rail_h)
            .fixed()
    }

    /// Composes `plot` with the pass-through focus overlay inside the plot body and the dedicated
    /// handle rail strictly outside the top or bottom edge (zero geometric overlap with edge knots).
    #[must_use]
    pub fn wrap(self, t: &Tokens, plot: El, lo_id: Id, hi_id: Id, width_px: f32) -> El {
        let rail = self.handle_rail(t, lo_id, hi_id, width_px);
        let body = stack([plot, self.overlay_el()])
            .w(Len::Fill)
            .grow(1.0)
            .min_h(0.0);
        let children = match self.rail_edge {
            BandRailEdge::Top => [rail, body],
            BandRailEdge::Bottom => [body, rail],
        };
        col(children).w(Len::Fill).h(Len::Fill)
    }
}

/// Orientation of a [`ReferenceGuide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuideOrientation {
    /// Horizontal line at normalized `pos` (`0.0` top .. `1.0` bottom).
    Horizontal,
    /// Vertical line at normalized `pos` (`0.0` left .. `1.0` right).
    Vertical,
}

/// Labeled dashed or solid reference guide for threshold, unity, zero, or note-off markers.
#[derive(Clone, Debug)]
pub struct ReferenceGuide {
    pub orientation: GuideOrientation,
    /// Normalized position along the perpendicular axis (`0.0..=1.0`).
    pub pos: f32,
    pub label: Option<String>,
    pub color: Color,
    pub label_color: Color,
    pub backdrop_color: Color,
    pub width: f32,
    pub dashed: bool,
    pub font: Option<Font>,
    pub font_size: f32,
    pub pill_radius: f32,
    /// Places the label near the trailing edge (right / bottom) when `true`, or leading edge
    /// (left / top) when `false`.
    pub label_end: bool,
}

impl ReferenceGuide {
    /// Creates a dashed horizontal guide at normalized height `y` (`0.0` top .. `1.0` bottom).
    #[must_use]
    pub fn horizontal(t: &Tokens, y: f32) -> Self {
        Self::new(t, GuideOrientation::Horizontal, y, true)
    }

    /// Creates a dashed vertical guide at normalized position `x` (`0.0` left .. `1.0` right).
    #[must_use]
    pub fn vertical(t: &Tokens, x: f32) -> Self {
        Self::new(t, GuideOrientation::Vertical, x, false)
    }

    fn new(t: &Tokens, orientation: GuideOrientation, pos: f32, label_end: bool) -> Self {
        Self {
            orientation,
            pos,
            label: None,
            color: t.tone(Tone::Dim).with_alpha(0.75),
            label_color: t.tone(Tone::Ink),
            backdrop_color: t.tone(Tone::Well).with_alpha(0.84),
            width: t.stroke.hairline,
            dashed: true,
            font: t.fonts.get(Face::Mono).cloned(),
            font_size: t.text.micro,
            pill_radius: t.radius.control,
            label_end,
        }
    }

    #[must_use]
    pub fn label(mut self, text: impl Into<String>) -> Self {
        self.label = Some(text.into());
        self
    }

    #[must_use]
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    #[must_use]
    pub fn label_color(mut self, color: Color) -> Self {
        self.label_color = color;
        self
    }

    #[must_use]
    pub fn backdrop_color(mut self, color: Color) -> Self {
        self.backdrop_color = color;
        self
    }

    #[must_use]
    pub fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    #[must_use]
    pub fn dashed(mut self, dashed: bool) -> Self {
        self.dashed = dashed;
        self
    }

    #[must_use]
    pub fn solid(mut self) -> Self {
        self.dashed = false;
        self
    }

    #[must_use]
    pub const fn label_start(mut self) -> Self {
        self.label_end = false;
        self
    }

    #[must_use]
    pub const fn label_end(mut self) -> Self {
        self.label_end = true;
        self
    }

    #[must_use]
    pub fn key(&self) -> u64 {
        let mut k = CanvasKey::new(0x5245_4647)
            .u64(u64::from(self.orientation == GuideOrientation::Vertical))
            .f32(self.pos)
            .color(self.color)
            .color(self.label_color)
            .color(self.backdrop_color)
            .f32(self.width)
            .bool(self.dashed)
            .font(self.font.as_ref())
            .f32(self.font_size)
            .f32(self.pill_radius)
            .bool(self.label_end);
        if let Some(lbl) = &self.label {
            k = k.u64(1).str(lbl);
        } else {
            k = k.u64(0);
        }
        k.finish()
    }

    /// Renders the guide line and optional label pill as a pass-through layer filling the plot.
    #[must_use]
    pub fn el(self) -> El {
        let key = self.key();
        canvas_keyed(key, move |r| {
            if r.w <= 0.0 || r.h <= 0.0 || !self.pos.is_finite() || !(0.0..=1.0).contains(&self.pos)
            {
                return Vec::new();
            }
            let mut st = StrokeStyle {
                ..stroke(self.width, false)
            };
            if self.dashed {
                st.dash = vec![5.0, 4.0];
            }
            let mut draws = Vec::with_capacity(3);
            let (a, b) = match self.orientation {
                GuideOrientation::Horizontal => {
                    let y = r.y + self.pos * r.h;
                    (Point::new(r.x, y), Point::new(r.x + r.w, y))
                }
                GuideOrientation::Vertical => {
                    let x = r.x + self.pos * r.w;
                    (Point::new(x, r.y), Point::new(x, r.y + r.h))
                }
            };
            draws.push(Draw::stroke(Path::polyline(&[a, b]), solid(self.color), st));

            if let Some(text) = &self.label
                && !text.trim().is_empty()
            {
                let draw_font: Option<DrawFont> = self.font.as_ref().and_then(Font::draw_font);
                let weight = self.font.as_ref().map_or(400, |f| f.weight);
                let size_px = self.font_size.max(8.0);
                let text_w = match &draw_font {
                    Some(df) => df.measure_width(text, size_px, &[], weight).max(0.0),
                    None => text.chars().count() as f32 * size_px * 0.56,
                };
                let pill_w = (text_w + 8.0).ceil();
                let pill_h = (size_px + 5.0).ceil();
                let margin = 4.0;
                let (px, py) = match self.orientation {
                    GuideOrientation::Horizontal => {
                        let x = if self.label_end {
                            (r.x + r.w - pill_w - margin).max(r.x + margin)
                        } else {
                            r.x + margin
                        };
                        let y = (a.y - pill_h - 2.0).clamp(
                            r.y + margin,
                            (r.y + r.h - pill_h - margin).max(r.y + margin),
                        );
                        (x, y)
                    }
                    GuideOrientation::Vertical => {
                        let x = (a.x + 4.0).clamp(
                            r.x + margin,
                            (r.x + r.w - pill_w - margin).max(r.x + margin),
                        );
                        let y = if self.label_end {
                            (r.y + r.h - pill_h - margin).max(r.y + margin)
                        } else {
                            r.y + margin
                        };
                        (x, y)
                    }
                };
                let pill_rect = GeoRect::new(px, py, pill_w, pill_h);
                let mut bg = Path::new();
                bg.rounded_rect(pill_rect, self.pill_radius.max(0.0));
                draws.push(Draw::fill(bg, solid(self.backdrop_color)));
                draws.push(Draw::text_styled(
                    DrawText::in_rect(
                        pill_rect,
                        text.clone(),
                        size_px,
                        self.label_color.to_linear_rgba().to_array(),
                    )
                    .font_opt(draw_font)
                    .weight(weight)
                    .align(DrawTextAlign::Center),
                ));
            }
            draws
        })
        .full()
        .pass_through()
    }
}

impl IntoEl for ReferenceGuide {
    fn into_el(self) -> El {
        self.el()
    }
}
