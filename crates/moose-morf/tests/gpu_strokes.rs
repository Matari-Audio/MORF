//! GPU-vs-CPU parity for vertex-extruded oriented stroke quads (`PrimitiveKind::Stroke`) on real Vulkan hardware.
//!
//! Oracle: `morf::gpu::LinearFramebuffer::composite_draw_list` (the CPU capsule/quad rasterizer).
//! Exercises random polylines across every join (Miter, Round, Bevel, plus miter-limit fallback), every cap
//! (Butt, Round, Square), open & closed paths, hairlines (< 1 px weight scaling), variable-width `Draw::Polyline`,
//! dashed strokes, translucent strokes (catching any join or self-intersection double-blend), clips, gradients,
//! and both 1x and 2x device scales — covering both direct Voronoi (`union = false`) and `MAX`-blend scratch
//! (`union = true`) stroke paths.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::vector::{Cap, ColorStop, Draw, Gradient, Join, Paint, Path, StrokeStyle};
use morf::geometry::{Point, Rect};
use morf::gpu::LinearFramebuffer;
use morf::{PaintCmd, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

struct Rng(u64);
impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / ((1u64 << 24) as f32)
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.f32()
    }
}

fn presenter(what: &str) -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: {what} skipped");
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

fn compare_gpu_vs_cpu(
    p: &mut GpuPresenter,
    label: &str,
    draws: Vec<Draw>,
    logical_w: u32,
    logical_h: u32,
    scale: f32,
    tol: f32,
) -> (usize, usize) {
    let (w, h) = (
        (logical_w as f32 * scale).round() as u32,
        (logical_h as f32 * scale).round() as u32,
    );
    let scaled_draws: Vec<Draw> = draws
        .iter()
        .map(|d| d.transform(scale, scale, 0.0, 0.0))
        .collect();
    let mut cpu = LinearFramebuffer::new(w, h);
    cpu.composite_draw_list(&scaled_draws, None);

    let scene = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: draws.len(),
        commands: draws.into_iter().map(PaintCmd::Draw).collect(),
    };
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, scale, [w, h], None);
    assert!(enc.is_complete(), "{label}: encoder fell back to CPU");

    let mut direct = 0usize;
    let mut union = 0usize;
    for prim in enc.prims() {
        assert_eq!(
            prim.kind_flags_radius & 0xff,
            11,
            "{label}: expected Stroke primitive (kind 11), got {:?}",
            prim.kind()
        );
        if ((prim.kind_flags_radius >> 8) & 1) != 0 {
            union += 1;
        } else {
            direct += 1;
        }
    }
    assert!(direct + union > 0, "{label}: no stroke primitives emitted");

    let mut scratch = Vec::new();
    let ups = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: [w, h],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("submit").hardware_dispatched);
    let gpu = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");

    let (mut worst, mut at, mut covered) = (0.0f32, (0u32, 0u32), 0usize);
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let c = cpu.pixels[idx];
            let g = gpu[idx];
            if c[3] > 0.01 || g[3] > 0.01 {
                covered += 1;
            }
            let e = (0..4).map(|k| (c[k] - g[k]).abs()).fold(0.0f32, f32::max);
            if e > worst {
                (worst, at) = (e, (x, y));
            }
        }
    }
    eprintln!(
        "{label} @ {scale}x ({w}x{h}): direct={direct} union={union} covered={covered} worst={worst:.5} at {at:?}"
    );
    if worst > tol {
        let mut bad = 0usize;
        for y in 0..h {
            for x in 0..w {
                let idx = (y * w + x) as usize;
                let e = (0..4)
                    .map(|k| (cpu.pixels[idx][k] - gpu[idx][k]).abs())
                    .fold(0.0f32, f32::max);
                if e > tol {
                    bad += 1;
                }
            }
        }
        eprintln!("  total bad pixels (> {tol}): {bad} / {covered}");
        for dy in -2i32..=2 {
            let mut row_c = String::new();
            let mut row_g = String::new();
            for dx in -2i32..=2 {
                let (px, py) = (
                    (at.0 as i32 + dx).clamp(0, w as i32 - 1) as u32,
                    (at.1 as i32 + dy).clamp(0, h as i32 - 1) as u32,
                );
                let idx = (py * w + px) as usize;
                row_c.push_str(&format!("{:5.2} ", cpu.pixels[idx][3]));
                row_g.push_str(&format!("{:5.2} ", gpu[idx][3]));
            }
            eprintln!("  y={}: cpu=[{row_c}] gpu=[{row_g}]", at.1 as i32 + dy);
        }
    }
    assert!(covered > 0, "{label} @ {scale}x: rendered nothing");
    assert!(
        worst <= tol,
        "{label} @ {scale}x: pixel {at:?} differs from CPU oracle by {worst:.5} (tol {tol:.5}; cpu={:?} gpu={:?})",
        cpu.pixels[(at.1 * w + at.0) as usize],
        gpu[(at.1 * w + at.0) as usize]
    );
    (direct, union)
}

