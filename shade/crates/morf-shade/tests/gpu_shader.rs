//! Custom fills on real hardware GPUs (Vulkan on Linux, Metal on macOS, D3D11 on Windows) against the CPU route.
//! The GPU runs each shader's compiled SPIR-V / MSL / HLSL in its own pipeline (prim kind 10). The CPU compositor
//! runs the Rust that `morf_shade::shader!` generated from the same source.
#![cfg(any(
    all(target_os = "linux", feature = "vulkan-ffi"),
    all(target_os = "macos", feature = "metal-ffi"),
    all(
        target_os = "windows",
        any(feature = "d3d11-ffi", feature = "vulkan-ffi")
    )
))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::Rect as GeoRect;
use morf::geometry::vector::Paint;
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::{BlendMode, Color, PaintCmd, Rect, ResolvedScene, ShaderFill, ShaderParams};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    PresentConfig, ramp_atlas_uploads,
};

#[derive(Clone, Copy, morf_shade::Params)]
struct Glow {
    color: [f32; 4],
    level: f32,
    spread: f32,
}
#[derive(Clone, Copy, morf_shade::Params)]
struct Sphere {
    light: [f32; 3],
    radius: f32,
    base: [f32; 4],
}
#[derive(Clone, Copy, morf_shade::Params)]
struct PointerRadii {
    base: [f32; 4],
    glow: [f32; 4],
    radius_scale: f32,
}
#[derive(Clone, Copy, morf_shade::Params)]
struct Waveform {
    thickness: f32,
    image_mix: f32,
}
#[derive(Clone, Copy, morf_shade::Params)]
struct EdgeClamp {
    mode: f32,
}

static GLOW: ShaderFill<Glow> = morf_shade::shader! { name: "glow", params: Glow, reads: [Time], file: "tests/shaders/glow.wgsl" };
static SPHERE: ShaderFill<Sphere> =
    morf_shade::shader! { name: "sphere", params: Sphere, file: "tests/shaders/sphere.wgsl" };
static POINTER_RADII: ShaderFill<PointerRadii> = morf_shade::shader! { name: "pointer_radii", params: PointerRadii, reads: [Pointer], file: "tests/shaders/pointer_radii.wgsl" };
static WAVEFORM: ShaderFill<Waveform> =
    morf_shade::shader! { name: "waveform", params: Waveform, file: "tests/shaders/waveform.wgsl" };
static EDGE_CLAMP: ShaderFill<EdgeClamp> = morf_shade::shader! {
    name: "edge_clamp",
    params: EdgeClamp,
    source: r#"
        struct Params { mode: f32 }
        fn shade(in: Input, p: Params) -> vec4<f32> {
            var u = 1.0;
            if (in.uv.x < 0.2) {
                u = 0.0;
            } else if (in.uv.x < 0.4) {
                u = 0.25;
            } else if (in.uv.x < 0.6) {
                u = 0.5;
            } else if (in.uv.x < 0.8) {
                u = 0.75;
            }
            if (p.mode < 0.5) {
                let d = sample_data(vec2<f32>(u, 0.5));
                return vec4<f32>(d, d, d, 1.0);
            }
            return sample_image(vec2<f32>(u, 0.5));
        }
    "#,
};

fn packed<P: ShaderParams>(p: &P) -> Vec<f32> {
    let mut v = Vec::new();
    p.pack(&mut v);
    v
}

fn expected_native_backends() -> &'static [GpuActiveBackend] {
    #[cfg(target_os = "linux")]
    {
        &[GpuActiveBackend::Vulkan]
    }
    #[cfg(target_os = "macos")]
    {
        &[GpuActiveBackend::Metal]
    }
    #[cfg(target_os = "windows")]
    {
        &[GpuActiveBackend::D3d11, GpuActiveBackend::Vulkan]
    }
}

fn probe_hardware_gpu(test_name: &str) -> Option<(GpuPresenter, GpuActiveBackend)> {
    let p = GpuPresenter::probe();
    let backend = p.capabilities().backend;
    let expected = expected_native_backends();
    if backend == GpuActiveBackend::ParallelCpu {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no hardware GPU adapter for {test_name} (expected {expected:?})"
        );
        // silent-skip-ok: no hardware GPU adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no hardware GPU adapter: {test_name} skipped");
        return None;
    }
    assert!(
        expected.contains(&backend),
        "{test_name}: active backend {backend:?} does not match expected native backend(s) {expected:?}"
    );
    Some((p, backend))
}

