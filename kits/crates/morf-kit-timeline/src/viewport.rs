//! Sub-sample `f64` timeline viewport and orientation-aware coordinate transforms.

use morf::Rect;
use morf::geometry::Point;

/// Time unit displayed on the ruler and used for adaptive grid spacing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TimeUnit {
    /// Decimal and sexagesimal wall-clock seconds (`0.25s`, `01:23.4`, `02:00:00`).
    #[default]
    Seconds,
    /// Integer sample indices scaled by [`TimelineViewport::sample_rate`].
    Samples,
    /// Musical bars, beats, and subdivisions scaled by [`TimelineViewport::bpm`] and
    /// [`TimelineViewport::beats_per_bar`].
    BeatsBars,
}

/// Flow direction of the timeline's primary (time) axis.
///
/// Switching orientation swaps axes inside [`TimelineViewport`] without duplicating drawing or
/// hit-testing code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Orientation {
    /// Time increases left to right; cross axis runs top to bottom.
    #[default]
    Horizontal,
    /// Time increases top to bottom; cross axis runs left to right.
    VerticalTopDown,
    /// Waterfall flow: time increases bottom to top; cross axis runs left to right.
    VerticalBottomUp,
}

impl Orientation {
    /// Returns `true` when time flows along the Y axis.
    #[inline]
    #[must_use]
    pub const fn is_vertical(self) -> bool {
        !matches!(self, Self::Horizontal)
    }

    /// Extent of `rect` along the time axis in logical pixels.
    #[inline]
    #[must_use]
    pub fn time_span(self, rect: Rect) -> f64 {
        if self.is_vertical() {
            f64::from(rect.h)
        } else {
            f64::from(rect.w)
        }
    }

    /// Extent of `rect` along the cross axis in logical pixels.
    #[inline]
    #[must_use]
    pub fn cross_span(self, rect: Rect) -> f64 {
        if self.is_vertical() {
            f64::from(rect.w)
        } else {
            f64::from(rect.h)
        }
    }

    /// Leading pixel edge of `rect` along the time axis (always `rect.x` or `rect.y`).
    #[inline]
    #[must_use]
    pub fn time_origin(self, rect: Rect) -> f64 {
        if self.is_vertical() {
            f64::from(rect.y)
        } else {
            f64::from(rect.x)
        }
    }

    /// Leading pixel edge of `rect` along the cross axis.
    #[inline]
    #[must_use]
    pub fn cross_origin(self, rect: Rect) -> f64 {
        if self.is_vertical() {
            f64::from(rect.x)
        } else {
            f64::from(rect.y)
        }
    }
}

/// Visible window along one `f64` axis, clamped to `[0.0, total]` with a minimum span floor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeAxis {
    /// Start of the visible window (in seconds).
    pub start: f64,
    /// Duration of the visible window (in seconds, strictly positive).
    pub span: f64,
    /// Total document duration (in seconds).
    pub total: f64,
    /// Minimum allowed visible span (in seconds).
    pub min_span: f64,
}

impl Default for TimeAxis {
    fn default() -> Self {
        Self::new(60.0, 16.0 / 48_000.0)
    }
}

impl TimeAxis {
    /// Creates an axis covering `[0.0, total]` with minimum zoom span `min_span`.
    #[must_use]
    pub fn new(total: f64, min_span: f64) -> Self {
        let min_span = if min_span.is_finite() && min_span > 0.0 {
            min_span
        } else {
            1e-6
        };
        let total = if total.is_finite() && total > 0.0 {
            total.max(min_span)
        } else {
            min_span
        };
        Self {
            start: 0.0,
            span: total,
            total,
            min_span,
        }
    }

    /// End of the visible window (`start + span`).
    #[inline]
    #[must_use]
    pub fn end(&self) -> f64 {
        self.start + self.span
    }

