//! From samples to the columns a [`SignalScope`](crate::signal_scope::SignalScope) draws, one
//! algorithm at every zoom.
//!
//! A column holds the value at its centre, stretched to the peaks inside it. Where the sound runs
//! one way through a column there is no peak, so the column is a point on a line; where many
//! cycles share it, it is the full envelope. So a picture turns from a line into an envelope as it
//! is zoomed out, without a step, and never loses a peak.

use std::sync::OnceLock;

/// Columns kept on each side of a view, so that lines run off its edges.
pub const PAD: usize = 2;

/// Neighbouring samples on each side that rebuild the sound between two samples.
const TAPS: usize = 8;
/// Places between two samples that the kernel is tabulated at.
const PHASES: usize = 256;
/// Below this many samples per column the sound between samples is rebuilt, not joined up.
const REBUILD_BELOW: f64 = 4.0;

/// The least time, in seconds, that a [`Shape`] without polarity bridges across cycles. It holds
/// every cycle down to 63 Hz, and down to 31 Hz where plus and minus are alike.
pub const BRIDGE_S: f64 = 0.016;
/// Half-width of the symmetric peak-envelope kernel (`2 * ENVELOPE_RADIUS_S == BRIDGE_S`).
const ENVELOPE_RADIUS_S: f64 = 0.5 * BRIDGE_S;
/// Half-width of the finite-support fast-attack gate that prevents transient pre-smearing.
const ATTACK_RADIUS_S: f64 = 0.00045;
/// Maximum working-grid cells per envelope radius, bounding deep-zoom CPU and memory to `O(1)`.
const MAX_ENVELOPE_RADIUS_CELLS: f64 = 512.0;
/// Minimum working-grid cells per envelope radius while bridging (`step_s <= ENVELOPE_RADIUS_S / 3`),
/// preventing unbridged low-frequency ripple at wide zooms below `BRIDGE_S`.
const MIN_ENVELOPE_RADIUS_CELLS: f64 = 3.0;

/// What a trace shows of a sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shape {
    /// The wave, plus above the centre and minus below it.
    #[default]
    Wave,
    /// Plus and minus as one: a solid shape on the floor that follows the peaks.
    Level,
    /// The same, mirrored at the centre.
    Body,
}

impl Shape {
    pub const ALL: [Self; 3] = [Self::Wave, Self::Level, Self::Body];
    /// Their names, for a picker.
    pub const NAMES: [&str; 3] = ["Wave", "Level", "Body"];
}

/// What part of the world a picture shows. World positions count samples (or bins) since the
/// start of the sound, so a column covers the same samples however far the picture has scrolled.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// World position at the right edge. It need not be whole.
    pub end: f64,
    /// Samples (or bins) per column.
    pub per_column: f64,
    /// Columns across the picture. For a sharp picture: one per device pixel.
    pub columns: usize,
}

impl View {
    /// The view of `length` samples that end at `end`.
    #[must_use]
    pub fn new(end: f64, length: f64, columns: usize) -> Self {
        let columns = columns.max(1);
        Self {
            end,
            per_column: (length / columns as f64).max(1e-6),
            columns,
        }
    }

    /// World position at the left edge.
    #[must_use]
    pub fn start(&self) -> f64 {
        self.end - self.per_column * self.columns as f64
    }

    /// The world index of the first column in a [`Trace`], [`PAD`] columns before the left edge.
    fn first(&self) -> i64 {
        (self.start() / self.per_column).floor() as i64 - PAD as i64
    }

    /// Where the left end of the first column is, in columns right of the left edge.
    pub(crate) fn origin(&self) -> f32 {
        (self.first() as f64 - self.start() / self.per_column) as f32
    }

    /// From one sample to the next, and where the first one is, in columns from the centre of the
    /// first column.
    pub(crate) fn stems(&self) -> [f32; 2] {
        let edge = self.first() as f64 * self.per_column;
        [
            self.per_column.recip() as f32,
            ((edge.ceil() - edge) / self.per_column - 0.5) as f32,
        ]
    }

    /// The world position in the middle of column `i` of a [`Trace`].
    #[must_use]
    pub fn at(&self, i: usize) -> f64 {
        ((self.first() + i as i64) as f64 + 0.5) * self.per_column
    }

    /// Columns in a [`Trace`] of this view.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.columns + 2 * PAD + 1
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.columns == 0
    }

    /// The world positions to read for `shape`, with what the edges need: `from..to`. `rate` is
    /// how many samples (or bins) make a second.
    #[must_use]
    pub fn reads(&self, shape: Shape, rate: f64) -> (u64, u64) {
        let base = TAPS as f64 + self.per_column * (PAD + 1) as f64;
        if shape == Shape::Wave {
            return (
                (self.start() - base).floor().max(0.0) as u64,
                (self.end + base).ceil().max(0.0) as u64,
            );
        }
        let plan = EnvelopePlan::new(self, rate);
        let left = base
            + ((plan.pad_left as f64 + 2.0) * plan.step_world)
                .max((plan.rms_near as f64 + 1.0) * self.per_column);
        let right = base
            + ((plan.pad_right as f64 + 2.0) * plan.step_world)
                .max((plan.rms_near as f64 + 1.0) * self.per_column);
        (
            (self.start() - left).floor().max(0.0) as u64,
            (self.end + right).ceil().max(0.0) as u64,
        )
    }
}

/// What a line does between two samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Join {
    /// The sound that they stand for.
    #[default]
    Curve,
    Straight,
    /// Each sample as a step.
    Steps,
}

/// A piece of sound: samples, or the ends of bins of them.
#[derive(Debug, Clone, Copy)]
pub struct Sound<'a> {
    lo: &'a [f32],
    hi: &'a [f32],
    start: u64,
    bin: f64,
    join: Join,
}

impl<'a> Sound<'a> {
    /// Samples, the first at world position `start`.
    #[must_use]
    pub const fn samples(samples: &'a [f32], start: u64) -> Self {
        Self {
            lo: samples,
            hi: samples,
            start,
            bin: 1.0,
            join: Join::Curve,
        }
    }

    /// The least and the greatest of every `bin` samples. World positions count bins.
    #[must_use]
    pub const fn bins(lo: &'a [f32], hi: &'a [f32], start: u64, bin: f64) -> Self {
        Self {
            lo,
            hi,
            start,
            bin,
            join: Join::Straight,
        }
    }

    /// How samples are joined where a picture is close enough to see it.
    #[must_use]
    pub const fn join(mut self, join: Join) -> Self {
        self.join = join;
        self
    }

    fn len(&self) -> usize {
        self.lo.len().min(self.hi.len())
    }

