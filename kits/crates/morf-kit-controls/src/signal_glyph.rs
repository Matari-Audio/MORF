//! Live procedural `16×16` lane micro-instruments ([`signal_glyph`]) and `22×22` breathing
//! modulation assignment irises ([`mod_iris`]).

use std::f32::consts::{FRAC_PI_2, TAU};

use morf::geometry::Point;
use morf::prelude::{A11y, Cursor, El};
use morf::raw::{CanvasKey, Draw, Join, Path, canvas_keyed};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{Tokens, Tone, activated};

/// Procedural `16×16` lane micro-instrument kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SignalGlyph {
    Pitch,
    Amp,
    Wave,
    Drive,
    Sat,
    Spectrum,
    NoiseAmp,
    Stereo,
    Grit,
}

const NOISE_BURST: [f32; 11] = [
    0.0, -0.45, 0.78, -0.96, 0.64, -0.82, 1.0, -0.66, 0.48, -0.26, 0.0,
];

/// Renders a live `16×16` procedural vector micro-instrument in [`Tone::Accent`], driven by
/// `level` (`0.0..=1.0`) and `active` state.
#[must_use]
pub fn signal_glyph(t: &Tokens, kind: SignalGlyph, level: f32, active: bool) -> El {
    let v = level.clamp(0.0, 1.0);
    let base = t.tone(Tone::Accent);
    let base_a = base.0.a.clamp(0.0, 1.0);
    let alpha = (if active { 0.96 } else { 0.72 }) * base_a;
    let ink = base.with_alpha(alpha);
    let ghost = base.with_alpha(0.22 * base_a);
    let key = CanvasKey::new(0x7369_6767)
        .u64(kind as u64)
        .f32(v)
        .bool(active)
        .color(base)
        .f32(base_a)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let sx = r.w / 16.0;
        let sy = r.h / 16.0;
        let s = sx.min(sy);
        let pt = |x: f32, y: f32| Point::new(r.x + x * sx, r.y + y * sy);
        let mut st = stroke(1.35 * s, true);
        st.join = Join::Round;

        match kind {
            SignalGlyph::Pitch => {
                let cycles = 0.85 + (3.35 - 0.85) * v;
                let pts: Vec<Point> = (0..41)
                    .map(|i| {
                        let u = i as f32 / 40.0;
                        pt(1.5 + 13.0 * u, 8.0 - 4.6 * (u * cycles * TAU).sin())
                    })
                    .collect();
                vec![Draw::stroke(Path::polyline(&pts), solid(ink), st)]
            }
            SignalGlyph::Amp => {
                // Live fast-attack exponential decay amplitude envelope contour.
                let y_base = 13.0_f32;
                let peak_h = 0.6 + (y_base - 2.8 - 0.6) * v;
                let decay_end = (-3.6_f32).exp();
                let mut pts = Vec::with_capacity(33);
                for i in 0..=32 {
                    let u = i as f32 / 32.0;
                    let env = if u <= 0.14 {
                        ((u / 0.14) * FRAC_PI_2).sin()
                    } else {
                        let d = (u - 0.14) / 0.86;
                        (((-3.6 * d).exp() - decay_end) / (1.0 - decay_end)).max(0.0)
                    };
                    pts.push(pt(1.6 + 12.8 * u, y_base - peak_h * env));
                }
                let mut area = Path::new();
                area.move_to(pt(1.6, y_base));
                for &p in &pts {
                    area.line_to(p);
                }
                area.line_to(pt(14.4, y_base));
                area.close();
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(1.6, y_base), pt(14.4, y_base)]),
                        solid(ghost),
                        stroke(1.0 * s, true),
                    ),
                    Draw::fill(area, solid(base.with_alpha(0.16 * base_a))),
                    Draw::stroke(Path::polyline(&pts), solid(ink), st),
                ]
            }
            SignalGlyph::Wave => {
                let pts: Vec<Point> = (0..33)
                    .map(|i| {
                        let u = i as f32 / 32.0;
                        let p = (u * 1.5).fract();
                        let sine = (p * TAU).sin();
                        let tri = if p < 0.25 {
                            4.0 * p
                        } else if p < 0.75 {
                            2.0 - 4.0 * p
                        } else {
                            4.0 * p - 4.0
                        };
                        let saw = 1.0 - 2.0 * p;
                        let pulse = ((0.5 - p) * 20.0).tanh();
                        let w = if v < 1.0 / 3.0 {
                            sine + (tri - sine) * (v * 3.0)
                        } else if v < 2.0 / 3.0 {
                            tri + (saw - tri) * ((v - 1.0 / 3.0) * 3.0)
                        } else {
                            saw + (pulse - saw) * ((v - 2.0 / 3.0) * 3.0)
                        };
                        pt(1.5 + 13.0 * u, 8.0 - 4.6 * w)
                    })
                    .collect();
                vec![Draw::stroke(Path::polyline(&pts), solid(ink), st)]
            }
            SignalGlyph::Drive => {
                // Saturating tanh transfer curve with 1:1 diagonal ghost and clip-ceiling ticks.
                let k = 0.6 + 8.4 * v;
                let denom = k.tanh().max(1e-5);
                let pts: Vec<Point> = (0..=32)
                    .map(|i| {
                        let u = 2.0 * (i as f32 / 32.0) - 1.0;
                        let f = (k * u).tanh() / denom;
                        pt(8.0 + 6.0 * u, 8.0 - 5.5 * f)
                    })
                    .collect();
                let ghost_st = stroke(1.0 * s, true);
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 13.5), pt(14.0, 2.5)]),
                        solid(ghost),
                        ghost_st.clone(),
                    ),
                    Draw::stroke(
                        Path::polyline(&[pt(9.8, 2.5), pt(14.0, 2.5)]),
                        solid(ghost),
                        ghost_st.clone(),
                    ),
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 13.5), pt(6.2, 13.5)]),
                        solid(ghost),
                        ghost_st,
                    ),
                    Draw::stroke(Path::polyline(&pts), solid(ink), st),
                ]
            }
            SignalGlyph::Sat => {
                // 4-stage transfer shape: Soft (tanh) -> Hard (clip) -> Tube (asymmetric) -> Fold (sine fold).
                let pts: Vec<Point> = (0..29)
                    .map(|i| {
                        let u = 2.0 * (i as f32 / 28.0) - 1.0;
                        let soft = (2.2 * u).tanh() / 2.2_f32.tanh();
                        let hard = (1.75 * u).clamp(-1.0, 1.0);
                        let tube =
                            (((2.4 * u + 0.38).tanh() - 0.38_f32.tanh()) * 0.88).clamp(-1.0, 1.0);
                        let fold = (2.8 * FRAC_PI_2 * u).sin();
                        let f = if v < 1.0 / 3.0 {
                            soft + (hard - soft) * (v * 3.0)
                        } else if v < 2.0 / 3.0 {
                            hard + (tube - hard) * ((v - 1.0 / 3.0) * 3.0)
                        } else {
                            tube + (fold - tube) * ((v - 2.0 / 3.0) * 3.0)
                        };
                        pt(8.0 + 6.0 * u, 8.0 - 5.6 * f)
                    })
                    .collect();
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 14.0), pt(14.0, 2.0)]),
                        solid(ghost),
                        st.clone(),
                    ),
                    Draw::stroke(Path::polyline(&pts), solid(ink), st),
                ]
            }
            SignalGlyph::Spectrum => {
                let w1 = 0.14 - 0.05 * v;
                let w2 = 0.12 - 0.045 * v;
                let pts: Vec<Point> = (0..24)
                    .map(|i| {
                        let u = i as f32 / 23.0;
                        let b1 = (-((u - 0.30) / w1).powi(2)).exp();
                        let b2 = (-((u - 0.72) / w2).powi(2)).exp();
                        let lift = ((0.15 + 0.85 * v) * (0.95 * b1 + 0.78 * b2)).clamp(0.0, 1.0);
                        pt(1.5 + 13.0 * u, 11.5 - 8.6 * lift)
                    })
                    .collect();
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(1.5, 11.5), pt(14.5, 11.5)]),
                        solid(ghost),
                        st.clone(),
                    ),
                    Draw::stroke(Path::polyline(&pts), solid(ink), st),
                ]
            }
            SignalGlyph::NoiseAmp => {
                // Symmetrical bipolar jagged audio noise-burst waveform centered on y = 8.0.
                let amp = 0.35 + 5.05 * v;
                let last = (NOISE_BURST.len() - 1) as f32;
                let pts: Vec<Point> = NOISE_BURST
                    .iter()
                    .enumerate()
                    .map(|(i, &sample)| pt(1.4 + 13.2 * (i as f32 / last), 8.0 - sample * amp))
                    .collect();
                let mut burst_st = stroke(1.25 * s, true);
                burst_st.join = Join::Round;
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(1.4, 8.0), pt(14.6, 8.0)]),
                        solid(ghost),
                        stroke(0.95 * s, true),
                    ),
                    Draw::stroke(Path::polyline(&pts), solid(ink), burst_st),
                ]
            }
            SignalGlyph::Stereo => {
                // True mono-to-stereo split: a single crisp centered ring at 0% (with a subtle
                // mono focus core) that separates smoothly into twin L/R stereo rings as width rises.
                let mut ring_st = stroke(1.25 * s, true);
                ring_st.join = Join::Round;
                let spread = 3.55 * v;
                let rad = (3.45 - 0.25 * v) * s;
                let mut out = Vec::with_capacity(3);
                if v < 0.04 {
                    out.push(Draw::stroke(disc(pt(8.0, 8.0), rad), solid(ink), ring_st));
                    out.push(Draw::fill(
                        disc(pt(8.0, 8.0), 1.05 * s),
                        solid(ink.with_alpha(alpha * 0.85)),
                    ));
                } else {
                    out.push(Draw::stroke(
                        disc(pt(8.0 - spread, 8.0), rad),
                        solid(ink.with_alpha(alpha * 0.78)),
                        ring_st.clone(),
                    ));
                    out.push(Draw::stroke(
                        disc(pt(8.0 + spread, 8.0), rad),
                        solid(ink),
                        ring_st,
                    ));
                    let mono_core = (1.0 - v * 2.5).clamp(0.0, 1.0);
                    if mono_core > 0.02 {
                        out.push(Draw::fill(
                            disc(pt(8.0, 8.0), 0.9 * s),
                            solid(ink.with_alpha(alpha * 0.65 * mono_core)),
                        ));
                    }
                }
                out
            }
            SignalGlyph::Grit => {
                // Fracturing crackle/dropout wave: smooth unbroken horizontal trace at 0% grit;
                // as grit rises, sharp serrated transient spikes erupt while crisp dropout gaps
                // tear open across the trace.
                let mut out = Vec::with_capacity(5);
                out.push(Draw::stroke(
                    Path::polyline(&[pt(1.5, 8.0), pt(14.5, 8.0)]),
                    solid(ghost),
                    stroke(1.0 * s, true),
                ));
                let mut crack_st = stroke(1.3 * s, true);
                crack_st.join = Join::Round;
                // 3 burst clusters separated by growing dropout gaps.
                type GritSeg = (f32, f32, [(f32, f32); 4]);
                let gap = 1.65 * v;
                let spikes = 0.55 + 4.45 * v;
                let segs: [GritSeg; 3] = [
                    (
                        1.6,
                        (5.2 - gap * 0.55).max(2.6),
                        [(0.0, 0.0), (0.35, -0.78), (0.68, 0.62), (1.0, 0.0)],
                    ),
                    (
                        (5.8 + gap * 0.45).min(6.9),
                        (10.2 - gap * 0.45).max(9.1),
                        [(0.0, 0.0), (0.32, 1.0), (0.66, -0.95), (1.0, 0.0)],
                    ),
                    (
                        (10.8 + gap * 0.55).min(13.4),
                        14.4,
                        [(0.0, 0.0), (0.36, -0.82), (0.70, 0.54), (1.0, 0.0)],
                    ),
                ];
                for (x0, x1, shape) in segs {
                    let pts: Vec<Point> = shape
                        .iter()
                        .map(|&(u, amp)| pt(x0 + (x1 - x0) * u, 8.0 + amp * spikes))
                        .collect();
                    out.push(Draw::stroke(
                        Path::polyline(&pts),
                        solid(ink),
                        crack_st.clone(),
                    ));
                }
                out
            }
        }
    })
    .size(16.0, 16.0)
    .fixed()
}

