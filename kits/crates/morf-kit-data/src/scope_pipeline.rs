#![forbid(unsafe_code)]
//! Unified oscilloscope capture, peak-preserving reduction, trigger alignment, and
//! multi-face rendering adapter.
//!
//! All audio-thread capture paths are wait-free, lock-free, allocation-free, and 100% safe
//! Rust: stereo sample pairs are packed into pre-allocated [`AtomicU64`] ring slots so
//! readers never observe torn L/R frames. When the [`ScopeGate`] is hidden, `push_block`
//! and `push_stereo` perform a single relaxed atomic load and return immediately.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use morf::geometry::Point;
use morf::prelude::{Color, El, Len, stack};
use morf::raw::{CanvasKey, Cap, Draw, Path, canvas_keyed};
use morf_kit::paint::{solid, stroke};
use morf_kit::{PhaseScopeData, Tokens, Tone, phase_scope};

use crate::signal_plot::waveform_thumbnail;
use crate::{Span, curve_filled, waveform};

const NO_NOTE_STAMP: u64 = u64::MAX;

/// Aligns hot atomic counters onto separate 64-byte cache lines in safe Rust.
#[repr(align(64))]
#[derive(Debug)]
struct CachePadded<T>(T);

#[inline]
fn pack_stereo(left: f32, right: f32) -> u64 {
    u64::from(left.to_bits()) | (u64::from(right.to_bits()) << 32)
}

#[inline]
fn unpack_stereo(packed: u64) -> (f32, f32) {
    let left = f32::from_bits(packed as u32);
    let right = f32::from_bits((packed >> 32) as u32);
    (left, right)
}

#[inline]
fn finite_or_zero(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

/// Atomic visibility, epoch, and note-trigger gate shared between the audio thread and UI.
///
/// While hidden (`is_visible() == false`), [`ScopeTap::push_block`] and
/// [`ScopeTap::push_stereo`] perform a single relaxed atomic load and return with zero work
/// and zero allocations.
#[derive(Debug)]
pub struct ScopeGate {
    visible: CachePadded<AtomicBool>,
    epoch: AtomicU64,
    note_sample: AtomicU64,
}

impl Default for ScopeGate {
    fn default() -> Self {
        Self::new(true)
    }
}

impl ScopeGate {
    /// Creates a new gate with the given initial visibility.
    #[must_use]
    pub const fn new(visible: bool) -> Self {
        Self {
            visible: CachePadded(AtomicBool::new(visible)),
            epoch: AtomicU64::new(0),
            note_sample: AtomicU64::new(NO_NOTE_STAMP),
        }
    }

    /// Returns whether consumers are currently watching this scope.
    ///
    /// Wait-free single `Relaxed` atomic load, safe on the audio thread.
    #[inline]
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.visible.0.load(Ordering::Relaxed)
    }

    /// Updates visibility. Bumps [`Self::epoch`] when the state changes.
    pub fn set_visible(&self, visible: bool) {
        if self.visible.0.swap(visible, Ordering::AcqRel) != visible {
            self.epoch.fetch_add(1, Ordering::Release);
        }
    }

    /// Monotonic counter bumped on visibility transitions and manual invalidations.
    #[inline]
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Bumps [`Self::epoch`] to notify UI consumers of a change.
    pub fn bump_epoch(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
    }

    /// Records the absolute sample index of the most recent note-on event.
    ///
    /// Wait-free single `Release` store, safe on the audio thread.
    #[inline]
    pub fn mark_note(&self, sample_pos: u64) {
        self.note_sample.store(sample_pos, Ordering::Release);
    }

    /// Clears any recorded note-on trigger stamp.
    #[inline]
    pub fn clear_note(&self) {
        self.note_sample.store(NO_NOTE_STAMP, Ordering::Release);
    }

    /// Returns the most recent note-on sample stamp, if any.
    #[inline]
    #[must_use]
    pub fn note_sample(&self) -> Option<u64> {
        let raw = self.note_sample.load(Ordering::Acquire);
        (raw != NO_NOTE_STAMP).then_some(raw)
    }
}

/// Metadata describing a snapshot copied from [`ScopeTap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SnapshotMeta {
    /// Absolute sample index corresponding to element `0` of the snapshot slice.
    pub start_sample: u64,
    /// Exclusive absolute sample index after the last element of the snapshot slice.
    pub end_sample: u64,
    /// `true` if the audio writer wrapped over the snapshot range while copying.
    pub wrapped: bool,
}

impl SnapshotMeta {
    /// Number of frames contained in the snapshot.
    #[must_use]
    pub const fn len(self) -> usize {
        self.end_sample.saturating_sub(self.start_sample) as usize
    }

    /// Whether the snapshot contains zero frames.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len() == 0
    }
}

/// Lock-free, zero-allocation audio-thread ring buffer gated by [`ScopeGate`].
///
/// Each ring slot stores one packed stereo `(L, R)` frame in an [`AtomicU64`], ensuring
/// zero `unsafe` code and preventing torn stereo pairs even under concurrent UI reads.
/// Mono pushes duplicate the sample into both channels so vectorscopes render a clean
/// mono diagonal.
#[derive(Debug)]
pub struct ScopeTap {
    buf: Box<[AtomicU64]>,
    capacity: usize,
    mask: usize,
    /// Pre-write cursor advanced before writing slots (seqlock writer-begin).
    write_head: CachePadded<AtomicU64>,
    /// Post-write cursor published after writing slots (seqlock writer-end).
    write_pos: CachePadded<AtomicU64>,
    clear_pos: AtomicU64,
    gate: ScopeGate,
}

impl ScopeTap {
    /// Allocates a new ring buffer holding at least `min_capacity` stereo frames
    /// (rounded up to a power of two). Starts visible.
    #[must_use]
    pub fn new(min_capacity: usize) -> Self {
        Self::with_visibility(min_capacity, true)
    }

    /// Allocates a new ring buffer that starts hidden (`is_visible() == false`).
    #[must_use]
    pub fn new_hidden(min_capacity: usize) -> Self {
        Self::with_visibility(min_capacity, false)
    }

    fn with_visibility(min_capacity: usize, visible: bool) -> Self {
        let capacity = min_capacity.max(1).next_power_of_two();
        let buf: Box<[AtomicU64]> = (0..capacity).map(|_| AtomicU64::new(0)).collect();
        Self {
            buf,
            capacity,
            mask: capacity - 1,
            write_head: CachePadded(AtomicU64::new(0)),
            write_pos: CachePadded(AtomicU64::new(0)),
            clear_pos: AtomicU64::new(0),
            gate: ScopeGate::new(visible),
        }
    }

    /// Returns the actual power-of-two frame capacity of the ring buffer.
    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns a reference to the visibility/epoch/note gate.
    #[inline]
    #[must_use]
    pub const fn gate(&self) -> &ScopeGate {
        &self.gate
    }

    /// Returns whether this tap is currently capturing samples.
    #[inline]
    #[must_use]
    pub fn is_visible(&self) -> bool {
        self.gate.is_visible()
    }

