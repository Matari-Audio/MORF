//! MORF 2's shader compiler. A fill is written in a WGSL subset:
//!
//! - `f32`, `bool`, `vec2/3/4<f32>` (or `vecNf`), `let`, `var`, `const`, `=`, `+=` .. `/=`, arithmetic,
//!   comparisons, `&&`, `||`, `!`, `select`, swizzles (`xyzw`, `rgba`), `if` / `else`;
//! - `for (var i = A; i < B; i++)` with constant bounds, and `break`;
//! - helper functions (no recursion), module-scope `const`s and `struct Params { .. }`;
//! - the built-ins of [`ir::Builtin`] and the prelude's `premultiplied`, `oklab_to_linear` and `hsl`.
//!
//! The entry is `fn shade(in: Input, p: Params) -> vec4<f32>`, returning premultiplied linear RGBA. There are
//! no textures, pointers, arrays or unbounded loops. [`compile`] checks the source and lowers it to the [`ir`];
//! [`spirv`], [`rust`] and [`interpret`] are the three back ends.

mod cfam;
mod hlsl;
mod interp;
pub mod ir;
mod lower;
mod msl;
#[allow(unreachable_pub)]
mod rt;
mod rust;
mod spirv;
mod syntax;

pub use hlsl::{hlsl, hlsl_effect};
pub use interp::{
    ExtendedInputs, Inputs, SampleResources, interpret, interpret_effect, interpret_extended,
};
pub use ir::Module;
pub use msl::{msl, msl_effect};
pub use rust::{rust, rust_effect};
pub use spirv::{spirv, spirv_effect};

/// The maths the generated Rust embeds (and [`interpret`] runs), as source text.
pub const RT_SRC: &str = include_str!("rt.rs");

/// Helpers every shader may call; a function of the same name in the shader replaces one.
const PRELUDE: &str = "
fn premultiplied(rgb: vec3<f32>, a: f32) -> vec4<f32> { return vec4<f32>(rgb * a, a); }
fn oklab_to_linear(lab: vec3<f32>) -> vec3<f32> {
    let l = lab.x + 0.3963377774 * lab.y + 0.2158037573 * lab.z;
    let m = lab.x - 0.1055613458 * lab.y - 0.0638541728 * lab.z;
    let s = lab.x - 0.0894841775 * lab.y - 1.2914855480 * lab.z;
    let l3 = l * l * l;
    let m3 = m * m * m;
    let s3 = s * s * s;
    return vec3<f32>(4.0767416621 * l3 - 3.3077115913 * m3 + 0.2309699292 * s3,
        -1.2684380046 * l3 + 2.6097574011 * m3 - 0.3413193965 * s3,
        -0.0041960863 * l3 - 0.7034186147 * m3 + 1.7076147010 * s3);
}
fn hsl(h: f32, s: f32, l: f32) -> vec3<f32> {
    let k = vec3<f32>(0.0, 8.0, 4.0) + h * 12.0;
    let w = k - floor(k / 12.0) * 12.0;
    let a = s * min(l, 1.0 - l);
    return l - a * max(vec3<f32>(-1.0), min(min(w - 3.0, 9.0 - w), vec3<f32>(1.0)));
}
";

/// A compile error at a 1-based line and column of the source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    pub at: usize,
    pub line: usize,
    pub col: usize,
    pub msg: String,
}

impl Error {
    pub(crate) fn at(at: usize, msg: impl Into<String>) -> Self {
        Self {
            at,
            line: 0,
            col: 0,
            msg: msg.into(),
        }
    }
    fn locate(mut self, src: &str) -> Self {
        let before = &src[..self.at.min(src.len())];
        self.line = before.matches('\n').count() + 1;
        self.col = before
            .rfind('\n')
            .map_or(before.len(), |i| before.len() - i - 1)
            + 1;
        self
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}: {}", self.line, self.col, self.msg)
    }
}

impl std::error::Error for Error {}

/// Parses and type-checks fill shader `src` into the IR.
///
/// # Errors
/// The first error, at its source position.
pub fn compile(src: &str) -> Result<Module, Error> {
    compile_mode(src, false)
}

/// Parses and type-checks effect shader `src` (allowing `sample(uv) -> vec4<f32>`) into the IR.
///
/// # Errors
/// The first error, at its source position.
pub fn compile_effect(src: &str) -> Result<Module, Error> {
    compile_mode(src, true)
}

fn compile_mode(src: &str, is_effect: bool) -> Result<Module, Error> {
    let mut ast = syntax::parse(src).map_err(|e| e.locate(src))?;
    let prelude = syntax::parse(PRELUDE).map_err(|e| e.locate(PRELUDE))?;
    for f in prelude.fns {
        if !ast.fns.iter().any(|g| g.name == f.name) {
            ast.fns.push(f);
        }
    }
    lower::lower(&ast, is_effect).map_err(|e| e.locate(src))
}

/// A shader's id: the 64-bit FNV-1a hash of its source.
#[must_use]
pub fn id(src: &str) -> u64 {
    src.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}
