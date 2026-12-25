//! GPU vs CPU parity for `Draw::Fill` under `FillRule::NonZero` and `FillRule::EvenOdd`.
//!
//! Tests self-intersecting paths (pentagram + random multi-loop polygons) and nested multi-ring paths
//! (same-winding and opposite-winding, 2 and 3 deep, spanning multiple 32x32 tiles so both solid interior
//! and even-winding empty interior tiles are exercised) on real Vulkan hardware against the exact-area
//! CPU oracle (`LinearFramebuffer`).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::vector::{ColorStop, Draw, FillRule, Gradient, Paint, Path};
use morf::geometry::{Point, Rect};
use morf::gpu::compositor::LinearFramebuffer;
use morf::{PaintCmd, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

struct Rng(u64);
impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 32) as u32
    }
    fn f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.next_u32() as f32 / u32::MAX as f32) * (hi - lo)
    }
}

fn push_ring(p: &mut Path, pts: &[Point]) {
    if let Some((&first, rest)) = pts.split_first() {
        p.move_to(first);
        for &q in rest {
            p.line_to(q);
        }
        p.close();
    }
}

fn ring_pts(cx: f32, cy: f32, r: f32, n: usize, reverse: bool, phase: f32) -> Vec<Point> {
    let mut pts: Vec<Point> = (0..n)
        .map(|i| {
            let a = phase + i as f32 * core::f32::consts::TAU / n as f32;
            Point::new(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect();
    if reverse {
        pts.reverse();
    }
    pts
}

fn render_gpu(p: &mut GpuPresenter, draw: &Draw, s: f32, w: u32, h: u32) -> Vec<[f32; 4]> {
    let scene = ResolvedScene {
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Draw(draw.clone())],
        groups: Vec::new(),
    };
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, s, [w, h], None);
    assert!(enc.is_complete(), "GPU must encode Draw::Fill");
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
    p.vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback")
}

fn render_cpu(draw: &Draw, s: f32, w: u32, h: u32) -> Vec<[f32; 4]> {
    let mut fb = LinearFramebuffer::new(w, h);
    fb.composite_draw_list(&[draw.transform(s, s, 0.0, 0.0)], None);
    fb.pixels
}

fn max_diff(a: &[[f32; 4]], b: &[[f32; 4]], w: u32) -> (f32, (u32, u32)) {
    let (mut worst, mut at) = (0.0f32, (0, 0));
    for (i, (ga, gb)) in a.iter().zip(b).enumerate() {
        let e = (0..4).map(|k| (ga[k] - gb[k]).abs()).fold(0.0f32, f32::max);
        if e > worst {
            (worst, at) = (e, (i as u32 % w, i as u32 / w));
        }
    }
    (worst, at)
}

#[test]
fn vulkan_fill_rules_match_exact_area_cpu_oracle_on_random_and_nested_paths() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: fill-rule parity skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let (s, w, h) = (1.0f32, 224u32, 224u32);
    let solid = Paint::Solid([0.25, 0.72, 0.91, 0.85]);

    // 1. Canonical self-intersecting pentagram (center has winding = 2).
    let mut pentagram = Path::new();
    let star: Vec<Point> = (0..5)
        .map(|i| {
            let a =
                (i * 2 % 5) as f32 * core::f32::consts::TAU / 5.0 - core::f32::consts::FRAC_PI_2;
            Point::new(112.3 + 88.7 * a.cos(), 112.6 + 88.7 * a.sin())
        })
        .collect();
    push_ring(&mut pentagram, &star);

    // 2. Three concentric same-winding rectangles spanning multiple 32x32 tiles (windings 1, 2, 3).
    let mut nested3 = Path::new();
    nested3
        .rect(Rect::new(10.2, 10.4, 200.5, 200.3))
        .rect(Rect::new(42.7, 42.3, 136.4, 136.8))
        .rect(Rect::new(78.1, 78.6, 66.2, 66.5));

    // 3. Concentric opposite-winding rings (outer CW, inner CCW: hole under BOTH rules).
    let mut opp_donut = Path::new();
    push_ring(
        &mut opp_donut,
        &ring_pts(112.0, 112.0, 92.3, 32, false, 0.1),
    );
    push_ring(&mut opp_donut, &ring_pts(112.0, 112.0, 48.7, 24, true, 0.2));

    let mut cases: Vec<(String, Path, Paint, f32, bool)> = vec![
        ("pentagram".into(), pentagram, solid.clone(), 0.0, true),
        (
            "nested3 same-winding".into(),
            nested3,
            solid.clone(),
            0.0,
            true,
        ),
        (
            "opposite-winding donut".into(),
            opp_donut,
            solid.clone(),
            0.0,
            false,
        ),
    ];

    // 4. Random self-intersecting polygons + nested multi-ring paths with mixed windings.
    let mut rng = Rng(0x005E_EDB7_F111_u64);
    for seed in 0..10u32 {
        let mut path = Path::new();
        // Self-intersecting random polygon (9..=15 vertices jumping across the canvas).
        let n = 9 + (rng.next_u32() as usize % 7);
        let poly: Vec<Point> = (0..n)
            .map(|_| Point::new(rng.f32(12.0, 212.0), rng.f32(12.0, 212.0)))
            .collect();
        push_ring(&mut path, &poly);
        // Add 2..=3 nested/overlapping rings with mixed orientations.
        let rings = 2 + (rng.next_u32() as usize % 2);
        let cx = rng.f32(70.0, 154.0);
        let cy = rng.f32(70.0, 154.0);
        for k in 0..rings {
            let r = 82.0 - k as f32 * 22.0 + rng.f32(-4.0, 4.0);
            let rev = (rng.next_u32() & 1) != 0 && k > 0;
            push_ring(
                &mut path,
                &ring_pts(
                    cx,
                    cy,
                    r,
                    7 + k * 3,
                    rev,
                    rng.f32(0.0, core::f32::consts::TAU),
                ),
            );
        }
        cases.push((format!("random-{seed}"), path, solid.clone(), 0.0, true));
    }

    // 5. Gradient fill on pentagram to verify paint + rule parity together.
    let stops = vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.95, 0.25, 0.15, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.1, 0.45, 0.95, 0.9],
        },
    ];
    let texel = (0..255)
        .map(|k| {
            let (a, b) = (
                Gradient::sample_stops(&stops, k as f32 / 255.0),
                Gradient::sample_stops(&stops, (k + 1) as f32 / 255.0),
            );
            (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max)
        })
        .fold(0.0f32, f32::max);
    let grad = Paint::Gradient(Gradient::Linear {
        start: Point::new(20.0, 20.0),
        end: Point::new(200.0, 200.0),
        stops: stops.into(),
    });
    cases.push((
        "pentagram gradient".into(),
        cases[0].1.clone(),
        grad,
        texel,
        true,
    ));

    for (name, path, paint, texel, expect_rules_differ) in cases {
        let mut rule_renders = Vec::new();
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let draw = Draw::fill_with_rule(path.clone(), paint.clone(), rule);
            let gpu = render_gpu(&mut p, &draw, s, w, h);
            let cpu = render_cpu(&draw, s, w, h);
            let (worst, at) = max_diff(&gpu, &cpu, w);
            let partial = cpu.iter().filter(|px| px[3] > 0.01 && px[3] < 0.84).count();
            let bound = texel + 2.0 / 1024.0;
            eprintln!(
                "{name} ({rule:?}): {partial} partial px, worst |err| {worst:.5} at {at:?} (bound {bound:.5})"
            );
            assert!(
                partial > 0,
                "{name} ({rule:?}): expected anti-aliased edge pixels"
            );
            assert!(
                worst <= bound,
                "{name} ({rule:?}): GPU vs CPU pixel {at:?} differs by {worst} > {bound}"
            );
            rule_renders.push(gpu);
        }
        let (rule_diff, _) = max_diff(&rule_renders[0], &rule_renders[1], w);
        if expect_rules_differ {
            assert!(
                rule_diff > 0.5,
                "{name}: NonZero and EvenOdd must differ visibly (max diff {rule_diff})"
            );
        } else {
            assert!(
                rule_diff <= 2.0 / 1024.0,
                "{name}: opposite-winding donut must match under both rules (diff {rule_diff})"
            );
        }
    }
}
