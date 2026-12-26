//! What every oscilloscope and waveform needs before it draws: one reducer from samples to
//! columns, world-locked scrolling reductions, a single-canvas dual-trace scope renderer, and one
//! set of triggers that hold a picture still.

use std::sync::Arc;

use morf::geometry::{Point, Rect};
use morf::prelude::{Color, El, IntoEl, Len};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{solid, stroke};
use morf_kit::{Tokens, Tone};

/// One column of a waveform: the amplitudes it covers, as `[min, max, -rms, rms]`.
pub type Span = [f32; 4];

/// A column without any data. Pictures leave it open: it is not silence.
pub const GAP: Span = [f32::NAN; 4];

/// World-locked waveform reduction anchored to monotonic sample or bin indices.
///
/// Every completed bucket `k` covers the fixed world interval `[k * stride .. (k + 1) * stride)`.
/// As `end_sample` advances, historical buckets remain bit-identical while `sub_column_offset`
/// advances smoothly in `[0.0, 1.0)` so renderers can scroll without bucket-edge shimmering.
#[derive(Debug, Clone)]
pub struct AlignedReduction {
    /// Columns in chronological order. Leading buckets before available history are [`GAP`].
    /// Length is `columns` when `end_sample % stride == 0`, or `columns + 1` when the newest
    /// rightmost bucket is partially filled (`sub_column_offset > 0.0`).
    pub spans: Arc<[Span]>,
    /// Fractional progress into the newest bucket, in `[0.0, 1.0)`:
    /// `(end_sample % stride) as f32 / stride as f32`.
    pub sub_column_offset: f32,
    /// Fixed number of world samples (or bins) covered by each completed column (`>= 1`).
    pub stride: usize,
    /// World bucket index `k` of the first visible world bucket (`>= 0`).
    /// When `leading_blank == 0`, `spans[i]` covers world bucket `first_world_bucket + i as u64`.
    pub first_world_bucket: u64,
    /// Number of leading pre-zero [`GAP`] columns prepended when `end_sample < columns * stride`.
    pub leading_blank: usize,
}

impl AlignedReduction {
    /// Returns the world bucket index `k` of `spans[col]`, or `None` for leading pre-zero blanks
    /// or out-of-range indices.
    #[must_use]
    pub fn bucket_index(&self, col: usize) -> Option<u64> {
        if col < self.leading_blank || col >= self.spans.len() {
            return None;
        }
        Some(self.first_world_bucket + (col - self.leading_blank) as u64)
    }

    /// Returns the [`Span`] for world bucket `world_bucket` if it is present in this reduction.
    #[must_use]
    pub fn bucket_span(&self, world_bucket: u64) -> Option<Span> {
        let offset = world_bucket.checked_sub(self.first_world_bucket)?;
        let col = self
            .leading_blank
            .checked_add(usize::try_from(offset).ok()?)?;
        self.spans.get(col).copied()
    }
}

/// Chooses a stable integer stride (`>= 1`) for reducing `window_samples` into `columns`.
#[must_use]
pub const fn stable_stride(window_samples: usize, columns: usize) -> usize {
    let cols = if columns == 0 { 1 } else { columns };
    let stride = window_samples.div_ceil(cols);
    if stride == 0 { 1 } else { stride }
}

/// The loudest amplitude in `spans`.
#[must_use]
pub fn peak(spans: &[Span]) -> f32 {
    spans
        .iter()
        .fold(0.0, |loud, [lo, hi, ..]| loud.max(lo.abs()).max(hi.abs()))
}

/// Reduces `samples` to `columns` columns that lose no peak. A sample that is not finite counts
/// as missing, and a column of only those is a [`GAP`]. Fewer samples than columns repeat.
#[must_use]
pub fn reduce(samples: &[f32], columns: usize) -> Arc<[Span]> {
    if samples.is_empty() {
        return Arc::from([]);
    }
    let edge = |column: usize| (column as u128 * samples.len() as u128 / columns as u128) as usize;
    (0..columns)
        .map(|column| {
            let from = edge(column);
            of(samples[from..edge(column + 1).max(from + 1)]
                .iter()
                .copied())
        })
        .collect()
}

/// World-locked reduction of a chronological slice `samples` ending at monotonic `end_sample`.
///
/// Bucket edges are quantized to fixed world indices `k * stride`, guaranteeing that every
/// completed historical bucket `k` covers the exact same world samples `[k * stride .. (k + 1) * stride)`
/// on every frame as `end_sample` advances.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "rem < stride <= window size fits accurately in f32 sub-column fraction"
)]
pub fn reduce_aligned(
    samples: &[f32],
    end_sample: u64,
    stride: usize,
    columns: usize,
) -> AlignedReduction {
    let stride = stride.max(1);
    if columns == 0 {
        return AlignedReduction {
            spans: Arc::from([]),
            sub_column_offset: 0.0,
            stride,
            first_world_bucket: 0,
            leading_blank: 0,
        };
    }
    let s = stride as u64;
    let rem = end_sample % s;
    let sub_column_offset = (rem as f32) / (s as f32);
    let base_bucket = end_sample / s;
    let count = columns + usize::from(rem > 0);
    let leading_blank = columns.saturating_sub(usize::try_from(base_bucket).unwrap_or(usize::MAX));
    let first_world_bucket = base_bucket.saturating_sub(columns as u64);
    let start_sample = end_sample.saturating_sub(samples.len() as u64);

    let spans: Arc<[Span]> = (0..count)
        .map(|i| {
            if i < leading_blank {
                return GAP;
            }
            let k = first_world_bucket + (i - leading_blank) as u64;
            let w_lo = k.saturating_mul(s);
            let w_hi = w_lo.saturating_add(s).min(end_sample);
            if w_hi <= start_sample || w_lo >= end_sample {
                return GAP;
            }
            let s_lo = usize::try_from(w_lo.saturating_sub(start_sample))
                .unwrap_or(samples.len())
                .min(samples.len());
            let s_hi = usize::try_from(w_hi.saturating_sub(start_sample))
                .unwrap_or(samples.len())
                .min(samples.len());
            if s_lo >= s_hi {
                GAP
            } else {
                of(samples[s_lo..s_hi].iter().copied())
            }
        })
        .collect();

    AlignedReduction {
        spans,
        sub_column_offset,
        stride,
        first_world_bucket,
        leading_blank,
    }
}

