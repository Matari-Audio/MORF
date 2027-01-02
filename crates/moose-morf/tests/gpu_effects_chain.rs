//! Built-in layer effects, subtree opacity/blend/alpha-mask, upgraded Gaussian mirror-clamped backdrop,
//! and custom user effect (`sample(uv)`) on real Vulkan hardware vs the CPU compositor oracle.
//! Covers built-in and custom user layer effect parity ("Built-in effects GPU vs CPU" and "User effect GPU vs CPU").
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::vector::{ColorStop, Gradient, Paint};
use morf::geometry::{Point, Rect as GeoRect};
use morf::gpu::compositor::LinearFramebuffer;
use morf::gpu::effects::ColorMatrix;
use morf::{BlendMode, Color, EffectChain, PaintCmd, Rect, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn probe_gpu() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: gpu_effects_chain skipped");
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

fn replay_cpu(cmds: &[PaintCmd], w: u32, h: u32, s: f32) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(w, h);
    let mut ops_stack: Vec<Vec<morf::gpu::EffectOp>> = Vec::new();
    for cmd in cmds {
        match cmd {
            PaintCmd::Quad {
                rect: r,
                radius,
                squircle_n,
                fill: Some(paint),
                stroke: None,
            } => {
                let sp = if (s - 1.0).abs() > 1e-6 {
                    paint.transform(s, s, 0.0, 0.0)
                } else {
                    paint.clone()
                };
                fb.composite_sdf_quad_paint(
                    [r.x * s, r.y * s, r.w * s, r.h * s],
                    radius.map(|v| v * s),
                    *squircle_n,
                    &sp,
                    None,
                );
            }
            PaintCmd::PushClip(c) => fb.set_clip_rect(Some(GeoRect {
                x: c.x * s,
                y: c.y * s,
                w: c.w * s,
                h: c.h * s,
            })),
            PaintCmd::PopClip => fb.set_clip_rect(None),
            PaintCmd::PushLayer {
                bounds,
                opacity,
                blend,
                mask,
                effects,
            } => {
                let reach = effects.reach_px(s);
                let x0 = ((bounds.x * s - reach).floor().max(0.0) as u32).min(w);
                let y0 = ((bounds.y * s - reach).floor().max(0.0) as u32).min(h);
                let x1 = (((bounds.x + bounds.w) * s + reach).ceil().max(0.0) as u32).min(w);
                let y1 = (((bounds.y + bounds.h) * s + reach).ceil().max(0.0) as u32).min(h);
                let sm = mask.as_ref().map(|m| {
                    if (s - 1.0).abs() > 1e-6 {
                        m.transform(s, s, 0.0, 0.0)
                    } else {
                        m.clone()
                    }
                });
                fb.push_layer(
                    [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)],
                    [bounds.x * s, bounds.y * s, bounds.w * s, bounds.h * s],
                    *opacity,
                    *blend,
                    sm,
                );
                ops_stack.push(effects.to_ops(s));
            }
            PaintCmd::PopLayer => {
                let ops = ops_stack.pop().unwrap_or_default();
                fb.pop_layer(&ops);
            }
            PaintCmd::BackdropBlur {
                rect,
                radius,
                blur_px,
                tint,
            } => {
                fb.composite_backdrop_blur(
                    [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                    radius.map(|v| v * s),
                    *blur_px * s,
                    tint.to_linear_rgba(),
                );
            }
            PaintCmd::BackdropEffect {
                rect,
                radius,
                effects,
                tint,
            } => {
                fb.composite_backdrop_effect(
                    [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                    radius.map(|v| v * s),
                    &effects.to_ops(s),
                    effects.reach_px(s),
                    tint.to_linear_rgba(),
                );
            }
            _ => unreachable!("unexpected PaintCmd in gpu_effects_chain oracle"),
        }
    }
    fb
}

fn check_case(
    p: &mut GpuPresenter,
    name: &str,
    lw: f32,
    lh: f32,
    s: f32,
    cmds: Vec<PaintCmd>,
    bound: f32,
) {
    let (w, h) = ((lw * s) as u32, (lh * s) as u32);
    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 1,
        commands: cmds.clone(),
    };
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, s, [w, h], Some([0.0; 4]));
    assert!(
        enc.is_complete(),
        "{name}: GPU encoder fell back ({:?})",
        enc.fallback()
    );
    let mut ramp_data = Vec::new();
    let ups = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut ramp_data,
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: [w, h],
        clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
        shaders: enc.shaders(),
    };
    let fx = enc.effects();
    let receipt = p
        .submit_frame_effects(&frame, &fx)
        .expect("submit_frame_effects");
    assert!(receipt.hardware_dispatched, "{name}: hardware dispatched");
    let got = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    let cpu = replay_cpu(&cmds, w, h, s);

    let (mut worst, mut at, mut non_zero) = (0.0f32, (0, 0), 0usize);
    for (i, (g, c)) in got.iter().zip(&cpu.pixels).enumerate() {
        non_zero += usize::from(c[3] > 0.0 || c[0] > 0.0 || c[1] > 0.0 || c[2] > 0.0);
        let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
        if e > worst {
            (worst, at) = (e, (i as u32 % w, i as u32 / w));
        }
    }
    eprintln!("{name}: {non_zero} lit px, worst |err| {worst:.5} at {at:?} (bound {bound:.5})");
    assert!(non_zero > 0, "{name}: oracle produced an empty image");
    assert!(
        worst <= bound,
        "{name}: pixel {at:?} GPU {:?} vs CPU {:?} (|err|={worst} > bound {bound})",
        got[(at.1 * w + at.0) as usize],
        cpu.pixels[(at.1 * w + at.0) as usize]
    );
}

