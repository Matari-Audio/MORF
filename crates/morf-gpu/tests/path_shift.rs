//! Local `(0, 0)`-origin `PathTiles` shifted by arbitrary integer or fractional `[dx, dy]` at draw time.
//!
//! Independent oracles:
//! 1. World-space `PathTiles` tiled directly on `path.transform(1, 1, dx, dy)` (twin without shift).
//! 2. CPU `LinearFramebuffer::composite_draw_list` on the shifted `Draw`.

use morf_geometry::Point;
use morf_geometry::vector::{Cap, Draw, FillRule, Join, Paint, Path, StrokeStyle};
use morf_gpu::GpuStyle;
use morf_gpu::compositor::LinearFramebuffer;
use morf_gpu::path::{PathTiles, sd_capsule, sd_quad};

const W: usize = 192;
const H: usize = 160;
const UNBOUNDED: [f32; 4] = [-1e7, -1e7, 2e7, 2e7];

/// Exact shader `edge_area(e, lo)` from `quad.frag`.
fn edge_area(e: [f32; 4], lo: [f32; 2]) -> f32 {
    let y0 = e[1].clamp(lo[1], lo[1] + 1.0);
    let y1 = e[3].clamp(lo[1], lo[1] + 1.0);
    let dy = y1 - y0;
    if dy == 0.0 {
        return 0.0;
    }
    let k = (e[2] - e[0]) / (e[3] - e[1]);
    let u0 = lo[0] + 1.0 - (e[0] + (y0 - e[1]) * k);
    let u1 = lo[0] + 1.0 - (e[0] + (y1 - e[1]) * k);
    let g = |u: f32| {
        if u < 0.0 {
            0.0
        } else if u < 1.0 {
            0.5 * u * u
        } else {
            u - 0.5
        }
    };
    let f = if (u1 - u0).abs() < 1e-5 {
        (0.5 * (u0 + u1)).clamp(0.0, 1.0)
    } else {
        (g(u1) - g(u0)) / (u1 - u0)
    };
    dy * f
}

/// Evaluates `tiles` shifted by `shift = [dx, dy]` over a `W x H` grid using the exact GPU fragment math
/// (`p = [x + 0.5, y + 0.5] - shift`, `lo = [x, y] - shift`), also asserting tiles never double-cover a pixel.
fn eval_tiles(tiles: &PathTiles, stroke: bool, shift: [f32; 2]) -> Vec<f32> {
    let mut cov = vec![0.0f32; W * H];
    let mut hits = vec![0u8; W * H];
    for t in &tiles.tiles {
        let rx0 = t.rect[0] + shift[0];
        let ry0 = t.rect[1] + shift[1];
        let rx1 = rx0 + t.rect[2];
        let ry1 = ry0 + t.rect[3];
        let x0 = (rx0 - 0.5).ceil().max(0.0) as usize;
        let x1 = (rx1 - 0.5).ceil().clamp(0.0, W as f32) as usize;
        let y0 = (ry0 - 0.5).ceil().max(0.0) as usize;
        let y1 = (ry1 - 0.5).ceil().clamp(0.0, H as f32) as usize;
        let recs: &[GpuStyle] = &tiles.records[t.first as usize..][..t.count as usize];
        for y in y0..y1 {
            let py = y as f32 + 0.5;
            if py < ry0 || py >= ry1 {
                continue;
            }
            for x in x0..x1 {
                let px = x as f32 + 0.5;
                if px < rx0 || px >= rx1 {
                    continue;
                }
                let idx = y * W + x;
                hits[idx] += 1;
                assert_eq!(
                    hits[idx], 1,
                    "tiles overlapped at pixel ({x}, {y}) under shift {shift:?}"
                );
                let p = [px - shift[0], py - shift[1]];
                let lo = [x as f32 - shift[0], y as f32 - shift[1]];
                let a = if recs.is_empty() {
                    1.0
                } else if !stroke {
                    let mut sum = 0.0f32;
                    for r in recs {
                        let e = r.fill_linear;
                        sum += if r.specular_linear[0] < 0.5 {
                            edge_area(e, lo)
                        } else {
                            e[2] * (e[1].min(lo[1] + 1.0) - e[0].max(lo[1])).max(0.0)
                        };
                    }
                    sum.abs().min(1.0)
                } else {
                    let mut best = 0.0f32;
                    for r in recs {
                        let (v0, v1, v2) = (r.fill_linear, r.border_linear, r.specular_linear);
                        let sd = if v2[0] < 2.5 {
                            let (ra, rb) = (v1[0].max(0.5), v1[1].max(0.5));
                            let mut d = sd_capsule(p, [v0[0], v0[1]], [v0[2], v0[3]], ra, rb);
                            let l0 = v1[2].hypot(v1[3]);
                            if l0 > 0.0 {
                                d = d.max(
                                    (p[0] - v0[0]) * (v1[2] / l0) + (p[1] - v0[1]) * (v1[3] / l0)
                                        - (l0 - ra - 1.0),
                                );
                            }
                            let l1 = v2[2].hypot(v2[3]);
                            if l1 > 0.0 {
                                d = d.max(
                                    (p[0] - v0[2]) * (v2[2] / l1) + (p[1] - v0[3]) * (v2[3] / l1)
                                        - (l1 - rb - 1.0),
                                );
                            }
                            d
                        } else {
                            sd_quad(
                                p,
                                [
                                    [v0[0], v0[1]],
                                    [v0[2], v0[3]],
                                    [v1[0], v1[1]],
                                    [v1[2], v1[3]],
                                ],
                            )
                        };
                        best = best.max((0.5 - sd).clamp(0.0, 1.0) * v2[1]);
                    }
                    best
                };
                cov[idx] = a;
            }
        }
    }
    cov
}

