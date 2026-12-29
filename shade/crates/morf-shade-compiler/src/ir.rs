//! The typed SSA IR every back end reads. Each value is defined once (`Stmt::Def`) where it is computed, in
//! structured control flow; `var`s are explicit slots (`Load`, `Stmt::Store`). Scalars are `f32` or `bool`;
//! vectors are `f32` x 2..4. Componentwise operations always see operands of one type: the lowering splats
//! scalars first.

/// A value's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Ty {
    Bool,
    F32,
    V2,
    V3,
    V4,
}

impl Ty {
    /// Components: 1 for scalars.
    #[must_use]
    pub const fn n(self) -> usize {
        match self {
            Self::Bool | Self::F32 => 1,
            Self::V2 => 2,
            Self::V3 => 3,
            Self::V4 => 4,
        }
    }
    /// The f32 type with `n` components.
    #[must_use]
    pub const fn float(n: usize) -> Self {
        match n {
            2 => Self::V2,
            3 => Self::V3,
            4 => Self::V4,
            _ => Self::F32,
        }
    }
    #[must_use]
    pub const fn is_float(self) -> bool {
        !matches!(self, Self::Bool)
    }
}

/// Index of a value in its function's `vals`.
pub type Val = u32;

/// A field of the shader's `Input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum In {
    Local,
    Size,
    Uv,
    Sdf,
    Coverage,
    Time,
    Scale,
    Pointer,
    Hovered,
    Radii,
}

