//! Metal Shading Language (MSL 2.1+) back end: emits fill (`msl`, `fs_main`) and effect (`msl_effect`,
//! `effect_fs`) fragment modules from the same [`Module`] IR as [`crate::spirv`].

use std::fmt::Write;

use crate::cfam::{Dialect, SignReturn, VarInit, emit_funcs, no_loop_attr};
use crate::ir::Module;

const COMMON_PRELUDE: &str = "\
#include <metal_stdlib>\nusing namespace metal;\n\
struct _MorfIn { float2 local; float2 size; float2 uv; float sdf; float coverage; float time; float scale; float2 pointer; float hovered; float4 radii; };\n\
template<typename T> inline T _morf_fract(T x) { return x - floor(x); }\n\
template<typename T> inline T _morf_smoothstep(T e0, T e1, T x) { T t = clamp((x - e0) / (e1 - e0), T(0.0f), T(1.0f)); return t * t * (T(3.0f) - T(2.0f) * t); }\n\
inline float _morf_sd_box(float2 p, float2 hs, float r) { float2 q = abs(p) - (hs - float2(r)); return length(max(q, float2(0.0f))) + min(max(q.x, q.y), 0.0f) - r; }\n";

const FILL_RES_HELPERS: &str = "\
struct _MorfRes {\n\
    const device float4* styles; uint hdr_base;\n\
    texture2d<float> color_ramp; texture2d<float> images; texture2d<float> data_atlas;\n\
};\n\
inline float3 _morf_srgb_lin(float3 c) { return select(pow((c + 0.055f) / 1.055f, float3(2.4f)), c / 12.92f, c <= float3(0.04045f + 1e-7f)); }\n\
inline float _morf_sample_data(thread const _MorfRes& res, float2 uv) {\n\
    float4 r = res.styles[res.hdr_base + 2u];\n\
    if (r.z <= 0.0f || r.w <= 0.0f) return 0.0f;\n\
    float2 p = clamp(uv, float2(0.0f), float2(1.0f)) * r.zw - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int2 hi = int2(r.zw) - int2(1), fli = int2(fl), c0 = clamp(fli, int2(0), hi), c1 = clamp(fli + int2(1), int2(0), hi), o = int2(r.xy);\n\
    float d00 = res.data_atlas.read(uint2(uint(o.x + c0.x), uint(o.y + c0.y)), 0).x;\n\
    float d10 = res.data_atlas.read(uint2(uint(o.x + c1.x), uint(o.y + c0.y)), 0).x;\n\
    float d01 = res.data_atlas.read(uint2(uint(o.x + c0.x), uint(o.y + c1.y)), 0).x;\n\
    float d11 = res.data_atlas.read(uint2(uint(o.x + c1.x), uint(o.y + c1.y)), 0).x;\n\
    return mix(mix(d00, d10, fr.x), mix(d01, d11, fr.x), fr.y);\n\
}\n\
inline float4 _morf_sample_image(thread const _MorfRes& res, float2 uv) {\n\
    float4 r = res.styles[res.hdr_base + 3u];\n\
    if (r.z <= 0.0f || r.w <= 0.0f) return float4(0.0f);\n\
    float2 p = clamp(uv, float2(0.0f), float2(1.0f)) * r.zw - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int2 hi = int2(r.zw) - int2(1), fli = int2(fl), c0 = clamp(fli, int2(0), hi), c1 = clamp(fli + int2(1), int2(0), hi), o = int2(r.xy);\n\
    float4 t00 = res.images.read(uint2(uint(o.x + c0.x), uint(o.y + c0.y)), 0);\n\
    float4 t10 = res.images.read(uint2(uint(o.x + c1.x), uint(o.y + c0.y)), 0);\n\
    float4 t01 = res.images.read(uint2(uint(o.x + c0.x), uint(o.y + c1.y)), 0);\n\
    float4 t11 = res.images.read(uint2(uint(o.x + c1.x), uint(o.y + c1.y)), 0);\n\
    float4 l00 = float4(_morf_srgb_lin(t00.rgb), t00.a), l10 = float4(_morf_srgb_lin(t10.rgb), t10.a);\n\
    float4 l01 = float4(_morf_srgb_lin(t01.rgb), t01.a), l11 = float4(_morf_srgb_lin(t11.rgb), t11.a);\n\
    return mix(mix(l00, l10, float4(fr.x)), mix(l01, l11, float4(fr.x)), float4(fr.y));\n\
}\n\
inline float4 _morf_sample_image_linear(thread const _MorfRes& res, float2 uv) {\n\
    float4 r = res.styles[res.hdr_base + 3u];\n\
    if (r.z <= 0.0f || r.w <= 0.0f) return float4(0.0f);\n\
    float2 p = clamp(uv, float2(0.0f), float2(1.0f)) * r.zw - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int2 hi = int2(r.zw) - int2(1), fli = int2(fl), c0 = clamp(fli, int2(0), hi), c1 = clamp(fli + int2(1), int2(0), hi), o = int2(r.xy);\n\
    float4 t00 = res.images.read(uint2(uint(o.x + c0.x), uint(o.y + c0.y)), 0);\n\
    float4 t10 = res.images.read(uint2(uint(o.x + c1.x), uint(o.y + c0.y)), 0);\n\
    float4 t01 = res.images.read(uint2(uint(o.x + c0.x), uint(o.y + c1.y)), 0);\n\
    float4 t11 = res.images.read(uint2(uint(o.x + c1.x), uint(o.y + c1.y)), 0);\n\
    return mix(mix(t00, t10, float4(fr.x)), mix(t01, t11, float4(fr.x)), float4(fr.y));\n\
}\n\
inline float4 _morf_sample_ramp(thread const _MorfRes& res, float t) {\n\
    float4 info = res.styles[res.hdr_base + 4u];\n\
    if (info.y < 0.5f) return float4(0.0f);\n\
    float fx = clamp(t, 0.0f, 1.0f) * 255.0f, fl = floor(fx), fr = fx - fl;\n\
    int fli = int(fl), x0 = clamp(fli, 0, 255), x1 = clamp(fli + 1, 0, 255), row = clamp(int(info.x), 0, 255);\n\
    float4 a = res.color_ramp.read(uint2(uint(x0), uint(row)), 0);\n\
    float4 b = res.color_ramp.read(uint2(uint(x1), uint(row)), 0);\n\
    return mix(a, b, float4(fr));\n\
}\n";

