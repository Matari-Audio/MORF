//! Oracle test for local-origin shifted geometry (`Fill`, `Stroke`, `Polyline`) backed by the persistent
//! `DEVICE_LOCAL` `Records` SSBO (binding 6) and `RecordArena` on real Vulkan hardware.
//!
//! Independent oracles:
//! 1. CPU `LinearFramebuffer::composite_draw_list` at world coordinates (`scale * (p + offset)`).
//! 2. Non-persistent GPU encoder twin (`set_persistent_records(false)`).
//!
//! Also asserts that moving/translating cached keyed drawings across frames stages 0 record bytes and
//! uploads strictly fewer bytes than the non-persistent path.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use std::sync::Arc;

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{
    Cap, ColorStop, Draw, FillRule, Gradient, Join, Paint, Path, StrokeStyle,
};
use morf::gpu::LinearFramebuffer;
use morf::{KeyedSpan, PaintCmd, ResolvedScene};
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

fn local_draws() -> Arc<[Draw]> {
    // 1. NonZero filled concave star with cubics.
    let mut star = Path::new();
    star.move_to(Point::new(30.0, 4.0));
    star.cubic_to(
        Point::new(40.0, 22.0),
        Point::new(56.0, 18.0),
        Point::new(58.0, 32.0),
    );
    star.line_to(Point::new(42.0, 44.0));
    star.line_to(Point::new(48.0, 62.0));
    star.line_to(Point::new(30.0, 50.0));
    star.line_to(Point::new(12.0, 62.0));
    star.line_to(Point::new(18.0, 44.0));
    star.line_to(Point::new(2.0, 32.0));
    star.close();
    let grad = Paint::Gradient(Gradient::Linear {
        start: Point::new(0.0, 0.0),
        end: Point::new(60.0, 64.0),
        stops: [
            ColorStop {
                offset: 0.0,
                rgba: [0.95, 0.25, 0.2, 0.9],
            },
            ColorStop {
                offset: 1.0,
                rgba: [0.2, 0.55, 0.95, 0.9],
            },
        ]
        .into(),
    });

    // 2. EvenOdd filled nested squares (hole in the middle).
    let mut ring = Path::new();
    ring.move_to(Point::new(70.0, 8.0));
    ring.line_to(Point::new(122.0, 8.0));
    ring.line_to(Point::new(122.0, 60.0));
    ring.line_to(Point::new(70.0, 60.0));
    ring.close();
    ring.move_to(Point::new(84.0, 22.0));
    ring.line_to(Point::new(108.0, 22.0));
    ring.line_to(Point::new(108.0, 46.0));
    ring.line_to(Point::new(84.0, 46.0));
    ring.close();

    // 3. 20-point direct Voronoi stroke curve (72-card vector curve scene) + gradient paint.
    let mut curve = Path::new();
    curve.move_to(Point::new(4.0, 96.0));
    for k in 1..20 {
        curve.line_to(Point::new(
            4.0 + k as f32 * 6.0,
            96.0 - (k as f32 * 0.7).sin().abs() * 24.0,
        ));
    }
    let stroke_grad = Paint::Gradient(Gradient::Linear {
        start: Point::new(4.0, 70.0),
        end: Point::new(120.0, 100.0),
        stops: [
            ColorStop {
                offset: 0.0,
                rgba: [0.95, 0.7, 0.15, 1.0],
            },
            ColorStop {
                offset: 1.0,
                rgba: [0.3, 0.9, 0.6, 1.0],
            },
        ]
        .into(),
    });

    // 4. Self-crossing union stroke (`union = true`, scratch MAX-blend path) with miter join & square cap.
    let mut cross = Path::new();
    cross.move_to(Point::new(10.0, 112.0));
    cross.line_to(Point::new(55.0, 148.0));
    cross.line_to(Point::new(55.0, 112.0));
    cross.line_to(Point::new(10.0, 148.0));

    // 5. Variable-width polyline.
    let poly: Vec<(Point, f32)> = (0..10)
        .map(|i| {
            (
                Point::new(72.0 + i as f32 * 6.0, 130.0 + (i as f32 * 0.9).sin() * 14.0),
                1.5 + i as f32 * 0.6,
            )
        })
        .collect();

    Arc::from(vec![
        Draw::Fill {
            path: star,
            rule: FillRule::NonZero,
            paint: grad,
        },
        Draw::Fill {
            path: ring,
            rule: FillRule::EvenOdd,
            paint: Paint::Solid([0.25, 0.85, 0.55, 0.85]),
        },
        Draw::Stroke {
            path: curve,
            paint: stroke_grad,
            style: StrokeStyle {
                width: 2.5,
                cap: Cap::Round,
                join: Join::Round,
                ..StrokeStyle::default()
            },
        },
        Draw::Stroke {
            path: cross,
            paint: Paint::Solid([0.85, 0.3, 0.9, 0.7]),
            style: StrokeStyle {
                width: 4.0,
                cap: Cap::Square,
                join: Join::Miter,
                ..StrokeStyle::default()
            },
        },
        Draw::Polyline {
            points: poly,
            cap: Cap::Round,
            paint: Paint::Solid([0.3, 0.75, 1.0, 0.9]),
        },
    ])
}

