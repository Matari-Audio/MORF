//! Flat control faces: knob, level bars, section dot, and small line icons.
//!
//! Every face is a pure function of its rectangle and state, so the editor only composes them.

use std::f32::consts::PI;

use morf::Rect;
use morf::geometry::vector::{Draw, Path};
use morf::geometry::{Point, Rect as PathRect};
use morf::theme::Color;

use super::theme::{DraftPalette, paint, stroke};

/// Knob sweep: 300 degrees, opening at the bottom.
const START: f32 = PI * (0.5 + 1.0 / 6.0);
const SWEEP: f32 = PI * (5.0 / 3.0);

fn arc(c: Point, rad: f32, a0: f32, a1: f32) -> Path {
    let mut p = Path::new();
    let sweep = a1 - a0;
    if sweep.abs() > 1e-4 {
        p.arc(c, rad, a0, sweep);
    }
    p
}

/// How a knob is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KnobLook {
    /// Section colour of the value arc.
    pub accent: Color,
    /// Arc grows from the top centre instead of the start.
    pub bipolar: bool,
    pub hovered: bool,
    pub active: bool,
}

/// A flat knob: a thin track ring, the value arc in the section colour, a plain cap with a
/// hairline edge, and a short graphite pointer. No shadows or gloss.
#[must_use]
pub fn draw_knob(r: Rect, norm: f64, look: KnobLook, pal: &DraftPalette) -> Vec<Draw> {
    let v = if norm.is_finite() {
        norm.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let side = r.w.min(r.h).max(16.0);
    let line = (side * 0.045).clamp(1.6, 3.2);
    let ring_r = side * 0.5 - line;
    let cap_r = ring_r - line * 1.9;
    let val_a = START + SWEEP * v;
    let from = if look.bipolar {
        START + SWEEP * 0.5
    } else {
        START
    };

    let mut ops = Vec::with_capacity(6);
    let track = if look.hovered || look.active {
        pal.ink_dim().with_alpha(0.55)
    } else {
        pal.rule()
    };
    ops.push(Draw::stroke(
        arc(c, ring_r, START, START + SWEEP),
        paint(track),
        stroke(line),
    ));
    let (a0, a1) = if val_a >= from {
        (from, val_a)
    } else {
        (val_a, from)
    };
    if a1 - a0 > 0.01 {
        ops.push(Draw::stroke(
            arc(c, ring_r, a0, a1),
            paint(look.accent),
            stroke(line * 1.15),
        ));
    }

    let mut cap = Path::new();
    cap.circle(c, cap_r);
    ops.push(Draw::fill(cap.clone(), paint(pal.card())));
    let edge = if look.active { look.accent } else { pal.rule() };
    ops.push(Draw::stroke(
        cap,
        paint(edge),
        stroke(if look.active { 1.5 } else { 1.0 }),
    ));

    let (s, co) = val_a.sin_cos();
    let p0 = Point::new(c.x + co * cap_r * 0.42, c.y + s * cap_r * 0.42);
    let p1 = Point::new(c.x + co * cap_r * 0.86, c.y + s * cap_r * 0.86);
    ops.push(Draw::stroke(
        Path::polyline(&[p0, p1]),
        paint(pal.ink()),
        stroke((side * 0.05).clamp(1.8, 3.0)),
    ));
    ops
}

/// Two thin horizontal level bars (left over right), filled by peak in dB from -60 to 0.
#[must_use]
pub fn draw_levels(r: Rect, peaks: [f32; 2], pal: &DraftPalette, hot: Color) -> Vec<Draw> {
    let gap = (r.h * 0.2).max(2.0);
    let bar_h = ((r.h - gap) * 0.5).max(2.0);
    let mut ops = Vec::with_capacity(4);
    for (i, peak) in peaks.iter().enumerate() {
        let y = r.y + i as f32 * (bar_h + gap);
        let mut bed = Path::new();
        bed.rounded_rect(PathRect::new(r.x, y, r.w, bar_h), bar_h * 0.5);
        ops.push(Draw::fill(bed, paint(pal.recess())));
        let db = if *peak > 1e-6 {
            20.0 * peak.log10()
        } else {
            -120.0
        };
        let level = ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        if level > 0.002 {
            let mut fill = Path::new();
            fill.rounded_rect(
                PathRect::new(r.x, y, (r.w * level).max(bar_h), bar_h),
                bar_h * 0.5,
            );
            ops.push(Draw::fill(
                fill,
                paint(if db > -0.5 { hot } else { pal.ink_dim() }),
            ));
        }
    }
    ops
}

/// A filled section dot.
#[must_use]
pub fn draw_dot(r: Rect, color: Color) -> Vec<Draw> {
    let mut p = Path::new();
    p.circle(
        Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5),
        r.w.min(r.h) * 0.5,
    );
    vec![Draw::fill(p, paint(color))]
}