#[test]
fn vulkan_shader_fills_match_the_cpu_route() {
    let Some((mut p, backend)) = probe_hardware_gpu("shader fill check") else {
        return;
    };
    let glow = packed(&Glow {
        color: Color::oklch(0.8, 0.18, 150.0).to_linear_rgba().to_array(),
        level: 0.9,
        spread: 14.0,
    });
    let sphere = packed(&Sphere {
        light: [0.6, 0.8, -0.5],
        radius: 1.0,
        base: [0.9, 0.55, 0.2, 1.0],
    });
    let shader =
        |rect, radius, desc: &'static morf::ShaderDesc, params: &Vec<f32>, time| PaintCmd::Shader {
            rect,
            radii: [radius; 4],
            shader: desc,
            params: params.clone(),
            time,
            pointer: [0.0, 0.0],
            hovered: false,
            data: None,
            image: None,
            ramp: None,
        };
    let quad = |rect, c: [f32; 4]| PaintCmd::Quad {
        rect,
        radius: [6.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid(c)),
        stroke: None,
    };
    let back = Color::oklch(0.3, 0.03, 260.0).to_linear_rgba().to_array();
    // (name, scale, commands): logical px, over a backdrop quad.
    let cases: Vec<(&str, f32, Vec<PaintCmd>)> = vec![
        (
            "glow, radius 12, t = 1.25",
            1.0,
            vec![shader(
                Rect {
                    x: 20.0,
                    y: 16.0,
                    w: 150.0,
                    h: 90.0,
                },
                12.0,
                &GLOW.desc,
                &glow,
                1.25,
            )],
        ),
        (
            "sphere raymarch, 2x",
            2.0,
            vec![shader(
                Rect {
                    x: 30.5,
                    y: 10.25,
                    w: 120.0,
                    h: 110.0,
                },
                0.0,
                &SPHERE.desc,
                &sphere,
                0.0,
            )],
        ),
        // Pipeline changes inside one draw (glow, quad, sphere, glow again) and a clipped shader.
        (
            "mixed and clipped",
            1.0,
            vec![
                shader(
                    Rect {
                        x: 8.0,
                        y: 8.0,
                        w: 90.0,
                        h: 60.0,
                    },
                    10.0,
                    &GLOW.desc,
                    &glow,
                    0.4,
                ),
                quad(
                    Rect {
                        x: 60.0,
                        y: 40.0,
                        w: 60.0,
                        h: 40.0,
                    },
                    [0.1, 0.5, 0.9, 0.7],
                ),
                PaintCmd::PushClip(Rect {
                    x: 100.0,
                    y: 30.0,
                    w: 70.0,
                    h: 80.0,
                }),
                shader(
                    Rect {
                        x: 90.0,
                        y: 20.0,
                        w: 100.0,
                        h: 100.0,
                    },
                    30.0,
                    &SPHERE.desc,
                    &sphere,
                    0.0,
                ),
                PaintCmd::PopClip,
                shader(
                    Rect {
                        x: 20.0,
                        y: 90.0,
                        w: 60.0,
                        h: 40.0,
                    },
                    4.0,
                    &GLOW.desc,
                    &glow,
                    0.4,
                ),
            ],
        ),
    ];
    let (lw, lh) = (200.0f32, 150.0f32);
    for (name, s, mut cmds) in cases {
        let (w, h) = ((lw * s) as u32, (lh * s) as u32);
        cmds.insert(
            0,
            quad(
                Rect {
                    x: 4.0,
                    y: 4.0,
                    w: lw - 8.0,
                    h: lh - 8.0,
                },
                back,
            ),
        );
        let scene = ResolvedScene {
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
            commands: cmds.clone(),
        };
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, s, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "{name}: the GPU draws it ({:?})",
            enc.fallback()
        );
        let kinds = cmds
            .iter()
            .filter(|c| matches!(c, PaintCmd::Shader { .. }))
            .count();
        assert_eq!(
            enc.prims()
                .iter()
                .filter(|q| q.kind() == Some(PrimitiveKind::Shader))
                .count(),
            kinds,
            "{name}: one shader primitive each"
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: enc.shaders(),
        };
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(
            receipt.hardware_dispatched && receipt.backend == backend,
            "{name}: dispatched on {backend:?} (got {receipt:?})"
        );
        let got: Vec<[f32; 4]> = p.read_target_linear([w, h]).expect("readback");

        // The CPU route, command by command as `SoftwareRenderer` replays them.
        let mut fb = LinearFramebuffer::new(w, h);
        for c in &cmds {
            match c {
                PaintCmd::Quad {
                    rect: r,
                    radius,
                    fill: Some(Paint::Solid(col)),
                    ..
                } => fb.composite_sdf_quad_paint(
                    [r.x * s, r.y * s, r.w * s, r.h * s],
                    radius.map(|v| v * s),
                    2.0,
                    &Paint::Solid(*col),
                    None,
                ),
                PaintCmd::Shader {
                    rect: r,
                    radii,
                    shader,
                    params,
                    time,
                    pointer,
                    hovered,
                    ..
                } => fb.composite_shader(
                    [r.x * s, r.y * s, r.w * s, r.h * s],
                    radii.map(|v| v * s),
                    shader.extended,
                    shader.cpu,
                    params,
                    *time,
                    s,
                    [pointer[0] * s, pointer[1] * s],
                    f32::from(u8::from(*hovered)),
                    Default::default(),
                ),
                PaintCmd::PushClip(c) => fb.set_clip_rect(Some(GeoRect {
                    x: c.x * s,
                    y: c.y * s,
                    w: c.w * s,
                    h: c.h * s,
                })),
                PaintCmd::PopClip => fb.set_clip_rect(None),
                _ => unreachable!("{name}: only quads, shaders and clips"),
            }
        }
        // Every pixel within a few half-float roundings plus transcendental slack (GPU sin/pow/exp versus Rust's).
        // A silhouette pixel whose march decision flips between the routes may miss that budget: the count is
        // bounded, and the mean error over the frame must stay at rounding level.
        let bound = 4.0 / 1024.0;
        let (mut over, mut sum, mut worst, mut lit) = (0usize, 0.0f64, 0.0f32, 0usize);
        for (g, c) in got.iter().zip(&fb.pixels) {
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            (worst, sum) = (worst.max(e), sum + f64::from(e));
            over += usize::from(e > bound);
            lit += usize::from(c[3] > 0.0);
        }
        let mean = sum / got.len() as f64;
        eprintln!(
            "{name}: {} draw calls, {over} px over {bound:.5}, worst {worst:.5}, mean {mean:.6}",
            receipt.draw_calls
        );
        assert!(lit > got.len() / 2, "{name}: the oracle drew the scene");
        assert!(
            over * 1000 <= got.len(),
            "{name}: {over} of {} px off the CPU route by more than {bound}",
            got.len()
        );
        assert!(mean <= 2.0 / 2048.0, "{name}: mean error {mean}");
    }
}

