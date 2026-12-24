//! CPU layer stack, built-in effects, B2 (opacity/blend/alpha-mask), and damage-reach tests.

use morf::geometry::Point;
use morf::geometry::vector::{ColorStop, Gradient, Paint};
use morf::gpu::compositor::LinearFramebuffer;
use morf::gpu::effects::{ColorMatrix, EffectOp, fold_effects};
use morf::prelude::*;
use morf::{
    BlendMode, EffectChain, EffectShaderDesc, PaintCmd, Pixmap, Rect, ResolvedScene,
    SoftwareRenderer,
};

fn render_full(cmds: Vec<PaintCmd>, w: u32, h: u32, scale: f32) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(w, h);
    let mut r = SoftwareRenderer::new(w, h);
    r.set_clear_color(Color::from_rgba8(0, 0, 0, 0));
    let mut px = Pixmap::new(w, h);
    let scene = ResolvedScene {
        commands: cmds,
        node_count: 1,
        keyed: Vec::new(),
        groups: Vec::new(),
    };
    r.render_scene_scaled(&scene, scale, &mut px);
    // Re-read sRGB pixmap? Better: replay directly on LinearFramebuffer for exact linear inspection,
    // and verify SoftwareRenderer produces matching sRGB output.
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 4) as usize;
            let srgb = |u: u8| {
                let c = f32::from(u) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            let a = f32::from(px.data()[i + 3]) / 255.0;
            fb.pixels[(y * w + x) as usize] = [
                srgb(px.data()[i]) * a,
                srgb(px.data()[i + 1]) * a,
                srgb(px.data()[i + 2]) * a,
                a,
            ];
        }
    }
    fb
}

#[test]
fn color_matrix_folding_is_exact() {
    let m1 = ColorMatrix::brightness(1.3);
    let m2 = ColorMatrix::contrast(1.2);
    let m3 = ColorMatrix::saturate(0.4);
    let m4 = ColorMatrix::hue_rotate(0.7);
    let ops = [
        EffectOp::ColorMatrix(m1),
        EffectOp::ColorMatrix(m2),
        EffectOp::ColorMatrix(m3),
        EffectOp::ColorMatrix(m4),
    ];
    let (steps, tail) = fold_effects(&ops);
    assert!(
        steps.is_empty(),
        "all consecutive colour matrices fold into tail composite"
    );
    for sample in [
        [0.6, 0.2, 0.1, 0.8],
        [0.1, 0.9, 0.4, 1.0],
        [0.0, 0.0, 0.0, 0.0],
        [1.5, 0.5, 0.2, 0.9],
    ] {
        let seq = m4.apply_premul(m3.apply_premul(m2.apply_premul(m1.apply_premul(sample))));
        let folded = tail.apply_premul(sample);
        for k in 0..4 {
            assert!(
                (seq[k] - folded[k]).abs() <= 1e-5,
                "channel {k}: seq {} vs folded {}",
                seq[k],
                folded[k]
            );
        }
    }
}

#[test]
fn subtree_opacity_isolates_overlapping_children() {
    // Two overlapping opaque red quads inside a 0.5-opacity layer over opaque blue must blend as ONE 0.5 red,
    // NOT 0.5 + 0.5*(1 - 0.5) = 0.75 red.
    let (w, h) = (80, 80);
    let cmds = vec![
        PaintCmd::Quad {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 80.0,
                h: 80.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.0, 0.0, 1.0, 1.0])),
            stroke: None,
        },
        PaintCmd::PushLayer {
            bounds: Rect {
                x: 10.0,
                y: 10.0,
                w: 60.0,
                h: 60.0,
            },
            opacity: 0.5,
            blend: BlendMode::SrcOver,
            mask: None,
            effects: EffectChain::new(),
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 10.0,
                y: 10.0,
                w: 50.0,
                h: 50.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([1.0, 0.0, 0.0, 1.0])),
            stroke: None,
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 20.0,
                y: 20.0,
                w: 40.0,
                h: 40.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([1.0, 0.0, 0.0, 1.0])),
            stroke: None,
        },
        PaintCmd::PopLayer,
    ];
    let fb = render_full(cmds, w, h, 1.0);
    let p = fb.pixel(35, 35);
    assert!(
        (p[0] - 0.5).abs() < 0.02,
        "isolated red should be 0.5, got {}",
        p[0]
    );
    assert!(
        (p[2] - 0.5).abs() < 0.02,
        "isolated blue should be 0.5, got {}",
        p[2]
    );
}

