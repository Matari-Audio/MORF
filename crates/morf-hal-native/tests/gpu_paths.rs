//! GPU path tiles (`PrimitiveKind::Path`) and column spans (`PrimitiveKind::Columns`) on real Vulkan hardware,
//! against independent f64 oracles:
//! - fills: the exact area of polygon ∩ pixel (Sutherland–Hodgman clipping, shoelace area);
//! - variable-width polylines: a 1 px ramp of the distance to the swept-disc union, minimised by ternary search;
//! - stroked paths with miter/bevel joins, butt/square caps and dashes: the supersampled area of the ideal outline;
//! - columns: the exact overlap of each span with each pixel row.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use morf_geometry::Point;
use morf_geometry::vector::{Cap, FillRule, Join, Path, StrokeStyle};
use morf_gpu::path::PathTiles;
use morf_gpu::{GpuPrimitive, GpuStyle, PathTileMode, WIDE_COUNT, wide_header};
use morf_hal_native::ffi_executors::*;
use morf_hal_native::*;

type V = [f64; 2];

fn presenter(what: &str) -> Option<GpuPresenter> {
    let p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: {what} skipped");
        return None;
    }
    Some(p)
}

/// Draws `prims` over `styles` on a transparent target and reads back premultiplied linear RGBA per pixel.
fn render(
    p: &mut GpuPresenter,
    viewport: [u32; 2],
    prims: &[GpuPrimitive],
    styles: &[GpuStyle],
) -> Vec<[f32; 4]> {
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims,
        styles,
        atlas_uploads: &[],
        viewport,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    p.vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback")
}

/// Coverage (target alpha) of the shapes in `tiles`, painted opaque white.
fn coverage(
    p: &mut GpuPresenter,
    viewport: [u32; 2],
    tiles: &PathTiles,
    mode: PathTileMode,
) -> Vec<f32> {
    let mut styles = vec![GpuStyle {
        fill_linear: [1.0; 4],
        ..GpuStyle::default()
    }];
    // Each tile's records after the paint, a wide tile's behind its header (as the moose-morf encoder lays them).
    let prims: Vec<GpuPrimitive> = tiles
        .tiles
        .iter()
        .map(|t| {
            let first = styles.len() as u32;
            if t.count >= WIDE_COUNT {
                styles.push(GpuStyle {
                    fill_linear: wide_header(t.count),
                    ..GpuStyle::default()
                });
            }
            styles.extend_from_slice(&tiles.records[t.first as usize..][..t.count as usize]);
            GpuPrimitive::path(t.rect, first, t.count, mode, 0, 0)
        })
        .collect();
    assert!(!prims.is_empty());
    render(p, viewport, &prims, &styles)
        .iter()
        .map(|c| c[3])
        .collect()
}

/// Half-float storage error of a value in `[0, 1]`: one step at the top of the range.
const F16_STEP: f32 = 1.0 / 1024.0;

fn cross(o: V, a: V, b: V) -> f64 {
    (a[0] - o[0]) * (b[1] - o[1]) - (a[1] - o[1]) * (b[0] - o[0])
}
fn sub(a: V, b: V) -> V {
    [a[0] - b[0], a[1] - b[1]]
}
fn len(a: V) -> f64 {
    a[0].hypot(a[1])
}

/// Area of `poly` inside the axis-aligned box `[x0, y0, x1, y1]` (Sutherland–Hodgman, then shoelace).
fn area_in_box(poly: &[V], b: [f64; 4]) -> f64 {
    let mut pts = poly.to_vec();
    // Each box side as (axis, bound, keep_greater).
    for (axis, bound, greater) in [
        (0, b[0], true),
        (0, b[2], false),
        (1, b[1], true),
        (1, b[3], false),
    ] {
        let inside = |p: V| {
            if greater {
                p[axis] >= bound
            } else {
                p[axis] <= bound
            }
        };
        let mut out = Vec::with_capacity(pts.len() + 4);
        for i in 0..pts.len() {
            let (a, c) = (pts[i], pts[(i + 1) % pts.len()]);
            if inside(a) {
                out.push(a);
            }
            if inside(a) != inside(c) {
                let t = (bound - a[axis]) / (c[axis] - a[axis]);
                out.push([a[0] + (c[0] - a[0]) * t, a[1] + (c[1] - a[1]) * t]);
            }
        }
        pts = out;
        if pts.is_empty() {
            return 0.0;
        }
    }
    (0..pts.len())
        .map(|i| {
            let (a, c) = (pts[i], pts[(i + 1) % pts.len()]);
            a[0] * c[1] - c[0] * a[1]
        })
        .sum::<f64>()
        .abs()
        * 0.5
}

