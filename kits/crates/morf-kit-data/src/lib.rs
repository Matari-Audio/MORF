#![forbid(unsafe_code)]
//! `morf-kit-data`: shader-backed data displays and material surfaces — peak meters with
//! ballistics, peak readouts, dB scales, waveforms, oscilloscopes with phosphor persistence
//! ([`signal_scope`]), curves, tiles, rulers, splitters, response plots, signal plots, spectrums,
//! heatmaps, liquid glass backdrop surfaces ([`glass`]), and procedural brushed-metal machined
//! surfaces ([`tactile`]).

mod bipolar_meter;
pub mod glass;
mod keyframe_filmstrip;
mod plot_frame;
mod plot_overlays;
mod response_plot;
pub mod s2_icons;
pub mod scope;
pub mod signal_plot;
pub mod signal_scope;
mod spectrum;
pub mod studio_fonts;
pub mod tactile;
pub mod trace;
pub use bipolar_meter::BipolarMeter;
pub use glass::{
    LIQUID_GLASS_EFFECT, LIQUID_GLASS_REACH, LiquidGlassOpts, LiquidGlassParams, liquid_glass,
    liquid_glass_effect, liquid_glass_effects, liquid_glass_params, liquid_glass_with_ui,
};
pub use keyframe_filmstrip::{
    FilmstripAction, FilmstripOutput, KEYFRAME_FILMSTRIP_H, KeyframeThumb, SINGLE_KEYFRAME_HINT,
    filmstrip_card_rect, filmstrip_card_rect_warped, keyframe_filmstrip, keyframe_filmstrip_warped,
};
pub use plot_frame::{
    METER_FLOOR_DB, METER_TOP_DB, level_meter, meter_height, on_meter, point_tag, readout_tag,
};
pub use plot_overlays::{
    AxisReadout, BandFocusOverlay, BandOrientation, BandRailEdge, GuideOrientation, PlotCrosshair,
    ReadoutAnchor, ReferenceGuide, db_axis, db_axis_grid, format_hz, freq_axis, freq_axis_grid,
};
pub use response_plot::{ResponsePlotCanvas, marked_ranges, response_plot_canvas};
pub use s2_icons::{S2_ICONS_TTF, S2Icon, s2_icon_font};
pub use scope::{GAP, Span, reduce};
pub use signal_scope::{PhosphorConfig, PhosphorPersistence};
pub use spectrum::SpectrumView;
pub use tactile::{
    TACTILE_SURFACE, TactileFinish, TactileSurfaceOpts, TactileSurfaceParams, machined_surface,
    tactile_surface_params,
};

use std::sync::{Arc, Mutex};
use std::time::Instant;

use morf::dsl::image;
use morf::geometry::{Point, Rect};
use morf::prelude::{Align, Color, El, IntoEl, Len, Ui, block, col, row, spacer, stack};
use morf::raw::{
    CanvasKey, Cap, ColorStop, Draw, Gradient, Paint, Path, canvas_keyed, canvas_sized,
};
use morf::{Image, ImageFilter, ImageFormat};
use morf_kit::paint::{box_fade, outline, solid};
use morf_kit::{Face, Shape, Tokens, Tone, Type, art, at, ink_text};

/// Mixes `rgba` into `k`, one float at a time.
fn rgba_key(k: CanvasKey, rgba: [f32; 4]) -> CanvasKey {
    rgba.into_iter().fold(k, CanvasKey::f32)
}

/// Linear gain to dB, floored at -120 dB.
#[must_use]
pub fn db(linear: f32) -> f32 {
    20.0 * linear.max(1e-6).log10()
}

/// Peak-meter ballistics in dB: the bar jumps up and falls evenly; the hold line sits for a while,
/// then falls too. Both rest at `floor`.
#[derive(Debug, Clone, Copy)]
pub struct Ballistics {
    pub floor: f32,
    pub shown: f32,
    pub hold: f32,
    pub held: Instant,
    /// Seconds in which the bar falls by 20 dB.
    pub fall: f32,
    /// Seconds that the hold line sits, and in which it then falls by 20 dB.
    pub sit: f32,
    pub drop: f32,
}

impl Ballistics {
    #[must_use]
    pub fn new(floor: f32) -> Self {
        Self {
            floor,
            shown: floor,
            hold: floor,
            held: Instant::now(),
            fall: 20.0 / 24.0,
            sit: 1.5,
            drop: 1.0,
        }
    }
    /// How many seconds the bar takes to fall by 20 dB. It is 0.83 at first.
    #[must_use]
    pub const fn fall(mut self, seconds: f32) -> Self {
        self.fall = seconds;
        self
    }
    /// How many seconds the hold line sits, and takes to fall by 20 dB. They are 1.5 and 1 at
    /// first.
    #[must_use]
    pub const fn hold(mut self, sit: f32, fall: f32) -> Self {
        (self.sit, self.drop) = (sit, fall);
        self
    }
    /// Whether the next frame still moves: anything above the floor falls.
    #[must_use]
    pub fn animating(&self) -> bool {
        self.shown > self.floor || self.hold > self.floor
    }
    /// How far down a rail `db` sits, 0 at the top (0 dB) and 1 at the floor.
    #[must_use]
    pub fn depth(&self, db: f32) -> f32 {
        (db / self.floor).clamp(0.0, 1.0)
    }
    /// Takes a linear `peak` seen over the last `dt` seconds.
    pub fn feed(&mut self, peak: f32, now: Instant, dt: f32) {
        let db = db(peak);
        self.shown = db.max(self.shown - 20.0 * dt / self.fall).max(self.floor);
        if db >= self.hold {
            (self.hold, self.held) = (db, now);
        } else if now.duration_since(self.held).as_secs_f32() > self.sit {
            self.hold = (self.hold - 20.0 * dt / self.drop).max(self.floor);
        }
    }
}

/// Semantic token-driven colour palette for [`Meter`] and [`LevelMeter`].
///
/// Every colour derives strictly from [`Tokens`] (`Tone::*`), with zero hardcoded theme hex
/// values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MeterPalette {
    /// Theme accent ramp (`Tone::Accent` -> `Tone::Warning` -> `Tone::Danger`).
    #[default]
    Accent,
    /// Opt-in classic studio green / amber / red ramp derived from
    /// `Tokens::tone(Tone::{Success, Warning, Danger})`.
    Studio,
    /// Calm neutral ramp derived from `Tone::Ink` and `Tone::Dim`.
    Neutral,
    /// Custom token-driven ramp tones (`low`, `mid`, `hot`, `clip`).
    Custom {
        low: Tone,
        mid: Tone,
        hot: Tone,
        clip: Tone,
    },
}

const RAMP_ACCENT: [(f32, Tone); 4] = [
    (0.0, Tone::Danger),
    (0.15, Tone::Warning),
    (0.35, Tone::Accent),
    (1.0, Tone::Accent),
];
const RAMP_STUDIO: [(f32, Tone); 4] = [
    (0.0, Tone::Danger),
    (0.14, Tone::Warning),
    (0.34, Tone::Success),
    (1.0, Tone::Success),
];
const RAMP_NEUTRAL: [(f32, Tone); 4] = [
    (0.0, Tone::Ink),
    (0.25, Tone::Ink),
    (0.65, Tone::Dim),
    (1.0, Tone::Dim),
];

#[derive(Debug, Clone)]
enum MeterRamp {
    Static(&'static [(f32, Tone)]),
    Fixed([(f32, Tone); 4]),
    Custom(Vec<(f32, Tone)>),
}

impl MeterRamp {
    fn as_slice(&self) -> &[(f32, Tone)] {
        match self {
            Self::Static(s) => s,
            Self::Fixed(arr) => arr.as_slice(),
            Self::Custom(v) => v.as_slice(),
        }
    }
}

#[derive(Debug, Clone)]
struct MeterLook {
    ramp: MeterRamp,
    well: Tone,
    hold: Tone,
    muted: Tone,
}

impl MeterLook {
    const fn from_palette(palette: MeterPalette) -> Self {
        let ramp = match palette {
            MeterPalette::Studio => MeterRamp::Static(&RAMP_STUDIO),
            MeterPalette::Accent => MeterRamp::Static(&RAMP_ACCENT),
            MeterPalette::Neutral => MeterRamp::Static(&RAMP_NEUTRAL),
            MeterPalette::Custom {
                low,
                mid,
                hot,
                clip,
            } => MeterRamp::Fixed([(0.0, clip), (0.15, hot), (0.38, mid), (1.0, low)]),
        };
        Self {
            ramp,
            well: Tone::Well,
            hold: Tone::Ink,
            muted: Tone::Dim,
        }
    }

    fn from_style(style: MeterStyle) -> Self {
        Self {
            ramp: MeterRamp::Custom(style.ramp),
            well: style.well,
            hold: style.hold,
            muted: style.muted,
        }
    }
}

impl MeterPalette {
    /// Converts this palette into a [`MeterStyle`] ramp (offset `0.0` at the hot end, `1.0` at
    /// the floor).
    #[must_use]
    pub fn to_style(self) -> MeterStyle {
        let look = MeterLook::from_palette(self);
        MeterStyle {
            ramp: look.ramp.as_slice().to_vec(),
            well: look.well,
            hold: look.hold,
            muted: look.muted,
        }
    }