/// Shader pipelines are built for the HDR target, so the direct 8-bit present path never draws a frame with a
/// custom fill: an opaque plain frame goes direct, the same frame plus a shader goes HDR, and a partial shader frame
/// after a direct one must be drawn in full (the targets share no pixel).
#[test]
fn shader_frames_take_the_hdr_target() {
    let Some((mut p, backend)) = probe_hardware_gpu("shader HDR check") else {
        return;
    };
    p.set_present_config(Some(PresentConfig::default()));
    let (w, h) = (120u32, 80u32);
    let back = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: w as f32,
            h: h as f32,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.2, 0.3, 0.4, 1.0])),
        stroke: None,
    };
    let glow = packed(&Glow {
        color: [0.2, 0.8, 0.4, 1.0],
        level: 0.9,
        spread: 10.0,
    });
    let fill = PaintCmd::Shader {
        rect: Rect {
            x: 10.0,
            y: 10.0,
            w: 60.0,
            h: 40.0,
        },
        radii: [8.0; 4],
        shader: &GLOW.desc,
        params: glow,
        time: 0.5,
        pointer: [0.0, 0.0],
        hovered: false,
        data: None,
        image: None,
        ramp: None,
    };
    let mut tile = [[0u32; 4]; 16];
    tile[0] = [0, 0, 64, 64];
    for (name, cmds, damage, want_direct) in [
        ("plain", vec![back.clone()], FrameDamage::Full, true),
        (
            "partial shader after direct",
            vec![back.clone(), fill.clone()],
            FrameDamage::Tiles {
                rects: tile,
                len: 1,
            },
            false,
        ),
        ("shader", vec![back, fill], FrameDamage::Full, false),
    ] {
        let mut enc = GpuSceneEncoder::new();
        enc.encode(
            &ResolvedScene {
                node_count: 1,
                keyed: Vec::new(),
                groups: Vec::new(),
                commands: cmds,
            },
            1.0,
            [w, h],
            Some([0.0, 0.0, 0.0, 1.0]),
        );
        let frame = GpuFrame {
            damage,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: enc.shaders(),
        };
        if matches!(damage, FrameDamage::Tiles { .. }) {
            assert!(
                p.needs_full_frame(&frame),
                "{name}: switching to the HDR target needs a full frame"
            );
            continue;
        }
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(
            receipt.hardware_dispatched
                && receipt.backend == backend
                && receipt.direct == want_direct,
            "{name}: {receipt:?}"
        );
    }
}

