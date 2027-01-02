//! Raw drawing for the kit crates only. The design lint fails a plugin crate that names this
//! module: plugins compose components; they never draw.

use morf::font::Segment;
use morf::geometry::vector::{ColorStop, Gradient, SpreadMode};
use morf::geometry::{Point, Rect};
use morf::prelude::{Color, Fill, Font};
use morf::raw::{Cap, Draw, Paint, Path, StrokeStyle};

#[must_use]
pub fn solid(c: Color) -> Paint {
    Paint::Solid(c.to_linear_rgba().to_array())
}

fn stop(offset: f32, c: Color) -> ColorStop {
    ColorStop {
        offset,
        rgba: c.to_linear_rgba().to_array(),
    }
}

/// A conical gradient along the 270° knob sweep from `lo` to `hi` (`0..=1`, always positive sweep),
/// fading from `tail` to `head` (or reversed when `reverse` is true for counter-clockwise bipolar).
#[must_use]
pub fn conic_sweep(c: Point, lo: f32, hi: f32, tail: Color, head: Color, reverse: bool) -> Paint {
    conic_sweep_padded(c, lo, hi, 0.0, tail, head, reverse)
}

/// Like [`conic_sweep`], expanding the angular gradient span symmetrically outward by `pad_turn`
/// full-circle turns on each end (clamped so `sweep_angle <= 0.98 * TAU`) so `Cap::Round`
/// semicircular endcaps protruding past `lo` or `hi` stay strictly inside `[0.0, 1.0]` without
/// wrapping across the `ConicEx` `mod(..., TAU)` branch cut.
#[must_use]
pub fn conic_sweep_padded(
    c: Point,
    lo: f32,
    hi: f32,
    pad_turn: f32,
    tail: Color,
    head: Color,
    reverse: bool,
) -> Paint {
    let pi = std::f32::consts::PI;
    let tau = std::f32::consts::TAU;
    let (lo, hi) = (lo.min(hi).clamp(0.0, 1.0), lo.max(hi).clamp(0.0, 1.0));
    let base_sweep = 1.5 * pi * (hi - lo);
    let max_pad = 0.5 * (0.98 * tau - base_sweep).max(0.0);
    let pad_rad = (pad_turn.max(0.0) * tau).min(max_pad);
    // Perceptual midpoint in linear-light blending (~55% sRGB contrast halfway around the arc)
    // while keeping mirror-symmetry at offset 0.5 for counter-clockwise bipolar sweeps.
    let mid = tail.mix(head, 0.28);
    let (a, b) = if reverse { (head, tail) } else { (tail, head) };
    Paint::Gradient(Gradient::ConicEx {
        center: c,
        start_angle: 0.75 * pi + 1.5 * pi * lo - pad_rad,
        sweep_angle: (base_sweep + 2.0 * pad_rad).max(1e-3),
        spread: SpreadMode::Clamp,
        stops: vec![stop(0.0, a), stop(0.5, mid), stop(1.0, b)].into(),
    })
}

/// A linear gradient from `start` (`tail`) to `end` (`head`).
#[must_use]
pub fn linear_fade(start: Point, end: Point, tail: Color, head: Color) -> Paint {
    Paint::Gradient(Gradient::linear(
        start,
        end,
        vec![stop(0.0, tail), stop(1.0, head)],
    ))
}

/// A linear gradient from `start` to `end` with explicit `(offset, color)` stops.
#[must_use]
pub fn linear_stops(start: Point, end: Point, stops: &[(f32, Color)]) -> Paint {
    Paint::Gradient(Gradient::linear(
        start,
        end,
        stops.iter().map(|&(o, c)| stop(o, c)).collect::<Vec<_>>(),
    ))
}

/// An object-bounding-box linear gradient fill (`angle_deg`: 90 = left-to-right, 180 = top-to-bottom).
#[must_use]
pub fn box_fade(angle_deg: f32, tail: Color, head: Color) -> Fill {
    Fill::Paint(Box::new(Paint::Gradient(Gradient::box_linear(
        angle_deg,
        vec![stop(0.0, tail), stop(1.0, head)],
    ))))
}

/// A radial gradient centred at `center` of `radius` with explicit `(offset, color)` stops.
#[must_use]
pub fn radial_stops(center: Point, radius: f32, stops: &[(f32, Color)]) -> Paint {
    Paint::Gradient(Gradient::radial(
        center,
        radius.max(1e-3),
        stops.iter().map(|&(o, c)| stop(o, c)).collect::<Vec<_>>(),
    ))
}

#[must_use]
pub fn stroke(width: f32, round: bool) -> StrokeStyle {
    StrokeStyle {
        width,
        cap: if round { Cap::Round } else { Cap::Butt },
        ..StrokeStyle::default()
    }
}

