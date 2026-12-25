//! Release-mode micro-benchmarks for PR-C1b (TileGrid damage extraction, CPU fallback perf,
//! scratch reuse, arc trig hoisting). Run with:
//! `cargo bench -p morf --bench c1b_bench`

use std::alloc::{GlobalAlloc, Layout, System};
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

use morf::geometry::Point;
use morf::geometry::vector::{Cap, ColorStop, Draw, FillRule, Gradient, Paint, Path, StrokeStyle};
use morf::prelude::*;
use morf::{PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer};
use morf_gpu::compositor::LinearFramebuffer;
use morf_gpu::fill::{composite_arc_into_masked, composite_wedge_into_masked};

struct CountingAlloc;
static COUNTING: AtomicBool = AtomicBool::new(false);
static ALLOCS: AtomicUsize = AtomicUsize::new(0);

#[allow(unsafe_code)]
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if COUNTING.load(Relaxed) {
            ALLOCS.fetch_add(1, Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if COUNTING.load(Relaxed) {
            ALLOCS.fetch_add(1, Relaxed);
        }
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn measure_allocs<R>(f: impl FnOnce() -> R) -> (usize, R) {
    ALLOCS.store(0, Relaxed);
    COUNTING.store(true, Relaxed);
    let r = f();
    COUNTING.store(false, Relaxed);
    (ALLOCS.load(Relaxed), r)
}

fn build_plugin_scene(w: f32, h: f32, phase: f32, bg_shift: f32) -> ResolvedScene {
    let mut cmds = Vec::with_capacity(64);
    cmds.push(PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.04 + bg_shift, 0.042, 0.048, 1.0])),
        stroke: None,
    });
    // 16 cards + 16 circular arc knobs
    for i in 0..16 {
        let col_i = (i % 4) as f32;
        let row_i = (i / 4) as f32;
        let cw = (w - 220.0) / 4.0 - 10.0;
        let ch = (h - 32.0) / 4.0 - 10.0;
        let x = 16.0 + col_i * (cw + 10.0);
        let y = 16.0 + row_i * (ch + 10.0);
        cmds.push(PaintCmd::Quad {
            rect: Rect { x, y, w: cw, h: ch },
            radius: [6.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.08, 0.085, 0.095, 1.0])),
            stroke: Some(morf::geometry::Border::solid([0.22, 0.24, 0.28, 1.0], 1.0)),
        });
        let cx = x + cw * 0.5;
        let cy = y + ch * 0.5;
        let r = cw.min(ch) * 0.34;
        let v = if i < 4 {
            0.2 + 0.7 * ((phase + i as f32 * 0.31).sin() * 0.5 + 0.5)
        } else {
            0.65
        };
        let mut arc = Path::new();
        arc.arc(Point { x: cx, y: cy }, r, -2.35, 4.7 * v);
        cmds.push(PaintCmd::Draw(Draw::stroke(
            arc,
            Paint::Solid([0.25, 0.78, 0.98, 1.0]),
            StrokeStyle {
                width: 3.0,
                cap: Cap::Round,
                ..StrokeStyle::default()
            },
        )));
    }
    // 4 stroked polylines + 4 filled paths on the right panel
    let px0 = w - 190.0;
    for k in 0..4 {
        let py0 = 16.0 + k as f32 * ((h - 32.0) / 4.0);
        let ph = (h - 32.0) / 4.0 - 10.0;
        let mut pts = Vec::with_capacity(32);
        for s in 0..32 {
            let t = s as f32 / 31.0;
            let wave = ((t * core::f32::consts::TAU + if k == 0 { phase } else { 0.0 }).sin()
                * 0.35
                + 0.5)
                * ph;
            pts.push((
                Point {
                    x: px0 + t * 170.0,
                    y: py0 + wave,
                },
                2.0,
            ));
        }
        let mut fill_path = Path::new();
        fill_path.move_to(Point {
            x: px0,
            y: py0 + ph,
        });
        for (p, _) in &pts {
            fill_path.line_to(*p);
        }
        fill_path.line_to(Point {
            x: px0 + 170.0,
            y: py0 + ph,
        });
        fill_path.close();
        cmds.push(PaintCmd::Draw(Draw::Fill {
            path: fill_path,
            paint: Paint::Solid([0.15, 0.45, 0.75, 0.35]),
            rule: FillRule::NonZero,
        }));
        cmds.push(PaintCmd::Draw(Draw::Polyline {
            points: pts,
            paint: Paint::Solid([0.45, 0.88, 1.0, 1.0]),
            cap: Cap::Round,
        }));
    }
    // 2 backdrop blurs
    for b in 0..2 {
        cmds.push(PaintCmd::BackdropBlur {
            rect: Rect {
                x: 24.0 + b as f32 * 220.0,
                y: h - 76.0,
                w: 180.0,
                h: 52.0,
            },
            radius: [8.0; 4],
            blur_px: 6.0,
            tint: Color::from_rgba8(20, 24, 34, 96),
        });
    }
    // 4 gradient meters
    for m in 0..4 {
        let mx = w - 186.0 + m as f32 * 44.0;
        let fh = 24.0 + 40.0 * ((phase + m as f32 * 0.5).sin() * 0.5 + 0.5);
        cmds.push(PaintCmd::Quad {
            rect: Rect {
                x: mx,
                y: h - 16.0 - fh,
                w: 28.0,
                h: fh,
            },
            radius: [2.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Gradient(Gradient::Linear {
                start: Point { x: mx, y: h - 80.0 },
                end: Point { x: mx, y: h - 16.0 },
                stops: [
                    ColorStop {
                        offset: 0.0,
                        rgba: [0.95, 0.15, 0.2, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: [0.25, 0.88, 0.25, 1.0],
                    },
                ]
                .into(),
            })),
            stroke: None,
        });
    }
    let node_count = cmds.len();
    ResolvedScene {
        commands: cmds,
        node_count,
        keyed: Vec::new(),
        groups: Vec::new(),
    }
}

