//! One oscilloscope and waveform display: up to four traces, several styles, one shader.
//!
//! It draws lines by their distance to each pixel, so they are smooth at any slope, and moves by
//! parts of a pixel. The GPU and the CPU renderer each run the same source by their own route.
//! Grid, axes, handles and playheads are elements over or under it, so they do not redraw with it.

use std::collections::VecDeque;

use morf::geometry::{Point, Rect};
use morf::prelude::{Color, El, Len, MotionPolicy, Ui, block};
use morf::raw::{CanvasKey, ColorStop, Draw, Path, canvas_keyed};
use morf::{ShaderData, ShaderFill};
use morf_kit::paint::{solid, stroke};
use morf_kit::{Tokens, Tone};

use crate::trace::{BLANK, Shape, Trace, View};

/// Traces that one scope can show.
pub const TRACES: usize = 4;
/// Maximum retained historical snapshots inside [`PhosphorPersistence`].
const PHOSPHOR_RING_CAP: usize = 6;
/// Trail slots available underneath the live trace within one [`SignalScope`] quad.
const PHOSPHOR_MAX_TRAIL_LINES: usize = TRACES - 1;
/// Peak amplitude floor below which a frame counts as silence and does not spawn a trail.
const PHOSPHOR_SILENCE_EPS: f32 = 1e-4;
/// Exponential phosphor decay steepness (reaches exact `0.0` at `age == decay_secs`).
const PHOSPHOR_DECAY_K: f32 = 3.2;
/// Widest row of the data grid. Longer traces fold.
const FOLD: usize = 1024;
/// Rows of the data grid for one trace.
const LANES: usize = 9;

#[derive(Clone, Copy, morf_shade::Params)]
struct Scope {
    grid: [f32; 4],
    map: [f32; 4],
    body: [f32; 4],
    light: [f32; 4],
    mode: [f32; 4],
    half: [f32; 4],
    ink0: [f32; 4],
    ink1: [f32; 4],
    ink2: [f32; 4],
    ink3: [f32; 4],
    fills: [f32; 4],
    added: [f32; 4],
    cut: [f32; 4],
    kept: [f32; 4],
    place: [f32; 4],
    turn: [f32; 4],
}

static SCOPE: ShaderFill<Scope> = morf_shade::shader! {
    name: "signal-scope",
    params: Scope,
    file: "src/shaders/signal_scope.wgsl",
};

/// Which side of the line has light.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Glow {
    #[default]
    Off,
    /// Towards the centre, within the shape.
    Inner,
    /// Away from it.
    Outer,
    Both,
}

impl Glow {
    pub const ALL: [Self; 4] = [Self::Off, Self::Inner, Self::Outer, Self::Both];
    /// Their names, for a picker.
    pub const NAMES: [&str; 4] = ["Off", "Inner", "Outer", "Both"];

    /// How strong it is `[inside, outside]`: enough to lift the line, not to hide it.
    const fn light(self) -> [f32; 2] {
        match self {
            Self::Off => [0.0, 0.0],
            Self::Inner => [0.5, 0.0],
            Self::Outer => [0.0, 0.3],
            Self::Both => [0.5, 0.3],
        }
    }
}

/// How a scope looks. Start from one of the named ones and change what differs. All amounts are
/// `0..=1`, lengths are logical px.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
    /// Fill between a trace and the centre.
    pub fill: f32,
    /// Fill between the ends of an envelope.
    pub envelope: f32,
    /// Denser fill up to the effective value.
    pub core: f32,
    /// How far the fill fades towards the centre.
    pub fade: f32,
    /// Light along the line, and how far it reaches.
    pub glow: Glow,
    pub glow_radius: f32,
    /// Like the beam of a tube: less light where the wave is fast, more where it stays.
    pub beam: f32,
    /// Bars instead of a line: `(from one to the next, width)`.
    pub bars: Option<(f32, f32)>,
    /// A stem this wide from the centre to each sample, with a dot on it, where samples are far
    /// enough apart for it. Below that, the [`Self::bars`] or the line.
    pub stems: Option<f32>,
}

impl Look {
    /// A line over a quiet fill. Right for most places.
    pub const CLEAN: Self = Self {
        fill: 0.30,
        envelope: 0.34,
        core: 0.30,
        fade: 0.0,
        glow: Glow::Off,
        glow_radius: 10.0,
        beam: 0.0,
        bars: None,
        stems: None,
    };
    /// Only the line.
    pub const LINE: Self = Self {
        fill: 0.0,
        core: 0.0,
        ..Self::CLEAN
    };
    /// A body that gets denser outwards, with light along its edge, for a still sample.
    pub const STUDIO: Self = Self {
        fill: 0.55,
        envelope: 0.20,
        core: 0.12,
        fade: 0.85,
        glow: Glow::Inner,
        ..Self::CLEAN
    };
    /// The tube of an analogue oscilloscope.
    pub const PHOSPHOR: Self = Self {
        fill: 0.0,
        envelope: 0.75,
        core: 0.0,
        beam: 1.0,
        ..Self::CLEAN
    };
    /// Rounded bars, for a small overview.
    pub const BARS: Self = Self {
        fill: 0.90,
        bars: Some((5.0, 3.0)),
        ..Self::CLEAN
    };
    /// The samples themselves close up, [`Self::BARS`] further out.
    pub const SAMPLES: Self = Self {
        stems: Some(2.0),
        ..Self::BARS
    };