    /// `[low, high]` at a place in `0..len` that need not be whole.
    fn at(&self, at: f64, close: bool) -> [f32; 2] {
        if close && self.join == Join::Curve {
            let x = rebuilt(self.lo, at);
            return [x, x];
        }
        let at = if close && self.join == Join::Steps {
            at.round()
        } else {
            at
        };
        let i = at as usize;
        let part = (at - i as f64) as f32;
        [self.lo, self.hi].map(|s| {
            let a = finite(s[i]);
            let b = s.get(i + 1).map_or(a, |x| finite(*x));
            a + part * (b - a)
        })
    }
}

/// Scratch buffers reused across frames by [`Trace::shape`] to avoid per-frame allocations.
#[derive(Debug, Clone, Default)]
struct EnvelopeScratch {
    peak: Vec<f32>,
    valid: Vec<bool>,
    rms_pad: Vec<f32>,
    rms_valid: Vec<bool>,
    work_a: Vec<f32>,
    work_b: Vec<f32>,
    work_c: Vec<f32>,
    env_main: Vec<f32>,
    env_gate: Vec<f32>,
    prefix: Vec<f64>,
    prefix_count: Vec<u32>,
    deque: std::collections::VecDeque<usize>,
}

/// The columns of one sound in a [`View`], [`View::len`] of each.
#[derive(Debug, Default)]
pub struct Trace {
    /// The lower and the upper end. A column without sound has a lower end above its upper one.
    pub lo: Vec<f32>,
    pub hi: Vec<f32>,
    /// The effective value where many samples share a column, down to 0 where few do.
    pub rms: Vec<f32>,
    scratch: EnvelopeScratch,
}

impl Clone for Trace {
    fn clone(&self) -> Self {
        Self {
            lo: self.lo.clone(),
            hi: self.hi.clone(),
            rms: self.rms.clone(),
            scratch: EnvelopeScratch::default(),
        }
    }
}

impl PartialEq for Trace {
    fn eq(&self, other: &Self) -> bool {
        self.lo == other.lo && self.hi == other.hi && self.rms == other.rms
    }
}

/// The ends of a column without any sound.
pub(crate) const BLANK: [f32; 2] = [9.0, -9.0];

impl Trace {
    /// The picture of a wave that already is a row of `points`, from edge to edge, with straight
    /// lines between them.
    #[must_use]
    pub fn of_points(points: &[f32], columns: usize) -> (View, Self) {
        let length = points.len().saturating_sub(1).max(1) as f64;
        let (view, mut trace) = (View::new(length, length, columns), Self::default());
        trace.read(Sound::samples(points, 0).join(Join::Straight), &view);
        (view, trace)
    }

    /// [`Self::read`] for a `shape`. `rate` is how many samples (or bins) make a second.
    pub fn shape(&mut self, sound: Sound<'_>, view: &View, shape: Shape, rate: f64) {
        if shape == Shape::Wave {
            self.read(sound, view);
            return;
        }
        let plan = EnvelopePlan::new(view, rate);
        let count = view.len();
        let mut scratch = std::mem::take(&mut self.scratch);

        if plan.grid == GridMode::Direct {
            let pad_l = plan.pad_left.max(plan.rms_near);
            let pad_r = plan.pad_right.max(plan.rms_near);
            let total = pad_l + count + pad_r;
            let first = view.first() - pad_l as i64;
            extract_peaks_and_rms(
                sound,
                total,
                |col| (first + col as i64) as f64 * view.per_column,
                &mut scratch.peak,
                &mut scratch.valid,
                &mut scratch.rms_pad,
            );
            compute_gated_envelope(&plan, &mut scratch);
            settle_valid(
                &mut scratch.rms_pad,
                &scratch.valid,
                plan.rms_near,
                &mut scratch.prefix,
                &mut scratch.prefix_count,
            );

            for lane in [&mut self.lo, &mut self.hi, &mut self.rms] {
                lane.clear();
                lane.reserve(count);
            }
            for i in 0..count {
                let idx = pad_l + i;
                if !scratch.valid[idx] {
                    self.lo.push(BLANK[0]);
                    self.hi.push(BLANK[1]);
                    self.rms.push(0.0);
                    continue;
                }
                let hi = scratch.env_main[idx].max(scratch.peak[idx]);
                self.lo.push(if shape == Shape::Body { -hi } else { hi });
                self.hi.push(hi);
                self.rms.push(scratch.rms_pad[idx]);
            }
        } else {
            // World-snapped working grid: coarser at ultra-deep zoom (bounds O(1) cost), or finer
            // at wide zooms below `BRIDGE_S` (keeps `m >= 2` so 63 Hz / 31 Hz stay ripple-free).
            let view_first = view.first();
            let view_left = view_first as f64 * view.per_column;
            let view_right = (view_first + count as i64) as f64 * view.per_column;
            let grid_first =
                (view_left / plan.step_world).floor() as i64 - 1 - plan.pad_left as i64;
            let grid_end = (view_right / plan.step_world).ceil() as i64 + 1 + plan.pad_right as i64;
            let grid_len = (grid_end - grid_first).max(1) as usize;
            extract_peaks_and_rms(
                sound,
                grid_len,
                |cell| (grid_first + cell as i64) as f64 * plan.step_world,
                &mut scratch.peak,
                &mut scratch.valid,
                &mut scratch.work_c,
            );
            compute_gated_envelope(&plan, &mut scratch);

            let rms_pad = plan.rms_near;
            let rms_total = count + 2 * rms_pad;
            let rms_first = view_first - rms_pad as i64;
            extract_peaks_and_rms(
                sound,
                rms_total,
                |col| (rms_first + col as i64) as f64 * view.per_column,
                &mut scratch.work_a,
                &mut scratch.rms_valid,
                &mut scratch.rms_pad,
            );
            settle_valid(
                &mut scratch.rms_pad,
                &scratch.rms_valid,
                plan.rms_near,
                &mut scratch.prefix,
                &mut scratch.prefix_count,
            );

            for lane in [&mut self.lo, &mut self.hi, &mut self.rms] {
                lane.clear();
                lane.reserve(count);
            }
            let last_cell = grid_len - 1;
            for i in 0..count {
                let r_idx = rms_pad + i;
                if !scratch.rms_valid[r_idx] {
                    self.lo.push(BLANK[0]);
                    self.hi.push(BLANK[1]);
                    self.rms.push(0.0);
                    continue;
                }
                let sampled = match plan.grid {
                    GridMode::Coarser => {
                        let center_world = ((view_first + i as i64) as f64 + 0.5) * view.per_column;
                        let pos = (center_world / plan.step_world - grid_first as f64 - 0.5)
                            .clamp(0.0, last_cell as f64);
                        let c0 = pos.floor() as usize;
                        let c1 = (c0 + 1).min(last_cell);
                        let t = (pos - c0 as f64) as f32;
                        scratch.env_main[c0] + t * (scratch.env_main[c1] - scratch.env_main[c0])
                    }
                    GridMode::Finer => {
                        let col_left = (view_first + i as i64) as f64 * view.per_column;
                        let col_right = (view_first + i as i64 + 1) as f64 * view.per_column;
                        let k0 = ((col_left / plan.step_world).floor() as i64 - grid_first)
                            .clamp(0, last_cell as i64) as usize;
                        let k1 = ((col_right / plan.step_world).ceil() as i64 - grid_first)
                            .clamp((k0 + 1) as i64, grid_len as i64)
                            as usize;
                        scratch.env_main[k0..k1]
                            .iter()
                            .copied()
                            .fold(0.0_f32, f32::max)
                    }
                    GridMode::Direct => unreachable!(),
                };
                let hi = sampled.max(scratch.work_a[r_idx]);
                self.lo.push(if shape == Shape::Body { -hi } else { hi });
                self.hi.push(hi);
                self.rms.push(scratch.rms_pad[r_idx]);
            }
        }

        self.scratch = scratch;
    }

