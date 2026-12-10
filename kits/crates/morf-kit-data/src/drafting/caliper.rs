//! Top-down diameter & wall-thickness caliper cross-section drafting instrument.
//!
//! Pure plain-data rendering (`Vec<Draw>`) and hit-zone testing so the editor can wire
//! host-bracketed drags on the outer lip (diameter) and inner bore (wall thickness).

use std::f32::consts::TAU;

use morf::Rect;
use morf::geometry::Point;
use morf::geometry::vector::{Draw, Path};

use super::theme::{DraftPalette, arrowhead, dashed, paint, segment, srgb_color, stroke};

/// Plain-data snapshot rendered by the top-down caliper instrument.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaliperState {
    pub lip_radius_m: f64,
    pub wall_mm: f64,
    pub mass_kg: f64,
    /// Polygon ovality harmonics (`cos 2θ`, `cos 3θ`, `cos 4θ`).
    pub eps: [f64; 3],
    /// Live radial rim flex from audio telemetry (`-1.0..=1.0`).
    pub rim_flex: f64,
    /// Normalized lip radius (`0.0..=1.0`).
    pub lip_norm: f64,
    /// Normalized wall thickness (`0.0..=1.0`).
    pub wall_norm: f64,
    pub hover_lip: bool,
    pub hover_wall: bool,
    /// Base material sRGB color (`0.0..=1.0`).
    pub material_rgb: [f32; 3],
}

impl Default for CaliperState {
    fn default() -> Self {
        Self {
            lip_radius_m: 0.32,
            wall_mm: 24.0,
            mass_kg: 48.0,
            eps: [0.0; 3],
            rim_flex: 0.0,
            lip_norm: 0.5,
            wall_norm: 0.4,
            hover_lip: false,
            hover_wall: false,
            material_rgb: [0.76, 0.56, 0.30],
        }
    }
}

/// Interactive drag target on the caliper cross-section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaliperZone {
    OuterLip,
    InnerWall,
    None,
}

/// Computed screen geometry of the caliper instrument inside a canvas rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CaliperLayout {
    pub bed: Rect,
    pub center: Point,
    pub outer_r: f32,
    pub inner_r: f32,
    pub max_r: f32,
}

const RING_SAMPLES: usize = 96;
const GRAB_BAND_PX: f32 = 9.0;

#[inline]
fn sanitize01(v: f64) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0) as f32
    } else {
        0.5
    }
}