fn build_64_disjoint_scene(phase: f32) -> ResolvedScene {
    let mut cmds = Vec::with_capacity(65);
    cmds.push(PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 1920.0,
            h: 1080.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.05, 0.05, 0.06, 1.0])),
        stroke: None,
    });
    // 8x8 disjoint 12x12 rects spaced by 130px so every rect sits in a distinct non-adjacent tile.
    for row in 0..8 {
        for col in 0..8 {
            let idx = (row * 8 + col) as f32;
            cmds.push(PaintCmd::Quad {
                rect: Rect {
                    x: 16.0 + col as f32 * 130.0,
                    y: 16.0 + row as f32 * 130.0,
                    w: 12.0,
                    h: 12.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([
                    0.2 + 0.5 * ((phase + idx * 0.1).sin() * 0.5 + 0.5),
                    0.6,
                    0.9,
                    1.0,
                ])),
                stroke: None,
            });
        }
    }
    let node_count = cmds.len();
    ResolvedScene {
        commands: cmds,
        node_count,
        keyed: Vec::new(),
        groups: Vec::new(),
    }
}

/// Baseline O(n^3) reference matching pre-C1b `editor.rs::coalesce_damage_tiles`.
fn cubic_coalesce_reference(
    rects: &[Rect],
    max_tiles: usize,
    viewport_area: f32,
) -> Option<Vec<Rect>> {
    let area = |r: Rect| r.w.max(0.0) * r.h.max(0.0);
    let union = |a: Rect, b: Rect| {
        let x0 = a.x.min(b.x);
        let y0 = a.y.min(b.y);
        let x1 = (a.x + a.w.max(0.0)).max(b.x + b.w.max(0.0));
        let y1 = (a.y + a.h.max(0.0)).max(b.y + b.h.max(0.0));
        Rect {
            x: x0,
            y: y0,
            w: (x1 - x0).max(0.0),
            h: (y1 - y0).max(0.0),
        }
    };
    let overlap = |a: Rect, b: Rect| {
        a.x < b.x + b.w.max(0.0)
            && b.x < a.x + a.w.max(0.0)
            && a.y < b.y + b.h.max(0.0)
            && b.y < a.y + a.h.max(0.0)
    };
    let mut tiles = rects.to_vec();
    while tiles.len() > max_tiles {
        let mut best_pair = (0usize, 1usize);
        let mut best_bloat = f32::INFINITY;
        for i in 0..tiles.len() {
            let ai = area(tiles[i]);
            for j in (i + 1)..tiles.len() {
                let bloat = area(union(tiles[i], tiles[j])) - ai - area(tiles[j]);
                if bloat < best_bloat {
                    best_bloat = bloat;
                    best_pair = (i, j);
                }
            }
        }
        let (mut keep, drop_idx) = best_pair;
        tiles[keep] = union(tiles[keep], tiles[drop_idx]);
        tiles.remove(drop_idx);
        loop {
            let mut merged = false;
            let mut k = 0;
            while k < tiles.len() {
                if k != keep && overlap(tiles[keep], tiles[k]) {
                    tiles[keep] = union(tiles[keep], tiles[k]);
                    tiles.remove(k);
                    if k < keep {
                        keep -= 1;
                    }
                    merged = true;
                } else {
                    k += 1;
                }
            }
            if !merged {
                break;
            }
        }
    }
    let total: f32 = tiles.iter().copied().map(area).sum();
    if total > viewport_area * 0.55 {
        return None;
    }
    Some(tiles)
}