    /// Reduces `sound` to the columns of `view`. Takes the place of what was there, and
    /// allocates only when it grows.
    pub fn read(&mut self, sound: Sound<'_>, view: &View) {
        let first = view.first();
        self.read_by(sound, view, |column| {
            (first + column as i64) as f64 * view.per_column
        });
    }

    /// [`Self::read`] with time that need not run evenly: `edge` gives the world position where a
    /// column `0..=view.len()` starts. The left edge of the picture is [`PAD`] columns in when
    /// `view` starts at 0.
    pub fn read_by(&mut self, sound: Sound<'_>, view: &View, edge: impl Fn(usize) -> f64) {
        for lane in [&mut self.lo, &mut self.hi, &mut self.rms] {
            lane.clear();
            lane.reserve(view.len());
        }
        let len = sound.len();
        let raw = sound.bin <= 1.0;
        let place = |column: usize| edge(column) - sound.start as f64;
        let mut to = place(0);
        for column in 0..view.len() {
            let from = to;
            to = place(column + 1);
            let per = to - from;
            let rebuild = raw && per < REBUILD_BELOW;
            let crowded = ((per * sound.bin - 4.0) / 28.0).clamp(0.0, 1.0) as f32;
            if len == 0 || to <= 0.0 || from > (len - 1) as f64 {
                self.lo.push(BLANK[0]);
                self.hi.push(BLANK[1]);
                self.rms.push(0.0);
                continue;
            }
            let centre = (0.5 * (from + to)).clamp(0.0, (len - 1) as f64);
            let [mut lo, mut hi] = sound.at(centre, rebuild);
            let first = from.max(0.0).ceil() as usize;
            // Columns closer than samples follow the curve itself.
            let last = if raw && per < 1.0 {
                first
            } else {
                (to.max(0.0).ceil() as usize).min(len)
            };
            let mut power = 0.0_f32;
            for i in first..last {
                let (a, b) = (finite(sound.lo[i]), finite(sound.hi[i]));
                let (before, after) = (i.saturating_sub(1), (i + 1).min(len - 1));
                if b >= sound.hi[before] && b >= sound.hi[after] {
                    hi = hi.max(b);
                }
                if a <= sound.lo[before] && a <= sound.lo[after] {
                    lo = lo.min(a);
                }
                let (middle, swing) = (0.5 * (a + b), 0.5 * (b - a));
                power += middle * middle + 0.5 * swing * swing;
            }
            let many = last.saturating_sub(first).max(1) as f32;
            self.lo.push(lo);
            self.hi.push(hi);
            self.rms.push(crowded * (power / many).sqrt());
        }
    }

    /// Multiplies each column by `gain` of how loud it is up to `near` columns away. So a picture
    /// can have a scale in decibels and still show the form of each wave.
    pub fn scale(&mut self, near: usize, gain: impl Fn(f32) -> f32) {
        let loud = self.lo.iter().zip(&self.hi);
        let loud = loud.map(|(lo, hi)| {
            if lo <= hi {
                lo.abs().max(hi.abs())
            } else {
                0.0
            }
        });
        for (i, loud) in loudness(loud.collect(), near).into_iter().enumerate() {
            if self.lo[i] <= self.hi[i] {
                let by = gain(loud);
                self.lo[i] *= by;
                self.hi[i] *= by;
                self.rms[i] *= by;
            }
        }
    }

    /// The loudest value.
    #[must_use]
    pub fn peak(&self) -> f32 {
        (self.lo.iter().zip(&self.hi))
            .filter(|(lo, hi)| lo <= hi)
            .fold(0.0, |loud, (lo, hi)| loud.max(lo.abs()).max(hi.abs()))
    }
}

/// [`Trace::scale`] for samples, before a close picture of them is read: what is outside the
/// picture counts too, so it does not change while the picture moves.
pub fn scale_samples(samples: &mut [f32], near: usize, gain: impl Fn(f32) -> f32) {
    let loud = samples.iter().map(|x| finite(*x).abs()).collect();
    for (x, loud) in samples.iter_mut().zip(loudness(loud, near)) {
        *x = finite(*x) * gain(loud);
    }
}

/// The greatest of `loud` up to `near` away, made smooth, and never less than the value itself.
fn loudness(loud: Vec<f32>, near: usize) -> Vec<f32> {
    // The places of values that are still the greatest of what follows them, greatest first.
    let mut best = std::collections::VecDeque::new();
    let mut next = 0;
    let mut sums = Vec::with_capacity(loud.len() + 1);
    let mut sum = 0.0_f64;
    sums.push(sum);
    for i in 0..loud.len() {
        while next < loud.len() && next <= i + near {
            while best.back().is_some_and(|b| loud[*b] <= loud[next]) {
                best.pop_back();
            }
            best.push_back(next);
            next += 1;
        }
        while best.front().is_some_and(|b| *b + near < i) {
            best.pop_front();
        }
        sum += best.front().map_or(0.0, |b| f64::from(loud[*b]));
        sums.push(sum);
    }
    let soft = near / 4;
    let around = |i: usize| (i.saturating_sub(soft), (i + soft + 1).min(loud.len()));
    (loud.iter().enumerate())
        .map(|(i, own)| {
            let (from, to) = around(i);
            (((sums[to] - sums[from]) / (to - from) as f64) as f32).max(*own)
        })
        .collect()
}