#[test]
fn persistent_local_shift_matches_cpu_and_inline_with_zero_steady_record_upload() {
    let Some(mut p_persist) = presenter() else {
        return;
    };
    let Some(mut p_inline) = presenter() else {
        return;
    };
    let (lw, lh, scale) = (260u32, 240u32, 2.0f32);
    let (w, h) = ((lw as f32 * scale) as u32, (lh as f32 * scale) as u32);
    let draws = local_draws();

    let mut enc_persist = GpuSceneEncoder::new();
    enc_persist.set_persistent_records(true);
    let mut enc_inline = GpuSceneEncoder::new();
    assert!(!enc_inline.persistent_records());

    // Shift the same keyed drawing across integer and fractional offsets, plus multiple copies per frame.
    let frames: &[&[[f32; 2]]] = &[
        &[[12.0, 10.0], [118.0, 22.0]],
        &[[27.35, 31.6], [124.7, 54.25]],
        &[[41.2, 18.8], [95.15, 68.4]],
        &[[8.5, 44.1], [131.9, 12.3]],
    ];

    let mut scratch_p = Vec::new();
    let mut scratch_i = Vec::new();
    for (fi, offsets) in frames.iter().enumerate() {
        let commands: Vec<PaintCmd> = offsets
            .iter()
            .map(|&offset| PaintCmd::Draws {
                draws: Arc::clone(&draws),
                offset,
            })
            .collect();
        let keyed: Vec<KeyedSpan> = (0..offsets.len())
            .map(|i| KeyedSpan {
                start: i,
                len: 1,
                drawing: 42,
            })
            .collect();
        let scene = ResolvedScene {
            keyed,
            groups: Vec::new(),
            node_count: offsets.len(),
            commands,
        };

        enc_persist.encode(&scene, scale, [w, h], None);
        enc_inline.encode(&scene, scale, [w, h], None);
        assert!(enc_persist.is_complete() && enc_inline.is_complete());

        if fi == 0 {
            assert!(
                enc_persist.record_arena().pending_bytes() > 0,
                "frame 0 must stage persistent records"
            );
        } else {
            assert_eq!(
                enc_persist.record_arena().pending_bytes(),
                0,
                "frame {fi} must upload 0 record bytes on move"
            );
        }

        let ups_p = ramp_atlas_uploads(
            enc_persist.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut scratch_p,
        );
        let rec_ups: Vec<_> = enc_persist.record_arena().pending_uploads().collect();
        let r_p = p_persist
            .submit_frame_records(
                &GpuFrame {
                    damage: FrameDamage::Full,
                    prims: enc_persist.prims(),
                    styles: enc_persist.styles(),
                    atlas_uploads: &ups_p,
                    viewport: [w, h],
                    clear_color: Some([0.0; 4]),
                    shaders: &[],
                },
                &rec_ups,
            )
            .expect("submit persist");
        assert!(r_p.hardware_dispatched);
        drop(rec_ups);
        enc_persist.records_sent();

        let ups_i = ramp_atlas_uploads(
            enc_inline.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut scratch_i,
        );
        let r_i = p_inline
            .submit_frame(&GpuFrame {
                damage: FrameDamage::Full,
                prims: enc_inline.prims(),
                styles: enc_inline.styles(),
                atlas_uploads: &ups_i,
                viewport: [w, h],
                clear_color: Some([0.0; 4]),
                shaders: &[],
            })
            .expect("submit inline");
        assert!(r_i.hardware_dispatched);

        if fi > 0 {
            assert!(
                r_p.uploaded_bytes < r_i.uploaded_bytes,
                "frame {fi}: persistent upload ({}) must be strictly smaller than inline ({})",
                r_p.uploaded_bytes,
                r_i.uploaded_bytes,
            );
        }

        let px_p = p_persist
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("read persist");
        let px_i = p_inline
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("read inline");

        // Oracle 1: persistent DEVICE_LOCAL Records vs inline Styles GPU twin must match tightly.
        let mut worst_gpu = 0.0f32;
        for (a, b) in px_p.iter().zip(&px_i) {
            for k in 0..4 {
                worst_gpu = worst_gpu.max((a[k] - b[k]).abs());
            }
        }
        assert!(
            worst_gpu <= 1e-4,
            "frame {fi}: persistent vs inline GPU max diff {worst_gpu}"
        );

        // Oracle 2: CPU LinearFramebuffer independent rasterizer at shifted world coords.
        let mut cpu = LinearFramebuffer::new(w, h);
        for &[ox, oy] in *offsets {
            let world: Vec<Draw> = draws
                .iter()
                .map(|d| d.transform(scale, scale, ox * scale, oy * scale))
                .collect();
            cpu.composite_draw_list(&world, None);
        }
        let (mut worst_cpu, mut covered) = (0.0f32, 0usize);
        for (c, g) in cpu.pixels.iter().zip(&px_p) {
            if c[3] > 0.01 || g[3] > 0.01 {
                covered += 1;
            }
            for k in 0..4 {
                worst_cpu = worst_cpu.max((c[k] - g[k]).abs());
            }
        }
        assert!(
            covered > 1000,
            "frame {fi}: expected covered pixels, got {covered}"
        );
        assert!(
            worst_cpu <= 0.04,
            "frame {fi}: persistent GPU vs CPU max diff {worst_cpu}"
        );
    }
}