    /// Token tone used for the clip indicator cap at the hot end of the rail.
    #[must_use]
    pub const fn clip_tone(self) -> Tone {
        match self {
            Self::Studio | Self::Accent | Self::Neutral => Tone::Danger,
            Self::Custom { clip, .. } => clip,
        }
    }
}

/// Orientation of a [`Meter`] / [`LevelMeter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MeterOrientation {
    /// Bottom-to-top vertical rail.
    #[default]
    Vertical,
    /// Left-to-right bare horizontal strip with no surrounding box or chrome.
    Horizontal,
}

/// Channel configuration and ballistics for a [`Meter`] / [`LevelMeter`].
#[derive(Debug, Clone, Copy)]
pub enum MeterChannels {
    Mono(Ballistics),
    Stereo([Ballistics; 2]),
}

impl MeterChannels {
    #[must_use]
    pub const fn mono(b: Ballistics) -> Self {
        Self::Mono(b)
    }

    #[must_use]
    pub const fn stereo(l: Ballistics, r: Ballistics) -> Self {
        Self::Stereo([l, r])
    }

    #[must_use]
    pub const fn is_stereo(&self) -> bool {
        matches!(self, Self::Stereo(_))
    }

    #[must_use]
    pub fn as_slice(&self) -> &[Ballistics] {
        match self {
            Self::Mono(b) => std::slice::from_ref(b),
            Self::Stereo(lr) => lr.as_slice(),
        }
    }

    #[must_use]
    pub fn animating(&self) -> bool {
        self.as_slice().iter().any(Ballistics::animating)
    }

    #[must_use]
    pub const fn floor(&self) -> f32 {
        match self {
            Self::Mono(b) => b.floor,
            Self::Stereo([l, _]) => l.floor,
        }
    }
}

/// A meter's colour ramp down its rail, 0 dB at offset 0, and its well and hold tones.
#[derive(Debug, Clone, PartialEq)]
pub struct MeterStyle {
    pub ramp: Vec<(f32, Tone)>,
    pub well: Tone,
    pub hold: Tone,
    pub muted: Tone,
}

impl MeterStyle {
    /// Danger at the top, warning below it, then the accent.
    #[must_use]
    pub fn peak() -> Self {
        Self {
            ramp: vec![
                (0.0, Tone::Danger),
                (0.15, Tone::Warning),
                (0.35, Tone::Accent),
                (1.0, Tone::Accent),
            ],
            well: Tone::Well,
            hold: Tone::Ink,
            muted: Tone::Dim,
        }
    }

    /// Builds a [`MeterStyle`] from a semantic [`MeterPalette`].
    #[must_use]
    pub fn from_palette(palette: MeterPalette) -> Self {
        palette.to_style()
    }
}

impl Default for MeterStyle {
    fn default() -> Self {
        Self::peak()
    }
}

/// Unified alias for the upgraded [`Meter`] builder.
pub type LevelMeter<'t> = Meter<'t>;

/// Unified mono or stereo level meter (vertical rail or bare horizontal strip): visual-only by
/// default, or functional when given a gain [`Self::handle`], optional dB scale ticks, and
/// optional clip indicators.
#[derive(Debug, Clone)]
pub struct Meter<'t> {
    t: &'t Tokens,
    channels: MeterChannels,
    look: MeterLook,
    clip_tone: Tone,
    muted: bool,
    orientation: MeterOrientation,
    db_scale: bool,
    handle: Option<(f32, f32)>,
    clip: [bool; 2],
    width: Option<f32>,
}

/// Single-channel peak meter rail with the default theme-accent ramp (backwards-compatible entry
/// point; prefer [`Meter::new`], [`Meter::mono`], or [`Meter::stereo`] for unified
/// [`MeterPalette::Accent`] defaults).
#[must_use]
pub fn meter(t: &Tokens, b: Ballistics) -> Meter<'_> {
    Meter::mono(t, b)
}

impl<'t> Meter<'t> {
    /// Creates a unified meter for `channels` using [`MeterPalette::Accent`] and
    /// [`MeterOrientation::Vertical`].
    #[must_use]
    pub fn new(t: &'t Tokens, channels: MeterChannels) -> Self {
        let palette = MeterPalette::Accent;
        Self {
            t,
            channels,
            look: MeterLook::from_palette(palette),
            clip_tone: palette.clip_tone(),
            muted: false,
            orientation: MeterOrientation::Vertical,
            db_scale: false,
            handle: None,
            clip: [false, false],
            width: None,
        }
    }

    /// Creates a mono unified meter with [`MeterPalette::Accent`].
    #[must_use]
    pub fn mono(t: &'t Tokens, b: Ballistics) -> Self {
        Self::new(t, MeterChannels::Mono(b))
    }

    /// Creates a stereo unified meter with [`MeterPalette::Accent`].
    #[must_use]
    pub fn stereo(t: &'t Tokens, lr: [Ballistics; 2]) -> Self {
        Self::new(t, MeterChannels::Stereo(lr))
    }

    #[must_use]
    pub fn style(mut self, s: MeterStyle) -> Self {
        self.look = MeterLook::from_style(s);
        self
    }

    /// Applies a token-driven [`MeterPalette`].
    #[must_use]
    pub fn palette(mut self, palette: MeterPalette) -> Self {
        self.look = MeterLook::from_palette(palette);
        self.clip_tone = palette.clip_tone();
        self
    }

