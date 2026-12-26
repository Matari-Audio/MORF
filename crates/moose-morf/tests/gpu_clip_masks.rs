//! Rounded, squircle, and arbitrary path clip masks on real Vulkan hardware vs the CPU `LinearFramebuffer`
//! oracle: verifies nested parent-linked clip chains across `quad.frag` (quads, paths, images) and `stroke.frag`
//! (vertex-extruded strokes), `Draw::ClipRounded` / `Draw::ClipPath`, and `El::radius().clip()` DSL emission.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use moose_morf::editor::GpuActiveBackend;
use morf::geometry::Point;
use morf::geometry::vector::{
    Cap, ColorStop, Draw, FillRule, Gradient, Join, Paint, Path, StrokeStyle,
};
use morf::gpu::compositor::{ClipMask, LinearFramebuffer};
use morf::gpu::{fill, mask_clip_rect};
use morf::prelude::*;
use morf::{Color, Input, Look, PaintCmd, Rect, ResolvedScene, Size, Ui};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, FrameDamage, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn vulkan() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: clip mask check skipped");
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

fn render_gpu(
    p: &mut GpuPresenter,
    enc: &mut GpuSceneEncoder,
    cmds: &[PaintCmd],
    s: f32,
    vp: [u32; 2],
) -> Vec<[f32; 4]> {
    enc.encode(
        &ResolvedScene {
            keyed: Vec::new(),
            groups: Vec::new(),
            node_count: 1,
            commands: cmds.to_vec(),
        },
        s,
        vp,
        None,
    );
    assert!(
        enc.is_complete(),
        "GPU encoder must handle all clip masks natively without fallback"
    );
    let mut scratch = Vec::new();
    let ups: Vec<AtlasUploadDesc<'_>> = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: vp,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    p.vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback")
}

fn intersect_geo(a: morf::geometry::Rect, b: morf::geometry::Rect) -> morf::geometry::Rect {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    morf::geometry::Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0.0),
        h: (y1 - y0).max(0.0),
    }
}

fn render_cpu(cmds: &[PaintCmd], s: f32, vp: [u32; 2]) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(vp[0], vp[1]);
    let mut stack: Vec<(morf::geometry::Rect, bool)> = Vec::new();
    for cmd in cmds {
        let cur = stack.last().map(|c| c.0);
        match cmd {
            PaintCmd::PushClip(r) => {
                let sr = morf::geometry::Rect {
                    x: r.x * s,
                    y: r.y * s,
                    w: r.w * s,
                    h: r.h * s,
                };
                let next = cur.map_or(sr, |c| intersect_geo(c, sr));
                stack.push((next, false));
                fb.set_clip_rect(Some(next));
            }
            PaintCmd::PushRoundedClip {
                rect,
                radius,
                squircle_n,
            } => {
                let raw = [rect.x * s, rect.y * s, rect.w * s, rect.h * s];
                let sr = mask_clip_rect(raw);
                let next = cur.map_or(sr, |c| intersect_geo(c, sr));
                stack.push((next, true));
                fb.set_clip_rect(Some(next));
                fb.push_clip_mask(ClipMask::rounded(raw, radius.map(|v| v * s), *squircle_n));
            }
            PaintCmd::PushPathClip { path, rule } => {
                let scaled = path.transform(s, s, 0.0, 0.0);
                let edges = fill::path_edges(&scaled);
                let sr = fill::edges_bounds(&edges).map_or(
                    morf::geometry::Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 0.0,
                        h: 0.0,
                    },
                    mask_clip_rect,
                );
                let next = cur.map_or(sr, |c| intersect_geo(c, sr));
                stack.push((next, true));
                fb.set_clip_rect(Some(next));
                fb.push_clip_mask(ClipMask::path(
                    &edges,
                    *rule,
                    [fb.width, fb.height],
                    Some(next),
                ));
            }
            PaintCmd::PopClip => {
                if let Some((_, had_mask)) = stack.pop()
                    && had_mask
                {
                    fb.pop_clip_mask();
                }
                fb.set_clip_rect(stack.last().map(|c| c.0));
            }
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill: fill_p,
                stroke,
            } => {
                let sr = [rect.x * s, rect.y * s, rect.w * s, rect.h * s];
                let sp = fill_p
                    .as_ref()
                    .map_or(Paint::Solid([0.0; 4]), |p| p.transform(s, s, 0.0, 0.0));
                let sb = stroke.as_ref().map(|b| b.transform(s, s, 0.0, 0.0));
                fb.composite_sdf_quad_paint(
                    sr,
                    radius.map(|v| v * s),
                    *squircle_n,
                    &sp,
                    sb.as_ref(),
                );
            }
            PaintCmd::Draw(d) => {
                let scaled = d.transform(s, s, 0.0, 0.0);
                fb.composite_draw_list(std::slice::from_ref(&scaled), fb.clip_rect);
            }
            _ => unreachable!("unexpected command in clip mask test"),
        }
    }
    fb
}