    /// This look for `samples` in a picture `width` logical px wide: stems where they have room,
    /// bars where they do not.
    #[must_use]
    pub fn fit(mut self, width: f32, samples: f64) -> Self {
        let room = f64::from(self.stems.unwrap_or_default()) * 2.25;
        if f64::from(width) >= room * samples {
            self.bars = self.bars.filter(|_| self.stems.is_none());
        } else {
            self.stems = None;
        }
        self
    }
}

/// One trace and its ink.
#[derive(Debug, Clone, Copy)]
pub struct Line<'a> {
    pub trace: &'a Trace,
    pub color: Color,
    /// Logical px.
    pub width: f32,
    /// How much of the [`Look`]'s fill it has, `0..=1`.
    pub fill: f32,
    /// A place `0..=1` in [`SignalScope::tint`] for each column. Below 0 it keeps its own colour.
    pub tint: Option<&'a [f32]>,
}

impl<'a> Line<'a> {
    #[must_use]
    pub const fn new(trace: &'a Trace, color: Color) -> Self {
        Self {
            trace,
            color,
            width: 1.5,
            fill: 1.0,
            tint: None,
        }
    }

    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = width;
        self
    }

    #[must_use]
    pub const fn fill(mut self, fill: f32) -> Self {
        self.fill = fill;
        self
    }
}

/// Configuration for multi-frame timestamped phosphor persistence on [`SignalScope`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhosphorConfig {
    /// Seconds for a captured trace snapshot to decay to exact `0.0` (0-Hz settled state).
    pub decay_secs: f32,
    /// Peak opacity multiplier for decayed trail traces (`0.0..=1.0`).
    pub intensity: f32,
    /// Analytic emissive hot-core luminance lift on the live trace (`0.0..=1.0`).
    pub core_boost: f32,
    /// Motion policy (`Reduced` shortens & softens persistence; `Off` disables trails and wakeups).
    pub motion: MotionPolicy,
}

impl Default for PhosphorConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl PhosphorConfig {
    /// Balanced analogue phosphor persistence: `0.35 s` finite decay, crisp live core lift.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            decay_secs: 0.35,
            intensity: 0.72,
            core_boost: 0.45,
            motion: MotionPolicy::Full,
        }
    }

    #[must_use]
    pub const fn decay_secs(mut self, secs: f32) -> Self {
        self.decay_secs = secs;
        self
    }

    #[must_use]
    pub const fn intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    #[must_use]
    pub const fn core_boost(mut self, boost: f32) -> Self {
        self.core_boost = boost;
        self
    }

    #[must_use]
    pub const fn motion(mut self, policy: MotionPolicy) -> Self {
        self.motion = policy;
        self
    }
}

#[derive(Debug, Clone, Default)]
struct PhosphorSlot {
    trace: Trace,
    age_secs: f32,
    peak: f32,
    active: bool,
}

/// Caller-owned bounded ring of timestamped trace snapshots for phosphor persistence.
///
/// Decays smoothly to exact `0.0` once silent past `decay_secs` and reports [`Self::is_settled`]
/// so 0-Hz hosts stop waking once afterglow completes. Holds at most six reusable [`Trace`]
/// buffers (zero hidden globals, zero steady-state allocations after warmup).
#[derive(Debug, Clone)]
pub struct PhosphorPersistence {
    config: PhosphorConfig,
    slots: Vec<PhosphorSlot>,
}

impl Default for PhosphorPersistence {
    fn default() -> Self {
        Self::new(PhosphorConfig::default())
    }
}

impl PhosphorPersistence {
    #[must_use]
    pub fn new(config: PhosphorConfig) -> Self {
        Self {
            config,
            slots: Vec::with_capacity(PHOSPHOR_RING_CAP),
        }
    }

    #[must_use]
    pub const fn config(&self) -> PhosphorConfig {
        self.config
    }

    pub fn set_config(&mut self, config: PhosphorConfig) {
        self.config = config;
        if !self.is_enabled() {
            self.clear();
        } else {
            self.evict_expired();
        }
    }

    pub fn set_motion_policy(&mut self, policy: MotionPolicy) {
        let mut cfg = self.config;
        cfg.motion = policy;
        self.set_config(cfg);
    }