/// Deformed radius at angle `theta` combining polygon ovality `eps` and live `rim_flex`.
fn deformed_radius(base_r: f32, theta: f32, eps: [f64; 3], rim_flex: f64) -> f32 {
    let e2 = if eps[0].is_finite() {
        eps[0] as f32
    } else {
        0.0
    };
    let e3 = if eps[1].is_finite() {
        eps[1] as f32
    } else {
        0.0
    };
    let e4 = if eps[2].is_finite() {
        eps[2] as f32
    } else {
        0.0
    };
    let flex = if rim_flex.is_finite() {
        (rim_flex as f32).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let delta = (0.14 * e2 * (2.0 * theta).cos()
        + 0.10 * e3 * (3.0 * theta).cos()
        + 0.08 * e4 * (4.0 * theta).cos()
        + 0.06 * flex * (2.0 * theta).cos())
    .clamp(-0.20, 0.20);
    (base_r * (1.0 + delta)).max(2.0)
}

/// Compute screen-space caliper layout inside `r`.
#[must_use]
pub fn layout(r: Rect, state: &CaliperState) -> CaliperLayout {
    let bed = Rect {
        x: r.x + 1.0,
        y: r.y + 1.0,
        w: (r.w - 2.0).max(8.0),
        h: (r.h - 2.0).max(8.0),
    };
    let max_r = (bed.w.min(bed.h) * 0.35).max(8.0);
    let center = Point::new(bed.x + bed.w * 0.5, bed.y + bed.h * 0.45);
    let lip_t = sanitize01(state.lip_norm);
    let wall_t = sanitize01(state.wall_norm);
    let outer_r = (max_r * (0.48 + 0.50 * lip_t)).max(6.0);
    let wall_px = (outer_r * (0.10 + 0.25 * wall_t)).clamp(3.0, outer_r * 0.44);
    let inner_r = (outer_r - wall_px).max(3.0);
    CaliperLayout {
        bed,
        center,
        outer_r,
        inner_r,
        max_r,
    }
}

/// Hit-test a pointer coordinate against the outer lip ring and inner wall ring.
#[must_use]
pub fn hit_zone(r: Rect, pt: Point, state: &CaliperState) -> CaliperZone {
    let lay = layout(r, state);
    let dx = pt.x - lay.center.x;
    let dy = pt.y - lay.center.y;
    if !dx.is_finite() || !dy.is_finite() {
        return CaliperZone::None;
    }
    let d = dx.hypot(dy);
    let theta = dy.atan2(dx);
    let r_out = deformed_radius(lay.outer_r, theta, state.eps, state.rim_flex);
    let r_in = deformed_radius(lay.inner_r, theta, state.eps, state.rim_flex);

    let d_out = (d - r_out).abs();
    let d_in = (d - r_in).abs();
    if d_out <= GRAB_BAND_PX && (d_out <= d_in || d_in > GRAB_BAND_PX) {
        CaliperZone::OuterLip
    } else if d_in <= GRAB_BAND_PX {
        CaliperZone::InnerWall
    } else {
        CaliperZone::None
    }
}

/// Render the top-down caliper instrument using the canonical foundry drafting palette.
#[must_use]
pub fn draw_caliper(r: Rect, state: &CaliperState) -> Vec<Draw> {
    draw_caliper_with_palette(r, state, &DraftPalette::default())
}

/// Render the top-down caliper instrument with an explicit [`DraftPalette`].
#[must_use]
pub fn draw_caliper_with_palette(r: Rect, state: &CaliperState, pal: &DraftPalette) -> Vec<Draw> {
    let lay = layout(r, state);
    let mut ops = Vec::with_capacity(64);

    // Nestless & borderless: pure sculptural cross-section floating directly on the white canvas.
    let bed_geo = morf::geometry::Rect::new(lay.bed.x, lay.bed.y, lay.bed.w, lay.bed.h);

    let mut inner_ops = Vec::with_capacity(48);

    // 2. Reference max-diameter ring + orthogonal drafting centerlines.
    let mut ref_circle = Path::new();
    ref_circle.circle(lay.center, lay.max_r);
    inner_ops.push(Draw::stroke(
        ref_circle,
        paint(pal.grid()),
        dashed(1.0, &[3.0, 4.0]),
    ));

    let cross_ext = lay.max_r + 10.0;
    inner_ops.push(Draw::stroke(
        segment(
            Point::new(lay.center.x - cross_ext, lay.center.y),
            Point::new(lay.center.x + cross_ext, lay.center.y),
        ),
        paint(pal.blueprint_alpha(0.32)),
        dashed(1.0, &[4.0, 3.0]),
    ));
    inner_ops.push(Draw::stroke(
        segment(
            Point::new(lay.center.x, lay.center.y - cross_ext),
            Point::new(lay.center.x, lay.center.y + cross_ext),
        ),
        paint(pal.blueprint_alpha(0.32)),
        dashed(1.0, &[4.0, 3.0]),
    ));

    // 3. Build deformed outer and inner ring polygons.
    let outer_path = ring_path(lay.center, lay.outer_r, state.eps, state.rim_flex);
    let inner_path = ring_path(lay.center, lay.inner_r, state.eps, state.rim_flex);

    // Wall annulus: a faint wash of the material colour under the section hatching.
    let mat_tint = srgb_color(state.material_rgb, 1.0)
        .mix(pal.ink(), 0.55)
        .with_alpha(0.22);
    inner_ops.push(Draw::fill(outer_path.clone(), paint(mat_tint)));

    // 4. Crisp 45° section cross-hatching strictly inside the wall annulus.
    add_annular_hatching(&mut inner_ops, &lay, state, pal);

    // Pure neutral dark bore cutout + vivid mint center pip.
    inner_ops.push(Draw::fill(inner_path.clone(), paint(pal.paper())));
    let mut center_pip = Path::new();
    center_pip.circle(lay.center, 2.6);
    inner_ops.push(Draw::fill(center_pip, paint(pal.blueprint())));

    // 5. Bold stylized inner wall and outer lip contours.
    let inner_color = if state.hover_wall {
        pal.brass()
    } else {
        pal.ink_alpha(0.85)
    };
    let inner_w = if state.hover_wall { 2.8 } else { 2.0 };
    inner_ops.push(Draw::stroke(
        inner_path,
        paint(inner_color),
        stroke(inner_w),
    ));

    let outer_color = if state.hover_lip {
        pal.brass()
    } else {
        pal.ink()
    };
    let outer_w = if state.hover_lip { 3.4 } else { 2.6 };
    inner_ops.push(Draw::stroke(
        outer_path,
        paint(outer_color),
        stroke(outer_w),
    ));

    // Chunky stylized tactile grip handles on outer lip (E/W) and inner wall (N).
    let r_east = deformed_radius(lay.outer_r, 0.0, state.eps, state.rim_flex);
    let r_west = deformed_radius(lay.outer_r, std::f32::consts::PI, state.eps, state.rim_flex);
    for px in [lay.center.x - r_west, lay.center.x + r_east] {
        let mut grip = Path::new();
        grip.circle(
            Point::new(px, lay.center.y),
            if state.hover_lip { 5.2 } else { 4.2 },
        );
        inner_ops.push(Draw::fill(grip.clone(), paint(pal.brass())));
        inner_ops.push(Draw::stroke(grip, paint(pal.paper()), stroke(2.0)));
    }
    let r_north_in = deformed_radius(
        lay.inner_r,
        -std::f32::consts::FRAC_PI_2,
        state.eps,
        state.rim_flex,
    );
    let mut wall_grip = Path::new();
    wall_grip.circle(
        Point::new(lay.center.x, lay.center.y - r_north_in),
        if state.hover_wall { 4.8 } else { 3.8 },
    );
    inner_ops.push(Draw::fill(wall_grip.clone(), paint(pal.blueprint())));
    inner_ops.push(Draw::stroke(wall_grip, paint(pal.paper()), stroke(1.8)));

    // 6. Blueprint external diameter witness lines & arrowheads below the ring.
    let left_x = lay.center.x - r_west;
    let right_x = lay.center.x + r_east;
    let dim_y = (lay.center.y + lay.max_r + 12.0).min(lay.bed.y + lay.bed.h - 9.0);
    let dim_paint = paint(pal.blueprint());
    let witness_paint = paint(pal.blueprint_alpha(0.55));

    inner_ops.push(Draw::stroke(
        segment(
            Point::new(left_x, lay.center.y + 4.0),
            Point::new(left_x, dim_y + 3.0),
        ),
        witness_paint.clone(),
        stroke(1.0),
    ));
    inner_ops.push(Draw::stroke(
        segment(
            Point::new(right_x, lay.center.y + 4.0),
            Point::new(right_x, dim_y + 3.0),
        ),
        witness_paint,
        stroke(1.0),
    ));
    if right_x - left_x > 16.0 {
        inner_ops.push(Draw::stroke(
            segment(
                Point::new(left_x + 4.0, dim_y),
                Point::new(right_x - 4.0, dim_y),
            ),
            dim_paint.clone(),
            stroke(1.1),
        ));
        inner_ops.push(Draw::fill(
            arrowhead(Point::new(left_x, dim_y), (-1.0, 0.0), 5.5, 2.4),
            dim_paint.clone(),
        ));
        inner_ops.push(Draw::fill(
            arrowhead(Point::new(right_x, dim_y), (1.0, 0.0), 5.5, 2.4),
            dim_paint.clone(),
        ));
    }

    // 7. Wall thickness radial caliper callout at -45° (upper right).
    let call_a = -std::f32::consts::FRAC_PI_4;
    let (ca, sa) = (call_a.cos(), call_a.sin());
    let r_in_45 = deformed_radius(lay.inner_r, call_a, state.eps, state.rim_flex);
    let r_out_45 = deformed_radius(lay.outer_r, call_a, state.eps, state.rim_flex);
    let p_in = Point::new(lay.center.x + ca * r_in_45, lay.center.y + sa * r_in_45);
    let p_out = Point::new(lay.center.x + ca * r_out_45, lay.center.y + sa * r_out_45);
    let p_ext = Point::new(
        lay.center.x + ca * (r_out_45 + 10.0),
        lay.center.y + sa * (r_out_45 + 10.0),
    );
    let wall_accent = paint(if state.hover_wall {
        pal.brass()
    } else {
        pal.blueprint()
    });
    inner_ops.push(Draw::stroke(
        segment(p_in, p_ext),
        wall_accent.clone(),
        stroke(1.2),
    ));
    inner_ops.push(Draw::fill(
        arrowhead(p_out, (-ca, -sa), 4.5, 2.0),
        wall_accent.clone(),
    ));
    inner_ops.push(Draw::fill(arrowhead(p_in, (ca, sa), 4.5, 2.0), wall_accent));

    ops.push(Draw::Clip {
        rect: bed_geo,
        ops: inner_ops,
    });
    ops
}

fn ring_path(center: Point, base_r: f32, eps: [f64; 3], rim_flex: f64) -> Path {
    let mut p = Path::new();
    for i in 0..RING_SAMPLES {
        let th = (i as f32 / RING_SAMPLES as f32) * TAU;
        let rr = deformed_radius(base_r, th, eps, rim_flex);
        let q = Point::new(center.x + th.cos() * rr, center.y + th.sin() * rr);
        if i == 0 {
            p.move_to(q);
        } else {
            p.line_to(q);
        }
    }
    p.close();
    p
}

/// Emit crisp 45° section cross-hatch segments strictly inside `r_in(θ) <= r <= r_out(θ)`.
fn add_annular_hatching(
    ops: &mut Vec<Draw>,
    lay: &CaliperLayout,
    state: &CaliperState,
    pal: &DraftPalette,
) {
    let extent = lay.outer_r * 1.24;
    let spacing = (lay.outer_r * 0.14).clamp(5.0, 9.0);
    let step = 2.0_f32;
    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let hatch_paint = paint(pal.hatch());
    let hatch_style = stroke(0.9);

    let count = (extent * 2.0 / spacing).ceil() as i32;
    for k in -count..=count {
        let offset = k as f32 * spacing;
        // Line parameterized along (+1, -1)/sqrt(2) perpendicular to offset*(+1, +1)/sqrt(2).
        let ox = lay.center.x + offset * inv_sqrt2;
        let oy = lay.center.y + offset * inv_sqrt2;
        let half_len = (extent * extent - offset * offset).max(0.0).sqrt();
        if half_len < 1.0 {
            continue;
        }
        let samples = ((2.0 * half_len) / step).ceil().max(2.0) as usize;
        let mut run_start: Option<Point> = None;
        let mut last_in: Option<Point> = None;

        for s_idx in 0..=samples {
            let t = -half_len + (2.0 * half_len) * (s_idx as f32 / samples as f32);
            let px = ox + t * inv_sqrt2;
            let py = oy - t * inv_sqrt2;
            let dx = px - lay.center.x;
            let dy = py - lay.center.y;
            let r = dx.hypot(dy);
            let th = dy.atan2(dx);
            let r_in = deformed_radius(lay.inner_r, th, state.eps, state.rim_flex);
            let r_out = deformed_radius(lay.outer_r, th, state.eps, state.rim_flex);
            let inside = r >= r_in && r <= r_out;

            if inside {
                let pt = Point::new(px, py);
                if run_start.is_none() {
                    run_start = Some(pt);
                }
                last_in = Some(pt);
            } else if let (Some(a), Some(b)) = (run_start.take(), last_in.take())
                && (b.x - a.x).hypot(b.y - a.y) > 1.2
            {
                ops.push(Draw::stroke(
                    segment(a, b),
                    hatch_paint.clone(),
                    hatch_style.clone(),
                ));
            }
        }
        if let (Some(a), Some(b)) = (run_start, last_in)
            && (b.x - a.x).hypot(b.y - a.y) > 1.2
        {
            ops.push(Draw::stroke(
                segment(a, b),
                hatch_paint.clone(),
                hatch_style.clone(),
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::geometry::vector::PathCmd;

    fn assert_draws_finite(ops: &[Draw]) {
        for op in ops {
            match op {
                Draw::Fill { path, .. } | Draw::Stroke { path, .. } => {
                    for cmd in &path.cmds {
                        match *cmd {
                            PathCmd::MoveTo(p) | PathCmd::LineTo(p) => {
                                assert!(p.x.is_finite() && p.y.is_finite(), "non-finite {p:?}");
                            }
                            PathCmd::QuadTo(a, b) => {
                                assert!(
                                    a.x.is_finite()
                                        && a.y.is_finite()
                                        && b.x.is_finite()
                                        && b.y.is_finite()
                                );
                            }
                            PathCmd::CubicTo(a, b, c) => {
                                assert!(
                                    a.x.is_finite()
                                        && a.y.is_finite()
                                        && b.x.is_finite()
                                        && b.y.is_finite()
                                        && c.x.is_finite()
                                        && c.y.is_finite()
                                );
                            }
                            PathCmd::Close => {}
                        }
                    }
                }
                Draw::Clip { ops, .. } => assert_draws_finite(ops),
                _ => {}
            }
        }
    }

    #[test]
    fn caliper_hit_zones_distinguish_outer_inner_and_empty() {
        let r = Rect {
            x: 10.0,
            y: 20.0,
            w: 220.0,
            h: 200.0,
        };
        let state = CaliperState {
            lip_norm: 0.75,
            wall_norm: 0.8,
            eps: [0.2, -0.1, 0.05],
            ..CaliperState::default()
        };
        let lay = layout(r, &state);

        // Exactly on outer east lip
        let r_out = deformed_radius(lay.outer_r, 0.0, state.eps, state.rim_flex);
        assert_eq!(
            hit_zone(r, Point::new(lay.center.x + r_out, lay.center.y), &state),
            CaliperZone::OuterLip
        );

        // Exactly on inner north wall
        let r_in = deformed_radius(
            lay.inner_r,
            -std::f32::consts::FRAC_PI_2,
            state.eps,
            state.rim_flex,
        );
        assert_eq!(
            hit_zone(r, Point::new(lay.center.x, lay.center.y - r_in), &state),
            CaliperZone::InnerWall
        );

        // Dead center and far corner hit nothing
        assert_eq!(hit_zone(r, lay.center, &state), CaliperZone::None);
        assert_eq!(
            hit_zone(r, Point::new(r.x + 2.0, r.y + 2.0), &state),
            CaliperZone::None
        );
    }

    #[test]
    fn caliper_draws_non_empty_and_finite() {
        let rects = [
            Rect {
                x: 0.0,
                y: 0.0,
                w: 240.0,
                h: 220.0,
            },
            Rect {
                x: 40.0,
                y: 12.0,
                w: 96.0,
                h: 96.0,
            },
        ];
        for r in rects {
            let state = CaliperState {
                hover_lip: true,
                hover_wall: true,
                eps: [0.3, 0.15, -0.1],
                rim_flex: 0.45,
                ..CaliperState::default()
            };
            let ops = draw_caliper(r, &state);
            let leaves: usize = ops
                .iter()
                .map(|op| match op {
                    Draw::Clip { ops, .. } => ops.len(),
                    _ => 1,
                })
                .sum();
            assert!(
                leaves >= 3,
                "caliper draws its rings, hatching and callouts"
            );
            assert_draws_finite(&ops);
        }
    }
}
