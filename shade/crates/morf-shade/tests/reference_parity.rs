//! Reference parity tests across SPIR-V, MSL, HLSL, generated Rust CPU (`shader!` / `effect!`), and the IR
//! interpreter for:
//! 1. `sample_image_linear(uv)` raw normal/data texture sampling.
//! 2. Integer-bounded loop codegen (`0..8`, `0..=4`, `0..32` raymarch).
//! 3. Liquid Glass SDF refraction + 3-tap RGB chromatic dispersion + Fresnel rim (`effect!`).
//! 4. 1D-data analytic slope-corrected waveform/curve (`shader!`).

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Command, Output};

use morf_shade::{Params, effect, shader};
use morf_shade_compiler::{
    ExtendedInputs, Inputs, SampleResources, compile, compile_effect, interpret_effect,
    interpret_extended,
};

/// Minimal `morf` items referenced by `morf_shade::{shader!, effect!, Params}`.
#[allow(dead_code, unreachable_pub)]
mod morf {
    pub struct ShaderInput<'a> {
        pub local: [f32; 2],
        pub size: [f32; 2],
        pub uv: [f32; 2],
        pub sdf: f32,
        pub coverage: f32,
        pub time: f32,
        pub scale: f32,
        pub pointer: [f32; 2],
        pub hovered: f32,
        pub radii: [f32; 4],
        pub data: &'a [f32],
        pub data_size: [u32; 2],
        pub image: &'a [u8],
        pub image_size: [u32; 2],
        pub ramp: &'a [[f32; 4]],
    }
    pub struct ParamField {
        pub name: &'static str,
        pub offset: u32,
        pub len: u32,
    }
    pub trait ShaderParams {
        const FIELDS: &'static [ParamField];
        const LEN: usize;
        fn pack(&self, out: &mut Vec<f32>);
    }
    pub struct ShaderDesc {
        pub name: &'static str,
        pub id: u64,
        pub spirv: &'static [u32],
        pub msl: &'static str,
        pub hlsl: &'static str,
        pub cpu: fn(&ShaderInput<'_>, &[f32]) -> [f32; 4],
        pub params: &'static [ParamField],
        pub reads_time: bool,
        pub reads_pointer: bool,
        pub extended: bool,
        pub source_path: Option<&'static str>,
    }
    pub struct ShaderFill<P> {
        pub desc: ShaderDesc,
        _p: std::marker::PhantomData<fn() -> P>,
    }
    impl<P> ShaderFill<P> {
        pub const fn new(desc: ShaderDesc) -> Self {
            Self {
                desc,
                _p: std::marker::PhantomData,
            }
        }
    }
    pub type SampleFn<'a> = &'a dyn Fn([f32; 2]) -> [f32; 4];
    pub type EffectCpuFn = fn(&ShaderInput<'_>, &[f32], SampleFn<'_>) -> [f32; 4];
    pub struct EffectShaderDesc {
        pub name: &'static str,
        pub id: u64,
        pub spirv: &'static [u32],
        pub msl: &'static str,
        pub hlsl: &'static str,
        pub cpu: EffectCpuFn,
        pub reach: f32,
        pub reads_time: bool,
    }
    pub struct ShaderEffect<P> {
        pub desc: EffectShaderDesc,
        pub params: &'static [ParamField],
        _p: std::marker::PhantomData<fn() -> P>,
    }
    impl<P> ShaderEffect<P> {
        pub const fn new(desc: EffectShaderDesc, params: &'static [ParamField]) -> Self {
            Self {
                desc,
                params,
                _p: std::marker::PhantomData,
            }
        }
    }
    const fn same(a: &str, b: &str) -> bool {
        let (a, b) = (a.as_bytes(), b.as_bytes());
        if a.len() != b.len() {
            return false;
        }
        let mut i = 0;
        while i < a.len() {
            if a[i] != b[i] {
                return false;
            }
            i += 1;
        }
        true
    }
    pub const fn shader_params_match<P: ShaderParams>(wgsl: &[(&str, u32, u32)]) -> bool {
        let f = P::FIELDS;
        if f.len() != wgsl.len() {
            return false;
        }
        let mut i = 0;
        while i < f.len() {
            if !same(f[i].name, wgsl[i].0) || f[i].offset != wgsl[i].1 || f[i].len != wgsl[i].2 {
                return false;
            }
            i += 1;
        }
        true
    }
}
use morf::ShaderParams as _;

#[derive(Params)]
struct LinearNormalParams {
    normal_scale: f32,
}

const LINEAR_NORMAL_WGSL: &str = r#"
struct Params { normal_scale: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    let raw = sample_image_linear(in.uv);
    let n_xy = (raw.xy * 2.0 - vec2<f32>(1.0)) * p.normal_scale;
    return vec4<f32>(raw.x, raw.y, n_xy.x, raw.a);
}
"#;

static LINEAR_NORMAL: morf::ShaderFill<LinearNormalParams> = shader! {
    name: "linear-normal",
    params: LinearNormalParams,
    source: r#"
struct Params { normal_scale: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    let raw = sample_image_linear(in.uv);
    let n_xy = (raw.xy * 2.0 - vec2<f32>(1.0)) * p.normal_scale;
    return vec4<f32>(raw.x, raw.y, n_xy.x, raw.a);
}
"#,
};

#[derive(Params)]
struct LoopParityParams {
    step_len: f32,
    stop_at: f32,
}