    /// Immediately clears all persisted trail snapshots and enters the settled 0-Hz state.
    pub fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.active = false;
            slot.age_secs = 0.0;
            slot.peak = 0.0;
        }
    }

    /// Effective finite decay window in seconds after applying [`MotionPolicy`].
    #[must_use]
    pub fn effective_decay_secs(&self) -> f32 {
        let base = if self.config.decay_secs.is_finite() {
            self.config.decay_secs.max(0.0)
        } else {
            0.0
        };
        match self.config.motion {
            MotionPolicy::Full => base,
            MotionPolicy::Reduced => base * 0.45,
            MotionPolicy::Off => 0.0,
        }
    }

    /// Effective trail intensity multiplier after applying [`MotionPolicy`].
    #[must_use]
    pub fn effective_intensity(&self) -> f32 {
        let base = if self.config.intensity.is_finite() {
            self.config.intensity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self.config.motion {
            MotionPolicy::Full => base,
            MotionPolicy::Reduced => base * 0.55,
            MotionPolicy::Off => 0.0,
        }
    }

    /// Whether persistence can produce visible trails under the current config and motion policy.
    #[must_use]
    fn is_enabled(&self) -> bool {
        self.config.motion != MotionPolicy::Off
            && self.effective_decay_secs() > 0.0
            && self.effective_intensity() > 0.0
    }

    /// Advances all retained phosphor trails by `dt_secs` without recording a new trace.
    /// Snapshots reaching or exceeding [`Self::effective_decay_secs`] converge to exact `0.0`
    /// and are deactivated.
    pub fn tick(&mut self, dt_secs: f32) {
        let dt = if dt_secs.is_finite() {
            dt_secs.max(0.0)
        } else {
            0.0
        };
        if !self.is_enabled() {
            self.clear();
            return;
        }
        for slot in &mut self.slots {
            if slot.active {
                slot.age_secs += dt;
            }
        }
        self.evict_expired();
    }

    /// Advances existing phosphor trails by `dt_secs` and captures `live` if it is well-formed
    /// across all three lanes (`lo`, `hi`, `rms`), contains non-silent signal energy, and both
    /// effective decay and effective intensity are positive under [`MotionPolicy`].
    pub fn push(&mut self, live: &Trace, dt_secs: f32) {
        self.tick(dt_secs);
        if !self.is_enabled() || !trace_has_matching_lanes(live) {
            return;
        }
        let eff_decay = self.effective_decay_secs();
        let peak = trace_peak(live);
        if peak <= PHOSPHOR_SILENCE_EPS {
            return;
        }

        let min_gap = eff_decay / (PHOSPHOR_RING_CAP as f32 + 1.0);
        let newest = self
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.active)
            .min_by(|(_, a), (_, b)| a.age_secs.total_cmp(&b.age_secs));

        let should_capture = match newest {
            None => true,
            Some((_, slot)) => slot.age_secs >= min_gap || peak > slot.peak * 1.15,
        };
        if !should_capture {
            return;
        }

        let dst_idx = if let Some(idx) = self.slots.iter().position(|s| !s.active) {
            idx
        } else if self.slots.len() < PHOSPHOR_RING_CAP {
            self.slots.push(PhosphorSlot::default());
            self.slots.len() - 1
        } else {
            // Overwrite the oldest active snapshot.
            self.slots
                .iter()
                .enumerate()
                .max_by(|(_, a), (_, b)| a.age_secs.total_cmp(&b.age_secs))
                .map_or(0, |(idx, _)| idx)
        };

        let slot = &mut self.slots[dst_idx];
        copy_trace_sanitized(live, &mut slot.trace);
        slot.age_secs = 0.0;
        slot.peak = peak;
        slot.active = true;
    }

    /// Exact `true` once all phosphor trails have decayed to `0.0`, or when persistence is
    /// disabled (`MotionPolicy::Off`, `decay_secs <= 0`, or non-finite / `<= 0` intensity).
    #[must_use]
    pub fn is_settled(&self) -> bool {
        !self.is_enabled() || !self.slots.iter().any(|s| s.active)
    }

    /// Number of currently active trail snapshots in the ring.
    #[must_use]
    pub fn active_trails(&self) -> usize {
        if !self.is_enabled() {
            return 0;
        }
        self.slots.iter().filter(|s| s.active).count()
    }

    /// Maximum remaining decay weight across all active snapshots (`0.0` when settled).
    #[must_use]
    pub fn max_trail_weight(&self) -> f32 {
        if !self.is_enabled() {
            return 0.0;
        }
        let eff_decay = self.effective_decay_secs();
        self.slots
            .iter()
            .filter(|s| s.active)
            .map(|s| phosphor_decay_weight(s.age_secs, eff_decay))
            .fold(0.0_f32, f32::max)
    }

    /// Requests the next animation frame on `ui` ONLY while visible phosphor trails are actively
    /// decaying. Performs zero wakeups once [`Self::is_settled`] is `true`.
    pub fn sync_frame(&self, ui: &mut Ui) {
        if self.is_enabled() && !self.is_settled() {
            ui.request_frame();
        }
    }

    /// Selects up to `PHOSPHOR_MAX_TRAIL_LINES` aged trail snapshots (ordered oldest to newest)
    /// matching `expected_len` columns across all three lanes, using fixed stack storage (zero
    /// heap allocations during active rendering).
    fn render_trails(
        &self,
        expected_len: usize,
    ) -> ([Option<(&Trace, f32)>; PHOSPHOR_MAX_TRAIL_LINES], usize) {
        let mut selected: [Option<(&Trace, f32)>; PHOSPHOR_MAX_TRAIL_LINES] =
            [None; PHOSPHOR_MAX_TRAIL_LINES];
        if !self.is_enabled() {
            return (selected, 0);
        }
        let eff_decay = self.effective_decay_secs();
        let mut aged: [Option<(&Trace, f32, f32)>; PHOSPHOR_RING_CAP] = [None; PHOSPHOR_RING_CAP];
        let mut count = 0usize;
        for slot in &self.slots {
            if count >= PHOSPHOR_RING_CAP {
                break;
            }
            if !slot.active
                || slot.age_secs <= 0.0
                || slot.trace.lo.len() != expected_len
                || slot.trace.hi.len() != expected_len
                || slot.trace.rms.len() != expected_len
            {
                continue;
            }
            let w = phosphor_decay_weight(slot.age_secs, eff_decay);
            if w > 0.0 {
                aged[count] = Some((&slot.trace, slot.age_secs, w));
                count += 1;
            }
        }
        // Oldest first (largest age_secs -> drawn furthest back underneath the live core).
        aged[..count].sort_unstable_by(|a, b| {
            let age_a = a.map_or(0.0, |(_, age, _)| age);
            let age_b = b.map_or(0.0, |(_, age, _)| age);
            age_b.total_cmp(&age_a)
        });
        if count <= PHOSPHOR_MAX_TRAIL_LINES {
            for i in 0..count {
                if let Some((tr, _, w)) = aged[i] {
                    selected[i] = Some((tr, w));
                }
            }
            return (selected, count);
        }
        // Stratify evenly from oldest to newest so trails span the full decay window.
        let picks = [0, count / 2, count - 1];
        for (dst, src) in picks.into_iter().enumerate() {
            if let Some((tr, _, w)) = aged[src] {
                selected[dst] = Some((tr, w));
            }
        }
        (selected, PHOSPHOR_MAX_TRAIL_LINES)
    }

    fn evict_expired(&mut self) {
        let enabled = self.is_enabled();
        let eff_decay = self.effective_decay_secs();
        for slot in &mut self.slots {
            if slot.active && (!enabled || slot.age_secs >= eff_decay) {
                slot.active = false;
                slot.age_secs = 0.0;
                slot.peak = 0.0;
            }
        }
    }
}