    /// Enables or disables capture. While `false`, pushes return after one relaxed load.
    ///
    /// Visibility transitions advance the logical clear cursor and clear any stale note
    /// stamp so re-enabling capture never splices pre-hide audio onto new audio.
    pub fn set_visible(&self, visible: bool) {
        if visible {
            if !self.gate.is_visible() {
                let pos = self
                    .write_head
                    .0
                    .load(Ordering::Acquire)
                    .max(self.write_pos.0.load(Ordering::Acquire));
                self.clear_pos.store(pos, Ordering::Release);
                self.gate.clear_note();
                self.gate.set_visible(true);
            }
        } else if self.gate.is_visible() {
            self.gate.set_visible(false);
            let pos = self
                .write_head
                .0
                .load(Ordering::Acquire)
                .max(self.write_pos.0.load(Ordering::Acquire));
            self.clear_pos.store(pos, Ordering::Release);
            self.gate.clear_note();
        }
    }

    /// Returns the gate epoch counter.
    #[inline]
    #[must_use]
    pub fn epoch(&self) -> u64 {
        self.gate.epoch()
    }

    /// Total number of frames written while visible.
    #[inline]
    #[must_use]
    pub fn written_samples(&self) -> u64 {
        self.write_pos.0.load(Ordering::Acquire)
    }

    /// Stamps the current write position as a note-on trigger (plus `block_offset`).
    ///
    /// Wait-free and allocation-free, safe on the audio thread. When hidden, returns
    /// immediately after a single relaxed load.
    #[inline]
    pub fn mark_note_offset(&self, block_offset: u64) {
        if !self.gate.is_visible() {
            return;
        }
        let pos = self.write_pos.0.load(Ordering::Relaxed);
        self.gate.mark_note(pos.wrapping_add(block_offset));
    }

    /// Logically empties the ring buffer without resetting the monotonic sample clock.
    pub fn clear(&self) {
        let pos = self.write_pos.0.load(Ordering::Acquire);
        self.clear_pos.store(pos, Ordering::Release);
        self.gate.clear_note();
        self.gate.bump_epoch();
    }

    /// Pushes a mono audio block onto the ring buffer.
    ///
    /// Wait-free, lock-free, and zero-allocation. When hidden (`!self.is_visible()`), this
    /// executes a single relaxed atomic load and returns immediately without advancing
    /// [`Self::written_samples`].
    #[inline]
    pub fn push_block(&self, mono: &[f32]) {
        if !self.gate.is_visible() {
            return;
        }
        if mono.is_empty() {
            return;
        }
        let mut pos = self.write_pos.0.load(Ordering::Relaxed);
        let next = pos.wrapping_add(mono.len() as u64);
        self.write_head.0.store(next, Ordering::Relaxed);
        fence(Ordering::Release);
        let mask = self.mask;
        for &s in mono {
            self.buf[(pos as usize) & mask].store(pack_stereo(s, s), Ordering::Relaxed);
            pos = pos.wrapping_add(1);
        }
        self.write_pos.0.store(next, Ordering::Release);
    }

    /// Pushes a stereo audio block onto the ring buffer.
    ///
    /// Processes `left.len().min(right.len())` frames so mismatched slice lengths never
    /// panic or desync channels. Wait-free, lock-free, and zero-allocation. When hidden
    /// (`!self.is_visible()`), executes a single relaxed atomic load and returns immediately.
    #[inline]
    pub fn push_stereo(&self, left: &[f32], right: &[f32]) {
        if !self.gate.is_visible() {
            return;
        }
        let count = left.len().min(right.len());
        if count == 0 {
            return;
        }
        let mut pos = self.write_pos.0.load(Ordering::Relaxed);
        let next = pos.wrapping_add(count as u64);
        self.write_head.0.store(next, Ordering::Relaxed);
        fence(Ordering::Release);
        let mask = self.mask;
        for (&l, &r) in left[..count].iter().zip(&right[..count]) {
            self.buf[(pos as usize) & mask].store(pack_stereo(l, r), Ordering::Relaxed);
            pos = pos.wrapping_add(1);
        }
        self.write_pos.0.store(next, Ordering::Release);
    }

    /// Copies up to `max_frames` of the most recent stereo samples into reusable caller buffers.
    pub fn snapshot_stereo_into(
        &self,
        max_frames: usize,
        left_out: &mut Vec<f32>,
        right_out: &mut Vec<f32>,
    ) -> SnapshotMeta {
        left_out.clear();
        right_out.clear();
        if max_frames == 0 {
            let end = self.write_pos.0.load(Ordering::Acquire);
            return SnapshotMeta {
                start_sample: end,
                end_sample: end,
                wrapped: false,
            };
        }
        let end = self.write_pos.0.load(Ordering::Acquire);
        let floor = self.clear_pos.load(Ordering::Acquire);
        let avail = end.saturating_sub(floor).min(self.capacity as u64) as usize;
        let count = avail.min(max_frames);
        let start = end.wrapping_sub(count as u64);
        left_out.reserve(count);
        right_out.reserve(count);
        let mask = self.mask;
        for i in 0..count {
            let idx = (start.wrapping_add(i as u64) as usize) & mask;
            let (l, r) = unpack_stereo(self.buf[idx].load(Ordering::Relaxed));
            left_out.push(l);
            right_out.push(r);
        }
        fence(Ordering::Acquire);
        let head_after = self.write_head.0.load(Ordering::Relaxed);
        let wrapped = head_after.wrapping_sub(start) > self.capacity as u64;
        SnapshotMeta {
            start_sample: start,
            end_sample: end,
            wrapped,
        }
    }

    /// Copies up to `max_frames` of the most recent left/mono samples into `out`.
    pub fn snapshot_mono_into(&self, max_frames: usize, out: &mut Vec<f32>) -> SnapshotMeta {
        out.clear();
        if max_frames == 0 {
            let end = self.write_pos.0.load(Ordering::Acquire);
            return SnapshotMeta {
                start_sample: end,
                end_sample: end,
                wrapped: false,
            };
        }
        let end = self.write_pos.0.load(Ordering::Acquire);
        let floor = self.clear_pos.load(Ordering::Acquire);
        let avail = end.saturating_sub(floor).min(self.capacity as u64) as usize;
        let count = avail.min(max_frames);
        let start = end.wrapping_sub(count as u64);
        out.reserve(count);
        let mask = self.mask;
        for i in 0..count {
            let idx = (start.wrapping_add(i as u64) as usize) & mask;
            let (l, _) = unpack_stereo(self.buf[idx].load(Ordering::Relaxed));
            out.push(l);
        }
        fence(Ordering::Acquire);
        let head_after = self.write_head.0.load(Ordering::Relaxed);
        let wrapped = head_after.wrapping_sub(start) > self.capacity as u64;
        SnapshotMeta {
            start_sample: start,
            end_sample: end,
            wrapped,
        }
    }
}

/// Peak-preserving min/max + RMS envelope reducer.
///
/// Every bucket covers a contiguous integer slice of the input with zero skipped samples,
/// guaranteeing that even a single 1-sample transient is never dropped at any column count
/// or zoom window.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScopeReducer;

impl ScopeReducer {
    /// Creates a new [`ScopeReducer`].
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Reduces `samples` into `columns` peak-preserving [`Span`] entries
    /// (`[min, max, -rms, +rms]`), reusing `out`.
    pub fn reduce_into(&self, samples: &[f32], columns: usize, out: &mut Vec<Span>) {
        out.clear();
        let n = samples.len();
        if n == 0 || columns == 0 {
            return;
        }
        out.reserve(columns);
        if n < columns {
            for col in 0..columns {
                let idx = ((col as u128 * n as u128) / columns as u128) as usize;
                let v = finite_or_zero(samples[idx]);
                let rms = v.abs();
                out.push([v, v, -rms, rms]);
            }
            return;
        }
        for col in 0..columns {
            let start = ((col as u128 * n as u128) / columns as u128) as usize;
            let end = (((col + 1) as u128 * n as u128) / columns as u128) as usize;
            let bucket = &samples[start..end.max(start + 1).min(n)];
            out.push(reduce_bucket_span(bucket));
        }
    }