    /// Selects vertical rail or bare horizontal strip layout.
    #[must_use]
    pub const fn orientation(mut self, orientation: MeterOrientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Greys the ramp, clip cap, hold hairline, and handle.
    #[must_use]
    pub const fn muted(mut self, muted: bool) -> Self {
        self.muted = muted;
        self
    }

    /// Paints left-to-right instead of bottom-to-top.
    #[must_use]
    pub const fn horizontal(mut self, horizontal: bool) -> Self {
        self.orientation = if horizontal {
            MeterOrientation::Horizontal
        } else {
            MeterOrientation::Vertical
        };
        self
    }

    /// Draws calibrated `0, -12, -24, -36, -48` dB reference ticks inside a vertical rail.
    #[must_use]
    pub const fn db_scale(mut self, on: bool) -> Self {
        self.db_scale = on;
        self
    }

    /// Overlays a functional gain handle line at normalized position `norm` (`0..=1`) with stroke
    /// `thickness`: horizontal bar across a vertical rail, or vertical bar across a horizontal
    /// strip.
    #[must_use]
    pub const fn handle(mut self, norm: f32, thickness: f32) -> Self {
        self.handle = Some((norm, thickness));
        self
    }

    /// Lights a clip indicator cap at the hot end of each channel where `clip[i]` is `true`.
    #[must_use]
    pub const fn clip(mut self, clip: [bool; 2]) -> Self {
        self.clip = clip;
        self
    }

    /// Sets the explicit width of a vertical meter rail; defaults to `t.size.rail` (mono) or
    /// [`stereo_w`] (stereo).
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

enum SmallStops {
    Inline { buf: [ColorStop; 8], len: usize },
    Heap(Vec<ColorStop>),
}

impl SmallStops {
    fn as_slice(&self) -> &[ColorStop] {
        match self {
            Self::Inline { buf, len } => &buf[..*len],
            Self::Heap(v) => v.as_slice(),
        }
    }
    fn to_vec(&self) -> Vec<ColorStop> {
        self.as_slice().to_vec()
    }
}

fn render_meter_rail(
    t: &Tokens,
    b: Ballistics,
    s: &MeterLook,
    muted: bool,
    horizontal: bool,
    clipped: bool,
    clip_tone: Tone,
) -> El {
    let tone = |x: Tone| t.tone(if muted { s.muted } else { x });
    let well = t.tone(s.well);
    let raw = s.ramp.as_slice();
    let n = raw.len();
    let make_stop = |idx: usize| -> ColorStop {
        let src_idx = if horizontal { n - 1 - idx } else { idx };
        let (o, x) = raw[src_idx];
        let mut c = tone(x);
        if t.chrome.gradient_accent && src_idx + 1 == n {
            c = c.mix(well, 0.72);
        }
        let offset = if horizontal { 1.0 - o } else { o }.clamp(0.0, 1.0);
        ColorStop {
            offset,
            rgba: c.to_linear_rgba().to_array(),
        }
    };
    let static_stops = if n <= 8 {
        let mut buf = [ColorStop {
            offset: 0.0,
            rgba: [0.0; 4],
        }; 8];
        for (i, slot) in buf.iter_mut().take(n).enumerate() {
            *slot = make_stop(i);
        }
        SmallStops::Inline { buf, len: n }
    } else {
        SmallStops::Heap((0..n).map(make_stop).collect())
    };
    let cover = b.depth(b.shown);
    let lit = (1.0 - cover).clamp(0.0, 1.0);
    let corner = t.chrome.field.radius.min(t.space.xxs);
    let well_rgba = well.to_linear_rgba().to_array();
    let clip_color = tone(clip_tone);
    let clip_cap = (t.stroke.bold * 1.5).max(t.space.xxs);
    let stops_slice = static_stops.as_slice();
    let key = stops_slice
        .iter()
        .fold(
            rgba_key(
                CanvasKey::new(0x6d65_7465)
                    .bool(horizontal)
                    .bool(clipped)
                    .f32(corner)
                    .f32(lit)
                    .f32(clip_cap)
                    .color(clip_color)
                    .u64(stops_slice.len() as u64),
                well_rgba,
            ),
            |k, s| rgba_key(k.f32(s.offset), s.rgba),
        )
        .finish();
    let bar = canvas_keyed(key, move |r| {
        let rect = Rect::new(r.x, r.y, r.w, r.h);
        let mut bg = Path::new();
        bg.rounded_rect(rect, corner);
        let mut ops = Vec::with_capacity(3);
        ops.push(Draw::fill(bg, solid(well)));
        let mut clipped_ops = Vec::with_capacity(2);
        if lit > 0.0 {
            let (lit_rect, p0, p1) = if horizontal {
                (
                    Rect::new(r.x, r.y, lit * r.w, r.h),
                    Point::new(r.x, r.y),
                    Point::new(r.x + r.w, r.y),
                )
            } else {
                (
                    Rect::new(r.x, r.y + (1.0 - lit) * r.h, r.w, lit * r.h),
                    Point::new(r.x, r.y),
                    Point::new(r.x, r.y + r.h),
                )
            };
            let mut fill_path = Path::new();
            fill_path.rect(lit_rect);
            clipped_ops.push(Draw::fill(
                fill_path,
                Paint::Gradient(Gradient::linear(p0, p1, static_stops.to_vec())),
            ));
        }
        if clipped && r.w > 0.0 && r.h > 0.0 {
            let cap_rect = if horizontal {
                let cap_w = clip_cap.min(r.w);
                Rect::new(r.x + r.w - cap_w, r.y, cap_w, r.h)
            } else {
                let cap_h = clip_cap.min(r.h);
                Rect::new(r.x, r.y, r.w, cap_h)
            };
            let mut cap_path = Path::new();
            cap_path.rect(cap_rect);
            clipped_ops.push(Draw::fill(cap_path, solid(clip_color)));
        }
        if !clipped_ops.is_empty() {
            if corner > 0.0 {
                ops.push(Draw::ClipRounded {
                    rect,
                    radii: [corner; 4],
                    squircle_n: 2.0,
                    ops: clipped_ops,
                });
            } else {
                ops.extend(clipped_ops);
            }
        }
        ops
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0));
    let mut layers = vec![bar];
    if b.hold > b.floor {
        let d = b.depth(b.hold);
        if horizontal {
            let x = (1.0 - d).clamp(0.0, 1.0);
            layers.push(
                row([
                    spacer().grow(x),
                    block(t.stroke.regular, Len::Pct(100.0)).fill(tone(s.hold)),
                    spacer().grow(1.0 - x),
                ])
                .align(Align::Stretch)
                .w(Len::Pct(100.0))
                .h(Len::Pct(100.0)),
            );
        } else {
            layers.push(at(
                d,
                block(Len::Pct(100.0), t.stroke.regular).fill(tone(s.hold)),
            ));
        }
    }
    stack(layers).w(Len::Pct(100.0)).h(Len::Pct(100.0))
}

fn meter_db_scale_overlay(t: &Tokens, floor: f32) -> El {
    let part = |el: El, share: f32| el.basis(0.0).grow(share).min_h(0.0);
    let ticks = [0, -12, -24, -36, -48].map(|db| {
        let text = ink_text(
            t,
            db.to_string(),
            Type::Micro,
            Face::Body,
            t.tone(Tone::Ink),
        );
        part(
            col([row([text])
                .pad((t.space.xxs, 0.0))
                .fill(t.tone(Tone::Well).with_alpha(0.72))])
            .align(Align::Center),
            METER_TOP_DB,
        )
    });
    let scale = col(ticks).align(Align::Stretch);
    let has_headroom = (floor - (METER_FLOOR_DB - METER_TOP_DB)).abs() < 0.5;
    let body = if has_headroom {
        col([part(row([]), METER_TOP_DB), part(scale, -METER_FLOOR_DB)]).align(Align::Stretch)
    } else {
        scale
    };
    body.full().pass_through()
}

impl IntoEl for Meter<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let horizontal = self.orientation == MeterOrientation::Horizontal;
        let rails = match self.channels {
            MeterChannels::Mono(b) => render_meter_rail(
                t,
                b,
                &self.look,
                self.muted,
                horizontal,
                self.clip[0],
                self.clip_tone,
            ),
            MeterChannels::Stereo([l, r]) => {
                let left = render_meter_rail(
                    t,
                    l,
                    &self.look,
                    self.muted,
                    horizontal,
                    self.clip[0],
                    self.clip_tone,
                )
                .basis(0.0)
                .grow(1.0);
                let right = render_meter_rail(
                    t,
                    r,
                    &self.look,
                    self.muted,
                    horizontal,
                    self.clip[1],
                    self.clip_tone,
                )
                .basis(0.0)
                .grow(1.0);
                if horizontal {
                    col([left, right])
                        .gap(t.space.hair)
                        .align(Align::Stretch)
                        .w(Len::Pct(100.0))
                        .h(Len::Pct(100.0))
                } else {
                    row([left, right])
                        .gap(t.space.hair)
                        .align(Align::Stretch)
                        .w(Len::Pct(100.0))
                        .h(Len::Pct(100.0))
                }
            }
        };

        let mut layers = Vec::with_capacity(3);
        layers.push(rails);
        if self.db_scale && !horizontal {
            layers.push(meter_db_scale_overlay(t, self.channels.floor()));
        }
        if let Some((norm, thickness)) = self.handle {
            let n = norm.clamp(0.0, 1.0);
            let pts = if horizontal {
                vec![(n, 0.0), (n, 1.0)]
            } else {
                let y = 1.0 - n;
                vec![(0.0, y), (1.0, y)]
            };
            let handle_tone = if self.muted {
                self.look.muted
            } else {
                Tone::Ink
            };
            layers.push(curve(t, pts.into(), handle_tone, thickness).pass_through());
        }

        let out = if layers.len() == 1 {
            layers.pop().unwrap_or_else(El::empty)
        } else {
            stack(layers).w(Len::Pct(100.0)).h(Len::Pct(100.0))
        };

        if horizontal {
            out.w(Len::Pct(100.0)).h(Len::Pct(100.0))
        } else {
            let w = self.width.unwrap_or_else(|| match self.channels {
                MeterChannels::Mono(_) => t.size.rail,
                MeterChannels::Stereo(_) => stereo_w(t),
            });
            out.w(w).h(Len::Pct(100.0))
        }
    }
}

/// Level bars side by side, filling their parent: bar `i` is lit `levels[i].0` (`0..=1`) of its
/// height from the bottom in `levels[i].1`, a data colour, over the `well` tone; a hairline apart.
#[must_use]
pub fn bars(t: &Tokens, levels: &[(f32, Color)], well: Tone) -> El {
    let well_c = t.tone(well);
    let grad = t.chrome.gradient_accent;
    let cap_h = t.stroke.regular;
    row(levels.iter().map(|&(level, ink)| {
        let lit = level.clamp(0.0, 1.0);
        let fill_el = if grad && lit > 0.0 {
            col([
                block(Len::Pct(100.0), cap_h).fill(ink),
                block(Len::Pct(100.0), 0.0)
                    .basis(0.0)
                    .grow(1.0)
                    .fill(box_fade(
                        180.0,
                        ink.mix(well_c, 0.25),
                        ink.mix(well_c, 0.82),
                    )),
            ])
            .align(Align::Stretch)
            .basis(0.0)
            .grow(lit)
        } else {
            block(Len::Pct(100.0), 0.0).basis(0.0).grow(lit).fill(ink)
        };
        col([
            block(Len::Pct(100.0), 0.0).basis(0.0).grow(1.0 - lit),
            fill_el,
        ])
        .align(Align::Stretch)
        .basis(0.0)
        .grow(1.0)
        .h(Len::Pct(100.0))
        .fill(well_c)
    }))
    .gap(t.space.hair)
    .align(Align::Stretch)
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
}

/// A left/right pair of rails a hairline apart.
#[must_use]
pub fn stereo(t: &Tokens, l: Ballistics, r: Ballistics, muted: bool) -> El {
    Meter::stereo(t, [l, r])
        .palette(MeterPalette::Accent)
        .muted(muted)
        .el()
}

/// A horizontal left-over-right stereo meter pair filling its parent.
#[must_use]
pub fn stereo_horizontal(t: &Tokens, l: Ballistics, r: Ballistics, muted: bool) -> El {
    Meter::stereo(t, [l, r])
        .palette(MeterPalette::Accent)
        .orientation(MeterOrientation::Horizontal)
        .muted(muted)
        .el()
}