/// Smooth finite-support exponential phosphor decay: `1.0` at `age == 0`, exact `0.0` at
/// `age >= decay_secs` (zero infinite asymptotic tail).
#[must_use]
fn phosphor_decay_weight(age_secs: f32, decay_secs: f32) -> f32 {
    if !age_secs.is_finite()
        || !decay_secs.is_finite()
        || decay_secs <= 0.0
        || age_secs >= decay_secs
    {
        return 0.0;
    }
    let t = (age_secs / decay_secs).clamp(0.0, 1.0);
    let end = (-PHOSPHOR_DECAY_K).exp();
    (((-PHOSPHOR_DECAY_K * t).exp() - end) / (1.0 - end)).clamp(0.0, 1.0)
}

#[must_use]
fn trace_has_matching_lanes(trace: &Trace) -> bool {
    let n = trace.lo.len();
    n > 0 && trace.hi.len() == n && trace.rms.len() == n
}

/// Normalises one trace column across all three lanes: valid finite samples stay intact
/// (clamping non-finite `rms` to `0.0`), while gaps or non-finite `lo`/`hi` map cleanly to
/// the documented gap representation (`BLANK = [9.0, -9.0]`, `rms = 0.0`).
#[inline]
#[must_use]
fn sanitize_column(lo: f32, hi: f32, rms: f32) -> (f32, f32, f32) {
    if lo.is_finite() && hi.is_finite() && lo <= hi && lo.abs() < 8.0 && hi.abs() < 8.0 {
        let clean_rms = if rms.is_finite() { rms.max(0.0) } else { 0.0 };
        (lo, hi, clean_rms)
    } else {
        (BLANK[0], BLANK[1], 0.0)
    }
}

fn trace_peak(trace: &Trace) -> f32 {
    if !trace_has_matching_lanes(trace) {
        return 0.0;
    }
    let mut peak = 0.0_f32;
    for ((&lo, &hi), &rms) in trace.lo.iter().zip(&trace.hi).zip(&trace.rms) {
        let (clo, chi, _) = sanitize_column(lo, hi, rms);
        if clo <= chi && clo.abs() < 8.0 && chi.abs() < 8.0 {
            peak = peak.max(clo.abs()).max(chi.abs());
        }
    }
    peak
}

fn copy_trace_sanitized(src: &Trace, dst: &mut Trace) {
    let n = src.lo.len().min(src.hi.len()).min(src.rms.len());
    dst.lo.clear();
    dst.hi.clear();
    dst.rms.clear();
    dst.lo.reserve(n.saturating_sub(dst.lo.capacity()));
    dst.hi.reserve(n.saturating_sub(dst.hi.capacity()));
    dst.rms.reserve(n.saturating_sub(dst.rms.capacity()));
    for i in 0..n {
        let (lo, hi, rms) = sanitize_column(src.lo[i], src.hi[i], src.rms[i]);
        dst.lo.push(lo);
        dst.hi.push(hi);
        dst.rms.push(rms);
    }
}

/// Traces of one [`View`] in one picture. See the module.
#[derive(Debug, Clone)]
pub struct SignalScope<'a> {
    /// Names its place in GPU memory: one for each scope on screen.
    pub id: &'a str,
    pub view: View,
    pub look: Look,
    /// What the traces were read for.
    pub shape: Shape,
    /// From the back to the front, at most [`TRACES`].
    pub lines: Vec<Line<'a>>,
    /// The first two lines are the same sound before and after, and these are the inks for what
    /// was added, what was cut and what stayed.
    pub change: Option<[Color; 3]>,
    /// Fills in one colour above the centre and another below it. The lines turn into them outwards.
    pub sides: Option<[Color; 2]>,
    /// The colours that [`Line::tint`] picks from.
    pub tint: Vec<(f32, Color)>,
    /// Multiplies every value.
    pub gain: f32,
    /// The part of the half height that a value of 1 takes.
    pub reach: f32,
    /// Time runs from the floor up, and plus is to the left.
    pub upright: bool,
    /// Analytic emissive hot-core lift (`0.0..=1.0`) applied exclusively to the frontmost live
    /// trace so peak readability stays razor-sharp over phosphor halo and trails.
    pub core_boost: f32,
}

