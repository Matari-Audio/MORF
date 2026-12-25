//! SDF shapes on real Vulkan hardware: quads the GPU quad primitive cannot draw exactly (per-corner radii,
//! squircles, radii above 255 px, borders above 16 px, diagonal, radial and conic ramps) and welded plates are
//! drawn natively, with no CPU raster and no atlas upload but the colour ramps. Oracle: the CPU compositor
//! (`LinearFramebuffer`) drawing the same shapes from the same device-px inputs. Budget: half-float storage, plus,
//! for a ramp, the colour change across one ramp texel (both sides read a 256-entry ramp).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{Border, BorderAlign, ColorStop, Gradient, Paint};
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::{Color, PaintCmd, Rect, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

/// The largest colour step between adjacent texels of a 256-texel ramp over `stops`.
fn ramp_texel(stops: &[ColorStop]) -> f32 {
    let at = |t: f32| Gradient::sample_stops(stops, t);
    (0..255)
        .map(|k| {
            let (a, b) = (at(k as f32 / 255.0), at((k + 1) as f32 / 255.0));
            (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max)
        })
        .fold(0.0f32, f32::max)
}

fn run_cases(p: &mut GpuPresenter, s: f32, w: u32, h: u32, cases: &[(&str, PaintCmd, f32, bool)]) {
    let lin = |c: Color| c.to_linear_rgba();
    for (name, cmd, texel, expect_shape) in cases {
        let scene = ResolvedScene {
            keyed: Vec::new(),
            node_count: 1,
            commands: vec![cmd.clone()],
            groups: Vec::new(),
        };
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, s, [w, h], None);
        assert!(enc.is_complete(), "{name}: the GPU draws it");
        if *expect_shape {
            assert_eq!(
                enc.prims().iter().map(|q| q.kind()).collect::<Vec<_>>(),
                [Some(PrimitiveKind::Shape)],
                "{name}: one SDF shape"
            );
        }
        let mut scratch = Vec::new();
        let ups = ramp_atlas_uploads(
            enc.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut scratch,
        );
        assert!(
            ups.iter().all(|u| u.texture == AtlasTextureId::COLOR_RAMP),
            "{name}: only colour ramps are uploaded"
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [w, h],
            clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
            shaders: &[],
        };
        assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
        let got: Vec<[f32; 4]> = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback");

        let mut fb = LinearFramebuffer::new(w, h);
        match cmd {
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill,
                stroke,
            } => {
                let spaint = fill
                    .as_ref()
                    .map_or(Paint::Solid([0.0; 4]), |f| f.transform(s, s, 0.0, 0.0));
                let sborder = stroke.as_ref().map(|b| b.transform(s, s, 0.0, 0.0));
                fb.composite_sdf_quad_paint(
                    [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                    radius.map(|r| r * s),
                    *squircle_n,
                    &spaint,
                    sborder.as_ref(),
                );
            }
            PaintCmd::Weld {
                plates,
                k,
                fill,
                stroke,
            } => {
                let plates: Vec<([f32; 4], f32)> = plates
                    .iter()
                    .map(|(r, rad)| ([r.x * s, r.y * s, r.w * s, r.h * s], rad * s))
                    .collect();
                let sborder = stroke.as_ref().map(|b| b.transform(s, s, 0.0, 0.0));
                fb.composite_weld_plates(&plates, k * s, lin(*fill), sborder.as_ref());
            }
            _ => unreachable!(),
        }
        let bound = *texel + 2.0 / 1024.0;
        let (mut worst, mut at, mut painted) = (0.0f32, (0, 0), 0usize);
        for (i, (g, c)) in got.iter().zip(&fb.pixels).enumerate() {
            painted += usize::from(c[3] > 0.0);
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            if e > worst {
                (worst, at) = (e, (i as u32 % w, i as u32 / w));
            }
        }
        eprintln!(
            "{name} (scale {s}x): {painted} px painted, worst |err| {worst:.5} at {at:?} (bound {bound:.5})"
        );
        assert!(painted > 0, "{name}: the oracle painted nothing");
        assert!(
            worst <= bound,
            "{name} (scale {s}x): pixel {at:?} is off the CPU compositor by {worst} (bound {bound})"
        );
    }
}