fn diamond_path(cx: f32, cy: f32, rx: f32, ry: f32) -> Path {
    let mut p = Path::new();
    p.move_to(Point { x: cx, y: cy - ry })
        .line_to(Point { x: cx + rx, y: cy })
        .line_to(Point { x: cx, y: cy + ry })
        .line_to(Point { x: cx - rx, y: cy })
        .close();
    p
}

fn donut_path(cx: f32, cy: f32, r_out: f32, r_in: f32) -> Path {
    let mut p = Path::new();
    // Both rings wound CW so EvenOdd punches a hole while NonZero would fill solid.
    p.circle(Point { x: cx, y: cy }, r_out);
    p.circle(Point { x: cx, y: cy }, r_in);
    p
}

fn compare(label: &str, gpu: &[[f32; 4]], cpu: &LinearFramebuffer, tol: f32) {
    assert_eq!(
        gpu.len(),
        cpu.pixels.len(),
        "{label}: buffer length mismatch"
    );
    let (mut max_err, mut worst) = (0.0f32, (0usize, [0.0; 4], [0.0; 4]));
    for (i, (&g, &c)) in gpu.iter().zip(&cpu.pixels).enumerate() {
        let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
        if e > max_err {
            max_err = e;
            worst = (i, g, c);
        }
    }
    let w = cpu.width as usize;
    assert!(
        max_err <= tol,
        "{label}: max_err={max_err:.5} > tol={tol:.5} at ({}, {}) gpu={:?} cpu={:?}",
        worst.0 % w,
        worst.0 / w,
        worst.1,
        worst.2,
    );
}

