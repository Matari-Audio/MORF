//! Lexer and recursive-descent parser for the WGSL subset. Every node keeps the byte offset it starts at, so
//! errors point at the source.

use crate::Error;

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Num(f32, f64),
    Punct(&'static str),
    Eof,
}

/// Longest first, so `<=` wins over `<`.
const PUNCT: [&str; 34] = [
    "<=", ">=", "==", "!=", "&&", "||", "+=", "-=", "*=", "/=", "++", "->", "+", "-", "*", "/",
    "%", "<", ">", "=", "!", "(", ")", "{", "}", "[", "]", ",", ";", ":", ".", "@", "&", "|",
];

fn lex(src: &str) -> Result<Vec<(Tok, usize)>, Error> {
    let (b, mut i, mut out) = (src.as_bytes(), 0, Vec::new());
    let run = |mut i: usize, f: fn(u8) -> bool| {
        while i < b.len() && f(b[i]) {
            i += 1;
        }
        i
    };
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if src[i..].starts_with("//") {
            i = run(i, |c| c != b'\n');
            continue;
        }
        if src[i..].starts_with("/*") {
            i = src[i + 2..]
                .find("*/")
                .map(|e| i + e + 4)
                .ok_or_else(|| Error::at(i, "unterminated comment"))?;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let e = run(i, |c| c.is_ascii_alphanumeric() || c == b'_');
            out.push((Tok::Ident(src[i..e].to_owned()), i));
            i = e;
            continue;
        }
        if c.is_ascii_digit() || (c == b'.' && b.get(i + 1).is_some_and(u8::is_ascii_digit)) {
            let mut e = run(i, |c| c.is_ascii_digit() || c == b'.');
            if e < b.len() && (b[e] | 0x20) == b'e' {
                e = run(
                    if matches!(b.get(e + 1), Some(b'+' | b'-')) {
                        e + 2
                    } else {
                        e + 1
                    },
                    |c| c.is_ascii_digit(),
                );
            }
            let v32 = src[i..e]
                .parse::<f32>()
                .map_err(|_| Error::at(i, "malformed number"))?;
            let v64 = src[i..e]
                .parse::<f64>()
                .map_err(|_| Error::at(i, "malformed number"))?;
            // WGSL literal suffixes (`1.0f`, `2i`, `3u`): runtime values are f32; f64 is kept for exact bound checks.
            if matches!(b.get(e), Some(b'f' | b'i' | b'u')) {
                e += 1;
            }
            out.push((Tok::Num(v32, v64), i));
            i = e;
            continue;
        }
        let p = PUNCT
            .iter()
            .find(|p| src[i..].starts_with(**p))
            .ok_or_else(|| {
                Error::at(
                    i,
                    format!(
                        "unexpected character {:?}",
                        src[i..].chars().next().unwrap_or(' ')
                    ),
                )
            })?;
        out.push((Tok::Punct(p), i));
        i += p.len();
    }
    out.push((Tok::Eof, src.len()));
    Ok(out)
}

#[derive(Debug, Clone)]
pub(crate) struct Expr {
    pub(crate) k: ExprK,
    pub(crate) at: usize,
}