/// Every GPU blend mode (Visage's full set + Screen) on both quads and custom shaders matches the CPU
/// `blend_premul` oracle over opaque and translucent backdrops, including clipped `Opaque`/`MaskMult`
/// and overlapping translucent 2-pass `Multiply`. Also verifies `El::blend` scene emission and CPU-only
/// `BlendMode::Overlay` fallback.
#[test]
fn vulkan_blend_modes_match_cpu_oracle() {
    // Verify DSL `El::blend` emits paired `SetBlend` commands and `Overlay` triggers `Fallback::BlendMode`.
    let mut ui = morf::Ui::new(morf::Look::default());
    let root = morf::prelude::block(morf::prelude::Len::Px(40.0), morf::prelude::Len::Px(30.0))
        .fill(Color::from_rgba8(255, 128, 51, 204))
        .blend(BlendMode::Multiply);
    let frame = ui
        .frame(
            root,
            Some(morf::Size::new(100.0, 60.0)),
            morf::Input::default(),
            0.0,
        )
        .unwrap();
    assert!(
        frame
            .scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::SetBlend(BlendMode::Multiply)))
    );
    assert!(
        frame
            .scene
            .commands
            .iter()
            .any(|c| matches!(c, PaintCmd::SetBlend(BlendMode::SrcOver)))
    );
    {
        let mut enc = GpuSceneEncoder::new();
        let scene = ResolvedScene {
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
            commands: vec![
                PaintCmd::SetBlend(BlendMode::Overlay),
                PaintCmd::Quad {
                    rect: Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 20.0,
                        h: 20.0,
                    },
                    radius: [0.0; 4],
                    squircle_n: 2.0,
                    fill: Some(Paint::Solid([0.5, 0.5, 0.5, 1.0])),
                    stroke: None,
                },
            ],
        };
        enc.encode(&scene, 1.0, [32, 32], None);
        assert_eq!(enc.fallback(), Some(moose_morf::Fallback::BlendMode));
    }

    let Some((mut p, backend)) = probe_hardware_gpu("blend mode oracle") else {
        return;
    };

    let (w, h) = (160u32, 100u32);
    let glow = packed(&Glow {
        color: [0.85, 0.45, 0.25, 1.0],
        level: 0.85,
        spread: 10.0,
    });
    let quad = |rect, c: [f32; 4]| PaintCmd::Quad {
        rect,
        radius: [6.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid(c)),
        stroke: None,
    };
    for &mode in &BlendMode::ALL_GPU {
        let cmds = vec![
            // Left half: opaque backdrop; right half: translucent backdrop (exercises 2-pass Multiply + Mask*).
            quad(
                Rect {
                    x: 4.0,
                    y: 4.0,
                    w: 72.0,
                    h: 92.0,
                },
                [0.35, 0.55, 0.75, 1.0],
            ),
            quad(
                Rect {
                    x: 80.0,
                    y: 4.0,
                    w: 76.0,
                    h: 92.0,
                },
                [0.35, 0.55, 0.75, 0.5],
            ),
            PaintCmd::SetBlend(mode),
            // Two overlapping translucent quads spanning both halves (verifies per-instance 2-pass Multiply).
            quad(
                Rect {
                    x: 16.0,
                    y: 14.0,
                    w: 92.0,
                    h: 36.0,
                },
                [0.8, 0.3, 0.5, 0.65],
            ),
            quad(
                Rect {
                    x: 48.0,
                    y: 24.0,
                    w: 92.0,
                    h: 36.0,
                },
                [0.25, 0.75, 0.4, 0.7],
            ),
            // Clipped custom shader spanning both halves (verifies OpKill/discard for Opaque & MaskMult).
            PaintCmd::PushClip(Rect {
                x: 24.0,
                y: 56.0,
                w: 112.0,
                h: 32.0,
            }),
            PaintCmd::Shader {
                rect: Rect {
                    x: 12.0,
                    y: 50.0,
                    w: 136.0,
                    h: 44.0,
                },
                radii: [8.0; 4],
                shader: &GLOW.desc,
                params: glow.clone(),
                time: 0.6,
                pointer: [0.0, 0.0],
                hovered: false,
                data: None,
                image: None,
                ramp: None,
            },
            PaintCmd::PopClip,
            PaintCmd::SetBlend(BlendMode::SrcOver),
        ];
        let scene = ResolvedScene {
            node_count: 1,
            keyed: Vec::new(),
            groups: Vec::new(),
            commands: cmds.clone(),
        };
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "{mode:?}: encoder fallback {:?}",
            enc.fallback()
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: enc.shaders(),
        };
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(
            receipt.hardware_dispatched && receipt.backend == backend,
            "{mode:?}: dispatched on {backend:?} (got {receipt:?})"
        );
        let got: Vec<[f32; 4]> = p.read_target_linear([w, h]).expect("readback");

        let mut fb = LinearFramebuffer::new(w, h);
        for c in &cmds {
            match c {
                PaintCmd::SetBlend(m) => fb.set_blend_mode(*m),
                PaintCmd::Quad {
                    rect: r,
                    radius,
                    fill: Some(Paint::Solid(col)),
                    ..
                } => fb.composite_sdf_quad_paint(
                    [r.x, r.y, r.w, r.h],
                    *radius,
                    2.0,
                    &Paint::Solid(*col),
                    None,
                ),
                PaintCmd::Shader {
                    rect: r,
                    radii,
                    shader,
                    params,
                    time,
                    pointer,
                    hovered,
                    ..
                } => fb.composite_shader(
                    [r.x, r.y, r.w, r.h],
                    *radii,
                    shader.extended,
                    shader.cpu,
                    params,
                    *time,
                    1.0,
                    *pointer,
                    f32::from(u8::from(*hovered)),
                    Default::default(),
                ),
                PaintCmd::PushClip(c) => fb.set_clip_rect(Some(GeoRect {
                    x: c.x,
                    y: c.y,
                    w: c.w,
                    h: c.h,
                })),
                PaintCmd::PopClip => fb.set_clip_rect(None),
                _ => unreachable!(),
            }
        }
        let bound = 4.0 / 1024.0;
        let (mut over, mut worst, mut sum) = (0usize, 0.0f32, 0.0f64);
        for (g, c) in got.iter().zip(&fb.pixels) {
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            (worst, sum) = (worst.max(e), sum + f64::from(e));
            over += usize::from(e > bound);
        }
        let mean = sum / got.len() as f64;
        eprintln!(
            "{mode:?}: {} draws, {over} px > {bound:.5}, worst {worst:.5}, mean {mean:.6}",
            receipt.draw_calls
        );
        assert!(
            over * 500 <= got.len(),
            "{mode:?}: {over} of {} px off CPU oracle by > {bound} (worst {worst})",
            got.len()
        );
        assert!(mean <= 2.0 / 2048.0, "{mode:?}: mean error {mean}");
    }
}