    /// Allocates and returns `columns` peak-preserving [`Span`] entries for `samples`.
    #[must_use]
    pub fn reduce(&self, samples: &[f32], columns: usize) -> Vec<Span> {
        let mut out = Vec::new();
        self.reduce_into(samples, columns, &mut out);
        out
    }

    /// Reduces a sub-range `samples[range_start..range_end]` into `columns` peak-preserving
    /// [`Span`] entries, clamping bounds safely.
    pub fn reduce_range_into(
        &self,
        samples: &[f32],
        range_start: usize,
        range_end: usize,
        columns: usize,
        out: &mut Vec<Span>,
    ) {
        let s = range_start.min(samples.len());
        let e = range_end.min(samples.len()).max(s);
        self.reduce_into(&samples[s..e], columns, out);
    }

    /// Reduces `samples` into `columns` signed `[min, max]` pairs (compatible with
    /// [`crate::signal_plot::waveform_thumbnail`] and [`PhaseScopeData::dry`]).
    pub fn reduce_minmax_into(&self, samples: &[f32], columns: usize, out: &mut Vec<[f32; 2]>) {
        out.clear();
        let n = samples.len();
        if n == 0 || columns == 0 {
            return;
        }
        out.reserve(columns);
        if n < columns {
            for col in 0..columns {
                let idx = ((col as u128 * n as u128) / columns as u128) as usize;
                let v = finite_or_zero(samples[idx]);
                out.push([v, v]);
            }
            return;
        }
        for col in 0..columns {
            let start = ((col as u128 * n as u128) / columns as u128) as usize;
            let end = (((col + 1) as u128 * n as u128) / columns as u128) as usize;
            let bucket = &samples[start..end.max(start + 1).min(n)];
            out.push(reduce_bucket_minmax(bucket));
        }
    }

    /// Returns the maximum absolute peak amplitude present in `spans`.
    #[must_use]
    pub fn peak_amplitude(spans: &[Span]) -> f32 {
        spans.iter().fold(0.0_f32, |acc, &[lo, hi, _, _]| {
            acc.max(lo.abs()).max(hi.abs())
        })
    }
}

#[inline]
fn reduce_bucket_span(bucket: &[f32]) -> Span {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    let mut sum_sq = 0.0_f64;
    let mut valid = 0usize;
    for &raw in bucket {
        if raw.is_finite() {
            lo = lo.min(raw);
            hi = hi.max(raw);
            sum_sq += f64::from(raw) * f64::from(raw);
            valid += 1;
        }
    }
    if valid == 0 {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let rms = (sum_sq / valid as f64).sqrt() as f32;
    [lo, hi, -rms, rms]
}

#[inline]
fn reduce_bucket_minmax(bucket: &[f32]) -> [f32; 2] {
    let mut lo = f32::INFINITY;
    let mut hi = f32::NEG_INFINITY;
    let mut valid = false;
    for &raw in bucket {
        if raw.is_finite() {
            lo = lo.min(raw);
            hi = hi.max(raw);
            valid = true;
        }
    }
    if valid { [lo, hi] } else { [0.0, 0.0] }
}

/// Trigger alignment mode for selecting the displayed window within a captured buffer.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ScopeTrigger {
    /// Displays the most recent window with no phase alignment.
    #[default]
    FreeRun,
    /// Locks the window start to a rising or falling zero crossing armed by `hysteresis`.
    ZeroCrossing { rising: bool, hysteresis: f32 },
    /// Aligns the window start to the atomic note-trigger sample stamp from [`ScopeGate`].
    NoteStart,
    /// Aligns the window start to integer multiples of `beats_per_window`.
    TempoSync { beats_per_window: f32 },
}

/// External timing metadata passed to [`ScopeTrigger::find`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct TriggerContext {
    /// Audio sample rate in Hz (used by [`ScopeTrigger::TempoSync`]).
    pub sample_rate: f32,
    /// Transport tempo in beats per minute (used by [`ScopeTrigger::TempoSync`]).
    pub bpm: f32,
    /// Musical beat position corresponding to sample `0` of the captured buffer.
    pub buffer_start_beat: f64,
    /// Absolute sample index corresponding to sample `0` of the captured buffer.
    pub buffer_start_sample: u64,
    /// Optional atomic note-on sample stamp read from [`ScopeGate::note_sample`].
    pub note_sample: Option<u64>,
}

/// Result of evaluating a [`ScopeTrigger`] against a captured buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriggerMatch {
    /// Starting sample index within the captured buffer.
    pub offset: usize,
    /// `true` if the trigger condition matched; `false` if it fell back to free-run.
    pub locked: bool,
}

impl ScopeTrigger {
    /// Finds the window start index in `samples` for a window of `window_len` samples.
    ///
    /// When the trigger cannot lock (e.g. silence, missing note stamp, or invalid tempo),
    /// falls back cleanly to the latest `window_len` samples with `locked: false`.
    #[must_use]
    pub fn find(self, samples: &[f32], window_len: usize, ctx: &TriggerContext) -> TriggerMatch {
        if samples.is_empty() {
            return TriggerMatch {
                offset: 0,
                locked: false,
            };
        }
        let max_start = samples.len().saturating_sub(window_len);
        match self {
            Self::FreeRun => TriggerMatch {
                offset: max_start,
                locked: true,
            },
            Self::ZeroCrossing { rising, hysteresis } => {
                let h = if hysteresis.is_finite() {
                    hysteresis.abs()
                } else {
                    0.0
                };
                match find_zero_crossing(samples, max_start, rising, h) {
                    Some(offset) => TriggerMatch {
                        offset,
                        locked: true,
                    },
                    None => TriggerMatch {
                        offset: max_start,
                        locked: false,
                    },
                }
            }
            Self::NoteStart => {
                if let Some(note_pos) = ctx.note_sample
                    && note_pos >= ctx.buffer_start_sample
                {
                    let rel = note_pos - ctx.buffer_start_sample;
                    if let Ok(offset) = usize::try_from(rel)
                        && offset <= max_start
                    {
                        return TriggerMatch {
                            offset,
                            locked: true,
                        };
                    }
                }
                TriggerMatch {
                    offset: max_start,
                    locked: false,
                }
            }
            Self::TempoSync { beats_per_window } => {
                match find_tempo_anchor(max_start, beats_per_window, ctx) {
                    Some(offset) => TriggerMatch {
                        offset,
                        locked: true,
                    },
                    None => TriggerMatch {
                        offset: max_start,
                        locked: false,
                    },
                }
            }
        }
    }
}

