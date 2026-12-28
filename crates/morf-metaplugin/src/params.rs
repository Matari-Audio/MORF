#![forbid(unsafe_code)]

//! Automatable parameters, lock-free audio telemetry, and persisted UI state for `morf-metaplugin`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use moose::prelude::*;

/// Number of samples retained in the lock-free audio waveform ring for the editor canvas.
pub const WAVEFORM_POINTS: usize = 64;

/// Default note text persisted alongside parameters in host state.
pub const DEFAULT_NOTE_TEXT: &str = "MORF 2 Stress Fixture";

/// Stepped processing mode selectable from host automation or the editor UI.
#[derive(Debug, ParamEnum)]
pub enum FilterMode {
    #[name = "Low Pass"]
    LowPass,
    #[name = "Band Pass"]
    BandPass,
    #[name = "High Pass"]
    HighPass,
    #[name = "Soft Clip"]
    SoftClipOnly,
}

/// Lock-free fixed-size waveform ring buffer shared between the audio thread and UI thread.
#[derive(Debug)]
pub struct WaveformRing {
    samples: [AtomicU32; WAVEFORM_POINTS],
    write_idx: AtomicU32,
    peak_l: AtomicU32,
    peak_r: AtomicU32,
    peak_gen: AtomicU64,
}

impl Default for WaveformRing {
    fn default() -> Self {
        Self {
            samples: std::array::from_fn(|_| AtomicU32::new(0.0f32.to_bits())),
            write_idx: AtomicU32::new(0),
            peak_l: AtomicU32::new(0.0f32.to_bits()),
            peak_r: AtomicU32::new(0.0f32.to_bits()),
            peak_gen: AtomicU64::new(0),
        }
    }
}

impl WaveformRing {
    /// Wait-free audio-thread sample publish (single-producer).
    ///
    /// Writes the sample slot before Release-publishing the incremented head so
    /// a concurrent UI `snapshot()` Acquire-load never reads a stale newest slot.
    #[inline]
    pub fn push(&self, sample: f32) {
        let clamped = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        let head = self.write_idx.load(Ordering::Relaxed);
        let slot = (head as usize) % WAVEFORM_POINTS;
        self.samples[slot].store(clamped.to_bits(), Ordering::Relaxed);
        self.write_idx
            .store(head.wrapping_add(1), Ordering::Release);
    }

    /// Wait-free audio-thread stereo peak publish.
    #[inline]
    pub fn store_peaks(&self, left: f32, right: f32) {
        let l = if left.is_finite() {
            left.clamp(0.0, 4.0)
        } else {
            0.0
        };
        let r = if right.is_finite() {
            right.clamp(0.0, 4.0)
        } else {
            0.0
        };
        self.peak_l.store(l.to_bits(), Ordering::Relaxed);
        self.peak_r.store(r.to_bits(), Ordering::Relaxed);
        self.peak_gen.fetch_add(1, Ordering::Release);
    }

    /// Monotonic generation bumped on every wait-free audio-thread [`Self::store_peaks`] call.
    #[inline]
    #[must_use]
    pub fn peak_generation(&self) -> u64 {
        self.peak_gen.load(Ordering::Acquire)
    }

    /// Consume newly published stereo peaks if a newer generation arrived since `last_gen`.
    ///
    /// Returns `None` once audio processing stops so UI meters decay to silence (0 Hz idle)
    /// instead of re-reading stale peaks indefinitely.
    #[inline]
    #[must_use]
    pub fn take_peaks_if_updated(&self, last_gen: &mut u64) -> Option<(f32, f32)> {
        let generation = self.peak_gen.load(Ordering::Acquire);
        if generation == *last_gen {
            return None;
        }
        *last_gen = generation;
        Some((
            f32::from_bits(self.peak_l.load(Ordering::Relaxed)),
            f32::from_bits(self.peak_r.load(Ordering::Relaxed)),
        ))
    }

    /// Read latest stereo peaks on the UI thread.
    #[must_use]
    pub fn peaks(&self) -> (f32, f32) {
        (
            f32::from_bits(self.peak_l.load(Ordering::Relaxed)),
            f32::from_bits(self.peak_r.load(Ordering::Relaxed)),
        )
    }

    /// Snapshot the ring in chronological order (oldest -> newest) for UI drawing.
    #[must_use]
    pub fn snapshot(&self) -> [f32; WAVEFORM_POINTS] {
        let head = self.write_idx.load(Ordering::Acquire) as usize % WAVEFORM_POINTS;
        let mut out = [0.0f32; WAVEFORM_POINTS];
        for (i, dst) in out.iter_mut().enumerate() {
            let src = (head + i) % WAVEFORM_POINTS;
            *dst = f32::from_bits(self.samples[src].load(Ordering::Relaxed));
        }
        out
    }
}