#[test]
fn clip_masks_match_cpu_on_vulkan() {
    let Some(mut p) = vulkan() else { return };
    let mut enc = GpuSceneEncoder::new();

    let grad = Paint::Gradient(Gradient::linear(
        Point { x: 0.0, y: 0.0 },
        Point { x: 160.0, y: 120.0 },
        vec![
            ColorStop {
                offset: 0.0,
                rgba: [0.95, 0.2, 0.15, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [0.1, 0.55, 0.95, 1.0],
            },
        ],
    ));
    let mut stroke_line = Path::new();
    stroke_line
        .move_to(Point { x: 6.0, y: 6.0 })
        .line_to(Point { x: 154.0, y: 114.0 })
        .line_to(Point { x: 154.0, y: 12.0 });
    let stroke_style = StrokeStyle {
        width: 8.0,
        cap: Cap::Round,
        join: Join::Round,
        miter_limit: 4.0,
        dash: Vec::new(),
        dash_offset: 0.0,
    };

    // 1. Asymmetric rounded clip + stroke.frag + quad.frag at 1x and 2x.
    let rounded_cmds = vec![
        PaintCmd::PushRoundedClip {
            rect: Rect {
                x: 12.0,
                y: 10.0,
                w: 136.0,
                h: 100.0,
            },
            radius: [24.0, 8.0, 28.0, 14.0],
            squircle_n: 2.0,
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 160.0,
                h: 120.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(grad.clone()),
            stroke: None,
        },
        PaintCmd::Draw(Draw::stroke(
            stroke_line.clone(),
            Paint::Solid([1.0, 0.9, 0.2, 0.9]),
            stroke_style.clone(),
        )),
        PaintCmd::PopClip,
    ];

    // 2. Squircle clip (n = 4.0) vs circular (verifies squircle_n actually shapes the clip).
    let squircle_cmds = vec![
        PaintCmd::PushRoundedClip {
            rect: Rect {
                x: 16.0,
                y: 14.0,
                w: 128.0,
                h: 92.0,
            },
            radius: [30.0; 4],
            squircle_n: 4.0,
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 160.0,
                h: 120.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.2, 0.85, 0.4, 1.0])),
            stroke: None,
        },
        PaintCmd::PopClip,
    ];

    // 3. EvenOdd donut path clip (hole in centre must stay transparent) clipping quad + stroke.
    let even_odd_cmds = vec![
        PaintCmd::PushPathClip {
            path: donut_path(80.0, 60.0, 48.0, 20.0),
            rule: FillRule::EvenOdd,
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 10.0,
                y: 10.0,
                w: 140.0,
                h: 100.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.85, 0.25, 0.7, 1.0])),
            stroke: None,
        },
        PaintCmd::Draw(Draw::stroke(
            stroke_line.clone(),
            Paint::Solid([0.95, 0.95, 0.95, 1.0]),
            stroke_style.clone(),
        )),
        PaintCmd::PopClip,
    ];

    // 4. Deep nested chain: Rect -> Rounded -> Diamond Path -> Inner Rect, plus post-pop unclipped quad.
    let nested_cmds = vec![
        PaintCmd::PushClip(Rect {
            x: 10.0,
            y: 8.0,
            w: 140.0,
            h: 104.0,
        }),
        PaintCmd::PushRoundedClip {
            rect: Rect {
                x: 18.0,
                y: 12.0,
                w: 124.0,
                h: 96.0,
            },
            radius: [26.0; 4],
            squircle_n: 3.0,
        },
        PaintCmd::PushPathClip {
            path: diamond_path(80.0, 60.0, 62.0, 46.0),
            rule: FillRule::NonZero,
        },
        PaintCmd::PushClip(Rect {
            x: 24.0,
            y: 16.0,
            w: 112.0,
            h: 88.0,
        }),
        PaintCmd::Quad {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 160.0,
                h: 120.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.15, 0.75, 0.9, 1.0])),
            stroke: None,
        },
        PaintCmd::PopClip,
        PaintCmd::PopClip,
        PaintCmd::PopClip,
        PaintCmd::PopClip,
        // After popping all clips, a corner pixel at (4, 4) must paint unclipped.
        PaintCmd::Quad {
            rect: Rect {
                x: 2.0,
                y: 2.0,
                w: 10.0,
                h: 10.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([1.0, 0.5, 0.1, 1.0])),
            stroke: None,
        },
    ];

    // 5. Draw::ClipRounded + Draw::ClipPath inside PaintCmd::Draw.
    let draw_clip_cmds = vec![PaintCmd::Draw(Draw::clip_rounded(
        morf::geometry::Rect {
            x: 14.0,
            y: 12.0,
            w: 132.0,
            h: 96.0,
        },
        [20.0, 12.0, 20.0, 12.0],
        2.0,
        vec![Draw::clip_path(
            diamond_path(80.0, 60.0, 60.0, 44.0),
            FillRule::NonZero,
            vec![Draw::fill(
                {
                    let mut r = Path::new();
                    r.rect(morf::geometry::Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 160.0,
                        h: 120.0,
                    });
                    r
                },
                Paint::Solid([0.9, 0.35, 0.2, 1.0]),
            )],
        )],
    ))];

    for &(s, vp) in &[(1.0f32, [160u32, 120u32]), (2.0f32, [320u32, 240u32])] {
        for (label, cmds) in [
            ("rounded+stroke", &rounded_cmds),
            ("squircle", &squircle_cmds),
            ("even_odd_donut", &even_odd_cmds),
            ("nested_chain", &nested_cmds),
            ("draw_clip_masks", &draw_clip_cmds),
            ("wave_clip_nonzero", &wave_clip_cmds(FillRule::NonZero).1),
            ("wave_clip_even_odd", &wave_clip_cmds(FillRule::EvenOdd).1),
        ] {
            let gpu = render_gpu(&mut p, &mut enc, cmds, s, vp);
            let cpu = render_cpu(cmds, s, vp);
            compare(&format!("{label}@{s}x"), &gpu, &cpu, 8e-3);
        }

        // Geometric assertions (non-circular oracle checks) at scale `s`.
        let w = vp[0] as usize;
        let px =
            |buf: &[[f32; 4]], lx: f32, ly: f32| buf[(ly * s) as usize * w + (lx * s) as usize];

        let g_round = render_gpu(&mut p, &mut enc, &rounded_cmds, s, vp);
        // Top-left corner (13, 11) is inside bounding rect (12..148, 10..110) but outside the 24px TL radius!
        assert!(
            px(&g_round, 13.0, 11.0)[3] < 1e-3,
            "rounded clip must cut off TL corner at {s}x"
        );
        assert!(
            px(&g_round, 80.0, 60.0)[3] > 0.99,
            "rounded clip centre must be opaque at {s}x"
        );

        let g_donut = render_gpu(&mut p, &mut enc, &even_odd_cmds, s, vp);
        assert!(
            px(&g_donut, 80.0, 60.0)[3] < 1e-3,
            "EvenOdd donut clip hole at centre must be transparent at {s}x"
        );
        assert!(
            px(&g_donut, 114.0, 60.0)[3] > 0.99,
            "EvenOdd donut clip ring must be opaque at {s}x"
        );

        let g_nested = render_gpu(&mut p, &mut enc, &nested_cmds, s, vp);
        assert!(
            px(&g_nested, 26.0, 18.0)[3] < 1e-3,
            "nested diamond clip must cut off corner inside inner rect at {s}x"
        );
        assert!(
            px(&g_nested, 80.0, 60.0)[3] > 0.99,
            "nested clip centre must be opaque at {s}x"
        );
        assert!(
            px(&g_nested, 5.0, 5.0)[3] > 0.99,
            "post-pop quad must draw unclipped at {s}x"
        );
    }

    // 6. DSL integration: `El::radius().clip()` emits `PushRoundedClip` and clips child corners on GPU & CPU.
    let mut ui = Ui::new(Look::default());
    let root = stack(vec![
        block(160.0, 120.0).fill(Color::from_rgba8(240, 80, 40, 255)),
    ])
    .size(120.0, 80.0)
    .radius(24.0)
    .clip();
    let frame = ui
        .frame(root, Some(Size::new(160.0, 120.0)), Input::default(), 0.0)
        .expect("frame");
    assert!(
        frame
            .scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::PushRoundedClip { .. })),
        "El::radius().clip() must emit PaintCmd::PushRoundedClip",
    );
    let gpu_dsl = render_gpu(&mut p, &mut enc, &frame.scene.commands, 2.0, [320, 240]);
    let cpu_dsl = render_cpu(&frame.scene.commands, 2.0, [320, 240]);
    compare("dsl_rounded_clip@2x", &gpu_dsl, &cpu_dsl, 8e-3);
    // Corner (2, 2) logical -> (4, 4) device px is inside (0..120, 0..80) rect but outside r=24 corner.
    assert!(
        gpu_dsl[4 * 320 + 4][3] < 1e-3,
        "DSL .radius(24).clip() must clip overflowing child corner"
    );
    assert!(
        gpu_dsl[80 * 320 + 120][3] > 0.99,
        "DSL .radius(24).clip() interior must remain opaque"
    );
}

