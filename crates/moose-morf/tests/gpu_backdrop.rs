//! Backdrop blur on real Vulkan hardware: the target window is box-blurred along x in a scratch pass and along y
//! in the `Backdrop` primitive, then mixed in under the tint by the rounded-rect coverage, all on the GPU. Oracle:
//! the CPU compositor (`LinearFramebuffer::composite_backdrop_blur`) over the same backdrop. The backdrop is
//! whole-pixel stripes (no edge ramps), so the only budget is half-float storage: the target before the blur,
//! the scratch between the passes, and the target after it.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::Rect as GeoRect;
use morf::geometry::vector::Paint;
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::{Color, PaintCmd, Rect, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
};

/// Vertical stripes `stripe` px wide across `[w, h]` logical px, cycling opaque and translucent colours, with
/// a transparent gap every fourth stripe.
fn stripes(w: f32, h: f32, stripe: f32) -> Vec<(Rect, [f32; 4])> {
    let colours = [
        Color::oklch(0.8, 0.15, 30.0),
        Color::oklch(0.5, 0.2, 260.0).with_alpha(0.6),
        Color::oklch(0.95, 0.05, 120.0),
    ];
    (0..(w / stripe) as usize)
        .filter(|k| k % 4 != 3)
        .map(|k| {
            let y = if k % 2 == 0 { 0.0 } else { (h * 0.25).round() };
            (
                Rect {
                    x: k as f32 * stripe,
                    y,
                    w: stripe,
                    h: h - y,
                },
                colours[k % 3].to_linear_rgba().to_array(),
            )
        })
        .collect()
}

#[test]
fn vulkan_backdrop_blur_matches_the_cpu_compositor() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: backdrop blur check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let (lw, lh) = (200.0f32, 150.0f32);
    let tint = Color::oklch(0.9, 0.02, 250.0).with_alpha(0.25);
    // (name, scale, blur rect, radii, blur px, clip) — logical px like `PaintCmd`.
    type Case = (&'static str, f32, Rect, [f32; 4], f32, Option<Rect>);
    let cases: Vec<Case> = vec![
        (
            "no blur, tint only",
            1.0,
            Rect {
                x: 20.0,
                y: 20.0,
                w: 120.0,
                h: 80.0,
            },
            [12.0; 4],
            0.0,
            None,
        ),
        (
            "radius 1",
            1.0,
            Rect {
                x: 20.0,
                y: 20.0,
                w: 120.0,
                h: 80.0,
            },
            [12.0; 4],
            1.0,
            None,
        ),
        (
            "radius 6, per-corner radii",
            1.0,
            Rect {
                x: 30.5,
                y: 12.25,
                w: 100.0,
                h: 90.0,
            },
            [0.0, 20.0, 6.0, 40.0],
            6.0,
            None,
        ),
        (
            "radius 20 at the viewport edge",
            1.0,
            Rect {
                x: -10.0,
                y: 70.0,
                w: 220.0,
                h: 90.0,
            },
            [16.0; 4],
            20.0,
            None,
        ),
        (
            "radius 32 clamp, clipped",
            1.0,
            Rect {
                x: 10.0,
                y: 10.0,
                w: 180.0,
                h: 130.0,
            },
            [24.0; 4],
            50.0,
            Some(Rect {
                x: 40.0,
                y: 30.0,
                w: 90.0,
                h: 70.0,
            }),
        ),
        (
            "2x, radius 8",
            2.0,
            Rect {
                x: 25.0,
                y: 15.0,
                w: 110.0,
                h: 100.0,
            },
            [18.0; 4],
            8.0,
            None,
        ),
    ];
    for (name, s, rect, radius, blur_px, clip) in cases {
        let (w, h) = ((lw * s) as u32, (lh * s) as u32);
        let bars = stripes(lw, lh, 7.0);
        let mut commands: Vec<PaintCmd> = bars
            .iter()
            .map(|&(r, c)| PaintCmd::Quad {
                rect: r,
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(c)),
                stroke: None,
            })
            .collect();
        if let Some(c) = clip {
            commands.push(PaintCmd::PushClip(c));
        }
        commands.push(PaintCmd::BackdropBlur {
            rect,
            radius,
            blur_px,
            tint,
        });
        if clip.is_some() {
            commands.push(PaintCmd::PopClip);
        }
        let scene = ResolvedScene {
            keyed: Vec::new(),
            node_count: 1,
            commands,
            groups: Vec::new(),
        };

        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, s, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "{name}: the GPU draws the blur ({:?})",
            enc.fallback()
        );
        assert_eq!(
            enc.prims()
                .iter()
                .filter(|q| q.kind() == Some(PrimitiveKind::Backdrop))
                .count(),
            1,
            "{name}: one backdrop primitive"
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
            shaders: &[],
        };
        let receipt = p.submit_frame(&frame).expect("frame");
        assert!(receipt.hardware_dispatched, "{name}: dispatched");
        let got: Vec<[f32; 4]> = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback");

        let mut fb = LinearFramebuffer::new(w, h);
        for &(r, c) in &bars {
            fb.composite_sdf_quad_paint(
                [r.x * s, r.y * s, r.w * s, r.h * s],
                [0.0; 4],
                2.0,
                &Paint::Solid(c),
                None,
            );
        }
        fb.set_clip_rect(clip.map(|c| GeoRect {
            x: c.x * s,
            y: c.y * s,
            w: c.w * s,
            h: c.h * s,
        }));
        fb.composite_backdrop_blur(
            [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
            radius.map(|r| r * s),
            blur_px * s,
            tint.to_linear_rgba(),
        );

        // Multi-stage RGBA16F Gaussian pyramid roundings of values up to 1 (still < 1/255), and float slack.
        let bound = 6.0 / 2048.0 + 1e-4;
        let (mut worst, mut at, mut changed) = (0.0f32, (0, 0), 0usize);
        let mut plain = LinearFramebuffer::new(w, h);
        for &(r, c) in &bars {
            plain.composite_sdf_quad_paint(
                [r.x * s, r.y * s, r.w * s, r.h * s],
                [0.0; 4],
                2.0,
                &Paint::Solid(c),
                None,
            );
        }
        for (i, ((g, c), b)) in got.iter().zip(&fb.pixels).zip(&plain.pixels).enumerate() {
            changed += usize::from((0..4).any(|k| (c[k] - b[k]).abs() > 1e-3));
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            if e > worst {
                (worst, at) = (e, (i as u32 % w, i as u32 / w));
            }
        }
        eprintln!(
            "{name}: {changed} px blurred, {} draw calls, worst |err| {worst:.5} at {at:?} (bound {bound:.5})",
            receipt.draw_calls
        );
        assert!(changed > 0, "{name}: the oracle's blur changed nothing");
        assert!(
            worst <= bound,
            "{name}: pixel {at:?} is off the CPU compositor by {worst} (bound {bound})"
        );
    }
}