/// A chevron pointing left (`dir < 0`) or right.
#[must_use]
pub fn draw_chevron(r: Rect, dir: f32, color: Color) -> Vec<Draw> {
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let s = r.w.min(r.h) * 0.28;
    let d = if dir < 0.0 { -1.0 } else { 1.0 };
    let path = Path::polyline(&[
        Point::new(c.x - d * s * 0.5, c.y - s),
        Point::new(c.x + d * s * 0.5, c.y),
        Point::new(c.x - d * s * 0.5, c.y + s),
    ]);
    vec![Draw::stroke(path, paint(color), stroke(1.6))]
}

/// Half-filled circle: the theme switch.
#[must_use]
pub fn draw_theme_icon(r: Rect, color: Color) -> Vec<Draw> {
    let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
    let rad = r.w.min(r.h) * 0.34;
    let mut ring = Path::new();
    ring.circle(c, rad);
    let mut half = Path::new();
    half.move_to(Point::new(c.x, c.y - rad));
    half.arc(c, rad, -PI * 0.5, PI);
    half.close();
    vec![
        Draw::stroke(ring, paint(color), stroke(1.6)),
        Draw::fill(half, paint(color)),
    ]
}

/// A die face showing five pips: randomise.
#[must_use]
pub fn draw_dice_icon(r: Rect, color: Color) -> Vec<Draw> {
    let s = r.w.min(r.h) * 0.62;
    let x = r.x + (r.w - s) * 0.5;
    let y = r.y + (r.h - s) * 0.5;
    let mut body = Path::new();
    body.rounded_rect(PathRect::new(x, y, s, s), s * 0.22);
    let mut ops = vec![Draw::stroke(body, paint(color), stroke(1.6))];
    for (u, v) in [
        (0.28, 0.28),
        (0.72, 0.28),
        (0.5, 0.5),
        (0.28, 0.72),
        (0.72, 0.72),
    ] {
        let mut pip = Path::new();
        pip.circle(Point::new(x + s * u, y + s * v), s * 0.075);
        ops.push(Draw::fill(pip, paint(color)));
    }
    ops
}

/// A filled square: stop all voices.
#[must_use]
pub fn draw_stop_icon(r: Rect, color: Color) -> Vec<Draw> {
    let s = r.w.min(r.h) * 0.36;
    let mut p = Path::new();
    p.rounded_rect(
        PathRect::new(r.x + (r.w - s) * 0.5, r.y + (r.h - s) * 0.5, s, s),
        s * 0.18,
    );
    vec![Draw::fill(p, paint(color))]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pointer_angle(ops: &[Draw], c: Point) -> Option<f32> {
        // The pointer is the last stroke; its far end gives the drawn angle.
        let Draw::Stroke { path, .. } = ops.last()? else {
            return None;
        };
        let end = match path.cmds.last()? {
            morf::geometry::vector::PathCmd::LineTo(p) => *p,
            _ => return None,
        };
        Some((end.y - c.y).atan2(end.x - c.x))
    }

    #[test]
    fn knob_pointer_sweeps_monotonically_through_the_opening_gap() {
        let r = Rect::new(0.0, 0.0, 60.0, 60.0);
        let pal = DraftPalette::default();
        let look = KnobLook {
            accent: pal.brass(),
            bipolar: false,
            hovered: false,
            active: false,
        };
        let c = Point::new(30.0, 30.0);
        let unwrap = |a: f32| (a - START).rem_euclid(2.0 * PI);
        let mut last = -1.0;
        for i in 0..=20 {
            let n = f64::from(i) / 20.0;
            let a = unwrap(pointer_angle(&draw_knob(r, n, look, &pal), c).expect("pointer"));
            assert!(a + 1e-3 >= last, "pointer went backwards at {n}");
            assert!(a <= SWEEP + 1e-3, "pointer left the sweep at {n}");
            last = a;
        }
        assert!(
            (last - SWEEP).abs() < 1e-2,
            "full value reaches the end of the sweep"
        );
    }

    #[test]
    fn levels_fill_grows_with_peak_and_clips_hot() {
        let r = Rect::new(0.0, 0.0, 80.0, 10.0);
        let pal = DraftPalette::default();
        let hot = Color::oklch(0.6, 0.2, 25.0);
        let quiet = draw_levels(r, [0.01, 0.0], &pal, hot);
        let loud = draw_levels(r, [1.0, 0.0], &pal, hot);
        assert_eq!(quiet.len(), 3, "left bar filled, right bar empty");
        let fill = |ops: &[Draw]| match &ops[1] {
            Draw::Fill { paint: p, .. } => p.clone(),
            _ => panic!("fill"),
        };
        assert_ne!(
            fill(&quiet),
            fill(&loud),
            "a full-scale peak paints in the hot colour"
        );
    }
}