/// World-locked reduction for pre-binned `[min, max]` envelope arrays ending at monotonic `end_bin`.
///
/// Keeps peaks exact (`min(mins)`, `max(maxs)`) while estimating RMS from each bin's DC midpoint
/// plus AC half-swing (`mid^2 + 0.5 * half^2`) instead of inflating RMS to peak values.
#[must_use]
#[allow(
    clippy::cast_precision_loss,
    reason = "rem < stride <= window size fits accurately in f32 sub-column fraction"
)]
pub fn reduce_aligned_envelope(
    mins: &[f32],
    maxs: &[f32],
    end_bin: u64,
    stride: usize,
    columns: usize,
) -> AlignedReduction {
    let stride = stride.max(1);
    let len = mins.len().min(maxs.len());
    if columns == 0 {
        return AlignedReduction {
            spans: Arc::from([]),
            sub_column_offset: 0.0,
            stride,
            first_world_bucket: 0,
            leading_blank: 0,
        };
    }
    let s = stride as u64;
    let rem = end_bin % s;
    let sub_column_offset = (rem as f32) / (s as f32);
    let base_bucket = end_bin / s;
    let count = columns + usize::from(rem > 0);
    let leading_blank = columns.saturating_sub(usize::try_from(base_bucket).unwrap_or(usize::MAX));
    let first_world_bucket = base_bucket.saturating_sub(columns as u64);
    let start_bin = end_bin.saturating_sub(len as u64);

    let spans: Arc<[Span]> = (0..count)
        .map(|i| {
            if i < leading_blank {
                return GAP;
            }
            let k = first_world_bucket + (i - leading_blank) as u64;
            let w_lo = k.saturating_mul(s);
            let w_hi = w_lo.saturating_add(s).min(end_bin);
            if w_hi <= start_bin || w_lo >= end_bin {
                return GAP;
            }
            let s_lo = usize::try_from(w_lo.saturating_sub(start_bin))
                .unwrap_or(len)
                .min(len);
            let s_hi = usize::try_from(w_hi.saturating_sub(start_bin))
                .unwrap_or(len)
                .min(len);
            if s_lo >= s_hi {
                GAP
            } else {
                of_envelope(&mins[s_lo..s_hi], &maxs[s_lo..s_hi])
            }
        })
        .collect();

    AlignedReduction {
        spans,
        sub_column_offset,
        stride,
        first_world_bucket,
        leading_blank,
    }
}

fn of_envelope(mins: &[f32], maxs: &[f32]) -> Span {
    let (mut lo, mut hi, mut power, mut many) = (f32::INFINITY, f32::NEG_INFINITY, 0.0_f32, 0_u32);
    for (&a, &b) in mins.iter().zip(maxs) {
        if !(a.is_finite() && b.is_finite()) {
            continue;
        }
        let b_lo = a.min(b);
        let b_hi = a.max(b);
        lo = lo.min(b_lo);
        hi = hi.max(b_hi);
        let mid = 0.5 * (b_lo + b_hi);
        let half = 0.5 * (b_hi - b_lo);
        power += mid * mid + 0.5 * half * half;
        many += 1;
    }
    if many == 0 {
        return GAP;
    }
    let peak = lo.abs().max(hi.abs());
    let rms = (power / many as f32).sqrt().min(peak);
    [lo, hi, -rms, rms]
}

/// The column between two positions in `samples` that need not be whole. Outside there is
/// silence. A column narrower than a sample follows a smooth curve through its neighbours.
#[must_use]
pub fn column(samples: &[f32], from: f32, to: f32) -> Span {
    if samples.is_empty() || !from.is_finite() || !to.is_finite() {
        return [0.0; 4];
    }
    let (from, to) = (from.min(to), from.max(to));
    if to - from < 1.0 {
        let points = [from, 0.5 * (from + to), to].map(|at| smooth(samples, at));
        return of(points.into_iter());
    }
    let ends = [from, to].map(|at| {
        if at < 0.0 || at >= samples.len() as f32 {
            return 0.0;
        }
        let i = at as usize;
        let next = samples.get(i + 1).copied().unwrap_or(0.0);
        samples[i] + at.fract() * (next - samples[i])
    });
    let start = (from.floor().max(0.0) as usize + 1).min(samples.len());
    let end = (to.ceil().max(0.0) as usize).clamp(start, samples.len());
    of(ends.into_iter().chain(samples[start..end].iter().copied()))
}

