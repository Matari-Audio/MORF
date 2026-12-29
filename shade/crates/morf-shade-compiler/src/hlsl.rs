//! HLSL Shader Model 5.1 / 6.0 back end: emits fill (`hlsl`, `PSMain`) and effect (`hlsl_effect`, `EffectPS`)
//! pixel shaders from the same [`Module`] IR as [`crate::spirv`]. Validated on Linux with DXC (`-T ps_6_0`).

use crate::cfam::{Dialect, SignReturn, VarInit, emit_funcs};
use crate::ir::{Func, Module, Op, Stmt, live};

const COMMON_PRELUDE: &str = "\
struct _MorfIn { float2 local; float2 size; float2 uv; float sdf; float coverage; float time; float scale; float2 pointer; float hovered; float4 radii; };\n\
float _morf_smoothstep(float e0, float e1, float x) { float t = saturate((x - e0) / (e1 - e0)); return t * t * (3.0f - 2.0f * t); }\n\
float2 _morf_smoothstep(float2 e0, float2 e1, float2 x) { float2 t = saturate((x - e0) / (e1 - e0)); return t * t * (3.0f - 2.0f * t); }\n\
float3 _morf_smoothstep(float3 e0, float3 e1, float3 x) { float3 t = saturate((x - e0) / (e1 - e0)); return t * t * (3.0f - 2.0f * t); }\n\
float4 _morf_smoothstep(float4 e0, float4 e1, float4 x) { float4 t = saturate((x - e0) / (e1 - e0)); return t * t * (3.0f - 2.0f * t); }\n\
float _morf_sd_box(float2 p, float2 hs, float r) { float2 q = abs(p) - (hs - float2(r, r)); return length(max(q, float2(0.0f, 0.0f))) + min(max(q.x, q.y), 0.0f) - r; }\n";

const FILL_RES_DECLS: &str = "\
Texture2D<float4> color_ramp : register(t3);\n\
Texture2D<float4> images : register(t5);\n\
Texture2D<float4> data_atlas : register(t8);\n\
float3 _morf_srgb_lin(float3 c) { float3 lo = c / 12.92f, hi = pow((c + 0.055f) / 1.055f, (float3)2.4f); bool3 m = c <= (float3)(0.04045f + 1e-7f); return float3(m.x ? lo.x : hi.x, m.y ? lo.y : hi.y, m.z ? lo.z : hi.z); }\n\
float _morf_sample_data(uint hdr_base, float2 uv) {\n\
    float4 r = styles[hdr_base + 2u];\n\
    if (r.z <= 0.0f || r.w <= 0.0f) return 0.0f;\n\
    float2 p = saturate(uv) * r.zw - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int2 hi = (int2)r.zw - int2(1, 1), fli = (int2)fl, c0 = clamp(fli, int2(0, 0), hi), c1 = clamp(fli + int2(1, 1), int2(0, 0), hi), o = (int2)r.xy;\n\
    float d00 = data_atlas.Load(int3(o.x + c0.x, o.y + c0.y, 0)).x;\n\
    float d10 = data_atlas.Load(int3(o.x + c1.x, o.y + c0.y, 0)).x;\n\
    float d01 = data_atlas.Load(int3(o.x + c0.x, o.y + c1.y, 0)).x;\n\
    float d11 = data_atlas.Load(int3(o.x + c1.x, o.y + c1.y, 0)).x;\n\
    return lerp(lerp(d00, d10, fr.x), lerp(d01, d11, fr.x), fr.y);\n\
}\n\
float4 _morf_sample_image(uint hdr_base, float2 uv) {\n\
    float4 r = styles[hdr_base + 3u];\n\
    if (r.z <= 0.0f || r.w <= 0.0f) return (float4)0.0f;\n\
    float2 p = saturate(uv) * r.zw - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int2 hi = (int2)r.zw - int2(1, 1), fli = (int2)fl, c0 = clamp(fli, int2(0, 0), hi), c1 = clamp(fli + int2(1, 1), int2(0, 0), hi), o = (int2)r.xy;\n\
    float4 t00 = images.Load(int3(o.x + c0.x, o.y + c0.y, 0)), t10 = images.Load(int3(o.x + c1.x, o.y + c0.y, 0));\n\
    float4 t01 = images.Load(int3(o.x + c0.x, o.y + c1.y, 0)), t11 = images.Load(int3(o.x + c1.x, o.y + c1.y, 0));\n\
    float4 l00 = float4(_morf_srgb_lin(t00.rgb), t00.a), l10 = float4(_morf_srgb_lin(t10.rgb), t10.a);\n\
    float4 l01 = float4(_morf_srgb_lin(t01.rgb), t01.a), l11 = float4(_morf_srgb_lin(t11.rgb), t11.a);\n\
    return lerp(lerp(l00, l10, fr.x), lerp(l01, l11, fr.x), fr.y);\n\
}\n\
float4 _morf_sample_image_linear(uint hdr_base, float2 uv) {\n\
    float4 r = styles[hdr_base + 3u];\n\
    if (r.z <= 0.0f || r.w <= 0.0f) return (float4)0.0f;\n\
    float2 p = saturate(uv) * r.zw - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int2 hi = (int2)r.zw - int2(1, 1), fli = (int2)fl, c0 = clamp(fli, int2(0, 0), hi), c1 = clamp(fli + int2(1, 1), int2(0, 0), hi), o = (int2)r.xy;\n\
    float4 t00 = images.Load(int3(o.x + c0.x, o.y + c0.y, 0)), t10 = images.Load(int3(o.x + c1.x, o.y + c0.y, 0));\n\
    float4 t01 = images.Load(int3(o.x + c0.x, o.y + c1.y, 0)), t11 = images.Load(int3(o.x + c1.x, o.y + c1.y, 0));\n\
    return lerp(lerp(t00, t10, fr.x), lerp(t01, t11, fr.x), fr.y);\n\
}\n\
float4 _morf_sample_ramp(uint hdr_base, float t) {\n\
    float4 info = styles[hdr_base + 4u];\n\
    if (info.y < 0.5f) return (float4)0.0f;\n\
    float fx = saturate(t) * 255.0f, fl = floor(fx), fr = fx - fl;\n\
    int fli = (int)fl, x0 = clamp(fli, 0, 255), x1 = clamp(fli + 1, 0, 255), row = clamp((int)info.x, 0, 255);\n\
    float4 a = color_ramp.Load(int3(x0, row, 0)), b = color_ramp.Load(int3(x1, row, 0));\n\
    return lerp(a, b, fr);\n\
}\n";

