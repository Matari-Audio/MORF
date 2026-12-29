//! Shared C-family (MSL / HLSL) IR-to-source emitter.
//!
//! Keeps type names, literal formatting, swizzles, function emission, statement lowering, and
//! expression/builtin lowering in one place while [`crate::msl`] and [`crate::hlsl`] supply
//! target-specific preludes, resource bindings, entry points, and syntax deltas via [`Dialect`].

use std::fmt::Write;

use crate::ir::{BinOp, Builtin, Func, In, Module, Op, Stmt, Ty, live};

/// Local variable zero-initialization syntax.
#[derive(Debug, Clone, Copy)]
pub(crate) enum VarInit {
    /// MSL constructor form: `float2 x0 = float2(0.0f);`
    Construct,
    /// HLSL cast form: `float2 x0 = (float2)0.0f;`
    Cast,
}

/// Return type convention for `sign(x)`.
#[derive(Debug, Clone, Copy)]
pub(crate) enum SignReturn {
    /// Returns the operand's float/vector type directly (MSL).
    Float,
    /// Returns integer lane(s) and requires an explicit cast back to `ty(t)` (HLSL).
    IntCast,
}

/// Target-specific syntax deltas between MSL and HLSL.
pub(crate) struct Dialect {
    /// Function qualifier prefix (`"static "` in MSL, `""` in HLSL).
    pub(crate) fn_prefix: &'static str,
    /// Fixed leading parameter list of `_shade` before any context parameter.
    pub(crate) shade_params: &'static str,
    /// Optional trailing context parameter appended to `_shade` and helpers (with leading `", "`).
    pub(crate) ctx_param: &'static str,
    /// Optional trailing context argument forwarded on helper calls (with leading `", "`).
    pub(crate) ctx_arg: &'static str,
    /// Style buffer identifier read by `Op::Param` (`"_styles"` in MSL, `"styles"` in HLSL).
    pub(crate) styles_var: &'static str,
    /// Zero-initialization syntax for local `var` bindings.
    pub(crate) var_init: VarInit,
    /// Whether `sign(x)` needs an explicit float/vector cast.
    pub(crate) sign_return: SignReturn,
    /// Target intrinsic for `Builtin::Fract`.
    pub(crate) fract_fn: &'static str,
    /// Target intrinsic for `Builtin::Round`.
    pub(crate) round_fn: &'static str,
    /// Target intrinsic for `Builtin::Mix`.
    pub(crate) mix_fn: &'static str,
    /// Leading context argument prefix (with trailing `", "` if non-empty) for `_morf_sample_effect`.
    pub(crate) effect_sample_prefix: &'static str,
    /// Leading context argument prefix (with trailing `", "` if non-empty) for `_morf_sample_{data,image,ramp}`.
    pub(crate) res_sample_prefix: &'static str,
    /// Prefix attribute emitted before `for (...)` (e.g. `"[loop] "` in HLSL, `""` in MSL).
    pub(crate) loop_attr: fn(&Func, u32, &[Stmt]) -> &'static str,
}

pub(crate) fn no_loop_attr(_: &Func, _: u32, _: &[Stmt]) -> &'static str {
    ""
}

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

/// Emits all helper functions (`_f{k}`) and the entry function (`_shade`) of `m`.
pub(crate) fn emit_funcs(s: &mut String, m: &Module, d: &Dialect) {
    let bare_ctx_param = d.ctx_param.strip_prefix(", ").unwrap_or(d.ctx_param);
    for (k, f) in m.funcs.iter().enumerate() {
        if k as u32 == m.entry() {
            let _ = writeln!(
                s,
                "{}float4 _shade({}{}) {{",
                d.fn_prefix, d.shade_params, d.ctx_param
            );
        } else {
            let args: Vec<String> = f
                .args
                .iter()
                .enumerate()
                .map(|(a, t)| format!("{} a{a}", ty(*t)))
                .collect();
            let tail = if bare_ctx_param.is_empty() {
                ""
            } else if args.is_empty() {
                bare_ctx_param
            } else {
                d.ctx_param
            };
            let _ = writeln!(
                s,
                "{}{} _f{k}({}{tail}) {{",
                d.fn_prefix,
                ty(f.ret),
                args.join(", ")
            );
        }
        for (x, t) in f.vars.iter().enumerate() {
            let zero = if *t == Ty::Bool { "false" } else { "0.0f" };
            let name = ty(*t);
            match d.var_init {
                VarInit::Construct => {
                    let _ = writeln!(s, "{name} x{x} = {name}({zero});");
                }
                VarInit::Cast => {
                    let _ = writeln!(s, "{name} x{x} = ({name}){zero};");
                }
            }
        }
        for (v, val) in f.vals.iter().enumerate() {
            if let Op::Arg(a) = val.op {
                let _ = writeln!(s, "const {} v{v} = a{a};", ty(val.ty));
            }
        }
        block(s, f, &f.body, d);
        s.push_str("}\n");
    }
}

