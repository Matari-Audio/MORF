//! Wave 18 empirical benchmark suite (`cargo bench --profile perf -p morf --bench wave18_bench`).

use std::sync::Arc;
use std::time::Instant;

use morf::font::FontFace;
use morf::geometry::Point;
use morf::prelude::*;
use morf::raw::*;
use morf::{PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer};

fn load_dejavu() -> Option<Arc<FontFace>> {
    for path in [
        "/usr/share/fonts/TTF/DejaVuSans.ttf",
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
    ] {
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(face) = FontFace::from_bytes(&bytes)
        {
            return Some(Arc::new(face));
        }
    }
    None
}

fn relay_scene(
    w: f32,
    h: f32,
    step: f32,
    grad: bool,
    tall_meters: bool,
    font: Option<&Arc<FontFace>>,
) -> ResolvedScene {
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
        fill: Some(Paint::Solid([0.04, 0.042, 0.048, 1.0])),
        stroke: None,
    });
    // 40 static cards/controls/labels matching ~49-node RELAY structure
    for i in 0..20 {
        let col_i = (i % 5) as f32;
        let row_i = (i / 5) as f32;
        let x = 12.0 + col_i * ((w - 180.0) / 5.0);
        let y = 12.0 + row_i * ((h - 24.0) / 4.0);
        let cw = ((w - 180.0) / 5.0 - 8.0).max(24.0);
        let ch = ((h - 24.0) / 4.0 - 8.0).max(18.0);
        cmds.push(PaintCmd::Quad {
            rect: Rect { x, y, w: cw, h: ch },
            radius: [4.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.08, 0.085, 0.095, 1.0])),
            stroke: Some(morf::geometry::Border::solid(
                Color::oklch(0.32, 0.01, 260.0).to_linear_rgba().to_array(),
                1.0,
            )),
        });
        cmds.push(PaintCmd::Text {
            rect: Rect {
                x: x + 6.0,
                y: y + 4.0,
                w: cw - 12.0,
                h: 16.0,
            },
            text: format!("CTRL-{i:02}").into(),
            size_px: 12.0,
            color: Color::oklch(0.88, 0.01, 260.0),
            font: font.cloned(),
            weight: 400,
            axes: vec![],
            features: vec![],
            align: TextAlign::Start,
            max_lines: Some(1),
            wrap: false,
        });
    }
    // 4 dynamic meters on the right
    let mh = if tall_meters {
        (h - 40.0).min(900.0)
    } else {
        (h - 24.0).max(40.0)
    };
    for m in 0..4 {
        let mx = w - 140.0 + m as f32 * 32.0;
        let frac = 0.25 + 0.65 * ((step + m as f32 * 0.21).sin() * 0.5 + 0.5);
        let fh = (mh * frac).max(6.0);
        let fy = 20.0 + (mh - fh);
        let fill = if grad {
            Paint::Gradient(Gradient::Linear {
                start: Point { x: mx, y: 20.0 },
                end: Point {
                    x: mx,
                    y: 20.0 + mh,
                },
                stops: [
                    ColorStop {
                        offset: 0.0,
                        rgba: [0.95, 0.12, 0.18, 1.0],
                    },
                    ColorStop {
                        offset: 0.2,
                        rgba: [0.98, 0.78, 0.08, 1.0],
                    },
                    ColorStop {
                        offset: 0.4,
                        rgba: [0.55, 0.96, 0.08, 1.0],
                    },
                    ColorStop {
                        offset: 1.0,
                        rgba: [0.25, 0.85, 0.12, 1.0],
                    },
                ]
                .into(),
            })
        } else {
            Paint::Solid([0.45, 0.92, 0.15, 1.0])
        };
        cmds.push(PaintCmd::Quad {
            rect: Rect {
                x: mx,
                y: fy,
                w: 20.0,
                h: fh,
            },
            radius: [2.0; 4],
            squircle_n: 2.0,
            fill: Some(fill),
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

#[expect(
    clippy::too_many_arguments,
    reason = "bench matrix axes stay explicit at each call site"
)]
fn bench_relay(
    label: &str,
    w: u32,
    h: u32,
    scale: f32,
    grad: bool,
    static_mode: bool,
    tall_meters: bool,
    font: Option<&Arc<FontFace>>,
    bench_mode: bool,
) {
    let pw = (w as f32 * scale).round() as u32;
    let ph = (h as f32 * scale).round() as u32;
    let (mut r, mut pix) = (SoftwareRenderer::new(pw, ph), Pixmap::new(pw, ph));
    let s0 = relay_scene(w as f32, h as f32, 0.0, grad, tall_meters, font);
    r.render_scene_scaled(&s0, scale, &mut pix); // warm up + static prefix
    let iters = if !bench_mode {
        1
    } else if pw * ph >= 1920 * 1080 && !static_mode {
        25
    } else {
        80
    };
    let t0 = Instant::now();
    let mut dmg_count = 0usize;
    for i in 0..iters {
        let step = if static_mode {
            0.0
        } else {
            (i + 1) as f32 * 0.13
        };
        let sc = if static_mode {
            s0.clone()
        } else {
            relay_scene(w as f32, h as f32, step, grad, tall_meters, font)
        };
        r.render_scene_scaled(&sc, scale, &mut pix);
        dmg_count = r.last_damage_rects().len();
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / iters as f64;
    println!("BENCH | {label:38} | {ms:7.3} ms/frame | dmg={dmg_count}");
}

fn main() {
    let bench_mode = std::env::args().skip(1).any(|a| a == "--bench") && !cfg!(debug_assertions);
    let font = load_dejavu();
    println!(
        "\n=== WAVE 18 BENCHMARK SUITE (cpus={}, mode={}) ===",
        std::thread::available_parallelism().map_or(1, |n| n.get()),
        if bench_mode { "bench" } else { "smoke" }
    );
    bench_relay(
        "440x156 @ 1x solid (active)",
        440,
        156,
        1.0,
        false,
        false,
        false,
        font.as_ref(),
        bench_mode,
    );
    bench_relay(
        "440x156 @ 1x grad  (active)",
        440,
        156,
        1.0,
        true,
        false,
        false,
        font.as_ref(),
        bench_mode,
    );
    if bench_mode {
        bench_relay(
            "880x312 @ 2x solid (active)",
            440,
            156,
            2.0,
            false,
            false,
            false,
            font.as_ref(),
            bench_mode,
        );
        bench_relay(
            "880x312 @ 2x grad  (active)",
            440,
            156,
            2.0,
            true,
            false,
            false,
            font.as_ref(),
            bench_mode,
        );
        bench_relay(
            "1920x1080 @ 1x solid (static)",
            1920,
            1080,
            1.0,
            false,
            true,
            true,
            font.as_ref(),
            bench_mode,
        );
        bench_relay(
            "1920x1080 @ 1x solid (active 900px)",
            1920,
            1080,
            1.0,
            false,
            false,
            true,
            font.as_ref(),
            bench_mode,
        );
        bench_relay(
            "1920x1080 @ 1x grad  (active 900px)",
            1920,
            1080,
            1.0,
            true,
            false,
            true,
            font.as_ref(),
            bench_mode,
        );
    }

    if let Some(face) = font {
        // 1,080 glyphs on 1280x720 (30 lines x 36 chars = 1,080 glyphs) in bench mode;
        // compact 320x120 / 4-line slice in smoke mode so `cargo test --benches` finishes in <1s.
        let (gw, gh, row_count) = if bench_mode {
            (1280u32, 720u32, 30usize)
        } else {
            (320u32, 120u32, 4usize)
        };
        let lines: Vec<String> = (0..row_count)
            .map(|row| format!("Track {row:02}: Cutoff 4.28kHz Res 62% -12.4dB"))
            .collect();
        let make_glyph_scene = |tint_shift: f32| {
            let mut cmds = Vec::with_capacity(row_count + 1);
            cmds.push(PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: gw as f32,
                    h: gh as f32,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.04 + tint_shift, 0.042, 0.048, 1.0])),
                stroke: None,
            });
            for (row, line) in lines.iter().enumerate() {
                cmds.push(PaintCmd::Text {
                    rect: Rect {
                        x: 16.0,
                        y: 12.0 + row as f32 * 23.0,
                        w: (gw - 32) as f32,
                        h: 20.0,
                    },
                    text: line.as_str().into(),
                    size_px: 15.0,
                    color: Color::oklch(0.92, 0.01, 260.0),
                    font: Some(Arc::clone(&face)),
                    weight: 400,
                    axes: vec![],
                    features: vec![],
                    align: TextAlign::Start,
                    max_lines: Some(1),
                    wrap: false,
                });
            }
            ResolvedScene {
                keyed: Vec::new(),
                node_count: cmds.len(),
                commands: cmds,
                groups: Vec::new(),
            }
        };
        let (mut r, mut pix) = (SoftwareRenderer::new(gw, gh), Pixmap::new(gw, gh));
        let sc0 = make_glyph_scene(0.0);
        let t_cold = Instant::now();
        r.render_scene_scaled(&sc0, 1.0, &mut pix);
        let cold_ms = t_cold.elapsed().as_secs_f64() * 1000.0;

        let iters = if bench_mode { 40 } else { 1 };
        let t_warm = Instant::now();
        for i in 0..iters {
            // Tiny background tint shift forces full clear + glyphs + sRGB convert
            let sc = make_glyph_scene((i % 2) as f32 * 0.0001);
            r.render_scene_scaled(&sc, 1.0, &mut pix);
        }
        let warm_ms = t_warm.elapsed().as_secs_f64() * 1000.0 / iters as f64;
        let glyph_label = format!("{} rows ({gw}x{gh}, DejaVuSans)", row_count);
        println!("BENCH | {glyph_label:38} | {cold_ms:7.3} ms cold | {warm_ms:7.3} ms warm",);

        // Micro-breakdown of LinearFramebuffer phases
        let mut fb = morf::gpu::LinearFramebuffer::new(gw, gh);
        let mut out = vec![0u8; (gw * gh * 4) as usize];
        let clear_c = morf::theme::LinearRgba::new(0.04, 0.042, 0.048, 1.0);
        let n = if bench_mode { 50 } else { 1 };
        let t1 = Instant::now();
        for _ in 0..n {
            fb.clear_parallel(clear_c);
        }
        let clear_ms = t1.elapsed().as_secs_f64() * 1000.0 / n as f64;
        let t2 = Instant::now();
        for _ in 0..n {
            fb.write_srgb_rgba8(true, &mut out);
        }
        let srgb_dither_ms = t2.elapsed().as_secs_f64() * 1000.0 / n as f64;
        let t3 = Instant::now();
        for _ in 0..n {
            fb.write_srgb_rgba8(false, &mut out);
        }
        let srgb_nodither_ms = t3.elapsed().as_secs_f64() * 1000.0 / n as f64;
        // Also time a large solid quad (like the background quad)
        let t4 = Instant::now();
        for _ in 0..n {
            fb.composite_sdf_quad_ex(
                [0.0, 0.0, gw as f32, gh as f32],
                [0.0; 4],
                2.0,
                clear_c,
                None,
            );
        }
        let bg_quad_ms = t4.elapsed().as_secs_f64() * 1000.0 / n as f64;
        println!(
            "MICRO | clear_parallel={clear_ms:.3} ms | bg_quad={bg_quad_ms:.3} ms | srgb(dither)={srgb_dither_ms:.3} ms | srgb(plain)={srgb_nodither_ms:.3} ms"
        );
    }
}