const EFFECT_DECLS: &str = "\
cbuffer EffectPush : register(b0) { float4 a; uint4 b; };\n\
Texture2D<float4> src : register(t0);\n\
StructuredBuffer<float4> styles : register(t2);\n\
struct PostVsOut { float4 pos : SV_POSITION; };\n\
int _morf_coord(int c, int n, uint mirror) {\n\
    if (n <= 1) return 0;\n\
    if (mirror == 0u) return clamp(c, 0, n - 1);\n\
    int p2 = 2 * n;\n\
    int m = ((c % p2) + p2) % p2;\n\
    return m >= n ? (p2 - 1 - m) : m;\n\
}\n\
float4 _morf_sample_effect(float2 uv) {\n\
    int w = max((int)a.x, 1), h = max((int)a.y, 1);\n\
    float2 p = uv * a.xy - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int x0 = _morf_coord((int)fl.x, w, b.y), x1 = _morf_coord((int)fl.x + 1, w, b.y);\n\
    int y0 = _morf_coord((int)fl.y, h, b.y), y1 = _morf_coord((int)fl.y + 1, h, b.y);\n\
    float4 c00 = src.Load(int3(x0, y0, 0)), c10 = src.Load(int3(x1, y0, 0));\n\
    float4 c01 = src.Load(int3(x0, y1, 0)), c11 = src.Load(int3(x1, y1, 0));\n\
    return lerp(lerp(c00, c10, fr.x), lerp(c01, c11, fr.x), fr.y);\n\
}\n";

/// Maximum constant loop trip count allowed to unroll without `[loop]`.
/// Loops above this trip count, or containing nested loops, calls, or heavy bodies,
/// emit `[loop]` so FXC SM 5.0/5.1 does not blow instruction or temp-register limits.
const HLSL_UNROLL_MAX_TRIPS: u32 = 4;
const HLSL_UNROLL_MAX_STMTS: usize = 16;

fn loop_attr(f: &Func, trips: u32, body: &[Stmt]) -> &'static str {
    if trips > HLSL_UNROLL_MAX_TRIPS {
        return "[loop] ";
    }
    let mut stmts = 0usize;
    fn scan(f: &Func, b: &[Stmt], stmts: &mut usize) -> bool {
        for st in live(b) {
            *stmts += 1;
            if *stmts > HLSL_UNROLL_MAX_STMTS {
                return true;
            }
            match st {
                Stmt::Loop { .. } | Stmt::Break => return true,
                Stmt::Def(v) if matches!(f.vals[*v as usize].op, Op::Call(_, _)) => return true,
                Stmt::If(_, t, e) => {
                    if scan(f, t, stmts) || scan(f, e, stmts) {
                        return true;
                    }
                }
                _ => {}
            }
        }
        false
    }
    if scan(f, body, &mut stmts) {
        "[loop] "
    } else {
        ""
    }
}