/// How the envelope working grid relates to the view's columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GridMode {
    /// Working cells match the view's columns 1:1 (normal zoom and wide `col_s >= BRIDGE_S`).
    Direct,
    /// Coarser world-snapped grid at ultra-deep zoom (`col_s < ENVELOPE_RADIUS_S / 512`).
    Coarser,
    /// Finer world-snapped grid at wide zoom below `BRIDGE_S` (`step_s <= ENVELOPE_RADIUS_S / 3`).
    Finer,
}

/// Exact finite-support envelope geometry shared between [`View::reads`] and [`Trace::shape`].
#[derive(Debug, Clone, Copy)]
struct EnvelopePlan {
    step_world: f64,
    grid: GridMode,
    m: usize,
    frac_m: f32,
    a: usize,
    frac_a: f32,
    gate_left: usize,
    pad_left: usize,
    pad_right: usize,
    rms_near: usize,
}

impl EnvelopePlan {
    fn new(view: &View, rate: f64) -> Self {
        if !rate.is_finite()
            || rate <= 0.0
            || !view.per_column.is_finite()
            || view.per_column <= 0.0
        {
            return Self {
                step_world: view.per_column.max(1e-6),
                grid: GridMode::Direct,
                m: 0,
                frac_m: 0.0,
                a: 0,
                frac_a: 0.0,
                gate_left: 0,
                pad_left: 0,
                pad_right: 0,
                rms_near: 0,
            };
        }
        let col_s = view.per_column / rate;
        let min_step_s = ENVELOPE_RADIUS_S / MAX_ENVELOPE_RADIUS_CELLS;
        let max_step_s = ENVELOPE_RADIUS_S / MIN_ENVELOPE_RADIUS_CELLS;
        let (grid, step_s, step_world) = if col_s >= BRIDGE_S {
            (GridMode::Direct, col_s, view.per_column)
        } else if col_s < min_step_s {
            (GridMode::Coarser, min_step_s, min_step_s * rate)
        } else if col_s > max_step_s {
            (GridMode::Finer, max_step_s, max_step_s * rate)
        } else {
            (GridMode::Direct, col_s, view.per_column)
        };
        let rem_s = if col_s >= BRIDGE_S {
            0.0
        } else {
            (ENVELOPE_RADIUS_S - 0.5 * step_s).max(0.0)
        };
        let r_cells = rem_s / step_s;
        let m = r_cells.floor() as usize;
        let frac_m = (r_cells - m as f64) as f32;
        let m_hi = m + usize::from(frac_m > 0.0);

        let att_s = ATTACK_RADIUS_S.min(rem_s);
        let att_cells = att_s / step_s;
        let a = att_cells.floor() as usize;
        let frac_a = (att_cells - a as f64) as f32;
        let a_hi = a + usize::from(frac_a > 0.0);

        let gate_left = 2 * m_hi;
        let pad_left = gate_left.max(a_hi) + a_hi;
        let pad_right = 2 * m_hi;
        // Bound `rms_near` cleanly while keeping high sample rates (>= 384 kHz) settled smoothly.
        let rms_near = if col_s >= BRIDGE_S {
            0
        } else {
            (ENVELOPE_RADIUS_S / col_s)
                .ceil()
                .min(MAX_ENVELOPE_RADIUS_CELLS) as usize
        };
        Self {
            step_world,
            grid,
            m,
            frac_m,
            a,
            frac_a,
            gate_left,
            pad_left,
            pad_right,
            rms_near,
        }
    }
}

/// Extracts per-cell true peak magnitude, validity mask, and raw RMS in one pass over `sound`.
fn extract_peaks_and_rms(
    sound: Sound<'_>,
    cells: usize,
    edge: impl Fn(usize) -> f64,
    peak: &mut Vec<f32>,
    valid: &mut Vec<bool>,
    rms: &mut Vec<f32>,
) {
    peak.clear();
    peak.reserve(cells);
    valid.clear();
    valid.reserve(cells);
    rms.clear();
    rms.reserve(cells);

    let len = sound.len();
    let raw = sound.bin <= 1.0;
    let place = |cell: usize| edge(cell) - sound.start as f64;
    let mut to = place(0);
    for cell in 0..cells {
        let from = to;
        to = place(cell + 1);
        let per = to - from;
        if len == 0 || to <= 0.0 || from > (len - 1) as f64 {
            peak.push(0.0);
            valid.push(false);
            rms.push(0.0);
            continue;
        }
        let rebuild = raw && per < REBUILD_BELOW;
        let crowded = ((per * sound.bin - 4.0) / 28.0).clamp(0.0, 1.0) as f32;
        let centre = (0.5 * (from + to)).clamp(0.0, (len - 1) as f64);
        let [mut lo, mut hi] = sound.at(centre, rebuild);
        let first = from.max(0.0).ceil() as usize;
        let last = (to.max(0.0).ceil() as usize).min(len);
        let mut power = 0.0_f32;
        for i in first..last {
            let (a, b) = (finite(sound.lo[i]), finite(sound.hi[i]));
            lo = lo.min(a);
            hi = hi.max(b);
            let (middle, swing) = (0.5 * (a + b), 0.5 * (b - a));
            power += middle * middle + 0.5 * swing * swing;
        }
        let many = last.saturating_sub(first).max(1) as f32;
        peak.push(lo.abs().max(hi.abs()));
        valid.push(true);
        rms.push(crowded * (power / many).sqrt());
    }
}

/// Computes the shift-invariant, peak-preserving gated `C^2` B-spline envelope from `scratch.peak`
/// into `scratch.env_main`.
fn compute_gated_envelope(plan: &EnvelopePlan, s: &mut EnvelopeScratch) {
    let n = s.peak.len();
    s.env_main.resize(n, 0.0);
    if n == 0 || (plan.m == 0 && plan.frac_m == 0.0) {
        s.env_main.copy_from_slice(&s.peak);
        return;
    }

    // Main symmetric envelope: convex blend of integer-split B-spline envelopes E(M) and E(M + 1).
    symmetric_bspline_envelope(
        &s.peak,
        plan.m,
        &mut s.work_a,
        &mut s.work_b,
        &mut s.env_main,
        &mut s.prefix,
        &mut s.deque,
    );
    if plan.frac_m > 0.0 {
        symmetric_bspline_envelope(
            &s.peak,
            plan.m + 1,
            &mut s.work_a,
            &mut s.work_b,
            &mut s.work_c,
            &mut s.prefix,
            &mut s.deque,
        );
        let f = plan.frac_m;
        for (dst, &hi) in s.env_main.iter_mut().zip(&s.work_c) {
            *dst += f * (hi - *dst);
        }
    }

    // Finite-support fast-attack gate: prevents pre-smearing before sharp transients/onsets
    // while staying above steady low-frequency audio via `plan.gate_left`.
    s.env_gate.resize(n, 0.0);
    attack_gate_envelope(
        &s.peak,
        plan.gate_left,
        plan.a,
        &mut s.work_a,
        &mut s.work_b,
        &mut s.env_gate,
        &mut s.prefix,
        &mut s.deque,
    );
    if plan.frac_a > 0.0 {
        attack_gate_envelope(
            &s.peak,
            plan.gate_left,
            plan.a + 1,
            &mut s.work_a,
            &mut s.work_b,
            &mut s.work_c,
            &mut s.prefix,
            &mut s.deque,
        );
        let f = plan.frac_a;
        for (dst, &hi) in s.env_gate.iter_mut().zip(&s.work_c) {
            *dst += f * (hi - *dst);
        }
    }

    for (dst, &gate) in s.env_main.iter_mut().zip(&s.env_gate) {
        *dst = dst.min(gate);
    }
}

