//! Metal Shading Language (MSL 2.1+) back end: emits fill (`msl`, `fs_main`) and effect (`msl_effect`,
//! `effect_fs`) fragment modules from the same [`Module`] IR as [`crate::spirv`].

use std::fmt::Write;

use crate::ir::{BinOp, Builtin, Func, In, Module, Op, Stmt, Ty, live};

fn ty(t: Ty) -> &'static str {
    match t {
        Ty::Bool => "bool",
        Ty::F32 => "float",
        Ty::V2 => "float2",
        Ty::V3 => "float3",
        Ty::V4 => "float4",
    }
}

fn num(v: f32) -> String {
    if v.is_finite() {
        format!("{v:?}f")
    } else {
        "0.0f".into()
    }
}

fn swizzle(idx: &[u8]) -> String {
    idx.iter()
        .map(|&i| match i {
            0 => 'x',
            1 => 'y',
            2 => 'z',
            _ => 'w',
        })
        .collect()
}

fn param_swizzle(lane: u32, n: usize) -> &'static str {
    match (lane, n) {
        (0, 1) => ".x",
        (1, 1) => ".y",
        (2, 1) => ".z",
        (3, 1) => ".w",
        (0, 2) => ".xy",
        (1, 2) => ".yz",
        (2, 2) => ".zw",
        (0, 3) => ".xyz",
        (1, 3) => ".yzw",
        _ => "",
    }
}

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
    int2 hi = int2(r.zw) - int2(1), c0 = clamp(int2(fl), int2(0), hi), c1 = clamp(c0 + int2(1), int2(0), hi), o = int2(r.xy);\n\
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
    int2 hi = int2(r.zw) - int2(1), c0 = clamp(int2(fl), int2(0), hi), c1 = clamp(c0 + int2(1), int2(0), hi), o = int2(r.xy);\n\
    float4 t00 = res.images.read(uint2(uint(o.x + c0.x), uint(o.y + c0.y)), 0);\n\
    float4 t10 = res.images.read(uint2(uint(o.x + c1.x), uint(o.y + c0.y)), 0);\n\
    float4 t01 = res.images.read(uint2(uint(o.x + c0.x), uint(o.y + c1.y)), 0);\n\
    float4 t11 = res.images.read(uint2(uint(o.x + c1.x), uint(o.y + c1.y)), 0);\n\
    float4 l00 = float4(_morf_srgb_lin(t00.rgb), t00.a), l10 = float4(_morf_srgb_lin(t10.rgb), t10.a);\n\
    float4 l01 = float4(_morf_srgb_lin(t01.rgb), t01.a), l11 = float4(_morf_srgb_lin(t11.rgb), t11.a);\n\
    return mix(mix(l00, l10, float4(fr.x)), mix(l01, l11, float4(fr.x)), float4(fr.y));\n\
}\n\
inline float4 _morf_sample_ramp(thread const _MorfRes& res, float t) {\n\
    float4 info = res.styles[res.hdr_base + 4u];\n\
    if (info.y < 0.5f) return float4(0.0f);\n\
    float fx = clamp(t, 0.0f, 1.0f) * 255.0f, fl = floor(fx), fr = fx - fl;\n\
    int x0 = clamp(int(fl), 0, 255), x1 = clamp(x0 + 1, 0, 255), row = clamp(int(info.x), 0, 255);\n\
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

/// Fill module as self-contained MSL 2.1+ fragment source (`fs_main`).
#[must_use]
pub fn msl(m: &Module) -> String {
    let mut s = String::from(COMMON_PRELUDE);
    s.push_str("struct Prim { float4 rect; uint4 meta; };\nstruct VsOut { float4 pos [[position]]; float2 local_px; uint inst [[flat]]; };\n");
    let use_res = m.uses_resources();
    if use_res {
        s.push_str(FILL_RES_HELPERS);
    }
    emit_funcs(&mut s, m, false, use_res);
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
    emit_funcs(&mut s, m, true, false);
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

fn emit_funcs(s: &mut String, m: &Module, is_effect: bool, use_res: bool) {
    let ctx_param = if is_effect {
        ", thread const _MorfEffectSrc& _es"
    } else if use_res {
        ", thread const _MorfRes& _res"
    } else {
        ""
    };
    let ctx_arg = if is_effect {
        ", _es"
    } else if use_res {
        ", _res"
    } else {
        ""
    };
    for (k, f) in m.funcs.iter().enumerate() {
        let entry = k as u32 == m.entry();
        if entry {
            let _ = writeln!(
                s,
                "static float4 _shade(thread const _MorfIn& _in, const device float4* _styles, uint _base{ctx_param}) {{"
            );
        } else {
            let args: Vec<String> = f
                .args
                .iter()
                .enumerate()
                .map(|(a, t)| format!("{} a{a}", ty(*t)))
                .collect();
            let sep = if args.is_empty() { "" } else { ", " };
            let tail = if ctx_param.is_empty() {
                ""
            } else {
                &ctx_param[2..]
            };
            let _ = writeln!(
                s,
                "static {} _f{k}({}{}{}) {{",
                ty(f.ret),
                args.join(", "),
                if tail.is_empty() { "" } else { sep },
                tail
            );
        }
        for (x, t) in f.vars.iter().enumerate() {
            let zero = match t {
                Ty::Bool => "false",
                _ => "0.0f",
            };
            let _ = writeln!(s, "{} x{x} = {}({zero});", ty(*t), ty(*t));
        }
        for (v, val) in f.vals.iter().enumerate() {
            if let Op::Arg(a) = val.op {
                let _ = writeln!(s, "const {} v{v} = a{a};", ty(val.ty));
            }
        }
        block(s, f, &f.body, ctx_arg);
        s.push_str("}\n");
    }
}

fn block(s: &mut String, f: &Func, b: &[Stmt], ctx_arg: &str) {
    for st in live(b) {
        match st {
            Stmt::Def(v) => {
                let val = &f.vals[*v as usize];
                if !matches!(val.op, Op::Arg(_)) {
                    let _ = writeln!(s, "const {} v{v} = {};", ty(val.ty), expr(f, *v, ctx_arg));
                }
            }
            Stmt::Store(x, v) => {
                let _ = writeln!(s, "x{x} = v{v};");
            }
            Stmt::If(c, t, e) => {
                let _ = writeln!(s, "if (v{c}) {{");
                block(s, f, t, ctx_arg);
                if !e.is_empty() {
                    s.push_str("} else {\n");
                    block(s, f, e, ctx_arg);
                }
                s.push_str("}\n");
            }
            Stmt::Loop {
                var,
                from,
                to,
                body,
            } => {
                let _ = writeln!(
                    s,
                    "for (x{var} = {}; x{var} < {}; x{var} += 1.0f) {{",
                    num(*from),
                    num(*to)
                );
                block(s, f, body, ctx_arg);
                s.push_str("}\n");
            }
            Stmt::Break => s.push_str("break;\n"),
            Stmt::Return(v) => {
                let _ = writeln!(s, "return v{v};");
            }
        }
    }
}

fn expr(f: &Func, v: u32, ctx_arg: &str) -> String {
    let val = &f.vals[v as usize];
    let (t, n) = (val.ty, val.ty.n());
    let ty_of = |x: u32| f.vals[x as usize].ty;
    match &val.op {
        Op::Const(c) => num(*c),
        Op::Bool(b) => b.to_string(),
        Op::Arg(a) => format!("a{a}"),
        Op::Load(x) => format!("x{x}"),
        Op::Input(i) => match i {
            In::Local => "_in.local",
            In::Size => "_in.size",
            In::Uv => "_in.uv",
            In::Sdf => "_in.sdf",
            In::Coverage => "_in.coverage",
            In::Time => "_in.time",
            In::Scale => "_in.scale",
            In::Pointer => "_in.pointer",
            In::Hovered => "_in.hovered",
            In::Radii => "_in.radii",
        }
        .into(),
        Op::Param(o) => format!("_styles[_base + {}u]{}", o / 4, param_swizzle(o % 4, n)),
        Op::Construct(parts) => {
            if n == 1 {
                format!("v{}", parts[0])
            } else {
                let p: Vec<String> = parts.iter().map(|&x| format!("v{x}")).collect();
                format!("{}({})", ty(t), p.join(", "))
            }
        }
        Op::Swizzle(x, idx) => format!("v{x}.{}", swizzle(idx)),
        Op::Neg(x) => format!("(-v{x})"),
        Op::Not(x) => format!("(!v{x})"),
        Op::Bin(BinOp::Rem, a, b) => format!("fmod(v{a}, v{b})"),
        Op::Bin(op, a, b) => {
            let sym = match op {
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "/",
                BinOp::Rem => unreachable!(),
                BinOp::Lt => "<",
                BinOp::Le => "<=",
                BinOp::Gt => ">",
                BinOp::Ge => ">=",
                BinOp::Eq => "==",
                BinOp::Ne => "!=",
                BinOp::And => "&&",
                BinOp::Or => "||",
            };
            format!("(v{a} {sym} v{b})")
        }
        Op::Select { cond, t: a, f: b } => format!("(v{cond} ? v{a} : v{b})"),
        Op::Builtin(b, args) => {
            let a: Vec<String> = args.iter().map(|&x| format!("v{x}")).collect();
            let an = ty_of(args[0]).n();
            match b {
                Builtin::Abs => format!("abs({})", a[0]),
                Builtin::Floor => format!("floor({})", a[0]),
                Builtin::Ceil => format!("ceil({})", a[0]),
                Builtin::Fract => format!("_morf_fract({})", a[0]),
                Builtin::Sqrt => format!("sqrt({})", a[0]),
                Builtin::InverseSqrt => format!("rsqrt({})", a[0]),
                Builtin::Exp => format!("exp({})", a[0]),
                Builtin::Exp2 => format!("exp2({})", a[0]),
                Builtin::Log => format!("log({})", a[0]),
                Builtin::Log2 => format!("log2({})", a[0]),
                Builtin::Sin => format!("sin({})", a[0]),
                Builtin::Cos => format!("cos({})", a[0]),
                Builtin::Tan => format!("tan({})", a[0]),
                Builtin::Asin => format!("asin({})", a[0]),
                Builtin::Acos => format!("acos({})", a[0]),
                Builtin::Atan => format!("atan({})", a[0]),
                Builtin::Sign => format!("sign({})", a[0]),
                Builtin::Trunc => format!("trunc({})", a[0]),
                Builtin::Round => format!("rint({})", a[0]),
                Builtin::Saturate => format!("saturate({})", a[0]),
                Builtin::Min => format!("min({}, {})", a[0], a[1]),
                Builtin::Max => format!("max({}, {})", a[0], a[1]),
                Builtin::Pow => format!("pow({}, {})", a[0], a[1]),
                Builtin::Step => format!("step({}, {})", a[0], a[1]),
                Builtin::Atan2 => format!("atan2({}, {})", a[0], a[1]),
                Builtin::Clamp => format!("clamp({}, {}, {})", a[0], a[1], a[2]),
                Builtin::Mix => format!("mix({}, {}, {})", a[0], a[1], a[2]),
                Builtin::Smoothstep => format!("_morf_smoothstep({}, {}, {})", a[0], a[1], a[2]),
                Builtin::Length => {
                    if an == 1 {
                        format!("abs({})", a[0])
                    } else {
                        format!("length({})", a[0])
                    }
                }
                Builtin::Distance => {
                    if an == 1 {
                        format!("abs({} - {})", a[0], a[1])
                    } else {
                        format!("distance({}, {})", a[0], a[1])
                    }
                }
                Builtin::Dot => {
                    if an == 1 {
                        format!("({} * {})", a[0], a[1])
                    } else {
                        format!("dot({}, {})", a[0], a[1])
                    }
                }
                Builtin::Normalize => {
                    if an == 1 {
                        format!("sign({})", a[0])
                    } else {
                        format!("normalize({})", a[0])
                    }
                }
                Builtin::Cross => format!("cross({}, {})", a[0], a[1]),
                Builtin::Reflect => format!("reflect({}, {})", a[0], a[1]),
                Builtin::Refract => format!("refract({}, {}, {})", a[0], a[1], a[2]),
            }
        }
        Op::Call(k, args) => {
            let a: Vec<String> = args.iter().map(|&x| format!("v{x}")).collect();
            let tail = if ctx_arg.is_empty() {
                ""
            } else if a.is_empty() {
                &ctx_arg[2..]
            } else {
                ctx_arg
            };
            format!("_f{k}({}{})", a.join(", "), tail)
        }
        Op::Sample(uv) => format!("_morf_sample_effect(_es, v{uv})"),
        Op::SampleData(uv) => format!("_morf_sample_data(_res, v{uv})"),
        Op::SampleImage(uv) => format!("_morf_sample_image(_res, v{uv})"),
        Op::SampleRamp(tv) => format!("_morf_sample_ramp(_res, v{tv})"),
    }
}