/// A waveform outline clip (many edges, so the encoder splits it into cells) over bands, a stroke and a quad.
fn wave_clip_cmds(rule: FillRule) -> (Path, Vec<PaintCmd>) {
    let edge = |i: usize| {
        let x = 4.0 + i as f32 * 0.5;
        let v = (-x / 90.0).exp() * (x * 0.33).sin();
        (x, 60.0 - 50.0 * v.max(0.02), 60.0 - 50.0 * v.min(-0.02))
    };
    let mut outline = Path::new();
    outline.move_to(Point {
        x: edge(0).0,
        y: edge(0).1,
    });
    for i in 1..=300 {
        outline.line_to(Point {
            x: edge(i).0,
            y: edge(i).1,
        });
    }
    for i in (0..=300).rev() {
        outline.line_to(Point {
            x: edge(i).0,
            y: edge(i).2,
        });
    }
    outline.close();
    let mut crest = Path::new();
    crest.move_to(Point {
        x: edge(0).0,
        y: edge(0).1,
    });
    for i in 1..=300 {
        crest.line_to(Point {
            x: edge(i).0,
            y: edge(i).1,
        });
    }
    let band = |y: f32, h: f32| {
        let mut r = Path::new();
        r.rect(morf::geometry::Rect {
            x: 0.0,
            y,
            w: 160.0,
            h,
        });
        r
    };
    let mut ops: Vec<Draw> = (0..6)
        .map(|i| {
            let half = 10.0 * (6 - i) as f32;
            Draw::fill(
                band(60.0 - half, 2.0 * half),
                Paint::Solid([0.9, 0.5, 0.2, 0.25]),
            )
        })
        .collect();
    ops.push(Draw::stroke(
        crest,
        Paint::Solid([0.2, 0.7, 0.95, 0.5]),
        StrokeStyle {
            width: 6.0,
            cap: Cap::Butt,
            join: Join::Round,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        },
    ));
    let commands = vec![PaintCmd::Draw(Draw::clip_rounded(
        morf::geometry::Rect {
            x: 9.0,
            y: 7.0,
            w: 140.0,
            h: 104.0,
        },
        [18.0; 4],
        2.0,
        vec![Draw::clip_path(outline.clone(), rule, ops)],
    ))];
    (outline, commands)
}

#[test]
fn many_edge_path_clip_stays_cheap_per_pixel() {
    let (outline, commands) = wave_clip_cmds(FillRule::NonZero);
    let mut enc = GpuSceneEncoder::new();
    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 1,
        commands,
    };
    enc.encode(&scene, 1.0, [160, 120], None);
    let edges = fill::path_edges(&outline).len() as f32;
    // Work the clip shader does: covered pixels times the edges their primitive's clip holds.
    let (mut work, mut whole) = (0.0f32, 0.0f32);
    for p in enc.prims() {
        let area = p.rect_px[2] * p.rect_px[3];
        let clip = enc.styles()[(p.clip_id & 0x0fff_ffff) as usize - 1];
        work += area
            * if clip.specular_linear[0] > 1.5 {
                clip.border_linear[1]
            } else {
                0.0
            };
        whole += area * edges;
    }
    assert!(
        work > 0.0 && work * 3.0 < whole,
        "clip work {work} of {whole} with every edge"
    );
}