/// `E(m) = smooth3_int(sliding_max(peak, m, m), m)`, exact support `m` so `E(m)[i] >= peak[i]`.
fn symmetric_bspline_envelope(
    peak: &[f32],
    m: usize,
    dilated: &mut Vec<f32>,
    tmp: &mut Vec<f32>,
    out: &mut Vec<f32>,
    prefix: &mut Vec<f64>,
    deque: &mut std::collections::VecDeque<usize>,
) {
    if m == 0 {
        out.resize(peak.len(), 0.0);
        out.copy_from_slice(peak);
        return;
    }
    sliding_max_asym(peak, m, m, dilated, deque);
    smooth3_int(dilated, m, tmp, out, prefix);
}

/// `G(a) = smooth3_int(sliding_max_asym(peak, gate_left.max(a), a), a)`.
/// Keeping `gate_left` active even when `a == 0` preserves steady low-frequency hold at wide zoom.
#[allow(
    clippy::too_many_arguments,
    reason = "reuses preallocated scratch buffers"
)]
fn attack_gate_envelope(
    peak: &[f32],
    gate_left: usize,
    a: usize,
    dilated: &mut Vec<f32>,
    tmp: &mut Vec<f32>,
    out: &mut Vec<f32>,
    prefix: &mut Vec<f64>,
    deque: &mut std::collections::VecDeque<usize>,
) {
    sliding_max_asym(peak, gate_left.max(a), a, dilated, deque);
    if a == 0 {
        out.resize(dilated.len(), 0.0);
        out.copy_from_slice(dilated);
        return;
    }
    smooth3_int(dilated, a, tmp, out, prefix);
}

/// Exact `O(N)` asymmetric sliding maximum over `[i - left, i + right]` via monotonic deque.
fn sliding_max_asym(
    src: &[f32],
    left: usize,
    right: usize,
    dst: &mut Vec<f32>,
    deque: &mut std::collections::VecDeque<usize>,
) {
    let n = src.len();
    dst.resize(n, 0.0);
    if n == 0 || (left == 0 && right == 0) {
        dst.copy_from_slice(src);
        return;
    }
    deque.clear();
    let mut next = 0;
    for (i, slot) in dst.iter_mut().enumerate() {
        let hi = (i + right).min(n - 1);
        while next <= hi {
            let v = src[next];
            while deque.back().is_some_and(|&j| src[j] <= v) {
                deque.pop_back();
            }
            deque.push_back(next);
            next += 1;
        }
        let lo = i.saturating_sub(left);
        while deque.front().is_some_and(|&j| j < lo) {
            deque.pop_front();
        }
        *slot = deque.front().map_or(0.0, |&j| src[j]);
    }
}

/// Three cascaded centered integer boxcar passes whose radii sum to exactly `m` (`r1 + r2 + r3 == m`).
fn smooth3_int(
    src: &[f32],
    m: usize,
    tmp: &mut Vec<f32>,
    out: &mut Vec<f32>,
    prefix: &mut Vec<f64>,
) {
    let r1 = m / 3;
    let r2 = (m + 1) / 3;
    let r3 = m.div_ceil(3);
    boxcar_int(src, r1, out, prefix);
    boxcar_int(out, r2, tmp, prefix);
    boxcar_int(tmp, r3, out, prefix);
}

/// Exact `O(N)` centered moving average over `[i - r, i + r]` via `f64` prefix sums.
fn boxcar_int(src: &[f32], r: usize, dst: &mut Vec<f32>, prefix: &mut Vec<f64>) {
    let n = src.len();
    dst.resize(n, 0.0);
    if n == 0 || r == 0 {
        dst.copy_from_slice(src);
        return;
    }
    prefix.clear();
    prefix.reserve(n + 1);
    let mut sum = 0.0_f64;
    prefix.push(sum);
    for &x in src {
        sum += f64::from(x);
        prefix.push(sum);
    }
    for (i, slot) in dst.iter_mut().enumerate() {
        let a = i.saturating_sub(r);
        let b = (i + r + 1).min(n);
        *slot = ((prefix[b] - prefix[a]) / (b - a) as f64) as f32;
    }
}

/// The effective value over `near` valid columns to each side, so that it does not follow single
/// cycles or droop next to blank columns.
fn settle_valid(
    rms: &mut [f32],
    valid: &[bool],
    near: usize,
    sums: &mut Vec<f64>,
    counts: &mut Vec<u32>,
) {
    let n = rms.len();
    if n == 0 || near == 0 {
        return;
    }
    sums.clear();
    sums.reserve(n + 1);
    counts.clear();
    counts.reserve(n + 1);
    let mut sum = 0.0_f64;
    let mut count = 0_u32;
    sums.push(sum);
    counts.push(count);
    for (&x, &v) in rms.iter().zip(valid) {
        if v {
            sum += f64::from(x) * f64::from(x);
            count += 1;
        }
        sums.push(sum);
        counts.push(count);
    }
    for (i, x) in rms.iter_mut().enumerate() {
        if !valid[i] {
            *x = 0.0;
            continue;
        }
        let (from, to) = (i.saturating_sub(near), (i + near + 1).min(n));
        let denom = counts[to].saturating_sub(counts[from]).max(1);
        *x = ((sums[to] - sums[from]) / f64::from(denom)).max(0.0).sqrt() as f32;
    }
}

fn finite(x: f32) -> f32 {
    if x.is_finite() { x } else { 0.0 }
}