#[test]
fn alpha_mask_uses_alpha_only_and_clips_overflow() {
    let (w, h) = (120, 100);
    let make = |ink: f32, alpha: f32| {
        vec![
            PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 120.0,
                    h: 100.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.0, 0.0, 1.0, 1.0])),
                stroke: None,
            },
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 20.0,
                    y: 20.0,
                    w: 60.0,
                    h: 60.0,
                },
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: Some(Paint::Solid([ink, ink, ink, alpha])),
                effects: EffectChain::new(),
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 20.0,
                    y: 20.0,
                    w: 90.0,
                    h: 60.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([1.0, 0.0, 0.0, 1.0])),
                stroke: None,
            },
            PaintCmd::PopLayer,
        ]
    };
    let fb_black = render_full(make(0.0, 0.4), w, h, 1.0);
    let fb_white = render_full(make(1.0, 0.4), w, h, 1.0);
    assert_eq!(
        fb_black.pixel(40, 40),
        fb_white.pixel(40, 40),
        "mask RGB must not tint"
    );
    let inside = fb_black.pixel(40, 40);
    assert!(
        (inside[0] - 0.4).abs() < 0.02 && (inside[2] - 0.6).abs() < 0.02,
        "unexpected masked pixel {inside:?}"
    );
    let overflow = fb_black.pixel(95, 40);
    assert!(
        overflow[0] < 0.01 && overflow[2] > 0.99,
        "overflow outside mask bounds must be clipped: {overflow:?}"
    );

    // Gradient alpha mask fades smoothly from top (alpha=1) to bottom (alpha=0).
    let grad = Gradient::Linear {
        start: Point { x: 0.0, y: 20.0 },
        end: Point { x: 0.0, y: 80.0 },
        stops: [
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
        PaintCmd::Quad {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 120.0,
                h: 100.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([0.0, 0.0, 1.0, 1.0])),
            stroke: None,
        },
        PaintCmd::PushLayer {
            bounds: Rect {
                x: 20.0,
                y: 20.0,
                w: 60.0,
                h: 60.0,
            },
            opacity: 1.0,
            blend: BlendMode::SrcOver,
            mask: Some(Paint::Gradient(grad)),
            effects: EffectChain::new(),
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 20.0,
                y: 20.0,
                w: 60.0,
                h: 60.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid([1.0, 0.0, 0.0, 1.0])),
            stroke: None,
        },
        PaintCmd::PopLayer,
    ];
    let fb_grad = render_full(cmds, w, h, 1.0);
    let top = fb_grad.pixel(50, 25)[0];
    let mid = fb_grad.pixel(50, 50)[0];
    let bot = fb_grad.pixel(50, 75)[0];
    assert!(
        top > mid && mid > bot,
        "gradient mask must fade smoothly: top={top} mid={mid} bot={bot}"
    );
}

