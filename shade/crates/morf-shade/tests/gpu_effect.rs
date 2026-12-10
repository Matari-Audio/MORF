//! GPU-vs-CPU differential oracle for user-authored layer and backdrop effects (`morf_shade::effect!`).
//! Covers Task 4 ("User effect GPU vs CPU") and Rank 4 (custom backdrop shaders with mirror clamp).
//! Requires a hardware GPU when `MORF_REQUIRE_GPU=1` is set.

#![cfg(any(feature = "vulkan-ffi", feature = "metal-ffi", feature = "d3d12-ffi"))]

use moose_morf::gpu_encode::GpuSceneEncoder;
use morf::effect::{BlendMode, EffectChain, ShaderEffect};
use morf::geometry::vector::Paint;
use morf::gpu::LinearFramebuffer;
use morf::{Color, PaintCmd, Rect, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
};

#[derive(Clone, Copy, morf_shade::Params)]
struct Chromatic {
    shift: [f32; 2],
    tint: [f32; 4],
    mix_amt: f32,
}

static CHROMATIC: ShaderEffect<Chromatic> = morf_shade::effect! {
    name: "chromatic",
    params: Chromatic,
    reach: 6.0,
    file: "tests/shaders/chromatic.wgsl",
};

const SINGLE_PASS_BOUND: f32 = 6.0 / 2048.0 + 1e-4;
const MULTI_PASS_BOUND: f32 = 4.0 / 1024.0;

fn quad(rect: Rect, radius: f32, c: [f32; 4]) -> PaintCmd {
    PaintCmd::Quad {
        rect,
        radius: [radius; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid(c)),
        stroke: None,
    }
}

fn replay_cpu(cmds: &[PaintCmd], w: u32, h: u32, s: f32) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(w, h);
    fb.clear([0.0; 4]);
    let mut ops_stack: Vec<Vec<morf::gpu::EffectOp>> = Vec::new();
    for cmd in cmds {
        match cmd {
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill,
                ..
            } => {
                if let Some(Paint::Solid(c)) = fill {
                    let c = morf::theme::LinearRgba {
                        r: c[0],
                        g: c[1],
                        b: c[2],
                        a: c[3],
                    };
                    fb.composite_sdf_quad_ex(
                        [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                        radius.map(|v| v * s),
                        *squircle_n,
                        c,
                        None,
                    );
                }
            }
            PaintCmd::PushLayer {
                bounds,
                opacity,
                blend,
                mask,
                effects,
            } => {
                let reach = effects.reach_px(s);
                let sb = [bounds.x * s, bounds.y * s, bounds.w * s, bounds.h * s];
                let (vw, vh) = (w as f32, h as f32);
                let x0 = (sb[0] - reach).floor().clamp(0.0, vw) as u32;
                let y0 = (sb[1] - reach).floor().clamp(0.0, vh) as u32;
                let x1 = (sb[0] + sb[2] + reach).ceil().clamp(0.0, vw) as u32;
                let y1 = (sb[1] + sb[3] + reach).ceil().clamp(0.0, vh) as u32;
                let rect = [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)];
                let sm = mask.as_ref().map(|m| {
                    if (s - 1.0).abs() > 1e-6 {
                        m.transform(s, s, 0.0, 0.0)
                    } else {
                        m.clone()
                    }
                });
                fb.push_layer(rect, sb, *opacity, *blend, sm);
                ops_stack.push(effects.to_ops(s));
            }
            PaintCmd::PopLayer => {
                let ops = ops_stack.pop().unwrap_or_default();
                fb.pop_layer(&ops);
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
            _ => unreachable!("unexpected PaintCmd in gpu_effect oracle"),
        }
    }
    fb
}

