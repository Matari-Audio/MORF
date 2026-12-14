//! HLSL Shader Model 5.1 / 6.0 back end: emits fill (`hlsl`, `PSMain`) and effect (`hlsl_effect`, `EffectPS`)
//! pixel shaders from the same [`Module`] IR as [`crate::spirv`]. Validated on Linux with DXC (`-T ps_6_0`).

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
    int2 hi = (int2)r.zw - int2(1, 1), c0 = clamp((int2)fl, int2(0, 0), hi), c1 = clamp(c0 + int2(1, 1), int2(0, 0), hi), o = (int2)r.xy;\n\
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
    int2 hi = (int2)r.zw - int2(1, 1), c0 = clamp((int2)fl, int2(0, 0), hi), c1 = clamp(c0 + int2(1, 1), int2(0, 0), hi), o = (int2)r.xy;\n\
    float4 t00 = images.Load(int3(o.x + c0.x, o.y + c0.y, 0)), t10 = images.Load(int3(o.x + c1.x, o.y + c0.y, 0));\n\
    float4 t01 = images.Load(int3(o.x + c0.x, o.y + c1.y, 0)), t11 = images.Load(int3(o.x + c1.x, o.y + c1.y, 0));\n\
    float4 l00 = float4(_morf_srgb_lin(t00.rgb), t00.a), l10 = float4(_morf_srgb_lin(t10.rgb), t10.a);\n\
    float4 l01 = float4(_morf_srgb_lin(t01.rgb), t01.a), l11 = float4(_morf_srgb_lin(t11.rgb), t11.a);\n\
    return lerp(lerp(l00, l10, fr.x), lerp(l01, l11, fr.x), fr.y);\n\
}\n\
float4 _morf_sample_ramp(uint hdr_base, float t) {\n\
    float4 info = styles[hdr_base + 4u];\n\
    if (info.y < 0.5f) return (float4)0.0f;\n\
    float fx = saturate(t) * 255.0f, fl = floor(fx), fr = fx - fl;\n\
    int x0 = clamp((int)fl, 0, 255), x1 = clamp(x0 + 1, 0, 255), row = clamp((int)info.x, 0, 255);\n\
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
    emit_funcs(&mut s, m, use_res);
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
    emit_funcs(&mut s, m, false);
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

fn emit_funcs(s: &mut String, m: &Module, use_res: bool) {
    let hdr_param = if use_res { ", uint _hdr" } else { "" };
    let hdr_arg = if use_res { ", _hdr" } else { "" };
    for (k, f) in m.funcs.iter().enumerate() {
        let entry = k as u32 == m.entry();
        if entry {
            let _ = writeln!(s, "float4 _shade(_MorfIn _in, uint _base{hdr_param}) {{");
        } else {
            let args: Vec<String> = f
                .args
                .iter()
                .enumerate()
                .map(|(a, t)| format!("{} a{a}", ty(*t)))
                .collect();
            let tail = if !use_res {
                ""
            } else if args.is_empty() {
                "uint _hdr"
            } else {
                hdr_param
            };
            let _ = writeln!(s, "{} _f{k}({}{tail}) {{", ty(f.ret), args.join(", "));
        }
        for (x, t) in f.vars.iter().enumerate() {
            let zero = match t {
                Ty::Bool => "false",
                _ => "0.0f",
            };
            let _ = writeln!(s, "{} x{x} = ({}){zero};", ty(*t), ty(*t));
        }
        for (v, val) in f.vals.iter().enumerate() {
            if let Op::Arg(a) = val.op {
                let _ = writeln!(s, "const {} v{v} = a{a};", ty(val.ty));
            }
        }
        block(s, f, &f.body, hdr_arg);
        s.push_str("}\n");
    }
}

/// Maximum constant loop trip count allowed to unroll without `[loop]`.
/// Loops above this trip count, or containing nested loops, calls, or heavy bodies,
/// emit `[loop]` so FXC SM 5.0/5.1 does not blow instruction or temp-register limits.
const HLSL_UNROLL_MAX_TRIPS: f32 = 4.0;
const HLSL_UNROLL_MAX_STMTS: usize = 16;

fn loop_needs_attr(f: &Func, from: f32, to: f32, body: &[Stmt]) -> bool {
    if !from.is_finite() || !to.is_finite() || (to - from) > HLSL_UNROLL_MAX_TRIPS {
        return true;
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
    scan(f, body, &mut stmts)
}

fn block(s: &mut String, f: &Func, b: &[Stmt], hdr_arg: &str) {
    for st in live(b) {
        match st {
            Stmt::Def(v) => {
                let val = &f.vals[*v as usize];
                if !matches!(val.op, Op::Arg(_)) {
                    let _ = writeln!(s, "const {} v{v} = {};", ty(val.ty), expr(f, *v, hdr_arg));
                }
            }
            Stmt::Store(x, v) => {
                let _ = writeln!(s, "x{x} = v{v};");
            }
            Stmt::If(c, t, e) => {
                let _ = writeln!(s, "if (v{c}) {{");
                block(s, f, t, hdr_arg);
                if !e.is_empty() {
                    s.push_str("} else {\n");
                    block(s, f, e, hdr_arg);
                }
                s.push_str("}\n");
            }
            Stmt::Loop {
                var,
                from,
                to,
                body,
            } => {
                let attr = if loop_needs_attr(f, *from, *to, body) {
                    "[loop] "
                } else {
                    ""
                };
                let _ = writeln!(
                    s,
                    "{attr}for (x{var} = {}; x{var} < {}; x{var} += 1.0f) {{",
                    num(*from),
                    num(*to)
                );
                block(s, f, body, hdr_arg);
                s.push_str("}\n");
            }
            Stmt::Break => s.push_str("break;\n"),
            Stmt::Return(v) => {
                let _ = writeln!(s, "return v{v};");
            }
        }
    }
}

fn expr(f: &Func, v: u32, hdr_arg: &str) -> String {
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
        Op::Param(o) => format!("styles[_base + {}u]{}", o / 4, param_swizzle(o % 4, n)),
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
                Builtin::Fract => format!("frac({})", a[0]),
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
                Builtin::Sign => format!("({})sign({})", ty(t), a[0]),
                Builtin::Trunc => format!("trunc({})", a[0]),
                Builtin::Round => format!("round({})", a[0]),
                Builtin::Saturate => format!("saturate({})", a[0]),
                Builtin::Min => format!("min({}, {})", a[0], a[1]),
                Builtin::Max => format!("max({}, {})", a[0], a[1]),
                Builtin::Pow => format!("pow({}, {})", a[0], a[1]),
                Builtin::Step => format!("step({}, {})", a[0], a[1]),
                Builtin::Atan2 => format!("atan2({}, {})", a[0], a[1]),
                Builtin::Clamp => format!("clamp({}, {}, {})", a[0], a[1], a[2]),
                Builtin::Mix => format!("lerp({}, {}, {})", a[0], a[1], a[2]),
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
                        format!("(float)sign({})", a[0])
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
            let tail = if hdr_arg.is_empty() {
                ""
            } else if a.is_empty() {
                &hdr_arg[2..]
            } else {
                hdr_arg
            };
            format!("_f{k}({}{})", a.join(", "), tail)
        }
        Op::Sample(uv) => format!("_morf_sample_effect(v{uv})"),
        Op::SampleData(uv) => format!("_morf_sample_data(_hdr, v{uv})"),
        Op::SampleImage(uv) => format!("_morf_sample_image(_hdr, v{uv})"),
        Op::SampleRamp(tv) => format!("_morf_sample_ramp(_hdr, v{tv})"),
    }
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
}
