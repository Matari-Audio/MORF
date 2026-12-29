//! Verifies `compile_effect`, `rust_effect`, `interpret_effect`, and `spirv_effect` for `sample(uv)` shaders.

use morf_shade_compiler::{
    Inputs, compile, compile_effect, interpret_effect, rust_effect, spirv_effect,
};
use proptest::prelude::*;

const CHROMATIC_WGSL: &str = r#"
struct Params { shift: vec2<f32>, tint: vec4<f32>, mix_amt: f32 }
fn offset_tap(uv: vec2<f32>, d: vec2<f32>) -> vec4<f32> {
    return sample(uv + d);
}
fn shade(in: Input, p: Params) -> vec4<f32> {
    let r = offset_tap(in.uv, p.shift).r;
    let c = sample(in.uv);
    let b = offset_tap(in.uv, -p.shift).b;
    let shifted = vec4<f32>(r, c.g, b, c.a);
    return mix(shifted, p.tint * c.a, p.mix_amt);
}
"#;

#[test]
fn fill_compiler_still_rejects_sample() {
    let err = compile(CHROMATIC_WGSL).expect_err("fills must reject sample(uv)");
    assert!(
        err.msg.contains("texture") || err.msg.contains("sample"),
        "unexpected error: {}",
        err.msg
    );
    assert!(err.line > 0 && err.col > 0);
}

#[test]
fn effect_compiler_rejects_fill_only_samplers() {
    for builtin in [
        "sample_data(in.uv)",
        "sample_image(in.uv)",
        "sample_image_linear(in.uv)",
        "sample_ramp(in.uv.x)",
    ] {
        let src = format!(
            "struct Params {{ k: f32 }}\nfn shade(in: Input, p: Params) -> vec4<f32> {{\n    let x = {builtin};\n    return vec4<f32>(x);\n}}"
        );
        let err = compile_effect(&src).expect_err(builtin);
        assert!(
            err.msg.contains("fill shaders") || err.msg.contains("not effects"),
            "{builtin}: unexpected error `{}`",
            err.msg
        );
        assert_eq!(err.line, 3, "{builtin}: error line");
    }
}

#[test]
fn effect_compiler_emits_valid_ir_rust_and_spirv() {
    let m = compile_effect(CHROMATIC_WGSL).expect("compile_effect");
    assert!(m.is_effect);
    assert!(!m.reads_time);
    let rs = rust_effect(&m, morf_shade_compiler::RT_SRC);
    assert!(
        rs.contains("__sample: &dyn Fn([f32; 2]) -> [f32; 4]"),
        "generated Rust takes sample closure"
    );
    assert!(
        rs.contains("__sample(["),
        "generated Rust invokes sample closure"
    );
    let words = spirv_effect(&m);
    assert_eq!(
        (words[0], words[1], words[4]),
        (0x0723_0203, 0x0001_0300, 0)
    );
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]
    #[test]
    fn interpret_effect_matches_analytic_chromatic_oracle(
        u in 0.0f32..1.0,
        v in 0.0f32..1.0,
        sx in -0.25f32..0.25,
        sy in -0.25f32..0.25,
        tr in 0.0f32..1.0,
        tg in 0.0f32..1.0,
        tb in 0.0f32..1.0,
        ta in 0.0f32..1.0,
        mix_amt in 0.0f32..1.0,
    ) {
        let m = compile_effect(CHROMATIC_WGSL).expect("compile_effect");
        let input = Inputs { local: [u * 100.0, v * 100.0], size: [100.0, 100.0], uv: [u, v], sdf: 0.0, coverage: 1.0, time: 0.0, scale: 1.0 };
        // Packed layout: shift (vec2 at 0), tint (vec4 at 4), mix_amt (f32 at 8).
        let params = [sx, sy, 0.0, 0.0, tr, tg, tb, ta, mix_amt];
        let tex = |p: [f32; 2]| -> [f32; 4] {
            let x = p[0].clamp(0.0, 1.0);
            let y = p[1].clamp(0.0, 1.0);
            [x * 0.8 + 0.1, y * 0.7 + 0.2, (x + y) * 0.4, 0.75]
        };
        let got = interpret_effect(&m, &input, &params, &tex);
        let r = tex([u + sx, v + sy])[0];
        let c = tex([u, v]);
        let b = tex([u - sx, v - sy])[2];
        let sh = [r, c[1], b, c[3]];
        let ti = [tr * c[3], tg * c[3], tb * c[3], ta * c[3]];
        for ch in 0..4 {
            let want = sh[ch] + (ti[ch] - sh[ch]) * mix_amt;
            prop_assert!((got[ch] - want).abs() <= 1e-5, "ch {ch}: got {} want {}", got[ch], want);
        }
    }
}
