//! Procedural `16×16` studio vector audio icons ([`audio_glyph`]) with zero boxed backplates.
//! Designed for DSP controls where generic UI icon fonts lose precision or legibility.

use morf::geometry::Point;
use morf::prelude::El;
use morf::raw::{CanvasKey, Draw, Join, Path, canvas_keyed};
use morf_kit::paint::{solid, stroke};
use morf_kit::{Tokens, Tone};

/// Studio procedural `16×16` vector audio icon kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioGlyph {
    /// Smooth transient peak sliced flat against a crisp `0 dB` horizontal ceiling bar.
    HardClip,
    /// Smooth `tanh` S-curve waveshaper between subtle top/bottom threshold rails.
    SoftClip,
    /// Centered waveform peak expanding to meet top/bottom `0 dB` ceiling rails.
    Normalize,
    /// Three ascending velocity bars feeding a horizontal duration arrow.
    VelLength,
    /// Studio ADSR amplitude envelope silhouette (filled subtly when active).
    AmpEnv,
    /// Asymmetric harmonic waveshaper transfer curve.
    DriveDist,
    /// IEC 60417 standby power symbol (open arc with centered vertical stem).
    Power,
    /// Classic 45°-tilted DAW horseshoe magnet snap glyph.
    Snap,
    /// Greek capital delta: hear only the difference.
    Delta,
}