impl In {
    pub const ALL: [(&'static str, Self, Ty); 10] = [
        ("local", Self::Local, Ty::V2),
        ("size", Self::Size, Ty::V2),
        ("uv", Self::Uv, Ty::V2),
        ("sdf", Self::Sdf, Ty::F32),
        ("coverage", Self::Coverage, Ty::F32),
        ("time", Self::Time, Ty::F32),
        ("scale", Self::Scale, Ty::F32),
        ("pointer", Self::Pointer, Ty::V2),
        ("hovered", Self::Hovered, Ty::F32),
        ("radii", Self::Radii, Ty::V4),
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

/// Built-in functions. Componentwise ones (`Abs` ..= `Smoothstep`) apply per component to operands of one type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Abs,
    Floor,
    Ceil,
    Fract,
    Sqrt,
    InverseSqrt,
    Exp,
    Exp2,
    Log,
    Log2,
    Sin,
    Cos,
    Tan,
    Asin,
    Acos,
    Atan,
    Sign,
    Trunc,
    Round,
    Saturate,
    Min,
    Max,
    Pow,
    Step,
    Atan2,
    Clamp,
    Mix,
    Smoothstep,
    Length,
    Distance,
    Dot,
    Normalize,
    Cross,
    Reflect,
    Refract,
}

impl Builtin {
    /// WGSL name, argument count, and whether it is componentwise.
    pub const ALL: [(&'static str, Self, usize, bool); 35] = [
        ("abs", Self::Abs, 1, true),
        ("floor", Self::Floor, 1, true),
        ("ceil", Self::Ceil, 1, true),
        ("fract", Self::Fract, 1, true),
        ("sqrt", Self::Sqrt, 1, true),
        ("inverseSqrt", Self::InverseSqrt, 1, true),
        ("exp", Self::Exp, 1, true),
        ("exp2", Self::Exp2, 1, true),
        ("log", Self::Log, 1, true),
        ("log2", Self::Log2, 1, true),
        ("sin", Self::Sin, 1, true),
        ("cos", Self::Cos, 1, true),
        ("tan", Self::Tan, 1, true),
        ("asin", Self::Asin, 1, true),
        ("acos", Self::Acos, 1, true),
        ("atan", Self::Atan, 1, true),
        ("sign", Self::Sign, 1, true),
        ("trunc", Self::Trunc, 1, true),
        ("round", Self::Round, 1, true),
        ("saturate", Self::Saturate, 1, true),
        ("min", Self::Min, 2, true),
        ("max", Self::Max, 2, true),
        ("pow", Self::Pow, 2, true),
        ("step", Self::Step, 2, true),
        ("atan2", Self::Atan2, 2, true),
        ("clamp", Self::Clamp, 3, true),
        ("mix", Self::Mix, 3, true),
        ("smoothstep", Self::Smoothstep, 3, true),
        ("length", Self::Length, 1, false),
        ("distance", Self::Distance, 2, false),
        ("dot", Self::Dot, 2, false),
        ("normalize", Self::Normalize, 1, false),
        ("cross", Self::Cross, 2, false),
        ("reflect", Self::Reflect, 2, false),
        ("refract", Self::Refract, 3, false),
    ];
}

#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    Const(f32),
    Bool(bool),
    Arg(u32),
    Load(u32),
    Input(In),
    /// A `Params` field at this f32 offset (its type is the value's).
    Param(u32),
    /// Concatenates scalars and vectors into the value's type (a single scalar part of an `F32` is a copy).
    Construct(Vec<Val>),
    Swizzle(Val, Vec<u8>),
    Neg(Val),
    Not(Val),
    Bin(BinOp, Val, Val),
    /// `select(f, t, cond)`: `t` when `cond`.
    Select {
        cond: Val,
        t: Val,
        f: Val,
    },
    Builtin(Builtin, Vec<Val>),
    /// A call of `Module::funcs[i]`.
    Call(u32, Vec<Val>),
    /// Layer/backdrop texture sample `sample(uv) -> vec4<f32>` (effects only).
    Sample(Val),
    /// Clamped bilinear sample of the bound 1D/2D float data buffer `sample_data(uv: vec2<f32>) -> f32`.
    SampleData(Val),
    /// Clamped bilinear linear-light sample of the bound RGBA8 image `sample_image(uv: vec2<f32>) -> vec4<f32>`.
    SampleImage(Val),
    /// Clamped bilinear raw linear `[0, 1]` sample of the bound RGBA8 image without sRGB decode:
    /// `sample_image_linear(uv: vec2<f32>) -> vec4<f32>`.
    SampleImageLinear(Val),
    /// Clamped linear sample of the bound 256-entry OKLab colour ramp `sample_ramp(t: f32) -> vec4<f32>`.
    SampleRamp(Val),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Value {
    pub op: Op,
    pub ty: Ty,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Stmt {
    Def(Val),
    Store(u32, Val),
    If(Val, Vec<Stmt>, Vec<Stmt>),
    /// `for (iter = 0..trips) { var = from + f32(iter); body }`: `var` is an `F32` slot the body only reads.
    Loop {
        var: u32,
        from: f32,
        trips: u32,
        body: Vec<Stmt>,
    },
    Break,
    Return(Val),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Func {
    pub name: String,
    pub args: Vec<Ty>,
    pub ret: Ty,
    pub vars: Vec<Ty>,
    pub vals: Vec<Value>,
    pub body: Vec<Stmt>,
}

/// A `Params` field: f32 offset and type. Vectors of 3 and 4 start on a multiple of 4, of 2 on a multiple of 2, so
/// no field straddles a `vec4` slot.
#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub name: String,
    pub ty: Ty,
    pub offset: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    /// Callees before callers; the entry `shade` is last.
    pub funcs: Vec<Func>,
    pub params: Vec<Field>,
    /// Packed `Params` length in f32s.
    pub param_len: u32,
    /// The shader reads `in.time` (its element repaints every refresh).
    pub reads_time: bool,
    /// The shader reads `in.pointer` or `in.hovered` (repaints on pointer move/hover, idle otherwise).
    pub reads_pointer: bool,
    /// The shader reads `in.radii` (per-corner radii `[tl, tr, br, bl]` in device px).
    pub reads_radii: bool,
    /// The shader calls `sample_data(uv)` (binds `data_atlas`, binding 6).
    pub uses_data: bool,
    /// The shader calls `sample_image(uv)` or `sample_image_linear(uv)` (binds `images`, binding 5).
    pub uses_image: bool,
    /// The shader calls `sample_ramp(t)` (binds `color_ramp`, binding 3).
    pub uses_ramp: bool,
    /// Compiled as an effect shader (allows `sample(uv)`).
    pub is_effect: bool,
}

impl Module {
    #[must_use]
    pub fn entry(&self) -> u32 {
        self.funcs.len().saturating_sub(1) as u32
    }
    /// Whether this fill uses the 5-vec4 extended shader style header (`pointer/hovered/scale`, `radii`,
    /// `data_rect`, `image_rect`, `ramp_row`) instead of the legacy 1-vec4 `[0, 0, 0, scale]` header.
    #[must_use]
    pub const fn uses_extended_header(&self) -> bool {
        self.reads_pointer
            || self.reads_radii
            || self.uses_data
            || self.uses_image
            || self.uses_ramp
    }
    /// Whether this module calls any resource sampler (`sample_data`, `sample_image`, `sample_ramp`).
    #[must_use]
    pub const fn uses_resources(&self) -> bool {
        self.uses_data || self.uses_image || self.uses_ramp
    }
}

/// Whether control can fall off the end of `block` (it neither returns nor breaks on every path).
#[must_use]
pub fn falls_through(block: &[Stmt]) -> bool {
    !block.iter().any(|s| match s {
        Stmt::Return(_) | Stmt::Break => true,
        Stmt::If(_, t, e) => !falls_through(t) && !falls_through(e),
        _ => false,
    })
}

/// The live prefix of `block`: statements after a `return` or `break` (or an `if` whose branches both leave) never run.
#[must_use]
pub fn live(block: &[Stmt]) -> &[Stmt] {
    let end = block.iter().position(|s| match s {
        Stmt::Return(_) | Stmt::Break => true,
        Stmt::If(_, t, e) => !falls_through(t) && !falls_through(e),
        _ => false,
    });
    &block[..end.map_or(block.len(), |i| i + 1)]
}