fn dialect(use_res: bool) -> Dialect {
    let (ctx_param, ctx_arg) = if use_res {
        (", uint _hdr", ", _hdr")
    } else {
        ("", "")
    };
    Dialect {
        fn_prefix: "",
        shade_params: "_MorfIn _in, uint _base",
        ctx_param,
        ctx_arg,
        styles_var: "styles",
        var_init: VarInit::Cast,
        sign_return: SignReturn::IntCast,
        fract_fn: "frac",
        round_fn: "round",
        mix_fn: "lerp",
        effect_sample_prefix: "",
        res_sample_prefix: "_hdr, ",
        loop_attr,
    }
}

/// Fill module as self-contained HLSL SM 5.1/6.0 pixel shader source (`PSMain`).
#[must_use]
pub fn hlsl(m: &Module) -> String {
    let mut s = String::from(
        "struct Prim { float4 rect; uint4 meta; };\n\
        StructuredBuffer<Prim> prims : register(t0);\n\
        StructuredBuffer<float4> styles : register(t1);\n\
        struct VsOut { float4 pos : SV_POSITION; float2 local_px : TEXCOORD0; nointerpolation uint inst : TEXCOORD1; };\n",
    );
    s.push_str(COMMON_PRELUDE);
    let use_res = m.uses_resources();
    if use_res {
        s.push_str(FILL_RES_DECLS);
    }
    emit_funcs(&mut s, m, &dialect(use_res));
    s.push_str(
        "float4 PSMain(VsOut input) : SV_TARGET {\n\
            Prim pr = prims[input.inst];\n\
            float2 size = pr.rect.zw;\n\
            float2 hs = size * 0.5f;\n\
            float hmin = min(hs.x, hs.y);\n\
            uint s3 = pr.meta.y * 3u;\n\
            float4 header = styles[s3];\n\
            float scale = header.w;\n",
    );
    if m.uses_extended_header() {
        s.push_str(
            "    float2 pointer = header.xy;\n\
                float hovered = header.z;\n\
                float4 radii = clamp(styles[s3 + 1u], (float4)0.0f, (float4)hmin);\n\
                float r = input.local_px.y >= 0.0f ? (input.local_px.x >= 0.0f ? radii.z : radii.w) : (input.local_px.x >= 0.0f ? radii.y : radii.x);\n\
                uint base = s3 + 5u;\n",
        );
    } else {
        s.push_str(
            "    float2 pointer = float2(0.0f, 0.0f);\n\
                float hovered = 0.0f;\n\
                float param = (float)(pr.meta.x >> 16u) * (1.0f / 256.0f);\n\
                float r = min(param, hmin);\n\
                float4 radii = (float4)r;\n\
                uint base = s3 + 1u;\n",
        );
    }
    s.push_str(
        "    float sd = _morf_sd_box(input.local_px, hs, r);\n\
            float t = saturate(0.5f - sd);\n\
            float cov = t * t * (3.0f - 2.0f * t);\n\
            float time = asfloat(pr.meta.w);\n\
            float2 local = input.local_px + hs;\n\
            float2 uv = local / size;\n\
            _MorfIn mi;\n\
            mi.local = local; mi.size = size; mi.uv = uv; mi.sdf = sd; mi.coverage = cov; mi.time = time; mi.scale = scale; mi.pointer = pointer; mi.hovered = hovered; mi.radii = radii;\n",
    );
    if use_res {
        s.push_str("    float4 col = _shade(mi, base, s3) * cov;\n");
    } else {
        s.push_str("    float4 col = _shade(mi, base) * cov;\n");
    }
    s.push_str(
        "    uint mz = pr.meta.z & 0x0fffffffu;\n\
            if (mz != 0u) {\n\
                float4 cl = styles[(mz - 1u) * 3u];\n\
                float2 p = input.pos.xy;\n\
                if (p.x < cl.x || p.y < cl.y || p.x >= cl.x + cl.z || p.y >= cl.y + cl.w) col = (float4)0.0f;\n\
            }\n\
            return col;\n\
        }\n",
    );
    s
}