/// The width of a [`stereo`] pair.
#[must_use]
pub fn stereo_w(t: &Tokens) -> f32 {
    2.0 * t.size.rail + t.space.hair
}

/// A peak readout: a dim caption over the peak in dB, or a drawn "−∞" before any signal.
#[must_use]
pub fn peak_readout(t: &Tokens, label: &str, linear: f32, tone: Tone) -> El {
    let value = if linear < 1e-5 {
        // The fonts have no ∞: a lemniscate a digit high.
        let curve: Vec<(f32, f32)> = (0..=24)
            .map(|i| {
                let a = i as f32 * std::f32::consts::TAU / 24.0;
                let d = 1.0 + a.sin().powi(2);
                (0.5 + 0.42 * a.cos() / d, 0.5 + 0.42 * a.sin() * a.cos() / d)
            })
            .collect();
        let width = t.stroke.hairline / t.text.caption;
        row([
            ink_text(t, "\u{2212}", Type::Caption, Face::Mono, t.tone(tone)),
            art(
                t,
                vec![Shape::Line {
                    pts: curve,
                    width,
                    closed: false,
                    ink: tone.into(),
                    alpha: 1.0,
                }],
                (1.0, 1.0),
                (t.text.caption, t.text.caption),
                false,
            ),
        ])
        .align(Align::Center)
    } else {
        ink_text(
            t,
            format!("{:.1}", db(linear)),
            Type::Caption,
            Face::Mono,
            t.tone(tone),
        )
    };
    col([
        ink_text(t, label, Type::Micro, Face::Body, t.tone(Tone::Dim)),
        value,
    ])
    .align(Align::Center)
}

/// dB marks down a rail to `floor`: each mark sits at `db / floor` of the height.
#[must_use]
pub fn db_scale(t: &Tokens, marks: &[i32], floor: f32) -> El {
    let mut sorted = marks.to_vec();
    sorted.sort_unstable_by(|a, b| b.cmp(a));
    let ends: Vec<f32> = sorted
        .iter()
        .skip(1)
        .map(|&d| d as f32)
        .chain([floor])
        .collect();
    let lead = -(sorted.first().copied().unwrap_or(0) as f32);
    let mut rows = Vec::new();
    if lead > 0.0 {
        rows.push(block(0.0, 0.0).basis(0.0).grow(lead));
    }
    rows.extend(sorted.iter().zip(ends).map(|(&d, end)| {
        col([ink_text(
            t,
            d.to_string(),
            Type::Micro,
            Face::Body,
            t.tone(Tone::Dim),
        )])
        .align(Align::Center)
        .basis(0.0)
        .grow(d as f32 - end)
    }));
    col(rows).align(Align::Stretch)
}

/// A waveform that fills its parent: one column per span, the spans split evenly across the
/// width, +1 at the top and -1 at the bottom. The peak range is drawn in the `peak` tone and the
/// RMS range over it in the `rms` tone, and a [`GAP`] stays open. The caller brings the spans, from
/// [`reduce`] or its own mips, about one per device pixel column.
#[derive(Debug, Clone)]
pub struct Waveform<'t> {
    t: &'t Tokens,
    spans: Arc<[Span]>,
    peak: Tone,
    rms: Tone,
}

/// A [`Waveform`] of `spans`, the peak in the accent and the RMS in ink.
#[must_use]
pub fn waveform(t: &Tokens, spans: Arc<[Span]>) -> Waveform<'_> {
    Waveform {
        t,
        spans,
        peak: Tone::Accent,
        rms: Tone::Ink,
    }
}

impl Waveform<'_> {
    #[must_use]
    pub fn peak(mut self, tone: Tone) -> Self {
        self.peak = tone;
        self
    }
    #[must_use]
    pub fn rms(mut self, tone: Tone) -> Self {
        self.rms = tone;
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Waveform<'_> {
    fn into_el(self) -> El {
        let (spans, t) = (self.spans, self.t);
        let peak_c = if t.chrome.gradient_accent {
            t.tone(self.peak).with_alpha(0.62)
        } else {
            t.tone(self.peak)
        };
        let rms_c = if t.chrome.gradient_accent {
            t.tone(self.peak).mix(t.tone(self.rms), 0.55)
        } else {
            t.tone(self.rms)
        };
        let peak = peak_c.to_linear_rgba().to_array();
        let rms = rms_c.to_linear_rgba().to_array();
        let line_c = t.tone(Tone::Hairline);
        let hair = t.stroke.hairline;
        let key = spans
            .iter()
            .fold(
                rgba_key(
                    rgba_key(
                        CanvasKey::new(0x7761_7665)
                            .u64(spans.len() as u64)
                            .color(line_c)
                            .f32(hair),
                        peak,
                    ),
                    rms,
                ),
                |k, &s| rgba_key(k, s),
            )
            .finish();
        canvas_keyed(key, move |r| {
            if spans.is_empty() {
                return vec![];
            }
            let mid = r.y + r.h * 0.5;
            let y = |a: f32| r.y + (1.0 - a.clamp(-1.0, 1.0)) * r.h / 2.0;
            let spans = spans
                .iter()
                .map(|&[lo, hi, rlo, rhi]| {
                    if lo.is_nan() {
                        [mid; 4]
                    } else {
                        [y(hi), y(lo), y(rhi), y(rlo)]
                    }
                })
                .collect();
            vec![
                Draw::stroke(
                    Path::polyline(&[Point::new(r.x, mid), Point::new(r.x + r.w, mid)]),
                    solid(line_c.with_alpha(0.5)),
                    morf_kit::paint::stroke(hair, false),
                ),
                Draw::Columns {
                    rect: Rect {
                        x: r.x,
                        y: r.y,
                        w: r.w,
                        h: r.h,
                    },
                    spans,
                    peak,
                    rms,
                },
            ]
        })
        .w(Len::Pct(100.0))
        .h(Len::Pct(100.0))
    }
}

/// A line across its parent through `pts`, each in `0..=1` of the width (x) and of the height
/// (y, 0 at the top), `width` wide in `tone`, round-joined: an envelope, an automation lane, a
/// resident-PCM trace up close.
#[must_use]
pub fn curve(t: &Tokens, pts: Arc<[(f32, f32)]>, tone: Tone, width: f32) -> El {
    curve_filled(t, pts, tone, width, 0.0)
}

fn pts_key(k: CanvasKey, pts: &[(f32, f32)]) -> u64 {
    pts.iter()
        .fold(k.u64(pts.len() as u64), |k, &(x, y)| k.f32(x).f32(y))
        .finish()
}

/// Like [`curve`], plus an optional vertical gradient under-fill (`fill_alpha > 0.0`) fading to
/// transparent at the bottom and subtle hairline reference grid lines.
#[must_use]
pub fn curve_filled(
    t: &Tokens,
    pts: Arc<[(f32, f32)]>,
    tone: Tone,
    width: f32,
    fill_alpha: f32,
) -> El {
    let ink = t.tone(tone);
    let grid = t.tone(Tone::Hairline);
    let hair = t.stroke.hairline;
    let fill_alpha = fill_alpha.clamp(0.0, 1.0);
    let key = pts_key(
        CanvasKey::new(0x6375_7276)
            .color(ink)
            .color(grid)
            .f32(hair)
            .f32(width)
            .f32(fill_alpha),
        &pts,
    );
    canvas_keyed(key, move |r| {
        if pts.len() < 2 {
            return vec![];
        }
        let mut out = Vec::with_capacity(8);
        if fill_alpha > 0.0 {
            for f in [0.25, 0.5, 0.75] {
                let y = r.y + r.h * f;
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(r.x, y), Point::new(r.x + r.w, y)]),
                    solid(grid.with_alpha(0.35)),
                    morf_kit::paint::stroke(hair, false),
                ));
                let x = r.x + r.w * f;
                out.push(Draw::stroke(
                    Path::polyline(&[Point::new(x, r.y), Point::new(x, r.y + r.h)]),
                    solid(grid.with_alpha(0.28)),
                    morf_kit::paint::stroke(hair, false),
                ));
            }
            let mut area = Path::new();
            let first = pts[0];
            area.move_to(Point::new(r.x + first.0 * r.w, r.y + first.1 * r.h));
            for &(x, y) in pts.iter().skip(1) {
                area.line_to(Point::new(r.x + x * r.w, r.y + y * r.h));
            }
            let last = pts[pts.len() - 1];
            area.line_to(Point::new(r.x + last.0 * r.w, r.y + r.h));
            area.line_to(Point::new(r.x + first.0 * r.w, r.y + r.h));
            area.close();
            out.push(Draw::fill(
                area,
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, r.y),
                    Point::new(r.x, r.y + r.h),
                    vec![
                        ColorStop {
                            offset: 0.0,
                            rgba: ink.with_alpha(fill_alpha).to_linear_rgba().to_array(),
                        },
                        ColorStop {
                            offset: 1.0,
                            rgba: ink.with_alpha(0.0).to_linear_rgba().to_array(),
                        },
                    ],
                )),
            ));
        }
        let points = pts
            .iter()
            .map(|&(x, y)| (Point::new(r.x + x * r.w, r.y + y * r.h), width))
            .collect();
        out.push(Draw::Polyline {
            points,
            paint: morf_kit::paint::solid(ink),
            cap: Cap::Round,
        });
        out
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
}