/// Lock-free MIDI note activity telemetry shared from audio to UI.
#[derive(Debug, Default)]
pub struct MidiTelemetry {
    last_note: AtomicU32,
    active_notes: AtomicU32,
    note_count: AtomicU32,
}

impl MidiTelemetry {
    #[inline]
    pub fn record_note_on(&self, note: u8) {
        self.last_note.store(u32::from(note), Ordering::Relaxed);
        self.active_notes.fetch_add(1, Ordering::Relaxed);
        self.note_count.fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub fn record_note_off(&self) {
        let mut cur = self.active_notes.load(Ordering::Relaxed);
        while cur > 0 {
            match self.active_notes.compare_exchange_weak(
                cur,
                cur - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(next) => cur = next,
            }
        }
    }

    #[inline]
    pub fn reset(&self) {
        self.active_notes.store(0, Ordering::Relaxed);
    }

    #[must_use]
    pub fn last_note(&self) -> u8 {
        (self.last_note.load(Ordering::Relaxed) & 0x7f) as u8
    }

    #[must_use]
    pub fn active_notes(&self) -> u32 {
        self.active_notes.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn note_count(&self) -> u32 {
        self.note_count.load(Ordering::Relaxed)
    }
}

/// Complete parameter + persisted UI state store for `MORF Metaplugin`.
#[derive(Params)]
pub struct MetapluginParams {
    #[param(
        name = "Gain",
        short_name = "Gain",
        range = "linear(-48, 12)",
        default = 0.0,
        unit = "dB",
        smooth = "exp(5)"
    )]
    pub gain_db: FloatParam,

    #[param(
        name = "Drive",
        short_name = "Drive",
        range = "linear(0, 1)",
        default = 0.2,
        smooth = "exp(5)"
    )]
    pub drive: FloatParam,

    #[param(
        name = "Mix",
        short_name = "Mix",
        range = "linear(0, 1)",
        default = 1.0,
        smooth = "exp(5)"
    )]
    pub mix: FloatParam,

    #[param(
        name = "Filter Cutoff",
        short_name = "Cutoff",
        range = "log(20, 20000)",
        default = 6400.0,
        unit = "Hz",
        smooth = "exp(5)"
    )]
    pub cutoff_hz: FloatParam,

    #[param(
        name = "Resonance",
        short_name = "Reso",
        range = "linear(0, 0.95)",
        default = 0.25,
        smooth = "exp(5)"
    )]
    pub resonance: FloatParam,

    #[param(name = "Mode", short_name = "Mode", default = 0)]
    pub mode: EnumParam<FilterMode>,

    #[param(name = "Bypass", short_name = "Bypass", default = false)]
    pub bypass: BoolParam,

    #[meter]
    pub meter_left: MeterSlot,

    #[meter]
    pub meter_right: MeterSlot,

    /// Persisted active UI tab index (`0 = Main`, `1 = Strokes & Text`, `2 = Presets`).
    #[persist]
    pub active_tab: AtomicCell<u32>,

    /// Persisted free-form note text edited via the UI text field and IME path.
    #[persist]
    pub note_text: Mutex<String>,

    /// Persisted selected factory preset index (`0..3`).
    #[persist]
    pub preset_index: AtomicCell<u32>,

    /// Lock-free audio waveform ring buffer for the live editor canvas.
    #[skip]
    pub waveform: WaveformRing,

    /// Lock-free MIDI note activity counters.
    #[skip]
    pub midi: MidiTelemetry,
}

impl std::fmt::Debug for MetapluginParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MetapluginParams")
            .field("gain_db", &self.gain_db.value())
            .field("drive", &self.drive.value())
            .field("mix", &self.mix.value())
            .field("cutoff_hz", &self.cutoff_hz.value())
            .field("resonance", &self.resonance.value())
            .field("mode", &self.mode.value())
            .field("bypass", &self.bypass.value())
            .field("active_tab", &self.active_tab_index())
            .field("preset_index", &self.preset_index.load())
            .finish()
    }
}

impl MetapluginParams {
    /// Read the persisted note text without panicking on poisoned locks.
    #[must_use]
    pub fn note_text_string(&self) -> String {
        let s = self
            .note_text
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if s.is_empty() {
            DEFAULT_NOTE_TEXT.to_string()
        } else {
            s
        }
    }

    /// Update the persisted note text.
    pub fn set_note_text(&self, text: impl Into<String>) {
        let mut guard = self.note_text.lock().unwrap_or_else(|e| e.into_inner());
        *guard = text.into();
    }

    /// Read the clamped active tab index (`0..=2`).
    #[must_use]
    pub fn active_tab_index(&self) -> u32 {
        self.active_tab.load().min(2)
    }

    /// Persist the active tab index (`0..=2`).
    pub fn set_active_tab_index(&self, tab: u32) {
        self.active_tab.store(tab.min(2));
    }
}