#[test]
fn built_in_effects_and_layer_damage_reach() {
    let (w, h) = (160, 160);
    let make_scene = |col: [f32; 4]| ResolvedScene {
        node_count: 1,
        keyed: Vec::new(),
        commands: vec![
            PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 160.0,
                    h: 160.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.05, 0.05, 0.08, 1.0])),
                stroke: None,
            },
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 60.0,
                    y: 60.0,
                    w: 40.0,
                    h: 40.0,
                },
                opacity: 1.0,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::new().glow(Color::from_rgba8(0, 255, 128, 255), 8.0, 0.8),
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 60.0,
                    y: 60.0,
                    w: 40.0,
                    h: 40.0,
                },
                radius: [4.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(col)),
                stroke: None,
            },
            PaintCmd::PopLayer,
        ],
        groups: Vec::new(),
    };

    let mut r_partial = SoftwareRenderer::new(w, h);
    r_partial.set_clear_color(Color::from_rgba8(0, 0, 0, 255));
    let mut px_partial = Pixmap::new(w, h);
    r_partial.render_scene_scaled(&make_scene([0.9, 0.2, 0.2, 1.0]), 1.0, &mut px_partial);
    // Mutate the child inside the layer: damage must cover the expanded layer bounds (60 - 24 = 36 .. 124).
    r_partial.render_scene_scaled(&make_scene([0.2, 0.4, 0.9, 1.0]), 1.0, &mut px_partial);
    let dmg = r_partial.last_damage_rects();
    assert!(!dmg.is_empty(), "mutating layer child must produce damage");
    let min_x = dmg.iter().map(|d| d.x).fold(f32::INFINITY, f32::min);
    let max_x = dmg.iter().map(|d| d.x + d.w).fold(0.0f32, f32::max);
    assert!(
        min_x <= 36.0 && max_x >= 124.0,
        "damage [{min_x}..{max_x}] must include glow reach (24px around 60..100)"
    );

    // Partial repaint must match a fresh full repaint pixel-for-pixel.
    let mut r_full = SoftwareRenderer::new(w, h);
    r_full.set_clear_color(Color::from_rgba8(0, 0, 0, 255));
    let mut px_full = Pixmap::new(w, h);
    r_full.render_scene_scaled(&make_scene([0.2, 0.4, 0.9, 1.0]), 1.0, &mut px_full);
    assert_eq!(
        px_partial.data(),
        px_full.data(),
        "partial layer repaint must equal fresh full repaint"
    );
}

#[test]
fn custom_cpu_effect_and_backdrop_mirror() {
    fn invert_red(
        i: &morf::ShaderInput<'_>,
        _p: &[f32],
        sample: &dyn Fn([f32; 2]) -> [f32; 4],
    ) -> [f32; 4] {
        let c = sample(i.uv);
        [(c[3] - c[0]).max(0.0), c[1], c[2], c[3]]
    }
    static INV_R: EffectShaderDesc = EffectShaderDesc {
        name: "inv_r",
        id: 0xdead_beef,
        spirv: &[],
        msl: "",
        hlsl: "",
        cpu: invert_red,
        reach: 0.0,
        reads_time: false,
    };
    let mut fb = LinearFramebuffer::new(64, 64);
    fb.clear([0.8, 0.2, 0.1, 1.0]);
    fb.composite_backdrop_effect(
        [10.0, 10.0, 44.0, 44.0],
        [4.0; 4],
        &[EffectOp::Custom {
            desc: &INV_R,
            params: Vec::new(),
            time: 0.0,
            scale: 1.0,
        }],
        0.0,
        morf::theme::LinearRgba::new(0.0, 0.0, 0.0, 0.0),
    );
    let center = fb.pixel(32, 32);
    assert!(
        (center[0] - 0.2).abs() < 1e-4 && (center[1] - 0.2).abs() < 1e-4,
        "custom backdrop effect ran: {center:?}"
    );
    let outside = fb.pixel(2, 2);
    assert!(
        (outside[0] - 0.8).abs() < 1e-4,
        "outside backdrop untouched: {outside:?}"
    );
}

#[test]
fn element_with_opacity_and_backdrop_effect_blurs_parent_not_empty_layer() {
    use morf::prelude::*;
    let mut ui = Ui::new(Look::default());
    let el = stack([
        row([
            block(60.0, 100.0).fill(Color::from_rgba8(240, 20, 20, 255)),
            block(60.0, 100.0).fill(Color::from_rgba8(20, 20, 240, 255)),
        ]),
        block(80.0, 60.0)
            .anchor_xy(Align::Center, Align::Center)
            .fill(Color::from_rgba8(20, 20, 20, 120))
            .backdrop_effect(Effect::Blur { radius: 10.0 })
            .opacity(0.7),
    ])
    .w(120.0)
    .h(100.0);
    let frame = ui
        .frame(el, Some(Size::new(120.0, 100.0)), Input::default(), 1.0)
        .expect("frame");
    let scene = frame.scene;
    let bd_idx = scene
        .commands
        .iter()
        .position(|c| matches!(c, PaintCmd::BackdropEffect { .. }))
        .expect("BackdropEffect emitted");
    let layer_idx = scene
        .commands
        .iter()
        .position(|c| matches!(c, PaintCmd::PushLayer { .. }))
        .expect("PushLayer emitted");
    assert!(
        bd_idx < layer_idx,
        "BackdropEffect ({bd_idx}) must run before PushLayer ({layer_idx}) so it blurs the parent background"
    );
}
