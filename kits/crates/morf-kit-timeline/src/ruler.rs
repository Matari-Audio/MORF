//! Adaptive major/minor ruler ticks, non-overlapping label formatting, and snap resolution.

use crate::state::{Marker, MarkerId};
use crate::viewport::{TimeUnit, TimelineViewport, clamp_time};

/// Classification of a generated ruler tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TickKind {
    /// Labelled primary division.
    Major,
    /// Unlabelled secondary subdivision.
    Minor,
}

/// One generated ruler tick positioned in both world seconds and normalized viewport space.
#[derive(Debug, Clone, PartialEq)]
pub struct RulerTick {
    /// World time of this tick (in seconds).
    pub time: f64,
    /// Normalized position within the visible window (`0.0..=1.0`).
    pub norm: f64,
    /// Primary or secondary division.
    pub kind: TickKind,
    /// Formatted label for [`TickKind::Major`] ticks (`None` for minor ticks).
    pub label: Option<String>,
}

/// Configuration for [`compute_ruler`] spacing and collision avoidance.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RulerConfig {
    /// Floor on logical pixels between adjacent major ticks.
    pub min_major_px: f64,
    /// Floor on logical pixels between adjacent minor ticks.
    pub min_minor_px: f64,
    /// Conservative logical-pixel width estimate per label character.
    pub est_char_px: f64,
    /// Minimum logical-pixel gap preserved between adjacent rendered labels.
    pub label_pad_px: f64,
    /// Safety cap on emitted ticks per frame.
    pub max_ticks: usize,
}

impl Default for RulerConfig {
    fn default() -> Self {
        Self {
            min_major_px: 64.0,
            min_minor_px: 10.0,
            est_char_px: 7.0,
            label_pad_px: 12.0,
            max_ticks: 512,
        }
    }
}

/// Adaptive ruler tick layout for the current viewport and pixel extent.
#[derive(Debug, Clone, PartialEq)]
pub struct RulerTicks {
    /// World unit of the generated labels.
    pub unit: TimeUnit,
    /// Spacing between adjacent major ticks (in seconds).
    pub major_step_sec: f64,
    /// Spacing between adjacent minor ticks (in seconds).
    pub minor_step_sec: f64,
    /// Ordered ticks covering the visible window.
    pub ticks: Vec<RulerTick>,
}

impl RulerTicks {
    /// Returns the estimated rendered width in logical pixels of `label`.
    #[must_use]
    pub fn estimate_label_px(label: &str, cfg: &RulerConfig) -> f64 {
        label.chars().count() as f64 * cfg.est_char_px.max(1.0)
    }

    /// Iterates only over [`TickKind::Major`] ticks.
    pub fn majors(&self) -> impl Iterator<Item = &RulerTick> {
        self.ticks.iter().filter(|t| t.kind == TickKind::Major)
    }
}

/// Snap behavior configuration for pointer edits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapConfig {
    /// Master toggle for snapping.
    pub enabled: bool,
    /// Snap to major and minor grid ticks.
    pub to_grid: bool,
    /// Snap to existing markers.
    pub to_markers: bool,
    /// Capture radius in logical pixels.
    pub tolerance_px: f64,
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            to_grid: true,
            to_markers: true,
            tolerance_px: 8.0,
        }
    }
}

/// The target a snapped edit locked onto.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SnapTarget {
    /// Locked to a grid tick at the given world time (seconds).
    Grid(f64),
    /// Locked to an existing marker.
    Marker { id: MarkerId, time: f64 },
}

/// Result of [`resolve_snap`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapResult {
    /// Resulting world time (seconds), clamped to `[0.0, viewport.time.total]`.
    pub time: f64,
    /// Chosen snap target, or `None` when unsnapped.
    pub target: Option<SnapTarget>,
}

/// Generates non-overlapping major and minor ticks for `vp` across `extent_px` logical pixels.
///
/// Widens the candidate major step until even the widest formatted label in the visible window
/// fits with [`RulerConfig::label_pad_px`] clearance, preventing label collisions from 16 samples
/// up to multi-hour durations.
fn empty_ruler(unit: TimeUnit) -> RulerTicks {
    RulerTicks {
        unit,
        major_step_sec: 1.0,
        minor_step_sec: 0.25,
        ticks: Vec::new(),
    }
}

