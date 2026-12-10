//! Symbols: small line drawings that stand for a thing instead of naming it. Each is a pure
//! function of its rectangle, the colour, and which variant to draw, drawn with
//! [`weight::LINE`] so every symbol in the editor has the same weight.

use std::f32::consts::{PI, TAU};

use morf::Rect;
use morf::geometry::vector::{Draw, Path};
use morf::geometry::{Point, Rect as PathRect};
use morf::theme::Color;

use super::micplan::POLAR_ALPHA;
use super::theme::{paint, segment, stroke, weight};

fn centre(r: Rect) -> (Point, f32) {
    (
        Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5),
        r.w.min(r.h) * 0.5,
    )
}

fn circle(c: Point, rad: f32) -> Path {
    let mut p = Path::new();
    p.circle(c, rad);
    p
}

fn line(ops: &mut Vec<Draw>, a: Point, b: Point, color: Color) {
    ops.push(Draw::stroke(
        segment(a, b),
        paint(color),
        stroke(weight::LINE),
    ));
}

/// The pickup lobe `|(1 - a) + a cos θ|` of a polar pattern, facing up, scaled to `rad`.
fn lobe_path(c: Point, rad: f32, pattern: usize, facing: f32) -> Path {
    let a = POLAR_ALPHA[pattern.min(POLAR_ALPHA.len() - 1)] as f32;
    let mut p = Path::new();
    for k in 0..=64 {
        let th = k as f32 / 64.0 * TAU;
        let g = ((1.0 - a) + a * th.cos()).abs() * rad;
        let ang = facing + th;
        let q = Point::new(c.x + ang.cos() * g, c.y + ang.sin() * g);
        if k == 0 {
            p.move_to(q);
        } else {
            p.line_to(q);
        }
    }
    p.close();
    p
}

/// A polar pattern (`PolarPatternParam` index) as its pickup shape, facing up.
#[must_use]
pub fn draw_polar(r: Rect, pattern: usize, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    // Omni draws as a circle centred on the capsule; directional patterns sit forward of it.
    let a = POLAR_ALPHA[pattern.min(POLAR_ALPHA.len() - 1)] as f32;
    let shift = rad * 0.35 * a.min(0.5) * 2.0;
    let cc = Point::new(c.x, c.y + shift * 0.5);
    let path = lobe_path(cc, rad * 0.82, pattern, -PI * 0.5);
    let mut ops = vec![
        Draw::fill(path.clone(), paint(color.with_alpha(0.16))),
        Draw::stroke(path, paint(color), stroke(weight::LINE)),
    ];
    ops.push(Draw::fill(circle(cc, rad * 0.11), paint(color)));
    ops
}