/// Renders a crisp `16×16` procedural vector audio icon with zero boxed backplate.
///
/// Idle icons paint in [`Tone::Dim`] at `1.35×` stroke weight; active icons shift to
/// [`Tone::Accent`] at `1.7×` stroke weight.
#[must_use]
pub fn audio_glyph(t: &Tokens, kind: AudioGlyph, active: bool) -> El {
    let base = if active {
        t.tone(Tone::Accent)
    } else {
        t.tone(Tone::Dim).mix(t.tone(Tone::Ink), 0.25)
    };
    let base_a = base.0.a.clamp(0.0, 1.0);
    let power_w = t.stroke.regular;
    let ink = base.with_alpha((if active { 1.0 } else { 0.88 }) * base_a);
    let ghost = base.with_alpha((if active { 0.30 } else { 0.24 }) * base_a);
    let fill = base.with_alpha(0.18 * base_a);
    let key = CanvasKey::new(0x6175_6467)
        .u64(kind as u64)
        .bool(active)
        .color(base)
        .f32(base_a)
        .f32(power_w)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let sx = r.w / 16.0;
        let sy = r.h / 16.0;
        let s = sx.min(sy);
        let pt = |x: f32, y: f32| Point::new(r.x + x * sx, r.y + y * sy);
        let sw = (if active { 1.7 } else { 1.35 }) * s;
        let mut st = stroke(sw, true);
        st.join = Join::Round;
        let mut ghost_st = stroke(1.0 * s, true);
        ghost_st.join = Join::Round;

        match kind {
            AudioGlyph::HardClip => {
                // Ghost original sine peak arching above the 0 dB ceiling bar.
                let over: Vec<Point> = (0..=14)
                    .map(|i| {
                        let u = i as f32 / 14.0;
                        let arch = (u * std::f32::consts::PI).sin();
                        pt(4.8 + 6.4 * u, 4.8 - 2.9 * arch)
                    })
                    .collect();
                // Bell-shaped transient wave sliced dead-flat across the y = 4.8 ceiling plateau.
                let mut clipped = Vec::with_capacity(16);
                for i in 0..=4 {
                    let u = i as f32 / 4.0;
                    let s_up = (u * std::f32::consts::FRAC_PI_2).sin();
                    clipped.push(pt(1.6 + 3.2 * u, 12.2 - 7.4 * s_up * s_up));
                }
                clipped.push(pt(11.2, 4.8));
                for i in 1..=4 {
                    let u = i as f32 / 4.0;
                    let s_dn = ((1.0 - u) * std::f32::consts::FRAC_PI_2).sin();
                    clipped.push(pt(11.2 + 3.2 * u, 12.2 - 7.4 * s_dn * s_dn));
                }
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(1.6, 12.2), pt(14.4, 12.2)]),
                        solid(ghost),
                        ghost_st.clone(),
                    ),
                    Draw::stroke(Path::polyline(&over), solid(ghost), ghost_st),
                    Draw::stroke(
                        Path::polyline(&[pt(1.6, 4.8), pt(14.4, 4.8)]),
                        solid(ink.with_alpha(0.55 * base_a)),
                        stroke(1.05 * s, true),
                    ),
                    Draw::stroke(Path::polyline(&clipped), solid(ink), st),
                ]
            }
            AudioGlyph::SoftClip => {
                let k = 3.4_f32;
                let denom = k.tanh().max(1e-5);
                let curve: Vec<Point> = (0..=28)
                    .map(|i| {
                        let u = 2.0 * (i as f32 / 28.0) - 1.0;
                        let y = (k * u).tanh() / denom;
                        pt(8.0 + 6.0 * u, 8.0 - 4.8 * y)
                    })
                    .collect();
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 3.2), pt(14.0, 3.2)]),
                        solid(ghost),
                        ghost_st.clone(),
                    ),
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 12.8), pt(14.0, 12.8)]),
                        solid(ghost),
                        ghost_st.clone(),
                    ),
                    Draw::stroke(
                        Path::polyline(&[pt(2.6, 12.8), pt(13.4, 3.2)]),
                        solid(ghost),
                        ghost_st,
                    ),
                    Draw::stroke(Path::polyline(&curve), solid(ink), st),
                ]
            }
            AudioGlyph::Normalize => {
                // Top and bottom 0 dB rails with a centered expanding peak + chevrons.
                let mut chev = Path::new();
                chev.move_to(pt(8.0, 2.8)).line_to(pt(8.0, 13.2));
                chev.move_to(pt(5.9, 5.2))
                    .line_to(pt(8.0, 2.9))
                    .line_to(pt(10.1, 5.2));
                chev.move_to(pt(5.9, 10.8))
                    .line_to(pt(8.0, 13.1))
                    .line_to(pt(10.1, 10.8));
                let mut wings = Path::new();
                wings.move_to(pt(2.0, 8.0)).line_to(pt(4.8, 8.0));
                wings.move_to(pt(11.2, 8.0)).line_to(pt(14.0, 8.0));
                vec![
                    Draw::stroke(wings, solid(ghost), ghost_st),
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 2.4), pt(14.0, 2.4)]),
                        solid(ink),
                        stroke(1.25 * s, true),
                    ),
                    Draw::stroke(
                        Path::polyline(&[pt(2.0, 13.6), pt(14.0, 13.6)]),
                        solid(ink),
                        stroke(1.25 * s, true),
                    ),
                    Draw::stroke(chev, solid(ink), st),
                ]
            }
            AudioGlyph::VelLength => {
                let mut bars = Path::new();
                for (x, top) in [(2.2_f32, 9.5_f32), (4.8, 6.6), (7.4, 3.6)] {
                    bars.move_to(pt(x, 12.6)).line_to(pt(x, top));
                }
                let mut arrow = Path::new();
                arrow.move_to(pt(9.6, 8.1)).line_to(pt(14.2, 8.1));
                arrow
                    .move_to(pt(12.2, 5.9))
                    .line_to(pt(14.2, 8.1))
                    .line_to(pt(12.2, 10.3));
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(1.6, 12.6), pt(8.4, 12.6)]),
                        solid(ghost),
                        ghost_st,
                    ),
                    Draw::stroke(bars, solid(ink), st.clone()),
                    Draw::stroke(arrow, solid(ink), st),
                ]
            }
            AudioGlyph::AmpEnv => {
                let env = [
                    pt(1.8, 12.8),
                    pt(4.5, 3.0),
                    pt(7.7, 7.2),
                    pt(10.8, 7.2),
                    pt(14.2, 12.8),
                ];
                let mut out = Vec::with_capacity(3);
                out.push(Draw::stroke(
                    Path::polyline(&[pt(1.8, 12.8), pt(14.2, 12.8)]),
                    solid(ghost),
                    ghost_st,
                ));
                if active {
                    let mut area = Path::new();
                    area.move_to(env[0]);
                    for &p in &env[1..] {
                        area.line_to(p);
                    }
                    area.close();
                    out.push(Draw::fill(area, solid(fill)));
                }
                out.push(Draw::stroke(Path::polyline(&env), solid(ink), st));
                out
            }
            AudioGlyph::DriveDist => {
                // Asymmetric tube/harmonic waveshaper transfer curve with 1:1 ghost & clip tick.
                let offset = 0.55_f32;
                let gain = 3.2_f32;
                let hi = (gain + offset).tanh();
                let lo = (-gain + offset).tanh();
                let curve: Vec<Point> = (0..=28)
                    .map(|i| {
                        let u = 2.0 * (i as f32 / 28.0) - 1.0;
                        let raw = (gain * u + offset).tanh();
                        let norm = (2.0 * (raw - lo) / (hi - lo)) - 1.0;
                        pt(8.0 + 5.8 * u, 8.0 - 5.2 * norm)
                    })
                    .collect();
                vec![
                    Draw::stroke(
                        Path::polyline(&[pt(2.2, 13.2), pt(13.8, 2.8)]),
                        solid(ghost),
                        ghost_st.clone(),
                    ),
                    Draw::stroke(
                        Path::polyline(&[pt(9.6, 2.8), pt(13.8, 2.8)]),
                        solid(ghost),
                        ghost_st,
                    ),
                    Draw::stroke(Path::polyline(&curve), solid(ink), st),
                ]
            }
            AudioGlyph::Power => {
                // Match `morf_kit::Symbol::Power` geometry and optical proportions inside 16x16.
                let cx = 8.0_f32;
                let cy = 8.0_f32;
                let rad = 5.44_f32;
                let start = (-55.0_f32).to_radians();
                let end = 235.0_f32.to_radians();
                let arc: Vec<Point> = (0..=20)
                    .map(|i| {
                        let a = start + (end - start) * (i as f32 / 20.0);
                        pt(cx + rad * a.cos(), cy + rad * a.sin())
                    })
                    .collect();
                let mut stem = Path::new();
                stem.move_to(pt(cx, 1.92)).line_to(pt(cx, 7.68));
                let p_st = stroke(power_w, true);
                vec![
                    Draw::stroke(Path::polyline(&arc), solid(ink), p_st.clone()),
                    Draw::stroke(stem, solid(ink), p_st),
                ]
            }
            AudioGlyph::Delta => {
                let mut body = Path::new();
                body.move_to(pt(8.0, 2.8));
                body.line_to(pt(13.6, 13.0));
                body.line_to(pt(2.4, 13.0));
                body.close();
                let mut line = stroke((if active { 1.6 } else { 1.35 }) * s, true);
                line.join = Join::Round;
                let mut out = Vec::with_capacity(2);
                if active {
                    out.push(Draw::fill(body.clone(), solid(fill)));
                }
                out.push(Draw::stroke(body, solid(ink), line));
                out
            }
            AudioGlyph::Snap => {
                // Classic 45°-tilted DAW horseshoe magnet: loop apex top-right, parallel arms
                // with flat pole caps and crisp separator bars pointing bottom-left.
                let k = std::f32::consts::FRAC_1_SQRT_2;
                let (ox, oy) = (7.9_f32, 8.1_f32);
                let to_pt = |l: f32, w: f32| pt(ox + (l + w) * k, oy + (-l + w) * k);
                let r_out = 4.6_f32;
                let r_in = 1.9_f32;
                let arm = 4.2_f32;
                let sep = -arm + 2.0_f32;

                let mut body = Path::new();
                body.move_to(to_pt(-arm, -r_out));
                body.line_to(to_pt(0.0, -r_out));
                for i in 1..=18 {
                    let a = -std::f32::consts::FRAC_PI_2 + (i as f32 / 18.0) * std::f32::consts::PI;
                    body.line_to(to_pt(r_out * a.cos(), r_out * a.sin()));
                }
                body.line_to(to_pt(-arm, r_out));
                body.line_to(to_pt(-arm, r_in));
                body.line_to(to_pt(0.0, r_in));
                for i in 1..=16 {
                    let a = std::f32::consts::FRAC_PI_2 - (i as f32 / 16.0) * std::f32::consts::PI;
                    body.line_to(to_pt(r_in * a.cos(), r_in * a.sin()));
                }
                body.line_to(to_pt(-arm, -r_in));
                body.close();

                let mut poles = Path::new();
                poles.move_to(to_pt(sep, -r_out)).line_to(to_pt(sep, -r_in));
                poles.move_to(to_pt(sep, r_in)).line_to(to_pt(sep, r_out));

                let mut mag_st = stroke((if active { 1.45 } else { 1.25 }) * s, true);
                mag_st.join = Join::Round;
                let mut out = Vec::with_capacity(3);
                if active {
                    out.push(Draw::fill(body.clone(), solid(fill)));
                }
                out.push(Draw::stroke(body, solid(ink), mag_st.clone()));
                out.push(Draw::stroke(poles, solid(ink), mag_st));
                out
            }
        }
    })
    .size(16.0, 16.0)
    .fixed()
}
