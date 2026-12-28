#![forbid(unsafe_code)]
//! Typed Geometry Lanes for zero-rebuild 60–144 FPS dynamic overlays (meters, playheads, needles,
//! oscilloscopes, drag ghosts, and custom vector draws).
//!
//! A geometry lane occupies a fixed [`crate::PaintCmd::Draws`] slot inside [`crate::ResolvedScene`]
//! at its retained laid-out [`Rect`]. Updating a lane's value patches only that command slot in
//! place—with zero `View::build` calls, zero layout passes, and zero element-tree rebuilds—while
//! preserving clip/layer/overlay nesting and producing bit-exact identical output to a fresh rebuild.

use std::fmt;
use std::sync::Arc;

use morf_core::Rect;
use morf_geometry::Point;
use morf_geometry::vector::{Cap, Draw, Join, Paint, Path, StrokeStyle};
use morf_theme::Color;

use crate::dsl::{CanvasKey, FastMap, Id, f32_bits};
use crate::renderer::{KeyedSpan, PaintCmd, ResolvedScene, to_core};

/// Stable opaque identifier for a typed geometry lane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LaneId(u64);

impl LaneId {
    /// Creates a lane id from a raw `u64`.
    #[inline]
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// Deterministically hashes a name into a [`LaneId`].
    #[inline]
    #[must_use]
    pub fn of(name: &str) -> Self {
        Self(CanvasKey::new(0x4c41_4e45_u64).str(name).finish())
    }

    /// Returns the underlying `u64` value.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl From<&str> for LaneId {
    #[inline]
    fn from(s: &str) -> Self {
        Self::of(s)
    }
}

impl From<Id> for LaneId {
    #[inline]
    fn from(id: Id) -> Self {
        Self(CanvasKey::new(0x4c41_4e49_u64).of(&id).finish())
    }
}

impl From<u64> for LaneId {
    #[inline]
    fn from(raw: u64) -> Self {
        Self(raw)
    }
}

/// Custom draw producer closure for [`LaneValue::Custom`].
pub type LaneDrawFn = Arc<dyn Fn(Rect) -> Vec<Draw> + Send + Sync>;

/// Typed dynamic geometry payload for a geometry lane.
#[derive(Clone)]
pub enum LaneValue {
    /// Level meter with optional peak hold bar (vertical bottom-up or horizontal left-to-right).
    Meter {
        /// Normalized current level in `0.0..=1.0`.
        level: f32,
        /// Normalized peak-hold level in `0.0..=1.0`.
        peak: f32,
        /// `true` for vertical bottom-up meter, `false` for horizontal left-to-right.
        vertical: bool,
        /// Active level fill color.
        fill: Color,
        /// Peak-hold tick color.
        peak_color: Color,
        /// Background track color.
        track: Color,
        /// Corner radius in logical px.
        radius: f32,
    },
    /// Playhead / transport cursor line at normalized position `0.0..=1.0`.
    Playhead {
        /// Normalized position along the active axis (`0.0..=1.0`).
        norm: f32,
        /// Line thickness in logical px.
        width: f32,
        /// Cursor line color.
        color: Color,
        /// `true` for a vertical playhead line moving across X; `false` for horizontal moving across Y.
        vertical: bool,
    },
    /// Rotary gauge / knob needle.
    Needle {
        /// Normalized value in `0.0..=1.0`.
        norm: f32,
        /// Start angle in radians.
        start_angle: f32,
        /// Total angular sweep in radians.
        sweep_angle: f32,
        /// Stroke width in logical px.
        thickness: f32,
        /// Needle color.
        color: Color,
        /// Inner radius ratio (`0.0..=1.0` of half min dimension).
        inner_ratio: f32,
        /// Outer radius ratio (`0.0..=1.0` of half min dimension).
        outer_ratio: f32,
    },
    /// Real-time oscilloscope / waveform polyline in normalized `-1.0..=1.0` amplitude.
    Scope {
        /// Sample values in `-1.0..=1.0`.
        samples: Arc<[f32]>,
        /// Stroke width in logical px.
        thickness: f32,
        /// Trace color.
        color: Color,
        /// Optional center baseline color.
        baseline: Option<Color>,
    },
    /// Floating drag ghost rectangle positioned relative to the lane's top-left origin.
    Ghost {
        /// Top-left offset in logical px relative to the lane rect.
        offset: [f32; 2],
        /// Ghost box dimensions `(w, h)` in logical px.
        size: [f32; 2],
        /// Fill color.
        fill: Color,
        /// Optional border `(color, width_px)`.
        stroke: Option<(Color, f32)>,
        /// Corner radius in logical px.
        radius: f32,
        /// When `false`, emits empty draws.
        visible: bool,
    },
    /// Prebuilt local-coordinate vector draws (origin at `(0, 0)` of the lane rect).
    Draws(Arc<[Draw]>),
    /// Custom generator invoked with the lane's local rect `Rect { x: 0, y: 0, w, h }`.
    Custom(LaneDrawFn),
}

