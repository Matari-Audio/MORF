//! Type checking and lowering from the AST to the IR. Functions are lowered on demand from `shade`, so unused
//! helpers (the prelude's included) cost nothing; a call back into a function still being lowered is recursion.

use std::collections::HashMap;

use crate::Error;
use crate::ir::{BinOp, Builtin, Field, Func, In, Module, Op, Stmt, Ty, Val, Value, falls_through};
use crate::syntax::{Ast, Expr, ExprK, FnDecl, Stmt as S};

#[derive(Debug, Clone, Copy)]
enum Bind {
    Val(Val, Ty),
    Var(u32),
    Input,
    Params,
}

struct Lower<'a> {
    ast: &'a Ast,
    params: Vec<Field>,
    /// Lowered functions, and the index each declaration got (`None` while it is being lowered).
    funcs: Vec<Func>,
    done: HashMap<&'a str, Option<u32>>,
    reads_time: bool,
    reads_pointer: bool,
    reads_radii: bool,
    uses_data: bool,
    uses_image: bool,
    uses_ramp: bool,
    allow_sample: bool,
}

/// One function being lowered: its IR, lexical scopes, loop depth and read-only loop counters.
struct Fx {
    f: Func,
    scopes: Vec<HashMap<String, Bind>>,
    loops: usize,
    counters: Vec<u32>,
}

fn ty_of(name: &str, at: usize) -> Result<Ty, Error> {
    Ok(match name {
        "f32" => Ty::F32,
        "bool" => Ty::Bool,
        "vec2" => Ty::V2,
        "vec3" => Ty::V3,
        "vec4" => Ty::V4,
        _ => return Err(Error::at(at, format!("unknown type `{name}`"))),
    })
}

pub(crate) fn lower(ast: &Ast, allow_sample: bool) -> Result<Module, Error> {
    let mut l = Lower {
        ast,
        params: Vec::new(),
        funcs: Vec::new(),
        done: HashMap::new(),
        reads_time: false,
        reads_pointer: false,
        reads_radii: false,
        uses_data: false,
        uses_image: false,
        uses_ramp: false,
        allow_sample,
    };
    let mut off = 0u32;
    if let Some((_, fields, _)) = ast.structs.iter().find(|s| s.0 == "Params") {
        for (name, ty, at) in fields {
            let ty = ty_of(ty, *at).and_then(|t| {
                if t.is_float() {
                    Ok(t)
                } else {
                    Err(Error::at(*at, "params are f32 or f32 vectors"))
                }
            })?;
            let align = if ty.n() >= 3 { 4 } else { ty.n() as u32 };
            off = off.next_multiple_of(align);
            l.params.push(Field {
                name: name.clone(),
                ty,
                offset: off,
            });
            off += ty.n() as u32;
        }
    }
    let entry = ast
        .fns
        .iter()
        .find(|f| f.name == "shade")
        .ok_or_else(|| Error::at(0, "no `fn shade(in: Input, p: Params) -> vec4<f32>`"))?;
    l.func(entry)?;
    Ok(Module {
        funcs: l.funcs,
        params: l.params,
        param_len: off,
        reads_time: l.reads_time,
        reads_pointer: l.reads_pointer,
        reads_radii: l.reads_radii,
        uses_data: l.uses_data,
        uses_image: l.uses_image,
        uses_ramp: l.uses_ramp,
        is_effect: allow_sample,
    })
}