const EFFECT_HELPERS: &str = "\
struct _MorfEffectSrc { texture2d<float> src; float2 size; uint mirror; };\n\
inline int _morf_coord(int c, int n, uint mirror) {\n\
    if (n <= 1) return 0;\n\
    if (mirror == 0u) return clamp(c, 0, n - 1);\n\
    int p2 = 2 * n;\n\
    int m = ((c % p2) + p2) % p2;\n\
    return m >= n ? (p2 - 1 - m) : m;\n\
}\n\
inline float4 _morf_sample_effect(thread const _MorfEffectSrc& es, float2 uv) {\n\
    int w = max(int(es.size.x), 1), h = max(int(es.size.y), 1);\n\
    float2 p = uv * es.size - 0.5f;\n\
    float2 fl = floor(p), fr = p - fl;\n\
    int x0 = _morf_coord(int(fl.x), w, es.mirror), x1 = _morf_coord(int(fl.x) + 1, w, es.mirror);\n\
    int y0 = _morf_coord(int(fl.y), h, es.mirror), y1 = _morf_coord(int(fl.y) + 1, h, es.mirror);\n\
    float4 c00 = es.src.read(uint2(uint(x0), uint(y0)), 0), c10 = es.src.read(uint2(uint(x1), uint(y0)), 0);\n\
    float4 c01 = es.src.read(uint2(uint(x0), uint(y1)), 0), c11 = es.src.read(uint2(uint(x1), uint(y1)), 0);\n\
    return mix(mix(c00, c10, float4(fr.x)), mix(c01, c11, float4(fr.x)), float4(fr.y));\n\
}\n";

fn dialect(is_effect: bool, use_res: bool) -> Dialect {
    let (ctx_param, ctx_arg) = if is_effect {
        (", thread const _MorfEffectSrc& _es", ", _es")
    } else if use_res {
        (", thread const _MorfRes& _res", ", _res")
    } else {
        ("", "")
    };
    Dialect {
        fn_prefix: "static ",
        shade_params: "thread const _MorfIn& _in, const device float4* _styles, uint _base",
        ctx_param,
        ctx_arg,
        styles_var: "_styles",
        var_init: VarInit::Construct,
        sign_return: SignReturn::Float,
        fract_fn: "_morf_fract",
        round_fn: "rint",
        mix_fn: "mix",
        effect_sample_prefix: "_es, ",
        res_sample_prefix: "_res, ",
        loop_attr: no_loop_attr,
    }
}