/// Cached shader uniform, grid data, and optional colour ramp for a [`SignalScope`].
#[derive(Clone)]
pub(crate) struct SignalScopeParts {
    scope: Scope,
    data: ShaderData,
    ramp: Option<Vec<ColorStop>>,
}

impl SignalScopeParts {
    #[must_use]
    pub(crate) fn el(&self) -> El {
        let el = block(Len::Fill, Len::Fill)
            .shader(&SCOPE, self.scope)
            .shader_data(self.data.clone());
        match &self.ramp {
            Some(stops) => el.shader_ramp(stops.clone()),
            None => el,
        }
    }

    #[cfg(test)]
    pub(crate) fn data(&self) -> &ShaderData {
        &self.data
    }
}

impl<'a> SignalScope<'a> {
    #[must_use]
    pub const fn new(id: &'a str, view: View, look: Look) -> Self {
        Self {
            id,
            view,
            look,
            shape: Shape::Wave,
            lines: Vec::new(),
            change: None,
            sides: None,
            tint: Vec::new(),
            gain: 1.0,
            reach: 0.9,
            upright: false,
            core_boost: 0.0,
        }
    }

    #[must_use]
    pub fn line(mut self, line: Line<'a>) -> Self {
        self.lines.push(line);
        self
    }

    /// Sets the analytic emissive hot-core luminance lift (`0.0..=1.0`) on the frontmost live
    /// trace.
    #[must_use]
    pub const fn core_boost(mut self, boost: f32) -> Self {
        self.core_boost = boost;
        self
    }