fn check_case(p: &mut GpuPresenter, name: &str, s: f32, cmds: Vec<PaintCmd>, bound: f32) {
    let (lw, lh) = (200.0f32, 160.0f32);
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
    let fx = enc.effects();
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &[],
        viewport: [w, h],
        clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
        shaders: enc.shaders(),
    };
    let receipt = p
        .submit_frame_effects(&frame, &fx)
        .expect("GPU submit_frame_effects");
    assert!(
        receipt.hardware_dispatched,
        "{name}: frame was not hardware-dispatched"
    );
    let gpu = p.read_target_linear([w, h]).expect("GPU target readback");
    assert_eq!(gpu.len(), (w * h) as usize);

    let cpu = replay_cpu(&cmds, w, h, s);

    let mut worst = 0.0f32;
    let mut worst_at = (0u32, 0u32);
    let mut worst_pair = ([0.0f32; 4], [0.0f32; 4]);
    let mut lit = 0usize;
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) as usize;
            let (g, c) = (gpu[idx], cpu.pixels[idx]);
            if g[3] > 0.001 || c[3] > 0.001 {
                lit += 1;
            }
            for ch in 0..4 {
                let d = (g[ch] - c[ch]).abs();
                if d > worst {
                    worst = d;
                    worst_at = (x, y);
                    worst_pair = (g, c);
                }
            }
        }
    }
    eprintln!("{name}: {lit} lit px, worst |err| {worst:.5} at {worst_at:?} (bound {bound:.5})");
    assert!(lit > 100, "{name}: expected lit pixels, got {lit}");
    assert!(
        worst <= bound,
        "{name}: GPU vs CPU mismatch {worst:.5} > {bound:.5} at {worst_at:?} (gpu={:?}, cpu={:?})",
        worst_pair.0,
        worst_pair.1
    );
}

#[test]
fn custom_effect_gpu_vs_cpu() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no hardware GPU adapter"
        );
        // silent-skip-ok: no hardware GPU adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no hardware GPU adapter: custom effect check skipped");
        return;
    }
    let _ = p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP));

    let bg = quad(
        Rect {
            x: 0.0,
            y: 0.0,
            w: 200.0,
            h: 160.0,
        },
        0.0,
        [0.06, 0.08, 0.12, 1.0],
    );
    let red = quad(
        Rect {
            x: 42.0,
            y: 36.0,
            w: 72.0,
            h: 72.0,
        },
        14.0,
        [0.92, 0.18, 0.14, 1.0],
    );
    let cyan = quad(
        Rect {
            x: 86.0,
            y: 54.0,
            w: 72.0,
            h: 64.0,
        },
        12.0,
        [0.10, 0.85, 0.90, 0.85],
    );
    let params = Chromatic {
        shift: [0.04, 0.015],
        tint: [0.95, 0.72, 0.25, 1.0],
        mix_amt: 0.18,
    };

    // 1. Custom layer effect at 1x
    check_case(
        &mut p,
        "custom layer chromatic 1x",
        1.0,
        vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 34.0,
                    y: 28.0,
                    w: 132.0,
                    h: 100.0,
                },
                opacity: 0.92,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().custom(&CHROMATIC, params),
            },
            red.clone(),
            cyan.clone(),
            PaintCmd::PopLayer,
        ],
        SINGLE_PASS_BOUND,
    );

    // 2. Custom layer effect at 2x HiDPI
    check_case(
        &mut p,
        "custom layer chromatic 2x",
        2.0,
        vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 34.0,
                    y: 28.0,
                    w: 132.0,
                    h: 100.0,
                },
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().custom(&CHROMATIC, params),
            },
            red.clone(),
            cyan.clone(),
            PaintCmd::PopLayer,
        ],
        SINGLE_PASS_BOUND,
    );

    // 3. Built-in blur + custom effect + color matrix chain
    check_case(
        &mut p,
        "blur + custom chromatic + saturate",
        1.0,
        vec![
            bg.clone(),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 34.0,
                    y: 28.0,
                    w: 132.0,
                    h: 100.0,
                },
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new()
                    .blur(3.0)
                    .custom(&CHROMATIC, params)
                    .saturate(1.25),
            },
            red.clone(),
            cyan.clone(),
            PaintCmd::PopLayer,
        ],
        MULTI_PASS_BOUND,
    );

    // 4. Custom backdrop effect (mirror-clamped sample(uv) over backdrop region + rounded tint)
    check_case(
        &mut p,
        "backdrop custom chromatic + blur",
        1.0,
        vec![
            bg,
            red,
            cyan,
            PaintCmd::BackdropEffect {
                rect: Rect {
                    x: 56.0,
                    y: 42.0,
                    w: 96.0,
                    h: 78.0,
                },
                radius: [16.0; 4],
                effects: EffectChain::new().blur(4.0).custom(&CHROMATIC, params),
                tint: Color::oklcha(0.35, 0.06, 250.0, 0.25),
            },
        ],
        MULTI_PASS_BOUND,
    );
}
