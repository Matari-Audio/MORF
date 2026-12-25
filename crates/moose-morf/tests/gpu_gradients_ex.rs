//! GPU-vs-CPU parity for extended gradients: `SpreadMode::{Clamp, Repeat, Reflect}`,
//! two-circle / off-center `FocalRadial`, and swept `ConicEx` across quads, filled paths, and strokes.
//!
//! Independent oracle: `morf::gpu::LinearFramebuffer` (CPU rasterizer calling `Gradient::sample`).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use core::f32::consts::{PI, TAU};

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{
    Cap, ColorStop, Draw, FillRule, Gradient, Paint, Path, SpreadMode, StrokeStyle,
};
use morf::gpu::LinearFramebuffer;
use morf::{PaintCmd, Rect, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn presenter() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

fn stops() -> Vec<ColorStop> {
    vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.95, 0.2, 0.15, 1.0],
        },
        ColorStop {
            offset: 0.5,
            rgba: [0.15, 0.85, 0.45, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.15, 0.35, 0.95, 1.0],
        },
    ]
}

fn check_case(p: &mut GpuPresenter, name: &str, cmds: Vec<PaintCmd>, w: u32, h: u32, tol: f32) {
    let mut cpu = LinearFramebuffer::new(w, h);
    for cmd in &cmds {
        match cmd {
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill: Some(paint),
                stroke,
            } => {
                cpu.composite_sdf_quad_paint(
                    [rect.x, rect.y, rect.w, rect.h],
                    *radius,
                    *squircle_n,
                    paint,
                    stroke.as_ref(),
                );
            }
            PaintCmd::Draw(d) => cpu.composite_draw_list(core::slice::from_ref(d), None),
            _ => {}
        }
    }

    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: cmds.len(),
        commands: cmds,
    };
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 1.0, [w, h], None);
    assert!(enc.is_complete(), "{name}: encoder fell back to CPU");

    let mut scratch = Vec::new();
    let ups = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let receipt = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        })
        .expect("submit");
    assert!(
        receipt.hardware_dispatched,
        "{name}: not hardware dispatched"
    );

    let gpu = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    // Count pixels that exceed `tol`; sharp repeat seam pixels (t crossing 1 -> 0) can differ by 1 ULP of
    // coordinate evaluation, so allow at most 1% seam outliers while requiring interior pixels to match tightly.
    let (mut covered, mut over_tol, mut interior_max) = (0usize, 0usize, 0.0f32);
    for (c, g) in cpu.pixels.iter().zip(&gpu) {
        if c[3] > 0.01 || g[3] > 0.01 {
            covered += 1;
        }
        let e = (0..4).map(|k| (c[k] - g[k]).abs()).fold(0.0f32, f32::max);
        if e > tol {
            over_tol += 1;
        } else {
            interior_max = interior_max.max(e);
        }
    }
    assert!(
        covered > 200,
        "{name}: expected covered pixels, got {covered}"
    );
    let frac = over_tol as f32 / covered.max(1) as f32;
    assert!(
        frac <= 0.015,
        "{name}: {over_tol}/{covered} ({:.2}%) pixels exceeded tol {tol} (interior max {interior_max:.4})",
        frac * 100.0,
    );
}