/// Fill module as self-contained MSL 2.1+ fragment source (`fs_main`).
#[must_use]
pub fn msl(m: &Module) -> String {
    let mut s = String::from(COMMON_PRELUDE);
    s.push_str("struct Prim { float4 rect; uint4 meta; };\nstruct VsOut { float4 pos [[position]]; float2 local_px; uint inst [[flat]]; };\n");
    let use_res = m.uses_resources();
    if use_res {
        s.push_str(FILL_RES_HELPERS);
    }
    emit_funcs(&mut s, m, &dialect(false, use_res));
    let extra_tex = if use_res {
        ", texture2d<float> color_ramp [[texture(1)]], texture2d<float> images [[texture(3)]], texture2d<float> data_atlas [[texture(4)]]"
    } else {
        ""
    };
    let _ = writeln!(
        s,
        "fragment float4 fs_main(VsOut in [[stage_in]], const device Prim* prims [[buffer(0)]], const device float4* styles [[buffer(1)]]{extra_tex}) {{"
    );
    s.push_str(
        "    Prim pr = prims[in.inst];\n\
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
                float4 radii = clamp(styles[s3 + 1u], float4(0.0f), float4(hmin));\n\
                float r = in.local_px.y >= 0.0f ? (in.local_px.x >= 0.0f ? radii.z : radii.w) : (in.local_px.x >= 0.0f ? radii.y : radii.x);\n\
                uint base = s3 + 5u;\n",
        );
    } else {
        s.push_str(
            "    float2 pointer = float2(0.0f);\n\
                float hovered = 0.0f;\n\
                float param = float(pr.meta.x >> 16u) * (1.0f / 256.0f);\n\
                float r = min(param, hmin);\n\
                float4 radii = float4(r);\n\
                uint base = s3 + 1u;\n",
        );
    }
    s.push_str(
        "    float sd = _morf_sd_box(in.local_px, hs, r);\n\
            float t = clamp(0.5f - sd, 0.0f, 1.0f);\n\
            float cov = t * t * (3.0f - 2.0f * t);\n\
            float time = as_type<float>(pr.meta.w);\n\
            float2 local = in.local_px + hs;\n\
            float2 uv = local / size;\n\
            _MorfIn mi = { local, size, uv, sd, cov, time, scale, pointer, hovered, radii };\n",
    );
    if use_res {
        s.push_str("    _MorfRes res = { styles, s3, color_ramp, images, data_atlas };\n    float4 col = _shade(mi, styles, base, res) * cov;\n");
    } else {
        s.push_str("    float4 col = _shade(mi, styles, base) * cov;\n");
    }
    s.push_str(
        "    uint mz = pr.meta.z & 0x0fffffffu;\n\
            if (mz != 0u) {\n\
                float4 cl = styles[(mz - 1u) * 3u];\n\
                float2 p = in.pos.xy;\n\
                if (p.x < cl.x || p.y < cl.y || p.x >= cl.x + cl.z || p.y >= cl.y + cl.w) col = float4(0.0f);\n\
            }\n\
            return col;\n\
        }\n",
    );
    s
}

/// Effect module as self-contained MSL 2.1+ fragment source (`effect_fs`) for `post.metal::post_vs`.
#[must_use]
pub fn msl_effect(m: &Module) -> String {
    let mut s = String::from(COMMON_PRELUDE);
    s.push_str("struct PostVsOut { float4 pos [[position]]; };\nstruct EffectPush { float4 a; uint4 b; };\n");
    s.push_str(EFFECT_HELPERS);
    emit_funcs(&mut s, m, &dialect(true, false));
    s.push_str(
        "fragment float4 effect_fs(PostVsOut in [[stage_in]], constant EffectPush& pc [[buffer(0)]], const device float4* styles [[buffer(1)]], texture2d<float> src [[texture(0)]]) {\n\
            float2 size = pc.a.xy;\n\
            float2 local = in.pos.xy;\n\
            float2 uv = local / max(size, float2(1.0f));\n\
            _MorfIn mi = { local, size, uv, 0.0f, 1.0f, pc.a.z, pc.a.w, float2(0.0f), 0.0f, float4(0.0f) };\n\
            _MorfEffectSrc es = { src, size, pc.b.y };\n\
            return _shade(mi, styles, pc.b.x, es);\n\
        }\n",
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile;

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
        let out = msl(&compile(src).expect("compile sampling shader"));
        assert_eq!(
            out.matches("fli = int2(fl), c0 = clamp(fli, int2(0), hi), c1 = clamp(fli + int2(1), int2(0), hi)")
                .count(),
            3,
            "_morf_sample_data, _morf_sample_image, and _morf_sample_image_linear must clamp fl and fl + 1 independently:\n{out}"
        );
        assert!(
            out.contains("int fli = int(fl), x0 = clamp(fli, 0, 255), x1 = clamp(fli + 1, 0, 255)"),
            "_morf_sample_ramp must clamp fl and fl + 1 independently:\n{out}"
        );
        assert!(
            !out.contains("c0 + int2(1)") && !out.contains("x0 + 1"),
            "MSL sample helpers must not derive second tap from clamped c0/x0:\n{out}"
        );
    }
}