    /// Logical pixels per world unit across `extent_px`.
    #[inline]
    #[must_use]
    pub fn px_per_unit(&self, extent_px: f64) -> f64 {
        if !extent_px.is_finite() || extent_px <= 0.0 || !self.span.is_finite() || self.span <= 0.0
        {
            0.0
        } else {
            extent_px / self.span
        }
    }

    /// World units per logical pixel across `extent_px`.
    #[inline]
    #[must_use]
    pub fn unit_per_px(&self, extent_px: f64) -> f64 {
        if !extent_px.is_finite() || extent_px <= 0.0 || !self.span.is_finite() || self.span <= 0.0
        {
            0.0
        } else {
            self.span / extent_px
        }
    }

    /// Clamps `min_span`, `total`, `span`, and `start` to valid finite bounds.
    pub fn clamp(&mut self) {
        if !self.min_span.is_finite() || self.min_span <= 0.0 {
            self.min_span = 1e-6;
        }
        if !self.total.is_finite() || self.total < self.min_span {
            self.total = self.min_span;
        }
        if !self.span.is_finite() || self.span <= 0.0 {
            self.span = self.total;
        }
        self.span = self.span.clamp(self.min_span, self.total);
        let max_start = (self.total - self.span).max(0.0);
        if !self.start.is_finite() {
            self.start = 0.0;
        }
        self.start = self.start.clamp(0.0, max_start);
    }

    /// Normalizes world coordinate `t` into `[0.0, 1.0]` for the visible window (unclamped).
    #[inline]
    #[must_use]
    pub fn norm_of(&self, t: f64) -> f64 {
        if !t.is_finite() || !self.start.is_finite() || !self.span.is_finite() || self.span <= 0.0 {
            0.0
        } else {
            (t - self.start) / self.span
        }
    }

    /// Converts a normalized position (`0.0..=1.0` inside the visible window) to world time.
    #[inline]
    #[must_use]
    pub fn time_of_norm(&self, norm: f64) -> f64 {
        if !norm.is_finite() || !self.start.is_finite() || !self.span.is_finite() {
            return if self.start.is_finite() {
                self.start
            } else {
                0.0
            };
        }
        self.start + norm * self.span
    }

    /// Maps world time `t` to a local offset along an axis of `extent_px` logical pixels.
    #[inline]
    #[must_use]
    pub fn time_to_local_px(&self, t: f64, extent_px: f64) -> f64 {
        if !extent_px.is_finite() {
            return 0.0;
        }
        self.norm_of(t) * extent_px
    }

    /// Maps a local offset along an axis of `extent_px` logical pixels back to world time.
    #[inline]
    #[must_use]
    pub fn local_px_to_time(&self, px: f64, extent_px: f64) -> f64 {
        if !extent_px.is_finite() || extent_px <= 0.0 || !px.is_finite() {
            if self.start.is_finite() {
                self.start
            } else {
                0.0
            }
        } else {
            self.time_of_norm(px / extent_px)
        }
    }

    /// Zooms the visible window by `factor` (`> 1.0` zooms in, `< 1.0` zooms out), keeping
    /// world time `anchor_t` fixed at normalized position `anchor_norm`.
    ///
    /// Returns `true` if `start` or `span` changed.
    pub fn zoom_at_norm(&mut self, anchor_norm: f64, factor: f64) -> bool {
        if !factor.is_finite() || factor <= 0.0 || !anchor_norm.is_finite() {
            return false;
        }
        self.clamp();
        let prev = *self;
        let anchor_t = self.time_of_norm(anchor_norm);
        let next_span = self.span / factor;
        if !next_span.is_finite() || next_span <= 0.0 {
            return false;
        }
        self.span = next_span.clamp(self.min_span, self.total);
        self.start = anchor_t - anchor_norm * self.span;
        self.clamp();
        (self.start - prev.start).abs() > 0.0 || (self.span - prev.span).abs() > 0.0
    }