#[test]
fn vulkan_sdf_shapes_match_the_cpu_compositor() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: SDF shape check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let (s, w, h) = (2.0f32, 720u32, 640u32);
    let stops = vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.95, 0.9, 0.3, 1.0],
        },
        ColorStop {
            offset: 0.4,
            rgba: [0.9, 0.15, 0.5, 0.8],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.1, 0.4, 0.95, 1.0],
        },
    ];
    let (ink, edge) = (
        Color::oklch(0.7, 0.12, 250.0),
        Color::oklch(0.35, 0.05, 30.0),
    );
    let edge_b = |w: f32| Border::solid(edge.to_linear_rgba().to_array(), w);
    let quad =
        |rect: Rect, radius: [f32; 4], squircle_n: f32, fill: Paint, stroke: Option<Border>| {
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill: Some(fill),
                stroke,
            }
        };
    let solid = Paint::Solid(ink.to_linear_rgba().to_array());
    let grad = |g: Gradient| Paint::Gradient(g);
    let cases: Vec<(&str, PaintCmd, f32, bool)> = vec![
        (
            "per-corner radii, border",
            quad(
                Rect {
                    x: 20.0,
                    y: 20.0,
                    w: 140.0,
                    h: 90.0,
                },
                [4.0, 30.0, 12.0, 0.0],
                2.0,
                solid.clone(),
                Some(edge_b(3.0)),
            ),
            0.0,
            true,
        ),
        (
            "squircle n=4, 20 px border",
            quad(
                Rect {
                    x: 30.0,
                    y: 30.0,
                    w: 160.0,
                    h: 120.0,
                },
                [36.0; 4],
                4.0,
                solid.clone(),
                Some(edge_b(10.0)),
            ),
            0.0,
            true,
        ),
        (
            "radius above 255 px",
            quad(
                Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 300.0,
                    h: 280.0,
                },
                [140.0; 4],
                2.0,
                solid.clone(),
                Some(edge_b(1.0)),
            ),
            0.0,
            true,
        ),
        (
            "diagonal ramp",
            quad(
                Rect {
                    x: 20.0,
                    y: 20.0,
                    w: 200.0,
                    h: 150.0,
                },
                [10.0, 40.0, 10.0, 40.0],
                2.0,
                grad(Gradient::Linear {
                    start: Point::new(20.0, 170.0),
                    end: Point::new(220.0, 20.0),
                    stops: stops.clone().into(),
                }),
                None,
            ),
            ramp_texel(&stops),
            true,
        ),
        (
            "radial ramp, squircle",
            quad(
                Rect {
                    x: 40.0,
                    y: 30.0,
                    w: 220.0,
                    h: 180.0,
                },
                [50.0; 4],
                5.0,
                grad(Gradient::Radial {
                    center: Point::new(120.0, 100.0),
                    radius: 110.0,
                    stops: stops.clone().into(),
                }),
                Some(edge_b(2.0)),
            ),
            ramp_texel(&stops),
            true,
        ),
        (
            "conic ramp",
            quad(
                Rect {
                    x: 30.0,
                    y: 40.0,
                    w: 240.0,
                    h: 200.0,
                },
                [24.0, 0.0, 60.0, 8.0],
                2.0,
                grad(Gradient::Conic {
                    center: Point::new(150.0, 140.0),
                    start_angle: 0.6,
                    stops: stops.clone().into(),
                }),
                None,
            ),
            ramp_texel(&stops),
            true,
        ),
        (
            "weld, border",
            PaintCmd::Weld {
                plates: vec![
                    (
                        Rect {
                            x: 20.0,
                            y: 20.0,
                            w: 120.0,
                            h: 60.0,
                        },
                        14.0,
                    ),
                    (
                        Rect {
                            x: 100.0,
                            y: 60.0,
                            w: 90.0,
                            h: 110.0,
                        },
                        30.0,
                    ),
                    (
                        Rect {
                            x: 40.0,
                            y: 150.0,
                            w: 200.0,
                            h: 40.0,
                        },
                        20.0,
                    ),
                ],
                k: 18.0,
                fill: ink,
                stroke: Some(edge_b(2.5)),
            },
            0.0,
            true,
        ),
        (
            "weld, translucent",
            PaintCmd::Weld {
                plates: vec![
                    (
                        Rect {
                            x: 30.0,
                            y: 30.0,
                            w: 100.0,
                            h: 100.0,
                        },
                        50.0,
                    ),
                    (
                        Rect {
                            x: 110.0,
                            y: 70.0,
                            w: 120.0,
                            h: 80.0,
                        },
                        10.0,
                    ),
                ],
                k: 30.0,
                fill: ink.with_alpha(0.6),
                stroke: None,
            },
            0.0,
            true,
        ),
    ];
    run_cases(&mut p, s, w, h, &cases);
}