fn block(s: &mut String, f: &Func, b: &[Stmt], d: &Dialect) {
    for st in live(b) {
        match st {
            Stmt::Def(v) => {
                let val = &f.vals[*v as usize];
                if !matches!(val.op, Op::Arg(_)) {
                    let _ = writeln!(s, "const {} v{v} = {};", ty(val.ty), expr(f, *v, d));
                }
            }
            Stmt::Store(x, v) => {
                let _ = writeln!(s, "x{x} = v{v};");
            }
            Stmt::If(c, t, e) => {
                let _ = writeln!(s, "if (v{c}) {{");
                block(s, f, t, d);
                if !e.is_empty() {
                    s.push_str("} else {\n");
                    block(s, f, e, d);
                }
                s.push_str("}\n");
            }
            Stmt::Loop {
                var,
                from,
                trips,
                body,
            } => {
                let attr = (d.loop_attr)(f, *trips, body);
                let _ = writeln!(
                    s,
                    "{attr}for (uint _iter{var} = 0u; _iter{var} < {trips}u; _iter{var}++) {{\nx{var} = {} + (float)_iter{var};",
                    num(*from),
                );
                block(s, f, body, d);
                s.push_str("}\n");
            }
            Stmt::Break => s.push_str("break;\n"),
            Stmt::Return(v) => {
                let _ = writeln!(s, "return v{v};");
            }
        }
    }
}

fn expr(f: &Func, v: u32, d: &Dialect) -> String {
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
        Op::Param(o) => format!(
            "{}[_base + {}u]{}",
            d.styles_var,
            o / 4,
            param_swizzle(o % 4, n)
        ),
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
        Op::Builtin(b, args) => emit_builtin(*b, args, t, ty_of(args[0]).n(), d),
        Op::Call(k, args) => {
            let a: Vec<String> = args.iter().map(|&x| format!("v{x}")).collect();
            let bare_ctx = d.ctx_arg.strip_prefix(", ").unwrap_or(d.ctx_arg);
            let tail = if bare_ctx.is_empty() {
                ""
            } else if a.is_empty() {
                bare_ctx
            } else {
                d.ctx_arg
            };
            format!("_f{k}({}{tail})", a.join(", "))
        }
        Op::Sample(uv) => format!("_morf_sample_effect({}v{uv})", d.effect_sample_prefix),
        Op::SampleData(uv) => format!("_morf_sample_data({}v{uv})", d.res_sample_prefix),
        Op::SampleImage(uv) => format!("_morf_sample_image({}v{uv})", d.res_sample_prefix),
        Op::SampleImageLinear(uv) => {
            format!("_morf_sample_image_linear({}v{uv})", d.res_sample_prefix)
        }
        Op::SampleRamp(tv) => format!("_morf_sample_ramp({}v{tv})", d.res_sample_prefix),
    }
}

fn emit_builtin(b: Builtin, args: &[u32], t: Ty, arg0_lanes: usize, d: &Dialect) -> String {
    let a: Vec<String> = args.iter().map(|&x| format!("v{x}")).collect();
    let name = match b {
        Builtin::Abs => "abs",
        Builtin::Floor => "floor",
        Builtin::Ceil => "ceil",
        Builtin::Fract => d.fract_fn,
        Builtin::Sqrt => "sqrt",
        Builtin::InverseSqrt => "rsqrt",
        Builtin::Exp => "exp",
        Builtin::Exp2 => "exp2",
        Builtin::Log => "log",
        Builtin::Log2 => "log2",
        Builtin::Sin => "sin",
        Builtin::Cos => "cos",
        Builtin::Tan => "tan",
        Builtin::Asin => "asin",
        Builtin::Acos => "acos",
        Builtin::Atan => "atan",
        Builtin::Sign => {
            return match d.sign_return {
                SignReturn::Float => format!("sign({})", a[0]),
                SignReturn::IntCast => format!("({})sign({})", ty(t), a[0]),
            };
        }
        Builtin::Trunc => "trunc",
        Builtin::Round => d.round_fn,
        Builtin::Saturate => "saturate",
        Builtin::Min => "min",
        Builtin::Max => "max",
        Builtin::Pow => "pow",
        Builtin::Step => "step",
        Builtin::Atan2 => "atan2",
        Builtin::Clamp => "clamp",
        Builtin::Mix => d.mix_fn,
        Builtin::Smoothstep => "_morf_smoothstep",
        Builtin::Length => {
            return if arg0_lanes == 1 {
                format!("abs({})", a[0])
            } else {
                format!("length({})", a[0])
            };
        }
        Builtin::Distance => {
            return if arg0_lanes == 1 {
                format!("abs({} - {})", a[0], a[1])
            } else {
                format!("distance({}, {})", a[0], a[1])
            };
        }
        Builtin::Dot => {
            return if arg0_lanes == 1 {
                format!("({} * {})", a[0], a[1])
            } else {
                format!("dot({}, {})", a[0], a[1])
            };
        }
        // Lowering enforces `vector(*a)` (`t.n() > 1`) for `normalize`.
        Builtin::Normalize => "normalize",
        Builtin::Cross => "cross",
        Builtin::Reflect => "reflect",
        Builtin::Refract => "refract",
    };
    format!("{name}({})", a.join(", "))
}

