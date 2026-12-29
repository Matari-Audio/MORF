//! Rust back end: the module as Rust items (scalar f32 maths, vectors as `[f32; 4]`), compiled with the user's
//! crate. The entry is `fn __shade(i: &morf::ShaderInput, p: &[f32]) -> [f32; 4]`.

use std::fmt::Write;

use crate::ir::{BinOp, Builtin, Func, In, Module, Op, Stmt, Ty, live};

/// Rust for scalar componentwise `b` over scalar expressions `a` (`rt` is the path of the shared maths).
pub(crate) fn scalar(b: Builtin, a: &[String], rt: &str) -> String {
    let (x, y, z) = (
        &a[0],
        a.get(1).map_or("", String::as_str),
        a.get(2).map_or("", String::as_str),
    );
    let m = |f: &str| format!("{x}.{f}()");
    match b {
        Builtin::Abs => m("abs"),
        Builtin::Floor => m("floor"),
        Builtin::Ceil => m("ceil"),
        Builtin::Sqrt => m("sqrt"),
        Builtin::Exp => m("exp"),
        Builtin::Exp2 => m("exp2"),
        Builtin::Log => m("ln"),
        Builtin::Log2 => m("log2"),
        Builtin::Sin => m("sin"),
        Builtin::Cos => m("cos"),
        Builtin::Tan => m("tan"),
        Builtin::Asin => m("asin"),
        Builtin::Acos => m("acos"),
        Builtin::Atan => m("atan"),
        Builtin::Trunc => m("trunc"),
        Builtin::Round => m("round_ties_even"),
        Builtin::Fract => format!("{rt}::fract({x})"),
        Builtin::InverseSqrt => format!("{rt}::inverse_sqrt({x})"),
        Builtin::Sign => format!("{rt}::sign({x})"),
        Builtin::Saturate => format!("{rt}::clamp({x}, 0.0, 1.0)"),
        Builtin::Min => format!("{x}.min({y})"),
        Builtin::Max => format!("{x}.max({y})"),
        Builtin::Pow => format!("{x}.powf({y})"),
        Builtin::Atan2 => format!("{x}.atan2({y})"),
        Builtin::Step => format!("{rt}::step({x}, {y})"),
        Builtin::Clamp => format!("{rt}::clamp({x}, {y}, {z})"),
        Builtin::Mix => format!("{rt}::mix({x}, {y}, {z})"),
        Builtin::Smoothstep => format!("{rt}::smoothstep({x}, {y}, {z})"),
        _ => String::new(),
    }
}

fn ty(t: Ty) -> &'static str {
    match t {
        Ty::Bool => "bool",
        Ty::F32 => "f32",
        _ => "[f32; 4]",
    }
}
fn num(v: f32) -> String {
    format!("f32::from_bits({:#010x})", v.to_bits())
}

/// Component `i` of value `v` of type `t` (a scalar is its own only component).
fn comp(v: u32, t: Ty, i: usize) -> String {
    if t.n() == 1 {
        format!("v{v}")
    } else {
        format!("v{v}[{i}]")
    }
}

/// `[e(0), .., e(n - 1), 0.0, ..]`: a 4-lane vector with `n` live lanes.
fn lanes(n: usize, e: impl Fn(usize) -> String) -> String {
    let parts: Vec<String> = (0..4)
        .map(|i| if i < n { e(i) } else { "0.0".into() })
        .collect();
    format!("[{}]", parts.join(", "))
}

/// The module as Rust items, with the shared maths module `__rt` that `rt_src` holds.
#[must_use]
pub fn rust(m: &Module, rt_src: &str) -> String {
    emit_rust(m, rt_src, false)
}

/// The effect module as Rust items with a `sample(uv)` closure parameter (`morf::EffectFn`).
#[must_use]
pub fn rust_effect(m: &Module, rt_src: &str) -> String {
    emit_rust(m, rt_src, true)
}