fn find_zero_crossing(
    samples: &[f32],
    max_start: usize,
    rising: bool,
    hysteresis: f32,
) -> Option<usize> {
    if max_start == 0 || samples.len() < 2 {
        return None;
    }
    let upper = max_start.min(samples.len() - 1);
    let use_hyst = hysteresis > 0.0;
    let mut prev = finite_or_zero(samples[0]);
    let mut armed = !use_hyst
        || if rising {
            prev <= -hysteresis
        } else {
            prev >= hysteresis
        };
    let mut last_match = None;

    for (i, &raw) in samples.iter().enumerate().take(upper + 1).skip(1) {
        let curr = finite_or_zero(raw);
        let crossed = if rising {
            prev < 0.0 && curr >= 0.0
        } else {
            prev > 0.0 && curr <= 0.0
        };
        if crossed && armed {
            last_match = Some(i);
            if use_hyst {
                armed = false;
            }
        }
        if use_hyst {
            if rising {
                if curr <= -hysteresis {
                    armed = true;
                }
            } else if curr >= hysteresis {
                armed = true;
            }
        }
        prev = curr;
    }
    last_match
}

fn find_tempo_anchor(
    max_start: usize,
    beats_per_window: f32,
    ctx: &TriggerContext,
) -> Option<usize> {
    if !beats_per_window.is_finite()
        || beats_per_window <= 0.0
        || !ctx.sample_rate.is_finite()
        || ctx.sample_rate <= 0.0
        || !ctx.bpm.is_finite()
        || ctx.bpm <= 0.0
        || !ctx.buffer_start_beat.is_finite()
    {
        return None;
    }
    let samples_per_beat = f64::from(ctx.sample_rate) * 60.0 / f64::from(ctx.bpm);
    let window_beats = f64::from(beats_per_window);
    let end_beat = ctx.buffer_start_beat + max_start as f64 / samples_per_beat;
    let grid_beat = (end_beat / window_beats).floor() * window_beats;
    let offset = ((grid_beat - ctx.buffer_start_beat) * samples_per_beat).round();
    if offset >= 0.0 && offset <= max_start as f64 {
        Some(offset as usize)
    } else {
        None
    }
}

/// Visual presentation mode for a [`ScopeFrame`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeFace {
    /// Full waveform with optional ghost trail and playhead marker.
    #[default]
    Wave,
    /// Stereo L/R vectorscope (goniometer) rotated 45° so mono sits vertically.
    Phase,
    /// Spectral magnitude bins overlay rendered as a filled curve.
    Spectrum,
    /// Compact rail sparkline with minimal chrome.
    Mini,
}

/// Configuration for [`ScopePipeline`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScopeConfig {
    /// Number of samples displayed in the triggered window.
    pub window_len: usize,
    /// Maximum number of samples pulled from [`ScopeTap`] per update to give the trigger
    /// engine lookback headroom.
    pub capture_len: usize,
    /// Trigger alignment strategy.
    pub trigger: ScopeTrigger,
    /// Number of prior envelopes retained as ghost trails for [`ScopeFace::Wave`].
    pub ghost_depth: usize,
    /// Maximum number of `(L, R)` coordinate pairs kept for [`ScopeFace::Phase`].
    pub max_phase_points: usize,
}

impl Default for ScopeConfig {
    fn default() -> Self {
        Self {
            window_len: 1024,
            capture_len: 4096,
            trigger: ScopeTrigger::FreeRun,
            ghost_depth: 0,
            max_phase_points: 512,
        }
    }
}

/// One reduced, trigger-aligned oscilloscope frame ready for rendering by any [`ScopeFace`].
#[derive(Debug, Clone, Default)]
pub struct ScopeFrame {
    /// Peak-preserving `[min, max, -rms, +rms]` spans for the active window.
    pub spans: Arc<[Span]>,
    /// Signed `[min, max]` buckets aligned with `spans` for thumbnail/phase adapters.
    pub buckets: Arc<[[f32; 2]]>,
    /// Previous envelopes retained for ghost trail rendering (oldest first).
    pub ghosts: Vec<Arc<[Span]>>,
    /// Normalized `(L, R)` coordinate pairs for [`ScopeFace::Phase`].
    pub xy_points: Arc<[[f32; 2]]>,
    /// Normalized stereo correlation in `-1..=1`, or `None` for silence.
    pub correlation: Option<f32>,
    /// Normalized spectrum magnitude bins in `0..=1` for [`ScopeFace::Spectrum`].
    pub spectrum: Arc<[(f32, f32)]>,
    /// Optional normalized playhead position in `0..=1`.
    pub playhead: Option<f32>,
    /// Result of the trigger search for this frame.
    pub trigger_match: Option<TriggerMatch>,
    /// Snapshot metadata from the underlying [`ScopeTap`].
    pub meta: SnapshotMeta,
}

impl ScopeFrame {
    /// Adapts this frame into [`PhaseScopeData`] for direct rendering with
    /// [`morf_kit::phase_scope`].
    #[must_use]
    pub fn to_phase_scope_data(
        &self,
        dry_buckets: Option<&[[f32; 2]]>,
        dry_corr: Option<f32>,
        style: &ScopeStyle,
        t: &Tokens,
    ) -> PhaseScopeData {
        let dry = dry_buckets.map_or_else(|| self.buckets.iter().copied().collect(), <[_]>::to_vec);
        PhaseScopeData {
            active: !self.spans.is_empty(),
            dry,
            wet: self.spans.iter().copied().collect(),
            dry_corr,
            wet_corr: self.correlation,
            dry_color: t.tone(style.ghost_tone),
            wet_color: t.tone(style.wave_tone),
            neg_phase_color: t.tone(Tone::Success),
            warn_color: t.tone(Tone::Warning),
            track_color: t.tone(Tone::Well),
            axis_color: t.tone(Tone::Hairline),
            ink_dim: t.tone(Tone::Dim),
        }
    }
}

/// Visual tokens and palette choices for [`scope_view`].
#[derive(Debug, Clone, Copy)]
pub struct ScopeStyle {
    /// Primary waveform / trace tone.
    pub wave_tone: Tone,
    /// RMS inner-core tone for [`crate::waveform`] faces.
    pub rms_tone: Tone,
    /// Ghost-trail tone.
    pub ghost_tone: Tone,
    /// Spectrum overlay tone.
    pub spectrum_tone: Tone,
    /// Optional playhead color override (defaults to `t.tone(Tone::Ink)`).
    pub playhead_color: Option<Color>,
    /// Optional three-stop horizontal gradient override for [`ScopeFace::Wave`].
    pub wave_gradient: Option<[Color; 3]>,
    /// Stroke width for vectorscope and spectrum curves.
    pub stroke_width: f32,
    /// Fill alpha under the spectrum curve (`0.0..=1.0`).
    pub spectrum_fill_alpha: f32,
}

impl Default for ScopeStyle {
    fn default() -> Self {
        Self {
            wave_tone: Tone::Accent,
            rms_tone: Tone::Ink,
            ghost_tone: Tone::Dim,
            spectrum_tone: Tone::Accent,
            playhead_color: None,
            wave_gradient: None,
            stroke_width: 1.5,
            spectrum_fill_alpha: 0.24,
        }
    }
}

/// Stateful UI-side pipeline uniting [`ScopeTap`], [`ScopeTrigger`], [`ScopeReducer`],
/// and ghost-trail history.
#[derive(Debug)]
pub struct ScopePipeline {
    tap: Arc<ScopeTap>,
    config: ScopeConfig,
    reducer: ScopeReducer,
    left_scratch: Vec<f32>,
    right_scratch: Vec<f32>,
    span_scratch: Vec<Span>,
    bucket_scratch: Vec<[f32; 2]>,
    frame: ScopeFrame,
    reduction_count: u64,
}

