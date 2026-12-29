//! IR interpreter: the CPU route after a hot reload, and the oracle the generated Rust is tested against. It
//! evaluates every operation with the f32 operations the Rust back end emits (and the same `rt` maths).

use crate::ir::{BinOp, Builtin, Func, In, Module, Op, Stmt, Ty, live};
use crate::rt;

/// A fill's per-pixel input (morf's `ShaderInput`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Inputs {
    pub local: [f32; 2],
    pub size: [f32; 2],
    pub uv: [f32; 2],
    pub sdf: f32,
    pub coverage: f32,
    pub time: f32,
    pub scale: f32,
}

/// Extended per-pixel inputs (`pointer`, `hovered`, per-corner `radii`) for [`interpret_extended`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ExtendedInputs {
    pub base: Inputs,
    pub pointer: [f32; 2],
    pub hovered: f32,
    pub radii: [f32; 4],
}

/// Sampled resources (`sample_data`, `sample_image`, `sample_ramp`) for [`interpret_extended`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SampleResources<'a> {
    pub data: &'a [f32],
    pub data_size: [u32; 2],
    pub image: &'a [u8],
    pub image_size: [u32; 2],
    pub ramp: &'a [[f32; 4]],
}

/// Runs `shade` for one pixel: premultiplied linear RGBA.
#[must_use]
pub fn interpret(m: &Module, input: &Inputs, params: &[f32]) -> [f32; 4] {
    let ext = ExtendedInputs {
        base: *input,
        ..ExtendedInputs::default()
    };
    call(
        m,
        m.entry(),
        &[],
        &ext,
        &SampleResources::default(),
        params,
        &|_| [0.0; 4],
    )
}

/// Runs `shade` for one pixel with extended inputs (`pointer`, `hovered`, `radii`) and sampled resources.
#[must_use]
pub fn interpret_extended(
    m: &Module,
    input: &ExtendedInputs,
    res: &SampleResources<'_>,
    params: &[f32],
) -> [f32; 4] {
    call(m, m.entry(), &[], input, res, params, &|_| [0.0; 4])
}

/// Runs an effect's `shade` for one pixel with `sample(uv)`.
#[must_use]
pub fn interpret_effect(
    m: &Module,
    input: &Inputs,
    params: &[f32],
    sample: &dyn Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    let ext = ExtendedInputs {
        base: *input,
        ..ExtendedInputs::default()
    };
    call(
        m,
        m.entry(),
        &[],
        &ext,
        &SampleResources::default(),
        params,
        sample,
    )
}

enum Flow {
    Next,
    Break,
    Ret([f32; 4]),
}

struct Frame<'a> {
    m: &'a Module,
    f: &'a Func,
    vals: Vec<[f32; 4]>,
    vars: Vec<[f32; 4]>,
    input: &'a ExtendedInputs,
    res: &'a SampleResources<'a>,
    params: &'a [f32],
    sample: &'a dyn Fn([f32; 2]) -> [f32; 4],
}

fn call(
    m: &Module,
    k: u32,
    args: &[[f32; 4]],
    input: &ExtendedInputs,
    res: &SampleResources<'_>,
    params: &[f32],
    sample: &dyn Fn([f32; 2]) -> [f32; 4],
) -> [f32; 4] {
    let f = &m.funcs[k as usize];
    let mut fr = Frame {
        m,
        f,
        vals: vec![[0.0; 4]; f.vals.len()],
        vars: vec![[0.0; 4]; f.vars.len()],
        input,
        res,
        params,
        sample,
    };
    for (v, val) in f.vals.iter().enumerate() {
        if let Op::Arg(a) = val.op {
            fr.vals[v] = args[a as usize];
        }
    }
    match fr.block(&f.body) {
        Flow::Ret(v) => v,
        _ => [0.0; 4],
    }
}