/// A multi-tile filled polygon with a hole, spanning 2x2 path tiles (68 x 68 px) so edges cross internal
/// `PATH_TILE` (32 px) boundaries both vertically and horizontally.
fn sample_fill_with_hole() -> Path {
    let mut p = Path::new();
    p.move_to(Point::new(0.0, 2.0));
    p.line_to(Point::new(68.0, 0.0));
    p.line_to(Point::new(66.0, 68.0));
    p.line_to(Point::new(2.0, 65.0));
    p.close();
    // Interior hole straddling x = 32 and y = 32.
    p.move_to(Point::new(18.0, 20.0));
    p.line_to(Point::new(18.0, 48.0));
    p.line_to(Point::new(48.0, 48.0));
    p.line_to(Point::new(48.0, 20.0));
    p.close();
    p
}

/// 20-point stroked curve spanning multiple tiles.
fn sample_curve() -> Path {
    let mut curve = Path::new();
    curve.move_to(Point::new(0.0, 40.0));
    for k in 1..20 {
        curve.line_to(Point::new(
            k as f32 * 5.2,
            40.0 - (k as f32 * 0.7).sin().abs() * 18.0,
        ));
    }
    curve
}

#[test]
fn local_fill_tiles_match_world_tiles_and_cpu_under_fractional_shifts() {
    let path = sample_fill_with_hole();
    let mut local_tiler = PathTiles::default();
    local_tiler.fill(&path, FillRule::NonZero, UNBOUNDED);
    assert!(
        local_tiler.tiles.len() >= 4,
        "polygon should span multiple 32 px tiles"
    );

    let shifts = [
        [0.0, 0.0],
        [17.0, 23.0],
        [0.37, 0.63],
        [13.37, 29.63],
        [31.75, 31.25],
        [63.5, 42.8],
        [95.25, 61.75],
    ];
    let vp = [0.0, 0.0, W as f32, H as f32];
    for shift in shifts {
        let local_cov = eval_tiles(&local_tiler, false, shift);

        // Oracle 1: world-space tiling of the shifted path.
        let world_path = path.transform(1.0, 1.0, shift[0], shift[1]);
        let mut world_tiler = PathTiles::default();
        world_tiler.fill(&world_path, FillRule::NonZero, vp);
        let world_cov = eval_tiles(&world_tiler, false, [0.0, 0.0]);

        let mut worst = 0.0f32;
        let mut worst_px = (0, 0);
        for i in 0..W * H {
            let d = (local_cov[i] - world_cov[i]).abs();
            if d > worst {
                worst = d;
                worst_px = (i % W, i / W);
            }
        }
        assert!(
            worst <= 1e-4,
            "shift {shift:?}: local vs world fill differed by {worst} at {worst_px:?}"
        );

        // Oracle 2: algebraic area conservation against exact shoelace area (outer - hole) plus interior/exterior
        // agreement with CPU RGSS 2x2 compositor.
        let exact_area = {
            let shoelace = |pts: &[(f64, f64)]| -> f64 {
                (0..pts.len())
                    .map(|i| {
                        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
                        a.0 * b.1 - b.0 * a.1
                    })
                    .sum::<f64>()
                    .abs()
                    * 0.5
            };
            let outer = shoelace(&[(0.0, 2.0), (68.0, 0.0), (66.0, 68.0), (2.0, 65.0)]);
            let hole = shoelace(&[(18.0, 20.0), (18.0, 48.0), (48.0, 48.0), (48.0, 20.0)]);
            outer - hole
        };
        let sum_area: f64 = local_cov.iter().map(|&c| f64::from(c)).sum();
        assert!(
            (sum_area - exact_area).abs() < 1e-2,
            "shift {shift:?}: integrated area {sum_area} != exact {exact_area}"
        );

        let mut fb = LinearFramebuffer::new(W as u32, H as u32);
        fb.composite_draw_list(
            &[Draw::fill(world_path, Paint::Solid([1.0, 1.0, 1.0, 1.0]))],
            None,
        );
        let mut covered = 0usize;
        for y in 0..H {
            for x in 0..W {
                let cpu_a = fb.pixel(x as u32, y as u32)[3];
                let a = local_cov[y * W + x];
                if cpu_a > 0.5 {
                    covered += 1;
                }
                // CPU exact-area oracle matches GPU exact-area tiles to float precision.
                assert!(
                    (a - cpu_a).abs() <= 1e-4,
                    "shift {shift:?}: local fill {a} vs CPU exact-area {cpu_a} at ({x}, {y})"
                );
            }
        }
        assert!(
            covered > 2000,
            "shift {shift:?}: degenerate coverage ({covered} px)"
        );
    }
}