impl<'a> Lower<'a> {
    /// Lowers `decl` (once) and returns its index.
    fn func(&mut self, decl: &'a FnDecl) -> Result<u32, Error> {
        match self.done.get(decl.name.as_str()) {
            Some(Some(i)) => return Ok(*i),
            Some(None) => {
                return Err(Error::at(
                    decl.at,
                    format!("`{}` is recursive: recursion is not supported", decl.name),
                ));
            }
            None => {}
        }
        self.done.insert(&decl.name, None);
        let entry = decl.name == "shade";
        let ret = decl
            .ret
            .as_deref()
            .ok_or_else(|| Error::at(decl.at, "a function returns a value"))
            .and_then(|r| ty_of(r, decl.at))?;
        if entry && ret != Ty::V4 {
            return Err(Error::at(decl.at, "`shade` returns vec4<f32>"));
        }
        let mut fx = Fx {
            f: Func {
                name: decl.name.clone(),
                args: Vec::new(),
                ret,
                vars: Vec::new(),
                vals: Vec::new(),
                body: Vec::new(),
            },
            scopes: vec![HashMap::new()],
            loops: 0,
            counters: Vec::new(),
        };
        for (name, ty, at) in &decl.params {
            let bind = match (entry, ty.as_str()) {
                (true, "Input") => Bind::Input,
                (true, "Params") => Bind::Params,
                (false, "Input" | "Params") => {
                    return Err(Error::at(
                        *at,
                        "only `shade` takes Input and Params; pass helpers their fields",
                    ));
                }
                _ => {
                    let t = ty_of(ty, *at)?;
                    fx.f.args.push(t);
                    let v = fx.def(&mut Vec::new(), Op::Arg(fx.f.args.len() as u32 - 1), t);
                    Bind::Val(v, t)
                }
            };
            fx.bind(name, bind);
        }
        // Argument values are defined before the body; `Def`s of `Arg` are no-ops in every back end.
        let mut body = Vec::new();
        self.block(&mut fx, &decl.body, &mut body)?;
        if falls_through(&body) {
            return Err(Error::at(
                decl.at,
                format!("`{}` must return on every path", decl.name),
            ));
        }
        fx.f.body = body;
        let i = self.funcs.len() as u32;
        self.funcs.push(fx.f);
        self.done.insert(&decl.name, Some(i));
        Ok(i)
    }

    fn block(&mut self, fx: &mut Fx, stmts: &[S], out: &mut Vec<Stmt>) -> Result<(), Error> {
        fx.scopes.push(HashMap::new());
        for s in stmts {
            self.stmt(fx, s, out)?;
        }
        fx.scopes.pop();
        Ok(())
    }

    fn stmt(&mut self, fx: &mut Fx, s: &S, out: &mut Vec<Stmt>) -> Result<(), Error> {
        match s {
            S::Let {
                name,
                var,
                ty,
                init,
                at,
            } => {
                let want = ty.as_deref().map(|t| ty_of(t, *at)).transpose()?;
                let (v, t) = match init {
                    Some(e) => {
                        let (v, t) = self.expr(fx, e, out)?;
                        let w = want.unwrap_or(t);
                        (self.coerce(fx, out, v, t, Some(w), *at)?, w)
                    }
                    None => {
                        let t = want.ok_or_else(|| {
                            Error::at(*at, "a declaration without a value needs a type")
                        })?;
                        (fx.zero(out, t), t)
                    }
                };
                let bind = if *var {
                    let slot = fx.var(t);
                    out.push(Stmt::Store(slot, v));
                    Bind::Var(slot)
                } else {
                    Bind::Val(v, t)
                };
                fx.bind(name, bind);
            }
            S::Assign {
                name,
                op,
                value,
                at,
            } => {
                let Some(Bind::Var(slot)) = fx.lookup(name) else {
                    return Err(Error::at(*at, format!("`{name}` is not a `var`")));
                };
                if fx.counters.contains(&slot) {
                    return Err(Error::at(*at, "a loop counter is read-only"));
                }
                let ty = fx.f.vars[slot as usize];
                let (mut v, mut t) = self.expr(fx, value, out)?;
                if *op != "=" {
                    let cur = fx.def(out, Op::Load(slot), ty);
                    (v, t) = self.binary(fx, out, &op[..1], (cur, ty), (v, t), *at)?;
                }
                let v = self.coerce(fx, out, v, t, Some(ty), *at)?;
                out.push(Stmt::Store(slot, v));
            }
            S::If { cond, then, els } => {
                let (c, t) = self.expr(fx, cond, out)?;
                if t != Ty::Bool {
                    return Err(Error::at(cond.at, "an `if` needs a bool"));
                }
                let (mut a, mut b) = (Vec::new(), Vec::new());
                self.block(fx, then, &mut a)?;
                self.block(fx, els, &mut b)?;
                out.push(Stmt::If(c, a, b));
            }
            S::For {
                var,
                from,
                to,
                body,
                at,
            } => {
                let (from, to) = (self.constant(from)?, self.constant(to)?);
                if !(to - from).is_finite() || to - from > 65_536.0 {
                    return Err(Error::at(*at, "a loop runs at most 65,536 times"));
                }
                let slot = fx.var(Ty::F32);
                fx.scopes.push(HashMap::new());
                fx.bind(var, Bind::Var(slot));
                fx.counters.push(slot);
                fx.loops += 1;
                let mut b = Vec::new();
                self.block(fx, body, &mut b)?;
                (fx.loops, _) = (fx.loops - 1, fx.counters.pop());
                fx.scopes.pop();
                out.push(Stmt::Loop {
                    var: slot,
                    from,
                    to,
                    body: b,
                });
            }
            S::Break(at) => {
                if fx.loops == 0 {
                    return Err(Error::at(*at, "`break` outside a loop"));
                }
                out.push(Stmt::Break);
            }
            S::Return(e, at) => {
                let e = e.as_ref().ok_or_else(|| Error::at(*at, "return a value"))?;
                let (v, t) = self.expr(fx, e, out)?;
                let v = self.coerce(fx, out, v, t, Some(fx.f.ret), *at)?;
                out.push(Stmt::Return(v));
            }
        }
        Ok(())
    }