    /// Populates decayed phosphor trail traces from `persistence` strictly underneath the
    /// razor-sharp `live` trace, enabling an analytic emissive halo and hot-core lift.
    /// Clears any incompatible [`Self::before_after`] comparison state.
    #[must_use]
    pub fn phosphor_lines(mut self, persistence: &'a PhosphorPersistence, live: Line<'a>) -> Self {
        let cfg = persistence.config();
        let eff_intensity = persistence.effective_intensity();
        if self.look.glow == Glow::Off && cfg.motion != MotionPolicy::Off {
            self.look.glow = Glow::Both;
            self.look.glow_radius = if self.look.glow_radius.is_finite() {
                self.look.glow_radius.clamp(4.0, 8.0)
            } else {
                6.0
            };
        }
        self.core_boost = if cfg.core_boost.is_finite() {
            cfg.core_boost.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // Phosphor trails replace all lines; clear incompatible `before_after` diff state.
        self.change = None;
        self.lines.clear();
        if eff_intensity > 0.0 {
            let expected_len = self.view.len();
            let (trails, trail_count) = persistence.render_trails(expected_len);
            for (trail_trace, weight) in trails.into_iter().take(trail_count).flatten() {
                let alpha = (live.color.0.a * weight * eff_intensity * 0.65).clamp(0.0, 1.0);
                if alpha <= 0.001 {
                    continue;
                }
                let trail_width = (live.width * (1.0 + 0.35 * (1.0 - weight))).max(0.8);
                self.lines.push(
                    Line::new(trail_trace, live.color.with_alpha(alpha))
                        .width(trail_width)
                        .fill(0.0),
                );
            }
        }
        self.lines.push(live);
        self
    }

    /// Attaches persisted phosphor trails underneath `live` and schedules a follow-up frame on
    /// `ui` ONLY while trails are actively decaying (exact 0-Hz idle once settled).
    #[must_use]
    pub fn with_phosphor(
        self,
        ui: &mut Ui,
        persistence: &'a PhosphorPersistence,
        live: Line<'a>,
    ) -> Self {
        persistence.sync_frame(ui);
        self.phosphor_lines(persistence, live)
    }

    /// Shows a sound `before` and `after`, with what was added and cut between them.
    #[must_use]
    pub fn before_after(mut self, t: &Tokens, before: &'a Trace, after: &'a Trace) -> Self {
        let (ink, accent) = (t.tone(Tone::Ink), t.tone(Tone::Accent));
        self.lines = vec![
            Line::new(before, ink.with_alpha(0.42)).width(1.0),
            Line::new(after, accent.mix(ink, 0.75)),
        ];
        self.change = Some([
            t.tone(Tone::Success).with_alpha(0.74),
            t.tone(Tone::Danger).with_alpha(0.30),
            accent,
        ]);
        self
    }

    #[must_use]
    pub const fn shape(mut self, shape: Shape) -> Self {
        self.shape = shape;
        self
    }

    #[must_use]
    pub const fn gain(mut self, gain: f32) -> Self {
        self.gain = gain;
        self
    }

    /// The colours that [`Line::tint`] picks from.
    #[must_use]
    pub fn tint(mut self, stops: impl Into<Vec<(f32, Color)>>) -> Self {
        self.tint = stops.into();
        self
    }

    /// Separate colours for [`Line::tint`], with no blend between them. [`shade`] is the place of each.
    #[must_use]
    pub fn palette(self, colors: &[Color]) -> Self {
        let count = colors.len() as f32;
        let bands = colors.iter().enumerate();
        let stops: Vec<_> = bands
            .flat_map(|(i, color)| [i, i + 1].map(|edge| (edge as f32 / count, *color)))
            .collect();
        self.tint(stops)
    }

    /// The columns for a picture `width` logical px wide at `scale` device px each: one per device
    /// px, or one per bar.
    #[must_use]
    pub fn columns(look: &Look, width: f32, scale: f32) -> usize {
        let pitch = look.bars.map_or(1.0 / scale.max(0.1), |(next, _)| next);
        (width / pitch).round().clamp(2.0, 8192.0) as usize
    }

    /// Builds the reusable shader uniform, packed data grid, and optional tint ramp.
    pub(crate) fn build_parts(&self) -> Option<SignalScopeParts> {
        let count = self.view.len();
        let lines = &self.lines[..self.lines.len().min(TRACES)];
        if lines.is_empty()
            || lines.iter().any(|line| {
                line.trace.lo.len() != count
                    || line.trace.hi.len() != count
                    || line.trace.rms.len() != count
            })
        {
            return None;
        }
        // How far to each side the shader looks: a line two columns, the glow at most 23.
        let near = if self.look.glow != Glow::Off { 24 } else { 3 };
        let wide = count.next_multiple_of(128).min(FOLD);
        let folds = count.div_ceil(wide);
        let lane_stride = wide * folds;
        let mut data = vec![0.0; lane_stride * LANES * lines.len()];
        let mut deque = VecDeque::with_capacity(2 * near + 2);
        for (lanes, line) in data.chunks_exact_mut(lane_stride * LANES).zip(lines) {
            let (lo_hi_lanes, rest) = lanes.split_at_mut(lane_stride * 2);
            let (lo_lane, hi_lane) = lo_hi_lanes.split_at_mut(lane_stride);
            let (around_lanes, tail_lanes) = rest.split_at_mut(lane_stride * 4);
            let (rms_lane, tint_crowd) = tail_lanes.split_at_mut(lane_stride);
            let (tint_lane, crowd_lane) = tint_crowd.split_at_mut(lane_stride);

            let Trace { lo, hi, rms, .. } = line.trace;
            for i in 0..count {
                let (clo, chi, crms) = sanitize_column(lo[i], hi[i], rms[i]);
                lo_lane[i] = clo;
                hi_lane[i] = chi;
                rms_lane[i] = crms;
            }
            let clean_lo = &lo_lane[..count];
            let clean_hi = &hi_lane[..count];
            let mut around_chunks = around_lanes.chunks_exact_mut(lane_stride);
            for ends in [clean_lo, clean_hi] {
                if let Some(lane) = around_chunks.next() {
                    around_into(ends, near, false, lane, &mut deque);
                }
                if let Some(lane) = around_chunks.next() {
                    around_into(ends, near, true, lane, &mut deque);
                }
            }
            match line.tint {
                Some(tint) => {
                    for (dst, &x) in tint_lane.iter_mut().zip(tint) {
                        *dst = if x.is_finite() { x } else { -1.0 };
                    }
                }
                None => tint_lane[..count].fill(-1.0),
            }
            for (dst, c) in crowd_lane.iter_mut().zip(crowding(clean_hi)) {
                *dst = c;
            }
        }
        let four = |of: fn(&Line<'_>) -> f32| -> [f32; 4] {
            std::array::from_fn(|i| lines.get(i).map_or(0.0, of))
        };
        let ink = |i: usize| lines.get(i).map_or([0.0; 4], |line| rgba(line.color));
        let look = &self.look;
        let changed = self.change.filter(|_| lines.len() >= 2);
        let sides = self.sides.filter(|_| changed.is_none());
        let [added, cut, kept] = match (changed, sides) {
            (Some(inks), _) => inks.map(rgba),
            (None, Some([above, below])) => [rgba(above), rgba(below), [0.0; 4]],
            (None, None) => [[0.0; 4]; 3],
        };
        let tinted = lines.iter().any(|line| line.tint.is_some()) && self.tint.len() >= 2;
        let [inside, outside] = look.glow.light();
        let [spacing, first] = if look.stems.is_some() {
            self.view.stems()
        } else {
            [0.0; 2]
        };
        let scope = Scope {
            grid: [
                wide as f32,
                (folds * LANES * lines.len()) as f32,
                folds as f32,
                count as f32,
            ],
            map: [
                self.view.columns as f32,
                self.view.origin(),
                self.gain,
                self.reach,
            ],
            body: [look.fill, look.envelope, look.core, look.fade],
            light: [
                inside,
                outside,
                look.beam,
                look.bars.map_or(0.0, |(next, wide)| wide / next.max(1e-3)),
            ],
            mode: [
                lines.len() as f32,
                f32::from(u8::from(changed.is_some())),
                f32::from(u8::from(tinted)),
                look.glow_radius.max(0.5),
            ],
            half: four(|line| line.width).map(|width| 0.5 * width),
            ink0: ink(0),
            ink1: ink(1),
            ink2: ink(2),
            ink3: ink(3),
            fills: four(|line| line.fill),
            added,
            cut,
            kept,
            place: [
                f32::from(u8::from(self.shape == Shape::Level)),
                spacing,
                first,
                look.stems.unwrap_or_default(),
            ],
            turn: [
                f32::from(u8::from(self.upright)),
                f32::from(u8::from(sides.is_some())),
                f32::from(u8::from(self.shape == Shape::Body)),
                if self.core_boost.is_finite() {
                    self.core_boost.clamp(0.0, 1.0)
                } else {
                    0.0
                },
            ],
        };
        let size = [wide as u32, (folds * LANES * lines.len()) as u32];
        let shader_data = ShaderData::with_id_owned(slot(self.id), data, size);
        let ramp = tinted.then(|| {
            self.tint
                .iter()
                .map(|&(offset, color)| ColorStop {
                    offset,
                    rgba: rgba(color),
                })
                .collect()
        });
        Some(SignalScopeParts {
            scope,
            data: shader_data,
            ramp,
        })
    }

    /// The picture, as large as its parent.
    #[must_use]
    pub fn el(&self) -> El {
        self.build_parts()
            .map_or_else(|| block(Len::Fill, Len::Fill), |parts| parts.el())
    }
}

/// The place of colour `i` of `count` in a [`SignalScope::palette`].
#[must_use]
pub fn shade(i: usize, count: usize) -> f32 {
    (i as f32 + 0.5) / count.max(1) as f32
}

/// The still ground of a scope: a well with lines at quarters, and one where the sound is 0 in this
/// `shape`. `reach` is that of the [`SignalScope`].
#[must_use]
pub fn ground(t: &Tokens, shape: Shape, reach: f32) -> El {
    let nought = if shape == Shape::Level {
        0.5 + 0.5 * reach
    } else {
        0.5
    };
    let (well, grid, zero) = (
        t.tone(Tone::Well),
        t.tone(Tone::Raised),
        t.tone(Tone::Hairline),
    );
    let hair = t.stroke.hairline;
    let key = CanvasKey::new(0x7363_6f70)
        .color(well)
        .color(grid)
        .color(zero)
        .f32(hair)
        .f32(nought);
    canvas_keyed(key.finish(), move |r| {
        let mut back = Path::new();
        back.rect(Rect::new(r.x, r.y, r.w, r.h));
        let across = |y: f32| {
            [
                Point::new(r.x, r.y + y * r.h),
                Point::new(r.x + r.w, r.y + y * r.h),
            ]
        };
        let mut lines = Path::new();
        for x in [0.25, 0.5, 0.75] {
            lines.move_to(Point::new(r.x + x * r.w, r.y));
            lines.line_to(Point::new(r.x + x * r.w, r.y + r.h));
        }
        for y in [0.25, 0.5, 0.75] {
            let [from, to] = across(y);
            lines.move_to(from);
            lines.line_to(to);
        }
        vec![
            Draw::fill(back, solid(well)),
            Draw::stroke(lines, solid(grid), stroke(hair, false)),
            Draw::stroke(
                Path::polyline(&across(nought)),
                solid(zero),
                stroke(hair, false),
            ),
        ]
    })
}

fn rgba(color: Color) -> [f32; 4] {
    color.to_linear_rgba().to_array()
}

/// The least (`is_max == false`) or greatest (`is_max == true`) of the columns up to `near` away,
/// without blank ones (`|x| >= 8.0` or non-finite), computed in `O(N)` via a monotonic deque.
fn around_into(
    ends: &[f32],
    near: usize,
    is_max: bool,
    out: &mut [f32],
    deque: &mut VecDeque<(usize, f32)>,
) {
    deque.clear();
    let n = ends.len().min(out.len());
    if n == 0 {
        return;
    }
    let fallback = if is_max { -9.0 } else { 9.0 };
    let push = |deque: &mut VecDeque<(usize, f32)>, j: usize| {
        let x = ends[j];
        if x.abs() < 8.0 {
            while let Some(&(_, back)) = deque.back() {
                if if is_max { back <= x } else { back >= x } {
                    deque.pop_back();
                } else {
                    break;
                }
            }
            deque.push_back((j, x));
        }
    };
    let seed_end = near.min(n);
    for j in 0..seed_end {
        push(deque, j);
    }
    for (i, dst) in out.iter_mut().enumerate().take(n) {
        if let Some(r) = i.checked_add(near)
            && r < n
        {
            push(deque, r);
        }
        let lo_bound = i.saturating_sub(near);
        while let Some(&(idx, _)) = deque.front() {
            if idx < lo_bound {
                deque.pop_front();
            } else {
                break;
            }
        }
        *dst = deque.front().map_or(fallback, |&(_, v)| v);
    }
}

/// How crowded the turns of a line are around each column: 0 for a wave that has room, 1 where
/// one takes four columns or less.
fn crowding(line: &[f32]) -> impl Iterator<Item = f32> + '_ {
    const NEAR: usize = 8;
    let turns = |i: usize| match line.get(i.wrapping_sub(1)..i + 2) {
        Some([a, b, c]) if (b - a) * (c - b) < 0.0 => 1_usize,
        _ => 0,
    };
    let mut around: usize = (0..NEAR).map(turns).sum();
    (0..line.len()).map(move |i| {
        around += turns(i + NEAR);
        let share = around as f32 / (2 * NEAR + 1) as f32;
        around -= if i >= NEAR { turns(i - NEAR) } else { 0 };
        ((share - 0.15) / 0.35).clamp(0.0, 1.0)
    })
}