/// The sound between two samples, from [`TAPS`] on each side (a sinc in a Kaiser window).
fn rebuilt(samples: &[f32], at: f64) -> f32 {
    static KERNEL: OnceLock<Vec<[f32; 2 * TAPS]>> = OnceLock::new();
    let kernel = KERNEL.get_or_init(|| {
        let sinc = |x: f64| {
            let x = std::f64::consts::PI * x;
            if x.abs() < 1e-9 { 1.0 } else { x.sin() / x }
        };
        // The Bessel function of the window, by its series.
        let bessel = |x: f64| {
            (1..24).fold((1.0, 1.0), |(sum, term), k| {
                let term = term * (0.5 * x / f64::from(k)).powi(2);
                (sum + term, term)
            })
        };
        (0..=PHASES)
            .map(|phase| {
                let part = phase as f64 / PHASES as f64;
                let tap = |i: usize| {
                    let x = i as f64 - (TAPS - 1) as f64 - part;
                    let across = (1.0 - (x / TAPS as f64).powi(2)).max(0.0).sqrt();
                    sinc(x) * bessel(6.0 * across).0
                };
                let taps: [f64; 2 * TAPS] = std::array::from_fn(tap);
                let sum: f64 = taps.iter().sum();
                taps.map(|x| (x / sum) as f32)
            })
            .collect()
    });
    let i = at.floor();
    let place = (at - i) * PHASES as f64;
    let phase = (place as usize).min(PHASES - 1);
    let part = (place - phase as f64) as f32;
    let (a, b) = (&kernel[phase], &kernel[phase + 1]);
    let last = samples.len() as i64 - 1;
    (0..2 * TAPS)
        .map(|tap| {
            let from = (i as i64 + tap as i64 + 1 - TAPS as i64).clamp(0, last);
            finite(samples[from as usize]) * (a[tap] + part * (b[tap] - a[tap]))
        })
        .sum()
}

/// A right edge that runs evenly while sound arrives in blocks.
///
/// The audio thread writes a block at a time, so the newest position jumps. This one moves by the
/// time between frames, as close behind as the blocks allow, and corrects itself too slowly to be
/// seen.
#[derive(Debug, Clone, Copy, Default)]
pub struct Playhead {
    at: f64,
    /// The least it lately was behind: what it can catch up without running into the end.
    spare: f64,
}

impl Playhead {
    /// The position to show now: `written` is the newest one, `rate` how many pass in a second,
    /// `time` the seconds since the last call. It stops on `written` when no more sound comes.
    pub fn advance(&mut self, written: u64, rate: f64, time: f64) -> f64 {
        let newest = written as f64;
        let next = self.at + rate * time;
        let gap = newest - next;
        let lost = self.at <= 0.0 || self.at > newest || gap > 0.25 * rate;
        if lost || gap <= 0.0 {
            *self = Self {
                at: newest,
                spare: 0.0,
            };
            return newest;
        }
        self.spare = gap.min(self.spare + 0.01 * rate * time);
        let caught = self.spare * time.min(1.0);
        self.spare -= caught;
        self.at = next + caught;
        self.at
    }