#[must_use]
pub fn compute_ruler(vp: &TimelineViewport, extent_px: f64, cfg: &RulerConfig) -> RulerTicks {
    if !extent_px.is_finite()
        || extent_px <= 0.0
        || !vp.time.start.is_finite()
        || !vp.time.span.is_finite()
        || vp.time.span <= 0.0
        || !vp.time.end().is_finite()
    {
        return empty_ruler(vp.unit);
    }

    match vp.unit {
        TimeUnit::Seconds => compute_seconds_ruler(vp, extent_px, cfg),
        TimeUnit::Samples => compute_samples_ruler(vp, extent_px, cfg),
        TimeUnit::BeatsBars => compute_beats_ruler(vp, extent_px, cfg),
    }
}

/// Resolves grid and marker snapping around `raw_time` within `cfg.tolerance_px`.
#[must_use]
pub fn resolve_snap(
    raw_time: f64,
    vp: &TimelineViewport,
    extent_px: f64,
    ticks: &RulerTicks,
    markers: &[Marker],
    cfg: &SnapConfig,
) -> SnapResult {
    resolve_snap_inner(raw_time, vp, extent_px, ticks, markers, None, cfg)
}

pub(crate) fn resolve_snap_inner(
    raw_time: f64,
    vp: &TimelineViewport,
    extent_px: f64,
    ticks: &RulerTicks,
    markers: &[Marker],
    exclude_marker: Option<MarkerId>,
    cfg: &SnapConfig,
) -> SnapResult {
    let clamped = clamp_time(raw_time, vp.time.total);
    let unit_per_px = vp.time.unit_per_px(extent_px);
    if !cfg.enabled
        || !extent_px.is_finite()
        || extent_px <= 0.0
        || !cfg.tolerance_px.is_finite()
        || cfg.tolerance_px <= 0.0
        || !unit_per_px.is_finite()
        || unit_per_px <= 0.0
    {
        return SnapResult {
            time: clamped,
            target: None,
        };
    }

    let tol_sec = cfg.tolerance_px * unit_per_px;
    let mut best_grid: Option<(f64, f64)> = None;
    if cfg.to_grid {
        for tick in &ticks.ticks {
            if !tick.time.is_finite() {
                continue;
            }
            let d = (tick.time - clamped).abs();
            if d <= tol_sec && best_grid.is_none_or(|(bd, _)| d < bd) {
                best_grid = Some((d, tick.time));
            }
        }
    }

    let mut best_marker: Option<(f64, MarkerId, f64)> = None;
    if cfg.to_markers {
        for m in markers {
            if exclude_marker == Some(m.id) || !m.time.is_finite() {
                continue;
            }
            let d = (m.time - clamped).abs();
            if d <= tol_sec && best_marker.is_none_or(|(bd, _, _)| d < bd) {
                best_marker = Some((d, m.id, m.time));
            }
        }
    }

    // Markers win ties against the nearest grid tick within half a logical pixel without
    // chaining across multiple nearby markers.
    let tie_bias = 0.5 * unit_per_px;
    let best_target = match (best_marker, best_grid) {
        (Some((md, id, mt)), Some((gd, _))) if md <= gd + tie_bias => {
            Some(SnapTarget::Marker { id, time: mt })
        }
        (Some((_, id, mt)), None) => Some(SnapTarget::Marker { id, time: mt }),
        (_, Some((_, gt))) => Some(SnapTarget::Grid(gt)),
        (None, None) => None,
    };

    let time = match best_target {
        Some(SnapTarget::Grid(t)) => clamp_time(t, vp.time.total),
        Some(SnapTarget::Marker { time, .. }) => clamp_time(time, vp.time.total),
        None => clamped,
    };

    SnapResult {
        time,
        target: best_target,
    }
}