/// Renders a live `16×16` sampled curve micro-trace (`samples` normalized to `0.0..=1.0`, e.g. a
/// live advancing spectrum or single-cycle wave) with an optional horizontal `baseline`.
#[must_use]
pub fn signal_trace(t: &Tokens, samples: &[f32], baseline: Option<f32>, active: bool) -> El {
    let base = t.tone(Tone::Accent);
    let base_a = base.0.a.clamp(0.0, 1.0);
    let ink = base.with_alpha((if active { 0.96 } else { 0.76 }) * base_a);
    let ghost = base.with_alpha(0.20 * base_a);
    let fill_c = base.with_alpha((if active { 0.18 } else { 0.10 }) * base_a);
    let pts_norm: Vec<f32> = if samples.len() >= 2 {
        samples.iter().map(|v| v.clamp(0.0, 1.0)).collect()
    } else {
        vec![0.5, 0.5]
    };
    let mut key = CanvasKey::new(0x7374_7263)
        .bool(active)
        .color(base)
        .opt_f32(baseline)
        .u64(pts_norm.len() as u64);
    for &v in &pts_norm {
        key = key.f32((v * 512.0).round());
    }
    canvas_keyed(key.finish(), move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let (sx, sy) = (r.w / 16.0, r.h / 16.0);
        let s = sx.min(sy);
        let pt = |x: f32, y: f32| Point::new(r.x + x * sx, r.y + y * sy);
        let y_of = |v: f32| 13.4 - 10.8 * v;
        let n = (pts_norm.len() - 1).max(1) as f32;
        let pts: Vec<Point> = pts_norm
            .iter()
            .enumerate()
            .map(|(i, &v)| pt(1.2 + 13.6 * (i as f32 / n), y_of(v)))
            .collect();
        let mut st = stroke(1.3 * s, true);
        st.join = Join::Round;
        let mut out = Vec::with_capacity(3);
        if let Some(bv) = baseline {
            let by = y_of(bv.clamp(0.0, 1.0));
            let mut area = pts.clone();
            area.push(pt(14.8, by));
            area.push(pt(1.2, by));
            let mut fill_path = Path::new();
            if let Some(&first) = area.first() {
                fill_path.move_to(first);
                for &p in &area[1..] {
                    fill_path.line_to(p);
                }
                fill_path.close();
            }
            out.push(Draw::fill(fill_path, solid(fill_c)));
            out.push(Draw::stroke(
                Path::polyline(&[pt(1.2, by), pt(14.8, by)]),
                solid(ghost),
                stroke(0.95 * s, true),
            ));
        }
        out.push(Draw::stroke(Path::polyline(&pts), solid(ink), st));
        out
    })
    .size(16.0, 16.0)
    .fixed()
}