/// A glowing curve trace through `pts` (each in `0..=1` of width and height, y = 0 at top)
/// with an optional linear-gradient under-fill toward `zero_y`, a 3-layer soft halo polyline,
/// and a glowing operating head at the final point.
#[must_use]
pub fn curve_glow(
    pts: Arc<[(f32, f32)]>,
    color: Color,
    head_ink: Color,
    width: f32,
    zero_y: Option<f32>,
    dot_radius: f32,
) -> El {
    let key = pts_key(
        CanvasKey::new(0x6372_7667)
            .color(color)
            .color(head_ink)
            .f32(width)
            .bool(zero_y.is_some())
            .f32(zero_y.unwrap_or(0.0))
            .f32(dot_radius),
        &pts,
    );
    canvas_keyed(key, move |r| {
        if pts.is_empty() {
            return vec![];
        }
        let at = |x: f32, y: f32| Point::new(r.x + x * r.w, r.y + y * r.h);
        let mut out = Vec::with_capacity(7);
        if pts.len() >= 2 {
            if let Some(zy) = zero_y {
                let first = pts[0];
                let last = pts[pts.len() - 1];
                let mut area = Path::new();
                area.move_to(at(first.0, zy));
                for &(x, y) in pts.iter() {
                    area.line_to(at(x, y));
                }
                area.line_to(at(last.0, zy));
                area.close();
                out.push(Draw::fill(
                    area,
                    Paint::Gradient(Gradient::linear(
                        at(first.0, first.1),
                        at(last.0, last.1),
                        vec![
                            ColorStop {
                                offset: 0.0,
                                rgba: color.with_alpha(0.06).to_linear_rgba().to_array(),
                            },
                            ColorStop {
                                offset: 1.0,
                                rgba: color.with_alpha(0.36).to_linear_rgba().to_array(),
                            },
                        ],
                    )),
                ));
            }
            let halo = |w: f32, c: Color| Draw::Polyline {
                points: pts.iter().map(|&(x, y)| (at(x, y), w)).collect(),
                paint: solid(c),
                cap: Cap::Round,
            };
            out.push(halo(width * 4.5, color.with_alpha(0.10)));
            out.push(halo(width * 2.4, color.with_alpha(0.24)));
            out.push(halo(width * 1.35, head_ink.with_alpha(0.95)));
        }
        if dot_radius > 0.0
            && let Some(&(hx, hy)) = pts.last()
        {
            let head = at(hx, hy);
            out.push(Draw::fill(
                morf_kit::paint::disc(head, 2.8 * dot_radius),
                solid(color.with_alpha(0.14)),
            ));
            out.push(Draw::fill(
                morf_kit::paint::disc(head, 1.65 * dot_radius),
                solid(color.with_alpha(0.34)),
            ));
            out.push(Draw::fill(
                morf_kit::paint::disc(head, dot_radius),
                solid(head_ink),
            ));
        }
        out
    })
    .full()
    .pass_through()
}

/// A solid or dashed reference line through `pts`, each in `0..=1` of width and height (y 0 at
/// top), drawn in `color` at `width` px: threshold rails, target level guides, gate boundaries.
#[must_use]
pub fn guide_line(pts: Arc<[(f32, f32)]>, color: Color, width: f32, dashed: bool) -> El {
    let key = pts_key(
        CanvasKey::new(0x6775_6964)
            .color(color)
            .f32(width)
            .bool(dashed),
        &pts,
    );
    canvas_keyed(key, move |r| draw_guide_line(&pts, color, width, dashed, r))
        .full()
        .pass_through()
}

/// Unkeyed dynamic variant of [`guide_line`] for live 60 Hz audio traces and animated overlays.
///
/// Routes through MORF's transient inline geometry ring instead of persistent `RecordArena` caching.
#[must_use]
pub fn guide_line_dynamic(pts: Arc<[(f32, f32)]>, color: Color, width: f32, dashed: bool) -> El {
    canvas_sized(move |r| draw_guide_line(&pts, color, width, dashed, r))
        .full()
        .pass_through()
}

fn draw_guide_line(
    pts: &[(f32, f32)],
    color: Color,
    width: f32,
    dashed: bool,
    r: morf::Rect,
) -> Vec<Draw> {
    if pts.len() < 2 {
        return vec![];
    }
    let mapped: Vec<Point> = pts
        .iter()
        .map(|&(x, y)| Point::new(r.x + x * r.w, r.y + y * r.h))
        .collect();
    let mut st = morf_kit::paint::stroke(width, true);
    if dashed {
        st.dash = vec![5.0, 4.0];
    }
    vec![Draw::stroke(Path::polyline(&mapped), solid(color), st)]
}

/// A horizontal translucent band between normalized heights `y0` and `y1` (`0..=1`, 0 at top)
/// across the full width of the parent: quiet gate zones, headroom bands, tolerance windows.
#[must_use]
pub fn band_fill(y0: f32, y1: f32, color: Color) -> El {
    let (lo, hi) = (y0.min(y1).clamp(0.0, 1.0), y0.max(y1).clamp(0.0, 1.0));
    let key = CanvasKey::new(0x6261_6e64)
        .f32(lo)
        .f32(hi)
        .color(color)
        .finish();
    canvas_keyed(key, move |r| {
        if hi <= lo {
            return vec![];
        }
        let rect = Rect {
            x: r.x,
            y: r.y + lo * r.h,
            w: r.w,
            h: (hi - lo) * r.h,
        };
        let mut path = Path::new();
        path.rect(rect);
        vec![Draw::fill(path, solid(color))]
    })
    .full()
    .pass_through()
}

/// A closed filled polygon through `pts`, each in `0..=1` of width and height (y 0 at top),
/// painted in `color`: vertical balance ribbons, filled envelopes, arbitrary data regions.
#[must_use]
pub fn poly_fill(pts: Arc<[(f32, f32)]>, color: Color) -> El {
    let key = pts_key(CanvasKey::new(0x706f_6c79).color(color), &pts);
    canvas_keyed(key, move |r| draw_poly_fill(&pts, color, r))
        .full()
        .pass_through()
}

/// Unkeyed dynamic variant of [`poly_fill`] for live 60 Hz audio fills and ribbons.
///
/// Routes through MORF's transient inline geometry ring instead of persistent `RecordArena` caching.
#[must_use]
pub fn poly_fill_dynamic(pts: Arc<[(f32, f32)]>, color: Color) -> El {
    canvas_sized(move |r| draw_poly_fill(&pts, color, r))
        .full()
        .pass_through()
}

/// Renders multiple closed filled polygons in a single unkeyed `canvas_sized` draw callback.
#[must_use]
pub fn poly_fills_dynamic(polys: Vec<(Vec<(f32, f32)>, Color)>) -> El {
    canvas_sized(move |r| {
        let mut out = Vec::with_capacity(polys.len());
        for (pts, color) in &polys {
            if pts.len() < 3 {
                continue;
            }
            let mut path = Path::new();
            path.move_to(Point::new(r.x + pts[0].0 * r.w, r.y + pts[0].1 * r.h));
            for &(x, y) in &pts[1..] {
                path.line_to(Point::new(r.x + x * r.w, r.y + y * r.h));
            }
            path.close();
            out.push(Draw::fill(path, solid(*color)));
        }
        out
    })
    .full()
    .pass_through()
}

/// Renders multiple colored polylines in a single unkeyed `canvas_sized` draw callback.
#[must_use]
pub fn polylines_dynamic(segments: Vec<(Vec<(f32, f32)>, Color)>, width: f32) -> El {
    canvas_sized(move |r| {
        let mut st = morf_kit::paint::stroke(width, true);
        st.cap = Cap::Round;
        let mut out = Vec::with_capacity(segments.len());
        for (pts, color) in &segments {
            if pts.len() < 2 {
                continue;
            }
            let mapped: Vec<Point> = pts
                .iter()
                .map(|&(x, y)| Point::new(r.x + x * r.w, r.y + y * r.h))
                .collect();
            out.push(Draw::stroke(
                Path::polyline(&mapped),
                solid(*color),
                st.clone(),
            ));
        }
        out
    })
    .full()
    .pass_through()
}