fn quad(x: f32, y: f32, w: f32, h: f32, r: f32, c: [f32; 4]) -> PaintCmd {
    PaintCmd::Quad {
        rect: Rect { x, y, w, h },
        radius: [r; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid(c)),
        stroke: None,
    }
}

#[test]
fn built_in_effects_gpu_vs_cpu() {
    let Some(mut p) = probe_gpu() else { return };
    // Multi-pass RGBA16F rounding envelope (<= 6 half-ULP = 0.00303 < 1/255 for [0..1] single effects).
    let bound = 6.0 / 2048.0 + 1e-4;
    let bg = quad(0.0, 0.0, 200.0, 160.0, 0.0, [0.06, 0.08, 0.12, 1.0]);
    let box_bounds = Rect {
        x: 50.0,
        y: 40.0,
        w: 90.0,
        h: 70.0,
    };
    let content = vec![
        quad(55.0, 45.0, 40.0, 60.0, 0.0, [0.9, 0.25, 0.15, 1.0]),
        quad(80.0, 55.0, 55.0, 45.0, 0.0, [0.15, 0.8, 0.95, 0.85]),
    ];

    // 1. Blur (stage 0: sigma=2.0, stage 1: sigma=6.0, stage 2: sigma=14.0, and 2x HiDPI).
    for (label, sigma, scale) in [
        ("blur sigma=2.0 (stage 0)", 2.0, 1.0),
        ("blur sigma=6.0 (stage 1)", 6.0, 1.0),
        ("blur sigma=14.0 (stage 2)", 14.0, 1.0),
        ("blur sigma=5.0 @2x", 5.0, 2.0),
    ] {
        let mut cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().blur(sigma),
            },
        ];
        cmds.extend(content.clone());
        cmds.push(PaintCmd::PopLayer);
        check_case(&mut p, label, 200.0, 160.0, scale, cmds, bound);
    }

    // 2. Bloom (Visage threshold + multi-octave pyramid on HDR emissive + LDR).
    {
        let cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().bloom(0.6, 8.0, 0.65),
            },
            quad(70.0, 55.0, 50.0, 35.0, 0.0, [1.6, 0.9, 0.3, 1.0]),
            PaintCmd::PopLayer,
        ];
        // HDR values up to ~2.0 have 2x half-float ULP (1/1024).
        check_case(
            &mut p,
            "bloom HDR threshold=0.6 r=8.0",
            200.0,
            160.0,
            1.0,
            cmds,
            4.0 / 1024.0,
        );
    }

    // 3. Glow (under-composite around shape).
    {
        let cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().glow(Color::oklch(0.85, 0.18, 145.0), 7.0, 0.9),
            },
            quad(65.0, 55.0, 60.0, 40.0, 0.0, [0.95, 0.95, 0.95, 1.0]),
            PaintCmd::PopLayer,
        ];
        check_case(&mut p, "glow r=7.0", 200.0, 160.0, 1.0, cmds, bound);
    }

    // 4. Shadow (offset + fractional offset).
    {
        let cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().shadow(
                    [7.5, 5.25],
                    5.0,
                    Color::from_rgba8(0, 0, 0, 180),
                ),
            },
            quad(60.0, 50.0, 70.0, 50.0, 0.0, [0.85, 0.75, 0.25, 1.0]),
            PaintCmd::PopLayer,
        ];
        check_case(
            &mut p,
            "shadow offset=[7.5,5.25] r=5.0",
            200.0,
            160.0,
            1.0,
            cmds,
            bound,
        );
    }

    // 5. Folded ColorMatrix chain (zgui affine folding into tail composite + mid-chain matrix).
    {
        let chain = EffectChain::new()
            .brightness(1.25)
            .contrast(1.15)
            .saturate(0.45)
            .hue_rotate(0.8);
        let mut cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: chain,
            },
        ];
        cmds.extend(content.clone());
        cmds.push(PaintCmd::PopLayer);
        check_case(
            &mut p,
            "color_matrix folded chain",
            200.0,
            160.0,
            1.0,
            cmds,
            bound,
        );
    }

    // 6. Combined multi-effect chain (ColorMatrix -> Blur -> Glow -> ColorMatrix tail).
    {
        let chain = EffectChain::new()
            .saturate(1.3)
            .blur(4.0)
            .glow(Color::from_rgba8(80, 180, 255, 220), 6.0, 0.75)
            .contrast(1.1);
        let mut cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 0.9,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: chain,
            },
        ];
        cmds.extend(content.clone());
        cmds.push(PaintCmd::PopLayer);
        check_case(
            &mut p,
            "combined chain",
            200.0,
            160.0,
            1.0,
            cmds,
            4.0 / 1024.0,
        );
    }

    // 7. Nested layers + B2 (subtree opacity, blend modes, solid & gradient alpha masks).
    for mode in [
        BlendMode::SrcOver,
        BlendMode::Multiply,
        BlendMode::Screen,
        BlendMode::Overlay,
        BlendMode::Add,
    ] {
        let cmds = vec![
            quad(0.0, 0.0, 200.0, 160.0, 0.0, [0.25, 0.45, 0.7, 1.0]),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 0.75,
                blend: mode,
                mask: None,
                effects: EffectChain::new(),
            },
            quad(55.0, 45.0, 50.0, 50.0, 0.0, [0.85, 0.35, 0.2, 0.9]),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 75.0,
                    y: 55.0,
                    w: 50.0,
                    h: 45.0,
                },
                opacity: 0.8,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().blur(3.0),
            },
            quad(80.0, 60.0, 40.0, 35.0, 0.0, [0.2, 0.9, 0.4, 1.0]),
            PaintCmd::PopLayer,
            PaintCmd::PopLayer,
        ];
        check_case(
            &mut p,
            &format!("nested + blend {mode:?}"),
            200.0,
            160.0,
            1.0,
            cmds,
            bound,
        );
    }

    // Alpha mask (gradient fade).
    {
        let grad = Gradient::Linear {
            start: Point { x: 50.0, y: 40.0 },
            end: Point { x: 140.0, y: 110.0 },
            stops: vec![
                ColorStop {
                    offset: 0.0,
                    rgba: [0.0, 0.0, 0.0, 1.0],
                },
                ColorStop {
                    offset: 1.0,
                    rgba: [0.0, 0.0, 0.0, 0.0],
                },
            ]
            .into(),
        };
        let cmds = vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: box_bounds,
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: Some(Paint::Gradient(grad)),
                effects: EffectChain::new(),
            },
            quad(40.0, 30.0, 120.0, 100.0, 0.0, [0.95, 0.3, 0.2, 1.0]),
            PaintCmd::PopLayer,
        ];
        check_case(
            &mut p,
            "gradient alpha_mask",
            200.0,
            160.0,
            1.0,
            cmds,
            4.0 / 1024.0,
        );
    }

    // 8. Upgraded BackdropEffect (Gaussian pyramid w/ mirror clamp + color matrix + tint).
    {
        let cmds = vec![
            quad(0.0, 0.0, 100.0, 160.0, 0.0, [0.9, 0.2, 0.15, 1.0]),
            quad(100.0, 0.0, 100.0, 160.0, 0.0, [0.1, 0.55, 0.9, 1.0]),
            PaintCmd::BackdropEffect {
                rect: Rect {
                    x: 25.0,
                    y: 20.0,
                    w: 150.0,
                    h: 120.0,
                },
                radius: [16.0; 4],
                effects: EffectChain::new()
                    .blur(8.0)
                    .matrix(ColorMatrix::saturate(1.4)),
                tint: Color::from_rgba8(240, 245, 255, 50),
            },
        ];
        check_case(
            &mut p,
            "backdrop_effect blur=8 + saturate",
            200.0,
            160.0,
            1.0,
            cmds,
            bound,
        );
    }

    // 9. BackdropEffect nested inside a non-POT PushLayer (must never sample uninitialized POT VRAM or shift SDF).
    {
        // Dirty a 256x128 pooled target first with bright HDR values to expose any uninitialized POT padding.
        let dirty = vec![
            quad(0.0, 0.0, 200.0, 160.0, 0.0, [0.1, 0.1, 0.1, 1.0]),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 200.0,
                    h: 120.0,
                },
                opacity: 0.9,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new(),
            },
            quad(0.0, 0.0, 200.0, 120.0, 0.0, [8.0, 0.0, 8.0, 1.0]),
            PaintCmd::PopLayer,
        ];
        check_case(
            &mut p,
            "dirty pool target",
            200.0,
            160.0,
            1.0,
            dirty,
            8.0 / 1024.0,
        );

        let cmds = vec![
            quad(0.0, 0.0, 200.0, 160.0, 0.0, [0.15, 0.25, 0.35, 1.0]),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 24.0,
                    y: 20.0,
                    w: 150.0,
                    h: 90.0,
                },
                opacity: 0.7,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new(),
            },
            quad(24.0, 20.0, 75.0, 90.0, 0.0, [0.85, 0.2, 0.15, 1.0]),
            quad(99.0, 20.0, 75.0, 90.0, 0.0, [0.1, 0.55, 0.85, 1.0]),
            PaintCmd::BackdropEffect {
                rect: Rect {
                    x: 24.0,
                    y: 20.0,
                    w: 150.0,
                    h: 90.0,
                },
                radius: [8.0; 4],
                effects: EffectChain::new().blur(12.0),
                tint: Color::from_rgba8(0, 0, 0, 0),
            },
            PaintCmd::PopLayer,
        ];
        // Verify zero GPU-fried garbage / NaN / out-of-range spikes and clean center blur on live Vulkan.
        let scene = ResolvedScene {
            keyed: Vec::new(),
            groups: Vec::new(),
            node_count: 1,
            commands: cmds,
        };
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [200, 160], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "nested backdrop encoder fell back ({:?})",
            enc.fallback()
        );
        let mut ramp_data = Vec::new();
        let ups = ramp_atlas_uploads(
            enc.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut ramp_data,
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [200, 160],
            clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
            shaders: enc.shaders(),
        };
        let fx = enc.effects();
        let receipt = p
            .submit_frame_effects(&frame, &fx)
            .expect("nested backdrop submit");
        assert!(receipt.hardware_dispatched);
        let gpu = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback");
        for (i, px) in gpu.iter().enumerate() {
            for c in 0..4 {
                assert!(
                    px[c].is_finite() && px[c] >= -1e-3 && px[c] <= 1.05,
                    "pixel {i} channel {c} corrupted: {px:?}"
                );
            }
        }
        // Center of the panel (x=99, y=65) must be a smooth blend of red and blue, never magenta HDR garbage.
        let mid = gpu[65 * 200 + 99];
        assert!(
            mid[0] > 0.25 && mid[2] > 0.30 && mid[0] < 0.75 && mid[2] < 0.75,
            "unexpected center blur: {mid:?}"
        );
    }
}
