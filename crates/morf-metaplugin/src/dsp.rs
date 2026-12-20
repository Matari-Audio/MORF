#![forbid(unsafe_code)]

//! Real-time audio DSP for `morf-metaplugin`.
//!
//! 100% allocation-free, lock-free, denormal-safe, and NaN/Inf-sanitized across
//! sample rates `22050..=192000` Hz and block sizes `1..=4096`.

use std::f32::consts::PI;

use moose::prelude::*;

use crate::params::{FilterMode, MetapluginParams, MetapluginParamsParamId as P};

const MAX_CHANNELS: usize = 2;
const DENORMAL_FLOOR: f32 = 1.0e-25;
const SAMPLE_CLAMP: f32 = 16.0;

/// Flush NaN, +/-Inf, and subnormals to zero and keep samples bounded.
#[inline]
#[must_use]
pub fn sanitize_sample(x: f32) -> f32 {
    if !x.is_finite() || x.abs() < DENORMAL_FLOOR {
        0.0
    } else {
        x.clamp(-SAMPLE_CLAMP, SAMPLE_CLAMP)
    }
}

/// Smooth, bounded rational soft-clipper (allocation-free, no `NaN` on any finite input).
#[inline]
#[must_use]
fn soft_clip(x: f32) -> f32 {
    let x = x.clamp(-4.0, 4.0);
    let x2 = x * x;
    (x * (27.0 + x2)) / (27.0 + 9.0 * x2)
}

/// Zero-delay-feedback (TPT) 2-pole state-variable filter per channel.
#[derive(Debug, Clone, Copy, Default)]
struct SvfChannel {
    ic1eq: f32,
    ic2eq: f32,
}

impl SvfChannel {
    #[inline]
    fn reset(&mut self) {
        self.ic1eq = 0.0;
        self.ic2eq = 0.0;
    }

    #[inline]
    fn process(&mut self, v0: f32, g: f32, k: f32, mode: FilterMode) -> f32 {
        let a1 = 1.0 / (1.0 + g * (g + k));
        let a2 = g * a1;
        let a3 = g * a2;

        let v3 = v0 - self.ic2eq;
        let v1 = a1 * self.ic1eq + a2 * v3;
        let v2 = self.ic2eq + a2 * self.ic1eq + a3 * v3;

        self.ic1eq = sanitize_sample(2.0 * v1 - self.ic1eq);
        self.ic2eq = sanitize_sample(2.0 * v2 - self.ic2eq);

        match mode {
            FilterMode::LowPass => sanitize_sample(v2),
            FilterMode::BandPass => sanitize_sample(v1),
            FilterMode::HighPass => sanitize_sample(v0 - k * v1 - v2),
            FilterMode::SoftClipOnly => sanitize_sample(v0),
        }
    }
}

/// Audio-thread processor state for `MORF Metaplugin`.
#[derive(Debug, Clone, Copy)]
pub struct MetapluginProcessor {
    sample_rate: f64,
    gain_smoother: ParamSmoother,
    drive_smoother: ParamSmoother,
    mix_smoother: ParamSmoother,
    cutoff_smoother: ParamSmoother,
    resonance_smoother: ParamSmoother,
    filters: [SvfChannel; MAX_CHANNELS],
    /// Smoothly decaying MIDI note velocity accent (`0.0..=1.0`) modulating filter cutoff gently.
    midi_accent: f32,
    waveform_stride: u32,
    waveform_phase: u32,
}

impl MetapluginProcessor {
    #[must_use]
    pub fn new(params: &MetapluginParams, sample_rate: f64) -> Self {
        let safe_sr = if sample_rate.is_finite() && sample_rate > 0.0 {
            sample_rate.clamp(8_000.0, 384_000.0)
        } else {
            48_000.0
        };
        let stride = ((safe_sr / 1_500.0).round() as u32).max(1);
        let mut proc = Self {
            sample_rate: safe_sr,
            gain_smoother: ParamSmoother::default(),
            drive_smoother: ParamSmoother::default(),
            mix_smoother: ParamSmoother::default(),
            cutoff_smoother: ParamSmoother::default(),
            resonance_smoother: ParamSmoother::default(),
            filters: [SvfChannel::default(); MAX_CHANNELS],
            midi_accent: 0.0,
            waveform_stride: stride,
            waveform_phase: 0,
        };
        proc.reset(params);
        proc
    }

    /// Snap all smoothers and clear filter state. 100% RT-safe, zero allocations.
    pub fn reset(&mut self, params: &MetapluginParams) {
        self.gain_smoother.reset(&params.gain_db, self.sample_rate);
        self.drive_smoother.reset(&params.drive, self.sample_rate);
        self.mix_smoother.reset(&params.mix, self.sample_rate);
        self.cutoff_smoother
            .reset(&params.cutoff_hz, self.sample_rate);
        self.resonance_smoother
            .reset(&params.resonance, self.sample_rate);
        for f in &mut self.filters {
            f.reset();
        }
        self.midi_accent = 0.0;
        self.waveform_phase = 0;
        params.midi.reset();
    }