/// Unkeyed translucent spotlight band (`[lo, hi]`) plus crisp center hairline for live band audition.
///
/// When `vertical` is `false`, `lo..hi` and `center` are normalized X coordinates (`0..=1`);
/// when `vertical` is `true`, they are normalized Y coordinates (`0..=1`, top to bottom).
#[must_use]
pub fn audition_band_overlay(
    lo: f32,
    hi: f32,
    center: f32,
    fill: Color,
    line: Color,
    line_w: f32,
    vertical: bool,
) -> El {
    let lo = if lo.is_finite() { lo } else { 0.0 };
    let hi = if hi.is_finite() { hi } else { lo };
    let center = if center.is_finite() {
        center
    } else {
        0.5 * (lo + hi)
    };
    let (a, b) = (lo.min(hi).clamp(0.0, 1.0), lo.max(hi).clamp(0.0, 1.0));
    let c = center.clamp(0.0, 1.0);
    canvas_sized(move |r| {
        let mut out = Vec::with_capacity(2);
        let rect = if vertical {
            Rect {
                x: r.x,
                y: r.y + a * r.h,
                w: r.w,
                h: ((b - a) * r.h).max(line_w),
            }
        } else {
            Rect {
                x: r.x + a * r.w,
                y: r.y,
                w: ((b - a) * r.w).max(line_w),
                h: r.h,
            }
        };
        let mut band = Path::new();
        band.rect(rect);
        out.push(Draw::fill(band, solid(fill)));
        let (p0, p1) = if vertical {
            (
                Point::new(r.x, r.y + c * r.h),
                Point::new(r.x + r.w, r.y + c * r.h),
            )
        } else {
            (
                Point::new(r.x + c * r.w, r.y),
                Point::new(r.x + c * r.w, r.y + r.h),
            )
        };
        let st = morf_kit::paint::stroke(line_w, true);
        out.push(Draw::stroke(Path::polyline(&[p0, p1]), solid(line), st));
        out
    })
    .full()
    .pass_through()
}

fn draw_poly_fill(pts: &[(f32, f32)], color: Color, r: morf::Rect) -> Vec<Draw> {
    if pts.len() < 3 {
        return vec![];
    }
    let mut path = Path::new();
    path.move_to(Point::new(r.x + pts[0].0 * r.w, r.y + pts[0].1 * r.h));
    for &(x, y) in &pts[1..] {
        path.line_to(Point::new(r.x + x * r.w, r.y + y * r.h));
    }
    path.close();
    vec![Draw::fill(path, solid(color))]
}

/// Filled rectangles over the parent: `tiles[i] = [x0, x1, y0, y1]`, each in `0..=1` of the width
/// and the height (y 0 at the top), in `tone`, at least a hairline wide and corners rounded by
/// the smallest step: note tiles in a piano roll, detected regions, markers with length.
#[must_use]
pub fn tiles(t: &Tokens, tiles: Arc<[[f32; 4]]>, tone: Tone) -> El {
    let (ink, hair, corner) = (t.tone(tone), t.stroke.hairline, t.space.hair);
    let key = tiles
        .iter()
        .fold(
            CanvasKey::new(0x7469_6c65)
                .color(ink)
                .f32(hair)
                .f32(corner)
                .u64(tiles.len() as u64),
            |k, &t| rgba_key(k, t),
        )
        .finish();
    canvas_keyed(key, move |r| {
        tiles
            .iter()
            .filter(|[x0, x1, y0, y1]| x1 >= &0.0 && x0 <= &1.0 && y1 >= &0.0 && y0 <= &1.0)
            .map(|&[x0, x1, y0, y1]| {
                let (x0, x1) = (x0.clamp(0.0, 1.0), x1.clamp(0.0, 1.0));
                let (y0, y1) = (y0.clamp(0.0, 1.0), y1.clamp(0.0, 1.0));
                let rect = Rect {
                    x: r.x + x0 * r.w,
                    y: r.y + y0 * r.h,
                    w: ((x1 - x0) * r.w).max(hair),
                    h: ((y1 - y0) * r.h).max(hair),
                };
                let mut path = Path::new();
                path.rounded_rect(rect, corner.min(rect.w / 2.0).min(rect.h / 2.0));
                Draw::fill(path, solid(ink))
            })
            .collect()
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
}

/// Ticks down the full height of the parent at `ticks[i].0` of its width (`0..=1`), each labelled
/// with `ticks[i].1` in the caption size just right of its tick, all in the dim tone: a time ruler,
/// a key strip turned on its side. One line high.
#[must_use]
pub fn ruler(t: &Tokens, ticks: Vec<(f32, String)>) -> El {
    let (font, ink, size, gap, hair) = (
        t.fonts.get(Face::Body).cloned(),
        t.tone(Tone::Dim),
        t.text.caption,
        t.space.xxs,
        t.stroke.hairline,
    );
    let key = ticks
        .iter()
        .fold(
            CanvasKey::new(0x7275_6c65)
                .font(font.as_ref())
                .color(ink)
                .f32(size)
                .f32(gap)
                .f32(hair)
                .u64(ticks.len() as u64),
            |k, (at, s)| k.f32(*at).str(s),
        )
        .finish();
    canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(ticks.len() * 2);
        for (at, text) in &ticks {
            if !(0.0..=1.0).contains(at) {
                continue;
            }
            let x = (r.x + at * r.w).round() + hair / 2.0;
            let mut p = Path::new();
            p.move_to(Point::new(x, r.y));
            p.line_to(Point::new(x, r.y + r.h));
            out.push(Draw::stroke(
                p,
                solid(ink),
                morf_kit::paint::stroke(hair, false),
            ));
            if let Some((path, b)) = font.as_ref().and_then(|f| outline(f, text, size))
                && x + gap + b.w <= r.x + r.w
            {
                out.push(morf_kit::paint::fill_at(
                    &path,
                    x + gap - b.x,
                    r.y + gap - b.y,
                    ink,
                ));
            }
        }
        out
    })
    .w(Len::Pct(100.0))
    .h(t.size.line)
}

/// The scale beside a plot: `ticks[i].1` centred on `ticks[i].0` (`0..=1`) of the length, in the
/// caption size and the dim tone. The first and last label stay inside. Along the bottom it is as
/// wide as its parent and one line high; `upright` it is as high as its parent, as wide as its
/// longest label, and aligned right, against the plot. Labels that would touch are left out.
#[must_use]
pub fn axis(t: &Tokens, ticks: Vec<(f32, String)>, upright: bool) -> El {
    axis_labels(t, ticks, upright, false)
}

/// Center text across a frequency ruler or a bipolar scale.
#[must_use]
pub fn centered_axis(t: &Tokens, ticks: Vec<(f32, String)>, upright: bool) -> El {
    axis_labels(t, ticks, upright, true)
}

fn axis_labels(t: &Tokens, mut ticks: Vec<(f32, String)>, upright: bool, centered: bool) -> El {
    ticks.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (ink, size, gap) = (t.tone(Tone::Dim), t.text.caption, t.space.s);
    let font = t.fonts.get(Face::Mono).cloned();
    let labels: Vec<_> = ticks
        .iter()
        .filter_map(|(at, s)| Some((*at, outline(font.as_ref()?, s, size)?)))
        .collect();
    let widest = labels.iter().fold(0.0_f32, |w, (_, (_, b))| w.max(b.w));
    let key = ticks
        .iter()
        .fold(
            CanvasKey::new(0x6178_6973)
                .bool(centered)
                .font(font.as_ref())
                .color(ink)
                .f32(size)
                .f32(gap)
                .u64(u64::from(upright)),
            |k, (at, s)| k.f32(*at).str(s),
        )
        .finish();
    let el = canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(labels.len());
        let mut end = f32::NEG_INFINITY;
        for (at, (path, b)) in &labels {
            let (from, room, own) = if upright {
                (r.y, r.h, b.h)
            } else {
                (r.x, r.w, b.w)
            };
            let start = (from + at * room - own / 2.0).clamp(from, from + (room - own).max(0.0));
            if start < end + gap {
                continue;
            }
            end = start + own;
            let (x, y) = if upright {
                (
                    if centered {
                        r.x + (r.w - b.w) * 0.5
                    } else {
                        r.x + r.w - gap - b.w
                    },
                    start,
                )
            } else {
                (start, r.y + (r.h - b.h) / 2.0)
            };
            out.push(morf_kit::paint::fill_at(path, x - b.x, y - b.y, ink));
        }
        out
    });
    if upright {
        el.w(widest + gap).h(Len::Fill).fixed()
    } else {
        el.w(Len::Fill).h(t.size.line)
    }
}

/// Handles at `pts`, each in `0..=1` of the width (x) and of the height (y, 0 at the top), for the
/// points of a [`curve`]. The one at `lit` has a halo.
#[must_use]
pub fn nodes(t: &Tokens, pts: Vec<(f32, f32)>, tone: Tone, lit: Option<usize>) -> El {
    let (ink, ground) = (t.tone(tone), t.tone(Tone::Canvas));
    let (radius, line) = (t.size.dot * 0.75, t.stroke.regular);
    let key = pts
        .iter()
        .fold(
            CanvasKey::new(0x6E6F_6465)
                .color(ink)
                .color(ground)
                .f32(radius)
                .f32(line)
                .u64(lit.map_or(u64::MAX, |i| i as u64)),
            |k, &(x, y)| k.f32(x).f32(y),
        )
        .finish();
    canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(3 * pts.len());
        for (i, &(x, y)) in pts.iter().enumerate() {
            let at = Point::new(r.x + x * r.w, r.y + y * r.h);
            let mut disc = |r, ink| out.push(Draw::fill(morf_kit::paint::disc(at, r), solid(ink)));
            if lit == Some(i) {
                disc(2.0 * radius + line, ink.with_alpha(0.25));
            }
            // A ring of ground keeps it apart from the line it sits on.
            disc(radius + line, ground);
            disc(radius, ink);
        }
        out
    })
    .full()
    .pass_through()
}