/// Verifies `reads: [Pointer]` (idle-safe: `animating == false`, pointer-driven repaint only for pointer-reading
/// shaders), per-corner `in.radii`, and `in.size` end-to-end through `Ui::frame`, `GpuSceneEncoder`, real Vulkan
/// SPIR-V execution, and the CPU `LinearFramebuffer` oracle at both 1x and 2x scale.
#[test]
fn vulkan_pointer_radii_size_match_cpu_oracle() {
    assert!(
        POINTER_RADII.desc.reads_pointer
            && POINTER_RADII.desc.extended
            && !POINTER_RADII.desc.reads_time
    );
    assert!(!SPHERE.desc.reads_pointer && !SPHERE.desc.extended);

    let params = PointerRadii {
        base: [0.15, 0.25, 0.45, 1.0],
        glow: [0.95, 0.65, 0.2, 1.0],
        radius_scale: 0.02,
    };
    let sp_params = Sphere {
        light: [0.6, 0.8, -0.5],
        radius: 1.0,
        base: [0.9, 0.55, 0.2, 1.0],
    };
    let vp = morf::Size::new(160.0, 100.0);

    // 1. Verify idle-safety & pointer-local coordinate propagation via Ui::frame.
    let mut ui = morf::Ui::new(morf::Look::default());
    let make_tree = || {
        morf::prelude::block(morf::prelude::Len::Px(120.0), morf::prelude::Len::Px(72.0))
            .radii(0.0, 24.0, 8.0, 32.0)
            .shader(&POINTER_RADII, params)
    };
    let mut inp = morf::Input::default();
    inp.pointer.pos = Some(morf::Vec2::new(45.0, 30.0));
    let hovered_scene = {
        let f = ui.frame(make_tree(), Some(vp), inp.clone(), 0.0).unwrap();
        assert!(
            !f.animating,
            "reads: [Pointer] must stay idle (animating == false)"
        );
        f.scene.clone()
    };
    let Some(PaintCmd::Shader {
        radii,
        pointer,
        hovered,
        ..
    }) = hovered_scene
        .commands
        .iter()
        .find(|c| matches!(c, PaintCmd::Shader { .. }))
    else {
        panic!("expected PaintCmd::Shader from El::shader");
    };
    assert_eq!(*radii, [0.0, 24.0, 8.0, 32.0]);
    assert_eq!(*pointer, [45.0, 30.0]);
    assert!(*hovered);

    // Unhovered pointer outside element rect.
    let mut inp_out = morf::Input::default();
    inp_out.pointer.pos = Some(morf::Vec2::new(150.0, 90.0));
    let unhovered_scene = {
        let f = ui
            .frame(make_tree(), Some(vp), inp_out.clone(), 0.0)
            .unwrap();
        assert!(!f.animating);
        f.scene.clone()
    };
    assert!(matches!(
        unhovered_scene
            .commands
            .iter()
            .find(|c| matches!(c, PaintCmd::Shader { .. })),
        Some(PaintCmd::Shader {
            hovered: false,
            pointer: [150.0, 90.0],
            ..
        })
    ));

    // Non-Pointer shader ignores pointer moves (stays [0, 0], hovered = false).
    let sphere_scene = ui
        .frame(
            morf::prelude::block(morf::prelude::Len::Px(80.0), morf::prelude::Len::Px(60.0))
                .shader(&SPHERE, sp_params),
            Some(vp),
            inp,
            0.0,
        )
        .unwrap()
        .scene
        .clone();
    assert!(matches!(
        sphere_scene
            .commands
            .iter()
            .find(|c| matches!(c, PaintCmd::Shader { .. })),
        Some(PaintCmd::Shader {
            hovered: false,
            pointer: [0.0, 0.0],
            ..
        })
    ));

    // 2. Real hardware GPU vs CPU oracle at 1x and 2x scale, hovered and unhovered.
    let Some((mut p, backend)) = probe_hardware_gpu("pointer/radii oracle") else {
        return;
    };

    let mut hovered_center = [0.0f32; 4];
    let mut unhovered_center = [0.0f32; 4];
    for (name, scene, s) in [
        ("hovered 1x", &hovered_scene, 1.0f32),
        ("unhovered 1x", &unhovered_scene, 1.0f32),
        ("hovered 2x", &hovered_scene, 2.0f32),
    ] {
        let (w, h) = ((vp.w * s) as u32, (vp.h * s) as u32);
        let mut enc = GpuSceneEncoder::new();
        enc.encode(scene, s, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "{name}: encoder fallback {:?}",
            enc.fallback()
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: enc.shaders(),
        };
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(
            receipt.hardware_dispatched && receipt.backend == backend,
            "{name}: dispatched on {backend:?} (got {receipt:?})"
        );
        let got: Vec<[f32; 4]> = p.read_target_linear([w, h]).expect("readback");

        let mut fb = LinearFramebuffer::new(w, h);
        for c in &scene.commands {
            if let PaintCmd::Shader {
                rect: r,
                radii,
                shader,
                params,
                time,
                pointer,
                hovered,
                ..
            } = c
            {
                fb.composite_shader(
                    [r.x * s, r.y * s, r.w * s, r.h * s],
                    radii.map(|v| v * s),
                    shader.extended,
                    shader.cpu,
                    params,
                    *time,
                    s,
                    [pointer[0] * s, pointer[1] * s],
                    f32::from(u8::from(*hovered)),
                    Default::default(),
                );
            }
        }
        let bound = 4.0 / 1024.0;
        let (mut over, mut worst, mut sum) = (0usize, 0.0f32, 0.0f64);
        for (g, c) in got.iter().zip(&fb.pixels) {
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            (worst, sum) = (worst.max(e), sum + f64::from(e));
            over += usize::from(e > bound);
        }
        let mean = sum / got.len() as f64;
        eprintln!("{name}: {over} px > {bound:.5}, worst {worst:.5}, mean {mean:.6}");
        assert!(
            over * 1000 <= got.len(),
            "{name}: {over} of {} px off CPU oracle by > {bound} (worst {worst})",
            got.len()
        );
        assert!(mean <= 2.0 / 2048.0, "{name}: mean error {mean}");
        // Verify asymmetric corners: TL (r=0) is solid at (2, 2), BL (r=32) is cut away (alpha==0) at (2, 69).
        if name == "hovered 1x" {
            let tl = got[2 * w as usize + 2];
            let bl = got[69 * w as usize + 2];
            assert!(
                tl[3] > 0.95 && bl[3] < 0.05,
                "asymmetric per-corner SDF failed: tl={tl:?}, bl={bl:?}"
            );
            hovered_center = got[30 * w as usize + 45];
        } else if name == "unhovered 1x" {
            unhovered_center = got[30 * w as usize + 45];
        }
    }
    // Hovered spotlight at (45, 30) must be measurably brighter/warmer than unhovered.
    assert!(
        (hovered_center[0] - unhovered_center[0]).abs() > 0.3,
        "hover spotlight did not activate: hov={hovered_center:?} unhov={unhovered_center:?}"
    );
}