fn compute_seconds_ruler(vp: &TimelineViewport, extent_px: f64, cfg: &RulerConfig) -> RulerTicks {
    let min_step = cfg.min_major_px.max(1.0) * vp.time.unit_per_px(extent_px);
    let mut major_step = pick_second_step(min_step);
    let px_per_sec = vp.time.px_per_unit(extent_px);
    let start = vp.time.start;
    let end = vp.time.end();

    for _ in 0..24 {
        let label_end = format_seconds(end, major_step);
        let label_start = format_seconds(start, major_step);
        let need_px = RulerTicks::estimate_label_px(&label_end, cfg)
            .max(RulerTicks::estimate_label_px(&label_start, cfg))
            + cfg.label_pad_px.max(0.0);
        let needed_px = need_px.max(cfg.min_major_px);
        if major_step * px_per_sec >= needed_px {
            break;
        }
        let next = pick_second_step(major_step * 1.000_001);
        if next <= major_step {
            major_step *= 2.0;
        } else {
            major_step = next;
        }
    }

    let minor_divs = pick_second_subdivisions(major_step, px_per_sec, cfg.min_minor_px);
    let minor_step = major_step / f64::from(minor_divs);
    let ticks = emit_uniform_ticks(vp, major_step, minor_step, minor_divs, cfg.max_ticks, |t| {
        format_seconds(t, major_step)
    });
    RulerTicks {
        unit: TimeUnit::Seconds,
        major_step_sec: major_step,
        minor_step_sec: minor_step,
        ticks,
    }
}

fn compute_samples_ruler(vp: &TimelineViewport, extent_px: f64, cfg: &RulerConfig) -> RulerTicks {
    let sr = vp.safe_sample_rate();
    let start_smp = vp.sec_to_samples(vp.time.start);
    let end_smp = vp.sec_to_samples(vp.time.end());
    let span_smp = end_smp - start_smp;
    if !start_smp.is_finite() || !end_smp.is_finite() || !span_smp.is_finite() || span_smp <= 0.0 {
        return empty_ruler(TimeUnit::Samples);
    }
    let px_per_smp = extent_px / span_smp;
    if !px_per_smp.is_finite() || px_per_smp <= 0.0 {
        return empty_ruler(TimeUnit::Samples);
    }
    let min_smp_step = (cfg.min_major_px.max(1.0) / px_per_smp).max(1.0);
    let mut major_smp = pick_125_step(min_smp_step).ceil().max(1.0);

    for _ in 0..24 {
        let need_px = RulerTicks::estimate_label_px(&format_samples(end_smp), cfg).max(
            RulerTicks::estimate_label_px(&format_samples(start_smp), cfg),
        ) + cfg.label_pad_px.max(0.0);
        let needed_px = need_px.max(cfg.min_major_px);
        if major_smp * px_per_smp >= needed_px {
            break;
        }
        let next = pick_125_step(major_smp * 1.000_001)
            .ceil()
            .max(major_smp + 1.0);
        major_smp = next;
    }

    let minor_divs = pick_sample_subdivisions(major_smp, px_per_smp, cfg.min_minor_px);
    let major_step_sec = major_smp / sr;
    let minor_step_sec = major_step_sec / f64::from(minor_divs);
    let ticks = emit_uniform_ticks(
        vp,
        major_step_sec,
        minor_step_sec,
        minor_divs,
        cfg.max_ticks,
        |t| format_samples((t * sr).round()),
    );
    RulerTicks {
        unit: TimeUnit::Samples,
        major_step_sec,
        minor_step_sec,
        ticks,
    }
}