/// A circle of radius `r` about `c`.
#[must_use]
pub fn disc(c: Point, r: f32) -> Path {
    let mut p = Path::new();
    p.circle(c, r);
    p
}

/// The part of a 270° knob sweep from `from` to `to` (fractions of the sweep), open at the bottom.
#[must_use]
pub fn sweep(c: Point, r: f32, from: f32, to: f32) -> Path {
    let (lo, hi) = (from.min(to).clamp(0.0, 1.0), from.max(to).clamp(0.0, 1.0));
    let pi = std::f32::consts::PI;
    let mut p = Path::new();
    p.arc(
        c,
        r,
        0.75 * pi + 1.5 * pi * lo,
        (1.5 * pi * (hi - lo)).max(1e-3),
    );
    p
}

/// A point on the 270° sweep at fraction `t`, `r` from `c`.
#[must_use]
pub fn on_sweep(c: Point, r: f32, t: f32) -> Point {
    let a = std::f32::consts::PI * (0.75 + 1.5 * t.clamp(0.0, 1.0));
    Point::new(c.x + r * a.cos(), c.y + r * a.sin())
}

/// `text`'s outline at `px`, baseline at y = 0, and its ink box; `None` without a face or ink.
#[must_use]
pub fn outline(font: &Font, text: &str, px: f32) -> Option<(Path, Rect)> {
    let face = font.face.as_deref()?;
    let fallbacks = face.fallbacks();
    let mut path = Path::new();
    for (font_idx, g) in face.shape_text_with_fallbacks(text, px, &[]) {
        let glyph_face = if font_idx == 0 {
            face
        } else if let Some(fb) = fallbacks.get(font_idx - 1) {
            fb.as_ref()
        } else {
            continue;
        };
        let s = px / f32::from(glyph_face.units_per_em.max(1));
        let Ok(o) = glyph_face.outline_glyph(g.glyph_id) else {
            continue;
        };
        let at = |p: morf::font::Point| Point::new(g.x_offset + p.x * s, -p.y * s);
        for c in &o.contours {
            path.move_to(at(c.start));
            for seg in &c.segments {
                match *seg {
                    Segment::Line { to } => path.line_to(at(to)),
                    Segment::Quad { ctrl, to } => path.quad_to(at(ctrl), at(to)),
                };
            }
            path.close();
        }
    }
    let b = path.bounds();
    (b.w > 0.0 && b.h > 0.0).then_some((path, b))
}

/// `path` filled with `c`, moved by `(dx, dy)`.
#[must_use]
pub fn fill_at(path: &Path, dx: f32, dy: f32, c: Color) -> Draw {
    Draw::fill(
        path.map_points(|p| Point::new(p.x + dx, p.y + dy)),
        solid(c),
    )
}

/// Polar harmonic scalloped polygon (`cookie-N` Material 3 Expressive cap).
#[must_use]
pub fn scalloped(c: Point, r: f32, lobes: u8, amp: f32, rot: f32) -> Path {
    const N: usize = 72;
    let (lf, scale) = (f32::from(lobes), r / (1.0 + amp));
    let mut path = Path::new();
    for i in 0..N {
        let th = std::f32::consts::TAU * (i as f32 / N as f32);
        let rad = scale * (1.0 + amp * (lf * (th - rot)).cos());
        let pt = Point::new(c.x + rad * th.cos(), c.y + rad * th.sin());
        if i == 0 {
            path.move_to(pt);
        } else {
            path.line_to(pt);
        }
    }
    path.close();
    path
}

/// Material 3 Expressive wavy 270° progress arc with smooth endpoint envelope taper.
#[must_use]
pub fn wavy_sweep(c: Point, r: f32, norm: f32, amp: f32, full_cycles: f32) -> Path {
    let steps = ((norm * full_cycles * 12.0).ceil() as usize).clamp(16, 280);
    let start = 135.0_f32.to_radians();
    let span = (norm * 270.0_f32).to_radians();
    let mut path = Path::new();
    for i in 0..=steps {
        let u = i as f32 / steps as f32;
        let th = start + u * span;
        let edge = (u / 0.08).min((1.0 - u) / 0.08).clamp(0.0, 1.0);
        let env = edge * edge * (3.0 - 2.0 * edge);
        let phase = (u * norm * full_cycles) * std::f32::consts::TAU;
        let rad = r + amp * env * phase.sin();
        let pt = Point::new(c.x + rad * th.cos(), c.y + rad * th.sin());
        if i == 0 {
            path.move_to(pt);
        } else {
            path.line_to(pt);
        }
    }
    path
}
