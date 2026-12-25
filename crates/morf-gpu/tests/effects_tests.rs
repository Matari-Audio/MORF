//! Unit & property tests for `morf-gpu::effects` and `LinearFramebuffer` CPU layer stack.

use morf_geometry::{
    Point,
    vector::{ColorStop, Gradient, Paint},
};
use morf_gpu::compositor::{BlendMode, LinearFramebuffer};
use morf_gpu::effects::{
    BlurPlan, ColorMatrix, EffectOp, EffectShaderDesc, blur_pyramid, fold_effects, sample_bilerp,
    wrap_idx,
};
use morf_theme::LinearRgba;

#[test]
fn wrap_idx_clamp_and_mirror() {
    assert_eq!(wrap_idx(-3, 5, false), 0);
    assert_eq!(wrap_idx(8, 5, false), 4);
    assert_eq!(wrap_idx(-1, 5, true), 0);
    assert_eq!(wrap_idx(-2, 5, true), 1);
    assert_eq!(wrap_idx(5, 5, true), 4);
    assert_eq!(wrap_idx(6, 5, true), 3);
    assert_eq!(wrap_idx(0, 1, true), 0);
}

#[test]
fn blur_plan_variance_compensation_is_continuous() {
    let p_small = BlurPlan::new(128, 128, 2.0);
    assert_eq!(p_small.stages, 0);
    assert!((p_small.sigma_eff - 2.0).abs() < 1e-4);
    assert!(p_small.tap_radius >= 6);

    let p_stage1 = BlurPlan::new(128, 128, 6.0);
    assert_eq!(p_stage1.stages, 1);
    assert_eq!(p_stage1.sizes[1], [64, 64]);
    assert!(p_stage1.sigma_eff > 0.0 && p_stage1.sigma_eff <= 3.3);

    let p_stage2 = BlurPlan::new(256, 256, 12.0);
    assert_eq!(p_stage2.stages, 2);
    assert_eq!(p_stage2.sizes[2], [64, 64]);

    let p_stage3 = BlurPlan::new(256, 256, 16.0);
    assert_eq!(p_stage3.stages, 3);
    assert_eq!(p_stage3.sizes[3], [32, 32]);
}

#[test]
fn blur_pyramid_preserves_constant_field() {
    for (sigma, mirror) in [(2.5, false), (7.5, false), (15.0, true)] {
        let mut buf = vec![[0.3, 0.5, 0.7, 0.9]; 64 * 48];
        blur_pyramid(&mut buf, 64, 48, sigma, mirror);
        for p in &buf {
            for (k, want) in [0.3, 0.5, 0.7, 0.9].into_iter().enumerate() {
                assert!(
                    (p[k] - want).abs() < 1e-4,
                    "sigma={sigma} mirror={mirror} ch={k}: got {}",
                    p[k]
                );
            }
        }
    }
}

#[test]
fn color_matrix_folding_matches_sequential_application() {
    let mats = [
        ColorMatrix::brightness(1.2),
        ColorMatrix::contrast(1.3),
        ColorMatrix::saturate(0.3),
        ColorMatrix::hue_rotate(1.1),
        ColorMatrix::sepia(0.25),
    ];
    let ops: Vec<EffectOp> = mats.iter().copied().map(EffectOp::ColorMatrix).collect();
    let (steps, tail) = fold_effects(&ops);
    assert!(steps.is_empty(), "all consecutive matrices fold into tail");
    for px in [
        [0.7, 0.3, 0.2, 0.9],
        [0.1, 0.8, 0.4, 0.5],
        [0.0, 0.0, 0.0, 0.0],
    ] {
        let seq = mats.iter().fold(px, |c, m| m.apply_premul(c));
        let folded = tail.apply_premul(px);
        for k in 0..4 {
            assert!(
                (seq[k] - folded[k]).abs() < 1e-5,
                "ch {k}: {seq:?} vs {folded:?}"
            );
        }
    }
}