    /// Checks `t` against `want`, splatting a scalar into a wanted vector.
    fn coerce(
        &self,
        fx: &mut Fx,
        out: &mut Vec<Stmt>,
        v: Val,
        t: Ty,
        want: Option<Ty>,
        at: usize,
    ) -> Result<Val, Error> {
        match want {
            None => Ok(v),
            Some(w) if w == t => Ok(v),
            Some(w) if t == Ty::F32 && w.n() > 1 => {
                Ok(fx.def(out, Op::Construct(vec![v; w.n()]), w))
            }
            Some(w) => Err(Error::at(at, format!("expected {w:?}, found {t:?}"))),
        }
    }

    /// A loop bound: a number, a negated one, or a module `const` that is one.
    fn constant(&self, e: &Expr) -> Result<f32, Error> {
        match &e.k {
            ExprK::Num(v) => Ok(*v),
            ExprK::Neg(x) => Ok(-self.constant(x)?),
            ExprK::Bin("+", a, b) => Ok(self.constant(a)? + self.constant(b)?),
            ExprK::Name(n) => self
                .ast
                .consts
                .iter()
                .find(|c| c.0 == *n)
                .ok_or_else(|| Error::at(e.at, "a loop needs a constant bound"))
                .and_then(|c| self.constant(&c.1)),
            _ => Err(Error::at(e.at, "a loop needs a constant bound")),
        }
    }

