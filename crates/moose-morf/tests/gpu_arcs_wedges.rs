//! GPU vs CPU parity for analytic arcs, sub-1 px hairline arcs, gradient arcs, and filled wedges (P2a).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use core::f32::consts::{PI, TAU};
use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{Cap, ColorStop, Draw, Gradient, Paint, Path, StrokeStyle};
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::{PaintCmd, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn ramp_texel(stops: &[ColorStop]) -> f32 {
    let at = |t: f32| Gradient::sample_stops(stops, t);
    (0..255)
        .map(|k| {
            let (a, b) = (at(k as f32 / 255.0), at((k + 1) as f32 / 255.0));
            (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max)
        })
        .fold(0.0f32, f32::max)
}

fn render_gpu(
    p: &mut GpuPresenter,
    draw: &Draw,
    w: u32,
    h: u32,
) -> (Vec<[f32; 4]>, Vec<Option<PrimitiveKind>>) {
    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Draw(draw.clone())],
    };
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 1.0, [w, h], None);
    assert!(enc.is_complete(), "GPU must encode arc/wedge natively");
    let kinds: Vec<Option<PrimitiveKind>> = enc.prims().iter().map(|q| q.kind()).collect();
    let mut scratch = Vec::new();
    let ups = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: [w, h],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    (
        p.vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback"),
        kinds,
    )
}

#[test]
fn vulkan_arcs_hairlines_gradients_and_wedges_match_analytic_cpu_oracle() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: arc/wedge parity skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let (w, h) = (160u32, 160u32);
    let c = Point::new(80.3, 80.7);
    let solid = Paint::Solid([0.2, 0.85, 0.95, 1.0]);
    let stops = vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.95, 0.2, 0.1, 1.0],
        },
        ColorStop {
            offset: 0.5,
            rgba: [0.1, 0.9, 0.35, 0.85],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.15, 0.3, 0.95, 1.0],
        },
    ];
    let texel = ramp_texel(&stops);
    let lin_grad = Paint::Gradient(Gradient::Linear {
        start: Point::new(20.0, 20.0),
        end: Point::new(140.0, 140.0),
        stops: stops.clone().into(),
    });
    let conic_grad = Paint::Gradient(Gradient::Conic {
        center: c,
        start_angle: -0.75 * PI,
        stops: stops.into(),
    });

    let arc_draw = |r: f32, start: f32, sweep: f32, width: f32, cap: Cap, paint: Paint| {
        let mut path = Path::new();
        path.arc(c, r, start, sweep);
        Draw::stroke(
            path,
            paint,
            StrokeStyle {
                width,
                cap,
                ..StrokeStyle::default()
            },
        )
    };

    // Angle quantization in GpuPrimitive::arc is ~2e-4 rad -> ~0.012 px at r = 55 px at cap tips.
    let angle_q = 0.02f32;
    type ArcCase = (&'static str, Draw, f32, Option<(f32, f32)>);
    let cases: Vec<ArcCase> = vec![
        (
            "hairline 0.25px round",
            arc_draw(52.0, -2.1, 3.8, 0.25, Cap::Round, solid.clone()),
            angle_q,
            Some((0.20, 0.28)),
        ),
        (
            "hairline 0.50px butt",
            arc_draw(48.0, 0.4, -2.6, 0.50, Cap::Butt, solid.clone()),
            angle_q,
            Some((0.46, 0.54)),
        ),
        (
            "solid arc 6px round",
            arc_draw(50.0, -2.356, 4.712, 6.0, Cap::Round, solid.clone()),
            angle_q,
            Some((0.99, 1.01)),
        ),
        (
            "solid arc 5px butt",
            arc_draw(46.0, 0.2, 3.1, 5.0, Cap::Butt, solid.clone()),
            angle_q,
            Some((0.99, 1.01)),
        ),
        (
            "linear gradient arc",
            arc_draw(54.0, -2.0, 4.2, 8.0, Cap::Round, lin_grad.clone()),
            texel + angle_q,
            None,
        ),
        (
            "conic gradient arc",
            arc_draw(54.0, -2.356, 4.712, 10.0, Cap::Butt, conic_grad.clone()),
            texel + angle_q,
            None,
        ),
        (
            "acute wedge 70deg",
            Draw::wedge(c, 58.0, -0.5, 1.22, solid.clone()),
            angle_q,
            Some((0.99, 1.01)),
        ),
        (
            "reflex wedge 260deg",
            Draw::wedge(c, 56.0, 0.4, 4.54, solid.clone()),
            angle_q,
            Some((0.99, 1.01)),
        ),
        (
            "negative sweep wedge",
            Draw::wedge(c, 50.0, 1.2, -2.1, solid.clone()),
            angle_q,
            Some((0.99, 1.01)),
        ),
        (
            "full circle wedge",
            Draw::wedge(c, 52.0, 0.0, TAU, solid.clone()),
            2.0 / 1024.0,
            Some((0.99, 1.01)),
        ),
        (
            "conic gradient wedge",
            Draw::wedge(c, 58.0, -2.356, 4.712, conic_grad),
            texel + angle_q,
            None,
        ),
    ];

    for (name, draw, bound, peak_alpha_range) in cases {
        let (gpu, kinds) = render_gpu(&mut p, &draw, w, h);
        assert_eq!(
            kinds,
            vec![Some(PrimitiveKind::Arc)],
            "{name}: must lower to 1 analytic Arc/Wedge primitive"
        );

        let mut fb = LinearFramebuffer::new(w, h);
        fb.composite_draw_list(&[draw], None);

        let (mut worst, mut at, mut peak_gpu, mut peak_cpu) = (0.0f32, (0, 0), 0.0f32, 0.0f32);
        for (i, (g, o)) in gpu.iter().zip(&fb.pixels).enumerate() {
            peak_gpu = peak_gpu.max(g[3]);
            peak_cpu = peak_cpu.max(o[3]);
            let e = (0..4).map(|k| (g[k] - o[k]).abs()).fold(0.0f32, f32::max);
            if e > worst {
                (worst, at) = (e, (i as u32 % w, i as u32 / w));
            }
        }
        eprintln!(
            "{name}: peak_gpu={peak_gpu:.4} peak_cpu={peak_cpu:.4} worst |err|={worst:.5} at {at:?} (bound {bound:.5})"
        );
        assert!(
            worst <= bound,
            "{name}: GPU vs CPU pixel {at:?} differs by {worst} > {bound}"
        );
        if let Some((lo, hi)) = peak_alpha_range {
            assert!(
                peak_gpu >= lo && peak_gpu <= hi,
                "{name}: peak GPU alpha {peak_gpu} outside [{lo}, {hi}]"
            );
            assert!(
                peak_cpu >= lo && peak_cpu <= hi,
                "{name}: peak CPU alpha {peak_cpu} outside [{lo}, {hi}]"
            );
        }
    }
}