fn emit_rust(m: &Module, rt_src: &str, is_effect: bool) -> String {
    let uses_res = m.uses_resources();
    let mut s = format!(
        "#[allow(warnings, clippy::all, clippy::pedantic, clippy::nursery)] mod __rt {{ {rt_src} }}\n"
    );
    for (k, f) in m.funcs.iter().enumerate() {
        let entry = k as u32 == m.entry();
        let sig = if entry {
            if is_effect {
                "__shade(i: &morf::ShaderInput<'_>, p: &[f32], __sample: &dyn Fn([f32; 2]) -> [f32; 4]) -> [f32; 4]".to_owned()
            } else {
                "__shade(i: &morf::ShaderInput<'_>, p: &[f32]) -> [f32; 4]".to_owned()
            }
        } else {
            let mut args: Vec<String> = f
                .args
                .iter()
                .enumerate()
                .map(|(a, t)| format!("a{a}: {}", ty(*t)))
                .collect();
            if uses_res {
                args.push("i: &morf::ShaderInput<'_>".to_owned());
            }
            if is_effect {
                args.push("__sample: &dyn Fn([f32; 2]) -> [f32; 4]".to_owned());
            }
            format!("__f{k}({}) -> {}", args.join(", "), ty(f.ret))
        };
        let _ = writeln!(
            s,
            "#[allow(warnings, clippy::all, clippy::pedantic, clippy::nursery)] fn {sig} {{"
        );
        if entry {
            s.push_str("let __p = |k: usize| p.get(k).copied().unwrap_or(0.0);\n");
        }
        for (x, t) in f.vars.iter().enumerate() {
            let zero = match t {
                Ty::Bool => "false",
                Ty::F32 => "0.0",
                _ => "[0.0; 4]",
            };
            let _ = writeln!(s, "let mut x{x}: {} = {zero};", ty(*t));
        }
        for (v, val) in f.vals.iter().enumerate() {
            if let Op::Arg(a) = val.op {
                let _ = writeln!(s, "let v{v} = a{a};");
            }
        }
        block(&mut s, f, &f.body, is_effect, uses_res);
        s.push_str("}\n");
    }
    s
}

fn block(s: &mut String, f: &Func, b: &[Stmt], is_effect: bool, uses_res: bool) {
    for st in live(b) {
        match st {
            Stmt::Def(v) => {
                if !matches!(f.vals[*v as usize].op, Op::Arg(_)) {
                    let _ = writeln!(s, "let v{v} = {};", expr(f, *v, is_effect, uses_res));
                }
            }
            Stmt::Store(x, v) => {
                let _ = writeln!(s, "x{x} = v{v};");
            }
            Stmt::If(c, t, e) => {
                let _ = writeln!(s, "if v{c} {{");
                block(s, f, t, is_effect, uses_res);
                s.push_str("} else {\n");
                block(s, f, e, is_effect, uses_res);
                s.push_str("}\n");
            }
            Stmt::Loop {
                var,
                from,
                trips,
                body,
            } => {
                let _ = writeln!(
                    s,
                    "for __iter_{var} in 0u32..{trips}u32 {{\nx{var} = {} + (__iter_{var} as f32);",
                    num(*from),
                );
                block(s, f, body, is_effect, uses_res);
                s.push_str("}\n");
            }
            Stmt::Break => s.push_str("break;\n"),
            Stmt::Return(v) => {
                let _ = writeln!(s, "return v{v};");
            }
        }
    }
}