#[test]
fn sample_bilerp_center_and_midpoint() {
    let buf = [
        [1.0, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 1.0],
        [0.0, 0.0, 1.0, 1.0],
        [1.0, 1.0, 1.0, 1.0],
    ];
    let c00 = sample_bilerp(&buf, 2, 2, [0.25, 0.25], false);
    assert!((c00[0] - 1.0).abs() < 1e-5 && c00[1].abs() < 1e-5);
    let mid = sample_bilerp(&buf, 2, 2, [0.5, 0.5], false);
    assert!(
        (mid[0] - 0.5).abs() < 1e-5 && (mid[1] - 0.5).abs() < 1e-5 && (mid[2] - 0.5).abs() < 1e-5
    );
}

#[test]
fn cpu_layer_stack_opacity_blend_mask_and_nested() {
    let mut fb = LinearFramebuffer::new(80, 80);
    fb.clear([0.0, 0.0, 1.0, 1.0]);
    fb.push_layer(
        [10, 10, 60, 60],
        [10.0, 10.0, 60.0, 60.0],
        0.5,
        BlendMode::SrcOver,
        None,
    );
    fb.composite_sdf_quad(
        [10.0, 10.0, 50.0, 50.0],
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        [0.0; 4],
        0.0,
    );
    fb.composite_sdf_quad(
        [20.0, 20.0, 40.0, 40.0],
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        [0.0; 4],
        0.0,
    );
    fb.pop_layer(&[]);
    let p = fb.pixel(30, 30);
    assert!(
        (p[0] - 0.5).abs() < 1e-4 && (p[2] - 0.5).abs() < 1e-4,
        "isolated opacity: {p:?}"
    );

    // Gradient alpha mask + custom effect on nested layer.
    fn swap_rb(
        i: &morf_gpu::ShaderInput<'_>,
        _p: &[f32],
        s: &dyn Fn([f32; 2]) -> [f32; 4],
    ) -> [f32; 4] {
        let c = s(i.uv);
        [c[2], c[1], c[0], c[3]]
    }
    static SWAP: EffectShaderDesc = EffectShaderDesc {
        name: "swap_rb",
        id: 1,
        spirv: &[],
        msl: "",
        hlsl: "",
        cpu: swap_rb,
        reach: 0.0,
        reads_time: false,
    };
    let grad = Gradient::Linear {
        start: Point { x: 10.0, y: 10.0 },
        end: Point { x: 70.0, y: 10.0 },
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
    fb.clear([0.0, 0.0, 0.0, 1.0]);
    fb.push_layer(
        [10, 10, 60, 60],
        [10.0, 10.0, 60.0, 60.0],
        1.0,
        BlendMode::SrcOver,
        Some(Paint::Gradient(grad)),
    );
    fb.composite_sdf_quad(
        [10.0, 10.0, 60.0, 60.0],
        0.0,
        [1.0, 0.0, 0.0, 1.0],
        [0.0; 4],
        0.0,
    );
    fb.pop_layer(&[EffectOp::Custom {
        desc: &SWAP,
        params: Vec::new(),
        time: 0.0,
        scale: 1.0,
    }]);
    let left = fb.pixel(14, 30);
    let right = fb.pixel(66, 30);
    assert!(
        left[2] > 0.8 && left[0] < 0.05,
        "red swapped to blue on left: {left:?}"
    );
    assert!(right[2] < 0.15, "masked to transparent on right: {right:?}");

    // Mirror-clamped backdrop effect.
    fb.clear([0.8, 0.2, 0.1, 1.0]);
    fb.composite_backdrop_effect(
        [10.0, 10.0, 40.0, 40.0],
        [4.0; 4],
        &[EffectOp::Blur { radius: 6.0 }],
        18.0,
        LinearRgba::new(0.0, 0.0, 0.0, 0.0),
    );
    let mid = fb.pixel(30, 30);
    assert!(
        (mid[0] - 0.8).abs() < 1e-3 && (mid[1] - 0.2).abs() < 1e-3,
        "mirror blur preserves uniform color: {mid:?}"
    );
}