const LOOP_PARITY_WGSL: &str = r#"
struct Params { step_len: f32, stop_at: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc8 = 0.0;
    for (var i = 0; i < 8; i++) {
        acc8 += (i + 1.0) * in.uv.x;
    }
    var inc4 = 0.0;
    for (var j = 0; j <= 4; j++) {
        inc4 += j;
    }
    var dist = 0.0;
    for (var s = 0; s < 32; s++) {
        dist += p.step_len;
        if (dist >= p.stop_at) { break; }
    }
    var frac_cnt = 0.0;
    for (var f = 0.1; f < 1.1; f = f + 1.0) {
        frac_cnt += 1.0;
    }
    return vec4<f32>(acc8, inc4, dist, frac_cnt);
}
"#;

static LOOP_PARITY: morf::ShaderFill<LoopParityParams> = shader! {
    name: "loop-parity",
    params: LoopParityParams,
    source: r#"
struct Params { step_len: f32, stop_at: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    var acc8 = 0.0;
    for (var i = 0; i < 8; i++) {
        acc8 += (i + 1.0) * in.uv.x;
    }
    var inc4 = 0.0;
    for (var j = 0; j <= 4; j++) {
        inc4 += j;
    }
    var dist = 0.0;
    for (var s = 0; s < 32; s++) {
        dist += p.step_len;
        if (dist >= p.stop_at) { break; }
    }
    var frac_cnt = 0.0;
    for (var f = 0.1; f < 1.1; f = f + 1.0) {
        frac_cnt += 1.0;
    }
    return vec4<f32>(acc8, inc4, dist, frac_cnt);
}
"#,
};

#[derive(Params)]
struct LiquidGlassParams {
    tint: [f32; 4],
    corner_radius: f32,
    bevel_px: f32,
    refract_px: f32,
    dispersion: f32,
    fresnel_strength: f32,
    tint_mix: f32,
}

const LIQUID_GLASS_WGSL: &str = r#"
struct Params {
    tint: vec4<f32>,
    corner_radius: f32,
    bevel_px: f32,
    refract_px: f32,
    dispersion: f32,
    fresnel_strength: f32,
    tint_mix: f32,
}