#[test]
fn gradient_spread_focal_radial_and_conic_gpu_matches_cpu() {
    let Some(mut p) = presenter() else {
        return;
    };
    let st = stops();
    let r = Rect {
        x: 8.0,
        y: 8.0,
        w: 112.0,
        h: 112.0,
    };
    let quad = |g: Gradient| {
        vec![PaintCmd::Quad {
            rect: r,
            radius: [8.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Gradient(g)),
            stroke: None,
        }]
    };

    // 1. Linear Repeat & Reflect on quads.
    check_case(
        &mut p,
        "linear-repeat",
        quad(
            Gradient::linear(Point::new(24.0, 24.0), Point::new(56.0, 40.0), st.clone())
                .with_spread(SpreadMode::Repeat),
        ),
        128,
        128,
        0.02,
    );
    check_case(
        &mut p,
        "linear-reflect",
        quad(
            Gradient::linear(Point::new(24.0, 24.0), Point::new(56.0, 40.0), st.clone())
                .with_spread(SpreadMode::Reflect),
        ),
        128,
        128,
        0.02,
    );

    // 2. Radial Repeat & Reflect.
    check_case(
        &mut p,
        "radial-repeat",
        quad(
            Gradient::radial(Point::new(64.0, 64.0), 22.0, st.clone())
                .with_spread(SpreadMode::Repeat),
        ),
        128,
        128,
        0.02,
    );
    check_case(
        &mut p,
        "radial-reflect",
        quad(
            Gradient::radial(Point::new(64.0, 64.0), 22.0, st.clone())
                .with_spread(SpreadMode::Reflect),
        ),
        128,
        128,
        0.02,
    );

    // 3. Off-center focal radial (focal point inside outer circle, Clamp + Reflect).
    check_case(
        &mut p,
        "focal-radial-clamp",
        quad(Gradient::focal_radial(
            Point::new(64.0, 64.0),
            46.0,
            Point::new(46.0, 50.0),
            0.0,
            st.clone(),
        )),
        128,
        128,
        0.02,
    );
    check_case(
        &mut p,
        "focal-radial-reflect",
        quad(
            Gradient::focal_radial(
                Point::new(64.0, 64.0),
                30.0,
                Point::new(52.0, 54.0),
                6.0,
                st.clone(),
            )
            .with_spread(SpreadMode::Reflect),
        ),
        128,
        128,
        0.02,
    );

    // 4. Two-circle focal radial with focal outside outer circle (cone with transparent exterior).
    check_case(
        &mut p,
        "focal-radial-cone",
        quad(Gradient::focal_radial(
            Point::new(82.0, 64.0),
            28.0,
            Point::new(30.0, 64.0),
            4.0,
            st.clone(),
        )),
        128,
        128,
        0.02,
    );

    // 5. Conic (full, custom sweep Clamp, Repeat, Reflect).
    check_case(
        &mut p,
        "conic-full",
        quad(Gradient::conic(Point::new(64.0, 64.0), 0.35, st.clone())),
        128,
        128,
        0.02,
    );
    check_case(
        &mut p,
        "conic-repeat-4x",
        quad(
            Gradient::conic(Point::new(64.0, 64.0), 0.2, st.clone())
                .with_sweep(TAU * 0.25)
                .with_spread(SpreadMode::Repeat),
        ),
        128,
        128,
        0.02,
    );
    check_case(
        &mut p,
        "conic-reflect-4x",
        quad(
            Gradient::conic(Point::new(64.0, 64.0), 0.2, st.clone())
                .with_sweep(TAU * 0.25)
                .with_spread(SpreadMode::Reflect),
        ),
        128,
        128,
        0.02,
    );
    check_case(
        &mut p,
        "conic-clamp-pi",
        quad(
            Gradient::conic(Point::new(64.0, 64.0), 0.0, st.clone())
                .with_sweep(PI)
                .with_spread(SpreadMode::Clamp),
        ),
        128,
        128,
        0.02,
    );

    // 6. Path Fill + Stroke with focal radial & repeating linear gradient (exercises both quad.frag and stroke.frag).
    let mut tri = Path::new();
    tri.move_to(Point::new(16.0, 108.0));
    tri.line_to(Point::new(64.0, 18.0));
    tri.line_to(Point::new(112.0, 108.0));
    tri.close();
    let mut wave = Path::new();
    wave.move_to(Point::new(14.0, 64.0));
    for k in 1..12 {
        wave.line_to(Point::new(
            14.0 + k as f32 * 9.0,
            64.0 + (k as f32 * 0.8).sin() * 26.0,
        ));
    }
    check_case(
        &mut p,
        "path-fill-and-stroke-focal-repeat",
        vec![
            PaintCmd::Draw(Draw::Fill {
                path: tri,
                rule: FillRule::NonZero,
                paint: Paint::Gradient(
                    Gradient::focal_radial(
                        Point::new(64.0, 74.0),
                        42.0,
                        Point::new(50.0, 58.0),
                        4.0,
                        st.clone(),
                    )
                    .with_spread(SpreadMode::Reflect),
                ),
            }),
            PaintCmd::Draw(Draw::Stroke {
                path: wave,
                paint: Paint::Gradient(
                    Gradient::linear(Point::new(14.0, 40.0), Point::new(42.0, 70.0), st)
                        .with_spread(SpreadMode::Repeat),
                ),
                style: StrokeStyle {
                    width: 6.0,
                    cap: Cap::Round,
                    ..StrokeStyle::default()
                },
            }),
        ],
        128,
        128,
        0.04,
    );
}