/// Rank 2 GPU-vs-CPU oracle: `sample_data(uv)` (R32F data atlas, binding 7), `sample_image(uv)` (RGBA8 image atlas,
/// binding 5), and `sample_ramp(t)` (256-entry OKLab color_ramp, binding 3) via a live audio waveform shader
/// (`tests/shaders/waveform.wgsl`) through `Ui::frame`, `GpuSceneEncoder`, real Vulkan hardware, and CPU
/// `SoftwareRenderer` / `LinearFramebuffer` — including an in-place frame-2 waveform update on the same `ShaderData` id.
#[test]
fn vulkan_waveform_sampling_matches_cpu_oracle() {
    assert!(WAVEFORM.desc.extended);
    let Some((mut p, backend)) = probe_hardware_gpu("waveform sampling oracle") else {
        return;
    };
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp atlas");
    p.register_atlas(AtlasTextureDesc::images(AtlasTextureId::IMAGES, 2048))
        .expect("image atlas");
    p.register_atlas(AtlasTextureDesc::shader_data(
        AtlasTextureId::SHADER_DATA,
        1024,
    ))
    .expect("data atlas");

    // 16x16 RGBA8 test texture (sRGB ramp across x & y).
    let (iw, ih) = (16u32, 16u32);
    let mut rgba = Vec::with_capacity((iw * ih * 4) as usize);
    for y in 0..ih {
        for x in 0..iw {
            rgba.extend_from_slice(&[
                ((x * 255) / (iw - 1)) as u8,
                ((y * 255) / (ih - 1)) as u8,
                200,
                255,
            ]);
        }
    }
    let img = morf::Image::from_rgba(iw, ih, rgba).expect("rgba8");
    let stops = vec![
        morf::geometry::vector::ColorStop {
            offset: 0.0,
            rgba: [0.1, 0.85, 0.45, 1.0],
        },
        morf::geometry::vector::ColorStop {
            offset: 0.5,
            rgba: [0.95, 0.75, 0.15, 1.0],
        },
        morf::geometry::vector::ColorStop {
            offset: 1.0,
            rgba: [0.95, 0.2, 0.25, 1.0],
        },
    ];
    let (w, h) = (200u32, 100u32);
    let vp = morf::Size::new(w as f32, h as f32);
    let mut ui = morf::Ui::new(morf::Look::default());
    let mut enc = GpuSceneEncoder::new();
    let mut ramp_staging = Vec::new();
    let mut prev_gpu: Vec<[f32; 4]> = Vec::new();

    for (frame_idx, phase) in [(1usize, 0.0f32), (2usize, 1.4f32)] {
        let wave: Vec<f32> = (0..256)
            .map(|i| {
                let t = i as f32 / 255.0;
                0.65 * (t * core::f32::consts::TAU * 3.0 + phase).sin()
                    + 0.25 * (t * core::f32::consts::TAU * 7.0).cos()
            })
            .collect();
        // Stable id = 0xCAFE exercises in-place data atlas slot reuse on frame 2.
        let data = morf::ShaderData::with_id(0xCAFE, &wave, [256, 1]);
        let root =
            morf::prelude::block(morf::prelude::Len::Px(180.0), morf::prelude::Len::Px(80.0))
                .radii(4.0, 12.0, 4.0, 12.0)
                .shader(
                    &WAVEFORM,
                    Waveform {
                        thickness: 0.12,
                        image_mix: 0.35,
                    },
                )
                .shader_data(data)
                .shader_image(img.clone())
                .shader_ramp(stops.clone());
        let scene = ui
            .frame(root, Some(vp), morf::Input::default(), 0.0)
            .unwrap()
            .scene
            .clone();
        enc.encode(&scene, 1.0, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "frame {frame_idx}: fallback {:?}",
            enc.fallback()
        );
        let mut uploads = ramp_atlas_uploads(
            enc.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut ramp_staging,
        );
        uploads.extend(enc.images().uploads(AtlasTextureId::IMAGES));
        uploads.extend(enc.data().uploads(AtlasTextureId::SHADER_DATA));
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &uploads,
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: enc.shaders(),
        };
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(
            receipt.hardware_dispatched && receipt.backend == backend,
            "frame {frame_idx}: dispatched on {backend:?} (got {receipt:?})"
        );
        drop(uploads);
        enc.images_mut().sent();
        enc.data_mut().sent();
        let got: Vec<[f32; 4]> = p.read_target_linear([w, h]).expect("readback");

        // CPU oracle via LinearFramebuffer::composite_shader with exact same ShaderResources.
        let mut fb = LinearFramebuffer::new(w, h);
        for c in &scene.commands {
            if let PaintCmd::Shader {
                rect: r,
                radii,
                shader,
                params,
                time,
                pointer,
                hovered,
                data,
                image,
                ramp,
            } = c
            {
                let (d_slice, d_sz) = data
                    .as_ref()
                    .map_or((&[][..], [0, 0]), |d| (d.values(), d.size()));
                let im_guard = image.as_ref().map(|im| im.texels());
                let (im_slice, im_sz) = im_guard
                    .as_ref()
                    .map_or((&[][..], [0, 0]), |t| (t.data(), t.size()));
                let baked: [[f32; 4]; 256] = core::array::from_fn(|i| {
                    morf::geometry::vector::Gradient::sample_stops(
                        ramp.as_deref().unwrap_or(&[]),
                        i as f32 / 255.0,
                    )
                });
                let res = morf::ShaderResources {
                    data: d_slice,
                    data_size: d_sz,
                    image: im_slice,
                    image_size: im_sz,
                    ramp: &baked,
                };
                fb.composite_shader(
                    [r.x, r.y, r.w, r.h],
                    *radii,
                    shader.extended,
                    shader.cpu,
                    params,
                    *time,
                    1.0,
                    *pointer,
                    f32::from(u8::from(*hovered)),
                    res,
                );
            }
        }
        let bound = 4.0 / 1024.0;
        let (mut over, mut worst, mut sum, mut lit) = (0usize, 0.0f32, 0.0f64, 0usize);
        for (g, c) in got.iter().zip(&fb.pixels) {
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            (worst, sum) = (worst.max(e), sum + f64::from(e));
            over += usize::from(e > bound);
            lit += usize::from(c[3] > 0.2);
        }
        let mean = sum / got.len() as f64;
        eprintln!(
            "waveform frame {frame_idx}: {lit} lit px, {over} px > {bound:.5}, worst {worst:.5}, mean {mean:.6}"
        );
        assert!(
            lit > 1000,
            "frame {frame_idx}: waveform trace must light >1000 px (got {lit})"
        );
        assert!(
            over * 1000 <= got.len(),
            "frame {frame_idx}: {over} of {} px off CPU oracle by > {bound} (worst {worst})",
            got.len()
        );
        assert!(mean <= 2.0 / 2048.0, "frame {frame_idx}: mean error {mean}");
        if frame_idx == 2 {
            let changed = got
                .iter()
                .zip(&prev_gpu)
                .filter(|(a, b)| (a[3] - b[3]).abs() > 0.2)
                .count();
            assert!(
                changed > 500,
                "frame 2 phase shift must move the waveform trace (changed={changed})"
            );
        }
        prev_gpu = got;
    }
}