    fn binary(
        &mut self,
        fx: &mut Fx,
        out: &mut Vec<Stmt>,
        op: &str,
        (a, ta): (Val, Ty),
        (b, tb): (Val, Ty),
        at: usize,
    ) -> Result<(Val, Ty), Error> {
        let op = match op {
            "+" => BinOp::Add,
            "-" => BinOp::Sub,
            "*" => BinOp::Mul,
            "/" => BinOp::Div,
            "%" => BinOp::Rem,
            "<" => BinOp::Lt,
            "<=" => BinOp::Le,
            ">" => BinOp::Gt,
            ">=" => BinOp::Ge,
            "==" => BinOp::Eq,
            "!=" => BinOp::Ne,
            "&&" => BinOp::And,
            _ => BinOp::Or,
        };
        match op {
            BinOp::And | BinOp::Or => {
                if ta != Ty::Bool || tb != Ty::Bool {
                    return Err(Error::at(at, "`&&` and `||` take bools"));
                }
                Ok((fx.def(out, Op::Bin(op, a, b), Ty::Bool), Ty::Bool))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne => {
                let ok = (ta == Ty::F32 && tb == Ty::F32)
                    || (ta == Ty::Bool && tb == Ty::Bool && matches!(op, BinOp::Eq | BinOp::Ne));
                if !ok {
                    return Err(Error::at(
                        at,
                        "comparisons take two f32s (or two bools for == and !=)",
                    ));
                }
                Ok((fx.def(out, Op::Bin(op, a, b), Ty::Bool), Ty::Bool))
            }
            _ => {
                let [a, b] = self
                    .unify(fx, out, &[(a, ta), (b, tb)], at)?
                    .try_into()
                    .map_err(|_| Error::at(at, "operands"))?;
                let t = fx.f.vals[a as usize].ty;
                Ok((fx.def(out, Op::Bin(op, a, b), t), t))
            }
        }
    }

    /// Splats scalar operands to the vector type the others share; all must be f32-based.
    fn unify(
        &mut self,
        fx: &mut Fx,
        out: &mut Vec<Stmt>,
        args: &[(Val, Ty)],
        at: usize,
    ) -> Result<Vec<Val>, Error> {
        let n = args.iter().map(|a| a.1.n()).max().unwrap_or(1);
        args.iter()
            .map(|&(v, t)| {
                if !t.is_float() {
                    return Err(Error::at(at, "expected f32 operands"));
                }
                if t.n() == n {
                    Ok(v)
                } else if t.n() == 1 {
                    Ok(fx.def(out, Op::Construct(vec![v; n]), Ty::float(n)))
                } else {
                    Err(Error::at(
                        at,
                        format!("mixed vector sizes {} and {n}", t.n()),
                    ))
                }
            })
            .collect()
    }

    fn expr(&mut self, fx: &mut Fx, e: &Expr, out: &mut Vec<Stmt>) -> Result<(Val, Ty), Error> {
        Ok(match &e.k {
            ExprK::Num(v) => (fx.def(out, Op::Const(*v), Ty::F32), Ty::F32),
            ExprK::Bool(b) => (fx.def(out, Op::Bool(*b), Ty::Bool), Ty::Bool),
            ExprK::Name(n) => match fx.lookup(n) {
                Some(Bind::Val(v, t)) => (v, t),
                Some(Bind::Var(slot)) => {
                    let t = fx.f.vars[slot as usize];
                    (fx.def(out, Op::Load(slot), t), t)
                }
                Some(Bind::Input | Bind::Params) => {
                    return Err(Error::at(e.at, format!("use a field of `{n}`")));
                }
                None => {
                    let c = self
                        .ast
                        .consts
                        .iter()
                        .find(|c| c.0 == *n)
                        .ok_or_else(|| Error::at(e.at, format!("unknown name `{n}`")))?;
                    return self.expr(fx, &c.1, out);
                }
            },
            ExprK::Neg(x) => {
                let (v, t) = self.expr(fx, x, out)?;
                if !t.is_float() {
                    return Err(Error::at(e.at, "`-` takes f32s"));
                }
                (fx.def(out, Op::Neg(v), t), t)
            }
            ExprK::Not(x) => {
                let (v, t) = self.expr(fx, x, out)?;
                if t != Ty::Bool {
                    return Err(Error::at(e.at, "`!` takes a bool"));
                }
                (fx.def(out, Op::Not(v), t), t)
            }
            ExprK::Bin(op, a, b) => {
                let a = self.expr(fx, a, out)?;
                let b = self.expr(fx, b, out)?;
                self.binary(fx, out, op, a, b, e.at)?
            }
            ExprK::Field(base, name) => {
                if let ExprK::Name(n) = &base.k
                    && let Some(b @ (Bind::Input | Bind::Params)) = fx.lookup(n)
                {
                    if let Bind::Input = b {
                        let &(_, f, t) = In::ALL
                            .iter()
                            .find(|f| f.0 == name)
                            .ok_or_else(|| Error::at(e.at, format!("Input has no `{name}`")))?;
                        self.reads_time |= f == In::Time;
                        self.reads_pointer |= matches!(f, In::Pointer | In::Hovered);
                        self.reads_radii |= f == In::Radii;
                        return Ok((fx.def(out, Op::Input(f), t), t));
                    }
                    let f = self
                        .params
                        .iter()
                        .find(|f| f.name == *name)
                        .ok_or_else(|| Error::at(e.at, format!("Params has no `{name}`")))?;
                    let (off, t) = (f.offset, f.ty);
                    return Ok((fx.def(out, Op::Param(off), t), t));
                }
                let (v, t) = self.expr(fx, base, out)?;
                let idx: Option<Vec<u8>> = name
                    .chars()
                    .map(|c| {
                        "xyzw"
                            .find(c)
                            .or_else(|| "rgba".find(c))
                            .map(|i| i as u8)
                            .filter(|&i| usize::from(i) < t.n())
                    })
                    .collect();
                match idx {
                    Some(idx) if t.n() > 1 && (1..=4).contains(&idx.len()) => {
                        let rt = Ty::float(idx.len());
                        (fx.def(out, Op::Swizzle(v, idx), rt), rt)
                    }
                    _ => return Err(Error::at(e.at, format!("no component `{name}` on {t:?}"))),
                }
            }
            ExprK::Call(name, args) => self.call(fx, out, name, args, e.at)?,
        })
    }

    fn call(
        &mut self,
        fx: &mut Fx,
        out: &mut Vec<Stmt>,
        name: &str,
        args: &[Expr],
        at: usize,
    ) -> Result<(Val, Ty), Error> {
        if self.allow_sample && name == "sample" {
            if args.len() != 1 {
                return Err(Error::at(at, "`sample` takes 1 argument"));
            }
            let (uv, ty) = self.expr(fx, &args[0], out)?;
            if ty != Ty::V2 {
                return Err(Error::at(at, "`sample(uv)` takes a vec2<f32>"));
            }
            return Ok((fx.def(out, Op::Sample(uv), Ty::V4), Ty::V4));
        }
        if name == "sample_data" {
            if args.len() != 1 {
                return Err(Error::at(at, "`sample_data(uv)` takes 1 argument"));
            }
            let (uv, t) = self.expr(fx, &args[0], out)?;
            if t != Ty::V2 {
                return Err(Error::at(at, "`sample_data(uv)` expects a vec2<f32>"));
            }
            self.uses_data = true;
            return Ok((fx.def(out, Op::SampleData(uv), Ty::F32), Ty::F32));
        }
        if name == "sample_image" {
            if args.len() != 1 {
                return Err(Error::at(at, "`sample_image(uv)` takes 1 argument"));
            }
            let (uv, t) = self.expr(fx, &args[0], out)?;
            if t != Ty::V2 {
                return Err(Error::at(at, "`sample_image(uv)` expects a vec2<f32>"));
            }
            self.uses_image = true;
            return Ok((fx.def(out, Op::SampleImage(uv), Ty::V4), Ty::V4));
        }
        if name == "sample_ramp" {
            if args.len() != 1 {
                return Err(Error::at(at, "`sample_ramp(t)` takes 1 argument"));
            }
            let (tval, t) = self.expr(fx, &args[0], out)?;
            if t != Ty::F32 {
                return Err(Error::at(at, "`sample_ramp(t)` expects an f32"));
            }
            self.uses_ramp = true;
            return Ok((fx.def(out, Op::SampleRamp(tval), Ty::V4), Ty::V4));
        }
        if name.starts_with("texture") || name.starts_with("sample") {
            return Err(Error::at(
                at,
                format!("`{name}`: textures are not supported in fills"),
            ));
        }
        if name == "shade" {
            return Err(Error::at(
                at,
                "`shade` is recursive: recursion is not supported",
            ));
        }
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.expr(fx, a, out)?);
        }
        let arity = |n: usize| {
            if vals.len() == n {
                Ok(())
            } else {
                Err(Error::at(at, format!("`{name}` takes {n} arguments")))
            }
        };
        if let Some(n) = name
            .strip_prefix("vec")
            .and_then(|n| n.parse::<usize>().ok())
            .filter(|n| (2..=4).contains(n))
        {
            let t = Ty::float(n);
            let total: usize = vals.iter().map(|v| v.1.n()).sum();
            if vals.iter().any(|v| !v.1.is_float())
                || !(total == n || (vals.len() == 1 && total == 1))
            {
                return Err(Error::at(at, format!("`{name}` needs {n} components")));
            }
            let parts = if total == 1 {
                vec![vals[0].0; n]
            } else {
                vals.iter().map(|v| v.0).collect()
            };
            return Ok((fx.def(out, Op::Construct(parts), t), t));
        }
        if name == "f32" {
            arity(1)?;
            return if vals[0].1 == Ty::F32 {
                Ok(vals[0])
            } else {
                Err(Error::at(at, "`f32` converts an f32"))
            };
        }
        if name == "select" {
            arity(3)?;
            let [(f, tf), (t, tt), (c, tc)] = [vals[0], vals[1], vals[2]];
            if tc != Ty::Bool || tf != tt {
                return Err(Error::at(
                    at,
                    "`select(f, t, cond)` needs two values of one type and a bool",
                ));
            }
            return Ok((fx.def(out, Op::Select { cond: c, t, f }, tt), tt));
        }
        if let Some(&(_, b, n, cw)) = Builtin::ALL.iter().find(|x| x.0 == name) {
            arity(n)?;
            if cw {
                let parts = self.unify(fx, out, &vals, at)?;
                let t = fx.f.vals[parts[0] as usize].ty;
                return Ok((fx.def(out, Op::Builtin(b, parts), t), t));
            }
            let ts: Vec<Ty> = vals.iter().map(|v| v.1).collect();
            let vector = |t: Ty| t.is_float() && t.n() > 1;
            let rt = match (b, ts.as_slice()) {
                (Builtin::Length, [a]) if a.is_float() => Ty::F32,
                (Builtin::Distance | Builtin::Dot, [a, c]) if a == c && a.is_float() => Ty::F32,
                (Builtin::Normalize, [a]) if vector(*a) => *a,
                (Builtin::Cross, [Ty::V3, Ty::V3]) => Ty::V3,
                (Builtin::Reflect, [a, c]) if a == c && vector(*a) => *a,
                (Builtin::Refract, [a, c, Ty::F32]) if a == c && vector(*a) => *a,
                _ => return Err(Error::at(at, format!("`{name}` does not take {ts:?}"))),
            };
            return Ok((
                fx.def(out, Op::Builtin(b, vals.iter().map(|v| v.0).collect()), rt),
                rt,
            ));
        }
        let decl = self
            .ast
            .fns
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| Error::at(at, format!("unknown function `{name}`")))?;
        // A cycle is reported at the call that closes it (the error still points at the callee's declaration).
        let callee = self.func(decl).map_err(|e| {
            if e.at == decl.at && e.msg.contains("recursive") {
                Error::at(at, e.msg)
            } else {
                e
            }
        })?;
        let f = &self.funcs[callee as usize];
        let (want, rt) = (f.args.clone(), f.ret);
        if want.len() != vals.len() {
            return Err(Error::at(
                at,
                format!("`{name}` takes {} arguments", want.len()),
            ));
        }
        let mut parts = Vec::with_capacity(vals.len());
        for (&(v, t), w) in vals.iter().zip(want) {
            parts.push(self.coerce(fx, out, v, t, Some(w), at)?);
        }
        Ok((fx.def(out, Op::Call(callee, parts), rt), rt))
    }
}

impl Fx {
    fn def(&mut self, out: &mut Vec<Stmt>, op: Op, ty: Ty) -> Val {
        let v = self.f.vals.len() as Val;
        self.f.vals.push(Value { op, ty });
        out.push(Stmt::Def(v));
        v
    }
    fn var(&mut self, t: Ty) -> u32 {
        self.f.vars.push(t);
        self.f.vars.len() as u32 - 1
    }
    fn zero(&mut self, out: &mut Vec<Stmt>, t: Ty) -> Val {
        if t == Ty::Bool {
            return self.def(out, Op::Bool(false), t);
        }
        let z = self.def(out, Op::Const(0.0), Ty::F32);
        if t.n() == 1 {
            z
        } else {
            self.def(out, Op::Construct(vec![z; t.n()]), t)
        }
    }
    fn bind(&mut self, name: &str, b: Bind) {
        if let Some(s) = self.scopes.last_mut() {
            s.insert(name.to_owned(), b);
        }
    }
    fn lookup(&self, name: &str) -> Option<Bind> {
        self.scopes.iter().rev().find_map(|s| s.get(name).copied())
    }
}