fn expr(f: &Func, v: u32, is_effect: bool, uses_res: bool) -> String {
    let val = &f.vals[v as usize];
    let (t, n) = (val.ty, val.ty.n());
    let ty_of = |x: u32| f.vals[x as usize].ty;
    let wide = |x: u32| {
        if ty_of(x).n() == 1 {
            format!("[v{x}, 0.0, 0.0, 0.0]")
        } else {
            format!("v{x}")
        }
    };
    match &val.op {
        Op::Const(c) => num(*c),
        Op::Bool(b) => b.to_string(),
        Op::Arg(a) => format!("a{a}"),
        Op::Load(x) => format!("x{x}"),
        Op::Input(i) => match i {
            In::Local => "[i.local[0], i.local[1], 0.0, 0.0]".into(),
            In::Size => "[i.size[0], i.size[1], 0.0, 0.0]".into(),
            In::Uv => "[i.uv[0], i.uv[1], 0.0, 0.0]".into(),
            In::Sdf => "i.sdf".into(),
            In::Coverage => "i.coverage".into(),
            In::Time => "i.time".into(),
            In::Scale => "i.scale".into(),
            In::Pointer => "[i.pointer[0], i.pointer[1], 0.0, 0.0]".into(),
            In::Hovered => "i.hovered".into(),
            In::Radii => "i.radii".into(),
        },
        Op::Param(o) => {
            if n == 1 {
                format!("__p({o})")
            } else {
                lanes(n, |i| format!("__p({})", *o as usize + i))
            }
        }
        Op::Construct(parts) => {
            let comps: Vec<String> = parts
                .iter()
                .flat_map(|&p| (0..ty_of(p).n()).map(move |i| (p, i)))
                .map(|(p, i)| comp(p, ty_of(p), i))
                .collect();
            if n == 1 {
                comps[0].clone()
            } else {
                lanes(n, |i| comps[i].clone())
            }
        }
        Op::Swizzle(x, idx) => {
            if idx.len() == 1 {
                format!("v{x}[{}]", idx[0])
            } else {
                lanes(n, |i| format!("v{x}[{}]", idx[i]))
            }
        }
        Op::Neg(x) => {
            if n == 1 {
                format!("-v{x}")
            } else {
                lanes(n, |i| format!("-v{x}[{i}]"))
            }
        }
        Op::Not(x) => format!("!v{x}"),
        Op::Bin(op, a, b) => {
            let sym = match op {
                BinOp::Add => "+",
                BinOp::Sub => "-",
                BinOp::Mul => "*",
                BinOp::Div => "/",
                BinOp::Rem => "%",
                BinOp::Lt => "<",
                BinOp::Le => "<=",
                BinOp::Gt => ">",
                BinOp::Ge => ">=",
                BinOp::Eq => "==",
                BinOp::Ne => "!=",
                BinOp::And => "&&",
                BinOp::Or => "||",
            };
            let ta = ty_of(*a);
            if ta.n() == 1 {
                format!("(v{a} {sym} v{b})")
            } else {
                lanes(n, |i| format!("(v{a}[{i}] {sym} v{b}[{i}])"))
            }
        }
        Op::Select { cond, t: a, f: b } => format!("if v{cond} {{ v{a} }} else {{ v{b} }}"),
        Op::Builtin(b, args) => match b {
            Builtin::Length => format!("__rt::length({}, {})", wide(args[0]), ty_of(args[0]).n()),
            Builtin::Distance => format!(
                "__rt::distance({}, {}, {})",
                wide(args[0]),
                wide(args[1]),
                ty_of(args[0]).n()
            ),
            Builtin::Dot => format!(
                "__rt::dot({}, {}, {})",
                wide(args[0]),
                wide(args[1]),
                ty_of(args[0]).n()
            ),
            Builtin::Normalize => format!("__rt::normalize(v{}, {n})", args[0]),
            Builtin::Cross => format!("__rt::cross(v{}, v{})", args[0], args[1]),
            Builtin::Reflect => format!("__rt::reflect(v{}, v{}, {n})", args[0], args[1]),
            Builtin::Refract => format!(
                "__rt::refract(v{}, v{}, v{}, {n})",
                args[0], args[1], args[2]
            ),
            _ => {
                let at =
                    |i: usize| -> Vec<String> { args.iter().map(|&a| comp(a, t, i)).collect() };
                if n == 1 {
                    scalar(*b, &at(0), "__rt")
                } else {
                    lanes(n, |i| scalar(*b, &at(i), "__rt"))
                }
            }
        },
        Op::Call(k, args) => {
            let mut a: Vec<String> = args.iter().map(|x| format!("v{x}")).collect();
            if uses_res {
                a.push("i".into());
            }
            if is_effect {
                a.push("__sample".into());
            }
            format!("__f{k}({})", a.join(", "))
        }
        Op::Sample(uv) => format!("__sample([v{uv}[0], v{uv}[1]])"),
        Op::SampleData(uv) => {
            format!("__rt::sample_data(i.data, i.data_size[0], i.data_size[1], v{uv}[0], v{uv}[1])")
        }
        Op::SampleImage(uv) => format!(
            "__rt::sample_image(i.image, i.image_size[0], i.image_size[1], v{uv}[0], v{uv}[1])"
        ),
        Op::SampleImageLinear(uv) => format!(
            "__rt::sample_image_linear(i.image, i.image_size[0], i.image_size[1], v{uv}[0], v{uv}[1])"
        ),
        Op::SampleRamp(t) => format!("__rt::sample_ramp(i.ramp, v{t})"),
    }
}