/// Verifies bilinear clamp-to-edge parity on a 2-texel `[0.0, 1.0]` data texture and 2x1 RGBA8 image
/// at `u = 0.0`, `0.25`, `0.5`, `0.75`, and `1.0` across hardware GPU (Vulkan/Metal/D3D11) and CPU `rt.rs`.
#[test]
fn bilinear_edge_clamping_matches_cpu_oracle_on_two_texel_texture() {
    assert!(EDGE_CLAMP.desc.extended);
    let Some((mut p, backend)) = probe_hardware_gpu("bilinear edge-clamping oracle") else {
        return;
    };
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp atlas");
    p.register_atlas(AtlasTextureDesc::images(AtlasTextureId::IMAGES, 2048))
        .expect("image atlas");
    p.register_atlas(AtlasTextureDesc::shader_data(
        AtlasTextureId::SHADER_DATA,
        1024,
    ))
    .expect("data atlas");

    let data = morf::ShaderData::with_id(0xE06E, &[0.0f32, 1.0f32], [2, 1]);
    let img = morf::Image::from_rgba(2, 1, vec![0, 0, 0, 255, 255, 255, 255, 255]).expect("rgba8");
    let (w, h) = (100u32, 8u32);
    let vp = morf::Size::new(w as f32, h as f32);
    let mut ui = morf::Ui::new(morf::Look::default());
    let mut enc = GpuSceneEncoder::new();

    for (label, mode) in [("sample_data", 0.0f32), ("sample_image", 1.0f32)] {
        let root = morf::prelude::block(
            morf::prelude::Len::Px(w as f32),
            morf::prelude::Len::Px(h as f32),
        )
        .shader(&EDGE_CLAMP, EdgeClamp { mode })
        .shader_data(data.clone())
        .shader_image(img.clone());
        let scene = ui
            .frame(root, Some(vp), morf::Input::default(), 0.0)
            .unwrap()
            .scene
            .clone();
        enc.encode(&scene, 1.0, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "{label}: encoder fallback {:?}",
            enc.fallback()
        );
        let mut uploads: Vec<_> = enc.images().uploads(AtlasTextureId::IMAGES).collect();
        uploads.extend(enc.data().uploads(AtlasTextureId::SHADER_DATA));
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &uploads,
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: enc.shaders(),
        };
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(
            receipt.hardware_dispatched && receipt.backend == backend,
            "{label}: dispatched on {backend:?} (got {receipt:?})"
        );
        drop(uploads);
        enc.images_mut().sent();
        enc.data_mut().sent();
        let got: Vec<[f32; 4]> = p.read_target_linear([w, h]).expect("readback");

        let mut fb = LinearFramebuffer::new(w, h);
        for c in &scene.commands {
            if let PaintCmd::Shader {
                rect: r,
                radii,
                shader,
                params,
                time,
                pointer,
                hovered,
                data,
                image,
                ..
            } = c
            {
                let (d_slice, d_sz) = data
                    .as_ref()
                    .map_or((&[][..], [0, 0]), |d| (d.values(), d.size()));
                let im_guard = image.as_ref().map(|im| im.texels());
                let (im_slice, im_sz) = im_guard
                    .as_ref()
                    .map_or((&[][..], [0, 0]), |t| (t.data(), t.size()));
                let res = morf::ShaderResources {
                    data: d_slice,
                    data_size: d_sz,
                    image: im_slice,
                    image_size: im_sz,
                    ramp: &[],
                };
                fb.composite_shader(
                    [r.x, r.y, r.w, r.h],
                    *radii,
                    shader.extended,
                    shader.cpu,
                    params,
                    *time,
                    1.0,
                    *pointer,
                    f32::from(u8::from(*hovered)),
                    res,
                );
            }
        }

        // Check interior pixels of each of the 5 bands (u = 0.0, 0.25, 0.5, 0.75, 1.0).
        let row = (h / 2) as usize;
        for (band, (x, want)) in [
            (10usize, 0.0f32),
            (30, 0.0),
            (50, 0.5),
            (70, 1.0),
            (90, 1.0),
        ]
        .into_iter()
        .enumerate()
        {
            let idx = row * w as usize + x;
            let gpu_px = got[idx];
            let cpu_px = fb.pixels[idx];
            assert!(
                (cpu_px[0] - want).abs() <= 1e-4,
                "{label} band {band}: CPU expected {want}, got {cpu_px:?}"
            );
            assert!(
                (gpu_px[0] - want).abs() <= 4.0 / 1024.0,
                "{label} band {band}: GPU ({backend:?}) expected {want}, got {gpu_px:?} (cpu={cpu_px:?})"
            );
            assert!(
                (gpu_px[0] - cpu_px[0]).abs() <= 4.0 / 1024.0,
                "{label} band {band}: GPU ({gpu_px:?}) diverged from CPU ({cpu_px:?})"
            );
        }
    }
}