impl ScopePipeline {
    /// Creates a new pipeline observing `tap`.
    #[must_use]
    pub fn new(tap: Arc<ScopeTap>, config: ScopeConfig) -> Self {
        Self {
            tap,
            config,
            reducer: ScopeReducer::new(),
            left_scratch: Vec::new(),
            right_scratch: Vec::new(),
            span_scratch: Vec::new(),
            bucket_scratch: Vec::new(),
            frame: ScopeFrame::default(),
            reduction_count: 0,
        }
    }

    /// Returns the underlying capture tap.
    #[inline]
    #[must_use]
    pub fn tap(&self) -> &Arc<ScopeTap> {
        &self.tap
    }

    /// Returns the active configuration.
    #[inline]
    #[must_use]
    pub const fn config(&self) -> ScopeConfig {
        self.config
    }

    /// Replaces the configuration, trimming ghost history if `ghost_depth` shrank.
    pub fn set_config(&mut self, config: ScopeConfig) {
        self.config = config;
        if self.frame.ghosts.len() > config.ghost_depth {
            let excess = self.frame.ghosts.len() - config.ghost_depth;
            self.frame.ghosts.drain(0..excess);
        }
    }

    /// Number of reduction passes actually executed while visible.
    #[inline]
    #[must_use]
    pub const fn reduction_count(&self) -> u64 {
        self.reduction_count
    }

    /// Returns the most recently produced frame without pulling new samples.
    #[inline]
    #[must_use]
    pub const fn last_frame(&self) -> &ScopeFrame {
        &self.frame
    }

    /// Updates the optional spectrum overlay points (`(freq_norm, mag_norm)` in `0..=1`).
    pub fn set_spectrum_bins(&mut self, bins: &[f32]) {
        if bins.is_empty() {
            self.frame.spectrum = Arc::from([]);
            return;
        }
        let denom = bins.len().saturating_sub(1).max(1) as f32;
        let pts: Vec<(f32, f32)> = bins
            .iter()
            .enumerate()
            .map(|(i, &mag)| {
                let x = i as f32 / denom;
                let y = 1.0 - finite_or_zero(mag).clamp(0.0, 1.0);
                (x, y)
            })
            .collect();
        self.frame.spectrum = Arc::from(pts);
    }

    /// Sets the optional normalized playhead position (`0..=1`).
    pub fn set_playhead(&mut self, playhead: Option<f32>) {
        self.frame.playhead = playhead.map(|p| finite_or_zero(p).clamp(0.0, 1.0));
    }

    /// Captures, triggers, and reduces a new frame into `columns` peak-preserving columns.
    ///
    /// Returns `None` immediately when the underlying [`ScopeTap`] is hidden, performing
    /// zero snapshot copies, zero trigger scans, and zero reductions.
    pub fn update(&mut self, columns: usize, ctx: &TriggerContext) -> Option<&ScopeFrame> {
        if !self.tap.is_visible() {
            return None;
        }
        let capture_len = self.config.capture_len.max(self.config.window_len).max(1);
        let meta = self.tap.snapshot_stereo_into(
            capture_len,
            &mut self.left_scratch,
            &mut self.right_scratch,
        );
        self.frame.meta = meta;
        if self.left_scratch.is_empty() {
            self.frame.spans = Arc::from([]);
            self.frame.buckets = Arc::from([]);
            self.frame.xy_points = Arc::from([]);
            self.frame.correlation = None;
            self.frame.trigger_match = None;
            return Some(&self.frame);
        }

        let mut trig_ctx = *ctx;
        trig_ctx.buffer_start_sample = meta.start_sample;
        if trig_ctx.note_sample.is_none() {
            trig_ctx.note_sample = self.tap.gate().note_sample();
        }
        let window_len = self.config.window_len.max(1).min(self.left_scratch.len());
        let matched = self
            .config
            .trigger
            .find(&self.left_scratch, window_len, &trig_ctx);
        let start = matched.offset.min(self.left_scratch.len());
        let end = (start + window_len).min(self.left_scratch.len());
        let win_l = &self.left_scratch[start..end];
        let win_r = &self.right_scratch[start..end];

        if self.config.ghost_depth > 0 && !self.frame.spans.is_empty() {
            let prev = Arc::clone(&self.frame.spans);
            self.frame.ghosts.push(prev);
            if self.frame.ghosts.len() > self.config.ghost_depth {
                let excess = self.frame.ghosts.len() - self.config.ghost_depth;
                self.frame.ghosts.drain(0..excess);
            }
        }

        self.reducer
            .reduce_into(win_l, columns, &mut self.span_scratch);
        self.reducer
            .reduce_minmax_into(win_l, columns, &mut self.bucket_scratch);
        self.frame.spans = Arc::from(self.span_scratch.as_slice());
        self.frame.buckets = Arc::from(self.bucket_scratch.as_slice());
        self.frame.xy_points = Arc::from(decimate_xy(win_l, win_r, self.config.max_phase_points));
        self.frame.correlation = stereo_correlation(win_l, win_r);
        self.frame.trigger_match = Some(matched);
        self.reduction_count = self.reduction_count.wrapping_add(1);
        Some(&self.frame)
    }
}

fn decimate_xy(left: &[f32], right: &[f32], max_points: usize) -> Vec<[f32; 2]> {
    let n = left.len().min(right.len());
    if n == 0 || max_points == 0 {
        return Vec::new();
    }
    if n <= max_points {
        return left[..n]
            .iter()
            .zip(&right[..n])
            .map(|(&l, &r)| [finite_or_zero(l), finite_or_zero(r)])
            .collect();
    }
    (0..max_points)
        .map(|i| {
            let idx = ((i as u128 * n as u128) / max_points as u128) as usize;
            [finite_or_zero(left[idx]), finite_or_zero(right[idx])]
        })
        .collect()
}

fn stereo_correlation(left: &[f32], right: &[f32]) -> Option<f32> {
    let n = left.len().min(right.len());
    if n == 0 {
        return None;
    }
    let mut sum_lr = 0.0_f64;
    let mut sum_ll = 0.0_f64;
    let mut sum_rr = 0.0_f64;
    for (&raw_l, &raw_r) in left[..n].iter().zip(&right[..n]) {
        let l = f64::from(finite_or_zero(raw_l));
        let r = f64::from(finite_or_zero(raw_r));
        sum_lr += l * r;
        sum_ll += l * l;
        sum_rr += r * r;
    }
    let denom = (sum_ll * sum_rr).sqrt();
    if denom <= 1e-12 {
        None
    } else {
        Some((sum_lr / denom).clamp(-1.0, 1.0) as f32)
    }
}

