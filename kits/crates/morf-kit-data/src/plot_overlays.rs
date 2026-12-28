//! Shared informative plot primitives: frequency/dB axis tick builders, hover crosshairs,
//! cursor/corner readouts, non-occluding band-focus handle rails, and labeled reference guides.

use morf::geometry::{Point, Rect as GeoRect};
use morf::prelude::{
    A11y, Align, Color, Cursor, El, Font, Id, IntoEl, Len, Vec2, block, col, row, stack,
};
use morf::raw::{CanvasKey, ColorStop, Draw, Gradient, Paint, Path, StrokeStyle, canvas_keyed};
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

/// Orientation of a [`BandFocusOverlay`] range axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BandOrientation {
    /// Range spans horizontally along X (`0.0` left .. `1.0` right; reversed when
    /// [`BandFocusOverlay::flip_axis`] is enabled), with vertical boundary lines,
    /// [`Cursor::EwResize`], and [`BandRailEdge::Top`] / [`BandRailEdge::Bottom`] grip tabs.
    #[default]
    Horizontal,
    /// Range spans vertically along Y (`0.0` top .. `1.0` bottom; or `0.0` bottom .. `1.0` top
    /// when [`BandFocusOverlay::flip_axis`] is enabled, e.g. vertical frequency plots with low
    /// frequencies at the bottom), with horizontal boundary lines, [`Cursor::NsResize`], and
    /// [`BandRailEdge::Left`] / [`BandRailEdge::Right`] grip tabs.
    Vertical,
}

impl BandOrientation {
    /// Resize cursor corresponding to this range axis.
    #[must_use]
    pub const fn cursor(self) -> Cursor {
        match self {
            Self::Horizontal => Cursor::EwResize,
            Self::Vertical => Cursor::NsResize,
        }
    }

    /// Default edge hosting grip tabs or an external handle rail for this orientation.
    #[must_use]
    pub const fn default_edge(self) -> BandRailEdge {
        match self {
            Self::Horizontal => BandRailEdge::Top,
            Self::Vertical => BandRailEdge::Left,
        }
    }
}

/// Which edge of a plot hosts the [`BandFocusOverlay`] handle rail or edge grip tabs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BandRailEdge {
    Top,
    Bottom,
    Left,
    Right,
}

/// Full-length draggable limits with an inline grip and a dimmed outside region.
///
/// # Axis Mapping
///
/// `range` is a normalized `(lo, hi)` pair in `0.0..=1.0` (`lo <= hi`).
/// - With `flip_axis == false` (default): `0.0` maps to the leading screen edge (left for
///   [`BandOrientation::Horizontal`], top for [`BandOrientation::Vertical`]) and `1.0` maps to
///   the trailing screen edge (right / bottom).
/// - With `flip_axis == true`: `0.0` maps to the trailing screen edge (bottom for vertical
///   low-at-bottom frequency plots, right for horizontal) and `1.0` maps to the leading screen
///   edge (`screen = 1.0 - norm`).
///
/// # Knot Hit-Testing Priority
///
/// To make the **entire** boundary line draggable without ever stealing clicks from curve knots
/// placed near a boundary, layer the plot in this order (or call
/// [`Self::wrap_with_interactive_lines`]):
/// 1. Pass-through backdrop, grid, and traces.
/// 2. [`Self::underlay_handles`] (alias [`Self::boundary_handles_el`]) — full-length `14–16 px`
///    interactive boundary hit strips clamped inside plot bounds.
/// 3. Interactive curve / knot hit targets — placed **above** the underlay strips so knots
///    always win pointer hits.
/// 4. [`Self::overlay_visuals`] — pass-through grips, rules and readout.
///
/// For plots that keep handles strictly outside the plot area, [`Self::wrap`] and
/// [`Self::handle_rail`] place the wedge handles on a dedicated rail outside `rail_edge`.
#[derive(Clone, Debug)]
pub struct BandFocusOverlay {
    /// Normalized active band `(lo, hi)` in `0.0..=1.0`.
    pub range: (f32, f32),
    /// Range axis orientation (`Horizontal` by default).
    pub orientation: BandOrientation,
    /// When `true`, maps `0.0` to the trailing edge (bottom/right) and `1.0` to the leading edge
    /// (top/left), matching vertical plots with low frequencies at the bottom.
    pub flip_axis: bool,
    pub curtain_color: Color,
    pub line_color: Color,
    pub hot_color: Color,
    pub edge_tint_color: Color,
    pub tab_surface_color: Color,
    pub tab_ink_color: Color,
    pub tab_hot_ink_color: Color,
    pub tab_radius: f32,
    pub hair_w: f32,
    pub hot_line_w: f32,
    pub hit_strip_width: f32,
    /// Whether the highlighted boundary is currently captured.
    pub dragging: bool,
    /// Reserved scale lane at the plot edge, zero for an inline grip.
    pub scale_depth: f32,
    /// Accessible names for each endpoint.
    pub boundary_names: (&'static str, &'static str),
    pub lo_hot: bool,
    pub hi_hot: bool,
    pub rail_edge: BandRailEdge,
    pub rail_height: f32,
    pub grip_width: f32,
    pub lo_tip: Option<String>,
    pub hi_tip: Option<String>,
    pub lo_label: Option<String>,
    pub hi_label: Option<String>,
    pub label_font: Option<Font>,
    pub label_font_size: f32,
    pub label_backdrop_color: Color,
    pub label_ink_color: Color,
}

/// Rim tint for external rail pointers.
const NARROWED_BAR_ACCENT_MIX: f32 = 0.42;

#[derive(Clone, Copy)]
struct WedgeStyle {
    orientation: BandOrientation,
    edge: BandRailEdge,
    inward_sign: f32,
    hot: bool,
    surface: Color,
    line_color: Color,
    hot_color: Color,
    hair_w: f32,
    depth: f32,
}

/// Emits the filled/stroked chamfered quad for external-rail wedges.
fn push_wedge_quad(draws: &mut Vec<Draw>, pts: [Point; 4], st: WedgeStyle) {
    let mut path = Path::new();
    path.move_to(pts[0]);
    for &p in &pts[1..] {
        path.line_to(p);
    }
    path.close();
    if st.hot {
        draws.push(Draw::fill(path, solid(st.hot_color)));
    } else {
        let fill_col = st.surface.mix(st.line_color, 0.35);
        let rim_col = st.line_color.mix(st.hot_color, NARROWED_BAR_ACCENT_MIX);
        draws.push(Draw::fill(path.clone(), solid(fill_col)));
        draws.push(Draw::stroke(
            path,
            solid(rim_col),
            stroke(st.hair_w.min(1.0), false),
        ));
    }
}

/// Builds the 4 chamfered wedge corners in `(along, cross)` coordinates and maps to `(x, y)`.
fn wedge_quad(
    orientation: BandOrientation,
    a0: f32,
    (a_min, a_max): (f32, f32),
    along_signed: f32,
    edge_c: f32,
    depth_signed: f32,
) -> [Point; 4] {
    let pt = |a: f32, c: f32| match orientation {
        BandOrientation::Horizontal => Point::new(a, c),
        BandOrientation::Vertical => Point::new(c, a),
    };
    let shoulder = (a0 + along_signed * 0.72).clamp(a_min, a_max);
    let tip = (a0 + along_signed).clamp(a_min, a_max);
    [
        pt(a0, edge_c),
        pt(shoulder, edge_c),
        pt(tip, edge_c + depth_signed * 0.38),
        pt(a0, edge_c + depth_signed),
    ]
}
/// Draws a sleek inward-pointing acoustic pointer inside an external [`BandFocusOverlay::handle_rail`]
/// cell, flush against the plot-facing edge of the rail.
fn draw_rail_wedge(draws: &mut Vec<Draw>, rect: GeoRect, st: WedgeStyle) {
    if rect.w <= 2.0 || rect.h <= 2.0 {
        return;
    }
    let inset = 1.0_f32.min(0.15 * rect.w.min(rect.h));
    let (a_start, axis_len, c_start, cross_len) = match st.orientation {
        BandOrientation::Horizontal => (rect.x, rect.w, rect.y, rect.h),
        BandOrientation::Vertical => (rect.y, rect.h, rect.x, rect.w),
    };
    let a0 = if st.inward_sign > 0.0 {
        a_start + inset
    } else {
        a_start + axis_len - inset
    };
    let along = (axis_len - 2.0 * inset).max(1.0);
    let depth = (cross_len - 2.0 * inset).clamp(1.0, st.depth.max(1.0));
    let far_edge = matches!(
        (st.orientation, st.edge),
        (BandOrientation::Horizontal, BandRailEdge::Bottom)
            | (BandOrientation::Vertical, BandRailEdge::Right)
    );
    let (base_c, es) = if far_edge {
        (c_start + inset, 1.0)
    } else {
        (c_start + cross_len - inset, -1.0)
    };
    let pts = wedge_quad(
        st.orientation,
        a0,
        (f32::NEG_INFINITY, f32::INFINITY),
        st.inward_sign * along,
        base_c,
        es * depth,
    );
    push_wedge_quad(draws, pts, st);
}

