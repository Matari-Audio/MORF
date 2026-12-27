//! Procedural studio vector audio icons ([`audio_glyph`]) with zero boxed backplates.
//! Designed on a `16×16` vector grid and sized from [`Tokens::size`](morf_kit::Tokens::size)
//! (`t.size.icon`) for DSP controls where generic UI icon fonts lose precision or legibility.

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
    /// IEC 60417 standby power symbol (open arc with centered vertical stem).
    Power,
    /// Classic 45°-tilted DAW horseshoe magnet snap glyph.
    Snap,
    /// Greek capital delta: hear only the difference.
    Delta,
    /// Polarity invert symbol (circle with 45° diagonal slash).
    Polarity,
    /// Single centered ring representing mono routing.
    Mono,
    /// Twin interlocking rings representing stereo routing.
    Stereo,
}

/// Renders a crisp procedural vector audio icon sized to `t.size.icon` with zero boxed backplate.
///
/// Idle icons paint in [`Tone::Dim`] at `1.35×` stroke weight; active icons shift to
/// [`Tone::Accent`] at `1.7×` stroke weight.
#[must_use]
pub fn audio_glyph(t: &Tokens, kind: AudioGlyph, active: bool) -> El {
    let side = t.size.icon;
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
        .u64(u64::from(side.to_bits()))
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
            AudioGlyph::Polarity => {
                let (cx, cy, rad) = (8.0_f32, 8.0_f32, 4.6_f32);
                let mut ring = Path::new();
                for i in 0..24 {
                    let a = i as f32 * std::f32::consts::TAU / 24.0;
                    let p = pt(cx + rad * a.cos(), cy + rad * a.sin());
                    if i == 0 {
                        ring.move_to(p);
                    } else {
                        ring.line_to(p);
                    }
                }
                ring.close();
                let mut slash = Path::new();
                slash.move_to(pt(3.2, 12.8)).line_to(pt(12.8, 3.2));
                vec![
                    Draw::stroke(ring, solid(ink), st.clone()),
                    Draw::stroke(slash, solid(ink), st),
                ]
            }
            AudioGlyph::Mono => {
                let (cx, cy, rad) = (8.0_f32, 8.0_f32, 4.5_f32);
                let mut ring = Path::new();
                for i in 0..28 {
                    let a = i as f32 * std::f32::consts::TAU / 28.0;
                    let p = pt(cx + rad * a.cos(), cy + rad * a.sin());
                    if i == 0 {
                        ring.move_to(p);
                    } else {
                        ring.line_to(p);
                    }
                }
                ring.close();
                let mut out = Vec::with_capacity(2);
                if active {
                    out.push(Draw::fill(ring.clone(), solid(fill)));
                }
                out.push(Draw::stroke(ring, solid(ink), st));
                out
            }
            AudioGlyph::Stereo => {
                let ring_at = |cx: f32| {
                    let (cy, rad) = (8.0_f32, 4.5_f32);
                    let mut ring = Path::new();
                    for i in 0..28 {
                        let a = i as f32 * std::f32::consts::TAU / 28.0;
                        let p = pt(cx + rad * a.cos(), cy + rad * a.sin());
                        if i == 0 {
                            ring.move_to(p);
                        } else {
                            ring.line_to(p);
                        }
                    }
                    ring.close();
                    ring
                };
                let left = ring_at(5.25);
                let right = ring_at(10.75);
                let stereo_fill = base.with_alpha(0.14 * base_a);
                let mut out = Vec::with_capacity(4);
                if active {
                    out.push(Draw::fill(left.clone(), solid(stereo_fill)));
                    out.push(Draw::fill(right.clone(), solid(stereo_fill)));
                }
                out.push(Draw::stroke(left, solid(ink), st.clone()));
                out.push(Draw::stroke(right, solid(ink), st));
                out
            }
        }
    })
    .size(side, side)
    .fixed()
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Align, Input, Justify, row};
    use morf_kit::testing::Bench;

    #[test]
    fn polarity_mono_and_stereo_glyphs_render_distinct_idle_and_active_frames() {
        let t = Tokens::studio();
        let mut rendered = Vec::new();
        for kind in [AudioGlyph::Polarity, AudioGlyph::Mono, AudioGlyph::Stereo] {
            let draw = |active: bool| {
                let mut b = Bench::new((24.0, 24.0));
                b.frame(Input::default(), &mut |_| {
                    row([audio_glyph(&t, kind, active)])
                        .align(Align::Center)
                        .justify(Justify::Center)
                        .fill(t.tone(Tone::Surface))
                        .size(24.0, 24.0)
                });
                b.render(2.0)
            };
            let idle = draw(false);
            let active = draw(true);
            let bg = idle.pixel(0, 0);
            let count = |px: &morf::raw::Pixmap| {
                (0..px.height())
                    .flat_map(|y| (0..px.width()).map(move |x| px.pixel(x, y)))
                    .filter(|p| {
                        p[0].abs_diff(bg[0]) as u32
                            + p[1].abs_diff(bg[1]) as u32
                            + p[2].abs_diff(bg[2]) as u32
                            > 12
                    })
                    .count()
            };
            assert!(count(&idle) > 16, "{kind:?} idle blank");
            assert!(count(&active) > 16, "{kind:?} active blank");
            assert_ne!(
                idle.data(),
                active.data(),
                "{kind:?} active must differ visually from idle"
            );
            rendered.push(active.data().to_vec());
        }
        assert_ne!(rendered[0], rendered[1], "Polarity and Mono must differ");
        assert_ne!(rendered[1], rendered[2], "Mono and Stereo must differ");
        assert_ne!(rendered[0], rendered[2], "Polarity and Stereo must differ");
    }

    #[test]
    fn audio_glyph_sits_centered_inside_picture_button_at_control_20_without_overflow() {
        use crate::button::{Variant, button};

        let mut compact = Tokens::studio();
        compact.size.control = 20.0;

        for t in [compact, Tokens::studio()] {
            let mut b = Bench::new((80.0, 40.0));
            b.frame(Input::default(), &mut |ui| {
                let btn = button(ui, &t, "btn", "Polarity")
                    .variant(Variant::Soft)
                    .tone(Tone::Ink)
                    .role("switch")
                    .picture(t.size.control, |inner, _| {
                        audio_glyph(inner, AudioGlyph::Polarity, true).id("glyph")
                    })
                    .el();
                row([btn]).align(Align::Center).justify(Justify::Center)
            });
            let btn_r = b.rect("btn");
            let glyph_r = b.rect("glyph");
            let expected_icon = t.in_box(t.size.control).size.icon;
            assert!(
                (glyph_r.w - expected_icon).abs() <= 0.5
                    && (glyph_r.h - expected_icon).abs() <= 0.5,
                "audio_glyph must size from t.size.icon={expected_icon} (control={}); got {glyph_r:?}",
                t.size.control
            );
            assert!(
                glyph_r.x >= btn_r.x - 0.5
                    && glyph_r.x + glyph_r.w <= btn_r.x + btn_r.w + 0.5
                    && glyph_r.y >= btn_r.y - 0.5
                    && glyph_r.y + glyph_r.h <= btn_r.y + btn_r.h + 0.5,
                "audio_glyph must not overflow button bounds (control={}): btn={btn_r:?} glyph={glyph_r:?}",
                t.size.control
            );
            let left_margin = glyph_r.x - btn_r.x;
            let right_margin = (btn_r.x + btn_r.w) - (glyph_r.x + glyph_r.w);
            assert!(
                (left_margin - right_margin).abs() <= 0.5,
                "audio_glyph must be horizontally centered inside button (control={}): left={left_margin} right={right_margin} btn={btn_r:?} glyph={glyph_r:?}",
                t.size.control
            );
        }
    }

    #[test]
    fn audio_glyph_rerasterizes_when_icon_size_changes() {
        let mut small = Tokens::studio();
        small.size.icon = 12.0;
        let mut large = Tokens::studio();
        large.size.icon = 18.0;

        let render = |t: &Tokens| {
            let mut b = Bench::new((24.0, 24.0));
            b.frame(Input::default(), &mut |_| {
                row([audio_glyph(t, AudioGlyph::Polarity, true)])
                    .align(Align::Center)
                    .justify(Justify::Center)
                    .fill(t.tone(Tone::Surface))
                    .size(24.0, 24.0)
            });
            b.render(2.0)
        };
        assert_ne!(
            render(&small).data(),
            render(&large).data(),
            "audio_glyph must re-rasterize when t.size.icon changes"
        );
    }
}