fn slot(id: &str) -> u64 {
    (id.bytes()).fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn naive_around(ends: &[f32], near: usize, is_max: bool) -> Vec<f32> {
        let none = if is_max {
            f32::NEG_INFINITY
        } else {
            f32::INFINITY
        };
        let pick: fn(f32, f32) -> f32 = if is_max { f32::max } else { f32::min };
        (0..ends.len())
            .map(|i| {
                ends[i.saturating_sub(near)..(i + near + 1).min(ends.len())]
                    .iter()
                    .filter(|x| x.abs() < 8.0)
                    .fold(none, |a, x| pick(a, *x))
                    .clamp(-9.0, 9.0)
            })
            .collect()
    }

    #[test]
    fn around_monotonic_deque_matches_naive_oracle_bit_exact() {
        // Deterministic LCG pseudo-waveform with blanks, NaN, infinities, boundary ±8.0, and spikes.
        let mut seed = 0x1234_5678_9abc_def0_u64;
        let mut next_f32 = || {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let bits = (seed >> 32) as u32;
            match bits % 23 {
                0 => f32::NAN,
                1 => f32::INFINITY,
                2 => f32::NEG_INFINITY,
                3 => 8.0,
                4 => -8.0,
                5 => 9.0,
                6 => -9.0,
                7 => 7.999_999,
                8 => -7.999_999,
                9 => 0.0,
                10 => -0.0,
                _ => ((bits as f32 / u32::MAX as f32) * 14.0) - 7.0,
            }
        };
        let large: Vec<f32> = (0..1700).map(|_| next_f32()).collect();
        let asc: Vec<f32> = (0..128).map(|i| -6.0 + i as f32 * 0.09).collect();
        let desc: Vec<f32> = asc.iter().rev().copied().collect();
        let cases: &[&[f32]] = &[
            &[],
            &[0.5],
            &[9.0],
            &[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 8.0, -8.0],
            &[9.0, -1.25, 9.0, 9.0, 2.5, 9.0, f32::NAN, -0.5],
            &[1.0, 1.0, 1.0, -1.0, -1.0, 0.0, -0.0, 0.0],
            &asc,
            &desc,
            &large,
        ];
        // IEEE-754 `f32::min`/`f32::max` leaves the sign bit of `±0.0` unspecified across
        // optimization levels, so canonicalize signed zero while checking all other values bit-exact.
        let canon = |v: f32| {
            if v == 0.0 {
                0.0_f32.to_bits()
            } else {
                v.to_bits()
            }
        };
        let mut deque = VecDeque::new();
        for (ci, &ends) in cases.iter().enumerate() {
            for near in [0usize, 1, 3, 24, 64] {
                for is_max in [false, true] {
                    let expected = naive_around(ends, near, is_max);
                    let mut actual = vec![123.0_f32; ends.len()];
                    around_into(ends, near, is_max, &mut actual, &mut deque);
                    assert_eq!(actual.len(), expected.len());
                    for (i, (&got, &want)) in actual.iter().zip(&expected).enumerate() {
                        assert_eq!(
                            canon(got),
                            canon(want),
                            "case={ci} near={near} is_max={is_max} idx={i}: got={got} ({:#x}) want={want} ({:#x})",
                            got.to_bits(),
                            want.to_bits()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn zero_width_line_with_inner_glow_renders_visible_glow() {
        use crate::trace::Sound;
        use morf::prelude::Input;
        use morf_kit::testing::Bench;

        let samples: Vec<f32> = (0..512).map(|i| (i as f32 * 0.08).sin() * 0.75).collect();
        let columns = View::new(128.0, 128.0, 128);
        let mut trace = Trace::default();
        trace.read_by(Sound::samples(&samples, 0), &columns, |c| {
            (c as f64 / columns.len() as f64) * samples.len() as f64
        });
        let glow_only = Look {
            fill: 0.0,
            envelope: 0.0,
            core: 0.0,
            glow: Glow::Inner,
            glow_radius: 6.0,
            ..Look::CLEAN
        };
        let mut bench = Bench::new((160.0, 80.0));
        bench.frame(Input::default(), &mut |_| {
            let mut scope = SignalScope::new("zero-width-halo-glow", columns, glow_only);
            scope.lines.push(
                Line::new(&trace, Color::from_rgba8(80, 220, 255, 255))
                    .width(0.0)
                    .fill(0.0),
            );
            scope.el()
        });
        let px = bench.render(1.0);
        let bg = px.pixel(0, 0);
        let mut lit = 0usize;
        for y in 0..px.height() {
            for x in 0..px.width() {
                let p = px.pixel(x, y);
                if p[0].abs_diff(bg[0]) as u32
                    + p[1].abs_diff(bg[1]) as u32
                    + p[2].abs_diff(bg[2]) as u32
                    > 8
                {
                    lit += 1;
                }
            }
        }
        assert!(
            lit > 32,
            "width(0.0) trace under Glow::Inner must render non-zero glow pixels; got only {lit}"
        );
    }
}