impl fmt::Debug for LaneValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Meter {
                level,
                peak,
                vertical,
                ..
            } => f
                .debug_struct("Meter")
                .field("level", level)
                .field("peak", peak)
                .field("vertical", vertical)
                .finish(),
            Self::Playhead {
                norm,
                width,
                vertical,
                ..
            } => f
                .debug_struct("Playhead")
                .field("norm", norm)
                .field("width", width)
                .field("vertical", vertical)
                .finish(),
            Self::Needle {
                norm,
                start_angle,
                sweep_angle,
                ..
            } => f
                .debug_struct("Needle")
                .field("norm", norm)
                .field("start_angle", start_angle)
                .field("sweep_angle", sweep_angle)
                .finish(),
            Self::Scope {
                samples, thickness, ..
            } => f
                .debug_struct("Scope")
                .field("samples_len", &samples.len())
                .field("thickness", thickness)
                .finish(),
            Self::Ghost {
                offset,
                size,
                visible,
                ..
            } => f
                .debug_struct("Ghost")
                .field("offset", offset)
                .field("size", size)
                .field("visible", visible)
                .finish(),
            Self::Draws(d) => f.debug_tuple("Draws").field(&d.len()).finish(),
            Self::Custom(_) => f.write_str("Custom(..)"),
        }
    }
}

impl LaneValue {
    /// Constructs a vertical or horizontal meter value.
    #[inline]
    #[must_use]
    pub const fn meter(
        level: f32,
        peak: f32,
        vertical: bool,
        fill: Color,
        peak_color: Color,
        track: Color,
        radius: f32,
    ) -> Self {
        Self::Meter {
            level,
            peak,
            vertical,
            fill,
            peak_color,
            track,
            radius,
        }
    }

    /// Constructs a vertical or horizontal playhead line value.
    #[inline]
    #[must_use]
    pub const fn playhead(norm: f32, width: f32, color: Color, vertical: bool) -> Self {
        Self::Playhead {
            norm,
            width,
            color,
            vertical,
        }
    }

    /// Constructs a rotary needle value.
    #[inline]
    #[must_use]
    pub const fn needle(
        norm: f32,
        start_angle: f32,
        sweep_angle: f32,
        thickness: f32,
        color: Color,
        inner_ratio: f32,
        outer_ratio: f32,
    ) -> Self {
        Self::Needle {
            norm,
            start_angle,
            sweep_angle,
            thickness,
            color,
            inner_ratio,
            outer_ratio,
        }
    }

    /// Constructs an oscilloscope trace value.
    #[inline]
    #[must_use]
    pub fn scope(
        samples: impl Into<Arc<[f32]>>,
        thickness: f32,
        color: Color,
        baseline: Option<Color>,
    ) -> Self {
        Self::Scope {
            samples: samples.into(),
            thickness,
            color,
            baseline,
        }
    }