fn compute_beats_ruler(vp: &TimelineViewport, extent_px: f64, cfg: &RulerConfig) -> RulerTicks {
    let bpm = vp.safe_bpm();
    let bpb = vp.safe_beats_per_bar();
    let bpb_f = f64::from(bpb);
    let start_beats = vp.sec_to_beats(vp.time.start);
    let end_beats = vp.sec_to_beats(vp.time.end());
    let span_beats = end_beats - start_beats;
    if !start_beats.is_finite()
        || !end_beats.is_finite()
        || !span_beats.is_finite()
        || span_beats <= 0.0
    {
        return empty_ruler(TimeUnit::BeatsBars);
    }
    let px_per_beat = extent_px / span_beats;
    if !px_per_beat.is_finite() || px_per_beat <= 0.0 {
        return empty_ruler(TimeUnit::BeatsBars);
    }
    let min_beats = cfg.min_major_px.max(1.0) / px_per_beat;
    let mut major_beats = pick_musical_step(min_beats, bpb_f);

    for _ in 0..24 {
        let worst = format_beats(end_beats.max(major_beats), bpb, major_beats);
        let first = format_beats(start_beats.max(0.0), bpb, major_beats);
        let need_px = RulerTicks::estimate_label_px(&worst, cfg)
            .max(RulerTicks::estimate_label_px(&first, cfg))
            + cfg.label_pad_px.max(0.0);
        let needed_px = need_px.max(cfg.min_major_px);
        if major_beats * px_per_beat >= needed_px {
            break;
        }
        let next = pick_musical_step(major_beats * 1.000_001, bpb_f);
        major_beats = if next > major_beats {
            next
        } else {
            major_beats * 2.0
        };
    }

    let minor_divs = pick_musical_subdivisions(major_beats, bpb_f, px_per_beat, cfg.min_minor_px);
    let sec_per_beat = 60.0 / bpm;
    let major_step_sec = major_beats * sec_per_beat;
    let minor_step_sec = major_step_sec / f64::from(minor_divs);
    let ticks = emit_uniform_ticks(
        vp,
        major_step_sec,
        minor_step_sec,
        minor_divs,
        cfg.max_ticks,
        |t| format_beats(t * (bpm / 60.0), bpb, major_beats),
    );
    RulerTicks {
        unit: TimeUnit::BeatsBars,
        major_step_sec,
        minor_step_sec,
        ticks,
    }
}

fn emit_uniform_ticks<F>(
    vp: &TimelineViewport,
    major_step: f64,
    minor_step: f64,
    minor_divs: u32,
    max_ticks: usize,
    fmt_major: F,
) -> Vec<RulerTick>
where
    F: Fn(f64) -> String,
{
    let start = vp.time.start;
    let end = vp.time.end();
    if !start.is_finite()
        || !end.is_finite()
        || !major_step.is_finite()
        || major_step <= 0.0
        || !minor_step.is_finite()
        || minor_step <= 0.0
    {
        return Vec::new();
    }
    let eps = major_step * 1e-7;
    let first_major = ((start - eps) / major_step).floor().max(0.0);
    let last_major = ((end + eps) / major_step).ceil().max(first_major);
    if !first_major.is_finite() || !last_major.is_finite() {
        return Vec::new();
    }

    let cap = max_ticks.max(1);
    let raw_count = (last_major - first_major).max(0.0);
    let major_count = if raw_count >= cap as f64 {
        cap
    } else {
        (raw_count as usize).saturating_add(1)
    };
    let mut out = Vec::with_capacity(major_count.min(cap).saturating_mul(2));

    let emit_minor = minor_divs > 1 && major_count.saturating_mul(minor_divs as usize) <= cap;
    let max_iters = cap.saturating_mul(2).max(2);
    let mut idx = first_major;
    let mut iters = 0usize;
    while idx <= last_major && out.len() < cap && iters < max_iters {
        iters += 1;
        let t = idx * major_step;
        if !t.is_finite() {
            break;
        }
        if t >= start - eps && t <= end + eps {
            let norm = vp.time.norm_of(t);
            if (-1e-6..=1.0 + 1e-6).contains(&norm) {
                out.push(RulerTick {
                    time: t.max(0.0),
                    norm: norm.clamp(0.0, 1.0),
                    kind: TickKind::Major,
                    label: Some(fmt_major(t.max(0.0))),
                });
            }
        }
        if emit_minor {
            for sub in 1..minor_divs {
                if out.len() >= cap {
                    break;
                }
                let mt = t + f64::from(sub) * minor_step;
                if mt >= start - eps && mt <= end + eps {
                    let norm = vp.time.norm_of(mt);
                    if (-1e-6..=1.0 + 1e-6).contains(&norm) {
                        out.push(RulerTick {
                            time: mt.max(0.0),
                            norm: norm.clamp(0.0, 1.0),
                            kind: TickKind::Minor,
                            label: None,
                        });
                    }
                }
            }
        }
        // Guard against f64 precision stall when idx >= 2^53.
        let next = idx + 1.0;
        if next <= idx {
            break;
        }
        idx = next;
    }

    out
}