const fn b(x: bool) -> [f32; 4] {
    [if x { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0]
}

/// Scalar componentwise `op` on `a` (mirrors `rust::scalar`).
fn scalar(op: Builtin, a: &[f32]) -> f32 {
    let (x, y, z) = (
        a[0],
        a.get(1).copied().unwrap_or(0.0),
        a.get(2).copied().unwrap_or(0.0),
    );
    match op {
        Builtin::Abs => x.abs(),
        Builtin::Floor => x.floor(),
        Builtin::Ceil => x.ceil(),
        Builtin::Sqrt => x.sqrt(),
        Builtin::Exp => x.exp(),
        Builtin::Exp2 => x.exp2(),
        Builtin::Log => x.ln(),
        Builtin::Log2 => x.log2(),
        Builtin::Sin => x.sin(),
        Builtin::Cos => x.cos(),
        Builtin::Tan => x.tan(),
        Builtin::Asin => x.asin(),
        Builtin::Acos => x.acos(),
        Builtin::Atan => x.atan(),
        Builtin::Trunc => x.trunc(),
        Builtin::Round => x.round_ties_even(),
        Builtin::Fract => rt::fract(x),
        Builtin::InverseSqrt => rt::inverse_sqrt(x),
        Builtin::Sign => rt::sign(x),
        Builtin::Saturate => rt::clamp(x, 0.0, 1.0),
        Builtin::Min => x.min(y),
        Builtin::Max => x.max(y),
        Builtin::Pow => x.powf(y),
        Builtin::Atan2 => x.atan2(y),
        Builtin::Step => rt::step(x, y),
        Builtin::Clamp => rt::clamp(x, y, z),
        Builtin::Mix => rt::mix(x, y, z),
        Builtin::Smoothstep => rt::smoothstep(x, y, z),
        _ => 0.0,
    }
}

impl Frame<'_> {
    fn block(&mut self, stmts: &[Stmt]) -> Flow {
        for s in live(stmts) {
            match s {
                Stmt::Def(v) => {
                    if !matches!(self.f.vals[*v as usize].op, Op::Arg(_)) {
                        self.vals[*v as usize] = self.eval(*v);
                    }
                }
                Stmt::Store(x, v) => self.vars[*x as usize] = self.vals[*v as usize],
                Stmt::If(c, t, e) => {
                    let flow = if self.vals[*c as usize][0] != 0.0 {
                        self.block(t)
                    } else {
                        self.block(e)
                    };
                    if !matches!(flow, Flow::Next) {
                        return flow;
                    }
                }
                Stmt::Loop {
                    var,
                    from,
                    trips,
                    body,
                } => {
                    for iter in 0..*trips {
                        self.vars[*var as usize][0] = *from + iter as f32;
                        match self.block(body) {
                            Flow::Next => {}
                            Flow::Break => break,
                            r @ Flow::Ret(_) => return r,
                        }
                    }
                }
                Stmt::Break => return Flow::Break,
                Stmt::Return(v) => return Flow::Ret(self.vals[*v as usize]),
            }
        }
        Flow::Next
    }

    fn eval(&self, v: u32) -> [f32; 4] {
        let val = &self.f.vals[v as usize];
        let n = val.ty.n();
        let get = |x: u32| self.vals[x as usize];
        let ty = |x: u32| self.f.vals[x as usize].ty;
        let lanes = |e: &dyn Fn(usize) -> f32| -> [f32; 4] {
            std::array::from_fn(|i| if i < n { e(i) } else { 0.0 })
        };
        let ext = self.input;
        let i = &ext.base;
        match &val.op {
            Op::Const(c) => [*c, 0.0, 0.0, 0.0],
            Op::Bool(x) => b(*x),
            Op::Arg(_) => get(v),
            Op::Load(x) => self.vars[*x as usize],
            Op::Input(f) => match f {
                In::Local => [i.local[0], i.local[1], 0.0, 0.0],
                In::Size => [i.size[0], i.size[1], 0.0, 0.0],
                In::Uv => [i.uv[0], i.uv[1], 0.0, 0.0],
                In::Sdf => [i.sdf, 0.0, 0.0, 0.0],
                In::Coverage => [i.coverage, 0.0, 0.0, 0.0],
                In::Time => [i.time, 0.0, 0.0, 0.0],
                In::Scale => [i.scale, 0.0, 0.0, 0.0],
                In::Pointer => [ext.pointer[0], ext.pointer[1], 0.0, 0.0],
                In::Hovered => [ext.hovered, 0.0, 0.0, 0.0],
                In::Radii => ext.radii,
            },
            Op::Param(o) => lanes(&|k| self.params.get(*o as usize + k).copied().unwrap_or(0.0)),
            Op::Construct(parts) => {
                let comps: Vec<f32> = parts
                    .iter()
                    .flat_map(|&p| get(p).into_iter().take(ty(p).n()))
                    .collect();
                lanes(&|k| comps[k])
            }
            Op::Swizzle(x, idx) => lanes(&|k| get(*x)[usize::from(idx[k])]),
            Op::Neg(x) => lanes(&|k| -get(*x)[k]),
            Op::Not(x) => b(get(*x)[0] == 0.0),
            Op::Bin(op, a, c) => {
                let (x, y) = (get(*a), get(*c));
                let bool_eq = ty(*a) == Ty::Bool;
                match op {
                    BinOp::Add => lanes(&|k| x[k] + y[k]),
                    BinOp::Sub => lanes(&|k| x[k] - y[k]),
                    BinOp::Mul => lanes(&|k| x[k] * y[k]),
                    BinOp::Div => lanes(&|k| x[k] / y[k]),
                    BinOp::Rem => lanes(&|k| x[k] % y[k]),
                    BinOp::Lt => b(x[0] < y[0]),
                    BinOp::Le => b(x[0] <= y[0]),
                    BinOp::Gt => b(x[0] > y[0]),
                    BinOp::Ge => b(x[0] >= y[0]),
                    BinOp::Eq => b(if bool_eq {
                        (x[0] != 0.0) == (y[0] != 0.0)
                    } else {
                        x[0] == y[0]
                    }),
                    BinOp::Ne => b(if bool_eq {
                        (x[0] != 0.0) != (y[0] != 0.0)
                    } else {
                        x[0] != y[0]
                    }),
                    BinOp::And => b(x[0] != 0.0 && y[0] != 0.0),
                    BinOp::Or => b(x[0] != 0.0 || y[0] != 0.0),
                }
            }
            Op::Select { cond, t, f } => {
                if get(*cond)[0] != 0.0 {
                    get(*t)
                } else {
                    get(*f)
                }
            }
            Op::Builtin(op, args) => {
                let a = |k: usize| get(args[k]);
                let an = ty(args[0]).n();
                match op {
                    Builtin::Length => [rt::length(a(0), an), 0.0, 0.0, 0.0],
                    Builtin::Distance => [rt::distance(a(0), a(1), an), 0.0, 0.0, 0.0],
                    Builtin::Dot => [rt::dot(a(0), a(1), an), 0.0, 0.0, 0.0],
                    Builtin::Normalize => rt::normalize(a(0), n),
                    Builtin::Cross => rt::cross(a(0), a(1)),
                    Builtin::Reflect => rt::reflect(a(0), a(1), n),
                    Builtin::Refract => rt::refract(a(0), a(1), a(2)[0], n),
                    _ => lanes(&|k| {
                        let xs: Vec<f32> = args.iter().map(|&x| get(x)[k]).collect();
                        scalar(*op, &xs)
                    }),
                }
            }
            Op::Call(k, args) => {
                let a: Vec<[f32; 4]> = args.iter().map(|&x| get(x)).collect();
                call(
                    self.m,
                    *k,
                    &a,
                    self.input,
                    self.res,
                    self.params,
                    self.sample,
                )
            }
            Op::Sample(uv) => {
                let u = get(*uv);
                (self.sample)([u[0], u[1]])
            }
            Op::SampleData(uv) => {
                let u = get(*uv);
                [
                    rt::sample_data(
                        self.res.data,
                        self.res.data_size[0],
                        self.res.data_size[1],
                        u[0],
                        u[1],
                    ),
                    0.0,
                    0.0,
                    0.0,
                ]
            }
            Op::SampleImage(uv) => {
                let u = get(*uv);
                rt::sample_image(
                    self.res.image,
                    self.res.image_size[0],
                    self.res.image_size[1],
                    u[0],
                    u[1],
                )
            }
            Op::SampleImageLinear(uv) => {
                let u = get(*uv);
                rt::sample_image_linear(
                    self.res.image,
                    self.res.image_size[0],
                    self.res.image_size[1],
                    u[0],
                    u[1],
                )
            }
            Op::SampleRamp(t) => rt::sample_ramp(self.res.ramp, get(*t)[0]),
        }
    }
}