    /// Constructs a drag ghost overlay value.
    #[inline]
    #[must_use]
    pub const fn ghost(
        offset: [f32; 2],
        size: [f32; 2],
        fill: Color,
        stroke: Option<(Color, f32)>,
        radius: f32,
        visible: bool,
    ) -> Self {
        Self::Ghost {
            offset,
            size,
            fill,
            stroke,
            radius,
            visible,
        }
    }

    /// Wraps prebuilt local-space vector draws.
    #[inline]
    #[must_use]
    pub fn draws(draws: impl Into<Arc<[Draw]>>) -> Self {
        Self::Draws(draws.into())
    }

    /// Wraps a custom rect-relative draw producer.
    #[inline]
    #[must_use]
    pub fn custom(f: impl Fn(Rect) -> Vec<Draw> + Send + Sync + 'static) -> Self {
        Self::Custom(Arc::new(f))
    }

    /// Returns true if two values are bit-identical (always `false` for opaque `Draws`/`Custom`).
    pub fn same_value(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Meter {
                    level: l1,
                    peak: p1,
                    vertical: v1,
                    fill: f1,
                    peak_color: pc1,
                    track: t1,
                    radius: r1,
                },
                Self::Meter {
                    level: l2,
                    peak: p2,
                    vertical: v2,
                    fill: f2,
                    peak_color: pc2,
                    track: t2,
                    radius: r2,
                },
            ) => {
                f32_bits(*l1) == f32_bits(*l2)
                    && f32_bits(*p1) == f32_bits(*p2)
                    && v1 == v2
                    && f1 == f2
                    && pc1 == pc2
                    && t1 == t2
                    && f32_bits(*r1) == f32_bits(*r2)
            }
            (
                Self::Playhead {
                    norm: n1,
                    width: w1,
                    color: c1,
                    vertical: v1,
                },
                Self::Playhead {
                    norm: n2,
                    width: w2,
                    color: c2,
                    vertical: v2,
                },
            ) => {
                f32_bits(*n1) == f32_bits(*n2)
                    && f32_bits(*w1) == f32_bits(*w2)
                    && c1 == c2
                    && v1 == v2
            }
            (
                Self::Needle {
                    norm: n1,
                    start_angle: s1,
                    sweep_angle: sw1,
                    thickness: t1,
                    color: c1,
                    inner_ratio: i1,
                    outer_ratio: o1,
                },
                Self::Needle {
                    norm: n2,
                    start_angle: s2,
                    sweep_angle: sw2,
                    thickness: t2,
                    color: c2,
                    inner_ratio: i2,
                    outer_ratio: o2,
                },
            ) => {
                f32_bits(*n1) == f32_bits(*n2)
                    && f32_bits(*s1) == f32_bits(*s2)
                    && f32_bits(*sw1) == f32_bits(*sw2)
                    && f32_bits(*t1) == f32_bits(*t2)
                    && c1 == c2
                    && f32_bits(*i1) == f32_bits(*i2)
                    && f32_bits(*o1) == f32_bits(*o2)
            }
            (
                Self::Scope {
                    samples: s1,
                    thickness: t1,
                    color: c1,
                    baseline: b1,
                },
                Self::Scope {
                    samples: s2,
                    thickness: t2,
                    color: c2,
                    baseline: b2,
                },
            ) => {
                f32_bits(*t1) == f32_bits(*t2)
                    && c1 == c2
                    && b1 == b2
                    && s1.len() == s2.len()
                    && s1
                        .iter()
                        .zip(s2.iter())
                        .all(|(a, b)| f32_bits(*a) == f32_bits(*b))
            }
            (
                Self::Ghost {
                    offset: o1,
                    size: sz1,
                    fill: f1,
                    stroke: st1,
                    radius: r1,
                    visible: v1,
                },
                Self::Ghost {
                    offset: o2,
                    size: sz2,
                    fill: f2,
                    stroke: st2,
                    radius: r2,
                    visible: v2,
                },
            ) => {
                f32_bits(o1[0]) == f32_bits(o2[0])
                    && f32_bits(o1[1]) == f32_bits(o2[1])
                    && f32_bits(sz1[0]) == f32_bits(sz2[0])
                    && f32_bits(sz1[1]) == f32_bits(sz2[1])
                    && f1 == f2
                    && v1 == v2
                    && f32_bits(*r1) == f32_bits(*r2)
                    && match (st1, st2) {
                        (None, None) => true,
                        (Some((c1, w1)), Some((c2, w2))) => {
                            c1 == c2 && f32_bits(*w1) == f32_bits(*w2)
                        }
                        _ => false,
                    }
            }
            (Self::Draws(a), Self::Draws(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Generates local-coordinate draws (`0..w, 0..h`) for a lane laid out with dimensions `(w, h)`.
    /// Both initial full emit and zero-rebuild lane patching call this exact function, ensuring
    /// bit-exact pixel parity.
    #[must_use]
    pub fn to_draws(&self, local_rect: Rect) -> Arc<[Draw]> {
        if !local_rect.w.is_finite() || !local_rect.h.is_finite() {
            return Arc::from(Vec::new());
        }
        let (w, h) = (local_rect.w, local_rect.h);
        if w <= 0.0 || h <= 0.0 {
            return Arc::from(Vec::new());
        }
        match self {
            Self::Meter {
                level,
                peak,
                vertical,
                fill,
                peak_color,
                track,
                radius,
            } => {
                let mut ops = Vec::with_capacity(3);
                let r = if radius.is_finite() {
                    radius.max(0.0)
                } else {
                    0.0
                };
                let track_lin = track.to_linear_rgba().to_array();
                if track_lin[3] > 0.0 {
                    let mut p = Path::new();
                    let gr = morf_geometry::Rect::new(0.0, 0.0, w, h);
                    if r > 0.0 {
                        p.rounded_rect(gr, r);
                    } else {
                        p.rect(gr);
                    }
                    ops.push(Draw::fill(p, Paint::Solid(track_lin)));
                }
                let lvl = if level.is_finite() {
                    level.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if lvl > 0.0 {
                    let bar = if *vertical {
                        let bh = h * lvl;
                        morf_geometry::Rect::new(0.0, h - bh, w, bh)
                    } else {
                        morf_geometry::Rect::new(0.0, 0.0, w * lvl, h)
                    };
                    let mut p = Path::new();
                    if r > 0.0 {
                        p.rounded_rect(bar, r.min(bar.w * 0.5).min(bar.h * 0.5));
                    } else {
                        p.rect(bar);
                    }
                    ops.push(Draw::fill(
                        p,
                        Paint::Solid(fill.to_linear_rgba().to_array()),
                    ));
                }
                let pk = if peak.is_finite() {
                    peak.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                if pk > 0.0 {
                    let tick = 2.0f32;
                    let pr = if *vertical {
                        let py = (h * (1.0 - pk)).clamp(0.0, (h - tick).max(0.0));
                        morf_geometry::Rect::new(0.0, py, w, tick.min(h))
                    } else {
                        let px = (w * pk - tick).clamp(0.0, (w - tick).max(0.0));
                        morf_geometry::Rect::new(px, 0.0, tick.min(w), h)
                    };
                    let mut p = Path::new();
                    p.rect(pr);
                    ops.push(Draw::fill(
                        p,
                        Paint::Solid(peak_color.to_linear_rgba().to_array()),
                    ));
                }
                Arc::from(ops)
            }
            Self::Playhead {
                norm,
                width,
                color,
                vertical,
            } => {
                let n = if norm.is_finite() {
                    norm.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let lw = if width.is_finite() {
                    width.max(0.5)
                } else {
                    1.0
                };
                let gr = if *vertical {
                    let x = (n * w - lw * 0.5).clamp(0.0, (w - lw).max(0.0));
                    morf_geometry::Rect::new(x, 0.0, lw.min(w), h)
                } else {
                    let y = (n * h - lw * 0.5).clamp(0.0, (h - lw).max(0.0));
                    morf_geometry::Rect::new(0.0, y, w, lw.min(h))
                };
                let mut p = Path::new();
                p.rect(gr);
                Arc::from(vec![Draw::fill(
                    p,
                    Paint::Solid(color.to_linear_rgba().to_array()),
                )])
            }
            Self::Needle {
                norm,
                start_angle,
                sweep_angle,
                thickness,
                color,
                inner_ratio,
                outer_ratio,
            } => {
                if !start_angle.is_finite()
                    || !sweep_angle.is_finite()
                    || !inner_ratio.is_finite()
                    || !outer_ratio.is_finite()
                {
                    return Arc::from(Vec::new());
                }
                let n = if norm.is_finite() {
                    norm.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let angle = start_angle + sweep_angle * n;
                let (cx, cy) = (w * 0.5, h * 0.5);
                let rad = cx.min(cy);
                let r0 = rad * inner_ratio.clamp(0.0, 1.0);
                let r1 = rad * outer_ratio.clamp(0.0, 1.0);
                let (s, c) = angle.sin_cos();
                let mut p = Path::new();
                p.move_to(Point::new(cx + c * r0, cy + s * r0));
                p.line_to(Point::new(cx + c * r1, cy + s * r1));
                let w_px = if thickness.is_finite() {
                    thickness.max(0.5)
                } else {
                    1.5
                };
                Arc::from(vec![Draw::stroke(
                    p,
                    Paint::Solid(color.to_linear_rgba().to_array()),
                    StrokeStyle {
                        width: w_px,
                        cap: Cap::Round,
                        join: Join::Round,
                        ..StrokeStyle::default()
                    },
                )])
            }
            Self::Scope {
                samples,
                thickness,
                color,
                baseline,
            } => {
                let mut ops = Vec::with_capacity(2);
                let mid_y = h * 0.5;
                if let Some(bc) = baseline {
                    let mut bp = Path::new();
                    bp.move_to(Point::new(0.0, mid_y));
                    bp.line_to(Point::new(w, mid_y));
                    ops.push(Draw::stroke(
                        bp,
                        Paint::Solid(bc.to_linear_rgba().to_array()),
                        StrokeStyle {
                            width: 1.0,
                            cap: Cap::Butt,
                            join: Join::Miter,
                            ..StrokeStyle::default()
                        },
                    ));
                }
                if samples.len() >= 2 {
                    let denom = (samples.len() - 1) as f32;
                    let amp = (h * 0.5 - 1.0).max(0.0);
                    let mut p = Path::new();
                    for (i, &sample) in samples.iter().enumerate() {
                        let s = if sample.is_finite() {
                            sample.clamp(-1.0, 1.0)
                        } else {
                            0.0
                        };
                        let pt = Point::new((i as f32 / denom) * w, mid_y - s * amp);
                        if i == 0 {
                            p.move_to(pt);
                        } else {
                            p.line_to(pt);
                        }
                    }
                    let w_px = if thickness.is_finite() {
                        thickness.max(0.5)
                    } else {
                        1.5
                    };
                    ops.push(Draw::stroke(
                        p,
                        Paint::Solid(color.to_linear_rgba().to_array()),
                        StrokeStyle {
                            width: w_px,
                            cap: Cap::Round,
                            join: Join::Round,
                            ..StrokeStyle::default()
                        },
                    ));
                }
                Arc::from(ops)
            }
            Self::Ghost {
                offset,
                size,
                fill,
                stroke,
                radius,
                visible,
            } => {
                if !*visible
                    || !offset.iter().chain(size.iter()).all(|v| v.is_finite())
                    || size[0] <= 0.0
                    || size[1] <= 0.0
                {
                    return Arc::from(Vec::new());
                }
                let gr = morf_geometry::Rect::new(offset[0], offset[1], size[0], size[1]);
                let r = if radius.is_finite() {
                    radius.max(0.0)
                } else {
                    0.0
                };
                let mut p = Path::new();
                if r > 0.0 {
                    p.rounded_rect(gr, r);
                } else {
                    p.rect(gr);
                }
                let mut ops = Vec::with_capacity(2);
                let fill_lin = fill.to_linear_rgba().to_array();
                if fill_lin[3] > 0.0 {
                    ops.push(Draw::fill(p.clone(), Paint::Solid(fill_lin)));
                }
                if let Some((sc, sw)) = stroke
                    && sw.is_finite()
                    && *sw > 0.0
                {
                    ops.push(Draw::stroke(
                        p,
                        Paint::Solid(sc.to_linear_rgba().to_array()),
                        StrokeStyle {
                            width: *sw,
                            cap: Cap::Round,
                            join: Join::Round,
                            ..StrokeStyle::default()
                        },
                    ));
                }
                Arc::from(ops)
            }
            Self::Draws(draws) => Arc::clone(draws),
            Self::Custom(f) => Arc::from(f(Rect {
                x: 0.0,
                y: 0.0,
                w,
                h,
            })),
        }
    }
}

/// Active emitted command binding for one geometry lane in the current [`ResolvedScene`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct LaneBinding {
    pub lane_id: LaneId,
    pub cmd_idx: u32,
    pub rect: Rect,
    pub is_overlay: bool,
}

struct LaneEntry {
    value: LaneValue,
    rev: u64,
    dirty: bool,
    cached_size: Option<[u32; 2]>,
    cached_rev: u64,
    cached_draws: Arc<[Draw]>,
    cached_bounds: [f32; 4],
    cached_drawing: u64,
}

/// Owns all registered typed geometry lanes and their live command-slot bindings in [`ResolvedScene`].
#[derive(Default)]
pub(crate) struct LaneStore {
    entries: FastMap<LaneId, LaneEntry>,
    bindings: Vec<LaneBinding>,
    dirty_count: usize,
    patches_applied: u64,
    /// Store-wide monotonic revision generator so removing & recreating a lane never collides with revision 1.
    next_rev: u64,
}

impl LaneStore {
    #[inline]
    fn alloc_rev(&mut self) -> u64 {
        self.next_rev = self.next_rev.wrapping_add(1);
        if self.next_rev == 0 {
            self.next_rev = 1;
        }
        self.next_rev
    }

    /// Sets or updates `id`'s value. Marks only this lane dirty (never marks layout or tree dirty).
    pub(crate) fn set(&mut self, id: LaneId, value: LaneValue) {
        if let Some(e) = self.entries.get(&id)
            && e.value.same_value(&value)
        {
            return;
        }
        let rev = self.alloc_rev();
        if let Some(e) = self.entries.get_mut(&id) {
            e.value = value;
            e.rev = rev;
            if !e.dirty {
                e.dirty = true;
                self.dirty_count += 1;
            }
        } else {
            self.entries.insert(
                id,
                LaneEntry {
                    value,
                    rev,
                    dirty: true,
                    cached_size: None,
                    cached_rev: 0,
                    cached_draws: Arc::from(Vec::new()),
                    cached_bounds: [
                        f32::INFINITY,
                        f32::INFINITY,
                        f32::NEG_INFINITY,
                        f32::NEG_INFINITY,
                    ],
                    cached_drawing: KeyedSpan::fresh_drawing(),
                },
            );
            self.dirty_count += 1;
        }
    }

    /// Registers `initial` only if `id` is not yet stored in this `LaneStore`.
    pub(crate) fn ensure_initial(&mut self, id: LaneId, initial: LaneValue) {
        if self.entries.contains_key(&id) {
            return;
        }
        let rev = self.alloc_rev();
        self.entries.insert(
            id,
            LaneEntry {
                value: initial,
                rev,
                dirty: false,
                cached_size: None,
                cached_rev: 0,
                cached_draws: Arc::from(Vec::new()),
                cached_bounds: [
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                ],
                cached_drawing: KeyedSpan::fresh_drawing(),
            },
        );
    }

    /// Removes a lane from storage.
    pub(crate) fn remove(&mut self, id: LaneId) {
        if let Some(e) = self.entries.remove(&id)
            && e.dirty
        {
            self.dirty_count = self.dirty_count.saturating_sub(1);
        }
        self.bindings.retain(|b| b.lane_id != id);
    }

    /// Current revision of `id` (`0` if unset).
    #[inline]
    pub(crate) fn rev(&self, id: LaneId) -> u64 {
        self.entries.get(&id).map_or(0, |e| e.rev)
    }

    /// Whether any active bound lane has a pending unpatched value update.
    #[inline]
    pub(crate) fn has_dirty(&self) -> bool {
        self.dirty_count > 0
            && self
                .bindings
                .iter()
                .any(|b| self.entries.get(&b.lane_id).is_some_and(|e| e.dirty))
    }

    /// Total zero-rebuild lane patches applied over the lifetime of this store.
    #[inline]
    pub(crate) const fn patches_applied(&self) -> u64 {
        self.patches_applied
    }

    /// Retained laid-out rect for `id`, if emitted in the current scene.
    #[inline]
    pub(crate) fn rect(&self, id: LaneId) -> Option<Rect> {
        self.bindings
            .iter()
            .rev()
            .find(|b| b.lane_id == id)
            .map(|b| b.rect)
    }

    /// Begins recording active lane bindings for a new emit pass.
    #[inline]
    pub(crate) fn begin_emit(&mut self) {
        self.bindings.clear();
    }

    /// Records a bound lane from a fresh or spliced emit pass.
    #[inline]
    pub(crate) fn record_binding(&mut self, binding: LaneBinding) {
        self.bindings.push(binding);
    }

    /// Shifts overlay lane command indices once overlay commands are appended after `base_len`.
    pub(crate) fn shift_overlays(&mut self, base_len: usize) {
        let delta = base_len as u32;
        for b in &mut self.bindings {
            if b.is_overlay {
                b.cmd_idx = b.cmd_idx.saturating_add(delta);
                b.is_overlay = false;
            }
        }
    }

    /// Shifts all lane command indices by `by` (e.g. when `clip_scene_to` prepends `PushClip`).
    pub(crate) fn shift_all(&mut self, by: usize) {
        let delta = by as u32;
        for b in &mut self.bindings {
            b.cmd_idx = b.cmd_idx.saturating_add(delta);
        }
    }

    /// Clears dirty flags after a full/incremental emit pass has already rendered all current lane values.
    pub(crate) fn clear_dirty_after_emit(&mut self) {
        if self.dirty_count == 0 {
            return;
        }
        for e in self.entries.values_mut() {
            e.dirty = false;
        }
        self.dirty_count = 0;
    }

    /// Produces `(draws, local_ink_bounds, drawing_id)` for `id` at `rect`'s dimensions, caching by `(rev, w, h)`.
    pub(crate) fn resolve_draws(&mut self, id: LaneId, rect: Rect) -> (Arc<[Draw]>, [f32; 4], u64) {
        let sz = [f32_bits(rect.w), f32_bits(rect.h)];
        let Some(e) = self.entries.get_mut(&id) else {
            return (
                Arc::from(Vec::new()),
                [
                    f32::INFINITY,
                    f32::INFINITY,
                    f32::NEG_INFINITY,
                    f32::NEG_INFINITY,
                ],
                KeyedSpan::fresh_drawing(),
            );
        };
        if e.cached_size != Some(sz) || e.cached_rev != e.rev {
            let draws = e.value.to_draws(Rect {
                x: 0.0,
                y: 0.0,
                w: rect.w,
                h: rect.h,
            });
            let bounds = local_draws_bounds(&draws);
            e.cached_draws = draws;
            e.cached_bounds = bounds;
            e.cached_size = Some(sz);
            e.cached_rev = e.rev;
            e.cached_drawing = KeyedSpan::fresh_drawing();
        }
        (
            Arc::clone(&e.cached_draws),
            e.cached_bounds,
            e.cached_drawing,
        )
    }

    /// Patches ONLY dirty bound geometry lanes directly into `scene.commands` in O(dirty_lanes)
    /// without running `View::build` or layout. Returns the number of patched lane bindings.
    pub(crate) fn flush_into_scene(&mut self, scene: &mut ResolvedScene) -> usize {
        if self.dirty_count == 0 || self.bindings.is_empty() {
            return 0;
        }
        let mut patched = 0usize;
        let bindings_len = self.bindings.len();
        for i in 0..bindings_len {
            let b = self.bindings[i];
            let is_dirty = self.entries.get(&b.lane_id).is_some_and(|e| e.dirty);
            if !is_dirty {
                continue;
            }
            let cmd_idx = b.cmd_idx as usize;
            if cmd_idx >= scene.commands.len() {
                continue;
            }
            let (draws, local_bounds, drawing) = self.resolve_draws(b.lane_id, b.rect);
            scene.commands[cmd_idx] = PaintCmd::Draws {
                draws,
                offset: [b.rect.x, b.rect.y],
            };
            // Invalidate any covering KeyedSpan so DiffScratch and GpuSceneEncoder re-evaluate the lane.
            for k in &mut scene.keyed {
                if k.start <= cmd_idx && cmd_idx < k.start.saturating_add(k.len) {
                    k.drawing = if k.len == 1 && k.start == cmd_idx {
                        drawing
                    } else {
                        KeyedSpan::fresh_drawing()
                    };
                }
            }
            // Invalidate any covering GroupSpan hash and expand bounds if the lane grew beyond its prior ink.
            let shifted_ink = shifted_bounds_rect(local_bounds, b.rect.x, b.rect.y);
            for g in &mut scene.groups {
                if g.start <= cmd_idx && cmd_idx < g.start.saturating_add(g.len) {
                    g.hash = 0;
                    if let Some(ink_r) = shifted_ink {
                        g.bounds = g.bounds.union(&ink_r);
                    }
                }
            }
            patched += 1;
        }
        for e in self.entries.values_mut() {
            e.dirty = false;
        }
        self.dirty_count = 0;
        self.patches_applied = self.patches_applied.saturating_add(patched as u64);
        patched
    }
}

fn local_draws_bounds(draws: &[Draw]) -> [f32; 4] {
    let mut b = [
        f32::INFINITY,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::NEG_INFINITY,
    ];
    for d in draws {
        if let Some(db) = d.fast_bounds() {
            let r = to_core(db);
            b[0] = b[0].min(r.x);
            b[1] = b[1].min(r.y);
            b[2] = b[2].max(r.x + r.w);
            b[3] = b[3].max(r.y + r.h);
        }
    }
    b
}

#[inline]
fn shifted_bounds_rect(b: [f32; 4], dx: f32, dy: f32) -> Option<Rect> {
    if b[0].is_finite() && b[1].is_finite() && b[2] >= b[0] && b[3] >= b[1] {
        Some(Rect {
            x: b[0] + dx,
            y: b[1] + dy,
            w: (b[2] - b[0]).max(0.0),
            h: (b[3] - b[1]).max(0.0),
        })
    } else {
        None
    }
}