fn pick_125_step(min_step: f64) -> f64 {
    let min_step = min_step.max(1e-9);
    let exp = min_step.log10().floor();
    let base = 10.0_f64.powf(exp);
    let norm = min_step / base;
    let mult = if norm <= 1.0 {
        1.0
    } else if norm <= 2.0 {
        2.0
    } else if norm <= 5.0 {
        5.0
    } else {
        10.0
    };
    mult * base
}

fn pick_second_step(min_step: f64) -> f64 {
    if min_step < 1.0 {
        return pick_125_step(min_step);
    }
    const NICE_SECS: &[f64] = &[
        1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
        14_400.0,
    ];
    for &step in NICE_SECS {
        if step >= min_step {
            return step;
        }
    }
    pick_125_step(min_step / 3600.0) * 3600.0
}

fn pick_second_subdivisions(major_step: f64, px_per_sec: f64, min_minor_px: f64) -> u32 {
    let candidates: &[u32] = if (major_step - 15.0).abs() < 1e-6 || (major_step - 30.0).abs() < 1e-6
    {
        &[3, 2]
    } else if (major_step - 60.0).abs() < 1e-6 || (major_step - 3600.0).abs() < 1e-6 {
        &[4, 2]
    } else {
        &[5, 4, 2]
    };
    let floor = min_minor_px.max(1.0);
    for &divs in candidates {
        if (major_step / f64::from(divs)) * px_per_sec >= floor {
            return divs;
        }
    }
    1
}

fn pick_sample_subdivisions(major_smp: f64, px_per_smp: f64, min_minor_px: f64) -> u32 {
    let floor = min_minor_px.max(1.0);
    for divs in [5_u32, 4, 2] {
        let step = major_smp / f64::from(divs);
        if step >= 1.0 && (step - step.round()).abs() < 1e-6 && step * px_per_smp >= floor {
            return divs;
        }
    }
    1
}

fn pick_musical_step(min_beats: f64, bpb: f64) -> f64 {
    let bpb = if bpb.is_finite() && bpb >= 1.0 {
        bpb
    } else {
        4.0
    };
    if !min_beats.is_finite() || min_beats <= 0.0 {
        return 1.0 / 64.0;
    }
    if min_beats < bpb {
        // Sub-beat powers of two from 1/64 beat up to 1 beat.
        let mut step = 1.0 / 64.0;
        while step <= 1.0 {
            if step >= min_beats {
                return step;
            }
            step *= 2.0;
        }
        // Above 1 beat, only pick steps that evenly divide the bar so major ticks never drift
        // across barlines in odd meters (e.g. 3/4, 5/4, 7/4).
        let bpb_u = bpb.round() as u32;
        if (bpb - f64::from(bpb_u)).abs() < 1e-6 && bpb_u >= 2 {
            for d in 2..bpb_u {
                if bpb_u.is_multiple_of(d) && f64::from(d) >= min_beats {
                    return f64::from(d);
                }
            }
        }
        return bpb;
    }
    let mut bars = 1.0_f64;
    while bars * bpb < min_beats {
        let next = bars * 2.0;
        if !next.is_finite() || !(next * bpb).is_finite() {
            break;
        }
        bars = next;
    }
    bars * bpb
}