#[derive(Debug, Clone)]
pub(crate) enum ExprK {
    Num(f32, f64),
    Bool(bool),
    Name(String),
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Bin(&'static str, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Field(Box<Expr>, String),
}

#[derive(Debug, Clone)]
pub(crate) enum Stmt {
    Let {
        name: String,
        var: bool,
        ty: Option<String>,
        init: Option<Expr>,
        at: usize,
    },
    Assign {
        name: String,
        op: &'static str,
        value: Expr,
        at: usize,
    },
    If {
        cond: Expr,
        then: Vec<Stmt>,
        els: Vec<Stmt>,
    },
    For {
        var: String,
        from: Expr,
        to: Expr,
        inclusive: bool,
        body: Vec<Stmt>,
        at: usize,
    },
    Break(usize),
    Return(Option<Expr>, usize),
}

#[derive(Debug, Clone)]
pub(crate) struct FnDecl {
    pub(crate) name: String,
    pub(crate) params: Vec<Field>,
    pub(crate) ret: Option<String>,
    pub(crate) body: Vec<Stmt>,
    pub(crate) at: usize,
}

/// A field or parameter: name, type, source offset.
pub(crate) type Field = (String, String, usize);

#[derive(Debug, Clone, Default)]
pub(crate) struct Ast {
    pub(crate) structs: Vec<(String, Vec<Field>, usize)>,
    pub(crate) consts: Vec<(String, Expr)>,
    pub(crate) fns: Vec<FnDecl>,
}

struct P {
    toks: Vec<(Tok, usize)>,
    i: usize,
}

pub(crate) fn parse(src: &str) -> Result<Ast, Error> {
    let mut p = P {
        toks: lex(src)?,
        i: 0,
    };
    let mut ast = Ast::default();
    loop {
        let at = p.at();
        match p.next() {
            Tok::Eof => return Ok(ast),
            Tok::Ident(k) if k == "struct" => {
                let name = p.ident()?;
                p.expect("{")?;
                let mut fields = Vec::new();
                while !p.eat("}") {
                    let at = p.at();
                    let f = p.ident()?;
                    p.expect(":")?;
                    fields.push((f, p.ty()?, at));
                    if !p.eat(",") {
                        p.eat(";");
                    }
                }
                p.eat(";");
                ast.structs.push((name, fields, at));
            }
            Tok::Ident(k) if k == "const" || k == "let" => {
                let name = p.ident()?;
                if p.eat(":") {
                    p.ty()?;
                }
                p.expect("=")?;
                ast.consts.push((name, p.expr()?));
                p.expect(";")?;
            }
            Tok::Ident(k) if k == "fn" => {
                let name = p.ident()?;
                p.expect("(")?;
                let mut params = Vec::new();
                while !p.eat(")") {
                    let at = p.at();
                    let n = p.ident()?;
                    p.expect(":")?;
                    params.push((n, p.ty()?, at));
                    p.eat(",");
                }
                let ret = if p.eat("->") { Some(p.ty()?) } else { None };
                ast.fns.push(FnDecl {
                    name,
                    params,
                    ret,
                    body: p.block()?,
                    at,
                });
            }
            Tok::Ident(k) if k.starts_with("texture") || k.starts_with("sampler") || k == "var" => {
                return Err(Error::at(
                    at,
                    "textures, samplers and module-scope variables are not supported in fills",
                ));
            }
            _ => return Err(Error::at(at, "expected `struct`, `const` or `fn`")),
        }
    }
}

impl P {
    fn at(&self) -> usize {
        self.toks.get(self.i).map_or(0, |t| t.1)
    }
    fn peek(&self) -> &Tok {
        self.toks.get(self.i).map_or(&Tok::Eof, |t| &t.0)
    }
    fn next(&mut self) -> Tok {
        let t = self.peek().clone();
        self.i += 1;
        t
    }
    fn eat(&mut self, p: &str) -> bool {
        if matches!(self.peek(), Tok::Punct(q) if *q == p) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn eat_kw(&mut self, k: &str) -> bool {
        if matches!(self.peek(), Tok::Ident(q) if q == k) {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, p: &str) -> Result<(), Error> {
        if self.eat(p) {
            Ok(())
        } else {
            Err(Error::at(self.at(), format!("expected `{p}`")))
        }
    }
    fn ident(&mut self) -> Result<String, Error> {
        match self.next() {
            Tok::Ident(s) => Ok(s),
            _ => Err(Error::at(
                self.toks.get(self.i - 1).map_or(0, |t| t.1),
                "expected a name",
            )),
        }
    }

    /// A type: `f32`, `bool`, `vecN<f32>` / `vecNf`, or a struct name. Vectors come back as `vecN`.
    fn ty(&mut self) -> Result<String, Error> {
        let at = self.at();
        let t = self.ident()?;
        if t.starts_with("texture")
            || t.starts_with("sampler")
            || t.starts_with("ptr")
            || t.starts_with("array")
        {
            return Err(Error::at(
                at,
                format!("`{t}`: textures, pointers and arrays are not supported in fills"),
            ));
        }
        if self.eat("<") {
            if self.ident()? != "f32" {
                return Err(Error::at(at, "only f32 vectors are supported"));
            }
            self.expect(">")?;
        }
        Ok(t.strip_suffix('f')
            .filter(|v| v.starts_with("vec"))
            .map_or(t.clone(), str::to_owned))
    }

    fn block(&mut self) -> Result<Vec<Stmt>, Error> {
        self.expect("{")?;
        let mut out = Vec::new();
        while !self.eat("}") {
            out.push(self.stmt()?);
        }
        Ok(out)
    }

    fn stmt(&mut self) -> Result<Stmt, Error> {
        let at = self.at();
        let kw = if let Tok::Ident(k) = self.peek() {
            k.clone()
        } else {
            return Err(Error::at(at, "expected a statement"));
        };
        self.i += 1;
        match kw.as_str() {
            "let" | "var" | "const" => {
                let name = self.ident()?;
                let ty = if self.eat(":") {
                    Some(self.ty()?)
                } else {
                    None
                };
                let init = if self.eat("=") {
                    Some(self.expr()?)
                } else {
                    None
                };
                self.expect(";")?;
                Ok(Stmt::Let {
                    name,
                    var: kw == "var",
                    ty,
                    init,
                    at,
                })
            }
            "if" => {
                let cond = self.expr()?;
                let then = self.block()?;
                let els = if !self.eat_kw("else") {
                    Vec::new()
                } else if matches!(self.peek(), Tok::Ident(k) if k == "if") {
                    vec![self.stmt()?]
                } else {
                    self.block()?
                };
                Ok(Stmt::If { cond, then, els })
            }
            "for" => {
                self.expect("(")?;
                if !self.eat_kw("var") && !self.eat_kw("let") {
                    return Err(Error::at(
                        self.at(),
                        "a loop starts `for (var i = 0; i < N; i++)`",
                    ));
                }
                let var = self.ident()?;
                if self.eat(":") {
                    self.ty()?;
                }
                self.expect("=")?;
                let from = self.expr()?;
                self.expect(";")?;
                let cond = self.expr()?;
                self.expect(";")?;
                let step_at = self.at();
                let step = self.ident()?;
                let one = |e: &Expr| matches!(e.k, ExprK::Num(_, v) if v == 1.0);
                let ok = step == var
                    && (self.eat("++")
                        || (self.eat("+=") && one(&self.expr()?))
                        || (self.eat("=")
                            && matches!(self.expr()?.k, ExprK::Bin("+", ref a, ref b) if matches!(&a.k, ExprK::Name(n) if *n == var) && one(b))));
                if !ok {
                    return Err(Error::at(step_at, "a loop counts up by one: `i++`"));
                }
                self.expect(")")?;
                let (to, inclusive) = match cond.k {
                    ExprK::Bin("<", a, b) if matches!(&a.k, ExprK::Name(n) if *n == var) => {
                        (*b, false)
                    }
                    ExprK::Bin("<=", a, b) if matches!(&a.k, ExprK::Name(n) if *n == var) => {
                        (*b, true)
                    }
                    _ => return Err(Error::at(cond.at, "a loop needs a constant bound: `i < N`")),
                };
                Ok(Stmt::For {
                    var,
                    from,
                    to,
                    inclusive,
                    body: self.block()?,
                    at,
                })
            }
            "loop" | "while" => Err(Error::at(
                at,
                "unbounded loops are not supported: use `for (var i = 0; i < N; i++)` with a constant N",
            )),
            "break" => {
                self.expect(";")?;
                Ok(Stmt::Break(at))
            }
            "return" => {
                let v = if self.eat(";") {
                    None
                } else {
                    let e = self.expr()?;
                    self.expect(";")?;
                    Some(e)
                };
                Ok(Stmt::Return(v, at))
            }
            name => {
                let name = name.to_owned();
                if matches!(self.peek(), Tok::Punct(".") | Tok::Punct("[")) {
                    return Err(Error::at(
                        self.at(),
                        "assign whole variables: `v = vec3(...)`",
                    ));
                }
                if self.eat("++") {
                    self.expect(";")?;
                    return Ok(Stmt::Assign {
                        name,
                        op: "+=",
                        value: Expr {
                            k: ExprK::Num(1.0, 1.0),
                            at,
                        },
                        at,
                    });
                }
                let op = match self.next() {
                    Tok::Punct(p @ ("=" | "+=" | "-=" | "*=" | "/=")) => p,
                    _ => return Err(Error::at(at, "expected an assignment")),
                };
                let value = self.expr()?;
                self.expect(";")?;
                Ok(Stmt::Assign {
                    name,
                    op,
                    value,
                    at,
                })
            }
        }
    }

    pub(crate) fn expr(&mut self) -> Result<Expr, Error> {
        self.bin(0)
    }

    /// Precedence climbing over `||`, `&&`, comparisons, `+ -`, `* / %`.
    fn bin(&mut self, level: usize) -> Result<Expr, Error> {
        const LEVELS: [&[&str]; 5] = [
            &["||"],
            &["&&"],
            &["<", "<=", ">", ">=", "==", "!="],
            &["+", "-"],
            &["*", "/", "%"],
        ];
        let Some(ops) = LEVELS.get(level) else {
            return self.unary();
        };
        let mut lhs = self.bin(level + 1)?;
        while let Tok::Punct(p) = *self.peek()
            && ops.contains(&p)
        {
            let at = self.at();
            self.i += 1;
            let rhs = self.bin(level + 1)?;
            lhs = Expr {
                k: ExprK::Bin(p, Box::new(lhs), Box::new(rhs)),
                at,
            };
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<Expr, Error> {
        let at = self.at();
        if self.eat("-") {
            return Ok(Expr {
                k: ExprK::Neg(Box::new(self.unary()?)),
                at,
            });
        }
        if self.eat("!") {
            return Ok(Expr {
                k: ExprK::Not(Box::new(self.unary()?)),
                at,
            });
        }
        let mut e = self.primary()?;
        while self.eat(".") {
            let at = e.at;
            e = Expr {
                k: ExprK::Field(Box::new(e), self.ident()?),
                at,
            };
        }
        Ok(e)
    }

    fn primary(&mut self) -> Result<Expr, Error> {
        let at = self.at();
        let k = match self.next() {
            Tok::Num(v32, v64) => ExprK::Num(v32, v64),
            Tok::Punct("(") => {
                let e = self.expr()?;
                self.expect(")")?;
                return Ok(e);
            }
            Tok::Ident(b) if b == "true" || b == "false" => ExprK::Bool(b == "true"),
            Tok::Ident(n) => {
                let n = if n.len() == 5 && n.starts_with("vec") {
                    n.trim_end_matches('f').to_owned()
                } else {
                    n
                };
                if n.starts_with("vec") && self.eat("<") {
                    if self.ident()? != "f32" {
                        return Err(Error::at(at, "only f32 vectors are supported"));
                    }
                    self.expect(">")?;
                }
                if self.eat("(") {
                    let mut args = Vec::new();
                    while !self.eat(")") {
                        args.push(self.expr()?);
                        if !self.eat(",") {
                            self.expect(")")?;
                            break;
                        }
                    }
                    ExprK::Call(n, args)
                } else {
                    ExprK::Name(n)
                }
            }
            _ => return Err(Error::at(at, "expected an expression")),
        };
        Ok(Expr { k, at })
    }
}