#[test]
fn local_stroke_tiles_match_world_tiles_and_cpu_under_fractional_shifts() {
    let curve = sample_curve();
    let style = StrokeStyle {
        width: 2.0,
        join: Join::Miter,
        cap: Cap::Butt,
        ..StrokeStyle::default()
    };
    let mut local_tiler = PathTiles::default();
    local_tiler.stroke(&curve, &style, UNBOUNDED);
    assert!(
        local_tiler.tiles.len() >= 3,
        "curve should span multiple tiles"
    );

    let shifts = [
        [0.0, 0.0],
        [20.0, 15.0],
        [13.37, 29.63],
        [47.75, 58.25],
        [81.4, 73.9],
    ];
    let vp = [0.0, 0.0, W as f32, H as f32];
    for shift in shifts {
        let local_cov = eval_tiles(&local_tiler, true, shift);
        let world_curve = curve.transform(1.0, 1.0, shift[0], shift[1]);
        let mut world_tiler = PathTiles::default();
        world_tiler.stroke(&world_curve, &style, vp);
        let world_cov = eval_tiles(&world_tiler, true, [0.0, 0.0]);

        let mut worst = 0.0f32;
        let mut worst_px = (0, 0);
        let mut lit = 0usize;
        for i in 0..W * H {
            if world_cov[i] > 0.5 {
                lit += 1;
            }
            let d = (local_cov[i] - world_cov[i]).abs();
            if d > worst {
                worst = d;
                worst_px = (i % W, i / W);
            }
        }
        assert!(
            lit > 100,
            "shift {shift:?}: curve drew too few pixels ({lit})"
        );
        assert!(
            worst <= 1e-4,
            "shift {shift:?}: local vs world stroke differed by {worst} at {worst_px:?}"
        );

        let mut fb = LinearFramebuffer::new(W as u32, H as u32);
        fb.composite_draw_list(
            &[Draw::stroke(
                world_curve,
                Paint::Solid([1.0, 1.0, 1.0, 1.0]),
                style.clone(),
            )],
            None,
        );
        for y in 0..H {
            for x in 0..W {
                let cpu_a = fb.pixel(x as u32, y as u32)[3];
                let a = local_cov[y * W + x];
                assert!(
                    (a - cpu_a).abs() <= 1e-4,
                    "shift {shift:?}: local stroke {a} vs CPU {cpu_a} at ({x}, {y})"
                );
            }
        }
    }
}