#[test]
fn vulkan_random_polylines_match_cpu_capsule_oracle_at_1x_and_2x() {
    let Some(mut p) = presenter("random polyline parity") else {
        return;
    };
    let mut rng = Rng(0x5EED_CAFE_1234_5678);
    let joins = [Join::Miter, Join::Round, Join::Bevel];
    let caps = [Cap::Butt, Cap::Round, Cap::Square];
    let widths = [0.35f32, 0.75, 1.5, 3.5, 7.0];

    for scale in [1.0f32, 2.0] {
        let mut total_direct = 0usize;
        let mut total_union = 0usize;

        // 1. Monotonic non-overlapping polylines across all joins, caps, hairlines, translucent alpha.
        let mut mono_draws = Vec::new();
        for case in 0..18 {
            let join = joins[case % 3];
            let cap = caps[(case / 3) % 3];
            let width = widths[case % widths.len()];
            let miter_limit = if case % 2 == 0 { 4.0 } else { 1.3 };
            let y_base = 12.0 + (case as f32) * 14.0;
            let mut path = Path::new();
            let pts = 10;
            for k in 0..pts {
                let x = 10.0 + k as f32 * 18.0;
                let y = y_base + rng.range(-5.5, 5.5);
                if k == 0 {
                    path.move_to(Point::new(x, y));
                } else {
                    path.line_to(Point::new(x, y));
                }
            }
            // Translucent color exposes ANY double-blending at joins immediately.
            let paint = Paint::Solid([
                rng.range(0.2, 0.95),
                rng.range(0.2, 0.95),
                rng.range(0.2, 0.95),
                0.55,
            ]);
            mono_draws.push(Draw::stroke(
                path,
                paint,
                StrokeStyle {
                    width,
                    cap,
                    join,
                    miter_limit,
                    ..StrokeStyle::default()
                },
            ));
        }
        let (d, u) = compare_gpu_vs_cpu(
            &mut p,
            "monotonic-random",
            mono_draws,
            200,
            270,
            scale,
            0.006,
        );
        total_direct += d;
        total_union += u;

        // 2. Self-intersecting & closed random polylines (joins, caps, hairlines, dashes, clips).
        let mut chaos_draws = Vec::new();
        for case in 0..12 {
            let join = joins[case % 3];
            let cap = caps[(case / 3) % 3];
            let width = widths[(case + 1) % widths.len()];
            let closed = case % 3 == 0;
            let dashed = case % 4 == 3;
            let ox = (case % 4) as f32 * 60.0 + 30.0;
            let oy = (case / 4) as f32 * 60.0 + 30.0;
            let mut path = Path::new();
            for k in 0..9 {
                let x = ox + rng.range(-22.0, 22.0);
                let y = oy + rng.range(-22.0, 22.0);
                if k == 0 {
                    path.move_to(Point::new(x, y));
                } else {
                    path.line_to(Point::new(x, y));
                }
            }
            if closed {
                path.close();
            }
            let paint = Paint::Solid([
                rng.range(0.2, 0.95),
                rng.range(0.2, 0.95),
                rng.range(0.2, 0.95),
                0.45,
            ]);
            let style = StrokeStyle {
                width,
                cap,
                join,
                miter_limit: 2.5,
                dash: if dashed { vec![9.0, 5.0] } else { Vec::new() },
                dash_offset: if dashed { 2.5 } else { 0.0 },
            };
            let draw = Draw::stroke(path, paint, style);
            if case == 11 {
                chaos_draws.push(Draw::Clip {
                    rect: Rect {
                        x: ox - 14.0,
                        y: oy - 14.0,
                        w: 28.0,
                        h: 28.0,
                    },
                    ops: vec![draw],
                });
            } else {
                chaos_draws.push(draw);
            }
        }
        let (d, u) = compare_gpu_vs_cpu(
            &mut p,
            "self-intersecting-random",
            chaos_draws,
            260,
            200,
            scale,
            0.006,
        );
        total_direct += d;
        total_union += u;

        // 3. Variable-width polylines (monotonic + self-intersecting, hairlines + thick, all caps, gradient).
        let mut var_draws = Vec::new();
        for (i, &cap) in caps.iter().enumerate() {
            let pts: Vec<(Point, f32)> = (0..12)
                .map(|k| {
                    let x = 14.0 + k as f32 * 16.0;
                    let y = 24.0 + i as f32 * 44.0 + rng.range(-12.0, 12.0);
                    let w = if k % 3 == 0 {
                        rng.range(0.25, 0.85)
                    } else {
                        rng.range(1.5, 7.5)
                    };
                    (Point::new(x, y), w)
                })
                .collect();
            let paint = if i == 2 {
                Paint::Gradient(Gradient::Linear {
                    start: Point::new(10.0, 0.0),
                    end: Point::new(210.0, 140.0),
                    stops: [
                        ColorStop {
                            offset: 0.0,
                            rgba: [0.95, 0.25, 0.2, 0.7],
                        },
                        ColorStop {
                            offset: 1.0,
                            rgba: [0.2, 0.55, 0.95, 0.7],
                        },
                    ]
                    .into(),
                })
            } else {
                Paint::Solid([0.85, 0.45, 0.25, 0.5])
            };
            var_draws.push(Draw::Polyline {
                points: pts,
                paint,
                cap,
            });
        }
        // Self-crossing variable-width ribbon.
        let loop_pts: Vec<(Point, f32)> = (0..10)
            .map(|k| {
                let th = k as f32 * 1.45;
                (
                    Point::new(110.0 + 48.0 * th.cos(), 165.0 + 22.0 * (2.0 * th).sin()),
                    0.4 + 4.5 * (k as f32 / 9.0),
                )
            })
            .collect();
        var_draws.push(Draw::Polyline {
            points: loop_pts,
            paint: Paint::Solid([0.3, 0.9, 0.6, 0.5]),
            cap: Cap::Round,
        });
        let (d, u) =
            compare_gpu_vs_cpu(&mut p, "variable-width", var_draws, 220, 200, scale, 0.015);
        total_direct += d;
        total_union += u;

        assert!(
            total_direct > 0 && total_union > 0,
            "scale {scale}x must exercise both direct ({total_direct}) and union ({total_union}) stroke paths"
        );
    }
}