/// A mic rig (`MicRigKind` index): Mono, ORTF, Blumlein, Binaural, 5-Mic.
#[must_use]
pub fn draw_rig(r: Rect, kind: usize, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let mut ops = Vec::new();
    let capsule = |ops: &mut Vec<Draw>, at: Point, dir: f32, len: f32| {
        ops.push(Draw::fill(circle(at, rad * 0.14), paint(color)));
        let tip = Point::new(at.x + dir.cos() * len, at.y + dir.sin() * len);
        ops.push(Draw::stroke(
            segment(at, tip),
            paint(color),
            stroke(weight::LINE),
        ));
    };
    match kind {
        0 => capsule(
            &mut ops,
            Point::new(c.x, c.y + rad * 0.3),
            -PI * 0.5,
            rad * 0.8,
        ),
        1 => {
            let up = -PI * 0.5;
            capsule(
                &mut ops,
                Point::new(c.x - rad * 0.22, c.y + rad * 0.3),
                up - 0.96,
                rad * 0.75,
            );
            capsule(
                &mut ops,
                Point::new(c.x + rad * 0.22, c.y + rad * 0.3),
                up + 0.96,
                rad * 0.75,
            );
        }
        2 => {
            for f in [-PI * 0.25, PI * 0.25] {
                let p = lobe_path(c, rad * 0.62, 5, f - PI * 0.5);
                ops.push(Draw::stroke(p, paint(color), stroke(weight::LINE)));
            }
        }
        3 => {
            ops.push(Draw::stroke(
                circle(c, rad * 0.5),
                paint(color),
                stroke(weight::LINE),
            ));
            for s in [-1.0, 1.0] {
                ops.push(Draw::fill(
                    circle(Point::new(c.x + s * rad * 0.62, c.y), rad * 0.14),
                    paint(color),
                ));
            }
            let mut nose = Path::new();
            nose.move_to(Point::new(c.x - rad * 0.14, c.y - rad * 0.46))
                .line_to(Point::new(c.x, c.y - rad * 0.72))
                .line_to(Point::new(c.x + rad * 0.14, c.y - rad * 0.46));
            ops.push(Draw::stroke(nose, paint(color), stroke(weight::LINE)));
        }
        _ => {
            for k in 0..5 {
                let t = (k as f32 - 2.0) / 2.0;
                let at = Point::new(
                    c.x + t * rad * 0.8,
                    c.y + rad * (0.25 - 0.45 * (1.0 - t * t)),
                );
                ops.push(Draw::fill(circle(at, rad * 0.13), paint(color)));
            }
        }
    }
    ops
}

/// How the bell is played (`ExciterMode` index): a mallet, a bow, or a plectrum.
#[must_use]
pub fn draw_tool_glyph(r: Rect, kind: usize, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let mut ops = Vec::new();
    match kind {
        0 => {
            let head = Point::new(c.x + rad * 0.35, c.y - rad * 0.35);
            line(
                &mut ops,
                Point::new(c.x - rad * 0.7, c.y + rad * 0.7),
                head,
                color,
            );
            ops.push(Draw::fill(circle(head, rad * 0.32), paint(color)));
        }
        1 => {
            // A violin bow on the same diagonal as the mallet: straight hair from frog to tip, the
            // stick above it cambered down toward the hair, and a solid frog at the hand end.
            let k = std::f32::consts::FRAC_1_SQRT_2;
            let at =
                |s: f32, up: f32| Point::new(c.x + rad * k * (s - up), c.y - rad * k * (s + up));
            line(&mut ops, at(-0.95, 0.0), at(1.0, 0.0), color);
            let mut stick = Path::new();
            stick
                .move_to(at(-0.95, 0.30))
                .quad_to(at(0.0, 0.20), at(1.0, 0.36))
                .line_to(at(1.0, 0.0));
            ops.push(Draw::stroke(stick, paint(color), stroke(weight::LINE)));
            let mut frog = Path::new();
            frog.move_to(at(-0.95, 0.0))
                .line_to(at(-0.95, 0.30))
                .line_to(at(-0.72, 0.28))
                .line_to(at(-0.68, 0.0))
                .close();
            ops.push(Draw::fill(frog, paint(color)));
        }
        _ => {
            let mut pick = Path::new();
            pick.move_to(Point::new(c.x, c.y + rad * 0.75))
                .line_to(Point::new(c.x - rad * 0.62, c.y - rad * 0.35))
                .line_to(Point::new(c.x - rad * 0.3, c.y - rad * 0.68))
                .line_to(Point::new(c.x + rad * 0.3, c.y - rad * 0.68))
                .line_to(Point::new(c.x + rad * 0.62, c.y - rad * 0.35))
                .close();
            ops.push(Draw::stroke(pick, paint(color), stroke(weight::LINE)));
        }
    }
    ops
}

/// Two chain links: joined when `on`, apart when not.
#[must_use]
pub fn draw_link(r: Rect, on: bool, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let gap = if on { 0.0 } else { rad * 0.28 };
    let mut ops = Vec::new();
    for s in [-1.0_f32, 1.0] {
        let mut p = Path::new();
        let cx = c.x + s * (rad * 0.34 + gap);
        p.rounded_rect(
            PathRect::new(cx - rad * 0.45, c.y - rad * 0.24, rad * 0.9, rad * 0.48),
            rad * 0.24,
        );
        ops.push(Draw::stroke(p, paint(color), stroke(weight::LINE)));
    }
    ops
}

