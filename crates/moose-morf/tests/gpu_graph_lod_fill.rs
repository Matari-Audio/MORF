//! GPU vs CPU parity for dense `Draw::Polyline` M4 column LOD and bipolar trapezoidal `Draw::GraphFill` (P2b).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use core::f32::consts::TAU;
use moose_morf::GpuSceneEncoder;
use morf::geometry::vector::{Cap, Draw, Paint};
use morf::geometry::{Point, Rect};
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::gpu::fill::decimate_polyline_columns;
use morf::{PaintCmd, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn render_gpu(
    p: &mut GpuPresenter,
    draw: &Draw,
    w: u32,
    h: u32,
) -> (Vec<[f32; 4]>, Vec<Option<PrimitiveKind>>, usize) {
    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Draw(draw.clone())],
    };
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 1.0, [w, h], None);
    assert!(
        enc.is_complete(),
        "GPU must encode polyline/graph_fill natively"
    );
    let kinds: Vec<Option<PrimitiveKind>> = enc.prims().iter().map(|q| q.kind()).collect();
    let style_len = enc.styles().len();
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
        style_len,
    )
}

#[test]
fn vulkan_dense_polyline_lod_and_bipolar_graph_fill_match_cpu_oracle() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: graph LOD + GraphFill parity skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let (w, h) = (200u32, 128u32);

    // 1. Dense monotonic polyline (20,000 points across 180 px -> M4 column LOD to <= 4 * 181 points).
    let n_dense = 20_000usize;
    let dense_pts: Vec<(Point, f32)> = (0..n_dense)
        .map(|i| {
            let t = i as f32 / (n_dense - 1) as f32;
            let x = 10.0 + t * 180.0;
            let carrier = (t * 7.0 * TAU).sin() * 28.0;
            let ripple = (t * 213.0 * TAU).sin() * 12.0;
            let spike = if i == 6_789 {
                -46.0
            } else if i == 13_456 {
                44.0
            } else {
                0.0
            };
            (Point::new(x, 64.0 + carrier + ripple + spike), 1.75)
        })
        .collect();

    // Verify M4 reduction shrinks points drastically while preserving exact min/max extremes.
    let mut dec = dense_pts.clone();
    assert!(
        decimate_polyline_columns(&mut dec),
        "dense monotonic polyline must be decimated"
    );
    assert!(
        dec.len() <= 4 * 182,
        "M4 must keep <= 4 pts/column, got {}",
        dec.len()
    );
    let orig_min = dense_pts
        .iter()
        .map(|p| p.0.y)
        .fold(f32::INFINITY, f32::min);
    let orig_max = dense_pts
        .iter()
        .map(|p| p.0.y)
        .fold(f32::NEG_INFINITY, f32::max);
    let dec_min = dec.iter().map(|p| p.0.y).fold(f32::INFINITY, f32::min);
    let dec_max = dec.iter().map(|p| p.0.y).fold(f32::NEG_INFINITY, f32::max);
    assert_eq!(
        (orig_min, orig_max),
        (dec_min, dec_max),
        "M4 must preserve exact min/max spikes"
    );

    // Non-monotonic polyline (Lissajous loop) must NOT be decimated.
    let mut loop_pts: Vec<(Point, f32)> = (0..600)
        .map(|i| {
            let a = i as f32 / 600.0 * TAU;
            (
                Point::new(
                    100.0 + 40.0 * (2.0 * a).sin(),
                    64.0 + 40.0 * (3.0 * a).sin(),
                ),
                2.0,
            )
        })
        .collect();
    assert!(
        !decimate_polyline_columns(&mut loop_pts),
        "non-monotonic polyline must not be decimated"
    );

    // Render dense polyline on GPU and CPU oracle and check exact parity + bounded style upload.
    let poly_draw = Draw::Polyline {
        points: dense_pts,
        paint: Paint::Solid([0.15, 0.9, 0.65, 0.85]),
        cap: Cap::Round,
    };
    let (gpu_poly, _, style_len) = render_gpu(&mut p, &poly_draw, w, h);
    // 20,000 unreduced points would need ~6,667 GpuStyles; M4 keeps it well under 400.
    assert!(
        style_len < 400,
        "M4 LOD must bound GPU style buffer (got {style_len})"
    );
    let mut fb_poly = LinearFramebuffer::new(w, h);
    fb_poly.composite_draw_list(&[poly_draw], None);
    let (mut worst_p, mut at_p) = (0.0f32, (0, 0));
    for (i, (g, c)) in gpu_poly.iter().zip(&fb_poly.pixels).enumerate() {
        let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
        if e > worst_p {
            (worst_p, at_p) = (e, (i as u32 % w, i as u32 / w));
        }
    }
    eprintln!(
        "dense polyline LOD: {} -> {} pts, {style_len} styles, worst |err|={worst_p:.5} at {at_p:?}",
        n_dense,
        dec.len()
    );
    assert!(
        worst_p <= 0.02,
        "dense polyline GPU vs CPU pixel {at_p:?} off by {worst_p}"
    );

    // 2. Bipolar trapezoidal GraphFill (EQ boost above baseline, cut below baseline, sharp zero-crossings).
    let rect = Rect::new(10.0, 8.0, 180.0, 112.0);
    let baseline = 64.3;
    let values: Vec<f32> = (0..91)
        .map(|i| {
            let t = i as f32 / 90.0;
            baseline - (t * 2.5 * TAU).sin() * 44.0 - (t * 7.0 * TAU).cos() * 8.0
        })
        .collect();
    let fill_pos = [0.1, 0.85, 0.45, 0.8];
    let fill_neg = [0.95, 0.2, 0.25, 0.75];
    let graph_draw = Draw::graph_fill(rect, values, baseline, fill_pos, fill_neg);

    let (gpu_gf, kinds_gf, _) = render_gpu(&mut p, &graph_draw, w, h);
    assert_eq!(
        kinds_gf,
        vec![Some(PrimitiveKind::Columns)],
        "GraphFill must lower to 1 primitive"
    );
    let mut fb_gf = LinearFramebuffer::new(w, h);
    fb_gf.composite_draw_list(&[graph_draw], None);

    let (mut worst_g, mut at_g, mut pos_px, mut neg_px, mut partial_px) =
        (0.0f32, (0, 0), 0usize, 0usize, 0usize);
    for (i, (g, c)) in gpu_gf.iter().zip(&fb_gf.pixels).enumerate() {
        if c[1] > 0.3 && c[0] < 0.2 {
            pos_px += 1;
        }
        if c[0] > 0.3 && c[1] < 0.2 {
            neg_px += 1;
        }
        if c[3] > 0.05 && c[3] < 0.70 {
            partial_px += 1;
        }
        let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
        if e > worst_g {
            (worst_g, at_g) = (e, (i as u32 % w, i as u32 / w));
        }
    }
    let bound = 2.0 / 1024.0;
    eprintln!(
        "bipolar GraphFill: pos={pos_px} px, neg={neg_px} px, partial={partial_px} px, worst |err|={worst_g:.5} at {at_g:?} (bound {bound:.5})"
    );
    assert!(
        pos_px > 500 && neg_px > 500 && partial_px > 100,
        "GraphFill must cover both boost and cut with AA edges"
    );
    assert!(
        worst_g <= bound,
        "GraphFill GPU vs CPU pixel {at_g:?} differs by {worst_g} > {bound}"
    );
}