fn of(samples: impl Iterator<Item = f32>) -> Span {
    let (mut lo, mut hi, mut power, mut many) = (f32::INFINITY, f32::NEG_INFINITY, 0.0_f32, 0_u32);
    for x in samples.filter(|x| x.is_finite()) {
        (lo, hi) = (lo.min(x), hi.max(x));
        power += x * x;
        many += 1;
    }
    if many == 0 {
        return GAP;
    }
    let rms = (power / many as f32).sqrt();
    [lo, hi, -rms, rms]
}

/// Catmull-Rom between the samples around `at`.
fn smooth(samples: &[f32], at: f32) -> f32 {
    let last = samples.len() - 1;
    if at < 0.0 || at >= samples.len() as f32 {
        return 0.0;
    }
    let (i, u) = (at as usize, at.fract());
    if i == last {
        return samples[last] * (1.0 - u);
    }
    let [a, b, c, d] = [
        samples[i.saturating_sub(1)],
        samples[i],
        samples[i + 1],
        samples[(i + 2).min(last)],
    ];
    let cubic = 2.0 * a - 5.0 * b + 4.0 * c - d + u * (3.0 * b - a - 3.0 * c + d);
    b + 0.5 * u * (c - a + u * cubic)
}

/// Where each point of a picture is in the samples: after one, and how far on the way to the next.
pub type Places = Vec<(usize, f32)>;

/// The samples at `places`, with a straight line between neighbours.
#[must_use]
pub fn read_at(samples: &[f32], places: &Places) -> Vec<f32> {
    let get = |i: usize| samples.get(i).copied().unwrap_or(0.0);
    places
        .iter()
        .map(|&(i, part)| get(i) + part * (get(i + 1) - get(i)))
        .collect()
}

/// How alike two pictures are, `-1..=1`, whatever their size.
#[must_use]
pub fn alike(a: &[f32], b: &[f32]) -> f32 {
    let sum = |a: &[f32], b: &[f32]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    sum(a, b) / (sum(a, a) * sum(b, b)).sqrt().max(1e-9)
}

/// What decides where a picture starts, so that a steady sound stands still.
#[derive(Debug, Clone, Copy)]
pub enum Trigger<'a> {
    /// Nothing: the newest sound.
    Free,
    /// The last zero crossing upwards since the sound went below `-arm`.
    Crossing { arm: f32 },
    /// A note that started this many samples in.
    Note(usize),
    /// The last multiple of the picture's length in a song, whose position at the first sample
    /// is given in samples.
    Tempo { song: f64 },
    /// The last complete round of a phase that runs from 0 to `round` beside the samples. The
    /// picture is stretched by it, so that any pitch fills it.
    Phase { turn: &'a [f32], round: f32 },
    /// The piece that looks most like what is shown now, at most one width back.
    Alike { shown: &'a [f32] },
}

impl Trigger<'_> {
    /// Finds `width` samples in `samples` and spreads `columns` points over them. Without a
    /// match, for example in silence or before there is enough sound, there are none.
    #[must_use]
    pub fn places(self, samples: &[f32], width: f64, columns: usize) -> Option<Places> {
        if let Self::Phase { turn, round } = self {
            return phase(turn, round, columns);
        }
        let last = samples.len() as f64 - 1.0 - width;
        if !(width >= 1.0 && last >= 0.0) || columns < 2 {
            return None;
        }
        let start = match self {
            Self::Free => last,
            Self::Crossing { arm } => crossing(&samples[..last as usize + 1], arm)? as f64,
            Self::Note(at) => Some(at as f64).filter(|at| *at <= last)?,
            Self::Tempo { song } => {
                let at = ((song + last) / width).floor() * width - song;
                Some(at).filter(|at| *at >= 0.0)?
            }
            Self::Alike { shown } => look(samples, last, width, shown)?,
            Self::Phase { .. } => return None,
        };
        let step = width / (columns - 1) as f64;
        let place = |column: usize| {
            let at = start + step * column as f64;
            (at as usize, at.fract() as f32)
        };
        Some((0..columns).map(place).collect())
    }
}

fn crossing(samples: &[f32], arm: f32) -> Option<usize> {
    let (mut armed, mut found) = (false, None);
    for (i, pair) in samples.windows(2).enumerate() {
        if pair[1] < -arm {
            armed = true;
        } else if armed && pair[0] < 0.0 && pair[1] >= 0.0 {
            (armed, found) = (false, Some(i + 1));
        }
    }
    found
}

fn phase(turn: &[f32], round: f32, columns: usize) -> Option<Places> {
    let phase = |i: usize| turn[i].rem_euclid(round);
    let mut starts = (1..turn.len())
        .rev()
        .filter(|&i| phase(i) + 0.5 * round < phase(i - 1));
    let (end, begin) = (starts.next()?, starts.next()?);
    let mut i = begin;
    let place = |column: usize| {
        let want = round * column as f32 / (columns - 1) as f32;
        while i + 1 < end && phase(i + 1) <= want {
            i += 1;
        }
        let (from, to) = (phase(i), if i + 1 < end { phase(i + 1) } else { round });
        (i, ((want - from) / (to - from).max(1e-6)).clamp(0.0, 1.0))
    };
    Some((0..columns).map(place).collect())
}

fn look(samples: &[f32], last: f64, width: f64, shown: &[f32]) -> Option<f64> {
    /// Places that are tried, and points that are compared.
    const TRIES: usize = 192;
    const POINTS: usize = 64;
    if last < width || shown.is_empty() {
        return None;
    }
    let shown: Vec<f32> = (0..POINTS)
        .map(|i| shown[i * shown.len() / POINTS])
        .collect();
    (0..TRIES)
        .map(|i| last - width * i as f64 / TRIES as f64)
        .map(|start| {
            let at = |i: usize| samples[(start + width * i as f64 / POINTS as f64) as usize];
            let now: Vec<f32> = (0..POINTS).map(at).collect();
            (alike(&now, &shown), start)
        })
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, start)| start)
}