    /// Whether it still has to move to get to `written`.
    #[must_use]
    pub fn moving(&self, written: u64) -> bool {
        self.at < written as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wave(len: usize, cycle: f64) -> Vec<f32> {
        (0..len)
            .map(|i| (std::f64::consts::TAU * i as f64 / cycle).sin() as f32)
            .collect()
    }

    fn read(samples: &[f32], view: &View) -> Trace {
        let mut trace = Trace::default();
        trace.read(Sound::samples(samples, 0), view);
        trace
    }

    #[test]
    fn samples_join_as_asked() {
        let sound = wave(64, 16.0);
        let view = View::new(48.0, 32.0, 640);
        let read = |join| {
            let mut trace = Trace::default();
            trace.read(Sound::samples(&sound, 0).join(join), &view);
            trace
        };
        let [curve, straight, steps] = [Join::Curve, Join::Straight, Join::Steps].map(read);
        let levels = |trace: &Trace| trace.hi.windows(2).filter(|x| x[0] != x[1]).count();
        assert!(levels(&steps) <= 33 && levels(&straight) > 500);
        // Where a sample is, they all go through it.
        let [apart, first] = view.stems();
        let peak = |trace: &Trace| {
            let at = |k: f32| trace.hi[(first + k * apart).round() as usize];
            [0.0, 1.0, 7.0].map(at)
        };
        for (k, value) in peak(&curve).into_iter().enumerate() {
            let sample = sound[16 + [0, 1, 7][k]];
            let near = 0.6 * std::f32::consts::TAU / 16.0 / apart;
            for other in [value, peak(&straight)[k], peak(&steps)[k]] {
                assert!((other - sample).abs() <= near, "{other} for {sample}");
            }
        }
    }

    #[test]
    fn a_scale_keeps_the_form_of_a_wave() {
        let sound = wave(4_096, 256.0);
        let view = View::new(3_000.0, 1_024.0, 512);
        let plain = read(&sound, &view);
        let mut scaled = plain.clone();
        // A window of half a cycle always has a peak in it.
        scaled.scale(64, |loud| loud.sqrt() / loud.max(1e-6) * 0.5);
        for (a, b) in plain.hi.iter().zip(&scaled.hi) {
            assert!((0.5 * a - b).abs() < 0.01, "{a} {b}");
        }
    }

    #[test]
    fn no_zoom_loses_a_peak() {
        let mut sound = vec![0.0_f32; 60_000];
        sound[31_234] = 0.9;
        sound[40_321] = -0.8;
        for length in [40_000.0, 25_000.0, 12_345.6] {
            let trace = read(&sound, &View::new(42_000.0, length, 700));
            let hi = trace.hi.iter().copied().fold(-9.0, f32::max);
            let lo = trace.lo.iter().copied().fold(9.0, f32::min);
            assert!((hi - 0.9).abs() < 1e-6, "{length}: {hi}");
            assert!((lo + 0.8).abs() < 1e-6, "{length}: {lo}");
        }
    }

    #[test]
    fn a_column_does_not_change_while_it_scrolls() {
        let sound = wave(50_000, 61.7);
        for per in [0.3, 1.7, 9.25, 41.0] {
            let view = |end: f64| View {
                end,
                per_column: per,
                columns: 300,
            };
            let (a, b) = (view(30_000.0), view(30_000.0 + 7.4 * per));
            let (one, two) = (read(&sound, &a), read(&sound, &b));
            let shift = (b.first() - a.first()) as usize;
            assert!(shift == 7 || shift == 8);
            for i in shift..a.len() {
                assert_eq!(one.hi[i].to_bits(), two.hi[i - shift].to_bits(), "{per}");
                assert_eq!(one.lo[i].to_bits(), two.lo[i - shift].to_bits(), "{per}");
            }
        }
    }

    #[test]
    fn a_slow_wave_is_a_line_and_a_fast_one_an_envelope() {
        let view = View::new(40_000.0, 16_000.0, 800);
        let slow = read(&wave(50_000, 8_000.0), &view);
        let thick = slow.lo.iter().zip(&slow.hi).map(|(lo, hi)| hi - lo);
        assert!(thick.fold(0.0, f32::max) < 1e-3);
        let fast = read(&wave(50_000, 7.3), &view);
        assert!(fast.lo.iter().zip(&fast.hi).all(|(lo, hi)| hi - lo > 1.8));
    }

    #[test]
    fn deep_zoom_rebuilds_the_wave_between_samples() {
        let cycle = 5.3;
        let view = View::new(1_040.0, 40.0, 900);
        let trace = read(&wave(3_000, cycle), &view);
        for (i, x) in trace.hi.iter().enumerate() {
            let at = ((view.first() + i as i64) as f64 + 0.5) * view.per_column;
            let want = (std::f64::consts::TAU * at / cycle).sin() as f32;
            assert!((x - want).abs() < 0.01, "{at}: {x} is not {want}");
        }
    }

    #[test]
    fn a_level_covers_the_sound_without_a_dip_and_stays_while_it_scrolls() {
        // A low note with hiss on it, louder above the centre than below, from silence.
        let (rate, start) = (48_000.0, 10_000);
        let sound: Vec<f32> = (0..60_000)
            .map(|i| {
                let turn = std::f64::consts::TAU * f64::from(i) / rate;
                let hiss = 0.05 * (turn * 9_371.0).sin();
                let wave = (0.6 * (turn * 80.0).sin() + 0.1 + hiss) as f32;
                if i < start { 0.0 } else { wave }
            })
            .collect();
        let read = |end: f64, per_column: f64, shape: Shape| {
            let view = View {
                end,
                per_column,
                columns: 400,
            };
            let (from, to) = view.reads(shape, rate);
            let part = &sound[from as usize..(to as usize).min(sound.len())];
            let mut trace = Trace::default();
            trace.shape(Sound::samples(part, from), &view, shape, rate);
            (view, trace)
        };
        for per in [2.5, 20.0] {
            let (view, level) = read(50_000.0, per, Shape::Level);
            let (_, wave) = read(50_000.0, per, Shape::Wave);
            for i in 0..view.len() {
                let loud = wave.lo[i].abs().max(wave.hi[i].abs());
                // The wave is rebuilt between samples, where hiss can be a little higher.
                assert!(level.hi[i] >= loud - 0.01, "{per}: below the sound");
                assert!(level.hi[i] > 0.65, "{per}: a dip to {}", level.hi[i]);
            }
            let (later, moved) = read(50_000.0 + 7.0 * per, per, Shape::Level);
            let shift = (later.first() - view.first()) as usize;
            for i in shift..view.len() - 1 {
                assert!((level.hi[i] - moved.hi[i - shift]).abs() < 0.01, "{per}");
            }
        }
        // The start of the note is where it was.
        let (view, body) = read(start as f64 + 2_000.0, 10.0, Shape::Body);
        let loud = body.hi.iter().position(|x| *x > 0.1).unwrap();
        let at = (view.first() + loud as i64) as f64 * view.per_column;
        assert!((at - start as f64).abs() < 60.0, "starts at {at}");
        assert!(body.lo.iter().zip(&body.hi).all(|(lo, hi)| *lo == -hi));
    }

    #[test]
    fn places_without_sound_stay_blank() {
        let trace = read(&wave(100, 20.0), &View::new(150.0, 200.0, 200));
        let blank = |i: usize| trace.lo[i] > trace.hi[i];
        assert!(blank(0) && !blank(PAD + 60) && blank(trace.lo.len() - 1));
        assert!(trace.peak() <= 1.0);
        assert!(read(&[f32::NAN; 64], &View::new(64.0, 64.0, 64)).peak() < 1e-6);
    }

    #[test]
    fn the_playhead_runs_evenly_over_blocks_and_ends_on_the_last_sample() {
        let (rate, time) = (48_000.0, 1.0 / 60.0);
        let mut head = Playhead::default();
        let block = |now: f64, size: f64| ((now * rate / size).floor() * size) as u64 + 48_000;
        let mut last = head.advance(block(0.0, 1024.0), rate, time);
        let mut steps = Vec::new();
        for frame in 1..600 {
            let at = head.advance(block(f64::from(frame) * time, 1024.0), rate, time);
            steps.push(at - last);
            last = at;
        }
        for step in &steps[300..] {
            assert!((step / (rate * time) - 1.0).abs() < 0.1, "{step}");
        }
        let end = block(10.0, 1024.0);
        for _ in 0..120 {
            head.advance(end, rate, time);
        }
        assert!(!head.moving(end));
    }

    #[test]
    fn envelope_preserves_peaks_smoothness_blanks_and_zoom_continuity() {
        let rate = 48_000.0;
        // 2.0 s signal: 0.2 s silence, 0.8 s decaying broadband modulation, 1.0 s 63 Hz asym + 31 Hz sym.
        let mut sound = vec![0.0_f32; (2.0 * rate) as usize];
        for (i, slot) in sound.iter_mut().enumerate() {
            let t = i as f64 / rate;
            if t < 0.2 {
                continue;
            }
            if t < 1.0 {
                let dt = t - 0.2;
                let env = (0.35
                    + 0.2 * (std::f64::consts::TAU * 14.0 * dt).sin()
                    + 0.4 * (-dt / 0.06).exp()) as f32;
                let carrier = (0.6 * (std::f64::consts::TAU * 90.0 * t).sin()
                    + 0.3 * (std::f64::consts::TAU * 310.0 * t).sin()
                    + 0.1 * (std::f64::consts::TAU * 1_100.0 * t).sin())
                    as f32;
                *slot = env * carrier;
            } else {
                let turn = std::f64::consts::TAU * t;
                *slot = (0.6 * (turn * 63.0).sin() + 0.1) as f32;
            }
        }
        let global_peak = sound.iter().map(|x| x.abs()).fold(0.0_f32, f32::max);

        let eval = |end_s: f64, win_s: f64, cols: usize, shape: Shape| {
            let view = View::new(end_s * rate, win_s * rate, cols);
            let (from, to) = view.reads(shape, rate);
            let slice = &sound[(from as usize).min(sound.len())..(to as usize).min(sound.len())];
            let mut trace = Trace::default();
            trace.shape(Sound::samples(slice, from), &view, shape, rate);
            let mut wave = Trace::default();
            wave.read(Sound::samples(slice, from), &view);
            (view, trace, wave)
        };

        // Cover ultra-deep (coarser grid: 5 ms, 14 ms), medium (50 ms, 250 ms, 500 ms), and wide (1.6 s) zooms.
        for win_s in [0.005, 0.014, 0.05, 0.25, 0.5, 1.6] {
            for shape in [Shape::Level, Shape::Body] {
                let (view, env, wave) = eval(0.95, win_s, 1000, shape);
                assert_eq!(env.lo.len(), view.len());
                assert_eq!(env.hi.len(), view.len());
                assert_eq!(env.rms.len(), view.len());
                assert!(env.peak() <= global_peak + 1e-4, "{win_s}s {shape:?}");
                for i in 0..view.len() {
                    let valid = wave.lo[i] <= wave.hi[i];
                    if !valid {
                        assert!(env.lo[i] > env.hi[i], "blank lost at {win_s}s col {i}");
                        continue;
                    }
                    let w_peak = wave.lo[i].abs().max(wave.hi[i].abs());
                    assert!(
                        env.hi[i] >= w_peak - 1e-4,
                        "{win_s}s {shape:?} col {i}: env {} < wave {w_peak}",
                        env.hi[i]
                    );
                    if shape == Shape::Level {
                        assert_eq!(env.lo[i], env.hi[i], "Level must keep lo == hi");
                    } else {
                        assert_eq!(env.lo[i], -env.hi[i], "Body must keep lo == -hi");
                    }
                }
            }
        }

        // 63 Hz asymmetric holds without dipping across narrow AND wide zooms (BRIDGE_S = 16 ms).
        // The 63 Hz section spans t in [1.0, 2.0], so keep `end - win - PAD * col_s >= 1.05`.
        for (win_s, cols) in [(0.5, 800), (0.8, 100), (0.8, 80), (0.72, 60)] {
            let (_, asym, _) = eval(1.9, win_s, cols, Shape::Level);
            assert!(
                asym.hi.iter().all(|&v| v > 0.68),
                "63 Hz asymmetric dipped at win={win_s}s cols={cols} to {}",
                asym.hi.iter().copied().fold(f32::INFINITY, f32::min)
            );
        }

        // Single-sample impulse peak must never be lost at sub-sample zoom (`per < 1.0`).
        let mut spike = vec![0.0_f32; 4_096];
        spike[2_000] = 1.0;
        for per in [0.48, 0.74, 0.912, 0.99] {
            let v = View {
                end: 2_200.0,
                per_column: per,
                columns: 400,
            };
            let (from, to) = v.reads(Shape::Level, rate);
            let slice = &spike[(from as usize).min(spike.len())..(to as usize).min(spike.len())];
            let mut t = Trace::default();
            t.shape(Sound::samples(slice, from), &v, Shape::Level, rate);
            assert!(
                (t.peak() - 1.0).abs() < 1e-4,
                "impulse peak lost at per={per}: got {}",
                t.peak()
            );
        }

        // `Sound::bins` (e.g. 0.25 ms macro bins) works seamlessly across normal and deep zooms.
        let bin = 12usize;
        let (lo_b, hi_b): (Vec<f32>, Vec<f32>) = sound
            .chunks(bin)
            .map(|c| {
                (
                    c.iter().copied().fold(f32::INFINITY, f32::min),
                    c.iter().copied().fold(f32::NEG_INFINITY, f32::max),
                )
            })
            .unzip();
        let bin_rate = rate / bin as f64;
        for (win_s, cols) in [(0.014, 1000), (0.5, 800), (0.8, 100), (0.72, 60)] {
            let v = View::new(1.9 * bin_rate, win_s * bin_rate, cols);
            let (from, to) = v.reads(Shape::Body, bin_rate);
            let s0 = (from as usize).min(lo_b.len());
            let s1 = (to as usize).min(lo_b.len());
            let mut t = Trace::default();
            t.shape(
                Sound::bins(&lo_b[s0..s1], &hi_b[s0..s1], from, bin as f64),
                &v,
                Shape::Body,
                bin_rate,
            );
            assert!(
                t.hi.iter().all(|&x| x > 0.68),
                "Sound::bins 63 Hz dipped at win={win_s}s cols={cols}"
            );
            assert!(t.lo.iter().zip(&t.hi).all(|(lo, hi)| *lo == -hi));
        }

        // Exact shift invariance under scrolling at normal (400 ms), coarser (10 ms), and finer (8 ms/col) zooms.
        for (win_s, cols) in [(0.010, 800), (0.400, 800), (1.0, 125)] {
            let per = (win_s * rate) / cols as f64;
            let (v1, t1, _) = eval(1.80, win_s, cols, Shape::Body);
            let (v2, t2, _) = eval(1.80 + 7.3 * per / rate, win_s, cols, Shape::Body);
            let shift = (v2.first() - v1.first()) as usize;
            assert!(shift == 7 || shift == 8);
            for i in shift..v1.len() {
                assert!(
                    (t1.hi[i] - t2.hi[i - shift]).abs() < 1e-5,
                    "scroll drift at win={win_s}s cols={cols} col={i}: {} vs {}",
                    t1.hi[i],
                    t2.hi[i - shift]
                );
            }
        }

        // Blank boundary safety: partial sound keeps BLANK sentinels and peak() never reads 9.0.
        let view = View::new(2.5 * rate, 1.0 * rate, 400);
        let (from, to) = view.reads(Shape::Level, rate);
        let slice = &sound[(from as usize).min(sound.len())..(to as usize).min(sound.len())];
        let mut partial = Trace::default();
        partial.shape(Sound::samples(slice, from), &view, Shape::Level, rate);
        assert!(partial.lo.last().unwrap() > partial.hi.last().unwrap());
        assert!(partial.peak() <= global_peak + 1e-4);

        // Smooth zoom continuity across integer radius boundaries (no flat-block blowup at wide zoom).
        let mut impulse = vec![0.0_f32; (20.0 * rate) as usize];
        impulse[(10.0 * rate) as usize] = 1.0;
        let eval_imp = |win_s: f64| {
            let v = View::new(15.0 * rate, win_s * rate, 1000);
            let (from, to) = v.reads(Shape::Level, rate);
            let slice =
                &impulse[(from as usize).min(impulse.len())..(to as usize).min(impulse.len())];
            let mut t = Trace::default();
            t.shape(Sound::samples(slice, from), &v, Shape::Level, rate);
            t.hi.iter().copied().filter(|&x| x > 0.05).count()
        };
        let wide_before = eval_imp(14.5);
        let wide_after = eval_imp(16.5);
        assert!(
            wide_before <= 3 && wide_after <= 2,
            "wide-zoom impulse must not blow up into a flat block: {wide_before} vs {wide_after}"
        );

        // Degenerate inputs must never panic or emit NaN.
        let v = View::new(100.0, 100.0, 64);
        let mut deg = Trace::default();
        deg.shape(Sound::samples(&[], 0), &v, Shape::Body, 48_000.0);
        assert_eq!(deg.peak(), 0.0);
        deg.shape(Sound::samples(&[f32::NAN; 64], 0), &v, Shape::Level, 0.0);
        assert!(deg.hi.iter().all(|x| x.is_finite()));
    }
}