    /// Zooms about local pixel coordinate `anchor_px` within an axis of `extent_px` pixels.
    pub fn zoom_at_px(&mut self, anchor_px: f64, extent_px: f64, factor: f64) -> bool {
        if !extent_px.is_finite() || extent_px <= 0.0 || !anchor_px.is_finite() {
            return false;
        }
        self.zoom_at_norm(anchor_px / extent_px, factor)
    }

    /// Pans the window by `delta_t` world units, clamped to `[0.0, total]`.
    ///
    /// Returns `true` if `start` changed.
    pub fn pan_by_units(&mut self, delta_t: f64) -> bool {
        if !delta_t.is_finite() || delta_t == 0.0 {
            return false;
        }
        self.clamp();
        let prev = self.start;
        self.start += delta_t;
        self.clamp();
        (self.start - prev).abs() > 0.0
    }

    /// Pans the window by `delta_px` local pixels (positive shifts view later in time).
    pub fn pan_by_px(&mut self, delta_px: f64, extent_px: f64) -> bool {
        if !extent_px.is_finite() || extent_px <= 0.0 || !delta_px.is_finite() {
            return false;
        }
        self.pan_by_units(delta_px * self.unit_per_px(extent_px))
    }

    /// Fits the visible window to `[lo, hi]`, clamping to `[0.0, total]` and `min_span`.
    pub fn fit_range(&mut self, lo: f64, hi: f64) {
        let (a, b) = if lo <= hi { (lo, hi) } else { (hi, lo) };
        if !a.is_finite() || !b.is_finite() {
            return;
        }
        self.start = a;
        self.span = (b - a).max(self.min_span);
        self.clamp();
    }

    /// Fits the entire `[0.0, total]` duration into view.
    pub fn fit_all(&mut self) {
        self.start = 0.0;
        self.span = self.total;
        self.clamp();
    }
}

/// Clamps `t` to `[0.0, total]` without panicking on `NaN`, infinite, or negative bounds.
#[inline]
#[must_use]
pub(crate) fn clamp_time(t: f64, total: f64) -> f64 {
    let max = if total.is_finite() {
        total.max(0.0)
    } else {
        0.0
    };
    if t.is_finite() {
        t.clamp(0.0, max)
    } else {
        0.0
    }
}

/// Complete timeline viewport state: `f64` time axis, orientation, musical tempo, and unit.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimelineViewport {
    /// Visible time axis (in seconds).
    pub time: TimeAxis,
    /// Primary flow orientation (horizontal or vertical waterfall).
    pub orientation: Orientation,
    /// Sample rate in Hz used by [`TimeUnit::Samples`] and sample-floor zoom bounds.
    pub sample_rate: f64,
    /// Tempo in beats per minute used by [`TimeUnit::BeatsBars`].
    pub bpm: f64,
    /// Beats per bar (time signature numerator) used by [`TimeUnit::BeatsBars`].
    pub beats_per_bar: u32,
    /// Active display/grid unit.
    pub unit: TimeUnit,
}

impl Default for TimelineViewport {
    fn default() -> Self {
        Self::new(60.0, 48_000.0)
    }
}