/// Unified single-canvas dual-trace oscilloscope comparing a reference (`dry`) signal against a
/// processed (`wet`) signal with world-locked sub-column scrolling and pixel-aligned delta slices.
#[derive(Debug, Clone)]
pub struct DualScope {
    /// Reference (dry) spans `[min, max, -rms, +rms]` in `-1..=1`, or [`GAP`].
    pub dry: Arc<[Span]>,
    /// Processed (wet) spans `[min, max, -rms, +rms]` in `-1..=1`, or [`GAP`].
    pub wet: Arc<[Span]>,
    /// Number of visible columns across the viewport (`>= 1`).
    pub columns: usize,
    /// Fractional sub-column scroll shift in `[0.0, 1.0)` from [`AlignedReduction`].
    pub sub_column_offset: f32,
    /// Render continuous sample traces instead of peak/RMS columns (for deep sample-level zoom).
    pub sample_trace: bool,
    /// Muted display when bypassed (hides added/removed delta highlights).
    pub bypassed: bool,
    /// Normalized horizontal grid lines (`0..=1`, e.g. `[0.25, 0.75]`).
    pub grid_y: Vec<f32>,
    /// Normalized vertical grid lines (`0..=1`, e.g. `[0.25, 0.5, 0.75]`).
    pub grid_x: Vec<f32>,
    /// Minimum normalized amplitude difference before highlighting added/removed delta.
    pub delta_eps: f32,
}

impl Default for DualScope {
    fn default() -> Self {
        Self {
            dry: Arc::from([]),
            wet: Arc::from([]),
            columns: 1,
            sub_column_offset: 0.0,
            sample_trace: false,
            bypassed: false,
            grid_y: vec![0.25, 0.75],
            grid_x: vec![0.25, 0.5, 0.75],
            delta_eps: 0.002,
        }
    }
}

impl DualScope {
    /// Renders this comparison scope as a single keyed MORF canvas filling its parent.
    #[must_use]
    pub fn el(&self, t: &Tokens) -> El {
        DualScopeEl {
            t,
            spec: self.clone(),
        }
        .into_el()
    }
}

struct DualScopeEl<'t> {
    t: &'t Tokens,
    spec: DualScope,
}

fn mix_rgba_key(k: CanvasKey, rgba: [f32; 4]) -> CanvasKey {
    rgba.into_iter().fold(k, CanvasKey::f32)
}

fn push_polyline_runs(ops: &mut Vec<Draw>, pts: &[Option<Point>], color: Color, width: f32) {
    let mut path = Path::new();
    let mut any = false;
    let mut in_run = false;
    for &pt in pts {
        if let Some(p) = pt {
            if !in_run {
                path.move_to(p);
                in_run = true;
            } else {
                path.line_to(p);
                any = true;
            }
        } else {
            in_run = false;
        }
    }
    if any {
        ops.push(Draw::stroke(path, solid(color), stroke(width, true)));
    }
}