#[cfg(test)]
mod tests {
    use crate::{
        ExtendedInputs, Inputs, SampleResources, compile, hlsl, interpret_extended, msl, rt, spirv,
    };

    #[test]
    fn two_texel_edge_clamping_matches_across_cpu_interpreter_and_backends() {
        let data = [0.0f32, 1.0f32];
        let image = [0u8, 0, 0, 255, 255, 255, 255, 255];
        let src = r#"
struct Params { use_image: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    if (p.use_image > 0.5) {
        return sample_image(in.uv);
    }
    let d = sample_data(in.uv);
    return vec4<f32>(d, d, d, 1.0);
}
"#;
        let m = compile(src).expect("compile 2-texel sampler shader");
        let spv = spirv(&m);
        assert_eq!(spv[0], 0x0723_0203, "valid SPIR-V magic");
        let msl_src = msl(&m);
        let hlsl_src = hlsl(&m);
        assert!(!msl_src.contains("c0 + int2(1)"));
        assert!(!hlsl_src.contains("c0 + int2(1, 1)"));

        let res = SampleResources {
            data: &data,
            data_size: [2, 1],
            image: &image,
            image_size: [2, 1],
            ramp: &[],
        };
        for (u, want) in [
            (-0.5f32, 0.0f32),
            (0.0, 0.0),
            (0.1, 0.0),
            (0.25, 0.0),
            (0.5, 0.5),
            (0.75, 1.0),
            (0.9, 1.0),
            (1.0, 1.0),
            (1.5, 1.0),
        ] {
            let rt_d = rt::sample_data(&data, 2, 1, u, 0.5);
            let rt_i = rt::sample_image(&image, 2, 1, u, 0.5);
            assert!(
                (rt_d - want).abs() <= 1e-6,
                "rt::sample_data(u={u}) = {rt_d}, expected {want}"
            );
            assert!(
                (rt_i[0] - want).abs() <= 1e-6,
                "rt::sample_image(u={u}) = {rt_i:?}, expected {want}"
            );
            let ext = ExtendedInputs {
                base: Inputs {
                    local: [u * 2.0, 0.5],
                    size: [2.0, 1.0],
                    uv: [u, 0.5],
                    sdf: -1.0,
                    coverage: 1.0,
                    time: 0.0,
                    scale: 1.0,
                },
                pointer: [0.0; 2],
                hovered: 0.0,
                radii: [0.0; 4],
            };
            let interp_d = interpret_extended(&m, &ext, &res, &[0.0])[0];
            let interp_i = interpret_extended(&m, &ext, &res, &[1.0])[0];
            assert!(
                (interp_d - want).abs() <= 1e-6,
                "interpret sample_data(u={u}) = {interp_d}, expected {want}"
            );
            assert!(
                (interp_i - want).abs() <= 1e-6,
                "interpret sample_image(u={u}) = {interp_i}, expected {want}"
            );
        }
    }

    #[test]
    fn scalar_normalize_is_rejected_and_vector_normalize_emits_directly() {
        let bad = r#"
struct Params { a: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    return vec4<f32>(normalize(p.a));
}
"#;
        assert!(compile(bad).is_err(), "scalar normalize must be rejected");

        let ok = r#"
struct Params { v: vec3<f32> }
fn shade(in: Input, p: Params) -> vec4<f32> {
    return vec4<f32>(normalize(p.v), 1.0);
}
"#;
        let m = compile(ok).expect("compile vector normalize");
        assert!(msl(&m).contains("normalize("));
        assert!(hlsl(&m).contains("normalize("));
    }

    #[test]
    fn rt_sample_image_linear_skips_srgb_decode() {
        let texel = [128u8, 128, 255, 255];
        let lin = rt::sample_image_linear(&texel, 1, 1, 0.5, 0.5);
        let srgb = rt::sample_image(&texel, 1, 1, 0.5, 0.5);
        assert!((lin[0] - 128.0 / 255.0).abs() <= 1e-6);
        assert!((lin[1] - 128.0 / 255.0).abs() <= 1e-6);
        assert!((lin[2] - 1.0).abs() <= 1e-6);
        assert!((lin[3] - 1.0).abs() <= 1e-6);
        assert!((srgb[0] - 0.215_860_5).abs() <= 1e-4);
    }
}