    /// Process one audio + MIDI block on the audio thread (zero allocations, denormal-safe).
    pub fn process_block(
        &mut self,
        params: &MetapluginParams,
        buffer: &mut AudioBuffer<'_>,
        events: &EventList,
        context: &mut ProcessContext,
    ) -> ProcessStatus {
        let num_samples = buffer.num_samples();
        let channels = buffer.channels().min(MAX_CHANNELS);
        let bypassed = params.bypass.value();
        let mode = params.mode.value();
        let sr = self.sample_rate as f32;
        let max_cutoff = (0.45 * sr).max(20.0);
        let accent_decay = (-1.0 / (0.18 * sr)).exp();

        let mut next_event = 0usize;
        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;

        for i in 0..num_samples {
            while let Some(event) = events.get(next_event) {
                if event.sample_offset as usize > i {
                    break;
                }
                match &event.body {
                    EventBody::NoteOn { note, velocity, .. } => {
                        params.midi.record_note_on(*note);
                        let vel = (f32::from(*velocity) / 127.0).clamp(0.0, 1.0);
                        self.midi_accent = self.midi_accent.max(vel);
                    }
                    EventBody::NoteOff { .. } => {
                        params.midi.record_note_off();
                    }
                    _ => {}
                }
                next_event += 1;
            }

            let gain_db = self.gain_smoother.next(&params.gain_db);
            let drive = self.drive_smoother.next(&params.drive).clamp(0.0, 1.0);
            let mix = self.mix_smoother.next(&params.mix).clamp(0.0, 1.0);
            let base_cutoff = self.cutoff_smoother.next(&params.cutoff_hz);
            let resonance = self
                .resonance_smoother
                .next(&params.resonance)
                .clamp(0.0, 0.95);

            // MIDI velocity gently lifts filter cutoff up to +0.5 octave while active.
            let cutoff = (base_cutoff * (1.0 + 0.5 * self.midi_accent)).clamp(20.0, max_cutoff);
            let g = (PI * cutoff / sr).tan().clamp(1.0e-5, 8.0);
            let k = (2.0 - 1.9 * resonance).clamp(0.1, 2.0);
            let gain_lin = db_to_linear(gain_db);
            let drive_gain = 1.0 + drive * 7.0;

            self.midi_accent = sanitize_sample(self.midi_accent * accent_decay);

            let mut mono_sum = 0.0f32;
            for (ch, filter) in self.filters.iter_mut().enumerate().take(channels) {
                let (inp, out) = buffer.io(ch);
                let dry = sanitize_sample(inp[i]);
                let sample = if bypassed {
                    dry
                } else {
                    let filtered = filter.process(dry, g, k, mode);
                    let driven = if drive > 1.0e-4 || mode == FilterMode::SoftClipOnly {
                        soft_clip(filtered * drive_gain) / (1.0 + 0.25 * drive)
                    } else {
                        filtered
                    };
                    let wet = sanitize_sample(driven * gain_lin);
                    sanitize_sample(dry + (wet - dry) * mix)
                };
                out[i] = sample;
                let abs = sample.abs();
                if ch == 0 {
                    peak_l = peak_l.max(abs);
                } else {
                    peak_r = peak_r.max(abs);
                }
                mono_sum += sample;
            }

            // Extra channels beyond stereo (if any) are sanitized passthrough.
            for ch in channels..buffer.channels() {
                let (inp, out) = buffer.io(ch);
                out[i] = sanitize_sample(inp[i]);
            }

            self.waveform_phase = self.waveform_phase.wrapping_add(1);
            if self.waveform_phase >= self.waveform_stride {
                self.waveform_phase = 0;
                let denom = channels.max(1) as f32;
                params.waveform.push(mono_sum / denom);
            }
        }

        // Drain any remaining events at or past the end of the block.
        while let Some(event) = events.get(next_event) {
            match &event.body {
                EventBody::NoteOn { note, velocity, .. } => {
                    params.midi.record_note_on(*note);
                    let vel = (f32::from(*velocity) / 127.0).clamp(0.0, 1.0);
                    self.midi_accent = self.midi_accent.max(vel);
                }
                EventBody::NoteOff { .. } => {
                    params.midi.record_note_off();
                }
                _ => {}
            }
            next_event += 1;
        }

        params.waveform.store_peaks(peak_l, peak_r);

        if buffer.num_output_channels() >= 1 {
            context.set_meter(P::MeterLeft, peak_l);
        }
        if buffer.num_output_channels() >= 2 {
            context.set_meter(P::MeterRight, peak_r);
        } else if buffer.num_output_channels() == 1 {
            context.set_meter(P::MeterRight, peak_l);
        }

        ProcessStatus::Normal
    }
}
