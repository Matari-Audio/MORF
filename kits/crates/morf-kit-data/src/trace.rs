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

/// The least time, in seconds, that a [`Shape`] without polarity bridges from peak to peak. It
/// holds every cycle down to 63 Hz, and down to 31 Hz where plus and minus are alike.
pub const BRIDGE_S: f64 = 0.016;
/// What it reads before a view, in bridges, so that it takes the same peaks wherever it starts.
const LEAD: f64 = 8.0;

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
        let reach = TAPS as f64 + self.per_column * (PAD + 1) as f64;
        let bridge = if shape == Shape::Wave {
            0.0
        } else {
            BRIDGE_S * rate
        };
        let reach = reach + bridge;
        (
            (self.start() - reach - LEAD * bridge).floor().max(0.0) as u64,
            (self.end + reach).ceil().max(0.0) as u64,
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

/// The columns of one sound in a [`View`], [`View::len`] of each.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Trace {
    /// The lower and the upper end. A column without sound has a lower end above its upper one.
    pub lo: Vec<f32>,
    pub hi: Vec<f32>,
    /// The effective value where many samples share a column, down to 0 where few do.
    pub rms: Vec<f32>,
    level: Vec<f32>,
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
        self.read(sound, view);
        if shape == Shape::Wave {
            return;
        }
        let mut rms = std::mem::take(&mut self.rms);
        settle(
            &mut rms,
            (0.5 * BRIDGE_S * rate / view.per_column).ceil() as usize,
        );
        let mut level = std::mem::take(&mut self.level);
        bridge(sound, (BRIDGE_S * rate).ceil() as usize, &mut level);
        // Straight lines from peak to peak, so there is nothing to rebuild between samples.
        self.read(Sound::bins(&level, &level, sound.start, 2.0), view);
        if shape == Shape::Body {
            for (lo, hi) in self.lo.iter_mut().zip(&self.hi) {
                if *lo <= *hi {
                    *lo = -hi;
                }
            }
        }
        (self.level, self.rms) = (level, rms);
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

/// The level of `sound`: a string pulled tight over its peaks, plus and minus alike, that takes no
/// step longer than `most`. It is never below the sound, and waits for the start of a loud part.
fn bridge(sound: Sound<'_>, most: usize, level: &mut Vec<f32>) {
    level.clear();
    let ends = sound.lo.iter().zip(sound.hi);
    level.extend(ends.map(|(lo, hi)| finite(*lo).abs().max(finite(*hi).abs())));
    let last = level.len().saturating_sub(1);
    let mut from = 0;
    while from < last {
        let here = level[from];
        let far = (from + most.max(1)).min(last);
        let slope = |to: usize| (level[to] - here) / (to - from) as f32;
        let (mut next, mut steepest) = (far, slope(far));
        for to in from + 1..far {
            let peak = level[to] >= level[to - 1] && level[to] >= level[to + 1];
            if peak && slope(to) > steepest {
                (next, steepest) = (to, slope(to));
            }
        }
        let there = level[next];
        // From silence it goes up where the sound does, not before.
        let quiet = 0.02 * there;
        if here < quiet && level[from + 1] < quiet {
            from += 1;
            continue;
        }
        for (i, x) in level[from + 1..next].iter_mut().enumerate() {
            *x = x.max(here + steepest * (i + 1) as f32);
        }
        from = next;
    }
}

/// The effective value over `near` columns to each side, so that it does not follow single cycles.
fn settle(rms: &mut [f32], near: usize) {
    let mut sums = Vec::with_capacity(rms.len() + 1);
    sums.push(0.0_f64);
    let mut sum = 0.0;
    for x in &*rms {
        sum += f64::from(x * x);
        sums.push(sum);
    }
    let last = rms.len();
    for (i, x) in rms.iter_mut().enumerate() {
        let (from, to) = (i.saturating_sub(near), (i + near + 1).min(last));
        *x = ((sums[to] - sums[from]) / (to - from) as f64)
            .max(0.0)
            .sqrt() as f32;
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
}