/// Renders a [`ScopeFrame`] using the selected [`ScopeFace`], composing with existing
/// `morf-kit-data` drawing primitives (`signal_plot::waveform_thumbnail`, `waveform`,
/// `curve_filled`).
#[must_use]
pub fn scope_view(
    id: &str,
    t: &Tokens,
    frame: &ScopeFrame,
    face: ScopeFace,
    style: &ScopeStyle,
) -> El {
    match face {
        ScopeFace::Wave => {
            let mut layers = Vec::with_capacity(frame.ghosts.len() + 1);
            for ghost in &frame.ghosts {
                layers.push(
                    waveform(t, Arc::clone(ghost))
                        .peak(style.ghost_tone)
                        .rms(style.ghost_tone)
                        .el(),
                );
            }
            let base = t.tone(style.wave_tone);
            let grad =
                style
                    .wave_gradient
                    .unwrap_or([base.with_alpha(0.72), base, base.with_alpha(0.72)]);
            let playhead = style.playhead_color.unwrap_or_else(|| t.tone(Tone::Ink));
            layers.push(waveform_thumbnail(
                id,
                Arc::clone(&frame.buckets),
                frame.playhead,
                (grad[0], grad[1], grad[2], playhead),
                Some(1.0),
            ));
            stack(layers).w(Len::Pct(100.0)).h(Len::Pct(100.0))
        }
        ScopeFace::Phase => vectorscope(
            Arc::clone(&frame.xy_points),
            t.tone(style.wave_tone),
            t.tone(Tone::Hairline),
            style.stroke_width,
            t.stroke.hairline,
        ),
        ScopeFace::Spectrum => curve_filled(
            t,
            Arc::clone(&frame.spectrum),
            style.spectrum_tone,
            style.stroke_width,
            style.spectrum_fill_alpha,
        ),
        ScopeFace::Mini => waveform(t, Arc::clone(&frame.spans))
            .peak(style.wave_tone)
            .rms(style.rms_tone)
            .el(),
    }
}

/// Renders a [`ScopeFrame`] through [`morf_kit::phase_scope`] (circular optical waveform
/// lens with bipolar correlation meter).
#[must_use]
pub fn scope_phase_lens(
    t: &Tokens,
    frame: &ScopeFrame,
    dry_buckets: Option<&[[f32; 2]]>,
    dry_corr: Option<f32>,
    style: &ScopeStyle,
    key: u64,
) -> El {
    let data = Arc::new(frame.to_phase_scope_data(dry_buckets, dry_corr, style, t));
    phase_scope(data, key)
}

#[inline]
fn vectorscope_point(l: f32, r: f32, cx: f32, cy: f32, rad: f32) -> Point {
    let lc = l.clamp(-1.0, 1.0);
    let rc = r.clamp(-1.0, 1.0);
    // 45° goniometer rotation scaled by 0.5 so full-scale mono (1, 1) and anti-phase (-1, 1)
    // remain strictly within radius `rad` and the element rect.
    let px = cx + (rc - lc) * 0.5 * rad;
    let py = cy - (lc + rc) * 0.5 * rad;
    Point::new(px, py)
}