fn path_of(poly: &[V]) -> Path {
    let mut path = Path::new();
    path.move_to(Point::new(poly[0][0] as f32, poly[0][1] as f32));
    for v in &poly[1..] {
        path.line_to(Point::new(v[0] as f32, v[1] as f32));
    }
    path.close();
    path
}

/// Fills: each pixel's coverage is the exact area of the shape inside it. A star with a hole wound like its outer
/// ring spans several tiles at fractional coordinates; a large tilted quad has wholly covered (solid) tiles.
#[test]
fn vulkan_path_fills_cover_each_pixel_by_its_exact_area() {
    let Some(mut p) = presenter("path fill oracle") else {
        return;
    };
    let viewport = [160u32, 128];
    let (cx, cy, spin) = (61.3f64, 57.7, 0.13f64);
    let star: Vec<V> = (0..10)
        .map(|i| {
            let (a, r) = (
                spin + f64::from(i) * core::f64::consts::PI / 5.0,
                if i % 2 == 0 { 47.1 } else { 19.4 },
            );
            [cx + r * a.sin(), cy - r * a.cos()]
        })
        .collect();
    let hole: Vec<V> = (0..3)
        .map(|i| {
            let a = 0.4 + f64::from(i) * core::f64::consts::TAU / 3.0;
            [cx + 9.6 * a.sin(), cy - 9.6 * a.cos()]
        })
        .collect();
    // Same-winding inner ring: EvenOdd cuts a hole, NonZero stays solid; opposite-winding cuts a hole under NonZero too.
    assert_eq!(
        cross(star[0], star[2], star[4]).signum(),
        cross(hole[0], hole[1], hole[2]).signum()
    );
    let mut rev_hole = hole.clone();
    rev_hole.reverse();
    let quad: Vec<V> = vec![[8.4, 6.2], [151.7, 13.9], [146.2, 121.3], [3.9, 112.6]];
    let mut star_same = path_of(&star);
    star_same.cmds.extend(path_of(&hole).cmds);
    let mut star_opp = path_of(&star);
    star_opp.cmds.extend(path_of(&rev_hole).cmds);
    for (name, path, rule, oracle) in [
        (
            "star + same hole (even-odd)",
            star_same.clone(),
            FillRule::EvenOdd,
            Box::new(|b: [f64; 4]| area_in_box(&star, b) - area_in_box(&hole, b))
                as Box<dyn Fn([f64; 4]) -> f64>,
        ),
        (
            "star + same hole (non-zero)",
            star_same,
            FillRule::NonZero,
            Box::new(|b: [f64; 4]| area_in_box(&star, b)),
        ),
        (
            "star + opp hole (non-zero)",
            star_opp,
            FillRule::NonZero,
            Box::new(|b: [f64; 4]| area_in_box(&star, b) - area_in_box(&hole, b)),
        ),
        (
            "tilted quad",
            path_of(&quad),
            FillRule::NonZero,
            Box::new(|b: [f64; 4]| area_in_box(&quad, b)),
        ),
    ] {
        let mut tiles = PathTiles::default();
        tiles.fill(
            &path,
            rule,
            [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
        );
        let solid = tiles.tiles.iter().filter(|t| t.count == 0).count();
        let got = coverage(&mut p, viewport, &tiles, PathTileMode::from(rule));
        let (mut worst, mut at, mut partial) = (0.0f32, (0, 0), 0usize);
        for y in 0..viewport[1] {
            for x in 0..viewport[0] {
                let want = oracle([
                    f64::from(x),
                    f64::from(y),
                    f64::from(x + 1),
                    f64::from(y + 1),
                ]) as f32;
                partial += usize::from(want > 0.0 && want < 1.0);
                let e = (got[(y * viewport[0] + x) as usize] - want).abs();
                if e > worst {
                    (worst, at) = (e, (x, y));
                }
            }
        }
        eprintln!(
            "{name}: {} tiles ({solid} solid), {partial} partial px, worst |err| {worst:.5} at {at:?}",
            tiles.tiles.len()
        );
        assert!(
            partial > 0,
            "{name}: the shape must have anti-aliased edges"
        );
        assert!(
            worst <= F16_STEP,
            "{name}: pixel {at:?} is off its exact area by {worst}"
        );
        if name == "tilted quad" {
            assert!(solid > 0, "a large quad must have wholly covered tiles");
        }
    }
}

/// Distance from `p` to the disc swept from (`a`, `ra`) to (`b`, `rb`): `min over t of |p - c(t)| - r(t)`, a convex
/// function of `t`, minimised by ternary search (independent of the shader's closed form).
fn swept_disc_distance(p: V, a: V, b: V, ra: f64, rb: f64) -> f64 {
    let f = |t: f64| {
        len(sub(p, [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t])) - (ra + (rb - ra) * t)
    };
    let (mut lo, mut hi) = (0.0f64, 1.0f64);
    for _ in 0..200 {
        let (m1, m2) = (lo + (hi - lo) / 3.0, hi - (hi - lo) / 3.0);
        if f(m1) <= f(m2) {
            hi = m2;
        } else {
            lo = m1;
        }
    }
    f(0.5 * (lo + hi)).min(f(0.0)).min(f(1.0))
}

/// Variable-width polyline (round caps and joins): each pixel's coverage is the 1 px ramp `clamp(0.5 - d)` of its
/// centre's distance `d` to the union of discs swept along each segment. Widths taper and swell across tiles.
#[test]
fn vulkan_variable_width_polylines_match_the_swept_disc_union() {
    let Some(mut p) = presenter("polyline oracle") else {
        return;
    };
    let viewport = [192u32, 112];
    let pts: Vec<(V, f64)> = (0..14)
        .map(|i| {
            let t = f64::from(i);
            (
                [
                    9.3 + t * 13.1,
                    56.2 + 31.0 * (t * 0.71).sin() + 7.0 * (t * 2.3).cos(),
                ],
                2.4 + 9.0 * (t * 0.55).sin().abs(),
            )
        })
        .collect();
    let points: Vec<(Point, f32)> = pts
        .iter()
        .map(|&(v, w)| (Point::new(v[0] as f32, v[1] as f32), w as f32))
        .collect();
    let mut tiles = PathTiles::default();
    tiles.polyline(
        &points,
        Cap::Round,
        [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
    );
    let got = coverage(&mut p, viewport, &tiles, PathTileMode::Stroke);
    let (mut worst, mut at, mut partial) = (0.0f32, (0, 0), 0usize);
    for y in 0..viewport[1] {
        for x in 0..viewport[0] {
            let c = [f64::from(x) + 0.5, f64::from(y) + 0.5];
            let d = pts
                .windows(2)
                .map(|s| swept_disc_distance(c, s[0].0, s[1].0, s[0].1 * 0.5, s[1].1 * 0.5))
                .fold(f64::INFINITY, f64::min);
            let want = (0.5 - d).clamp(0.0, 1.0) as f32;
            partial += usize::from(want > 0.0 && want < 1.0);
            let e = (got[(y * viewport[0] + x) as usize] - want).abs();
            if e > worst {
                (worst, at) = (e, (x, y));
            }
        }
    }
    eprintln!(
        "polyline: {} tiles, {partial} partial px, worst |err| {worst:.5} at {at:?}",
        tiles.tiles.len()
    );
    // f32 distance evaluation near the far end of the viewport costs a few f16 steps at most.
    assert!(
        partial > 0 && worst <= 4.0 * F16_STEP,
        "pixel {at:?} is off the swept-disc ramp by {worst}"
    );
}

/// Convex pieces whose union is the ideal stroke of the open polyline `pts` (SVG semantics): one rectangle per
/// segment (square caps extend the ends by half the width), plus a miter quad or bevel triangle at each turn.
/// Also returns each turn's inner (concave) corner, where the inner offset lines meet.
fn ideal_stroke(
    pts: &[V],
    h: f64,
    join: Join,
    cap: Cap,
    miter_limit: f64,
) -> (Vec<Vec<V>>, Vec<V>) {
    let unit = |v: V| {
        let l = len(v);
        [v[0] / l, v[1] / l]
    };
    let (mut pieces, mut inner) = (Vec::new(), Vec::new());
    let last = pts.len() - 2;
    for (i, s) in pts.windows(2).enumerate() {
        let t = unit(sub(s[1], s[0]));
        let ext = |e: bool| if e && cap == Cap::Square { h } else { 0.0 };
        let (a, b) = (
            [s[0][0] - t[0] * ext(i == 0), s[0][1] - t[1] * ext(i == 0)],
            [
                s[1][0] + t[0] * ext(i == last),
                s[1][1] + t[1] * ext(i == last),
            ],
        );
        let n = [-t[1] * h, t[0] * h];
        pieces.push(vec![
            [a[0] + n[0], a[1] + n[1]],
            [b[0] + n[0], b[1] + n[1]],
            [b[0] - n[0], b[1] - n[1]],
            [a[0] - n[0], a[1] - n[1]],
        ]);
    }
    for j in 1..pts.len() - 1 {
        let (t0, t1) = (unit(sub(pts[j], pts[j - 1])), unit(sub(pts[j + 1], pts[j])));
        // Outer side: the normal pointing away from the turn.
        let turn = t0[0] * t1[1] - t0[1] * t1[0];
        let side = if turn > 0.0 { -1.0 } else { 1.0 };
        let (n0, n1) = ([-t0[1] * side, t0[0] * side], [-t1[1] * side, t1[0] * side]);
        let (a, b) = (
            [pts[j][0] + n0[0] * h, pts[j][1] + n0[1] * h],
            [pts[j][0] + n1[0] * h, pts[j][1] + n1[1] * h],
        );
        // Miter tip: where the outer offset lines a + s*t0 and b - u*t1 meet.
        let meet = |a: V, b: V| {
            let s = cross([0.0; 2], sub(b, a), t1) / cross([0.0; 2], t0, t1);
            [a[0] + t0[0] * s, a[1] + t0[1] * s]
        };
        let tip = meet(a, b);
        inner.push(meet(
            [2.0 * pts[j][0] - a[0], 2.0 * pts[j][1] - a[1]],
            [2.0 * pts[j][0] - b[0], 2.0 * pts[j][1] - b[1]],
        ));
        if join == Join::Miter && len(sub(tip, pts[j])) / h <= miter_limit {
            pieces.push(vec![pts[j], a, tip, b]);
        } else {
            pieces.push(vec![pts[j], a, b]);
        }
    }
    (pieces, inner)
}

fn in_convex(poly: &[V], p: V) -> bool {
    let (mut pos, mut neg) = (true, true);
    for i in 0..poly.len() {
        let c = cross(poly[i], poly[(i + 1) % poly.len()], p);
        pos &= c >= 0.0;
        neg &= c <= 0.0;
    }
    pos || neg
}

/// Largest gap between a pixel's box-filtered coverage of a straight edge and the 1 px distance ramp, over edge
/// angles and offsets: the analytic-AA error the path shader accepts by design (about 0.043, at 45 degrees).
fn ramp_vs_box_bound() -> f32 {
    let mut worst = 0.0f64;
    for k in 0..=90 {
        let th = f64::from(k).to_radians();
        let n = [th.cos(), th.sin()];
        for m in -100..=100 {
            let d = f64::from(m) / 100.0;
            // Half-plane {q : (q - centre) . n <= -d}: a pixel centred at the origin whose centre is d outside.
            let far = 4.0;
            let base = [-n[0] * d, -n[1] * d];
            let tang = [-n[1], n[0]];
            let half = vec![
                [base[0] + tang[0] * far, base[1] + tang[1] * far],
                [base[0] - tang[0] * far, base[1] - tang[1] * far],
                [
                    base[0] - tang[0] * far - n[0] * far,
                    base[1] - tang[1] * far - n[1] * far,
                ],
                [
                    base[0] + tang[0] * far - n[0] * far,
                    base[1] + tang[1] * far - n[1] * far,
                ],
            ];
            worst = worst.max(
                (area_in_box(&half, [-0.5, -0.5, 0.5, 0.5]) - (0.5 - d).clamp(0.0, 1.0)).abs(),
            );
        }
    }
    worst as f32
}

/// Stroked paths: miter and bevel joins, butt and square caps, and dashes match the supersampled area of the ideal
/// outline, within the ramp-vs-box bound plus the supersampling error, on every pixel away from outline vertices.
#[test]
fn vulkan_path_strokes_match_the_ideal_outline_area() {
    let Some(mut p) = presenter("stroke oracle") else {
        return;
    };
    let viewport = [176u32, 120];
    const SS: u32 = 32;
    let edge_bound = ramp_vs_box_bound() + 1.0 / SS as f32 + F16_STEP;
    let zig: Vec<V> = vec![
        [12.3, 96.4],
        [48.7, 21.2],
        [83.1, 88.6],
        [118.9, 30.3],
        [161.4, 74.8],
    ];
    let cases: [(&str, Vec<V>, StrokeStyle); 4] = [
        (
            "miter + butt",
            zig.clone(),
            StrokeStyle {
                width: 10.0,
                join: Join::Miter,
                cap: Cap::Butt,
                miter_limit: 4.0,
                ..StrokeStyle::default()
            },
        ),
        (
            "bevel + square",
            zig.clone(),
            StrokeStyle {
                width: 10.0,
                join: Join::Bevel,
                cap: Cap::Square,
                ..StrokeStyle::default()
            },
        ),
        (
            "miter past its limit",
            zig,
            StrokeStyle {
                width: 10.0,
                join: Join::Miter,
                cap: Cap::Butt,
                miter_limit: 1.2,
                ..StrokeStyle::default()
            },
        ),
        (
            "dashes",
            vec![[14.2, 60.3], [163.7, 52.1]],
            StrokeStyle {
                width: 8.0,
                cap: Cap::Butt,
                dash: vec![17.0, 9.0],
                dash_offset: 3.0,
                ..StrokeStyle::default()
            },
        ),
    ];
    for (name, pts, style) in cases {
        let h = f64::from(style.width) * 0.5;
        let outlines: Vec<(Vec<Vec<V>>, Vec<V>)> = if style.dash.is_empty() {
            vec![ideal_stroke(
                &pts,
                h,
                style.join,
                style.cap,
                f64::from(style.miter_limit),
            )]
        } else {
            // Dashes along one straight segment: [offset into the pattern, on, off, ...] cut by arc length.
            let (a, b) = (pts[0], pts[1]);
            let (total, t) = (len(sub(b, a)), {
                let d = sub(b, a);
                let l = len(d);
                [d[0] / l, d[1] / l]
            });
            let period: f64 = style.dash.iter().map(|&d| f64::from(d)).sum();
            let (mut out, mut s) = (Vec::new(), -f64::from(style.dash_offset));
            while s < total {
                let (on0, on1) = (s.max(0.0), (s + f64::from(style.dash[0])).min(total));
                if on1 > on0 {
                    out.push(ideal_stroke(
                        &[
                            [a[0] + t[0] * on0, a[1] + t[1] * on0],
                            [a[0] + t[0] * on1, a[1] + t[1] * on1],
                        ],
                        h,
                        style.join,
                        style.cap,
                        4.0,
                    ));
                }
                s += period;
            }
            out
        };
        let shapes: Vec<&Vec<Vec<V>>> = outlines.iter().map(|o| &o.0).collect();
        let mut path = Path::new();
        path.move_to(Point::new(pts[0][0] as f32, pts[0][1] as f32));
        for v in &pts[1..] {
            path.line_to(Point::new(v[0] as f32, v[1] as f32));
        }
        let mut tiles = PathTiles::default();
        tiles.stroke(
            &path,
            &style,
            [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
        );
        let got = coverage(&mut p, viewport, &tiles, PathTileMode::Stroke);
        // Corners: every piece vertex (convex outline corners among them) and every concave inner join corner.
        let verts: Vec<V> = outlines
            .iter()
            .flat_map(|(pieces, inner)| pieces.iter().flatten().chain(inner))
            .copied()
            .collect();
        let (mut worst, mut at, mut checked, mut area_gpu, mut area_ideal) =
            (0.0f32, (0, 0), 0usize, 0.0f64, 0.0f64);
        for y in 0..viewport[1] {
            for x in 0..viewport[0] {
                let covered = |q: V| {
                    shapes
                        .iter()
                        .any(|shape| shape.iter().any(|piece| in_convex(piece, q)))
                };
                // A pixel whose corners and centre agree and that no outline vertex enters is wholly in or out; the rest
                // are supersampled.
                let (x0, y0) = (f64::from(x), f64::from(y));
                let probes = [
                    [x0, y0],
                    [x0 + 1.0, y0],
                    [x0, y0 + 1.0],
                    [x0 + 1.0, y0 + 1.0],
                    [x0 + 0.5, y0 + 0.5],
                ]
                .map(covered);
                let vertex_in = verts
                    .iter()
                    .any(|v| v[0] >= x0 && v[0] <= x0 + 1.0 && v[1] >= y0 && v[1] <= y0 + 1.0);
                let want = if !vertex_in && probes.iter().all(|&c| c == probes[0]) {
                    f32::from(u8::from(probes[0]))
                } else {
                    let mut inside = 0u32;
                    for sy in 0..SS {
                        for sx in 0..SS {
                            inside += u32::from(covered([
                                x0 + (f64::from(sx) + 0.5) / f64::from(SS),
                                y0 + (f64::from(sy) + 0.5) / f64::from(SS),
                            ]));
                        }
                    }
                    inside as f32 / (SS * SS) as f32
                };
                let g = got[(y * viewport[0] + x) as usize];
                (area_gpu, area_ideal) = (area_gpu + f64::from(g), area_ideal + f64::from(want));
                // Near a corner the ramp and the box legitimately part (most at a concave corner, where the outline's
                // area nearly fills the pixel but its distance ramp reads about one half).
                let c = [f64::from(x) + 0.5, f64::from(y) + 0.5];
                if verts.iter().any(|&v| len(sub(v, c)) < 1.5) {
                    continue;
                }
                checked += 1;
                let e = (g - want).abs();
                if e > worst {
                    (worst, at) = (e, (x, y));
                }
            }
        }
        eprintln!(
            "{name}: {} tiles, {checked} px checked, worst |err| {worst:.4} at {at:?} (bound {edge_bound:.4}), area gpu {area_gpu:.2} ideal {area_ideal:.2}",
            tiles.tiles.len()
        );
        assert!(
            worst <= edge_bound,
            "{name}: pixel {at:?} is off the ideal outline's area by {worst} (bound {edge_bound})"
        );
        // The ramp integrates a straight edge exactly, so only the corners may shift the total area: at most a
        // quarter pixel each (a corner's ramp disagrees with its box over under a 1 px square).
        let corners = verts.len() as f64;
        assert!(
            (area_gpu - area_ideal).abs() <= corners * 0.25,
            "{name}: total coverage {area_gpu} vs ideal area {area_ideal}"
        );
    }
}

/// Columns: each pixel shows the span of the column under its centre, covered by the span's exact overlap with the
/// pixel row; the translucent rms span composites over the peak span.
#[test]
fn vulkan_columns_cover_each_pixel_by_exact_span_overlap() {
    let Some(mut p) = presenter("columns oracle") else {
        return;
    };
    let viewport = [184u32, 104];
    let rect = [12.0f32, 8.0, 160.0, 88.0];
    let n = 50u32;
    // Column edges fall 0.1 px or more from any pixel centre, so the f32 shader and this f64 oracle pick alike.
    assert!((0..=n).all(|k| {
        let x = f64::from(rect[0]) + f64::from(k) * f64::from(rect[2]) / f64::from(n) - 0.5;
        (x - x.round()).abs() > 0.05
    }));
    let spans: Vec<[f32; 4]> = (0..n)
        .map(|k| {
            let t = k as f32;
            let (mid, half) = (
                52.3 + 30.0 * (t * 0.37).sin(),
                4.1 + 20.0 * (t * 0.23).cos().abs(),
            );
            let (rmid, rhalf) = (mid + 3.0 * (t * 1.1).sin(), half * 0.55);
            [mid - half, mid + half, rmid - rhalf, rmid + rhalf]
        })
        .collect();
    let (peak, rms) = ([0.2f32, 0.6, 1.0, 1.0], [1.0f32, 0.8, 0.2, 0.6]);
    let mut styles = vec![GpuStyle {
        fill_linear: peak,
        border_linear: rms,
        specular_linear: [0.0; 4],
    }];
    let first = styles.len() as u32 * 3;
    let span = |c: &[[f32; 4]], k: usize| c.get(k).copied().unwrap_or([0.0; 4]);
    styles.extend(spans.chunks(3).map(|c| GpuStyle {
        fill_linear: span(c, 0),
        border_linear: span(c, 1),
        specular_linear: span(c, 2),
    }));
    let got = render(
        &mut p,
        viewport,
        &[GpuPrimitive::columns(rect, first, n, 0, 0)],
        &styles,
    );
    let overlap = |lo: f32, hi: f32, y: u32| {
        (f64::from(hi).min(f64::from(y) + 1.0) - f64::from(lo).max(f64::from(y))).clamp(0.0, 1.0)
    };
    let (mut worst, mut at, mut partial) = (0.0f64, (0, 0), 0usize);
    for y in 0..viewport[1] {
        for x in 0..viewport[0] {
            let c = [f64::from(x) + 0.5, f64::from(y) + 0.5];
            let inside = c[0] >= f64::from(rect[0])
                && c[0] < f64::from(rect[0] + rect[2])
                && c[1] >= f64::from(rect[1])
                && c[1] < f64::from(rect[1] + rect[3]);
            let want: [f64; 4] = if inside {
                let k = ((c[0] - f64::from(rect[0])) * f64::from(n) / f64::from(rect[2])).floor()
                    as usize;
                let [lo, hi, rl, rh] = spans[k];
                let (cp, cr) = (overlap(lo, hi, y), overlap(rl, rh, y));
                partial += usize::from((cp > 0.0 && cp < 1.0) || (cr > 0.0 && cr < 1.0));
                let (pa, ra) = (f64::from(peak[3]) * cp, f64::from(rms[3]) * cr);
                [0, 1, 2, 3].map(|i| {
                    let (pc, rc) = if i == 3 {
                        (1.0, 1.0)
                    } else {
                        (f64::from(peak[i]), f64::from(rms[i]))
                    };
                    rc * ra + pc * pa * (1.0 - ra)
                })
            } else {
                [0.0; 4]
            };
            let g = got[(y * viewport[0] + x) as usize];
            let e = (0..4)
                .map(|i| (f64::from(g[i]) - want[i]).abs())
                .fold(0.0, f64::max);
            if e > worst {
                (worst, at) = (e, (x, y));
            }
        }
    }
    eprintln!("columns: {partial} partial px, worst |err| {worst:.5} at {at:?}");
    assert!(
        partial > 0 && worst <= f64::from(F16_STEP),
        "pixel {at:?} is off the exact span overlap by {worst}"
    );
}

/// A tile with more records than the primitive's 16-bit count (a 70 000-vertex star inside one tile) reads its count
/// from the wide header and still covers each pixel by its exact area: nothing is cut short, nothing falls back.
#[test]
fn vulkan_wide_path_tiles_read_their_count_from_the_header() {
    let Some(mut p) = presenter("wide path tile oracle") else {
        return;
    };
    let viewport = [96u32, 96];
    let (cx, cy, n) = (48.3f64, 47.6f64, 70_000usize);
    let star: Vec<V> = (0..n)
        .map(|i| {
            let (a, r) = (
                i as f64 * core::f64::consts::TAU / n as f64,
                if i % 2 == 0 { 13.0 } else { 9.0 },
            );
            [cx + r * a.sin(), cy - r * a.cos()]
        })
        .collect();
    let mut tiles = PathTiles::default();
    tiles.fill(
        &path_of(&star),
        FillRule::NonZero,
        [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
    );
    let widest = tiles.tiles.iter().map(|t| t.count).max().unwrap_or(0);
    assert!(
        widest >= WIDE_COUNT,
        "the star must need a wide tile (most records in one tile: {widest})"
    );
    let got = coverage(&mut p, viewport, &tiles, PathTileMode::NonZero);
    let (x0, y0, x1, y1) = (
        (cx - 14.0) as u32,
        (cy - 14.0) as u32,
        (cx + 15.0) as u32,
        (cy + 15.0) as u32,
    );
    let (mut worst, mut at) = (0.0f32, (0, 0));
    for y in 0..viewport[1] {
        for x in 0..viewport[0] {
            let inside = (x0..x1).contains(&x) && (y0..y1).contains(&y);
            let want = if inside {
                area_in_box(
                    &star,
                    [
                        f64::from(x),
                        f64::from(y),
                        f64::from(x + 1),
                        f64::from(y + 1),
                    ],
                ) as f32
            } else {
                0.0
            };
            let e = (got[(y * viewport[0] + x) as usize] - want).abs();
            if e > worst {
                (worst, at) = (e, (x, y));
            }
        }
    }
    // f32 sums over 70 000 records: a few half-float steps.
    let bound = 4.0 * F16_STEP;
    eprintln!("wide tile: {widest} records, worst |err| {worst:.5} at {at:?} (bound {bound:.5})");
    assert!(
        worst <= bound,
        "pixel {at:?} is off its exact area by {worst}"
    );
}

/// Columns with more spans than the 16-bit count: the count heads the list. Spans change every 1000 columns, and those
/// group edges fall on whole pixels, so the f32 shader and the f64 oracle pick the same span value at every centre.
#[test]
fn vulkan_wide_columns_read_their_count_from_the_header() {
    let Some(mut p) = presenter("wide columns oracle") else {
        return;
    };
    let viewport = [164u32, 72];
    let (rect, n, group) = ([12.0f32, 6.0, 140.0, 60.0], 70_000u32, 1000u32);
    assert_eq!(
        f64::from(rect[2]) * f64::from(group) / f64::from(n),
        2.0,
        "group edges sit on whole pixels"
    );
    let span = |k: u32| {
        let g = (k / group) as f32;
        [
            8.0 + 0.37 * g,
            30.0 + 0.61 * g,
            20.0 + 0.2 * g,
            26.0 + 0.3 * g,
        ]
    };
    let (peak, rms) = ([0.2f32, 0.6, 1.0, 1.0], [1.0f32, 0.8, 0.2, 0.6]);
    let mut styles = vec![GpuStyle {
        fill_linear: peak,
        border_linear: rms,
        specular_linear: [0.0; 4],
    }];
    let first = styles.len() as u32 * 3;
    let vs: Vec<[f32; 4]> = core::iter::once(wide_header(n))
        .chain((0..n).map(span))
        .collect();
    let at = |k: usize| vs.get(k).copied().unwrap_or([0.0; 4]);
    styles.extend((0..vs.len().div_ceil(3)).map(|i| GpuStyle {
        fill_linear: at(3 * i),
        border_linear: at(3 * i + 1),
        specular_linear: at(3 * i + 2),
    }));
    let got = render(
        &mut p,
        viewport,
        &[GpuPrimitive::columns(rect, first, n, 0, 0)],
        &styles,
    );
    let overlap = |lo: f32, hi: f32, y: u32| {
        (f64::from(hi).min(f64::from(y) + 1.0) - f64::from(lo).max(f64::from(y))).clamp(0.0, 1.0)
    };
    let (mut worst, mut where_) = (0.0f64, (0, 0));
    for y in 0..viewport[1] {
        for x in 0..viewport[0] {
            let c = [f64::from(x) + 0.5, f64::from(y) + 0.5];
            let inside = c[0] >= f64::from(rect[0])
                && c[0] < f64::from(rect[0] + rect[2])
                && c[1] >= f64::from(rect[1])
                && c[1] < f64::from(rect[1] + rect[3]);
            let want: [f64; 4] = if inside {
                let k = ((c[0] - f64::from(rect[0])) * f64::from(n) / f64::from(rect[2])).floor()
                    as u32;
                let [lo, hi, rl, rh] = span(k);
                let (pa, ra) = (
                    f64::from(peak[3]) * overlap(lo, hi, y),
                    f64::from(rms[3]) * overlap(rl, rh, y),
                );
                [0, 1, 2, 3].map(|i| {
                    let (pc, rc) = if i == 3 {
                        (1.0, 1.0)
                    } else {
                        (f64::from(peak[i]), f64::from(rms[i]))
                    };
                    rc * ra + pc * pa * (1.0 - ra)
                })
            } else {
                [0.0; 4]
            };
            let g = got[(y * viewport[0] + x) as usize];
            let e = (0..4)
                .map(|i| (f64::from(g[i]) - want[i]).abs())
                .fold(0.0, f64::max);
            if e > worst {
                (worst, where_) = (e, (x, y));
            }
        }
    }
    eprintln!("wide columns: {n} spans, worst |err| {worst:.5} at {where_:?}");
    assert!(
        worst <= f64::from(F16_STEP),
        "pixel {where_:?} is off the exact span overlap by {worst}"
    );
}