fn sd_rbox(p: vec2<f32>, half_size: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - (half_size - vec2<f32>(r));
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn schlick5(cos_theta: f32) -> f32 {
    let m = saturate(1.0 - cos_theta);
    let m2 = m * m;
    return m2 * m2 * m;
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let half_size = in.size * 0.5;
    let rel = in.local - half_size;
    let r = min(p.corner_radius, min(half_size.x, half_size.y));
    let d = sd_rbox(rel, half_size, r);

    // Analytic outward normal via finite difference on the rounded-box SDF.
    let eps = 0.5;
    let gx = sd_rbox(rel + vec2<f32>(eps, 0.0), half_size, r)
           - sd_rbox(rel - vec2<f32>(eps, 0.0), half_size, r);
    let gy = sd_rbox(rel + vec2<f32>(0.0, eps), half_size, r)
           - sd_rbox(rel - vec2<f32>(0.0, eps), half_size, r);
    let grad = vec2<f32>(gx, gy);
    let g_len = max(length(grad), 1e-4);
    let n2 = grad / g_len;

    // Bevel factor peaks near the glass rim (-bevel_px .. 0) and is 0 in the flat interior.
    let inside = smoothstep(0.5, -0.5, d);
    let edge_t = saturate(1.0 + d / max(p.bevel_px, 1.0));
    let lens_slope = edge_t * edge_t * inside;

    let inv_size = vec2<f32>(1.0) / max(in.size, vec2<f32>(1.0));
    let base_shift = -n2 * (p.refract_px * lens_slope) * inv_size;
    let disp_shift = -n2 * (p.refract_px * p.dispersion * lens_slope) * inv_size;

    // 3-tap RGB chromatic dispersion refraction.
    let tap_r = sample(in.uv + base_shift + disp_shift);
    let tap_g = sample(in.uv + base_shift);
    let tap_b = sample(in.uv + base_shift - disp_shift);
    let refracted = vec3<f32>(tap_r.r, tap_g.g, tap_b.b);

    // Schlick Fresnel rim highlight on the curved glass bevel.
    let cos_theta = sqrt(saturate(1.0 - 0.85 * lens_slope * lens_slope));
    let fresnel = (0.04 + 0.96 * schlick5(cos_theta)) * p.fresnel_strength * inside;

    let tinted = mix(refracted, p.tint.rgb, p.tint_mix * inside);
    let lit = tinted + vec3<f32>(fresnel);
    let alpha = max(tap_g.a, inside * p.tint.a);
    return vec4<f32>(lit, alpha);
}
"#;

static LIQUID_GLASS: morf::ShaderEffect<LiquidGlassParams> = effect! {
    name: "liquid-glass",
    params: LiquidGlassParams,
    reach: 12.0,
    source: r#"
struct Params {
    tint: vec4<f32>,
    corner_radius: f32,
    bevel_px: f32,
    refract_px: f32,
    dispersion: f32,
    fresnel_strength: f32,
    tint_mix: f32,
}

fn sd_rbox(p: vec2<f32>, half_size: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - (half_size - vec2<f32>(r));
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn schlick5(cos_theta: f32) -> f32 {
    let m = saturate(1.0 - cos_theta);
    let m2 = m * m;
    return m2 * m2 * m;
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let half_size = in.size * 0.5;
    let rel = in.local - half_size;
    let r = min(p.corner_radius, min(half_size.x, half_size.y));
    let d = sd_rbox(rel, half_size, r);

    let eps = 0.5;
    let gx = sd_rbox(rel + vec2<f32>(eps, 0.0), half_size, r)
           - sd_rbox(rel - vec2<f32>(eps, 0.0), half_size, r);
    let gy = sd_rbox(rel + vec2<f32>(0.0, eps), half_size, r)
           - sd_rbox(rel - vec2<f32>(0.0, eps), half_size, r);
    let grad = vec2<f32>(gx, gy);
    let g_len = max(length(grad), 1e-4);
    let n2 = grad / g_len;

    let inside = smoothstep(0.5, -0.5, d);
    let edge_t = saturate(1.0 + d / max(p.bevel_px, 1.0));
    let lens_slope = edge_t * edge_t * inside;

    let inv_size = vec2<f32>(1.0) / max(in.size, vec2<f32>(1.0));
    let base_shift = -n2 * (p.refract_px * lens_slope) * inv_size;
    let disp_shift = -n2 * (p.refract_px * p.dispersion * lens_slope) * inv_size;

    let tap_r = sample(in.uv + base_shift + disp_shift);
    let tap_g = sample(in.uv + base_shift);
    let tap_b = sample(in.uv + base_shift - disp_shift);
    let refracted = vec3<f32>(tap_r.r, tap_g.g, tap_b.b);

    let cos_theta = sqrt(saturate(1.0 - 0.85 * lens_slope * lens_slope));
    let fresnel = (0.04 + 0.96 * schlick5(cos_theta)) * p.fresnel_strength * inside;

    let tinted = mix(refracted, p.tint.rgb, p.tint_mix * inside);
    let lit = tinted + vec3<f32>(fresnel);
    let alpha = max(tap_g.a, inside * p.tint.a);
    return vec4<f32>(lit, alpha);
}
"#,
};

#[derive(Params)]
struct AnalyticWaveformParams {
    stroke_px: f32,
    aa_px: f32,
    fill_alpha: f32,
    amplitude_scale: f32,
}

const ANALYTIC_WAVEFORM_WGSL: &str = r#"
struct Params {
    stroke_px: f32,
    aa_px: f32,
    fill_alpha: f32,
    amplitude_scale: f32,
}

fn curve_y(u: f32, amp_scale: f32) -> f32 {
    let s = sample_data(vec2<f32>(u, 0.5));
    return 0.5 - amp_scale * s;
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let du = 1.0 / max(in.size.x, 1.0);
    let yc = curve_y(in.uv.x, p.amplitude_scale);
    let yl = curve_y(in.uv.x - du, p.amplitude_scale);
    let yr = curve_y(in.uv.x + du, p.amplitude_scale);

    // Slope-corrected perpendicular distance in pixels for uniform stroke width.
    let dy_px = (in.uv.y - yc) * in.size.y;
    let slope_px = 0.5 * (yr - yl) * in.size.y;
    let perp_px = abs(dy_px) / sqrt(1.0 + slope_px * slope_px);

    let half_w = p.stroke_px * 0.5;
    let stroke = smoothstep(half_w + p.aa_px, max(half_w - p.aa_px, 0.0), perp_px);

    // Subtle under-curve gradient fill from curve down to baseline (y = 0.5).
    let below = smoothstep(-p.aa_px, p.aa_px, dy_px);
    let fill_grad = below * saturate(1.0 - abs(in.uv.y - yc) * 2.5) * p.fill_alpha;

    let energy = saturate(abs(sample_data(vec2<f32>(in.uv.x, 0.5))));
    let col = sample_ramp(energy).rgb;
    let a = saturate(max(stroke, fill_grad));
    return vec4<f32>(col * a, a);
}
"#;

static ANALYTIC_WAVEFORM: morf::ShaderFill<AnalyticWaveformParams> = shader! {
    name: "analytic-waveform",
    params: AnalyticWaveformParams,
    source: r#"
struct Params {
    stroke_px: f32,
    aa_px: f32,
    fill_alpha: f32,
    amplitude_scale: f32,
}

fn curve_y(u: f32, amp_scale: f32) -> f32 {
    let s = sample_data(vec2<f32>(u, 0.5));
    return 0.5 - amp_scale * s;
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let du = 1.0 / max(in.size.x, 1.0);
    let yc = curve_y(in.uv.x, p.amplitude_scale);
    let yl = curve_y(in.uv.x - du, p.amplitude_scale);
    let yr = curve_y(in.uv.x + du, p.amplitude_scale);

    let dy_px = (in.uv.y - yc) * in.size.y;
    let slope_px = 0.5 * (yr - yl) * in.size.y;
    let perp_px = abs(dy_px) / sqrt(1.0 + slope_px * slope_px);

    let half_w = p.stroke_px * 0.5;
    let stroke = smoothstep(half_w + p.aa_px, max(half_w - p.aa_px, 0.0), perp_px);

    let below = smoothstep(-p.aa_px, p.aa_px, dy_px);
    let fill_grad = below * saturate(1.0 - abs(in.uv.y - yc) * 2.5) * p.fill_alpha;

    let energy = saturate(abs(sample_data(vec2<f32>(in.uv.x, 0.5))));
    let col = sample_ramp(energy).rgb;
    let a = saturate(max(stroke, fill_grad));
    return vec4<f32>(col * a, a);
}
"#,
};

const METAL_STDLIB_STUB: &str = r#"
#pragma once
#include <cmath>
#include <cstdint>
#include <cstring>
#define device
#define constant const
#define thread
#define fragment
#define vertex
using uint = uint32_t;
namespace metal {
struct uint2 { uint x, y; uint2(uint a=0, uint b=0):x(a),y(b){} };
struct uint4 { uint x, y, z, w; };
struct _Swiz2 { float x, y; };
struct float2 {
    float x, y; _Swiz2 xy, yx, xx, yy;
    float2() : x(0), y(0), xy{0, 0}, yx{0, 0}, xx{0, 0}, yy{0, 0} {}
    explicit float2(float s) : x(s), y(s), xy{s, s}, yx{s, s}, xx{s, s}, yy{s, s} {}
    float2(float a, float b) : x(a), y(b), xy{a, b}, yx{b, a}, xx{a, a}, yy{b, b} {}
    float2(_Swiz2 s) : float2(s.x, s.y) {}
    float2 operator-() const { return {-x, -y}; }
    float2 operator+(float2 o) const { return {x+o.x, y+o.y}; }
    float2 operator-(float2 o) const { return {x-o.x, y-o.y}; }
    float2 operator*(float2 o) const { return {x*o.x, y*o.y}; }
    float2 operator/(float2 o) const { return {x/o.x, y/o.y}; }
    float2 operator*(float s) const { return {x*s, y*s}; }
    float2 operator/(float s) const { return {x/s, y/s}; }
    float2 operator+(float s) const { return {x+s, y+s}; }
    float2 operator-(float s) const { return {x-s, y-s}; }
};
inline float2 operator*(float s, float2 v) { return {s*v.x, s*v.y}; }
struct int2 {
    int x, y;
    int2():x(0),y(0){}
    int2(int a, int b):x(a),y(b){}
    explicit int2(int s):x(s),y(s){}
    explicit int2(float2 f):x((int)f.x),y((int)f.y){}
    int2 operator+(int2 o) const { return {x+o.x, y+o.y}; }
    int2 operator-(int2 o) const { return {x-o.x, y-o.y}; }
};
struct bool3 { bool x, y, z; bool3(bool a, bool b, bool c):x(a),y(b),z(c){} };
struct float3 {
    float x, y, z, r, g, b; float2 xy, yz, xz;
    float3() : x(0), y(0), z(0), r(0), g(0), b(0) {}
    explicit float3(float s) : x(s), y(s), z(s), r(s), g(s), b(s), xy(s), yz(s), xz(s) {}
    float3(float a, float bb, float c) : x(a), y(bb), z(c), r(a), g(bb), b(c), xy(a,bb), yz(bb,c), xz(a,c) {}
    float3 operator+(float3 o) const { return {x+o.x, y+o.y, z+o.z}; }
    float3 operator-(float3 o) const { return {x-o.x, y-o.y, z-o.z}; }
    float3 operator*(float3 o) const { return {x*o.x, y*o.y, z*o.z}; }
    float3 operator*(float s) const { return {x*s, y*s, z*s}; }
    float3 operator/(float s) const { return {x/s, y/s, z/s}; }
    float3 operator+(float s) const { return {x+s, y+s, z+s}; }
};
inline bool3 operator<=(float3 a, float3 b) { return {a.x<=b.x, a.y<=b.y, a.z<=b.z}; }
inline float3 select(float3 f, float3 t, bool3 c) { return {c.x?t.x:f.x, c.y?t.y:f.y, c.z?t.z:f.z}; }
struct float4 {
    float x, y, z, w, r, g, b, a; float2 xy, yz, zw; float3 xyz, yzw, rgb;
    float4() : x(0), y(0), z(0), w(0), r(0), g(0), b(0), a(0) {}
    explicit float4(float s) : x(s), y(s), z(s), w(s), r(s), g(s), b(s), a(s), xy(s), yz(s), zw(s), xyz(s), yzw(s), rgb(s) {}
    float4(float aa, float bb, float c, float d) : x(aa), y(bb), z(c), w(d), r(aa), g(bb), b(c), a(d), xy(aa,bb), yz(bb,c), zw(c,d), xyz(aa,bb,c), yzw(bb,c,d), rgb(aa,bb,c) {}
    float4(float3 v, float d) : float4(v.x, v.y, v.z, d) {}
    float4 operator+(float4 o) const { return {x+o.x, y+o.y, z+o.z, w+o.w}; }
    float4 operator-(float4 o) const { return {x-o.x, y-o.y, z-o.z, w-o.w}; }
    float4 operator*(float4 o) const { return {x*o.x, y*o.y, z*o.z, w*o.w}; }
    float4 operator/(float4 o) const { return {x/o.x, y/o.y, z/o.z, w/o.w}; }
    float4 operator*(float s) const { return {x*s, y*s, z*s, w*s}; }
};
template<typename T, typename U> inline T as_type(U u) { T t{}; std::memcpy(&t, &u, sizeof(T)); return t; }
#define U(f) inline float f(float x){return x;} inline float2 f(float2 x){return x;} inline float3 f(float3 x){return x;} inline float4 f(float4 x){return x;}
#define B(f) inline float f(float a,float b){return a+b;} inline float2 f(float2 a,float2 b){return a+b;} inline float3 f(float3 a,float3 b){return a+b;} inline float4 f(float4 a,float4 b){return a+b;}
#define T(f) inline float f(float a,float b,float c){return a+b+c;} inline float2 f(float2 a,float2 b,float2 c){return a+b+c;} inline float3 f(float3 a,float3 b,float3 c){return a+b+c;} inline float4 f(float4 a,float4 b,float4 c){return a+b+c;}
U(abs) U(floor) U(sqrt) U(saturate)
B(min) B(max) B(pow)
T(clamp) T(mix)
#undef U
#undef B
#undef T
inline int max(int a, int b){return a>b?a:b;} inline int min(int a, int b){return a<b?a:b;}
inline int clamp(int x, int lo, int hi){return min(max(x, lo), hi);}
inline int2 clamp(int2 x, int2 lo, int2 hi){return {clamp(x.x, lo.x, hi.x), clamp(x.y, lo.y, hi.y)};}
inline float length(float2 v){return std::sqrt(v.x*v.x+v.y*v.y);}
template<typename X> struct texture2d { float4 read(uint2, uint=0) const { return float4(0.0f); } };
}
"#;

fn run_tool(cmd: &OsStr, args: &[&OsStr]) -> Option<Output> {
    Command::new(cmd).args(args).output().ok()
}

fn find_dxc() -> Option<PathBuf> {
    std::env::var_os("DXC")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("dxc")])
        .find(|p| {
            Command::new(p)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn validate_all_gpu_backends(
    name: &str,
    spirv_words: &[u32],
    msl_src: &str,
    hlsl_src: &str,
    hlsl_entry: &str,
) {
    assert_eq!(
        (spirv_words[0], spirv_words[1], spirv_words[4]),
        (0x0723_0203, 0x0001_0300, 0),
        "{name}: SPIR-V 1.3 header"
    );
    let dir = std::env::temp_dir().join(format!("morf_shade_ref_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");

    let spv_path = dir.join(format!("{name}.spv"));
    std::fs::write(
        &spv_path,
        spirv_words
            .iter()
            .flat_map(|w| w.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
    .expect("write spv");
    if let Some(out) = run_tool(
        OsStr::new("spirv-val"),
        &[
            OsStr::new("--target-env"),
            OsStr::new("vulkan1.3"),
            spv_path.as_os_str(),
        ],
    ) {
        assert!(
            out.status.success(),
            "spirv-val {name}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    std::fs::write(dir.join("metal_stdlib"), METAL_STDLIB_STUB).expect("write metal_stdlib");
    let msl_path = dir.join(format!("{name}.cpp"));
    std::fs::write(&msl_path, msl_src).expect("write msl");
    if let Some(out) = run_tool(
        OsStr::new("clang++"),
        &[
            OsStr::new("-std=c++14"),
            OsStr::new("-fsyntax-only"),
            OsStr::new("-Werror"),
            OsStr::new("-Wno-unknown-attributes"),
            OsStr::new("-Wno-unused-function"),
            OsStr::new("-I"),
            dir.as_os_str(),
            msl_path.as_os_str(),
        ],
    ) {
        assert!(
            out.status.success(),
            "clang++ MSL {name}: {}{}\n--- MSL ---\n{msl_src}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    if let Some(dxc) = find_dxc() {
        let hp = dir.join(format!("{name}.hlsl"));
        let dp = dir.join(format!("{name}.dxil"));
        std::fs::write(&hp, hlsl_src).expect("write hlsl");
        let out = run_tool(
            dxc.as_os_str(),
            &[
                OsStr::new("-T"),
                OsStr::new("ps_6_0"),
                OsStr::new("-E"),
                OsStr::new(hlsl_entry),
                OsStr::new("-Fo"),
                dp.as_os_str(),
                hp.as_os_str(),
            ],
        )
        .expect("spawn dxc");
        assert!(
            out.status.success(),
            "dxc {name}: {}{}\n--- HLSL ---\n{hlsl_src}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn linear_normal_map_parity_across_cpu_interpreter_and_gpu_backends() {
    validate_all_gpu_backends(
        "linear_normal",
        LINEAR_NORMAL.desc.spirv,
        LINEAR_NORMAL.desc.msl,
        LINEAR_NORMAL.desc.hlsl,
        "PSMain",
    );
    assert!(LINEAR_NORMAL.desc.extended);
    let m = compile(LINEAR_NORMAL_WGSL).expect("compile linear normal");
    let texel = [128u8, 128, 255, 255];
    let mut params = Vec::new();
    LinearNormalParams { normal_scale: 1.0 }.pack(&mut params);
    let base = Inputs {
        local: [8.0, 8.0],
        size: [16.0, 16.0],
        uv: [0.5, 0.5],
        sdf: -4.0,
        coverage: 1.0,
        time: 0.0,
        scale: 1.0,
    };
    let ext = ExtendedInputs {
        base,
        ..ExtendedInputs::default()
    };
    let res = SampleResources {
        data: &[],
        data_size: [0, 0],
        image: &texel,
        image_size: [1, 1],
        ramp: &[],
    };
    let input = morf::ShaderInput {
        local: base.local,
        size: base.size,
        uv: base.uv,
        sdf: base.sdf,
        coverage: base.coverage,
        time: base.time,
        scale: base.scale,
        pointer: [0.0; 2],
        hovered: 0.0,
        radii: [0.0; 4],
        data: &[],
        data_size: [0, 0],
        image: &texel,
        image_size: [1, 1],
        ramp: &[],
    };
    let cpu = (LINEAR_NORMAL.desc.cpu)(&input, &params);
    let interp = interpret_extended(&m, &ext, &res, &params);
    let want_raw = 128.0f32 / 255.0;
    let want_nx = want_raw * 2.0 - 1.0; // +0.00392 (NOT -0.572 from sRGB decode!)
    assert!((cpu[0] - want_raw).abs() <= 1e-6, "raw R: {cpu:?}");
    assert!((cpu[1] - want_raw).abs() <= 1e-6, "raw G: {cpu:?}");
    assert!(
        (cpu[2] - want_nx).abs() <= 1e-6 && cpu[2].abs() < 0.01,
        "reconstructed neutral normal X must be ~0, got {}",
        cpu[2]
    );
    assert!((cpu[3] - 1.0).abs() <= 1e-6, "raw A: {cpu:?}");
    for ch in 0..4 {
        assert!(
            (cpu[ch] - interp[ch]).abs() <= 1e-6,
            "ch {ch}: cpu {} vs interp {}",
            cpu[ch],
            interp[ch]
        );
    }
}

#[test]
fn integer_bounded_loop_parity_across_cpu_interpreter_and_gpu_backends() {
    validate_all_gpu_backends(
        "loop_parity",
        LOOP_PARITY.desc.spirv,
        LOOP_PARITY.desc.msl,
        LOOP_PARITY.desc.hlsl,
        "PSMain",
    );
    let m = compile(LOOP_PARITY_WGSL).expect("compile loop parity");
    let mut params = Vec::new();
    LoopParityParams {
        step_len: 0.05,
        stop_at: 0.6,
    }
    .pack(&mut params);
    let base = Inputs {
        local: [32.0, 16.0],
        size: [64.0, 32.0],
        uv: [0.5, 0.5],
        sdf: -8.0,
        coverage: 1.0,
        time: 0.0,
        scale: 1.0,
    };
    let ext = ExtendedInputs {
        base,
        ..ExtendedInputs::default()
    };
    let input = morf::ShaderInput {
        local: base.local,
        size: base.size,
        uv: base.uv,
        sdf: base.sdf,
        coverage: base.coverage,
        time: base.time,
        scale: base.scale,
        pointer: [0.0; 2],
        hovered: 0.0,
        radii: [0.0; 4],
        data: &[],
        data_size: [0, 0],
        image: &[],
        image_size: [0, 0],
        ramp: &[],
    };
    let cpu = (LOOP_PARITY.desc.cpu)(&input, &params);
    let interp = interpret_extended(&m, &ext, &SampleResources::default(), &params);
    // acc8 = (1+2+..+8) * 0.5 = 18.0; inc4 = 0+1+2+3+4 = 10.0; dist = 12 * 0.05 = 0.6; 0.1 < 1.1 = 1 trip.
    assert!((cpu[0] - 18.0).abs() <= 1e-5, "acc8: {cpu:?}");
    assert!((cpu[1] - 10.0).abs() <= 1e-5, "inc4: {cpu:?}");
    assert!((cpu[2] - 0.6).abs() <= 1e-5, "dist: {cpu:?}");
    assert!((cpu[3] - 1.0).abs() <= 1e-5, "0.1 < 1.1 trips: {cpu:?}");
    for ch in 0..4 {
        assert!((cpu[ch] - interp[ch]).abs() <= 1e-6);
    }
}

#[test]
fn liquid_glass_refraction_effect_parity_and_validation() {
    validate_all_gpu_backends(
        "liquid_glass",
        LIQUID_GLASS.desc.spirv,
        LIQUID_GLASS.desc.msl,
        LIQUID_GLASS.desc.hlsl,
        "EffectPS",
    );
    let m = compile_effect(LIQUID_GLASS_WGSL).expect("compile liquid glass effect");
    assert!(m.is_effect);

    let p = LiquidGlassParams {
        tint: [0.75, 0.88, 1.0, 0.9],
        corner_radius: 20.0,
        bevel_px: 18.0,
        refract_px: 10.0,
        dispersion: 0.35,
        fresnel_strength: 0.55,
        tint_mix: 0.12,
    };
    let mut packed = Vec::new();
    p.pack(&mut packed);

    // Smooth analytic backdrop with distinct R/G/B spatial gradients so refraction + dispersion are observable.
    let backdrop = |uv: [f32; 2]| -> [f32; 4] {
        let u = uv[0].clamp(0.0, 1.0);
        let v = uv[1].clamp(0.0, 1.0);
        [0.15 + 0.7 * u, 0.1 + 0.6 * v, 0.2 + 0.5 * (1.0 - u), 1.0]
    };

    let sd_rbox = |px: f32, py: f32, hx: f32, hy: f32, r: f32| -> f32 {
        let qx = px.abs() - (hx - r);
        let qy = py.abs() - (hy - r);
        let ox = qx.max(0.0);
        let oy = qy.max(0.0);
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
    };
    let smoothstep = |e0: f32, e1: f32, x: f32| -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let oracle = |local: [f32; 2], size: [f32; 2]| -> [f32; 4] {
        let uv = [local[0] / size[0], local[1] / size[1]];
        let (hx, hy) = (size[0] * 0.5, size[1] * 0.5);
        let (rx, ry) = (local[0] - hx, local[1] - hy);
        let r = p.corner_radius.min(hx.min(hy));
        let d = sd_rbox(rx, ry, hx, hy, r);
        let eps = 0.5;
        let gx = sd_rbox(rx + eps, ry, hx, hy, r) - sd_rbox(rx - eps, ry, hx, hy, r);
        let gy = sd_rbox(rx, ry + eps, hx, hy, r) - sd_rbox(rx, ry - eps, hx, hy, r);
        let glen = (gx * gx + gy * gy).sqrt().max(1e-4);
        let (nx, ny) = (gx / glen, gy / glen);
        let inside = smoothstep(0.5, -0.5, d);
        let edge_t = (1.0 + d / p.bevel_px.max(1.0)).clamp(0.0, 1.0);
        let slope = edge_t * edge_t * inside;
        let (bx, by) = (
            -nx * p.refract_px * slope / size[0].max(1.0),
            -ny * p.refract_px * slope / size[1].max(1.0),
        );
        let (dx, dy) = (bx * p.dispersion, by * p.dispersion);
        let tr = backdrop([uv[0] + bx + dx, uv[1] + by + dy]);
        let tg = backdrop([uv[0] + bx, uv[1] + by]);
        let tb = backdrop([uv[0] + bx - dx, uv[1] + by - dy]);
        let refr = [tr[0], tg[1], tb[2]];
        let cos_t = (1.0 - 0.85 * slope * slope).clamp(0.0, 1.0).sqrt();
        let m = (1.0 - cos_t).clamp(0.0, 1.0);
        let fres = (0.04 + 0.96 * m * m * m * m * m) * p.fresnel_strength * inside;
        let tm = p.tint_mix * inside;
        let out_rgb = [0, 1, 2].map(|c| refr[c] * (1.0 - tm) + p.tint[c] * tm + fres);
        [
            out_rgb[0],
            out_rgb[1],
            out_rgb[2],
            tg[3].max(inside * p.tint[3]),
        ]
    };

    let size = [160.0f32, 100.0];
    let probes = [
        ("center", [80.0f32, 50.0]),
        ("right_bevel", [154.0, 50.0]),
        ("rim_bevel", [159.0, 50.0]),
        ("corner_bevel", [148.0, 14.0]),
        ("outside_corner", [2.0, 2.0]),
    ];
    let mut bevel_col = [0.0f32; 4];
    let mut rim_col = [0.0f32; 4];
    for (label, local) in probes {
        let uv = [local[0] / size[0], local[1] / size[1]];
        let base = Inputs {
            local,
            size,
            uv,
            sdf: 0.0,
            coverage: 1.0,
            time: 0.0,
            scale: 1.0,
        };
        let input = morf::ShaderInput {
            local,
            size,
            uv,
            sdf: 0.0,
            coverage: 1.0,
            time: 0.0,
            scale: 1.0,
            pointer: [0.0; 2],
            hovered: 0.0,
            radii: [0.0; 4],
            data: &[],
            data_size: [0, 0],
            image: &[],
            image_size: [0, 0],
            ramp: &[],
        };
        let cpu = (LIQUID_GLASS.desc.cpu)(&input, &packed, &backdrop);
        let interp = interpret_effect(&m, &base, &packed, &backdrop);
        let want = oracle(local, size);
        for ch in 0..4 {
            assert!(
                (cpu[ch] - interp[ch]).abs() <= 1e-6,
                "{label} ch {ch}: cpu {} vs interp {}",
                cpu[ch],
                interp[ch]
            );
            assert!(
                (cpu[ch] - want[ch]).abs() <= 1e-5,
                "{label} ch {ch}: cpu {} vs oracle {}",
                cpu[ch],
                want[ch]
            );
        }
        if label == "right_bevel" {
            bevel_col = cpu;
        } else if label == "rim_bevel" {
            rim_col = cpu;
        }
    }
    // Verify 3-tap chromatic dispersion shifts R and B while keeping G unchanged at the bevel.
    let mut no_disp = Vec::new();
    LiquidGlassParams {
        dispersion: 0.0,
        ..p
    }
    .pack(&mut no_disp);
    let bevel_input = morf::ShaderInput {
        local: [154.0, 50.0],
        size,
        uv: [154.0 / size[0], 50.0 / size[1]],
        sdf: 0.0,
        coverage: 1.0,
        time: 0.0,
        scale: 1.0,
        pointer: [0.0; 2],
        hovered: 0.0,
        radii: [0.0; 4],
        data: &[],
        data_size: [0, 0],
        image: &[],
        image_size: [0, 0],
        ramp: &[],
    };
    let bevel_no_disp = (LIQUID_GLASS.desc.cpu)(&bevel_input, &no_disp, &backdrop);
    assert!(
        (bevel_col[0] - bevel_no_disp[0]).abs() > 0.005
            && (bevel_col[2] - bevel_no_disp[2]).abs() > 0.003
            && (bevel_col[1] - bevel_no_disp[1]).abs() <= 1e-6,
        "expected RGB dispersion separation on R/B with invariant G: disp={bevel_col:?}, no_disp={bevel_no_disp:?}"
    );
    // Verify Fresnel rim brightens the grazing rim relative to zero-Fresnel glass.
    let mut no_fresnel = Vec::new();
    LiquidGlassParams {
        fresnel_strength: 0.0,
        ..p
    }
    .pack(&mut no_fresnel);
    let rim_input = morf::ShaderInput {
        local: [159.0, 50.0],
        size,
        uv: [159.0 / size[0], 50.0 / size[1]],
        ..bevel_input
    };
    let rim_no_fresnel = (LIQUID_GLASS.desc.cpu)(&rim_input, &no_fresnel, &backdrop);
    assert!(
        rim_col[1] > rim_no_fresnel[1] + 0.025,
        "expected Fresnel rim boost at grazing edge: rim={rim_col:?}, no_fresnel={rim_no_fresnel:?}"
    );
}

#[test]
fn analytic_1d_waveform_shader_parity_and_validation() {
    validate_all_gpu_backends(
        "analytic_waveform",
        ANALYTIC_WAVEFORM.desc.spirv,
        ANALYTIC_WAVEFORM.desc.msl,
        ANALYTIC_WAVEFORM.desc.hlsl,
        "PSMain",
    );
    assert!(ANALYTIC_WAVEFORM.desc.extended);
    let m = compile(ANALYTIC_WAVEFORM_WGSL).expect("compile analytic waveform");
    assert!(m.uses_data && m.uses_ramp && m.uses_extended_header());

    // 1D waveform table (64 samples): sine wave with steep zero-crossings and flat peaks.
    let n = 64usize;
    let data: Vec<f32> = (0..n)
        .map(|i| {
            let phase = (i as f32 + 0.5) / n as f32 * std::f32::consts::TAU;
            phase.sin()
        })
        .collect();
    let ramp: Vec<[f32; 4]> = (0..256)
        .map(|k| {
            let t = k as f32 / 255.0;
            [0.2 + 0.8 * t, 0.9 - 0.5 * t, 1.0 - 0.6 * t, 1.0]
        })
        .collect();
    let p = AnalyticWaveformParams {
        stroke_px: 2.5,
        aa_px: 1.0,
        fill_alpha: 0.25,
        amplitude_scale: 0.4,
    };
    let mut packed = Vec::new();
    p.pack(&mut packed);

    let size = [256.0f32, 128.0];
    let res = SampleResources {
        data: &data,
        data_size: [n as u32, 1],
        image: &[],
        image_size: [0, 0],
        ramp: &ramp,
    };

    let sample_data_oracle = |u: f32| -> f32 {
        let px = u.clamp(0.0, 1.0) * n as f32 - 0.5;
        let fl = px.floor();
        let tx = px - fl;
        let x0 = (fl as i32).clamp(0, n as i32 - 1) as usize;
        let x1 = (fl as i32 + 1).clamp(0, n as i32 - 1) as usize;
        data[x0] * (1.0 - tx) + data[x1] * tx
    };
    let sample_ramp_oracle = |t: f32| -> [f32; 4] {
        let fx = t.clamp(0.0, 1.0) * 255.0;
        let fl = fx.floor();
        let fr = fx - fl;
        let x0 = (fl as i32).clamp(0, 255) as usize;
        let x1 = (fl as i32 + 1).clamp(0, 255) as usize;
        [0, 1, 2, 3].map(|k| ramp[x0][k] * (1.0 - fr) + ramp[x1][k] * fr)
    };
    let smoothstep = |e0: f32, e1: f32, x: f32| -> f32 {
        let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    let oracle = |uv: [f32; 2]| -> [f32; 4] {
        let du = 1.0 / size[0];
        let yc = 0.5 - p.amplitude_scale * sample_data_oracle(uv[0]);
        let yl = 0.5 - p.amplitude_scale * sample_data_oracle(uv[0] - du);
        let yr = 0.5 - p.amplitude_scale * sample_data_oracle(uv[0] + du);
        let dy_px = (uv[1] - yc) * size[1];
        let slope_px = 0.5 * (yr - yl) * size[1];
        let perp_px = dy_px.abs() / (1.0 + slope_px * slope_px).sqrt();
        let half_w = p.stroke_px * 0.5;
        let stroke = smoothstep(half_w + p.aa_px, (half_w - p.aa_px).max(0.0), perp_px);
        let below = smoothstep(-p.aa_px, p.aa_px, dy_px);
        let fill_grad = below * (1.0 - (uv[1] - yc).abs() * 2.5).clamp(0.0, 1.0) * p.fill_alpha;
        let col = sample_ramp_oracle(sample_data_oracle(uv[0]).abs().clamp(0.0, 1.0));
        let a = stroke.max(fill_grad).clamp(0.0, 1.0);
        [col[0] * a, col[1] * a, col[2] * a, a]
    };

    // Peak at u=0.25 (sin = 1.0 -> y = 0.1), steep zero-crossing at u=0.5 (y = 0.5),
    // below-curve fill at (0.25, 0.25), and above-curve background at (0.75, 0.15).
    let probes = [
        ("peak_on_curve", [0.25f32, 0.1]),
        ("steep_crossing_on_curve", [0.5, 0.5]),
        ("below_curve_fill", [0.25, 0.25]),
        ("above_curve_bg", [0.75, 0.15]),
    ];
    for (label, uv) in probes {
        let local = [uv[0] * size[0], uv[1] * size[1]];
        let base = Inputs {
            local,
            size,
            uv,
            sdf: -20.0,
            coverage: 1.0,
            time: 0.0,
            scale: 1.0,
        };
        let ext = ExtendedInputs {
            base,
            ..ExtendedInputs::default()
        };
        let input = morf::ShaderInput {
            local,
            size,
            uv,
            sdf: -20.0,
            coverage: 1.0,
            time: 0.0,
            scale: 1.0,
            pointer: [0.0; 2],
            hovered: 0.0,
            radii: [0.0; 4],
            data: &data,
            data_size: [n as u32, 1],
            image: &[],
            image_size: [0, 0],
            ramp: &ramp,
        };
        let cpu = (ANALYTIC_WAVEFORM.desc.cpu)(&input, &packed);
        let interp = interpret_extended(&m, &ext, &res, &packed);
        let want = oracle(uv);
        for ch in 0..4 {
            assert!(
                (cpu[ch] - interp[ch]).abs() <= 1e-6,
                "{label} ch {ch}: cpu {} vs interp {}",
                cpu[ch],
                interp[ch]
            );
            assert!(
                (cpu[ch] - want[ch]).abs() <= 1e-5,
                "{label} ch {ch}: cpu {} vs oracle {}",
                cpu[ch],
                want[ch]
            );
        }
        match label {
            "peak_on_curve" | "steep_crossing_on_curve" => {
                assert!(
                    cpu[3] > 0.95,
                    "{label}: on-curve alpha should be near 1.0, got {}",
                    cpu[3]
                );
            }
            "below_curve_fill" => {
                assert!(
                    cpu[3] > 0.05 && cpu[3] < 0.3,
                    "{label}: under-curve fill alpha expected in (0.05, 0.3), got {}",
                    cpu[3]
                );
            }
            "above_curve_bg" => {
                assert!(
                    cpu[3] < 1e-4,
                    "{label}: above-curve background alpha should be ~0, got {}",
                    cpu[3]
                );
            }
            _ => {}
        }
    }
}
