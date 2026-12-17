//! Custom fills: a shader compiled by `morf_shade::shader!` when the crate builds, used with [`crate::El::shader`].
//! The GPU draws its SPIR-V; the CPU renderer calls its generated Rust at every pixel (two independent routes).

pub use morf_gpu::{ShaderData, ShaderFn, ShaderInput, ShaderResources};

/// One field of a shader's packed parameters: `len` f32s from f32 `offset`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamField {
    pub name: &'static str,
    pub offset: u32,
    pub len: u32,
}

/// A shader's parameter struct (`#[derive(morf_shade::Params)]`): f32 and `[f32; 2..=4]` fields packed in
/// declaration order, vec3/vec4 on a multiple of 4 floats and vec2 on a multiple of 2.
pub trait ShaderParams {
    const FIELDS: &'static [ParamField];
    /// Packed length in f32s.
    const LEN: usize;
    /// Appends the packed fields to `out`.
    fn pack(&self, out: &mut Vec<f32>);
}

impl ShaderParams for () {
    const FIELDS: &'static [ParamField] = &[];
    const LEN: usize = 0;
    fn pack(&self, _: &mut Vec<f32>) {}
}

/// What `shader!` compiles: the SPIR-V words, MSL source, HLSL source, the CPU route and the parameter layout.
/// `id` hashes the source. `source_path` holds the `.wgsl` file path in debug builds (for `moose-morf/hot-reload`);
/// `None` in release.
#[derive(Debug)]
pub struct ShaderDesc {
    pub name: &'static str,
    pub id: u64,
    pub spirv: &'static [u32],
    pub msl: &'static str,
    pub hlsl: &'static str,
    pub cpu: ShaderFn,
    pub params: &'static [ParamField],
    pub reads_time: bool,
    pub reads_pointer: bool,
    pub extended: bool,
    pub source_path: Option<&'static str>,
}

type ShaderCpuFn = dyn Fn(&ShaderInput<'_>, &[f32]) -> [f32; 4] + Send + Sync;

/// Runtime CPU shader evaluator used by debug hot reload to swap a compiled `ShaderFn` for the IR interpreter.
#[derive(Clone)]
pub struct ShaderCpuOverride(std::sync::Arc<ShaderCpuFn>);

impl ShaderCpuOverride {
    #[must_use]
    pub fn new<F: Fn(&ShaderInput<'_>, &[f32]) -> [f32; 4] + Send + Sync + 'static>(f: F) -> Self {
        Self(std::sync::Arc::new(f))
    }
    #[inline]
    #[must_use]
    pub fn call(&self, input: &ShaderInput<'_>, params: &[f32]) -> [f32; 4] {
        (self.0)(input, params)
    }
}

impl core::fmt::Debug for ShaderCpuOverride {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ShaderCpuOverride(..)")
    }
}

/// A custom fill whose parameters are a `P`.
#[derive(Debug)]
pub struct ShaderFill<P> {
    pub desc: ShaderDesc,
    params: core::marker::PhantomData<fn() -> P>,
}

impl<P> ShaderFill<P> {
    #[must_use]
    pub const fn new(desc: ShaderDesc) -> Self {
        Self {
            desc,
            params: core::marker::PhantomData,
        }
    }
}

/// Whether `P`'s fields equal the WGSL `struct Params` fields `(name, offset, len)`: `shader!` asserts it at
/// compile time.
#[must_use]
pub const fn shader_params_match<P: ShaderParams>(wgsl: &[(&str, u32, u32)]) -> bool {
    let f = P::FIELDS;
    if f.len() != wgsl.len() {
        return false;
    }
    let mut i = 0;
    while i < f.len() {
        let (a, b) = (f[i].name.as_bytes(), wgsl[i].0.as_bytes());
        if a.len() != b.len() || f[i].offset != wgsl[i].1 || f[i].len != wgsl[i].2 {
            return false;
        }
        let mut j = 0;
        while j < a.len() {
            if a[j] != b[j] {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// An element's shader fill: the shader, its packed parameters, and optional bound data/image/ramp resources.
#[derive(Debug, Clone)]
pub struct ShaderPaint {
    pub shader: &'static ShaderDesc,
    pub params: Vec<f32>,
    pub data: Option<ShaderData>,
    pub image: Option<crate::image::Image>,
    pub ramp: Option<Vec<morf_geometry::vector::ColorStop>>,
}

impl PartialEq for ShaderPaint {
    fn eq(&self, o: &Self) -> bool {
        self.shader.id == o.shader.id
            && self.params == o.params
            && self.data == o.data
            && self.image == o.image
            && self.ramp == o.ramp
    }
}