/// A light wash between the line through `pts` and the height `level`, in the coordinates of a
/// [`curve`]: the side of a limit that nothing gets to.
#[must_use]
pub fn shade(t: &Tokens, pts: Arc<[(f32, f32)]>, level: f32, tone: Tone, alpha: f32) -> El {
    let ink = t.tone(tone).with_alpha(alpha);
    let key = CanvasKey::new(0x7368_6164).color(ink).f32(level);
    let key = pts.iter().fold(key, |k, &(x, y)| k.f32(x).f32(y));
    canvas_keyed(key.finish(), move |r| {
        let (Some(first), Some(last)) = (pts.first(), pts.last()) else {
            return vec![];
        };
        let at = |x: f32, y: f32| Point::new(r.x + x * r.w, r.y + y * r.h);
        let mut area = Path::new();
        area.move_to(at(first.0, level));
        for &(x, y) in pts.iter() {
            area.line_to(at(x, y));
        }
        area.line_to(at(last.0, level));
        area.close();
        vec![Draw::fill(area, solid(ink))]
    })
    .full()
    .pass_through()
}

/// A drag handle between two neighbours that share `extent` points along the parent's axis
/// (`across` for side-by-side neighbours, else stacked): a drag moves `*frac`, the first
/// neighbour's share, by its travel over `extent`, kept in `min..=1 - min`. Returns whether it
/// moved and the handle.
pub fn splitter(
    ui: &Ui,
    t: &Tokens,
    id: &str,
    frac: &mut f32,
    extent: f32,
    min: f32,
    across: bool,
) -> (bool, El) {
    let d = ui.drag_delta_px(id);
    let travel = if across { d.x } else { d.y };
    let before = *frac;
    if travel != 0.0 && extent > 0.0 {
        let min = min.clamp(0.0, 0.5);
        *frac = (*frac + travel / extent).clamp(min, 1.0 - min);
    }
    let hot = ui.hovered(id) || ui.active(id);
    let grip = t.tone(if hot { Tone::Accent } else { Tone::Hairline });
    let el = if across {
        col([
            spacer(),
            block(t.stroke.regular, Len::Pct(100.0)).fill(grip),
            spacer(),
        ])
        .align(Align::Center)
        .w(t.space.s)
        .h(Len::Pct(100.0))
        .cursor(morf::prelude::Cursor::EwResize)
    } else {
        row([
            spacer(),
            block(Len::Pct(100.0), t.stroke.regular).fill(grip),
            spacer(),
        ])
        .align(Align::Center)
        .h(t.space.s)
        .w(Len::Pct(100.0))
        .cursor(morf::prelude::Cursor::NsResize)
    };
    (*frac != before, el.id(id))
}

/// The axis new lines scroll in along: [`Scroll::Columns`] puts time across (newest at the right),
/// [`Scroll::Rows`] puts it down (newest at the bottom).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    Columns,
    Rows,
}

/// The value grid behind a [`heatmap`]: `cols` x `rows` cells in `0..=1`, stored as 16-bit
/// values in a core [`Image`] ring. The caller keeps it and feeds it; clones share the cells.
/// A pushed line changes only its own cells, so the GPU uploads one line, and the image keeps its
/// identity (no new `Image` each frame). An internal byte scratch buffer is reused across calls so
/// steady-state [`Self::push`] does zero heap allocations.
#[derive(Debug)]
pub struct Heat {
    image: Image,
    scroll: Scroll,
    scratch: Mutex<Vec<u8>>,
}

impl Clone for Heat {
    fn clone(&self) -> Self {
        Self {
            image: self.image.clone(),
            scroll: self.scroll,
            scratch: Mutex::new(Vec::new()),
        }
    }
}

impl Heat {
    /// An all-zero grid that scrolls along `scroll`.
    #[must_use]
    pub fn new(cols: u32, rows: u32, scroll: Scroll) -> Self {
        let line_cap = if scroll == Scroll::Columns {
            rows
        } else {
            cols
        } as usize
            * 2;
        Self {
            image: Image::blank(cols, rows, ImageFormat::R16),
            scroll,
            scratch: Mutex::new(Vec::with_capacity(line_cap)),
        }
    }
    /// Cells per line: rows for [`Scroll::Columns`], columns for [`Scroll::Rows`].
    #[must_use]
    pub fn line_len(&self) -> usize {
        let t = self.image.texels();
        let [c, r] = t.size();
        (if self.scroll == Scroll::Columns { r } else { c }) as usize
    }
    /// Scrolls in one line of [`Self::line_len`] values, top (left) first, quantizing into the
    /// caller-supplied `scratch` buffer with zero heap allocation once `scratch` has capacity for
    /// `values.len() * 2` bytes.
    ///
    /// # Panics
    /// When `values` is not one line long.
    pub fn push_into(&self, values: &[f32], scratch: &mut Vec<u8>) {
        quantize_into(values, scratch);
        match self.scroll {
            Scroll::Columns => self.image.push_column(scratch),
            Scroll::Rows => self.image.push_row(scratch),
        }
    }
    /// Scrolls in one line of [`Self::line_len`] values, top (left) first, reusing an internal
    /// scratch buffer so steady-state calls perform zero heap allocations.
    ///
    /// # Panics
    /// When `values` is not one line long.
    pub fn push(&self, values: &[f32]) {
        let mut scratch = self
            .scratch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.push_into(values, &mut scratch);
    }
    /// Replaces the stored cells, row-major in storage order (`cols * rows` values).
    ///
    /// # Panics
    /// When `values` is not the whole grid.
    pub fn fill(&self, values: &[f32]) {
        let [c, r] = self.image.texels().size();
        let mut scratch = self
            .scratch
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        quantize_into(values, &mut scratch);
        self.image.write([0, 0, c, r], &scratch);
    }
    /// The core image the heatmap draws.
    #[must_use]
    pub fn image(&self) -> &Image {
        &self.image
    }
}

/// Quantizes `0..=1` values into `scratch` as little-endian 16-bit cells (out of range clamps,
/// NaN maps to 0). Reuses `scratch`'s existing allocation when already large enough.
fn quantize_into(values: &[f32], scratch: &mut Vec<u8>) {
    scratch.clear();
    scratch.reserve(values.len() * 2);
    for &v in values {
        let q = (v.clamp(0.0, 1.0) * 65535.0).round() as u16;
        scratch.extend_from_slice(&q.to_le_bytes());
    }
}

/// `tones` spread evenly from 0 to 1: a heat ramp made of design tokens.
fn stops_from_colors<T>(items: &[T], mut color_of: impl FnMut(&T) -> Color) -> Vec<ColorStop> {
    let last = items.len().saturating_sub(1).max(1) as f32;
    items
        .iter()
        .enumerate()
        .map(|(i, item)| ColorStop {
            offset: i as f32 / last,
            rgba: color_of(item).to_linear_rgba().to_array(),
        })
        .collect()
}

#[must_use]
pub fn heat_ramp(t: &Tokens, tones: &[Tone]) -> Vec<ColorStop> {
    stops_from_colors(tones, |&tone| t.tone(tone))
}

fn hex_ramp(hexes: &[u32]) -> Vec<ColorStop> {
    stops_from_colors(hexes, |&hex| Color::from_hex(hex))
}

/// Smooth perceptual Magma spectral ramp (dark-indigo -> crimson -> amber -> cream).
#[must_use]
pub fn heat_ramp_magma() -> Vec<ColorStop> {
    hex_ramp(&[
        0x090813, 0x1E1242, 0x52176E, 0x8F286D, 0xCC4256, 0xF57F42, 0xFBC768, 0xFCF5C2,
    ])
}

/// Smooth perceptual Viridis spectral ramp (deep navy -> teal -> emerald -> bright yellow).
#[must_use]
pub fn heat_ramp_viridis() -> Vec<ColorStop> {
    hex_ramp(&[0x0D0B24, 0x242A64, 0x26587C, 0x1F8A7B, 0x62BE5D, 0xF2E54B])
}

/// Obsidian spectral ramp (obsidian -> deep indigo -> electric cyan -> yellow modulation -> hot ice).
#[must_use]
pub fn heat_ramp_obsidian() -> Vec<ColorStop> {
    hex_ramp(&[0x0C0B1A, 0x161B3E, 0x1E467A, 0x3EA0EB, 0xDDD46E, 0xF5F7FF])
}

/// A heatmap that fills its parent, smoothly bilinear-sampled by default (`ImageFilter::Linear`),
/// coloured through a ramp of tones or an explicit perceptual [`ColorStop`] ramp.
#[derive(Debug, Clone)]
pub struct Heatmap<'t> {
    t: &'t Tokens,
    heat: Heat,
    tones: Vec<Tone>,
    ramp: Option<Vec<ColorStop>>,
    filter: ImageFilter,
}