fn push_area_runs(ops: &mut Vec<Draw>, pts: &[Option<Point>], mid_y: f32, color: Color) {
    let mut path = Path::new();
    let mut any = false;
    let n = pts.len();
    let mut i = 0;
    while i < n {
        if pts[i].is_none() {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < n && pts[i + 1].is_some() {
            i += 1;
        }
        let end = i;
        if end > start
            && let (Some(first), Some(last)) = (pts[start], pts[end])
        {
            path.move_to(Point::new(first.x, mid_y));
            for p in pts[start..=end].iter().flatten() {
                path.line_to(*p);
            }
            path.line_to(Point::new(last.x, mid_y));
            path.close();
            any = true;
        }
        i += 1;
    }
    if any {
        ops.push(Draw::fill(path, solid(color)));
    }
}

fn push_quad(path: &mut Path, a: Point, b: Point, c: Point, d: Point) {
    path.move_to(a);
    path.line_to(b);
    path.line_to(c);
    path.line_to(d);
    path.close();
}

#[allow(
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "single-canvas scope composition with pixel-exact column and trace modes"
)]
impl IntoEl for DualScopeEl<'_> {
    fn into_el(self) -> El {
        let t = self.t;
        let spec = self.spec;
        let well_c = t.tone(Tone::Well);
        let grid_c = t.tone(Tone::Raised);
        let zero_c = t.tone(Tone::Hairline);
        let ink_c = t.tone(Tone::Ink);
        let dim_c = t.tone(Tone::Dim);
        let accent_c = t.tone(Tone::Accent);
        let add_c = t.tone(Tone::Success);
        let cut_c = t.tone(Tone::Danger);
        let hair = t.stroke.hairline;

        let mut key = CanvasKey::new(0x6473_6370)
            .color(well_c)
            .color(grid_c)
            .color(zero_c)
            .color(ink_c)
            .color(dim_c)
            .color(accent_c)
            .color(add_c)
            .color(cut_c)
            .f32(hair)
            .u64(spec.columns as u64)
            .f32(spec.sub_column_offset)
            .u64(u64::from(spec.sample_trace))
            .u64(u64::from(spec.bypassed))
            .f32(spec.delta_eps)
            .u64(spec.dry.len() as u64)
            .u64(spec.wet.len() as u64);
        for &g in &spec.grid_x {
            key = key.f32(g);
        }
        for &g in &spec.grid_y {
            key = key.f32(g);
        }
        for &s in spec.dry.iter() {
            key = mix_rgba_key(key, s);
        }
        for &s in spec.wet.iter() {
            key = mix_rgba_key(key, s);
        }

        canvas_keyed(key.finish(), move |r| {
            let bounds = Rect::new(r.x, r.y, r.w, r.h);
            let mut ops = Vec::with_capacity(16);

            // 1. Well backdrop.
            let mut bg = Path::new();
            bg.rect(bounds);
            ops.push(Draw::fill(bg, solid(well_c)));

            // 2. Grid lines and zero centerline.
            let mid = r.y + r.h * 0.5;
            let mut grid_path = Path::new();
            for &gx in &spec.grid_x {
                let x = r.x + gx.clamp(0.0, 1.0) * r.w;
                grid_path.move_to(Point::new(x, r.y));
                grid_path.line_to(Point::new(x, r.y + r.h));
            }
            for &gy in &spec.grid_y {
                let y = r.y + gy.clamp(0.0, 1.0) * r.h;
                grid_path.move_to(Point::new(r.x, y));
                grid_path.line_to(Point::new(r.x + r.w, y));
            }
            if !spec.grid_x.is_empty() || !spec.grid_y.is_empty() {
                ops.push(Draw::stroke(grid_path, solid(grid_c), stroke(hair, false)));
            }
            ops.push(Draw::stroke(
                Path::polyline(&[Point::new(r.x, mid), Point::new(r.x + r.w, mid)]),
                solid(zero_c),
                stroke(hair, false),
            ));

            let n = spec.dry.len().min(spec.wet.len());
            if n == 0 || r.w <= 0.0 || r.h <= 0.0 {
                return ops;
            }

            let amp = r.h * 0.45;
            let to_y = |v: f32| mid - v.clamp(-1.0, 1.0) * amp;
            let cols = spec.columns.max(1) as f32;
            let col_w = r.w / cols;
            let shift = spec.sub_column_offset.clamp(0.0, 1.0);
            let fill_ink = if spec.bypassed { dim_c } else { accent_c };
            let stroke_ink = if spec.bypassed {
                dim_c
            } else {
                ink_c.with_alpha(0.92)
            };
            let eps = spec.delta_eps.max(0.0);

            let mut clipped = Vec::with_capacity(10);

            if spec.sample_trace {
                let mut dry_pts: Vec<Option<Point>> = Vec::with_capacity(n);
                let mut wet_pts: Vec<Option<Point>> = Vec::with_capacity(n);
                let mut dry_vals: Vec<Option<f32>> = Vec::with_capacity(n);
                let mut wet_vals: Vec<Option<f32>> = Vec::with_capacity(n);

                for i in 0..n {
                    let x = r.x + (i as f32 + 0.5 - shift) * col_w;
                    let d = spec.dry[i];
                    let w = spec.wet[i];
                    if d[0].is_nan() || w[0].is_nan() {
                        dry_pts.push(None);
                        wet_pts.push(None);
                        dry_vals.push(None);
                        wet_vals.push(None);
                    } else {
                        let dv = (0.5 * (d[0] + d[1])).clamp(-1.0, 1.0);
                        let wv = (0.5 * (w[0] + w[1])).clamp(-1.0, 1.0);
                        dry_pts.push(Some(Point::new(x, to_y(dv))));
                        wet_pts.push(Some(Point::new(x, to_y(wv))));
                        dry_vals.push(Some(dv));
                        wet_vals.push(Some(wv));
                    }
                }

                // Subtle dry & wet fills to centerline (opacity matched to column-mode body so
                // zooming across stride 1 <-> 2 produces no brightness jump).
                push_area_runs(&mut clipped, &dry_pts, mid, ink_c.with_alpha(0.07));
                push_area_runs(&mut clipped, &wet_pts, mid, fill_ink.with_alpha(0.56));

                // Dry-vs-wet delta ribbon: split every segment at d=0, w=0, and w=d so
                // opposite-sign crossings split cleanly at zero (removed dry lobe on dry's side,
                // added wet lobe on wet's side — zero cross-zero colour seam or overlap).
                if !spec.bypassed {
                    let mut added = Path::new();
                    let mut removed = Path::new();
                    let mut any_add = false;
                    let mut any_cut = false;
                    for i in 0..n.saturating_sub(1) {
                        let (Some(d0), Some(d1), Some(w0), Some(w1)) =
                            (dry_vals[i], dry_vals[i + 1], wet_vals[i], wet_vals[i + 1])
                        else {
                            continue;
                        };
                        let (Some(dp0), Some(dp1)) = (dry_pts[i], dry_pts[i + 1]) else {
                            continue;
                        };
                        sample_delta_quads(
                            dp0.x,
                            dp1.x,
                            d0,
                            d1,
                            w0,
                            w1,
                            eps,
                            to_y,
                            mid,
                            |is_add, [a, b, c, d]| {
                                if is_add {
                                    push_quad(&mut added, a, b, c, d);
                                    any_add = true;
                                } else {
                                    push_quad(&mut removed, a, b, c, d);
                                    any_cut = true;
                                }
                            },
                        );
                    }
                    if any_cut {
                        clipped.push(Draw::fill(removed, solid(cut_c.with_alpha(0.18))));
                    }
                    if any_add {
                        clipped.push(Draw::fill(added, solid(add_c.with_alpha(0.68))));
                    }
                }

                // Crisp dry reference curve and bright wet output curve.
                push_polyline_runs(&mut clipped, &dry_pts, ink_c.with_alpha(0.42), 1.15);
                push_polyline_runs(&mut clipped, &wet_pts, stroke_ink, 1.75);
            } else {
                // World-locked pixel-exact column mode (`Draw::Columns` + crisp crest contour).
                let cols_rect = Rect {
                    x: r.x - shift * col_w,
                    y: r.y,
                    w: n as f32 * col_w,
                    h: r.h,
                };
                let mut dry_spans = Vec::with_capacity(n);
                let mut wet_spans = Vec::with_capacity(n);
                let mut add_spans = Vec::with_capacity(n);
                let mut cut_spans = Vec::with_capacity(n);
                let mut dry_top_pts: Vec<Option<Point>> = Vec::with_capacity(n);
                let mut dry_bot_pts: Vec<Option<Point>> = Vec::with_capacity(n);
                let mut wet_top_pts: Vec<Option<Point>> = Vec::with_capacity(n);
                let mut wet_bot_pts: Vec<Option<Point>> = Vec::with_capacity(n);
                let mut any_add = false;
                let mut any_cut = false;

                for i in 0..n {
                    let xc = cols_rect.x + (i as f32 + 0.5) * col_w;
                    let d = spec.dry[i];
                    let w = spec.wet[i];
                    if d[0].is_nan() || w[0].is_nan() {
                        dry_spans.push([mid; 4]);
                        wet_spans.push([mid; 4]);
                        add_spans.push([mid; 4]);
                        cut_spans.push([mid; 4]);
                        dry_top_pts.push(None);
                        dry_bot_pts.push(None);
                        wet_top_pts.push(None);
                        wet_bot_pts.push(None);
                        continue;
                    }
                    let d_lo = d[0].min(0.0).clamp(-1.0, 0.0);
                    let d_hi = d[1].max(0.0).clamp(0.0, 1.0);
                    let w_lo = w[0].min(0.0).clamp(-1.0, 0.0);
                    let w_hi = w[1].max(0.0).clamp(0.0, 1.0);
                    let w_rlo = w[2].clamp(w_lo, 0.0);
                    let w_rhi = w[3].clamp(0.0, w_hi);

                    dry_spans.push([to_y(d_hi), to_y(d_lo), mid, mid]);
                    wet_spans.push([to_y(w_hi), to_y(w_lo), to_y(w_rhi), to_y(w_rlo)]);
                    dry_top_pts.push((d[1] > 0.0).then_some(Point::new(xc, to_y(d_hi))));
                    dry_bot_pts.push((d[0] < 0.0).then_some(Point::new(xc, to_y(d_lo))));
                    wet_top_pts.push((w[1] > 0.0).then_some(Point::new(xc, to_y(w_hi))));
                    wet_bot_pts.push((w[0] < 0.0).then_some(Point::new(xc, to_y(w_lo))));

                    if !spec.bypassed {
                        let (a_top0, a_top1, c_top0, c_top1) = if w_hi > d_hi + eps {
                            any_add = true;
                            (to_y(w_hi), to_y(d_hi), mid, mid)
                        } else if d_hi > w_hi + eps {
                            any_cut = true;
                            (mid, mid, to_y(d_hi), to_y(w_hi))
                        } else {
                            (mid, mid, mid, mid)
                        };
                        let (a_bot0, a_bot1, c_bot0, c_bot1) = if w_lo < d_lo - eps {
                            any_add = true;
                            (to_y(d_lo), to_y(w_lo), mid, mid)
                        } else if d_lo < w_lo - eps {
                            any_cut = true;
                            (mid, mid, to_y(w_lo), to_y(d_lo))
                        } else {
                            (mid, mid, mid, mid)
                        };
                        add_spans.push([a_top0, a_top1, a_bot0, a_bot1]);
                        cut_spans.push([c_top0, c_top1, c_bot0, c_bot1]);
                    }
                }

                // Dry subtle backdrop fill + hairline contour.
                clipped.push(Draw::Columns {
                    rect: cols_rect,
                    spans: dry_spans,
                    peak: ink_c.with_alpha(0.07).to_linear_rgba().to_array(),
                    rms: [0.0; 4],
                });
                push_polyline_runs(&mut clipped, &dry_top_pts, zero_c, hair);
                push_polyline_runs(&mut clipped, &dry_bot_pts, zero_c, hair);

                // Wet peak body + inner RMS core (composite_columns blends rms over peak:
                // 0.32 over 0.42 ≈ 0.605 effective alpha, matching sample_trace's 0.56).
                clipped.push(Draw::Columns {
                    rect: cols_rect,
                    spans: wet_spans,
                    peak: fill_ink.with_alpha(0.42).to_linear_rgba().to_array(),
                    rms: fill_ink.with_alpha(0.32).to_linear_rgba().to_array(),
                });

                // Exact column-aligned added/removed delta highlights (zero gaps, zero rounding).
                // Removed delta stays subtly dimmed so blue + green carry the perceptual center.
                if any_cut {
                    let c = cut_c.with_alpha(0.18).to_linear_rgba().to_array();
                    clipped.push(Draw::Columns {
                        rect: cols_rect,
                        spans: cut_spans,
                        peak: c,
                        rms: c,
                    });
                }
                if any_add {
                    let c = add_c.with_alpha(0.74).to_linear_rgba().to_array();
                    clipped.push(Draw::Columns {
                        rect: cols_rect,
                        spans: add_spans,
                        peak: c,
                        rms: c,
                    });
                }

                // Crisp wet crest contour (tinted softly so dense cycles never chalk out).
                let crest_c = if spec.bypassed {
                    dim_c.with_alpha(0.7)
                } else {
                    fill_ink.mix(ink_c, 0.55).with_alpha(0.78)
                };
                push_polyline_runs(&mut clipped, &wet_top_pts, crest_c, hair.max(1.0));
                push_polyline_runs(&mut clipped, &wet_bot_pts, crest_c, hair.max(1.0));
            }

            ops.push(Draw::Clip {
                rect: bounds,
                ops: clipped,
            });
            ops
        })
        .w(Len::Fill)
        .h(Len::Fill)
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "segment endpoints, threshold, Y mapper, and zero-alloc quad emitter"
)]
fn sample_delta_quads(
    x0: f32,
    x1: f32,
    d0: f32,
    d1: f32,
    w0: f32,
    w1: f32,
    eps: f32,
    to_y: impl Fn(f32) -> f32,
    mid: f32,
    mut emit: impl FnMut(bool, [Point; 4]),
) {
    let mut knots = [0.0_f32; 5];
    let mut klen = 2_usize;
    knots[0] = 0.0;
    knots[1] = 1.0;
    let mut push_u = |u: f32| {
        if u > 1.0e-5 && u < 1.0 - 1.0e-5 && klen < knots.len() {
            knots[klen] = u;
            klen += 1;
        }
    };
    if d0 * d1 < 0.0 {
        push_u(d0 / (d0 - d1));
    }
    if w0 * w1 < 0.0 {
        push_u(w0 / (w0 - w1));
    }
    let diff0 = w0 - d0;
    let diff1 = w1 - d1;
    if diff0 * diff1 < 0.0 {
        push_u(diff0 / (diff0 - diff1));
    }
    knots[..klen].sort_by(f32::total_cmp);

    for seg in knots[..klen].windows(2) {
        let (ua, ub) = (seg[0], seg[1]);
        if ub - ua <= 1.0e-5 {
            continue;
        }
        let xa = x0 + ua * (x1 - x0);
        let xb = x0 + ub * (x1 - x0);
        let da = d0 + ua * (d1 - d0);
        let db = d0 + ub * (d1 - d0);
        let wa = w0 + ua * (w1 - w0);
        let wb = w0 + ub * (w1 - w0);
        let dm = 0.5 * (da + db);
        let wm = 0.5 * (wa + wb);
        let dpa = Point::new(xa, to_y(da));
        let dpb = Point::new(xb, to_y(db));
        let wpa = Point::new(xa, to_y(wa));
        let wpb = Point::new(xb, to_y(wb));

        if dm * wm < 0.0 {
            let za = Point::new(xa, mid);
            let zb = Point::new(xb, mid);
            if dm.abs() > eps {
                emit(false, [dpa, dpb, zb, za]);
            }
            if wm.abs() > eps {
                emit(true, [za, zb, wpb, wpa]);
            }
        } else if (wm - dm).abs() > eps {
            emit(wm.abs() >= dm.abs(), [dpa, dpb, wpb, wpa]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_impulse_chirp(len: usize) -> Vec<f32> {
        let mut out = Vec::with_capacity(len);
        for i in 0..len {
            let t = i as f32 / 48_000.0;
            let chirp = (std::f32::consts::TAU * (90.0 * t + 2_200.0 * t * t)).sin() * 0.45;
            let impulse = if i % 113 == 17 {
                0.95
            } else if i % 157 == 41 {
                -0.88
            } else {
                0.0
            };
            out.push((chirp + impulse).clamp(-1.0, 1.0));
        }
        out
    }

    #[test]
    fn reduce_aligned_keeps_completed_world_buckets_bit_identical_across_fractional_scroll() {
        let stride = 23_usize;
        let columns = 64_usize;
        let ring_len = columns * stride + 512;
        let stream = synthetic_impulse_chirp(ring_len + 2_000);
        let advances = [
            1_usize, 7, 13, 37, 2, 19, 5, 29, 11, 41, 3, 17, 23, 6, 31, 4, 15, 27, 9, 33,
        ];

        let mut end = (ring_len as u64).min(stream.len() as u64 - 600);
        let mut seen: std::collections::BTreeMap<u64, Span> = std::collections::BTreeMap::new();
        let mut verified_revisits = 0_usize;

        for &step in &advances {
            end += step as u64;
            let start = end.saturating_sub(ring_len as u64) as usize;
            let window = &stream[start..end as usize];
            let aligned = reduce_aligned(window, end, stride, columns);

            let expected_offset = (end % stride as u64) as f32 / stride as f32;
            assert!((aligned.sub_column_offset - expected_offset).abs() < 1e-6);
            assert!(
                (0.0..1.0).contains(&aligned.sub_column_offset),
                "sub_column_offset out of [0, 1): {}",
                aligned.sub_column_offset
            );
            assert_eq!(aligned.stride, stride);

            // Every completed world bucket k (where (k + 1) * stride <= end) must stay
            // bit-identical across every single frame it remains visible.
            let completed_limit = end / stride as u64;
            for col in 0..aligned.spans.len() {
                let Some(k) = aligned.bucket_index(col) else {
                    continue;
                };
                if k >= completed_limit {
                    continue;
                }
                let span = aligned.spans[col];
                assert!(
                    span.iter().all(|v| v.is_finite()),
                    "completed bucket {k} unexpectedly GAP"
                );
                if let Some(&prev) = seen.get(&k) {
                    assert_eq!(
                        span.map(f32::to_bits),
                        prev.map(f32::to_bits),
                        "world bucket {k} drifted at end={end}: prev={prev:?} now={span:?}"
                    );
                    verified_revisits += 1;
                } else {
                    seen.insert(k, span);
                }
            }
        }
        assert!(
            verified_revisits >= 500,
            "expected hundreds of verified world-bucket revisits, got {verified_revisits}"
        );

        // Contrast proof: old unaligned `reduce()` shifts bucket edges on a +1 sample advance
        // and changes `[lo, hi]` spans across columns.
        let win_a = &stream[1000..1000 + columns * stride];
        let win_b = &stream[1001..1001 + columns * stride];
        let old_a = reduce(win_a, columns);
        let old_b = reduce(win_b, columns);
        let changed_peaks = old_a
            .iter()
            .zip(old_b.iter())
            .filter(|(a, b)| a[0].to_bits() != b[0].to_bits() || a[1].to_bits() != b[1].to_bits())
            .count();
        assert!(
            changed_peaks > 0,
            "old unaligned reduce should exhibit bucket-edge drift on fractional shift"
        );
    }

    #[test]
    fn reduce_aligned_envelope_preserves_peaks_and_avoids_rms_inflation() {
        let stride = 8_usize;
        let columns = 16_usize;
        // Full-scale alternating min/max bins: peaks are [-1, +1], honest sine RMS is ~0.7071 (not 1.0!).
        let mins = vec![-1.0_f32; 256];
        let maxs = vec![1.0_f32; 256];
        let aligned = reduce_aligned_envelope(&mins, &maxs, 256, stride, columns);
        assert_eq!(aligned.spans.len(), columns);
        for &[lo, hi, rlo, rhi] in aligned.spans.iter() {
            assert!((lo + 1.0).abs() < 1e-6);
            assert!((hi - 1.0).abs() < 1e-6);
            assert!(
                (rhi - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-5,
                "envelope RMS should be ~0.7071 instead of peak-inflated 1.0, got {rhi}"
            );
            assert!((rlo + rhi).abs() < 1e-6);
        }

        // World-lock stability on fractional bin advances with injected impulses.
        let mut var_mins = vec![-0.1_f32; 400];
        let mut var_maxs = vec![0.1_f32; 400];
        var_maxs[203] = 0.96;
        var_mins[241] = -0.92;
        let r1 = reduce_aligned_envelope(&var_mins[..300], &var_maxs[..300], 300, stride, columns);
        let r2 = reduce_aligned_envelope(&var_mins[..305], &var_maxs[..305], 305, stride, columns);
        let k_hi = 203 / stride as u64;
        let k_lo = 241 / stride as u64;
        let s1_hi = r1.bucket_span(k_hi).expect("k_hi in r1");
        let s2_hi = r2.bucket_span(k_hi).expect("k_hi in r2");
        assert_eq!(s1_hi.map(f32::to_bits), s2_hi.map(f32::to_bits));
        assert!((s1_hi[1] - 0.96).abs() < 1e-6);

        let s1_lo = r1.bucket_span(k_lo).expect("k_lo in r1");
        let s2_lo = r2.bucket_span(k_lo).expect("k_lo in r2");
        assert_eq!(s1_lo.map(f32::to_bits), s2_lo.map(f32::to_bits));
        assert!((s1_lo[0] + 0.92).abs() < 1e-6);
    }

    #[test]
    fn sample_delta_quads_splits_opposite_sign_crossings_cleanly_at_zero() {
        let mid = 50.0_f32;
        let to_y = |v: f32| mid - v * 40.0;

        // 1. Pure opposite signs (dry = +0.6 above mid, wet = -0.4 below mid):
        // must split into a removed quad strictly above mid (y <= mid) and an added quad
        // strictly below mid (y >= mid) — never crossing the centerline in one colour.
        let mut out = Vec::new();
        sample_delta_quads(
            0.0,
            10.0,
            0.6,
            0.6,
            -0.4,
            -0.4,
            0.01,
            to_y,
            mid,
            |add, q| {
                out.push((add, q));
            },
        );
        assert_eq!(out.len(), 2);
        let cuts: Vec<_> = out.iter().filter(|(add, _)| !*add).collect();
        let adds: Vec<_> = out.iter().filter(|(add, _)| *add).collect();
        assert_eq!(cuts.len(), 1);
        assert_eq!(adds.len(), 1);
        for p in cuts[0].1 {
            assert!(
                p.y <= mid + 1e-4,
                "removed dry lobe must stay above mid: {p:?}"
            );
        }
        for p in adds[0].1 {
            assert!(
                p.y >= mid - 1e-4,
                "added wet lobe must stay below mid: {p:?}"
            );
        }

        // 2. Simultaneous zero crossing (dry +0.5 -> -0.3, wet -0.2 -> +0.6):
        // every emitted quad must lie wholly on one side of `mid` (never straddling `mid`).
        let mut cross = Vec::new();
        sample_delta_quads(
            0.0,
            10.0,
            0.5,
            -0.3,
            -0.2,
            0.6,
            0.01,
            to_y,
            mid,
            |add, q| cross.push((add, q)),
        );
        assert!(cross.len() >= 2);
        for (is_add, q) in cross {
            let above = q.iter().all(|p| p.y <= mid + 1e-3);
            let below = q.iter().all(|p| p.y >= mid - 1e-3);
            assert!(
                above || below,
                "delta quad (is_add={is_add}) must never straddle the zero line mid={mid}: {q:?}"
            );
        }
    }
}