#[derive(Clone, Copy, PartialEq)]
enum BandLayer {
    All,
    Curtains,
    Controls,
    EmptyBand,
}

impl BandFocusOverlay {
    /// Underlay for data plots that keep ticks and editable knots above the dimming.
    #[must_use]
    pub fn curtains(&self, empty: bool) -> El {
        self.render_visual_layer(
            true,
            if empty {
                BandLayer::EmptyBand
            } else {
                BandLayer::Curtains
            },
        )
    }
    /// Foreground for a plot that already painted its curtains.
    #[must_use]
    pub fn inline_controls(&self) -> El {
        self.render_visual_layer(true, BandLayer::Controls)
    }

    /// Creates a band-focus overlay themed from `t` for normalized band `(lo, hi)`.
    ///
    /// Defaults to [`BandOrientation::Horizontal`], `flip_axis = false`, and
    /// [`BandRailEdge::Top`]. All colours, strokes, radii, and typography derive strictly from
    /// `t`.
    #[must_use]
    pub fn from_tokens(t: &Tokens, range: (f32, f32)) -> Self {
        let (lo, hi) = Self::sanitize_pair(range);
        let hair = t.stroke.hairline;
        Self {
            range: (lo, hi),
            orientation: BandOrientation::Horizontal,
            flip_axis: false,
            curtain_color: t.tone(Tone::Well).with_alpha(0.60),
            line_color: t.tone(Tone::Dim),
            hot_color: t.tone(Tone::Accent),
            edge_tint_color: t.tone(Tone::Accent).with_alpha(0.16),
            tab_surface_color: t.tone(Tone::Raised),
            tab_ink_color: t.tone(Tone::Ink),
            tab_hot_ink_color: t.tone(Tone::OnAccent),
            tab_radius: t.radius.control.min(t.space.xs),
            hair_w: hair,
            hot_line_w: t.stroke.regular,
            hit_strip_width: t.space.xl.clamp(14.0, 16.0),
            dragging: false,
            scale_depth: 0.0,
            boundary_names: ("Band low boundary", "Band high boundary"),
            lo_hot: false,
            hi_hot: false,
            rail_edge: BandRailEdge::Top,
            rail_height: t.size.line.max(14.0),
            grip_width: t.space.l.max(12.0),
            lo_tip: None,
            hi_tip: None,
            lo_label: None,
            hi_label: None,
            label_font: t.fonts.get(Face::Mono).cloned(),
            label_font_size: t.text.label,
            label_backdrop_color: t.tone(Tone::Raised),
            label_ink_color: t.tone(Tone::Ink),
        }
    }

    fn sanitize_pair(range: (f32, f32)) -> (f32, f32) {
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
        (raw_lo.min(raw_hi), raw_lo.max(raw_hi))
    }

    const fn effective_edge(&self) -> BandRailEdge {
        match (self.orientation, self.rail_edge) {
            (BandOrientation::Horizontal, BandRailEdge::Top | BandRailEdge::Left) => {
                BandRailEdge::Top
            }
            (BandOrientation::Horizontal, BandRailEdge::Bottom | BandRailEdge::Right) => {
                BandRailEdge::Bottom
            }
            (BandOrientation::Vertical, BandRailEdge::Left | BandRailEdge::Top) => {
                BandRailEdge::Left
            }
            (BandOrientation::Vertical, BandRailEdge::Right | BandRailEdge::Bottom) => {
                BandRailEdge::Right
            }
        }
    }

    const fn screen_of(&self, norm: f32) -> f32 {
        if self.flip_axis { 1.0 - norm } else { norm }
    }

    const fn inward_signs(&self) -> (f32, f32) {
        if self.flip_axis {
            (-1.0, 1.0)
        } else {
            (1.0, -1.0)
        }
    }

    /// Sets the range axis orientation, updating an orthogonal `rail_edge` to the orientation's
    /// default edge.
    #[must_use]
    pub const fn orientation(mut self, orientation: BandOrientation) -> Self {
        self.orientation = orientation;
        self.rail_edge = self.effective_edge();
        self
    }

    /// Selects [`BandOrientation::Horizontal`] (`0.0` left .. `1.0` right).
    #[must_use]
    pub const fn horizontal(self) -> Self {
        self.orientation(BandOrientation::Horizontal)
    }

    /// Selects [`BandOrientation::Vertical`] (`0.0` top .. `1.0` bottom, or bottom-to-top with
    /// [`Self::flip_axis`]).
    #[must_use]
    pub const fn vertical(self) -> Self {
        self.orientation(BandOrientation::Vertical)
    }