fn main() {
    let bench_mode = std::env::args().skip(1).any(|a| a == "--bench") && !cfg!(debug_assertions);
    println!(
        "\n=== PR-C1b BENCHMARK SUITE (cpus={}, tile_size={}, mode={}) ===",
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        morf_gpu::compositor::TileGrid::TILE_SIZE,
        if bench_mode { "bench" } else { "smoke" },
    );

    // 1. 64-rect damage extraction: cubic reference vs SoftwareRenderer::prepare_scaled
    let rects_64: Vec<Rect> = (0..64)
        .map(|i| Rect {
            x: 16.0 + (i % 8) as f32 * 130.0,
            y: 16.0 + (i / 8) as f32 * 130.0,
            w: 12.0,
            h: 12.0,
        })
        .collect();
    let iters_dmg = if bench_mode { 500 } else { 2 };
    let t0 = Instant::now();
    let mut cubic_len = 0;
    for _ in 0..iters_dmg {
        let out = cubic_coalesce_reference(black_box(&rects_64), 16, 1920.0 * 1080.0);
        cubic_len = black_box(out).map_or(0, |v| v.len());
    }
    let cubic_us = t0.elapsed().as_secs_f64() * 1e6 / iters_dmg as f64;
    println!("DMG | cubic_coalesce_64_rects            | {cubic_us:8.2} us/call | out={cubic_len}");

    let mut tg = morf_gpu::compositor::TileGrid::new(1920, 1080);
    let mut tg_out = Vec::with_capacity(16);
    let t0 = Instant::now();
    let mut tg_len = 0;
    for _ in 0..iters_dmg {
        tg.clear();
        for r in &rects_64 {
            tg.mark_rect([r.x as u32, r.y as u32, r.w as u32, r.h as u32]);
        }
        assert!(tg.extract_damage_rects(16, 0.55, &mut tg_out));
        tg_len = black_box(tg_out.len());
    }
    let tg_us = t0.elapsed().as_secs_f64() * 1e6 / iters_dmg as f64;
    println!("DMG | tilegrid_extract_64_rects          | {tg_us:8.2} us/call | out={tg_len}");

    let mut ren_dmg = SoftwareRenderer::new(1920, 1080);
    let s_a = build_64_disjoint_scene(0.1);
    let s_b = build_64_disjoint_scene(1.7);
    ren_dmg.prepare_scaled(&s_a, 1.0, 1920, 1080);
    let t0 = Instant::now();
    let mut prep_len = 0;
    for i in 0..iters_dmg {
        let s = if i % 2 == 0 { &s_b } else { &s_a };
        ren_dmg.prepare_scaled(s, 1.0, 1920, 1080);
        prep_len = ren_dmg.last_damage_rects().len();
    }
    let prep_us = t0.elapsed().as_secs_f64() * 1e6 / iters_dmg as f64;
    println!("DMG | renderer_prepare_64_disjoint       | {prep_us:8.2} us/call | out={prep_len}");

    // 2. sd_arc + sd_wedge rasterization micro-benchmark (16 knobs @ 2x DPI = 112px diameter)
    let mut fb_arc = LinearFramebuffer::new(1024, 512);
    let paint_arc = Paint::Solid([0.25, 0.78, 0.98, 1.0]);
    let iters_arc = if bench_mode { 60 } else { 1 };
    let t0 = Instant::now();
    for _ in 0..iters_arc {
        for i in 0..16 {
            let cx = 64.0 + (i % 8) as f32 * 120.0;
            let cy = 128.0 + (i / 8) as f32 * 240.0;
            composite_arc_into_masked(
                &mut fb_arc.pixels,
                1024,
                512,
                Point { x: cx, y: cy },
                52.0,
                -2.35,
                3.9,
                6.0,
                true,
                &paint_arc,
                None,
                &[],
            );
        }
    }
    let arc_us = t0.elapsed().as_secs_f64() * 1e6 / iters_arc as f64;
    black_box(fb_arc.pixels[0]);
    let t0 = Instant::now();
    for _ in 0..iters_arc {
        for i in 0..16 {
            let cx = 64.0 + (i % 8) as f32 * 120.0;
            let cy = 128.0 + (i / 8) as f32 * 240.0;
            composite_wedge_into_masked(
                &mut fb_arc.pixels,
                1024,
                512,
                Point { x: cx, y: cy },
                52.0,
                -2.35,
                3.9,
                &paint_arc,
                None,
                &[],
            );
        }
    }
    let wedge_us = t0.elapsed().as_secs_f64() * 1e6 / iters_arc as f64;
    black_box(fb_arc.pixels[0]);
    println!("ARC | 16x 2x-DPI circular arcs           | {arc_us:8.1} us/frame");
    println!("ARC | 16x 2x-DPI pie wedges              | {wedge_us:8.1} us/frame");

    // 3. 2x DPI resize & full-frame CPU fallback frame time + heap allocations
    let (sizes, cpu_scale) = if bench_mode {
        ([(960u32, 600u32), (1024, 640), (896, 560)], 2u32)
    } else {
        ([(320u32, 200u32), (352, 220), (288, 180)], 1u32)
    };
    let scenes_resize: Vec<(ResolvedScene, u32, u32)> = sizes
        .iter()
        .enumerate()
        .map(|(i, &(lw, lh))| {
            (
                build_plugin_scene(lw as f32, lh as f32, i as f32 * 0.4, 0.0),
                lw * cpu_scale,
                lh * cpu_scale,
            )
        })
        .collect();
    let mut ren = SoftwareRenderer::new(sizes[1].0 * cpu_scale, sizes[1].1 * cpu_scale);
    let mut pixmaps: Vec<Pixmap> = scenes_resize
        .iter()
        .map(|&(_, pw, ph)| Pixmap::new(pw, ph))
        .collect();
    // Warmup all 3 sizes
    for i in 0..3 {
        ren.render_scene_scaled(&scenes_resize[i].0, cpu_scale as f32, &mut pixmaps[i]);
    }
    let iters_resize = if bench_mode { 18 } else { 1 };
    let (resize_allocs, resize_ms) = {
        let t0 = Instant::now();
        let (allocs, _) = measure_allocs(|| {
            for k in 0..iters_resize {
                let idx = k % 3;
                ren.render_scene_scaled(&scenes_resize[idx].0, cpu_scale as f32, &mut pixmaps[idx]);
            }
        });
        (
            allocs,
            t0.elapsed().as_secs_f64() * 1000.0 / iters_resize as f64,
        )
    };
    let (min_w, min_h) = (sizes[0].0 * cpu_scale, sizes[0].1 * cpu_scale);
    let (max_w, max_h) = (sizes[1].0 * cpu_scale, sizes[1].1 * cpu_scale);
    println!(
        "CPU | {cpu_scale}x DPI resize ({min_w}x{min_h}..{max_w}x{max_h}) | {resize_ms:7.3} ms/frame | allocs={}/frame",
        resize_allocs / iters_resize
    );

    // Fixed full-frame repaint (background changes slightly each frame -> full repaint)
    let (fw, fh) = sizes[0];
    let full_a = build_plugin_scene(fw as f32, fh as f32, 0.2, 0.0);
    let full_b = build_plugin_scene(fw as f32, fh as f32, 0.9, 0.005);
    let mut pix_full = Pixmap::new(fw * cpu_scale, fh * cpu_scale);
    ren.render_scene_scaled(&full_a, cpu_scale as f32, &mut pix_full);
    let iters_full = if bench_mode { 20 } else { 1 };
    let (full_allocs, full_ms) = {
        let t0 = Instant::now();
        let (allocs, _) = measure_allocs(|| {
            for k in 0..iters_full {
                let sc = if k % 2 == 0 { &full_b } else { &full_a };
                ren.render_scene_scaled(sc, cpu_scale as f32, &mut pix_full);
            }
        });
        (
            allocs,
            t0.elapsed().as_secs_f64() * 1000.0 / iters_full as f64,
        )
    };
    println!(
        "CPU | {cpu_scale}x DPI full-frame ({min_w}x{min_h})        | {full_ms:7.3} ms/frame | allocs={}/frame",
        full_allocs / iters_full
    );

    // Fixed partial repaint (same background, animated knobs + polyline + meters)
    let part_a = build_plugin_scene(fw as f32, fh as f32, 0.2, 0.0);
    let part_b = build_plugin_scene(fw as f32, fh as f32, 0.9, 0.0);
    ren.render_scene_scaled(&part_a, cpu_scale as f32, &mut pix_full);
    let iters_part = if bench_mode { 20 } else { 1 };
    let (part_allocs, part_ms) = {
        let t0 = Instant::now();
        let (allocs, _) = measure_allocs(|| {
            for k in 0..iters_part {
                let sc = if k % 2 == 0 { &part_b } else { &part_a };
                ren.render_scene_scaled(sc, cpu_scale as f32, &mut pix_full);
            }
        });
        (
            allocs,
            t0.elapsed().as_secs_f64() * 1000.0 / iters_part as f64,
        )
    };
    println!(
        "CPU | {cpu_scale}x DPI partial ({min_w}x{min_h})           | {part_ms:7.3} ms/frame | allocs={}/frame",
        part_allocs / iters_part
    );

    // 4. Tile-size cache-footprint empirical comparison (32x32=16KiB vs 64x64=64KiB vs 128x128=256KiB)
    //    for tiled clear + SDF quad + sRGB present at 2x DPI (1920x1200).
    let (tw, th) = if bench_mode {
        (1920u32, 1200u32)
    } else {
        (256u32, 128u32)
    };
    let mut fb_tile = LinearFramebuffer::new(tw, th);
    let mut srgb_out = vec![0u8; (tw * th * 4) as usize];
    let iters_t = if bench_mode { 12 } else { 1 };
    for &ts in &[32u32, 64, 128] {
        let cols = tw.div_ceil(ts);
        let rows = th.div_ceil(ts);
        let tile_kib = (ts * ts * 16) / 1024;
        let t0 = Instant::now();
        for _ in 0..iters_t {
            for ty in 0..rows {
                let y = ty * ts;
                let h = ts.min(th - y);
                for tx in 0..cols {
                    let x = tx * ts;
                    let w = ts.min(tw - x);
                    let r = [x, y, w, h];
                    fb_tile.clear_rect_parallel(
                        r,
                        morf::theme::LinearRgba::new(0.04, 0.042, 0.048, 1.0),
                    );
                    fb_tile.write_srgb_rgba8_rect(r, true, &mut srgb_out);
                }
            }
        }
        let tile_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters_t as f64;
        println!(
            "TILE| tiled clear+srgb {ts:3}x{ts:<3} ({tile_kib:3} KiB) | {tile_ms:7.3} ms/frame | tiles={}",
            cols * rows
        );
    }
    let t0 = Instant::now();
    for _ in 0..iters_t {
        fb_tile.clear_parallel(morf::theme::LinearRgba::new(0.04, 0.042, 0.048, 1.0));
        fb_tile.write_srgb_rgba8(true, &mut srgb_out);
    }
    let band_ms = t0.elapsed().as_secs_f64() * 1000.0 / iters_t as f64;
    black_box(srgb_out[0]);
    println!("TILE| parallel row-band full-frame       | {band_ms:7.3} ms/frame");
}