/// A [`Heatmap`] of `heat` (bilinear [`ImageFilter::Linear`] by default).
#[must_use]
pub fn heatmap<'t>(t: &'t Tokens, heat: &Heat) -> Heatmap<'t> {
    Heatmap {
        t,
        heat: heat.clone(),
        tones: vec![Tone::Well, Tone::Accent, Tone::Warning, Tone::Danger],
        ramp: None,
        filter: ImageFilter::Linear,
    }
}

impl Heatmap<'_> {
    /// The tones values run through, low to high.
    #[must_use]
    pub fn tones(mut self, tones: &[Tone]) -> Self {
        self.tones = tones.to_vec();
        self.ramp = None;
        self
    }
    /// Uses an explicit multi-stop colour ramp (e.g. [`heat_ramp_magma`], [`heat_ramp_viridis`]).
    #[must_use]
    pub fn ramp(mut self, stops: Vec<ColorStop>) -> Self {
        self.ramp = Some(stops);
        self
    }
    /// Overrides the sampling filter (default [`ImageFilter::Linear`]).
    #[must_use]
    pub fn filter(mut self, filter: ImageFilter) -> Self {
        self.filter = filter;
        self
    }
    #[must_use]
    pub fn el(self) -> El {
        self.into_el()
    }
}

impl IntoEl for Heatmap<'_> {
    fn into_el(self) -> El {
        let ramp = self.ramp.unwrap_or_else(|| heat_ramp(self.t, &self.tones));
        image(self.heat.image.with_ramp(ramp))
            .filter(self.filter)
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::PaintCmd;
    use morf::prelude::Input;
    use morf_kit::testing::Bench;

    fn collect_gradient_stops(draws: &[Draw], out: &mut Vec<Vec<ColorStop>>) {
        for draw in draws {
            match draw {
                Draw::Fill {
                    paint: Paint::Gradient(Gradient::Linear { stops, .. }),
                    ..
                } => out.push(stops.as_slice().to_vec()),
                Draw::Clip { ops, .. }
                | Draw::ClipRounded { ops, .. }
                | Draw::ClipPath { ops, .. } => collect_gradient_stops(ops, out),
                _ => {}
            }
        }
    }

    fn meter_gradients(t: &Tokens, cover: f32, horizontal: bool) -> (Vec<Vec<ColorStop>>, usize) {
        let mut bal = Ballistics::new(-60.0);
        bal.shown = cover * bal.floor;
        let mut bench = morf_kit::testing::Bench::new((120.0, 120.0));
        bench.frame(Default::default(), &mut |_| {
            meter(t, bal).horizontal(horizontal).el().size(20.0, 100.0)
        });
        let mut gradients = Vec::new();
        let mut solid_fills = 0usize;
        for cmd in &bench.ui.scene().commands {
            let slice: &[Draw] = match cmd {
                PaintCmd::Draw(d) => std::slice::from_ref(d),
                PaintCmd::Draws { draws, .. } => draws,
                _ => &[],
            };
            collect_gradient_stops(slice, &mut gradients);
            for d in slice {
                if matches!(
                    d,
                    Draw::Fill {
                        paint: Paint::Solid(_),
                        ..
                    }
                ) {
                    solid_fills += 1;
                }
            }
        }
        (gradients, solid_fills)
    }

    #[test]
    fn meter_emits_static_gradient_stops_across_levels_and_omits_gradient_when_silent() {
        let t = Tokens::default();
        for horizontal in [false, true] {
            let mut baseline: Option<Vec<ColorStop>> = None;
            for cover in [0.0, 0.25, 0.5, 0.75] {
                let (grads, solids) = meter_gradients(&t, cover, horizontal);
                assert_eq!(
                    solids, 1,
                    "horizontal={horizontal} cover={cover}: expected solid well"
                );
                assert_eq!(
                    grads.len(),
                    1,
                    "horizontal={horizontal} cover={cover}: expected exactly 1 gradient"
                );
                match &baseline {
                    None => baseline = Some(grads[0].clone()),
                    Some(expected) => assert_eq!(
                        &grads[0], expected,
                        "horizontal={horizontal} cover={cover}: stops must stay static"
                    ),
                }
            }
            let (silent_grads, silent_solids) = meter_gradients(&t, 1.0, horizontal);
            assert_eq!(
                silent_solids, 1,
                "horizontal={horizontal}: silent meter still paints solid well"
            );
            assert!(
                silent_grads.is_empty(),
                "horizontal={horizontal}: silent meter must emit zero gradient draws"
            );
        }
    }

    #[test]
    fn curve_glow_paints_halo_fill_and_head_and_handles_short_slices() {
        let t = Tokens::studio();
        let accent = t.tone(Tone::Accent);
        let ink = t.tone(Tone::Ink);

        // Multi-point with gradient zero_y fill: produces non-empty paint commands and visible pixels.
        let pts: Arc<[(f32, f32)]> = Arc::from([(0.1, 0.8), (0.5, 0.4), (0.9, 0.2)]);
        let mut bench = Bench::new((160.0, 120.0));
        bench.frame(Input::default(), &mut |_| {
            stack([curve_glow(pts.clone(), accent, ink, 2.0, Some(0.9), 4.0)])
                .fill(t.tone(Tone::Well))
                .w(Len::Fill)
                .h(Len::Fill)
        });
        assert!(
            !bench.ui.scene().commands.is_empty(),
            "curve_glow must emit paint commands"
        );
        let px = bench.render(1.0);
        let bg = px.pixel(0, 0);
        let mut lit = 0usize;
        for y in 0..px.height() {
            for x in 0..px.width() {
                let p = px.pixel(x, y);
                let diff = p[0].abs_diff(bg[0]) as u32
                    + p[1].abs_diff(bg[1]) as u32
                    + p[2].abs_diff(bg[2]) as u32;
                if diff > 8 {
                    lit += 1;
                }
            }
        }
        assert!(lit > 40, "curve_glow must render visible pixels, got {lit}");

        // Empty slice: never panics and emits no glow pixels.
        let empty: Arc<[(f32, f32)]> = Arc::from([]);
        let mut bench_empty = Bench::new((80.0, 60.0));
        bench_empty.frame(Input::default(), &mut |_| {
            stack([curve_glow(empty.clone(), accent, ink, 2.0, Some(0.5), 4.0)])
                .fill(t.tone(Tone::Well))
                .w(Len::Fill)
                .h(Len::Fill)
        });
        let px_empty = bench_empty.render(1.0);
        let bg_empty = px_empty.pixel(0, 0);
        for y in 0..px_empty.height() {
            for x in 0..px_empty.width() {
                let p = px_empty.pixel(x, y);
                let max_diff = p[0]
                    .abs_diff(bg_empty[0])
                    .max(p[1].abs_diff(bg_empty[1]))
                    .max(p[2].abs_diff(bg_empty[2]));
                assert!(
                    max_diff <= 2,
                    "empty curve_glow must leave background untouched: got {p:?} vs {bg_empty:?}"
                );
            }
        }

        // Single-point slice: never panics and paints the operating head dot.
        let single: Arc<[(f32, f32)]> = Arc::from([(0.5, 0.5)]);
        let mut bench_one = Bench::new((80.0, 60.0));
        bench_one.frame(Input::default(), &mut |_| {
            stack([curve_glow(single.clone(), accent, ink, 2.0, Some(0.9), 4.0)])
                .fill(t.tone(Tone::Well))
                .w(Len::Fill)
                .h(Len::Fill)
        });
        let px_one = bench_one.render(1.0);
        let bg_one = px_one.pixel(0, 0);
        assert_ne!(
            px_one.pixel(40, 30),
            bg_one,
            "single-point curve_glow must still draw the head dot"
        );
    }

    #[test]
    fn dynamic_plot_helpers_paint_unkeyed_geometry() {
        let t = Tokens::studio();
        let accent = t.tone(Tone::Accent);
        let danger = t.tone(Tone::Danger);

        let mut bench = Bench::new((120.0, 80.0));
        bench.frame(Input::default(), &mut |_| {
            stack([
                poly_fill_dynamic(
                    Arc::from([(0.0, 0.5), (0.5, 0.2), (1.0, 0.5)]),
                    accent.with_alpha(0.35),
                ),
                poly_fills_dynamic(vec![(
                    vec![(0.0, 0.5), (0.5, 0.8), (1.0, 0.5)],
                    danger.with_alpha(0.35),
                )]),
                polylines_dynamic(
                    vec![
                        (vec![(0.0, 0.5), (0.5, 0.2)], accent),
                        (vec![(0.5, 0.5), (1.0, 0.8)], danger),
                    ],
                    2.0,
                ),
                guide_line_dynamic(Arc::from([(0.0, 0.5), (1.0, 0.5)]), accent, 1.5, false),
                audition_band_overlay(0.4, 0.6, 0.5, accent.with_alpha(0.2), accent, 1.5, false),
            ])
            .fill(t.tone(Tone::Well))
            .w(Len::Fill)
            .h(Len::Fill)
        });
        let px = bench.render(1.0);
        let bg = px.pixel(2, 2);
        assert_ne!(px.pixel(60, 40), bg, "dynamic overlays must paint center");
    }
}