    /// Reverses normalized-to-screen mapping (`screen = 1.0 - norm`) when `flip` is `true`.
    ///
    /// Use `.vertical().flip_axis(true)` for vertical frequency plots where `0.0` (low frequency)
    /// sits at the bottom and `1.0` (high frequency) sits at the top.
    #[must_use]
    pub const fn flip_axis(mut self, flip: bool) -> Self {
        self.flip_axis = flip;
        self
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

    /// Sets the subtle inner passband edge tint painted while hovering or dragging a boundary.
    #[must_use]
    pub fn edge_tint_color(mut self, color: Color) -> Self {
        self.edge_tint_color = color;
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

    /// Sets the thickness (in logical px) of the full-length draggable boundary hit strips built
    /// by [`Self::underlay_handles`] / [`Self::boundary_handles_el`].
    #[must_use]
    pub fn hit_strip_width(mut self, width: f32) -> Self {
        self.hit_strip_width = width.max(6.0);
        self
    }

    #[must_use]
    pub fn tips(mut self, lo_tip: impl Into<String>, hi_tip: impl Into<String>) -> Self {
        self.lo_tip = Some(lo_tip.into());
        self.hi_tip = Some(hi_tip.into());
        self
    }

    /// Sets optional formatted readout labels (e.g. `"80 Hz"`, `"4.2 kHz"`) displayed subtly
    /// beside the grip tab while its boundary is hovered or dragged.
    #[must_use]
    pub fn labels(mut self, lo_label: impl Into<String>, hi_label: impl Into<String>) -> Self {
        self.lo_label = Some(lo_label.into());
        self.hi_label = Some(hi_label.into());
        self
    }

    /// Sets only the lower-boundary hover/drag label.
    #[must_use]
    pub fn lo_label(mut self, label: impl Into<String>) -> Self {
        self.lo_label = Some(label.into());
        self
    }

    /// Sets only the upper-boundary hover/drag label.
    #[must_use]
    pub fn hi_label(mut self, label: impl Into<String>) -> Self {
        self.hi_label = Some(label.into());
        self
    }

    fn key_with_tabs(&self, show_tabs: bool) -> u64 {
        let mut k = CanvasKey::new(0x424E_4446)
            .u64(u64::from(self.orientation == BandOrientation::Vertical))
            .u64(match self.effective_edge() {
                BandRailEdge::Top => 0,
                BandRailEdge::Bottom => 1,
                BandRailEdge::Left => 2,
                BandRailEdge::Right => 3,
            })
            .bool(self.flip_axis)
            .bool(show_tabs)
            .f32(self.range.0)
            .f32(self.range.1)
            .color(self.curtain_color)
            .color(self.line_color)
            .color(self.hot_color)
            .color(self.edge_tint_color)
            .color(self.tab_surface_color)
            .f32(self.tab_radius)
            .f32(self.hair_w)
            .f32(self.hot_line_w)
            .f32(self.grip_width)
            .bool(self.dragging)
            .f32(self.scale_depth)
            .color(self.tab_ink_color)
            .bool(self.lo_hot)
            .bool(self.hi_hot)
            .font(self.label_font.as_ref())
            .f32(self.label_font_size)
            .color(self.label_backdrop_color)
            .color(self.label_ink_color);
        if self.lo_hot
            && let Some(lbl) = &self.lo_label
        {
            k = k.u64(1).str(lbl);
        } else {
            k = k.u64(0);
        }
        if self.hi_hot
            && let Some(lbl) = &self.hi_label
        {
            k = k.u64(1).str(lbl);
        } else {
            k = k.u64(0);
        }
        k.finish()
    }

    #[must_use]
    pub fn key(&self) -> u64 {
        self.key_with_tabs(false)
    }

    fn render_visual_layer(&self, show_tabs: bool, layer: BandLayer) -> El {
        let key = CanvasKey::new(self.key_with_tabs(show_tabs))
            .u64(layer as u64)
            .finish();
        let (lo, hi) = Self::sanitize_pair(self.range);
        let s_lo = self.screen_of(lo);
        let s_hi = self.screen_of(hi);
        let s_min = s_lo.min(s_hi);
        let s_max = s_lo.max(s_hi);
        let (lo_inward, hi_inward) = self.inward_signs();
        let orientation = self.orientation;
        let edge = self.effective_edge();
        let curtain = self.curtain_color;
        let line_col = self.line_color;
        let hot_col = self.hot_color;
        let edge_tint = self.edge_tint_color;
        let tab_radius = self.tab_radius;
        let hair_w = self.hair_w;
        let dragging = self.dragging;
        let hot_line_w = if dragging { self.hot_line_w } else { hair_w };
        let grip_ink = self.tab_ink_color;
        let depth = self.scale_depth;
        let rail_surface = self.tab_surface_color;
        let values = depth > 0.0;
        let valid = rail_surface.0.a > 0.0;
        let strip = self.hit_strip_width;
        let grip_len = self.grip_width;
        let flipped = self.flip_axis;
        let lo_hot = self.lo_hot;
        let hi_hot = self.hi_hot;
        let lo_label = self.lo_label.clone();
        let hi_label = self.hi_label.clone();
        let label_font = self.label_font.clone();
        let label_size = self.label_font_size.max(8.0);
        let label_bg = self.label_backdrop_color;
        let label_ink = self.label_ink_color;

        canvas_keyed(key, move |r| {
            if r.w <= 0.0 || r.h <= 0.0 {
                return Vec::new();
            }
            let mut draws = Vec::with_capacity(16);
            let (axis_start, axis_len, cross_len) = match orientation {
                BandOrientation::Horizontal => (r.x, r.w, r.h),
                BandOrientation::Vertical => (r.y, r.h, r.w),
            };
            let p_min = axis_start + s_min * axis_len;
            let p_max = axis_start + s_max * axis_len;
            let p_lo = axis_start + s_lo * axis_len;
            let p_hi = axis_start + s_hi * axis_len;

            // 1. Dimmed outside-range curtains when narrowed.
            if layer == BandLayer::EmptyBand {
                let mut path = Path::new();
                path.rect(GeoRect::new(r.x, r.y, r.w, r.h));
                return vec![Draw::fill(path, solid(curtain))];
            }
            if layer != BandLayer::Controls && s_min > 1e-4 {
                let mut lead = Path::new();
                let rect = match orientation {
                    BandOrientation::Horizontal => GeoRect::new(r.x, r.y, p_min - r.x, r.h),
                    BandOrientation::Vertical => GeoRect::new(r.x, r.y, r.w, p_min - r.y),
                };
                lead.rect(rect);
                draws.push(Draw::fill(lead, solid(curtain)));
            }
            if layer != BandLayer::Controls && s_max < 1.0 - 1e-4 {
                let mut trail = Path::new();
                let rect = match orientation {
                    BandOrientation::Horizontal => {
                        GeoRect::new(p_max, r.y, (r.x + r.w - p_max).max(0.0), r.h)
                    }
                    BandOrientation::Vertical => {
                        GeoRect::new(r.x, p_max, r.w, (r.y + r.h - p_max).max(0.0))
                    }
                };
                trail.rect(rect);
                draws.push(Draw::fill(trail, solid(curtain)));
            }

            if layer == BandLayer::Curtains {
                return draws;
            }
            // 2. Subtle inner passband edge tint while hovering or dragging a boundary.
            if !show_tabs && (lo_hot || hi_hot) {
                let band_px = (p_max - p_min).max(0.0);
                let tint_w = (axis_len * 0.05).clamp(6.0, 24.0).min(0.5 * band_px);
                if tint_w > 0.5 {
                    let tint_rgba = edge_tint.to_linear_rgba().to_array();
                    let clear_rgba = edge_tint.with_alpha(0.0).to_linear_rgba().to_array();
                    for (pos, inward, is_hot) in
                        [(p_lo, lo_inward, lo_hot), (p_hi, hi_inward, hi_hot)]
                    {
                        if !is_hot {
                            continue;
                        }
                        let (a, b) = if inward > 0.0 {
                            (pos, (pos + tint_w).min(axis_start + axis_len))
                        } else {
                            ((pos - tint_w).max(axis_start), pos)
                        };
                        if b <= a + 0.5 {
                            continue;
                        }
                        let (rect, g0, g1) = match orientation {
                            BandOrientation::Horizontal => {
                                let rect = GeoRect::new(a, r.y, b - a, r.h);
                                let (x0, x1) = if inward > 0.0 { (a, b) } else { (b, a) };
                                (rect, Point::new(x0, r.y), Point::new(x1, r.y))
                            }
                            BandOrientation::Vertical => {
                                let rect = GeoRect::new(r.x, a, r.w, b - a);
                                let (y0, y1) = if inward > 0.0 { (a, b) } else { (b, a) };
                                (rect, Point::new(r.x, y0), Point::new(r.x, y1))
                            }
                        };
                        let mut wash = Path::new();
                        wash.rect(rect);
                        draws.push(Draw::fill(
                            wash,
                            Paint::Gradient(Gradient::linear(
                                g0,
                                g1,
                                vec![
                                    ColorStop {
                                        offset: 0.0,
                                        rgba: tint_rgba,
                                    },
                                    ColorStop {
                                        offset: 1.0,
                                        rgba: clear_rgba,
                                    },
                                ],
                            )),
                        ));
                    }
                }
            }

            let depth = depth.clamp(0.0, cross_len);
            let far = matches!(edge, BandRailEdge::Bottom | BandRailEdge::Right);

            let center = depth * 0.5;
            if depth > 0.0 && p_max > p_min && valid {
                let mut rail = Path::new();
                let width = depth;
                let cross = if far { cross_len - center } else { center };
                rail.rect(match orientation {
                    BandOrientation::Horizontal => {
                        GeoRect::new(p_min, r.y + cross - width * 0.5, p_max - p_min, width)
                    }
                    BandOrientation::Vertical => {
                        GeoRect::new(r.x + cross - width * 0.5, p_min, width, p_max - p_min)
                    }
                });
                draws.push(Draw::fill(rail, solid(rail_surface.with_alpha(0.076))));
            }
            let clamped_pos = |pos: f32, w: f32| -> f32 {
                let half = 0.5 * w;
                let min_pos = axis_start + half;
                let max_pos = (axis_start + axis_len - half).max(min_pos);
                pos.clamp(min_pos, max_pos)
            };
            let draw_line = |draws: &mut Vec<Draw>, pos: f32, active: bool, narrowed: bool| {
                if (!active && (!narrowed || depth > 0.0)) || axis_len < 1e-4 {
                    return;
                }
                let w = if active { hot_line_w } else { hair_w };
                if axis_len < w {
                    return;
                }
                let col = if active {
                    hot_col
                } else {
                    line_col.with_alpha(0.43)
                };
                let clamped = clamped_pos(pos, w);
                let (a, b) = match orientation {
                    BandOrientation::Horizontal => (
                        Point::new(clamped, r.y + strip * 0.5),
                        Point::new(clamped, r.y + r.h - center),
                    ),
                    BandOrientation::Vertical => (
                        Point::new(r.x + center, clamped),
                        Point::new(r.x + r.w - strip * 0.5, clamped),
                    ),
                };
                draws.push(Draw::stroke(
                    Path::polyline(&[a, b]),
                    solid(col),
                    stroke(w, false),
                ));
            };
            draw_line(&mut draws, p_lo, lo_hot, lo > 1e-4);
            draw_line(&mut draws, p_hi, hi_hot, hi < 1.0 - 1e-4);

            // Clip each square-ended grip to the same interval as its pointer target.
            let (low, high) = Self::split_handle_intervals(
                p_lo - axis_start,
                p_hi - axis_start,
                strip,
                axis_len,
                flipped,
            );
            let len = grip_len.min(cross_len * 0.25).min(strip * 0.75);
            let inset = if depth > 0.0 {
                center - len * 0.5
            } else {
                strip.min(cross_len * 0.25)
            };
            if show_tabs {
                for (pos, (start, room), hot, second) in
                    [(p_lo, low, lo_hot, false), (p_hi, high, hi_hot, true)]
                {
                    let width = (strip * 0.1875).min(room);
                    let start = axis_start + start;
                    let a = (pos - width * 0.5).clamp(start, (start + room - width).max(start));
                    let offset = if depth == 0.0 && second && (p_hi - p_lo).abs() < strip * 0.5 {
                        inset + len + strip * 0.25
                    } else {
                        inset
                    };
                    let b = if matches!(edge, BandRailEdge::Bottom | BandRailEdge::Right) {
                        cross_len - offset - len
                    } else {
                        offset
                    };
                    let mut grip = Path::new();
                    grip.rect(match orientation {
                        BandOrientation::Horizontal => GeoRect::new(a, r.y + b, width, len),
                        BandOrientation::Vertical => GeoRect::new(r.x + b, a, len, width),
                    });
                    draws.push(Draw::fill(
                        grip,
                        solid(if hot { hot_col } else { grip_ink }),
                    ));
                }
            }
            let draw_font: Option<DrawFont> = label_font.as_ref().and_then(Font::draw_font);
            let weight = label_font.as_ref().map_or(400, |f| f.weight);
            let margin = strip * 0.25;
            for (pos, inward, is_hot, text_opt) in [
                (p_lo, lo_inward, lo_hot, lo_label.as_deref()),
                (p_hi, hi_inward, hi_hot, hi_label.as_deref()),
            ] {
                let Some(text) = text_opt else {
                    continue;
                };
                if (!is_hot && !values) || text.trim().is_empty() {
                    continue;
                }
                let text_w = match &draw_font {
                    Some(df) => df.measure_width(text, label_size, &[], weight).max(0.0),
                    None => text.chars().count() as f32 * label_size * 0.56,
                };
                let pill_w = (text_w + 2.0 * margin).ceil().min(
                    if depth > 0.0 && orientation == BandOrientation::Vertical {
                        depth
                    } else {
                        r.w
                    },
                );
                let pill_h = if depth > 0.0 && orientation == BandOrientation::Horizontal {
                    (depth - 2.0 * margin).max(label_size + margin)
                } else {
                    strip.max(label_size + margin).ceil()
                };
                if pill_w > r.w || pill_h > r.h {
                    continue;
                }
                let near = if depth > 0.0 {
                    if orientation == BandOrientation::Horizontal {
                        (depth - pill_h) * 0.5
                    } else {
                        (depth - pill_w) * 0.5
                    }
                } else if show_tabs {
                    inset + len + margin
                } else {
                    margin
                };
                let beside = |p: f32, start: f32, span: f32, size: f32| {
                    if depth > 0.0 {
                        let reach = if orientation == BandOrientation::Horizontal {
                            strip * 3.75
                        } else {
                            strip * 1.5
                        };
                        let close = p_max - p_min < 2.0 * reach;
                        let lower = p == p_min;
                        if close && values && p_min - start < reach {
                            return p_max + margin + if lower { 0.0 } else { reach };
                        }
                        if close && values && start + span - p_max < reach {
                            return p_min - margin - size - if lower { reach } else { 0.0 };
                        }
                        let outward = close
                            && if lower {
                                p_min - start >= reach
                            } else {
                                start + span - p_max >= reach
                            };
                        let forward = lower != outward;
                        let edge = if forward {
                            p + margin
                        } else {
                            p - margin - size
                        };
                        return edge.clamp(start, (start + span - size).max(start));
                    }
                    let gap = if show_tabs { grip_len } else { margin };
                    let forward = if show_tabs {
                        let other = if p == p_lo { p_hi } else { p_lo };
                        let fits_before = p - start >= size + gap;
                        let fits_after = start + span - p >= size + gap;
                        if other > p && other - p < size + gap + margin && fits_before {
                            false
                        } else if other < p && p - other < size + gap + margin && fits_after {
                            true
                        } else {
                            p - start < span * 0.5
                        }
                    } else {
                        inward > 0.0
                    };
                    let v = if forward { p + gap } else { p - gap - size };
                    v.clamp(start, (start + span - size).max(start))
                };
                let (px, py) = match orientation {
                    BandOrientation::Horizontal => (
                        beside(pos, r.x, r.w, pill_w),
                        if edge == BandRailEdge::Bottom {
                            r.y + r.h - near - pill_h
                        } else {
                            r.y + near
                        },
                    ),
                    BandOrientation::Vertical => (
                        if edge == BandRailEdge::Right {
                            r.x + r.w - near - pill_w
                        } else {
                            r.x + near
                        },
                        beside(pos, r.y, r.h, pill_h),
                    ),
                };
                let px = px.clamp(r.x, (r.x + r.w - pill_w).max(r.x));
                let py = py.clamp(r.y, (r.y + r.h - pill_h).max(r.y));
                let pill_rect = GeoRect::new(px, py, pill_w, pill_h);
                let mut bg = Path::new();
                bg.rounded_rect(pill_rect, tab_radius.max(0.0));
                if is_hot {
                    draws.push(Draw::fill(bg, solid(label_bg)));
                }
                draws.push(Draw::text_styled(
                    DrawText::in_rect(
                        pill_rect,
                        text.to_owned(),
                        label_size,
                        (if is_hot { label_ink } else { grip_ink })
                            .to_linear_rgba()
                            .to_array(),
                    )
                    .font_opt(draw_font.clone())
                    .weight(weight)
                    .align(DrawTextAlign::Center),
                ));
            }
            draws
        })
        .full()
        .pass_through()
    }

    /// Pass-through curtains, inner hover edge tint, full-length boundary lines, and optional
    /// hover/drag readout pills to layer directly over a plot canvas (paired with an external
    /// [`Self::handle_rail`] or [`Self::wrap`]).
    #[must_use]
    pub fn overlay_el(&self) -> El {
        self.render_visual_layer(false, BandLayer::All)
    }

    /// Inline grips with full-span rules for narrowed or highlighted limits.
    ///
    /// Place this above curve/knot layers and pair it with [`Self::underlay_handles`] placed
    /// underneath curve/knot hit targets so knots always win clicks.
    #[must_use]
    pub fn overlay_visuals(&self) -> El {
        self.render_visual_layer(true, BandLayer::All)
    }

    fn split_handle_intervals(
        p_lo: f32,
        p_hi: f32,
        strip_w: f32,
        span: f32,
        flip_axis: bool,
    ) -> ((f32, f32), (f32, f32)) {
        if span <= 0.0 {
            return ((0.0, 0.0), (0.0, 0.0));
        }
        let w = strip_w.min(span);
        let max_off = (span - w).max(0.0);
        let (p_lead, p_trail) = if flip_axis {
            (p_hi, p_lo)
        } else {
            (p_lo, p_hi)
        };
        let lead_0 = (p_lead - 0.5 * w).clamp(0.0, max_off);
        let mut lead_1 = (lead_0 + w).min(span);
        let mut trail_0 = (p_trail - 0.5 * w).clamp(0.0, max_off);
        let trail_1 = (trail_0 + w).min(span);

        if lead_1 > trail_0 {
            let union_w = (trail_1 - lead_0).max(0.0);
            let min_share = 0.25 * union_w;
            let raw_mid = if (p_trail - p_lead).abs() > 1e-4 {
                0.5 * (p_lead + p_trail)
            } else {
                0.5 * (lead_0 + trail_1)
            };
            let lo_bound = lead_0 + min_share;
            let hi_bound = (trail_1 - min_share).max(lo_bound);
            let mid = raw_mid.clamp(lo_bound, hi_bound);
            lead_1 = mid;
            trail_0 = mid;
        }

        let lead = (lead_0, (lead_1 - lead_0).max(0.0));
        let trail = (trail_0, (trail_1 - trail_0).max(0.0));
        if flip_axis {
            (trail, lead)
        } else {
            (lead, trail)
        }
    }

    /// Full-length interactive boundary hit strips (`~14–16 px` thick, clamped cleanly inside the
    /// plot bounds so even `0.0` and `1.0` are easy to grab, with any overlap split cleanly at
    /// their midpoint so both handles always remain independently reachable) spanning the entire
    /// plot height (`Horizontal`) or width (`Vertical`) with [`Cursor::EwResize`] /
    /// [`Cursor::NsResize`].
    ///
    /// Place this layer **underneath** interactive curve/knot hit targets (and pair with
    /// [`Self::overlay_visuals`] on top) so dragging anywhere along either boundary line works
    /// seamlessly without ever stealing knot clicks.
    #[must_use]
    pub fn boundary_handles_el(&self, _t: &Tokens, lo_id: Id, hi_id: Id, span_px: f32) -> El {
        let (lo, hi) = Self::sanitize_pair(self.range);
        let span = if span_px.is_finite() {
            span_px.max(0.0)
        } else {
            0.0
        };
        let ((lo_off, lo_w), (hi_off, hi_w)) = Self::split_handle_intervals(
            self.screen_of(lo) * span,
            self.screen_of(hi) * span,
            self.hit_strip_width,
            span,
            self.flip_axis,
        );
        let cursor = self.orientation.cursor();

        let make_strip = |id: Id, off: f32, size: f32, name: &'static str, tip: Option<&str>| {
            let mut el = match self.orientation {
                BandOrientation::Horizontal => block(size, Len::Fill)
                    .anchor_xy(Align::Start, Align::Start)
                    .nudge(off, 0.0),
                BandOrientation::Vertical => block(Len::Fill, size)
                    .anchor_xy(Align::Start, Align::Start)
                    .nudge(0.0, off),
            }
            .cursor(cursor)
            .control(
                A11y::new(name, "slider").value(
                    if id == lo_id {
                        self.lo_label.clone()
                    } else {
                        self.hi_label.clone()
                    }
                    .unwrap_or_default(),
                ),
            )
            .id(id);
            if let Some(tip) = tip {
                el = el.tip(tip);
            }
            el
        };

        let lo_strip = make_strip(
            lo_id,
            lo_off,
            lo_w,
            self.boundary_names.0,
            self.lo_tip.as_deref(),
        );
        let hi_strip = make_strip(
            hi_id,
            hi_off,
            hi_w,
            self.boundary_names.1,
            self.hi_tip.as_deref(),
        );
        stack([lo_strip, hi_strip]).full()
    }

    /// Alias for [`Self::boundary_handles_el`], emphasizing its placement underneath curve/knot
    /// hit targets in a layered plot stack.
    #[must_use]
    pub fn underlay_handles(&self, t: &Tokens, lo_id: Id, hi_id: Id, span_px: f32) -> El {
        self.boundary_handles_el(t, lo_id, hi_id, span_px)
    }

    /// Dedicated external grip rail (`Top`/`Bottom` for [`BandOrientation::Horizontal`],
    /// `Left`/`Right` for [`BandOrientation::Vertical`]) positioned strictly outside the plot edge
    /// so boundary handles never overlap edge curve knots.
    #[must_use]
    pub fn handle_rail(&self, t: &Tokens, lo_id: Id, hi_id: Id, span_px: f32) -> El {
        let (lo, hi) = Self::sanitize_pair(self.range);
        let s_lo = self.screen_of(lo);
        let s_hi = self.screen_of(hi);
        let s_min = s_lo.min(s_hi);
        let s_max = s_lo.max(s_hi);
        let (lo_inward, hi_inward) = self.inward_signs();
        let span = if span_px.is_finite() {
            span_px.max(0.0)
        } else {
            0.0
        };
        let grip_along = self.grip_width;
        let rail_depth = self.rail_height;
        let max_off = (span - grip_along).max(0.0);
        let lo_off = (s_lo * span - 0.5 * grip_along).clamp(0.0, max_off);
        let hi_off = (s_hi * span - 0.5 * grip_along).clamp(0.0, max_off);
        let orientation = self.orientation;
        let edge = self.effective_edge();
        let cursor = orientation.cursor();

        // Active passband span bar along the rail track.
        let active_bar_color = self.hot_color.with_alpha(0.32);
        let span_bar = match orientation {
            BandOrientation::Horizontal => {
                let share = |part: f32| block(0.0, Len::Fill).basis(0.0).grow(part.max(0.0));
                row([
                    share(s_min),
                    share(s_max - s_min).fill(active_bar_color),
                    share(1.0 - s_max),
                ])
                .align(Align::Stretch)
                .w(Len::Fill)
                .h(t.stroke.bold)
                .anchor_xy(Align::Start, Align::Center)
                .pass_through()
            }
            BandOrientation::Vertical => {
                let share = |part: f32| block(Len::Fill, 0.0).basis(0.0).grow(part.max(0.0));
                col([
                    share(s_min),
                    share(s_max - s_min).fill(active_bar_color),
                    share(1.0 - s_max),
                ])
                .align(Align::Stretch)
                .w(t.stroke.bold)
                .h(Len::Fill)
                .anchor_xy(Align::Center, Align::Start)
                .pass_through()
            }
        };

        let tab_surface = self.tab_surface_color;
        let line_color = self.line_color;
        let hot_color = self.hot_color;
        let hair_w = self.hair_w;
        let wedge_along = self.grip_width.max(8.0);
        let wedge_depth = (wedge_along * 0.75).max(6.0);

        let make_grip =
            |id: Id, off: f32, inward: f32, hot: bool, name: &'static str, tip: Option<&str>| {
                let tab_key = CanvasKey::new(0x424E_4454)
                    .u64(u64::from(orientation == BandOrientation::Vertical))
                    .u64(match edge {
                        BandRailEdge::Top => 0,
                        BandRailEdge::Bottom => 1,
                        BandRailEdge::Left => 2,
                        BandRailEdge::Right => 3,
                    })
                    .f32(inward)
                    .bool(hot)
                    .color(tab_surface)
                    .color(line_color)
                    .color(hot_color)
                    .f32(hair_w)
                    .f32(wedge_along)
                    .finish();
                let face = canvas_keyed(tab_key, move |r| {
                    let mut draws = Vec::with_capacity(2);
                    draw_rail_wedge(
                        &mut draws,
                        GeoRect::new(r.x, r.y, r.w, r.h),
                        WedgeStyle {
                            orientation,
                            edge,
                            inward_sign: inward,
                            hot,
                            surface: tab_surface,
                            line_color,
                            hot_color,
                            hair_w,
                            depth: wedge_depth,
                        },
                    );
                    draws
                })
                .full()
                .pass_through();

                let mut el = match orientation {
                    BandOrientation::Horizontal => stack([face])
                        .w(grip_along)
                        .h(rail_depth)
                        .anchor_xy(Align::Start, Align::Start)
                        .nudge(off, 0.0),
                    BandOrientation::Vertical => stack([face])
                        .w(rail_depth)
                        .h(grip_along)
                        .anchor_xy(Align::Start, Align::Start)
                        .nudge(0.0, off),
                }
                .cursor(cursor)
                .control(
                    A11y::new(name, "slider").value(
                        if id == lo_id {
                            self.lo_label.clone()
                        } else {
                            self.hi_label.clone()
                        }
                        .unwrap_or_default(),
                    ),
                )
                .id(id);
                if let Some(tip) = tip {
                    el = el.tip(tip);
                }
                el
            };

        let lo_grip = make_grip(
            lo_id,
            lo_off,
            lo_inward,
            self.lo_hot,
            self.boundary_names.0,
            self.lo_tip.as_deref(),
        );
        let hi_grip = make_grip(
            hi_id,
            hi_off,
            hi_inward,
            self.hi_hot,
            self.boundary_names.1,
            self.hi_tip.as_deref(),
        );

        // When both handles cluster near `1.0`, stack `lo_grip` above `hi_grip` so the inward
        // handle is never trapped behind a `1.0`-pinned upper handle (and vice versa near `0.0`).
        let rail_layers = if lo + hi > 1.0 {
            [span_bar, hi_grip, lo_grip]
        } else {
            [span_bar, lo_grip, hi_grip]
        };
        let rail = stack(rail_layers).fill(t.tone(Tone::Well));
        match orientation {
            BandOrientation::Horizontal => rail.w(Len::Fill).h(rail_depth).fixed(),
            BandOrientation::Vertical => rail.w(rail_depth).h(Len::Fill).fixed(),
        }
    }