impl TimelineViewport {
    /// Creates a horizontal viewport covering `[0.0, total_sec]` at `sample_rate` Hz with a
    /// minimum zoom floor of 16 samples.
    #[must_use]
    pub fn new(total_sec: f64, sample_rate: f64) -> Self {
        let sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate
        } else {
            48_000.0
        };
        let min_span = 16.0 / sr;
        Self {
            time: TimeAxis::new(total_sec, min_span),
            orientation: Orientation::Horizontal,
            sample_rate: sr,
            bpm: 120.0,
            beats_per_bar: 4,
            unit: TimeUnit::Seconds,
        }
    }

    /// Sets the orientation and returns `self`.
    #[must_use]
    pub const fn with_orientation(mut self, orientation: Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    /// Sets the active ruler/grid unit and returns `self`.
    #[must_use]
    pub const fn with_unit(mut self, unit: TimeUnit) -> Self {
        self.unit = unit;
        self
    }

    /// Sets the tempo and bar length and returns `self`.
    #[must_use]
    pub fn with_tempo(mut self, bpm: f64, beats_per_bar: u32) -> Self {
        self.bpm = if bpm.is_finite() && bpm > 0.0 {
            bpm
        } else {
            120.0
        };
        self.beats_per_bar = beats_per_bar.max(1);
        self
    }

    /// Updates the minimum visible span to `min_samples` at the current `sample_rate`.
    pub fn set_min_samples(&mut self, min_samples: f64) {
        let sr = self.safe_sample_rate();
        let samples = if min_samples.is_finite() && min_samples >= 1.0 {
            min_samples
        } else {
            1.0
        };
        self.time.min_span = samples / sr;
        self.time.clamp();
    }

    /// Validated sample rate (`> 0.0`).
    #[inline]
    #[must_use]
    pub fn safe_sample_rate(&self) -> f64 {
        if self.sample_rate.is_finite() && self.sample_rate > 0.0 {
            self.sample_rate
        } else {
            48_000.0
        }
    }

    /// Validated BPM (`> 0.0`).
    #[inline]
    #[must_use]
    pub fn safe_bpm(&self) -> f64 {
        if self.bpm.is_finite() && self.bpm > 0.0 {
            self.bpm
        } else {
            120.0
        }
    }

    /// Validated beats per bar (`>= 1`).
    #[inline]
    #[must_use]
    pub const fn safe_beats_per_bar(&self) -> u32 {
        if self.beats_per_bar >= 1 {
            self.beats_per_bar
        } else {
            4
        }
    }

    /// Converts seconds to sample count using [`Self::safe_sample_rate`].
    #[inline]
    #[must_use]
    pub fn sec_to_samples(&self, sec: f64) -> f64 {
        sec * self.safe_sample_rate()
    }

    /// Converts sample count to seconds using [`Self::safe_sample_rate`].
    #[inline]
    #[must_use]
    pub fn samples_to_sec(&self, samples: f64) -> f64 {
        samples / self.safe_sample_rate()
    }

    /// Converts seconds to beats using [`Self::safe_bpm`].
    #[inline]
    #[must_use]
    pub fn sec_to_beats(&self, sec: f64) -> f64 {
        sec * (self.safe_bpm() / 60.0)
    }

    /// Converts beats to seconds using [`Self::safe_bpm`].
    #[inline]
    #[must_use]
    pub fn beats_to_sec(&self, beats: f64) -> f64 {
        beats * (60.0 / self.safe_bpm())
    }

    /// Maps normalized visible time (`0.0..=1.0`) to logical coordinate along `rect`'s time axis.
    #[inline]
    #[must_use]
    pub fn norm_to_px(&self, norm: f64, rect: Rect) -> f64 {
        let origin = self.orientation.time_origin(rect);
        let span = self.orientation.time_span(rect);
        match self.orientation {
            Orientation::Horizontal | Orientation::VerticalTopDown => origin + norm * span,
            Orientation::VerticalBottomUp => origin + (1.0 - norm) * span,
        }
    }

    /// Maps logical coordinate along `rect`'s time axis back to normalized visible time.
    #[inline]
    #[must_use]
    pub fn px_to_norm(&self, px: f64, rect: Rect) -> f64 {
        let origin = self.orientation.time_origin(rect);
        let span = self.orientation.time_span(rect);
        if !span.is_finite() || span <= 0.0 || !px.is_finite() || !origin.is_finite() {
            return 0.0;
        }
        let raw = (px - origin) / span;
        match self.orientation {
            Orientation::Horizontal | Orientation::VerticalTopDown => raw,
            Orientation::VerticalBottomUp => 1.0 - raw,
        }
    }

    /// Maps world time (seconds) to the logical pixel coordinate along `rect`'s time axis.
    #[inline]
    #[must_use]
    pub fn time_to_px(&self, t_sec: f64, rect: Rect) -> f64 {
        self.norm_to_px(self.time.norm_of(t_sec), rect)
    }

    /// Maps a logical pixel coordinate along `rect`'s time axis back to world time (seconds).
    #[inline]
    #[must_use]
    pub fn px_to_time(&self, px: f64, rect: Rect) -> f64 {
        self.time.time_of_norm(self.px_to_norm(px, rect))
    }

    /// Extracts the time-axis pixel coordinate from a 2D point.
    #[inline]
    #[must_use]
    pub fn point_time_px(&self, p: Point) -> f64 {
        if self.orientation.is_vertical() {
            f64::from(p.y)
        } else {
            f64::from(p.x)
        }
    }

    /// Maps a 2D logical point inside `rect` to world time (seconds).
    #[inline]
    #[must_use]
    pub fn point_to_time(&self, p: Point, rect: Rect) -> f64 {
        self.px_to_time(self.point_time_px(p), rect)
    }

    /// Maps `(t_sec, cross_norm)` inside `rect` to a 2D logical [`Point`].
    #[inline]
    #[must_use]
    pub fn time_to_point(&self, t_sec: f64, cross_norm: f64, rect: Rect) -> Point {
        let time_px = self.time_to_px(t_sec, rect);
        let cross_px =
            self.orientation.cross_origin(rect) + cross_norm * self.orientation.cross_span(rect);
        if self.orientation.is_vertical() {
            Point::new(cross_px as f32, time_px as f32)
        } else {
            Point::new(time_px as f32, cross_px as f32)
        }
    }

    /// Maps a 2D logical [`Point`] inside `rect` back to `(t_sec, cross_norm)`.
    #[inline]
    #[must_use]
    pub fn point_to_data(&self, p: Point, rect: Rect) -> (f64, f64) {
        let t_sec = self.point_to_time(p, rect);
        let cross_px = if self.orientation.is_vertical() {
            f64::from(p.x)
        } else {
            f64::from(p.y)
        };
        let cross_span = self.orientation.cross_span(rect);
        let cross_origin = self.orientation.cross_origin(rect);
        let cross_norm = if !cross_span.is_finite()
            || cross_span <= 0.0
            || !cross_px.is_finite()
            || !cross_origin.is_finite()
        {
            0.0
        } else {
            (cross_px - cross_origin) / cross_span
        };
        (t_sec, cross_norm)
    }

    /// Zooms the viewport by `factor` (`> 1.0` zooms in) while keeping the world time under
    /// logical coordinate `anchor_px` stationary across all orientations.
    pub fn zoom_at(&mut self, anchor_px: f64, rect: Rect, factor: f64) -> bool {
        let extent = self.orientation.time_span(rect);
        if !extent.is_finite() || extent <= 0.0 || !anchor_px.is_finite() {
            return false;
        }
        let anchor_norm = self.px_to_norm(anchor_px, rect);
        self.time.zoom_at_norm(anchor_norm, factor)
    }

    /// Zooms the viewport around a 2D logical [`Point`] inside `rect`.
    pub fn zoom_at_point(&mut self, anchor: Point, rect: Rect, factor: f64) -> bool {
        self.zoom_at(self.point_time_px(anchor), rect, factor)
    }

    /// Pans the viewport along its time axis according to a screen-space pointer delta `(dx, dy)`.
    ///
    /// Dragging content right in [`Orientation::Horizontal`], down in
    /// [`Orientation::VerticalTopDown`], or up in [`Orientation::VerticalBottomUp`] reveals earlier
    /// times.
    pub fn pan_by_drag_delta(&mut self, dx: f64, dy: f64, rect: Rect) -> bool {
        let extent = self.orientation.time_span(rect);
        if !extent.is_finite() || extent <= 0.0 || !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        let delta_norm = match self.orientation {
            Orientation::Horizontal => -dx / extent,
            Orientation::VerticalTopDown => -dy / extent,
            Orientation::VerticalBottomUp => dy / extent,
        };
        self.time.pan_by_units(delta_norm * self.time.span)
    }
}