fn pick_musical_subdivisions(
    major_beats: f64,
    bpb: f64,
    px_per_beat: f64,
    min_minor_px: f64,
) -> u32 {
    let floor = min_minor_px.max(1.0);
    let preferred: &[u32] = if major_beats >= bpb && (major_beats / bpb - 1.0).abs() < 1e-6 {
        let bpb_u = bpb.round() as u32;
        if (2..=16).contains(&bpb_u) {
            return if (major_beats / f64::from(bpb_u)) * px_per_beat >= floor {
                bpb_u
            } else if (major_beats / 2.0) * px_per_beat >= floor {
                2
            } else {
                1
            };
        }
        &[4, 2]
    } else {
        &[4, 2]
    };
    for &divs in preferred {
        if (major_beats / f64::from(divs)) * px_per_beat >= floor {
            return divs;
        }
    }
    1
}

/// Formats `t_sec` at the precision dictated by `step_sec`.
///
/// Rounds to the displayed decimal resolution before splitting hours, minutes, seconds, and
/// fractional digits so values like `60.96` roll over cleanly to `"01:01.0"`.
#[must_use]
pub fn format_seconds(t_sec: f64, step_sec: f64) -> String {
    let t = if t_sec.is_finite() {
        t_sec.max(0.0)
    } else {
        0.0
    };
    let step = if step_sec.is_finite() && step_sec > 0.0 {
        step_sec
    } else {
        1.0
    };
    if step < 0.001 {
        let decimals = decimal_places(step).clamp(3, 6);
        return format!("{t:.decimals$}s");
    }
    let decimals = if step < 1.0 {
        decimal_places(step).clamp(1, 3)
    } else {
        0
    };
    let scale = 10_u64.pow(decimals as u32);
    let scaled = (t * scale as f64).round().max(0.0) as u64;
    let total = scaled / scale;
    let frac = scaled % scale;

    if total >= 3600 || step >= 3600.0 {
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        if decimals > 0 {
            format!("{h:02}:{m:02}:{s:02}.{frac:0decimals$}")
        } else {
            format!("{h:02}:{m:02}:{s:02}")
        }
    } else if total >= 60 || step >= 60.0 {
        let m = total / 60;
        let s = total % 60;
        if decimals > 0 {
            format!("{m:02}:{s:02}.{frac:0decimals$}")
        } else {
            format!("{m:02}:{s:02}")
        }
    } else if decimals > 0 {
        format!("{total}.{frac:0decimals$}s")
    } else {
        format!("{total}s")
    }
}

/// Formats an exact sample index.
#[must_use]
pub fn format_samples(samples: f64) -> String {
    let n = if samples.is_finite() {
        samples.round().max(0.0) as u64
    } else {
        0
    };
    format!("{n} smp")
}

/// Formats a beat offset as `bar`, `bar.beat`, or `bar.beat.sub`.
#[must_use]
pub fn format_beats(beats: f64, beats_per_bar: u32, major_beats: f64) -> String {
    let bpb = f64::from(beats_per_bar.max(1));
    let safe_beats = if beats.is_finite() {
        beats.max(0.0) + 1e-9
    } else {
        1e-9
    };
    let bar = ((safe_beats / bpb).floor() as u64).saturating_add(1);
    if major_beats >= bpb - 1e-9 {
        return format!("{bar}");
    }
    let beat_in_bar = ((safe_beats % bpb).floor() as u64).saturating_add(1);
    if major_beats >= 1.0 - 1e-9 {
        return format!("{bar}.{beat_in_bar}");
    }
    let frac = safe_beats - safe_beats.floor();
    if major_beats >= 0.25 - 1e-9 {
        let sixteenth = ((frac * 4.0).floor() as u64).saturating_add(1);
        format!("{bar}.{beat_in_bar}.{sixteenth}")
    } else if major_beats >= 0.0625 - 1e-9 {
        let sub = ((frac * 16.0).floor() as u64).saturating_add(1);
        format!("{bar}.{beat_in_bar}.{sub}")
    } else {
        let sub = ((frac * 64.0).floor() as u64).saturating_add(1);
        format!("{bar}.{beat_in_bar}.{sub}")
    }
}

fn decimal_places(step: f64) -> usize {
    let s = step.abs().max(1e-6);
    (-s.log10()).ceil().max(0.0) as usize
}