    /// Composes `plot` with the pass-through focus overlay inside the plot body and the dedicated
    /// handle rail strictly outside `rail_edge` (zero geometric overlap with edge knots).
    #[must_use]
    pub fn wrap(self, t: &Tokens, plot: El, lo_id: Id, hi_id: Id, span_px: f32) -> El {
        let rail = self.handle_rail(t, lo_id, hi_id, span_px);
        let overlay = self.overlay_el();
        match self.orientation {
            BandOrientation::Horizontal => {
                let body = stack([plot, overlay]).w(Len::Fill).grow(1.0).min_h(0.0);
                let children = match self.effective_edge() {
                    BandRailEdge::Bottom => [body, rail],
                    _ => [rail, body],
                };
                col(children).w(Len::Fill).h(Len::Fill)
            }
            BandOrientation::Vertical => {
                let body = stack([plot, overlay]).h(Len::Fill).grow(1.0).min_w(0.0);
                let children = match self.effective_edge() {
                    BandRailEdge::Right => [body, rail],
                    _ => [rail, body],
                };
                row(children).w(Len::Fill).h(Len::Fill)
            }
        }
    }

    /// Composes an interactive plot with full-length draggable boundary lines and guaranteed knot
    /// hit-testing priority:
    /// `backdrop -> underlay_handles(lo_id, hi_id) -> knots -> overlay_visuals`.
    ///
    /// Knots inside `knots` sit above the full-length boundary hit strips and always win pointer
    /// clicks/drags, while dragging anywhere else along either boundary line or its flush acoustic
    /// inline grip resizes the band seamlessly. The `knots` container passed
    /// in must not carry an `.id()` (only individual knots inside it should have IDs) so it does
    /// not intercept boundary-line hits.
    #[must_use]
    pub fn wrap_with_interactive_lines(
        self,
        t: &Tokens,
        backdrop: El,
        knots: El,
        lo_id: Id,
        hi_id: Id,
        span_px: f32,
    ) -> El {
        let handles = self.underlay_handles(t, lo_id, hi_id, span_px);
        let visuals = self.overlay_visuals();
        stack([backdrop, handles, knots, visuals])
            .w(Len::Fill)
            .h(Len::Fill)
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

#[cfg(test)]
mod tests {
    use morf::prelude::Input;
    use morf::raw::PaintCmd;
    use morf_kit::testing::Bench;

    use super::*;

    #[test]
    fn horizontal_and_vertical_boundary_handles_span_plot_and_clamp_edges() {
        let t = Tokens::studio();

        // Horizontal full-band (0.0, 1.0): hit strips clamp cleanly inside [0, 400] and span full height.
        let mut bh = Bench::new((400.0, 220.0));
        bh.frame(Input::default(), &mut |_| {
            BandFocusOverlay::from_tokens(&t, (0.0, 1.0))
                .horizontal()
                .underlay_handles(&t, Id::of("h::lo"), Id::of("h::hi"), 400.0)
        });
        let h_lo = bh.rect("h::lo");
        let h_hi = bh.rect("h::hi");
        assert!(
            h_lo.x >= -0.01 && h_lo.w >= 14.0 && (h_lo.h - 220.0).abs() < 0.5,
            "horizontal lo strip must clamp inside left edge, be >=14px wide, and span full height: {h_lo:?}"
        );
        assert!(
            h_hi.x + h_hi.w <= 400.01 && h_hi.w >= 14.0 && (h_hi.h - 220.0).abs() < 0.5,
            "horizontal hi strip must clamp inside right edge, be >=14px wide, and span full height: {h_hi:?}"
        );

        // Vertical with flip_axis=true (low freq at bottom, high freq at top) + disjoint Left/Right rail.
        for edge in [BandRailEdge::Left, BandRailEdge::Right] {
            let mut bv = Bench::new((204.0, 300.0));
            bv.frame(Input::default(), &mut |_| {
                let plot = block(Len::Fill, Len::Fill)
                    .fill(t.tone(Tone::Well))
                    .id("vplot");
                BandFocusOverlay::from_tokens(&t, (0.2, 0.8))
                    .vertical()
                    .flip_axis(true)
                    .rail_edge(edge)
                    .wrap(&t, plot, Id::of("v::lo"), Id::of("v::hi"), 300.0)
            });
            let pr = bv.rect("vplot");
            let lo_r = bv.rect("v::lo");
            let hi_r = bv.rect("v::hi");
            let lo_cy = lo_r.y + 0.5 * lo_r.h;
            let hi_cy = hi_r.y + 0.5 * hi_r.h;
            // flip_axis=true => lo=0.2 sits at y=0.8*300=240, hi=0.8 sits at y=0.2*300=60.
            assert!(
                (lo_cy - 240.0).abs() < 0.5 && (hi_cy - 60.0).abs() < 0.5,
                "flipped vertical grips must map lo->bottom, hi->top: lo_cy={lo_cy}, hi_cy={hi_cy}"
            );
            for (name, hr) in [("lo", lo_r), ("hi", hi_r)] {
                let disjoint = hr.x + hr.w <= pr.x + 0.01 || hr.x >= pr.x + pr.w - 0.01;
                assert!(
                    disjoint,
                    "{edge:?} vertical handle `{name}` ({hr:?}) must not overlap plot ({pr:?})"
                );
            }
        }
    }

    #[test]
    fn knot_above_underlay_handles_wins_hit_test_while_boundary_line_remains_draggable() {
        let t = Tokens::studio();
        let build = |_: &morf::prelude::Ui| {
            let backdrop = block(Len::Fill, Len::Fill)
                .fill(t.tone(Tone::Well))
                .pass_through();
            // Place a 16x16 knot centered right on top of the lo boundary line (x=80, y=110).
            let knot = block(16.0, 16.0)
                .anchor_xy(Align::Start, Align::Start)
                .nudge(72.0, 102.0)
                .id("knot::0");
            let knots = stack([knot]).full();
            BandFocusOverlay::from_tokens(&t, (0.2, 0.8))
                .labels("80 Hz", "4.2 kHz")
                .wrap_with_interactive_lines(
                    &t,
                    backdrop,
                    knots,
                    Id::of("line::lo"),
                    Id::of("line::hi"),
                    400.0,
                )
        };

        let mut b = Bench::new((400.0, 220.0));
        b.frame(Input::default(), &mut |ui| build(ui));

        // 1. Pointer directly on the knot overlapping the lo boundary -> knot MUST win.
        let mut inp = Input::default();
        inp.pointer.pos = Some(Vec2::new(80.0, 110.0));
        b.frame(inp, &mut |ui| build(ui));
        assert!(
            b.ui.hovered("knot::0") && !b.ui.hovered("line::lo"),
            "knot over boundary line must win hit-testing"
        );

        // 2. Pointer elsewhere along the full-height boundary line (near top & near bottom) -> boundary wins.
        for y in [10.0_f32, 195.0_f32] {
            let mut inp = Input::default();
            inp.pointer.pos = Some(Vec2::new(80.0, y));
            b.frame(inp, &mut |ui| build(ui));
            assert!(
                b.ui.hovered("line::lo") && !b.ui.hovered("knot::0"),
                "boundary line at y={y} must be draggable across entire plot height"
            );
        }

        // 3. Pointer away from both boundaries -> neither boundary steals the hit.
        let mut inp = Input::default();
        inp.pointer.pos = Some(Vec2::new(200.0, 110.0));
        b.frame(inp, &mut |ui| build(ui));
        assert!(
            !b.ui.hovered("line::lo") && !b.ui.hovered("line::hi"),
            "interior plot pointer must not hit boundary strips"
        );
    }

    #[test]
    fn inline_grips_keep_full_range_quiet_and_distinguish_hover_from_drag() {
        let t = Tokens::studio();
        let collect_scene = |el: El| {
            let mut b = Bench::new((360.0, 180.0));
            b.frame(Input::default(), &mut |_| {
                stack([el.clone()]).w(Len::Fill).h(Len::Fill)
            });
            let mut draw_count = 0usize;
            let mut fill_count = 0usize;
            let mut stroke_widths = Vec::new();
            let mut texts = Vec::new();
            for cmd in &b.ui.scene().commands {
                match cmd {
                    PaintCmd::Draw(d) => {
                        draw_count += 1;
                        match d {
                            Draw::Fill { .. } => fill_count += 1,
                            Draw::Stroke { style, .. } => stroke_widths.push(style.width),
                            Draw::Text(dt) => texts.push(dt.text.clone()),
                            _ => {}
                        }
                    }
                    PaintCmd::Draws { draws, .. } => {
                        for d in draws.iter() {
                            draw_count += 1;
                            match d {
                                Draw::Fill { .. } => fill_count += 1,
                                Draw::Stroke { style, .. } => stroke_widths.push(style.width),
                                Draw::Text(dt) => texts.push(dt.text.clone()),
                                _ => {}
                            }
                        }
                    }
                    _ => {}
                }
            }
            let max_stroke_w = stroke_widths.iter().copied().fold(0.0_f32, f32::max);
            (draw_count, fill_count, stroke_widths, max_stroke_w, texts)
        };

        // At full range only the grips remain.
        let resting = BandFocusOverlay::from_tokens(&t, (0.0, 1.0)).labels("20 Hz", "20 kHz");
        let (rest_draws, rest_fills, rest_strokes, rest_w, rest_texts) =
            collect_scene(resting.overlay_visuals());
        assert!(
            rest_draws == 2 && rest_fills == 2,
            "full range should show only two grips: draws={rest_draws}, fills={rest_fills}"
        );
        let bar_strokes = rest_strokes
            .iter()
            .filter(|&&w| (w - resting.hair_w).abs() < 0.01)
            .count();
        assert_eq!(
            bar_strokes, 0,
            "resting full-band overlay_visuals must omit full-span rules: {rest_strokes:?}"
        );
        assert!(
            rest_texts.is_empty(),
            "labels must stay hidden at rest: {rest_texts:?}"
        );

        // 2. External rail mode (`overlay_el`, show_tabs == false) at resting (0.0, 1.0) stays empty.
        let (rail_draws, _, _, _, _) = collect_scene(resting.overlay_el());
        assert_eq!(
            rail_draws, 0,
            "resting full-band overlay_el() must draw zero boundary lines"
        );

        // 3. Hovering lo thickens the full-length boundary bar to hot_line_w and reveals only lo_label.
        let hot = resting.clone().hot(true, false);
        assert_ne!(
            resting.key(),
            hot.key(),
            "hot state must invalidate CanvasKey"
        );
        let (_hot_draws, _hot_fills, _hot_strokes, hot_w, hot_texts) =
            collect_scene(hot.overlay_visuals());
        assert!(
            hot_w >= hot.hair_w - 0.01 && hot_w > rest_w,
            "hovering boundary must thicken stroke: rest_w={rest_w}, hot_w={hot_w}"
        );
        assert_eq!(
            hot_texts,
            vec!["20 Hz".to_string()],
            "hovering lo must show only lo_label"
        );

        // 4. Vertical flipped orientation also renders a rule, grips and one label.
        let vert_hot = BandFocusOverlay::from_tokens(&t, (0.0, 1.0))
            .vertical()
            .flip_axis(true)
            .hot(false, true)
            .labels("20 Hz", "20 kHz");
        let (v_draws, v_fills, _, v_max_w, v_texts) = collect_scene(vert_hot.overlay_visuals());
        assert!(
            v_draws >= 5 && v_fills >= 3 && v_max_w >= vert_hot.hair_w - 0.01,
            "vertical hover must render both grips, rule and readout: draws={v_draws}, fills={v_fills}, max_w={v_max_w}"
        );
        assert_eq!(v_texts, vec!["20 kHz".to_string()]);

        // Narrowing reveals the two rules.
        let collect_bar_colors = |band: &BandFocusOverlay| {
            let mut b = Bench::new((360.0, 180.0));
            b.frame(Input::default(), &mut |_| {
                stack([band.overlay_visuals()]).w(Len::Fill).h(Len::Fill)
            });
            let mut cols = Vec::new();
            for cmd in &b.ui.scene().commands {
                match cmd {
                    PaintCmd::Draw(Draw::Stroke {
                        paint: Paint::Solid(c),
                        style,
                        ..
                    }) if (style.width - band.hair_w).abs() < 0.01 => cols.push(*c),
                    PaintCmd::Draws { draws, .. } => {
                        for d in draws.iter() {
                            if let Draw::Stroke {
                                paint: Paint::Solid(c),
                                style,
                                ..
                            } = d
                                && (style.width - band.hair_w).abs() < 0.01
                            {
                                cols.push(*c);
                            }
                        }
                    }
                    _ => {}
                }
            }
            cols
        };
        let rest_bar_cols = collect_bar_colors(&resting);
        let narrowed = BandFocusOverlay::from_tokens(&t, (0.2, 0.8));
        let narrowed_bar_cols = collect_bar_colors(&narrowed);
        assert!(rest_bar_cols.is_empty());
        assert_eq!(narrowed_bar_cols.len(), 2);
        let mut captured = hot.clone();
        captured.dragging = true;
        assert_ne!(hot.key(), captured.key());
        assert_eq!(
            collect_scene(captured.overlay_visuals()).3,
            captured.hot_line_w
        );
    }

    #[test]
    fn bottom_right_edges_rail_wedges_zero_size_and_pill_non_overlap() {
        let t = Tokens::studio();
        let collect_draws = |size: (f32, f32), el: El| {
            let mut b = Bench::new(size);
            b.frame(Input::default(), &mut |_| {
                stack([el.clone()]).w(Len::Fill).h(Len::Fill)
            });
            let mut draws = Vec::new();
            for cmd in &b.ui.scene().commands {
                match cmd {
                    PaintCmd::Draw(d) => draws.push(d.clone()),
                    PaintCmd::Draws { draws: batch, .. } => draws.extend(batch.iter().cloned()),
                    _ => {}
                }
            }
            draws
        };

        // 1. Exact 0.0 x 0.0 canvas emits zero draws and never panics.
        for orientation in [BandOrientation::Horizontal, BandOrientation::Vertical] {
            let band = BandFocusOverlay::from_tokens(&t, (0.2, 0.8))
                .orientation(orientation)
                .hot(true, true)
                .labels("80 Hz", "4.2 kHz");
            assert!(
                collect_draws((0.0, 0.0), band.overlay_el()).is_empty(),
                "0x0 overlay_el must emit zero draws"
            );
            assert!(
                collect_draws((0.0, 0.0), band.overlay_visuals()).is_empty(),
                "0x0 overlay_visuals must emit zero draws"
            );
        }

        // 2. BandRailEdge::Bottom (Horizontal) and BandRailEdge::Right (Vertical):
        //    verify bars/wedges/beads render and hot label pills stay inside plot bounds and
        //    strictly clear of the acoustic wedge footprint.
        let (pw, ph) = (360.0_f32, 180.0_f32);
        let h_bottom = BandFocusOverlay::from_tokens(&t, (0.0, 1.0))
            .horizontal()
            .rail_edge(BandRailEdge::Bottom)
            .hot(true, true)
            .labels("20 Hz", "20 kHz");
        let hb_draws = collect_draws((pw, ph), h_bottom.overlay_visuals());
        let hb_texts: Vec<&DrawText> = hb_draws
            .iter()
            .filter_map(|d| match d {
                Draw::Text(dt) => Some(dt.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(hb_texts.len(), 2, "Bottom edge hot must render both pills");
        let wedge_along = h_bottom.grip_width.max(8.0);
        let wedge_depth = (wedge_along * 0.75).max(6.0);
        for dt in hb_texts {
            let r = dt.rect;
            assert!(
                r.x >= 0.0 && r.x + r.w <= pw + 0.5 && r.y >= 0.0 && r.y + r.h <= ph + 0.5,
                "Bottom pill must stay inside plot bounds: {dt:?}"
            );
            // Must sit near bottom edge and clear of left/right wedges (x >= wedge_along or x+w <= pw - wedge_along).
            assert!(
                r.y >= ph * 0.5,
                "Bottom edge pill should dock near bottom edge: {r:?}"
            );
            if dt.text == "20 Hz" {
                assert!(
                    r.x >= wedge_along,
                    "Bottom lo pill ({r:?}) must not overlap lo wedge (0..{wedge_along})"
                );
            } else {
                assert!(
                    r.x + r.w <= pw - wedge_along,
                    "Bottom hi pill ({r:?}) must not overlap hi wedge ({}..{pw})",
                    pw - wedge_along
                );
            }
        }

        let v_right = BandFocusOverlay::from_tokens(&t, (0.0, 1.0))
            .vertical()
            .flip_axis(true)
            .rail_edge(BandRailEdge::Right)
            .hot(true, true)
            .labels("20 Hz", "20 kHz");
        let vr_draws = collect_draws((pw, ph), v_right.overlay_visuals());
        let vr_texts: Vec<&DrawText> = vr_draws
            .iter()
            .filter_map(|d| match d {
                Draw::Text(dt) => Some(dt.as_ref()),
                _ => None,
            })
            .collect();
        assert_eq!(vr_texts.len(), 2, "Right edge hot must render both pills");
        for dt in vr_texts {
            let r = dt.rect;
            assert!(
                r.x >= 0.0 && r.x + r.w <= pw + 0.5 && r.y >= 0.0 && r.y + r.h <= ph + 0.5,
                "Right pill must stay inside plot bounds: {dt:?}"
            );
            assert!(
                r.x + r.w <= pw - wedge_depth,
                "Right edge pill ({r:?}) must not overlap right wedge ({}..{pw})",
                pw - wedge_depth
            );
        }

        // 3. External `handle_rail` draws `draw_rail_wedge` shapes for both handles (resting =
        //    fill + rim stroke, hot = single fill).
        let rail_band = BandFocusOverlay::from_tokens(&t, (0.2, 0.8))
            .horizontal()
            .rail_edge(BandRailEdge::Bottom)
            .hot(true, false);
        let rail_draws = collect_draws(
            (360.0, 20.0),
            rail_band.handle_rail(&t, Id::of("r::lo"), Id::of("r::hi"), 360.0),
        );
        let rail_fills = rail_draws
            .iter()
            .filter(|d| matches!(d, Draw::Fill { .. }))
            .count();
        let rail_strokes = rail_draws
            .iter()
            .filter(|d| matches!(d, Draw::Stroke { .. }))
            .count();
        assert_eq!(
            (rail_fills, rail_strokes),
            (2, 1),
            "handle_rail with 1 hot + 1 resting handle must draw 2 wedge fills + 1 resting rim stroke"
        );
    }

    #[test]
    fn subpixel_plot_never_panics_for_overlay_visuals_or_overlay_el() {
        let t = Tokens::studio();
        for orientation in [BandOrientation::Horizontal, BandOrientation::Vertical] {
            let band = BandFocusOverlay::from_tokens(&t, (0.2, 0.8))
                .orientation(orientation)
                .hot(true, true)
                .labels("80 Hz", "4.2 kHz");
            let mut b = Bench::new((0.5, 0.5));
            b.frame(Input::default(), &mut |_| {
                stack([band.overlay_el(), band.overlay_visuals()])
                    .w(Len::Fill)
                    .h(Len::Fill)
                    .id("subpixel")
            });
            let r = b.rect("subpixel");
            assert!(
                r.w.is_finite() && r.h.is_finite() && r.w <= 0.51 && r.h <= 0.51,
                "sub-pixel plot must render without panicking: {r:?}"
            );
        }
    }

    #[test]
    fn low_handle_near_one_remains_reachable_in_underlay_and_rail() {
        let t = Tokens::studio();
        let band = BandFocusOverlay::from_tokens(&t, (0.985, 1.0));

        // 1. Underlay full-length hit strips split cleanly at midpoint so both lo and hi are reachable.
        let mut bu = Bench::new((400.0, 220.0));
        let build_underlay =
            || band.underlay_handles(&t, Id::of("edge::lo"), Id::of("edge::hi"), 400.0);
        bu.frame(Input::default(), &mut |_| build_underlay());

        let mut inp = Input::default();
        inp.pointer.pos = Some(Vec2::new(392.0, 110.0));
        bu.frame(inp, &mut |_| build_underlay());
        assert!(
            bu.ui.hovered("edge::lo") && !bu.ui.hovered("edge::hi"),
            "lo handle near 1.0 must remain hit-testable in underlay_handles"
        );

        let mut inp = Input::default();
        inp.pointer.pos = Some(Vec2::new(398.5, 110.0));
        bu.frame(inp, &mut |_| build_underlay());
        assert!(
            bu.ui.hovered("edge::hi") && !bu.ui.hovered("edge::lo"),
            "hi handle at 1.0 must remain independently hit-testable in underlay_handles"
        );

        // 2. External handle_rail puts lo on top when clustered near 1.0 so lo is never trapped.
        let mut br = Bench::new((400.0, 24.0));
        let build_rail = || band.handle_rail(&t, Id::of("rail::lo"), Id::of("rail::hi"), 400.0);
        br.frame(Input::default(), &mut |_| build_rail());

        let mut inp = Input::default();
        inp.pointer.pos = Some(Vec2::new(394.0, 10.0));
        br.frame(inp, &mut |_| build_rail());
        assert!(
            br.ui.hovered("rail::lo"),
            "lo handle near 1.0 must remain reachable in handle_rail"
        );
    }
}