fn vectorscope(xy: Arc<[[f32; 2]]>, ink: Color, axis: Color, stroke_w: f32, hair: f32) -> El {
    let key = xy
        .iter()
        .fold(
            CanvasKey::new(0x7665_6374)
                .color(ink)
                .color(axis)
                .f32(stroke_w)
                .f32(hair)
                .u64(xy.len() as u64),
            |k, &[l, r]| k.f32(l).f32(r),
        )
        .finish();
    canvas_keyed(key, move |rect| {
        let cx = rect.x + rect.w * 0.5;
        let cy = rect.y + rect.h * 0.5;
        let rad = rect.w.min(rect.h) * 0.45;
        let mut draws = Vec::with_capacity(4);
        let grid = axis.with_alpha(0.45);
        draws.push(Draw::stroke(
            Path::polyline(&[Point::new(cx - rad, cy), Point::new(cx + rad, cy)]),
            solid(grid),
            stroke(hair, false),
        ));
        draws.push(Draw::stroke(
            Path::polyline(&[Point::new(cx, cy - rad), Point::new(cx, cy + rad)]),
            solid(grid),
            stroke(hair, false),
        ));
        let d = rad * std::f32::consts::FRAC_1_SQRT_2;
        draws.push(Draw::stroke(
            Path::polyline(&[Point::new(cx - d, cy + d), Point::new(cx + d, cy - d)]),
            solid(axis.with_alpha(0.28)),
            stroke(hair, false),
        ));
        draws.push(Draw::stroke(
            Path::polyline(&[Point::new(cx - d, cy - d), Point::new(cx + d, cy + d)]),
            solid(axis.with_alpha(0.28)),
            stroke(hair, false),
        ));
        if xy.len() >= 2 {
            // 45° goniometer rotation: mono (L == R) vertical, anti-phase (L == -R) horizontal.
            let points: Vec<(Point, f32)> = xy
                .iter()
                .map(|&[l, r]| (vectorscope_point(l, r, cx, cy, rad), stroke_w))
                .collect();
            draws.push(Draw::Polyline {
                points,
                paint: solid(ink),
                cap: Cap::Round,
            });
        }
        draws
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;
    use std::thread;

    /// Oracle 1: Hidden-scope zero-cost proof — when `set_visible(false)`, pushing 10,000
    /// mono and stereo blocks writes 0 ring samples and performs 0 reduction work.
    #[test]
    fn hidden_scope_writes_zero_samples_and_does_zero_reduction_work() {
        let tap = Arc::new(ScopeTap::new(4096));
        tap.set_visible(false);
        let mut pipeline = ScopePipeline::new(Arc::clone(&tap), ScopeConfig::default());
        let block = [0.25_f32; 64];

        for _ in 0..10_000 {
            tap.push_block(&block);
            tap.push_stereo(&block, &block);
        }

        assert_eq!(tap.written_samples(), 0);
        let mut out_l = Vec::new();
        let mut out_r = Vec::new();
        let meta = tap.snapshot_stereo_into(4096, &mut out_l, &mut out_r);
        assert!(meta.is_empty());
        assert!(out_l.is_empty() && out_r.is_empty());

        let ctx = TriggerContext::default();
        for _ in 0..100 {
            assert!(pipeline.update(128, &ctx).is_none());
        }
        assert_eq!(pipeline.reduction_count(), 0);
    }

    /// Oracle 2: Peak-preservation oracle — a single 1-sample impulse (`1.0` surrounded by
    /// `0.0`s) at EVERY sample index in a 4,096-sample buffer ALWAYS appears with amplitude
    /// `1.0` in the reduced 128-column envelope.
    #[test]
    fn single_sample_impulse_always_preserved_in_128_columns() {
        let reducer = ScopeReducer::new();
        let mut buf = vec![0.0_f32; 4096];
        let mut spans = Vec::with_capacity(128);
        let mut buckets = Vec::with_capacity(128);

        for idx in 0..4096 {
            buf[idx] = 1.0;
            reducer.reduce_into(&buf, 128, &mut spans);
            reducer.reduce_minmax_into(&buf, 128, &mut buckets);
            assert_eq!(spans.len(), 128);
            assert_eq!(buckets.len(), 128);
            let peak_span = ScopeReducer::peak_amplitude(&spans);
            let peak_bucket = buckets
                .iter()
                .fold(0.0_f32, |acc, &[lo, hi]| acc.max(lo.abs()).max(hi.abs()));
            assert!(
                (peak_span - 1.0).abs() <= f32::EPSILON,
                "impulse at {idx} vanished in spans: peak={peak_span}"
            );
            assert!(
                (peak_bucket - 1.0).abs() <= f32::EPSILON,
                "impulse at {idx} vanished in buckets: peak={peak_bucket}"
            );
            buf[idx] = 0.0;
        }
    }

    /// Negative impulse symmetry + upsampling (`N < columns`) preservation.
    #[test]
    fn negative_impulse_and_upsampled_impulse_preserved() {
        let reducer = ScopeReducer::new();
        let mut buf = vec![0.0_f32; 17];
        buf[9] = -1.0;
        let spans = reducer.reduce(&buf, 64);
        assert_eq!(spans.len(), 64);
        assert!(
            spans
                .iter()
                .any(|&[lo, _, _, _]| (lo + 1.0).abs() <= f32::EPSILON)
        );
    }

    /// Oracle 3: Trigger stability — a sine wave with `ZeroCrossing` trigger locks phase
    /// within ±1 sample across successive sliding windows.
    #[test]
    fn zero_crossing_trigger_locks_sine_phase_within_one_sample() {
        let sample_rate = 48_000.0_f32;
        let freq = 440.0_f32;
        let window_len = 512;
        let capture_len = 1024;
        let omega = TAU * freq / sample_rate;
        let total_samples = 8192;
        let stream: Vec<f32> = (0..total_samples)
            .map(|n| (omega * n as f32).sin())
            .collect();
        let trigger = ScopeTrigger::ZeroCrossing {
            rising: true,
            hysteresis: 0.1,
        };
        let ctx = TriggerContext::default();

        let mut base = 0usize;
        let mut first_phase: Option<f32> = None;
        while base + capture_len <= total_samples {
            let view = &stream[base..base + capture_len];
            let m = trigger.find(view, window_len, &ctx);
            assert!(m.locked, "expected lock at base={base}");
            let abs_idx = base + m.offset;
            let phase = (omega * abs_idx as f32).rem_euclid(TAU);
            // Distance on the unit circle from 0 phase, converted to samples.
            let wrapped_phase = if phase > std::f32::consts::PI {
                phase - TAU
            } else {
                phase
            };
            let phase_err_samples = wrapped_phase.abs() / omega;
            assert!(
                phase_err_samples <= 1.0,
                "phase error {phase_err_samples} samples exceeded ±1 at base={base}"
            );
            if let Some(ref0) = first_phase {
                let mut delta = (phase - ref0).abs();
                if delta > std::f32::consts::PI {
                    delta = TAU - delta;
                }
                assert!(
                    delta / omega <= 1.0,
                    "inter-window phase jitter {} samples exceeded ±1",
                    delta / omega
                );
            } else {
                first_phase = Some(phase);
            }
            base += 137; // prime hop so window never aligns accidentally with period
        }
    }

    /// NoteStart trigger snaps directly to the atomic sample stamp recorded on `ScopeGate`.
    #[test]
    fn note_start_trigger_aligns_to_atomic_note_stamp() {
        let tap = ScopeTap::new(1024);
        let zeros = [0.0_f32; 200];
        tap.push_block(&zeros);
        tap.mark_note_offset(0);
        let mut burst = vec![0.0_f32; 300];
        burst[0] = 0.9;
        tap.push_block(&burst);

        let mut buf = Vec::new();
        let meta = tap.snapshot_mono_into(1024, &mut buf);
        let ctx = TriggerContext {
            buffer_start_sample: meta.start_sample,
            note_sample: tap.gate().note_sample(),
            ..TriggerContext::default()
        };
        let m = ScopeTrigger::NoteStart.find(&buf, 256, &ctx);
        assert!(m.locked);
        assert_eq!(m.offset, 200);
        assert!((buf[m.offset] - 0.9).abs() <= f32::EPSILON);
    }

    /// TempoSync trigger aligns to exact integer multiples of `beats_per_window`.
    #[test]
    fn tempo_sync_trigger_locks_to_beat_grid() {
        let ctx = TriggerContext {
            sample_rate: 48_000.0,
            bpm: 120.0, // 24,000 samples per beat
            buffer_start_beat: 0.5,
            ..TriggerContext::default()
        };
        let buf = vec![0.0_f32; 30_000];
        let m = ScopeTrigger::TempoSync {
            beats_per_window: 0.5,
        }
        .find(&buf, 1000, &ctx);
        assert!(m.locked);
        // Latest 0.5-beat multiple <= 0.5 + 29000/24000 (≈ 1.7083) is 1.5 -> offset 24,000.
        assert_eq!(m.offset, 24_000);
    }

    /// RT-safety / concurrency stress test: concurrent producer & consumer never panic,
    /// handle mismatched stereo lengths and non-finite inputs, and never tear packed stereo
    /// `(x, -x)` pairs.
    #[test]
    fn rt_safe_ring_stress_preserves_stereo_pair_atomicity() {
        let tap = Arc::new(ScopeTap::new(256));
        let producer_tap = Arc::clone(&tap);
        let writer = thread::spawn(move || {
            let mut l = [0.0_f32; 64];
            let mut r = [0.0_f32; 64];
            for block_idx in 0..10_000_u32 {
                for i in 0..64_usize {
                    let v = (block_idx * 64 + i as u32) as f32 * 0.0001;
                    l[i] = v;
                    r[i] = -v;
                }
                producer_tap.push_stereo(&l, &r);
            }
            // Also exercise mismatched lengths and non-finite values without panicking.
            producer_tap.push_stereo(&[f32::NAN, 0.5], &[f32::INFINITY]);
        });

        let mut l_out = Vec::new();
        let mut r_out = Vec::new();
        for _ in 0..500 {
            let _ = tap.snapshot_stereo_into(256, &mut l_out, &mut r_out);
            assert_eq!(l_out.len(), r_out.len());
            for (&l, &r) in l_out.iter().zip(&r_out) {
                if l.is_finite() && r.is_finite() {
                    assert!(
                        (l + r).abs() <= f32::EPSILON,
                        "torn stereo pair observed: l={l}, r={r}"
                    );
                }
            }
        }
        writer.join().expect("producer thread panicked");
        assert!(tap.written_samples() > 10_000 * 64);
    }

    /// All four `ScopeFace` variants and `scope_phase_lens` build valid `El` trees and
    /// preserve ghost trails and correlation values.
    #[test]
    fn all_scope_faces_build_and_compose() {
        let tap = Arc::new(ScopeTap::new(1024));
        let left: Vec<f32> = (0..512).map(|i| (TAU * i as f32 / 64.0).sin()).collect();
        let right: Vec<f32> = left.iter().map(|&v| -v).collect();
        tap.push_stereo(&left, &right);

        let config = ScopeConfig {
            window_len: 512,
            capture_len: 1024,
            trigger: ScopeTrigger::FreeRun,
            ghost_depth: 2,
            max_phase_points: 128,
        };
        let mut pipeline = ScopePipeline::new(tap, config);
        pipeline.set_spectrum_bins(&[0.0, 0.5, 1.0, 0.25]);
        pipeline.set_playhead(Some(0.5));
        let ctx = TriggerContext::default();

        assert!(pipeline.update(64, &ctx).is_some());
        assert!(pipeline.update(64, &ctx).is_some());
        let frame = pipeline.last_frame();
        assert_eq!(frame.ghosts.len(), 1);
        assert_eq!(frame.spans.len(), 64);
        assert_eq!(frame.xy_points.len(), 128);
        assert!(
            frame.correlation.is_some_and(|c| (c + 1.0).abs() < 1e-4),
            "anti-phase stereo should have correlation -1.0: {:?}",
            frame.correlation
        );

        let t = Tokens::default();
        let style = ScopeStyle::default();
        for face in [
            ScopeFace::Wave,
            ScopeFace::Phase,
            ScopeFace::Spectrum,
            ScopeFace::Mini,
        ] {
            let _el = scope_view("scope-test", &t, frame, face, &style);
        }
        let _lens = scope_phase_lens(&t, frame, None, None, &style, 42);
    }

    /// Note: confirm zero-length / empty / NaN inputs never panic in `ScopePipeline`.
    #[test]
    fn hostile_inputs_never_panic() {
        let tap = Arc::new(ScopeTap::new(0));
        assert_eq!(tap.capacity(), 1);
        tap.push_block(&[]);
        tap.push_stereo(&[], &[1.0, 2.0]);
        tap.push_block(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY]);

        let mut pipeline = ScopePipeline::new(tap, ScopeConfig::default());
        let ctx = TriggerContext {
            sample_rate: 0.0,
            bpm: f32::NAN,
            buffer_start_beat: f64::INFINITY,
            buffer_start_sample: 0,
            note_sample: None,
        };
        assert!(pipeline.update(0, &ctx).is_some());
        assert!(
            !ScopeTrigger::TempoSync {
                beats_per_window: 0.0
            }
            .find(&[0.0; 16], 8, &ctx)
            .locked
        );
        assert!(
            !ScopeTrigger::ZeroCrossing {
                rising: true,
                hysteresis: f32::NAN
            }
            .find(&[0.0; 16], 8, &ctx)
            .locked
        );
    }

    /// Regression 1: Toggling visibility `true -> false -> true` discards pre-hide audio
    /// and ignores `mark_note_offset` called while hidden.
    #[test]
    fn visibility_toggle_discards_stale_audio_and_ignores_hidden_note_stamp() {
        let tap = ScopeTap::new(128);
        tap.push_block(&[0.75; 40]);
        tap.mark_note_offset(0);
        assert!(tap.gate().note_sample().is_some());

        tap.set_visible(false);
        assert!(tap.gate().note_sample().is_none());
        tap.mark_note_offset(5);
        assert!(tap.gate().note_sample().is_none());

        tap.set_visible(true);
        assert!(tap.gate().note_sample().is_none());

        let mut out_l = Vec::new();
        let mut out_r = Vec::new();
        let pre = tap.snapshot_stereo_into(128, &mut out_l, &mut out_r);
        assert!(pre.is_empty());
        assert!(out_l.is_empty() && out_r.is_empty());

        tap.push_block(&[-0.25; 12]);
        let post = tap.snapshot_stereo_into(128, &mut out_l, &mut out_r);
        assert_eq!(post.len(), 12);
        assert_eq!(out_l.len(), 12);
        assert!(out_l.iter().all(|&s| (s + 0.25).abs() <= f32::EPSILON));
    }

    /// Regression 2: Two-cursor seqlock flags `wrapped = true` when `write_head` advances
    /// past `start + capacity` even before `write_pos` catches up.
    #[test]
    fn seqlock_overrun_detects_in_flight_write_head_past_capacity() {
        let tap = ScopeTap::new(64);
        tap.push_block(&[0.5; 64]);
        let mut l = Vec::new();
        let mut r = Vec::new();

        // No overrun when write_head == write_pos == 64 (span == capacity).
        let clean = tap.snapshot_stereo_into(64, &mut l, &mut r);
        assert!(!clean.wrapped);
        assert_eq!(clean.start_sample, 0);
        assert_eq!(clean.end_sample, 64);

        // Simulate an in-flight writer starting an overwriting block past capacity.
        tap.write_head.0.store(65, Ordering::Release);
        let overrun_stereo = tap.snapshot_stereo_into(64, &mut l, &mut r);
        assert!(overrun_stereo.wrapped);
        let overrun_mono = tap.snapshot_mono_into(64, &mut l);
        assert!(overrun_mono.wrapped);
    }

    /// Regression 3a: Single-pass O(N) Schmitt `ZeroCrossing` ignores quiet dithered audio
    /// and does not re-trigger on post-crossing chatter bounce.
    #[test]
    fn zero_crossing_schmitt_rejects_quiet_dither_and_bounce_chatter() {
        let dither: Vec<f32> = (0..16_384)
            .map(|i| if i % 2 == 0 { -0.002 } else { 0.002 })
            .collect();
        let trig = ScopeTrigger::ZeroCrossing {
            rising: true,
            hysteresis: 0.05,
        };
        let ctx = TriggerContext::default();
        let quiet = trig.find(&dither, 1024, &ctx);
        assert!(!quiet.locked);

        // Single valid rising crossing at index 2, followed by small chatter crossing at index 4.
        let bounce = [-0.5_f32, -0.2, 0.01, -0.01, 0.02, 0.5, 0.6, 0.7, 0.8, 0.9];
        let matched = trig.find(&bounce, 4, &ctx);
        assert!(matched.locked);
        assert_eq!(matched.offset, 2);

        // Mirror check for falling crossings with chatter bounce.
        let fall_bounce = [
            0.5_f32, 0.2, -0.01, 0.01, -0.02, -0.5, -0.6, -0.7, -0.8, -0.9,
        ];
        let fall = ScopeTrigger::ZeroCrossing {
            rising: false,
            hysteresis: 0.05,
        }
        .find(&fall_bounce, 4, &ctx);
        assert!(fall.locked);
        assert_eq!(fall.offset, 2);
    }

    /// Regression 3b: `NoteStart` enforces `offset <= max_start` so slicing
    /// `&samples[m.offset..m.offset + window_len]` is always valid.
    #[test]
    fn note_start_beyond_max_start_falls_back_safely() {
        let buf = vec![0.0_f32; 100];
        let window_len = 40;
        let max_start = buf.len() - window_len; // 60
        let ctx = TriggerContext {
            buffer_start_sample: 1000,
            note_sample: Some(1075), // rel = 75 > max_start (60)
            ..TriggerContext::default()
        };
        let m = ScopeTrigger::NoteStart.find(&buf, window_len, &ctx);
        assert!(!m.locked);
        assert_eq!(m.offset, max_start);
        assert!(m.offset + window_len <= buf.len());

        // Exact boundary `rel == max_start` locks cleanly.
        let edge_ctx = TriggerContext {
            buffer_start_sample: 1000,
            note_sample: Some(1060),
            ..TriggerContext::default()
        };
        let edge = ScopeTrigger::NoteStart.find(&buf, window_len, &edge_ctx);
        assert!(edge.locked);
        assert_eq!(edge.offset, max_start);
    }

    /// Regression 4: Vectorscope projection keeps full-scale mono `(1, 1)` and anti-phase
    /// `(-1, 1)` strictly inside radius `rad` and the viewport rect.
    #[test]
    fn vectorscope_full_scale_stays_inside_rect() {
        let (x, y, w, h) = (10.0_f32, 20.0_f32, 200.0_f32, 160.0_f32);
        let cx = x + w * 0.5;
        let cy = y + h * 0.5;
        let rad = w.min(h) * 0.45;
        for [l, r] in [
            [1.0_f32, 1.0],
            [-1.0, -1.0],
            [-1.0, 1.0],
            [1.0, -1.0],
            [1.0, 0.0],
            [0.0, 1.0],
            [2.0, -2.0], // over-range input clamps cleanly
        ] {
            let p = vectorscope_point(l, r, cx, cy, rad);
            let dist = ((p.x - cx).powi(2) + (p.y - cy).powi(2)).sqrt();
            assert!(
                dist <= rad + 1e-4,
                "point ({l}, {r}) exceeded radius: dist={dist} > rad={rad}"
            );
            assert!(
                p.x > x && p.x < x + w && p.y > y && p.y < y + h,
                "point ({l}, {r}) escaped rect: ({}, {})",
                p.x,
                p.y
            );
        }
    }
}