/// A circle with a stroke through it: polarity invert.
#[must_use]
pub fn draw_invert(r: Rect, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let mut ops = vec![Draw::stroke(
        circle(c, rad * 0.5),
        paint(color),
        stroke(weight::LINE),
    )];
    line(
        &mut ops,
        Point::new(c.x - rad * 0.55, c.y + rad * 0.7),
        Point::new(c.x + rad * 0.55, c.y - rad * 0.7),
        color,
    );
    ops
}

/// Three rising bars: level compensated for distance.
#[must_use]
pub fn draw_level_comp(r: Rect, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let mut ops = Vec::new();
    for (k, h) in [0.35_f32, 0.6, 0.85].iter().enumerate() {
        let x = c.x + (k as f32 - 1.0) * rad * 0.5;
        line(
            &mut ops,
            Point::new(x, c.y + rad * 0.6),
            Point::new(x, c.y + rad * 0.6 - rad * 1.2 * h),
            color,
        );
    }
    ops
}

/// A clock hand: time of flight compensated.
#[must_use]
pub fn draw_delay_comp(r: Rect, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let mut ops = vec![Draw::stroke(
        circle(c, rad * 0.62),
        paint(color),
        stroke(weight::LINE),
    )];
    line(&mut ops, c, Point::new(c.x, c.y - rad * 0.42), color);
    line(&mut ops, c, Point::new(c.x + rad * 0.32, c.y), color);
    ops
}

/// Wave fronts closing in on a capsule: proximity (bass boost) compensated.
#[must_use]
pub fn draw_proximity_comp(r: Rect, color: Color) -> Vec<Draw> {
    let (c, rad) = centre(r);
    let at = Point::new(c.x + rad * 0.45, c.y);
    let mut ops = vec![Draw::fill(circle(at, rad * 0.16), paint(color))];
    for k in 1..=2 {
        let mut a = Path::new();
        a.arc(at, rad * 0.45 * k as f32, PI * 0.72, PI * 0.56);
        ops.push(Draw::stroke(a, paint(color), stroke(weight::LINE)));
    }
    ops
}

/// A head from above: the listener.
#[must_use]
pub fn draw_head(r: Rect, color: Color) -> Vec<Draw> {
    draw_rig(r, 3, color)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finite(ops: &[Draw]) -> bool {
        !ops.is_empty()
    }

    #[test]
    fn every_variant_draws_something() {
        let r = Rect::new(0.0, 0.0, 24.0, 24.0);
        let c = Color::oklch(0.5, 0.1, 200.0);
        for k in 0..6 {
            assert!(finite(&draw_polar(r, k, c)));
        }
        for k in 0..5 {
            assert!(finite(&draw_rig(r, k, c)));
        }
        for k in 0..3 {
            assert!(finite(&draw_tool_glyph(r, k, c)));
        }
        assert!(finite(&draw_link(r, true, c)) && finite(&draw_link(r, false, c)));
    }

    #[test]
    fn omni_is_round_and_figure_eight_is_pinched() {
        // The lobe's width across the capsule shrinks from omni to figure-8.
        let width = |pattern: usize| {
            let p = lobe_path(Point::new(0.0, 0.0), 10.0, pattern, -PI * 0.5);
            p.cmds
                .iter()
                .filter_map(|c| match c {
                    morf::geometry::vector::PathCmd::LineTo(q)
                    | morf::geometry::vector::PathCmd::MoveTo(q) => Some(q.x.abs()),
                    _ => None,
                })
                .fold(0.0_f32, f32::max)
        };
        assert!(
            width(0) > width(2) && width(2) > width(5),
            "{} {} {}",
            width(0),
            width(2),
            width(5)
        );
    }
}