/// Interactive `22×22` breathing modulation assignment iris (`role = "switch"`). Returns
/// `(element, activated_this_frame)`.
pub fn mod_iris(
    ui: &mut morf::Ui,
    t: &Tokens,
    id: &str,
    name: impl Into<String>,
    depth: f32,
    active: bool,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let hover = morf_kit::hover(ui, t, id);
    let press = morf_kit::press(ui, t, id);
    let focus = ui.focus_visible(id);
    let d = depth.clamp(0.0, 1.0);
    let accent = t.tone(Tone::Accent);
    let ink = t.tone(Tone::Ink);
    let focus_c = focus.then(|| t.tone(t.chrome.focus_ring));
    let fw = t.chrome.focus_width;
    let key = CanvasKey::new(0x6972_6973)
        .f32(d)
        .bool(active)
        .f32(hover)
        .f32(press)
        .color(accent)
        .color(ink)
        .opt_color(focus_c)
        .f32(fw)
        .finish();
    let el = canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let k = (r.w.min(r.h) / 22.0).max(0.0);
        let mut out = Vec::with_capacity(4);
        if active {
            out.push(Draw::fill(disc(c, 9.5 * k), solid(accent.with_alpha(0.14))));
        } else if hover > 0.0 {
            out.push(Draw::fill(
                disc(c, 9.5 * k),
                solid(ink.with_alpha(0.06 * hover)),
            ));
        }
        let ring_c = if active {
            accent
        } else {
            ink.with_alpha(0.16 + 0.18 * hover)
        };
        let ring_r = (6.6 - 0.3 * press).max(0.0) * k;
        out.push(Draw::stroke(
            disc(c, ring_r),
            solid(ring_c),
            stroke(1.35 * k, true),
        ));
        let pupil_r = (1.45 + 4.0 * d) * k;
        let pupil_a = if active || d > 0.005 {
            0.48 + 0.52 * d
        } else {
            0.18 + 0.15 * hover
        };
        out.push(Draw::fill(
            disc(c, pupil_r),
            solid(accent.with_alpha(pupil_a.clamp(0.0, 1.0))),
        ));
        if let Some(fc) = focus_c {
            out.push(Draw::stroke(
                disc(c, (11.0 * k - fw * 0.5).max(0.0)),
                solid(fc),
                stroke(fw, false),
            ));
        }
        out
    })
    .size(22.0, 22.0)
    .fixed()
    .cursor(Cursor::Pointer)
    .a11y(A11y::new(name, "switch").value(if active { "on" } else { "off" }))
    .focusable()
    .id(id);
    (el, clicked)
}