#[test]
fn vulkan_border_alignments_and_gradients_match_cpu_at_1x_and_2x() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: border alignment check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let stops = vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.95, 0.25, 0.15, 1.0],
        },
        ColorStop {
            offset: 0.5,
            rgba: [0.95, 0.85, 0.2, 0.7],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.15, 0.55, 0.98, 1.0],
        },
    ];
    let rt = ramp_texel(&stops);
    let fill = Paint::Solid([0.12, 0.22, 0.36, 0.85]);
    let edge = [0.95, 0.45, 0.1, 0.8];
    let rect = Rect {
        x: 40.0,
        y: 40.0,
        w: 140.0,
        h: 90.0,
    };
    let ramp = Paint::Gradient(Gradient::Linear {
        start: Point::new(40.0, 40.0),
        end: Point::new(180.0, 40.0),
        stops: stops.clone().into(),
    });
    let rad_b = Paint::Gradient(Gradient::Radial {
        center: Point::new(110.0, 85.0),
        radius: 95.0,
        stops: stops.clone().into(),
    });

    for s in [1.0f32, 2.0f32] {
        let (w, h) = ((300.0 * s) as u32, (220.0 * s) as u32);
        let mut cases: Vec<(&str, PaintCmd, f32, bool)> = Vec::new();
        for (aname, align) in [
            ("inside", BorderAlign::Inside),
            ("center", BorderAlign::Center),
            ("outside", BorderAlign::Outside),
        ] {
            for (rname, radius) in [
                ("sharp", [0.0; 4]),
                ("round", [14.0; 4]),
                ("per-corner", [0.0, 24.0, 10.0, 18.0]),
            ] {
                for width in [0.5f32, 2.0, 6.0, 18.0] {
                    let expect_shape = align != BorderAlign::Inside
                        || radius != [radius[0]; 4]
                        || width * s > 15.9375;
                    let name: &'static str =
                        Box::leak(format!("{aname} {rname} w={width}").into_boxed_str());
                    cases.push((
                        name,
                        PaintCmd::Quad {
                            rect,
                            radius,
                            squircle_n: 2.0,
                            fill: Some(fill.clone()),
                            stroke: Some(Border::solid(edge, width).align(align)),
                        },
                        0.0,
                        expect_shape,
                    ));
                }
            }
            let gname: &'static str =
                Box::leak(format!("{aname} linear-ramp border").into_boxed_str());
            cases.push((
                gname,
                PaintCmd::Quad {
                    rect,
                    radius: [12.0, 28.0, 6.0, 16.0],
                    squircle_n: 3.5,
                    fill: Some(fill.clone()),
                    stroke: Some(Border::new(ramp.clone(), 6.0).align(align)),
                },
                rt,
                true,
            ));
        }
        cases.push((
            "stroke-only outside gradient",
            PaintCmd::Quad {
                rect,
                radius: [18.0; 4],
                squircle_n: 2.0,
                fill: None,
                stroke: Some(Border::new(rad_b.clone(), 8.0).align(BorderAlign::Outside)),
            },
            rt,
            true,
        ));
        cases.push((
            "weld outside gradient border",
            PaintCmd::Weld {
                plates: vec![
                    (
                        Rect {
                            x: 30.0,
                            y: 30.0,
                            w: 90.0,
                            h: 60.0,
                        },
                        12.0,
                    ),
                    (
                        Rect {
                            x: 95.0,
                            y: 55.0,
                            w: 80.0,
                            h: 70.0,
                        },
                        20.0,
                    ),
                ],
                k: 14.0,
                fill: Color::oklch(0.6, 0.1, 240.0),
                stroke: Some(Border::new(ramp.clone(), 5.0).align(BorderAlign::Outside)),
            },
            rt,
            true,
        ));
        run_cases(&mut p, s, w, h, &cases);
    }

    // Independent geometry check: Outside paints outside rect.x without intruding inside; Inside does the opposite; Center straddles.
    let probe_align = |align: BorderAlign| {
        let mut fb = LinearFramebuffer::new(200, 120);
        let b = Border::solid([1.0, 0.0, 0.0, 1.0], 8.0).align(align);
        fb.composite_sdf_quad_paint(
            [50.0, 20.0, 100.0, 80.0],
            [0.0; 4],
            2.0,
            &Paint::Solid([0.0, 0.0, 1.0, 1.0]),
            Some(&b),
        );
        (
            fb.pixel(44, 60),
            fb.pixel(48, 60),
            fb.pixel(52, 60),
            fb.pixel(56, 60),
        )
    };
    let (o_far, o_near, i_near, i_far) = probe_align(BorderAlign::Outside);
    assert!(
        o_far[0] > 0.9 && o_near[0] > 0.9 && i_near[2] > 0.9 && i_far[2] > 0.9,
        "Outside occupies [-8, 0]"
    );
    let (o_far, o_near, i_near, i_far) = probe_align(BorderAlign::Center);
    assert!(
        o_far[3] < 0.01 && o_near[0] > 0.9 && i_near[0] > 0.9 && i_far[2] > 0.9,
        "Center occupies [-4, +4]"
    );
    let (o_far, o_near, i_near, i_far) = probe_align(BorderAlign::Inside);
    assert!(
        o_far[3] < 0.01 && o_near[3] < 0.01 && i_near[0] > 0.9 && i_far[0] > 0.9,
        "Inside occupies [0, +8]"
    );
}