/// Effect module as self-contained HLSL SM 5.1/6.0 pixel shader source (`EffectPS`) for `post.hlsl::PostVS`.
#[must_use]
pub fn hlsl_effect(m: &Module) -> String {
    let mut s = String::from(COMMON_PRELUDE);
    s.push_str(EFFECT_DECLS);
    emit_funcs(&mut s, m, &dialect(false));
    s.push_str(
        "float4 EffectPS(PostVsOut input) : SV_TARGET {\n\
            float2 size = a.xy;\n\
            float2 local = input.pos.xy;\n\
            float2 uv = local / max(size, float2(1.0f, 1.0f));\n\
            _MorfIn mi;\n\
            mi.local = local; mi.size = size; mi.uv = uv; mi.sdf = 0.0f; mi.coverage = 1.0f; mi.time = a.z; mi.scale = a.w; mi.pointer = float2(0.0f, 0.0f); mi.hovered = 0.0f; mi.radii = (float4)0.0f;\n\
            return _shade(mi, b.x);\n\
        }\n",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compile, compile_effect};

    #[test]
    fn heavy_and_nested_loops_emit_hlsl_loop_attribute() {
        let src = r#"
struct Params { gain: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc = 0.0;
    for (var step = 0; step < 112; step++) {
        for (var j = 0; j < 24; j++) {
            acc += sin(in.uv.x * step + j) * p.gain;
        }
    }
    return premultiplied(vec3<f32>(saturate(acc)), 1.0);
}
"#;
        let out = hlsl(&compile(src).expect("compile nested loop shader"));
        assert_eq!(
            out.matches("[loop] for (").count(),
            2,
            "both 112-step outer and 24-step inner loops must carry [loop]:\n{out}"
        );
    }

    #[test]
    fn small_loop_with_call_or_break_emits_loop_attribute() {
        let src = r#"
struct Params { k: f32 }
fn helper(x: f32) -> f32 { return sin(x) * 0.5 + 0.5; }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc = 0.0;
    for (var i = 0; i < 3; i++) {
        acc += helper(in.uv.x + i * p.k);
    }
    for (var j = 0; j < 4; j++) {
        acc += j * 0.1;
        if (acc > 0.5) { break; }
    }
    return premultiplied(vec3<f32>(saturate(acc)), 1.0);
}
"#;
        let out = hlsl(&compile(src).expect("compile call+break loops"));
        assert_eq!(
            out.matches("[loop] for (").count(),
            2,
            "loops containing calls or breaks must emit [loop]:\n{out}"
        );
    }

    #[test]
    fn tiny_pure_loop_stays_unrollable_while_effect_heavy_loop_uses_loop_attr() {
        let tiny_src = r#"
struct Params { a: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc = 0.0;
    for (var i = 0; i < 3; i++) {
        acc += in.uv.x * p.a;
    }
    return premultiplied(vec3<f32>(saturate(acc)), 1.0);
}
"#;
        let tiny_out = hlsl(&compile(tiny_src).expect("compile tiny loop"));
        assert!(
            !tiny_out.contains("[loop] for ("),
            "tiny 3-iteration pure loop should remain eligible for unrolling:\n{tiny_out}"
        );
        assert!(tiny_out.contains("for ("));

        let eff_src = r#"
struct Params { r: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc = vec4<f32>(0.0);
    for (var k = 0; k < 16; k++) {
        acc += sample(in.uv + vec2<f32>(k * p.r * 0.001, 0.0));
    }
    return acc * (1.0 / 16.0);
}
"#;
        let eff_out = hlsl_effect(&compile_effect(eff_src).expect("compile effect loop"));
        assert_eq!(
            eff_out.matches("[loop] for (").count(),
            1,
            "heavy effect loop must emit [loop]:\n{eff_out}"
        );
    }

    #[test]
    fn sample_helpers_clamp_unclamped_floor_taps_independently() {
        let src = r#"
struct Params { gain: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    let d = sample_data(in.uv);
    let img = sample_image(in.uv);
    let r = sample_ramp(saturate(d * p.gain));
    return mix(img, r, 0.5);
}
"#;
        let out = hlsl(&compile(src).expect("compile sampling shader"));
        assert_eq!(
            out.matches("fli = (int2)fl, c0 = clamp(fli, int2(0, 0), hi), c1 = clamp(fli + int2(1, 1), int2(0, 0), hi)")
                .count(),
            3,
            "_morf_sample_data, _morf_sample_image, and _morf_sample_image_linear must clamp fl and fl + 1 independently:\n{out}"
        );
        assert!(
            out.contains("int fli = (int)fl, x0 = clamp(fli, 0, 255), x1 = clamp(fli + 1, 0, 255)"),
            "_morf_sample_ramp must clamp fl and fl + 1 independently:\n{out}"
        );
        assert!(
            !out.contains("c0 + int2(1, 1)") && !out.contains("x0 + 1"),
            "HLSL sample helpers must not derive second tap from clamped c0/x0:\n{out}"
        );
    }
}
