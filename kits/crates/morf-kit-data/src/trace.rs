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

/// The least time, in seconds, that a [`Shape`] without polarity bridges across half-cycles.
/// A single polarity spans one full cycle (`~2 * BRIDGE_S`), holding every cycle down to 31 Hz.
pub const BRIDGE_S: f64 = 0.016;
/// Half-window for strictly local, transient-preserving micro-lobe valley culling (`25.6 ms`,
/// covering both zero crossings of a 31 Hz cycle while blocking backward transient pre-ramps).
const HALF_NOTCH_S: f64 = 1.6 * BRIDGE_S;
/// Max gap between consecutive active crests of one polarity before treating it as silence.
const MAX_CYCLE_S: f64 = 2.1 * BRIDGE_S;
/// Wide-zoom cutoff where a single column already spans a full culled valley (`2 * HALF_NOTCH_S`).
const WIDE_CUTOFF_S: f64 = 2.0 * HALF_NOTCH_S;
/// Contiguous near-zero span in both polarities that separates independent audio bursts.
const SILENCE_GAP_S: f64 = 0.002;
/// Amplitude floor below which samples count as silence for burst separation.
const SILENCE_FLOOR: f32 = 1e-5;
/// Exact finite support margin (`>= 1 lobe + 2 * (2 * HALF_NOTCH_S) + HALF_NOTCH_S = 9.0 * BRIDGE_S`)
/// so PCHIP knots and slopes in the view are bit-invariant while scrolling.
const ENVELOPE_MARGIN_S: f64 = 9.5 * BRIDGE_S;
/// Upper bound on RMS smoothing radius in columns at ultra-deep zoom.
const MAX_RMS_NEAR: f64 = 512.0;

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
        ((self.start() / self.per_column).floor() as i64).saturating_sub(PAD as i64)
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
        if shape == Shape::Wave || !rate.is_finite() || rate <= 0.0 {
            return (
                (self.start() - base).floor().max(0.0) as u64,
                (self.end + base).ceil().max(0.0) as u64,
            );
        }
        let env_world = (ENVELOPE_MARGIN_S * rate).ceil();
        let rms_world = (rms_near_for(self, rate) as f64 + 1.0) * self.per_column;
        let margin = base + env_world.max(rms_world);
        (
            (self.start() - margin).floor().max(0.0) as u64,
            (self.end + margin).ceil().max(0.0) as u64,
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

/// One monotone cubic Hermite (PCHIP) control point in local working-slice coordinates.
#[derive(Debug, Clone, Copy, Default)]
struct PchipKnot {
    t: f64,
    y: f32,
    slope: f64,
}

/// Scratch buffers reused across frames by [`Trace::shape`] to avoid per-frame allocations.
#[derive(Debug, Clone, Default)]
struct EnvelopeScratch {
    col_peak: Vec<f32>,
    col_valid: Vec<bool>,
    rms_pad: Vec<f32>,
    rms_sums: Vec<f64>,
    rms_counts: Vec<u32>,
    pos_in: Vec<f32>,
    neg_in: Vec<f32>,
    sil_epoch: Vec<u32>,
    crests: Vec<(usize, f32)>,
    left_max: Vec<f32>,
    right_max: Vec<f32>,
    deque: std::collections::VecDeque<usize>,
    kept: Vec<(usize, f32)>,
    knots: Vec<PchipKnot>,
    runs: Vec<std::ops::Range<usize>>,
    col_env: Vec<f32>,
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
        let count = view.len();
        let view_first = view.first();
        let rms_pad = rms_near_for(view, rate);
        let mut scratch = std::mem::take(&mut self.scratch);

        // Extract exact per-column peaks, validity mask, and settled RMS in one pass.
        let rms_total = count + 2 * rms_pad;
        let rms_first = view_first.saturating_sub(rms_pad as i64);
        extract_peaks_and_rms(
            sound,
            rms_total,
            |col| (rms_first + col as i64) as f64 * view.per_column,
            &mut scratch.col_peak,
            &mut scratch.col_valid,
            &mut scratch.rms_pad,
        );
        settle_valid(
            &mut scratch.rms_pad,
            &scratch.col_valid,
            rms_pad,
            &mut scratch.rms_sums,
            &mut scratch.rms_counts,
        );

        scratch.col_env.clear();
        scratch.col_env.resize(count, 0.0);

        let len = sound.len();
        let valid_rate = rate.is_finite()
            && rate > 0.0
            && view.end.is_finite()
            && view.per_column.is_finite()
            && view.per_column > 0.0;
        if len > 0 && valid_rate && (view.per_column / rate) < WIDE_CUTOFF_S {
            let view_left = view_first as f64 * view.per_column;
            let view_right = (view_first + count as i64) as f64 * view.per_column;
            let margin_world = (ENVELOPE_MARGIN_S * rate).ceil() + TAPS as f64;
            let s0 = ((view_left - margin_world) - sound.start as f64)
                .floor()
                .clamp(0.0, len as f64) as usize;
            let s1 = ((view_right + margin_world) - sound.start as f64)
                .ceil()
                .clamp(s0 as f64, len as f64) as usize;
            let n = s1 - s0;
            if n > 0 {
                let sub_start = sound.start + s0 as u64;
                let is_bins = sound.bin > 1.0;

                // Split the waveform at zero crossings into two non-negative pseudo-waveforms:
                // positive polarity (`max(0, hi)`) and negative polarity (`max(0, -lo)`).
                scratch.pos_in.clear();
                scratch.pos_in.reserve(n);
                scratch.neg_in.clear();
                scratch.neg_in.reserve(n);
                for i in s0..s1 {
                    scratch.pos_in.push(finite(sound.hi[i]).max(0.0));
                    scratch.neg_in.push((-finite(sound.lo[i])).max(0.0));
                }

                // Shared O(N) silence epoch table so genuine silent gaps stay flat 0 while
                // active opposite half-cycles bridge seamlessly up to 31 Hz.
                let sil_thresh = (SILENCE_GAP_S * rate).round().max(3.0) as usize;
                build_silence_epochs(
                    &scratch.pos_in,
                    &scratch.neg_in,
                    sil_thresh,
                    &mut scratch.sil_epoch,
                );
                let left_active = (0..n.min(sil_thresh)).any(|j| {
                    scratch.pos_in[j] >= SILENCE_FLOOR || scratch.neg_in[j] >= SILENCE_FLOOR
                });
                let right_active = (n.saturating_sub(sil_thresh)..n).any(|j| {
                    scratch.pos_in[j] >= SILENCE_FLOOR || scratch.neg_in[j] >= SILENCE_FLOOR
                });

                // Build & accumulate the positive pseudo-waveform, then merge the negative one.
                let pos_in = std::mem::take(&mut scratch.pos_in);
                let neg_in = std::mem::take(&mut scratch.neg_in);
                let sil_epoch = std::mem::take(&mut scratch.sil_epoch);

                for vals in [&pos_in, &neg_in] {
                    build_polarity_pchip(
                        vals,
                        &sil_epoch,
                        rate,
                        is_bins,
                        left_active,
                        right_active,
                        &mut scratch,
                    );
                    eval_pchip_into_columns(
                        &scratch.knots,
                        &scratch.runs,
                        view_first,
                        view.per_column,
                        sub_start,
                        &mut scratch.col_env,
                    );
                }

                scratch.pos_in = pos_in;
                scratch.neg_in = neg_in;
                scratch.sil_epoch = sil_epoch;
            }
        }

        for lane in [&mut self.lo, &mut self.hi, &mut self.rms] {
            lane.clear();
            lane.reserve(count);
        }
        for i in 0..count {
            let idx = rms_pad + i;
            if !scratch.col_valid[idx] {
                self.lo.push(BLANK[0]);
                self.hi.push(BLANK[1]);
                self.rms.push(0.0);
                continue;
            }
            let hi = scratch.col_env[i].max(scratch.col_peak[idx]);
            self.lo.push(if shape == Shape::Body { -hi } else { hi });
            self.hi.push(hi);
            self.rms.push(scratch.rms_pad[idx]);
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

/// RMS settling half-width in columns for `view` at `rate`.
fn rms_near_for(view: &View, rate: f64) -> usize {
    if !rate.is_finite() || rate <= 0.0 || !view.per_column.is_finite() || view.per_column <= 0.0 {
        return 0;
    }
    let col_s = view.per_column / rate;
    if col_s >= BRIDGE_S {
        0
    } else {
        (0.5 * BRIDGE_S / col_s).ceil().min(MAX_RMS_NEAR) as usize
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

/// Builds an `O(N)` silence epoch table: increments whenever both polarities stay below
/// `SILENCE_FLOOR` for `sil_thresh` consecutive samples. Two indices have a genuine silent gap
/// between them iff their epochs differ.
fn build_silence_epochs(pos: &[f32], neg: &[f32], sil_thresh: usize, epochs: &mut Vec<u32>) {
    epochs.clear();
    epochs.reserve(pos.len());
    let mut run = 0usize;
    let mut epoch = 0u32;
    for (&p, &n) in pos.iter().zip(neg) {
        if p < SILENCE_FLOOR && n < SILENCE_FLOOR {
            run += 1;
            if run == sil_thresh {
                epoch = epoch.wrapping_add(1);
            }
        } else {
            run = 0;
        }
        epochs.push(epoch);
    }
}

/// Appends local maxima above `SILENCE_FLOOR` (with plateau endpoints and intermediate stride
/// knots across long flat plateaus so continuous DC/square tops are never split) of `vals[a..=b]`.
fn push_local_maxima(
    vals: &[f32],
    a: usize,
    b: usize,
    max_lobe_n: usize,
    out: &mut Vec<(usize, f32)>,
) {
    let stride = max_lobe_n.max(1);
    let mut i = a;
    while i <= b {
        let v = vals[i];
        if v < SILENCE_FLOOR {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < b && vals[j + 1] == v {
            j += 1;
        }
        let left_ok = i == a || vals[i - 1] < v;
        let right_ok = j == b || vals[j + 1] < v;
        if left_ok && right_ok {
            out.push((i, v));
            if j > i {
                let mut k = i + stride;
                while k < j {
                    out.push((k, v));
                    k += stride;
                }
                out.push((j, v));
            }
        }
        i = j + 1;
    }
}

/// Extracts polarity crests above `SILENCE_FLOOR`:
/// - For raw samples: one peak (or plateau endpoints) per zero-crossing lobe (`vals >= SILENCE_FLOOR`),
///   falling back to local maxima inside abnormally long (`> BRIDGE_S`) DC-biased lobes.
/// - For pre-binned audio (`Sound::bins`): local maxima directly, since bins may stay active across
///   adjacent bins whenever high-frequency audio rides on top of bass.
fn extract_polarity_crests(
    vals: &[f32],
    max_lobe_n: usize,
    is_bins: bool,
    out: &mut Vec<(usize, f32)>,
) {
    out.clear();
    let n = vals.len();
    if n == 0 {
        return;
    }
    if is_bins {
        push_local_maxima(vals, 0, n - 1, max_lobe_n, out);
        return;
    }
    let mut i = 0;
    while i < n {
        if vals[i] >= SILENCE_FLOOR {
            let a = i;
            let mut best_i = i;
            let mut best_j = i;
            let mut best_v = vals[i];
            i += 1;
            while i < n && vals[i] >= SILENCE_FLOOR {
                let v = vals[i];
                if v > best_v {
                    best_v = v;
                    best_i = i;
                    best_j = i;
                } else if v == best_v {
                    best_j = i;
                }
                i += 1;
            }
            let b = i - 1;
            if b - a > max_lobe_n {
                push_local_maxima(vals, a, b, max_lobe_n, out);
            } else {
                out.push((best_i, best_v));
                if best_j > best_i {
                    out.push((best_j, best_v));
                }
            }
        } else {
            i += 1;
        }
    }
}

/// Strictly local, symmetric, `O(K)` transient-preserving micro-lobe valley culling: drops any
/// crest `i` whose local left and right maxima within `half_notch_n` are on the same amplitude
/// scale (`hi <= 4 * lo`) and strictly dominate it (`y[i] < 0.6 * lo`). Preserves sharp transient
/// attacks, monotonic decays, peaks, and plateaus with exact finite horizon `half_notch_n`.
fn cull_valleys_windowed(
    raw_run: &[(usize, f32)],
    half_notch_n: usize,
    left_max: &mut Vec<f32>,
    right_max: &mut Vec<f32>,
    deque: &mut std::collections::VecDeque<usize>,
    kept: &mut Vec<(usize, f32)>,
) {
    kept.clear();
    let k_len = raw_run.len();
    if k_len <= 2 {
        kept.extend_from_slice(raw_run);
        return;
    }

    left_max.clear();
    left_max.resize(k_len, 0.0);
    deque.clear();
    for i in 0..k_len {
        let (ti, yi) = raw_run[i];
        while deque
            .front()
            .is_some_and(|&j| ti.saturating_sub(raw_run[j].0) > half_notch_n)
        {
            deque.pop_front();
        }
        if let Some(&j) = deque.front() {
            left_max[i] = raw_run[j].1;
        }
        while deque.back().is_some_and(|&j| raw_run[j].1 <= yi) {
            deque.pop_back();
        }
        deque.push_back(i);
    }

    right_max.clear();
    right_max.resize(k_len, 0.0);
    deque.clear();
    for i in (0..k_len).rev() {
        let (ti, yi) = raw_run[i];
        while deque
            .front()
            .is_some_and(|&j| raw_run[j].0.saturating_sub(ti) > half_notch_n)
        {
            deque.pop_front();
        }
        if let Some(&j) = deque.front() {
            right_max[i] = raw_run[j].1;
        }
        while deque.back().is_some_and(|&j| raw_run[j].1 <= yi) {
            deque.pop_back();
        }
        deque.push_back(i);
    }

    for i in 0..k_len {
        let lm = left_max[i];
        let rm = right_max[i];
        if lm > 0.0 && rm > 0.0 {
            let lo_f = lm.min(rm);
            let hi_f = lm.max(rm);
            if raw_run[i].1 < 0.6 * lo_f && hi_f <= 4.0 * lo_f {
                continue;
            }
        }
        kept.push(raw_run[i]);
    }
}

/// Computes Fritsch-Carlson monotone cubic Hermite (PCHIP) slopes in-place on `knots`.
/// Guarantees `C^1` smoothness, zero overshoot above true peaks, and zero negative undershoot.
fn compute_pchip_slopes(knots: &mut [PchipKnot]) {
    let m = knots.len();
    if m == 0 {
        return;
    }
    if m == 1 {
        knots[0].slope = 0.0;
        return;
    }
    let secant = |a: PchipKnot, b: PchipKnot| -> f64 {
        let h = b.t - a.t;
        if h > 0.0 {
            (f64::from(b.y) - f64::from(a.y)) / h
        } else {
            0.0
        }
    };
    if m == 2 {
        let d = secant(knots[0], knots[1]);
        knots[0].slope = d;
        knots[1].slope = d;
        return;
    }

    for j in 1..m - 1 {
        let h_prev = knots[j].t - knots[j - 1].t;
        let h_next = knots[j + 1].t - knots[j].t;
        let d_prev = secant(knots[j - 1], knots[j]);
        let d_next = secant(knots[j], knots[j + 1]);
        if d_prev * d_next > 0.0 {
            let w1 = 2.0 * h_next + h_prev;
            let w2 = h_next + 2.0 * h_prev;
            knots[j].slope = (w1 + w2) / (w1 / d_prev + w2 / d_next);
        } else {
            knots[j].slope = 0.0;
        }
    }

    let end_slope = |h0: f64, h1: f64, d0: f64, d1: f64| -> f64 {
        let denom = h0 + h1;
        if denom <= 0.0 {
            return 0.0;
        }
        let s = ((2.0 * h0 + h1) * d0 - h0 * d1) / denom;
        if s * d0 <= 0.0 {
            0.0
        } else if d0 * d1 <= 0.0 && s.abs() > 3.0 * d0.abs() {
            3.0 * d0
        } else {
            s
        }
    };
    knots[0].slope = end_slope(
        knots[1].t - knots[0].t,
        knots[2].t - knots[1].t,
        secant(knots[0], knots[1]),
        secant(knots[1], knots[2]),
    );
    knots[m - 1].slope = end_slope(
        knots[m - 1].t - knots[m - 2].t,
        knots[m - 2].t - knots[m - 3].t,
        secant(knots[m - 2], knots[m - 1]),
        secant(knots[m - 3], knots[m - 2]),
    );
}

/// Builds piecewise PCHIP spline runs for one polarity into `scratch.knots` and `scratch.runs`.
#[allow(
    clippy::too_many_arguments,
    reason = "reuses preallocated scratch buffers"
)]
fn build_polarity_pchip(
    vals: &[f32],
    sil_epoch: &[u32],
    rate: f64,
    is_bins: bool,
    left_active: bool,
    right_active: bool,
    s: &mut EnvelopeScratch,
) {
    s.knots.clear();
    s.runs.clear();
    let n = vals.len();
    if n == 0 {
        return;
    }

    let max_lobe_n = (BRIDGE_S * rate).round().max(1.0) as usize;
    let half_notch_n = (HALF_NOTCH_S * rate).round().max(1.0) as usize;
    let max_cycle_n = (MAX_CYCLE_S * rate).round().max(1.0) as usize;

    extract_polarity_crests(vals, max_lobe_n, is_bins, &mut s.crests);
    if s.crests.is_empty() {
        return;
    }

    let has_silence = |a: usize, b: usize| -> bool {
        b.saturating_sub(a) > max_cycle_n || sil_epoch[b] != sil_epoch[a]
    };

    // Walk contiguous non-silent runs of crests, culling valleys and emitting strictly sorted,
    // non-overlapping PCHIP runs.
    let mut run_start = 0usize;
    let total_crests = s.crests.len();
    let mut prev_run_end: Option<usize> = None;
    while run_start < total_crests {
        let mut run_end = run_start + 1;
        while run_end < total_crests && !has_silence(s.crests[run_end - 1].0, s.crests[run_end].0) {
            run_end += 1;
        }
        let is_first_run = run_start == 0;
        let is_last_run = run_end == total_crests;
        let next_run_first = (!is_last_run).then(|| s.crests[run_end].0);

        cull_valleys_windowed(
            &s.crests[run_start..run_end],
            half_notch_n,
            &mut s.left_max,
            &mut s.right_max,
            &mut s.deque,
            &mut s.kept,
        );

        if let (Some(&(first_i, first_v)), Some(&(last_i, last_v))) =
            (s.kept.first(), s.kept.last())
        {
            let k_start = s.knots.len();

            if is_first_run && left_active && !has_silence(0, first_i) {
                // Active wave cut off at the left buffer boundary: hold flat to avoid oldest-edge droop.
                if first_i > 0 {
                    s.knots.push(PchipKnot {
                        t: 0.0,
                        y: first_v,
                        slope: 0.0,
                    });
                }
            } else {
                // Bounded onset anchor: walk left until below SILENCE_FLOOR, epoch change,
                // local trough, max_lobe_n, or strictly past the previous run's end.
                let min_s = prev_run_end
                    .map_or(0, |p| p.saturating_add(1))
                    .max(first_i.saturating_sub(max_lobe_n));
                let mut s_idx = first_i;
                while s_idx > min_s
                    && vals[s_idx] >= SILENCE_FLOOR
                    && sil_epoch[s_idx - 1] == sil_epoch[first_i]
                    && vals[s_idx - 1] <= vals[s_idx]
                {
                    s_idx -= 1;
                }
                if s_idx < first_i {
                    s.knots.push(PchipKnot {
                        t: s_idx as f64,
                        y: vals[s_idx],
                        slope: 0.0,
                    });
                }
            }

            for &(idx, val) in &s.kept {
                s.knots.push(PchipKnot {
                    t: idx as f64,
                    y: val,
                    slope: 0.0,
                });
            }

            let mut run_end_idx = last_i;
            if is_last_run && right_active && !has_silence(last_i, n - 1) {
                // Active wave cut off at the live right edge: hold flat to avoid playhead pinch.
                if last_i < n - 1 {
                    s.knots.push(PchipKnot {
                        t: (n - 1) as f64,
                        y: last_v,
                        slope: 0.0,
                    });
                    run_end_idx = n - 1;
                }
            } else {
                // Bounded release anchor: walk right until below SILENCE_FLOOR, epoch change,
                // local trough, max_lobe_n, or strictly before the next run's first crest.
                let max_e = next_run_first
                    .map_or(n - 1, |nx| nx.saturating_sub(1))
                    .min(last_i.saturating_add(max_lobe_n))
                    .min(n - 1);
                let mut e_idx = last_i;
                while e_idx < max_e
                    && vals[e_idx] >= SILENCE_FLOOR
                    && sil_epoch[e_idx + 1] == sil_epoch[last_i]
                    && vals[e_idx + 1] <= vals[e_idx]
                {
                    e_idx += 1;
                }
                if e_idx > last_i {
                    s.knots.push(PchipKnot {
                        t: e_idx as f64,
                        y: vals[e_idx],
                        slope: 0.0,
                    });
                    run_end_idx = e_idx;
                }
            }

            let k_end = s.knots.len();
            debug_assert!(s.knots[k_start..k_end].windows(2).all(|w| w[0].t < w[1].t));
            debug_assert!(
                s.runs
                    .last()
                    .is_none_or(|prev| s.knots[prev.end - 1].t < s.knots[k_start].t)
            );
            compute_pchip_slopes(&mut s.knots[k_start..k_end]);
            s.runs.push(k_start..k_end);
            prev_run_end = Some(run_end_idx);
        }

        run_start = run_end;
    }
}

/// Evaluates the continuous PCHIP spline runs directly into output columns in `O(columns + knots)`
/// via two monotonic sweeps, merging via `max` into `col_env`.
fn eval_pchip_into_columns(
    knots: &[PchipKnot],
    runs: &[std::ops::Range<usize>],
    view_first: i64,
    per_column: f64,
    sub_start: u64,
    col_env: &mut [f32],
) {
    if runs.is_empty() || knots.is_empty() {
        return;
    }
    let mut r_idx = 0usize;
    let mut seg_idx = runs[0].start;
    let mut knot_ptr = 0usize;

    for (col, slot) in col_env.iter_mut().enumerate() {
        let from = (view_first + col as i64) as f64 * per_column - sub_start as f64;
        let to = (view_first + col as i64 + 1) as f64 * per_column - sub_start as f64;
        let centre = 0.5 * (from + to);

        // 1. Evaluate exact continuous cubic at column centre.
        while r_idx < runs.len() && knots[runs[r_idx].end - 1].t < centre {
            r_idx += 1;
            if r_idx < runs.len() {
                seg_idx = runs[r_idx].start;
            }
        }
        if r_idx < runs.len() {
            let run = &runs[r_idx];
            if centre >= knots[run.start].t {
                if run.len() == 1 {
                    if (centre - knots[run.start].t).abs() <= 0.5 {
                        *slot = slot.max(knots[run.start].y);
                    }
                } else {
                    while seg_idx + 1 < run.end && knots[seg_idx + 1].t < centre {
                        seg_idx += 1;
                    }
                    let a = knots[seg_idx];
                    let b = knots[(seg_idx + 1).min(run.end - 1)];
                    let dx = b.t - a.t;
                    let val = if dx > 0.0 {
                        let u = ((centre - a.t) / dx).clamp(0.0, 1.0);
                        let u2 = u * u;
                        let u3 = u2 * u;
                        let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
                        let h10 = u3 - 2.0 * u2 + u;
                        let h01 = -2.0 * u3 + 3.0 * u2;
                        let h11 = u3 - u2;
                        let v = h00 * f64::from(a.y)
                            + h10 * a.slope * dx
                            + h01 * f64::from(b.y)
                            + h11 * b.slope * dx;
                        finite(v as f32).max(0.0)
                    } else {
                        a.y.max(b.y)
                    };
                    *slot = slot.max(val);
                }
            }
        }

        // 2. Include every knot crest falling inside `[from, to)` so no peak is ever skipped.
        while knot_ptr < knots.len() && knots[knot_ptr].t < from {
            knot_ptr += 1;
        }
        let mut k = knot_ptr;
        while k < knots.len() && knots[k].t < to {
            *slot = slot.max(knots[k].y);
            k += 1;
        }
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

        // Single-sample impulse peak must never be lost at sub-sample zoom (`per < 1.0`) when
        // inside the view, and must never be smeared into a multi-millisecond flat block.
        let mut spike = vec![0.0_f32; 4_096];
        spike[2_000] = 1.0;
        for per in [0.48, 0.74, 0.912, 0.99] {
            let v = View {
                end: 2_000.0 + 200.0 * per,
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
            let wide = t.hi.iter().copied().filter(|&x| x > 0.5).count();
            assert!(
                wide <= 4,
                "impulse at per={per} bloated into {wide} wide columns"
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

    #[test]
    fn two_pseudo_waveform_handles_asymmetry_clipping_dc_and_hard_edges() {
        let rate = 48_000.0;

        // 1. Harmonic phase asymmetry (zero DC, positive peak +0.75, negative peak -0.375):
        // must hold smooth 0.75 without 3:1 carrier ripple.
        let asym: Vec<f32> = (0..24_000)
            .map(|i| {
                let turn = std::f64::consts::TAU * i as f64 / rate;
                (0.5 * (turn * 80.0).sin() - 0.25 * (turn * 160.0).cos()) as f32
            })
            .collect();
        let v_asym = View::new(18_000.0, 8_000.0, 600);
        let (from, to) = v_asym.reads(Shape::Body, rate);
        let mut t_asym = Trace::default();
        t_asym.shape(
            Sound::samples(&asym[from as usize..(to as usize).min(asym.len())], from),
            &v_asym,
            Shape::Body,
            rate,
        );
        let asym_min = t_asym.hi.iter().copied().fold(f32::INFINITY, f32::min);
        let asym_max = t_asym.hi.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            asym_min > 0.74 && asym_max <= 0.751,
            "asymmetric wave rippled: {asym_min}..{asym_max}"
        );

        // 2. Hard-clipped 100 Hz square wave (+/-1.0): exact 1.0 with zero overshoot.
        let sq: Vec<f32> = (0..16_000)
            .map(|i| if (i % 480) < 240 { 1.0 } else { -1.0 })
            .collect();
        let v_sq = View::new(12_000.0, 6_000.0, 400);
        let mut t_sq = Trace::default();
        t_sq.shape(Sound::samples(&sq, 0), &v_sq, Shape::Level, rate);
        assert!(
            t_sq.hi.iter().all(|&x| (x - 1.0).abs() < 1e-4),
            "square wave must stay exact 1.0"
        );

        // 3. Pure-positive DC-biased signal that never crosses zero (0.2..0.8): smooth 0.80.
        let dc_only: Vec<f32> = (0..16_000)
            .map(|i| (0.5 + 0.3 * (std::f64::consts::TAU * 200.0 * i as f64 / rate).sin()) as f32)
            .collect();
        let mut t_dc = Trace::default();
        t_dc.shape(Sound::samples(&dc_only, 0), &v_sq, Shape::Level, rate);
        let dc_min = t_dc.hi.iter().copied().fold(f32::INFINITY, f32::min);
        let dc_max = t_dc.hi.iter().copied().fold(0.0_f32, f32::max);
        assert!(
            dc_min > 0.795 && dc_max <= 0.801,
            "unipolar DC-biased wave rippled: {dc_min}..{dc_max}"
        );

        // 4. Hard left (`oldest`) and live right (`newest`) buffer boundaries at 31 Hz & 120 Hz:
        // zero edge droop across phases even when no extra margin exists outside `0..len`.
        for freq in [31.0, 120.0] {
            for ph_i in 0..8 {
                let phase = std::f64::consts::TAU * f64::from(ph_i) / 8.0;
                let buf: Vec<f32> = (0..12_000)
                    .map(|i| {
                        (0.7 * (std::f64::consts::TAU * freq * i as f64 / rate + phase).sin())
                            as f32
                    })
                    .collect();
                let v_full = View::new(12_000.0, 12_000.0, 400);
                let mut t = Trace::default();
                t.shape(Sound::samples(&buf, 0), &v_full, Shape::Body, rate);
                let valid_min =
                    t.lo.iter()
                        .zip(&t.hi)
                        .filter(|(lo, hi)| lo <= hi)
                        .map(|(_, hi)| *hi)
                        .fold(f32::INFINITY, f32::min);
                assert!(
                    valid_min > 0.69,
                    "{freq} Hz phase {ph_i} drooped at hard buffer edge to {valid_min}"
                );
            }
        }

        // 5. Sub-floor DC offset (+1e-6) and -120 dBFS dither between bursts must NOT smear
        // phantom ramps across silence or cause runs to overlap.
        let mut dither_bursts = vec![1e-6_f32; 48_000];
        for (k, slot) in dither_bursts[4_000..8_000].iter_mut().enumerate() {
            let t = k as f64 / rate;
            *slot = (0.8 * (std::f64::consts::TAU * 120.0 * t).sin()) as f32;
        }
        for (k, slot) in dither_bursts[32_000..36_000].iter_mut().enumerate() {
            let t = k as f64 / rate;
            *slot = (0.8 * (std::f64::consts::TAU * 120.0 * t).sin()) as f32;
        }
        let v_gap = View::new(40_000.0, 40_000.0, 800);
        let mut t_gap = Trace::default();
        t_gap.shape(Sound::samples(&dither_bursts, 0), &v_gap, Shape::Body, rate);
        // Mid-gap at sample 20_000 (col ~400) must stay at noise floor, never smeared to 0.8!
        let mid_col = (20_000.0 / v_gap.per_column) as usize + PAD;
        assert!(
            t_gap.hi[mid_col] < 1e-4,
            "sub-floor DC smeared across silence: {}",
            t_gap.hi[mid_col]
        );
        // Second burst at sample 34_000 must still be rendered at full 0.8 amplitude!
        let second_col = (34_000.0 / v_gap.per_column) as usize + PAD;
        assert!(
            t_gap.hi[second_col] > 0.75,
            "second burst dropped after dither gap: {}",
            t_gap.hi[second_col]
        );

        // 6. Unipolar slow 12 Hz modulation (0.5 + 0.4 * sin(12 Hz)): runs stay non-overlapping
        // and troughs stay near 0.10 rather than being bridged across the entire buffer.
        let slow12: Vec<f32> = (0..48_000)
            .map(|i| (0.5 + 0.4 * (std::f64::consts::TAU * 12.0 * i as f64 / rate).sin()) as f32)
            .collect();
        let v_slow = View::new(44_000.0, 40_000.0, 800);
        let mut t_slow = Trace::default();
        t_slow.shape(Sound::samples(&slow12, 0), &v_slow, Shape::Level, rate);
        let slow_min = t_slow.hi[50..750]
            .iter()
            .copied()
            .fold(f32::INFINITY, f32::min);
        let slow_max = t_slow.hi[50..750].iter().copied().fold(0.0_f32, f32::max);
        assert!(
            slow_min < 0.25 && slow_max > 0.88,
            "unipolar 12 Hz troughs lost: {slow_min}..{slow_max}"
        );

        // 7. Extreme finite amplitude & non-finite view edges never overflow slope to Inf or panic.
        let extreme = [0.0_f32, 2e38, 0.0, 0.0];
        let mut t_ext = Trace::default();
        t_ext.shape(
            Sound::samples(&extreme, 0),
            &View::new(3.0, 3.0, 32),
            Shape::Level,
            rate,
        );
        assert!(t_ext.hi.iter().all(|x| x.is_finite()));
        t_ext.shape(
            Sound::samples(&extreme, 10_000),
            &View {
                end: f64::NEG_INFINITY,
                per_column: 1.0,
                columns: 16,
            },
            Shape::Body,
            rate,
        );
        assert!(t_ext.hi.iter().all(|x| x.is_finite()));

        // 8. Culled-valley worst-case shift invariance: verify 9.5 * BRIDGE_S margin holds bit-exact
        // across scrolled windows even when valleys span ~2 * HALF_NOTCH_S.
        let mut valley_sig = vec![0.0_f32; 30_000];
        for (k, &amp) in [0.9_f32, 0.2, 0.85, 0.15, 0.92, 0.18, 0.88, 0.22, 0.95]
            .iter()
            .enumerate()
        {
            let center = 4_000 + k * 1_100; // ~22.9 ms apart
            if center + 40 < valley_sig.len() {
                for d in 0..40 {
                    valley_sig[center + d] =
                        amp * (std::f64::consts::PI * d as f64 / 40.0).sin() as f32;
                }
            }
        }
        let v_a = View {
            end: 14_000.0,
            per_column: 1.0,
            columns: 400,
        };
        let v_b = View {
            end: 14_037.0,
            per_column: 1.0,
            columns: 400,
        };
        let eval_slice = |v: &View| {
            let (from, to) = v.reads(Shape::Body, rate);
            let mut tr = Trace::default();
            tr.shape(
                Sound::samples(
                    &valley_sig[from as usize..(to as usize).min(valley_sig.len())],
                    from,
                ),
                v,
                Shape::Body,
                rate,
            );
            tr
        };
        let (tr_a, tr_b) = (eval_slice(&v_a), eval_slice(&v_b));
        let shift = (v_b.first() - v_a.first()) as usize;
        for i in shift..v_a.len() {
            assert!(
                (tr_a.hi[i] - tr_b.hi[i - shift]).abs() < 1e-6,
                "culled-valley scroll drift at col {i}: {} vs {}",
                tr_a.hi[i],
                tr_b.hi[i - shift]
            );
        }
    }
}