#[test]
fn butt_and_square_caps_short_segments_match_gpu_and_cpu() {
    let mut p = GpuPresenter::probe();
    let has_vk = p.capabilities().backend == GpuActiveBackend::Vulkan;
    if has_vk {
        p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
            .expect("ramp");
    }
    // Dense 48-segment arc whose segment length (~1.4 px) is well below half-width (5.0 px),
    // plus a 3-point straight stroke whose segments (2 px) are shorter than half-width (5 px).
    let (cx, cy, ring, width) = (64.0f32, 64.0f32, 42.0f32, 10.0f32);
    let t = 0.27f32;
    let arc_pts: Vec<Point> = (0..=48)
        .map(|i| {
            let a = core::f32::consts::PI * (0.75 + 1.5 * (t * i as f32 / 48.0));
            Point::new(cx + a.cos() * ring, cy + a.sin() * ring)
        })
        .collect();
    let short_line = vec![
        Point::new(14.0, 20.0),
        Point::new(16.0, 20.0),
        Point::new(18.0, 20.0),
    ];

    // Verify CPU cap extents directly on the dense arc and short line.
    for (cap, expect_beyond_butt, expect_beyond_square) in [
        (Cap::Butt, false, false),
        (Cap::Square, true, false),
        (Cap::Round, true, false),
    ] {
        let mut fb = LinearFramebuffer::new(128, 128);
        let style = StrokeStyle {
            width,
            cap,
            ..StrokeStyle::default()
        };
        let draws = vec![
            Draw::stroke(
                Path::polyline(&arc_pts),
                Paint::Solid([1.0, 1.0, 1.0, 1.0]),
                style.clone(),
            ),
            Draw::stroke(
                Path::polyline(&short_line),
                Paint::Solid([1.0, 1.0, 1.0, 1.0]),
                style,
            ),
        ];
        fb.composite_draw_list(&draws, None);
        // 2 px past the end of the dense arc along the end tangent: Butt must be 0, Square/Round > 0.
        let (e, prev) = (arc_pts[48], arc_pts[47]);
        let (dx, dy) = (e.x - prev.x, e.y - prev.y);
        let len = dx.hypot(dy);
        let (tx, ty) = (dx / len, dy / len);
        let a_beyond_butt = fb.pixel((e.x + tx * 2.0) as u32, (e.y + ty * 2.0) as u32)[3];
        let a_beyond_sq = fb.pixel((e.x + tx * 7.0) as u32, (e.y + ty * 7.0) as u32)[3];
        assert_eq!(
            a_beyond_butt > 0.05,
            expect_beyond_butt,
            "{cap:?} arc at +2px: alpha={a_beyond_butt}"
        );
        assert_eq!(
            a_beyond_sq > 0.05,
            expect_beyond_square,
            "{cap:?} arc at +7px: alpha={a_beyond_sq}"
        );
        // Short 3-point straight line [14..18] at y=20, half-width=5:
        // x=12 is 2px left of start; x=20 is 2px right of end; x=25 is 7px right of end.
        let line_l = fb.pixel(12, 20)[3];
        let line_r = fb.pixel(20, 20)[3];
        let line_far = fb.pixel(25, 20)[3];
        assert_eq!(
            line_l > 0.05,
            expect_beyond_butt,
            "{cap:?} short line left +2px: alpha={line_l}"
        );
        assert_eq!(
            line_r > 0.05,
            expect_beyond_butt,
            "{cap:?} short line right +2px: alpha={line_r}"
        );
        assert_eq!(
            line_far > 0.05,
            expect_beyond_square,
            "{cap:?} short line right +7px: alpha={line_far}"
        );

        if has_vk {
            // Avoid circular-arc fast path by offsetting one interior vertex slightly, so stroke.vert/frag is tested directly,
            // and also include the exact circular arc so the arc fast path is verified too.
            let mut non_arc = arc_pts.clone();
            non_arc[24].x += 0.6;
            let gpu_draws = vec![
                Draw::stroke(
                    Path::polyline(&arc_pts),
                    Paint::Solid([0.9, 0.7, 0.3, 1.0]),
                    StrokeStyle {
                        width,
                        cap,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    Path::polyline(&non_arc),
                    Paint::Solid([0.3, 0.8, 0.9, 0.8]),
                    StrokeStyle {
                        width,
                        cap,
                        ..StrokeStyle::default()
                    },
                ),
                Draw::stroke(
                    Path::polyline(&short_line),
                    Paint::Solid([0.9, 0.3, 0.5, 1.0]),
                    StrokeStyle {
                        width,
                        cap,
                        ..StrokeStyle::default()
                    },
                ),
            ];
            let _ = compare_gpu_vs_cpu(
                &mut p,
                &format!("short-seg-{cap:?}"),
                gpu_draws,
                128,
                128,
                2.0,
                0.02,
            );
        }
    }
}
