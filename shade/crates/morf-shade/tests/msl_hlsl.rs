//! Validates `morf-shade-compiler`'s MSL and HLSL back ends on Linux:
//! - HLSL (fills, extended inputs + sample_data/image/ramp, and `sample(uv)` effects) is compiled to SM 6.0 DXIL
//!   via DXC (`DXC` env var or `dxc` on PATH).
//! - MSL (fills, extended inputs + sample_data/image/ramp, and `sample(uv)` effects) is syntax- and type-checked
//!   via `clang++ -std=c++14 -fsyntax-only` against a strict `metal_stdlib` header.

use std::ffi::OsStr;
use std::path::PathBuf;
use std::process::{Command, Output};

use morf_shade_compiler::{compile, compile_effect, hlsl, hlsl_effect, msl, msl_effect};

const EXTENDED_FILL: &str = r#"
struct Params { gain: f32 }
fn blend_tex(uv: vec2<f32>, g: f32) -> vec4<f32> {
    let d = sample_data(uv);
    let img = sample_image(uv);
    let lin = sample_image_linear(uv);
    let r = sample_ramp(saturate(d * g));
    return mix(mix(img, lin, 0.25), r, 0.5);
}
fn shade(in: Input, p: Params) -> vec4<f32> {
    let c = blend_tex(in.uv, p.gain);
    let h = in.hovered * 0.25 + length(in.pointer) * 0.001 + in.radii.x * 0.01;
    return premultiplied(saturate(c.rgb + vec3<f32>(h)), c.a);
}
"#;

const EFFECT_SRC: &str = r#"
struct Params { amount: f32 }
fn shade(in: Input, p: Params) -> vec4<f32> {
    let c0 = sample(in.uv);
    let c1 = sample(in.uv + vec2<f32>(p.amount / in.size.x, 0.0));
    return mix(c0, c1, 0.5);
}
"#;

fn shaders() -> Vec<(String, String)> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut out: Vec<(String, String)> = ["tests/shaders", "benches/shaders"]
        .into_iter()
        .flat_map(|rel| {
            std::fs::read_dir(root.join(rel))
                .expect(rel)
                .filter_map(|e| {
                    let p = e.expect("entry").path();
                    let name = p.file_name().expect("name").to_string_lossy().into_owned();
                    if name == "chromatic.wgsl" {
                        return None;
                    }
                    Some((name, std::fs::read_to_string(&p).expect("read")))
                })
        })
        .collect();
    out.sort();
    out.push(("extended_sampling.wgsl".into(), EXTENDED_FILL.into()));
    out
}

fn find_dxc() -> Option<PathBuf> {
    let candidates = std::env::var_os("DXC")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from("dxc")]);
    candidates.into_iter().find(|p| {
        Command::new(p)
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success())
    })
}

fn run_tool(cmd: &OsStr, args: &[&OsStr]) -> Option<Output> {
    Command::new(cmd).args(args).output().ok()
}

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
    float x, y;
    _Swiz2 xy, yx, xx, yy;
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
inline float2 operator+(float s, float2 v) { return {s+v.x, s+v.y}; }
inline float2 operator-(float s, float2 v) { return {s-v.x, s-v.y}; }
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
    float3(float2 a, float c) : float3(a.x, a.y, c) {}
    float3(float a, float2 bb) : float3(a, bb.x, bb.y) {}
    float3 operator-() const { return {-x, -y, -z}; }
    float3 operator+(float3 o) const { return {x+o.x, y+o.y, z+o.z}; }
    float3 operator-(float3 o) const { return {x-o.x, y-o.y, z-o.z}; }
    float3 operator*(float3 o) const { return {x*o.x, y*o.y, z*o.z}; }
    float3 operator/(float3 o) const { return {x/o.x, y/o.y, z/o.z}; }
    float3 operator*(float s) const { return {x*s, y*s, z*s}; }
    float3 operator/(float s) const { return {x/s, y/s, z/s}; }
    float3 operator+(float s) const { return {x+s, y+s, z+s}; }
    float3 operator-(float s) const { return {x-s, y-s, z-s}; }
};
inline float3 operator*(float s, float3 v) { return {s*v.x, s*v.y, s*v.z}; }
inline float3 operator+(float s, float3 v) { return {s+v.x, s+v.y, s+v.z}; }
inline float3 operator-(float s, float3 v) { return {s-v.x, s-v.y, s-v.z}; }
inline bool3 operator<=(float3 a, float3 b) { return {a.x<=b.x, a.y<=b.y, a.z<=b.z}; }
inline float3 select(float3 f, float3 t, bool3 c) { return {c.x?t.x:f.x, c.y?t.y:f.y, c.z?t.z:f.z}; }
struct float4 {
    float x, y, z, w, r, g, b, a; float2 xy, yz, zw; float3 xyz, yzw, rgb;
    float4() : x(0), y(0), z(0), w(0), r(0), g(0), b(0), a(0) {}
    explicit float4(float s) : x(s), y(s), z(s), w(s), r(s), g(s), b(s), a(s), xy(s), yz(s), zw(s), xyz(s), yzw(s), rgb(s) {}
    float4(float aa, float bb, float c, float d) : x(aa), y(bb), z(c), w(d), r(aa), g(bb), b(c), a(d), xy(aa,bb), yz(bb,c), zw(c,d), xyz(aa,bb,c), yzw(bb,c,d), rgb(aa,bb,c) {}
    float4(float3 v, float d) : float4(v.x, v.y, v.z, d) {}
    float4(float2 u, float2 v) : float4(u.x, u.y, v.x, v.y) {}
    float4(float2 u, float c, float d) : float4(u.x, u.y, c, d) {}
    float4(float aa, float3 v) : float4(aa, v.x, v.y, v.z) {}
    float4 operator-() const { return {-x, -y, -z, -w}; }
    float4 operator+(float4 o) const { return {x+o.x, y+o.y, z+o.z, w+o.w}; }
    float4 operator-(float4 o) const { return {x-o.x, y-o.y, z-o.z, w-o.w}; }
    float4 operator*(float4 o) const { return {x*o.x, y*o.y, z*o.z, w*o.w}; }
    float4 operator/(float4 o) const { return {x/o.x, y/o.y, z/o.z, w/o.w}; }
    float4 operator*(float s) const { return {x*s, y*s, z*s, w*s}; }
    float4 operator/(float s) const { return {x/s, y/s, z/s, w/s}; }
};
inline float4 operator*(float s, float4 v) { return {s*v.x, s*v.y, s*v.z, s*v.w}; }
template<typename T, typename U> inline T as_type(U u) { T t{}; std::memcpy(&t, &u, sizeof(T)); return t; }
#define U(f) inline float f(float x){return x;} inline float2 f(float2 x){return x;} inline float3 f(float3 x){return x;} inline float4 f(float4 x){return x;}
#define B(f) inline float f(float a,float b){return a+b;} inline float2 f(float2 a,float2 b){return a+b;} inline float3 f(float3 a,float3 b){return a+b;} inline float4 f(float4 a,float4 b){return a+b;}
#define T(f) inline float f(float a,float b,float c){return a+b+c;} inline float2 f(float2 a,float2 b,float2 c){return a+b+c;} inline float3 f(float3 a,float3 b,float3 c){return a+b+c;} inline float4 f(float4 a,float4 b,float4 c){return a+b+c;}
U(abs) U(floor) U(ceil) U(sqrt) U(rsqrt) U(exp) U(exp2) U(log) U(log2) U(sin) U(cos) U(tan) U(asin) U(acos) U(atan) U(sign) U(trunc) U(rint) U(saturate)
B(min) B(max) B(pow) B(step) B(atan2) B(fmod)
T(clamp) T(mix)
#undef U
#undef B
#undef T
inline int max(int a, int b){return a>b?a:b;} inline int min(int a, int b){return a<b?a:b;}
inline int clamp(int x, int lo, int hi){return min(max(x, lo), hi);}
inline int2 clamp(int2 x, int2 lo, int2 hi){return {clamp(x.x, lo.x, hi.x), clamp(x.y, lo.y, hi.y)};}
inline float dot(float2 a, float2 b){return a.x*b.x+a.y*b.y;} inline float dot(float3 a, float3 b){return a.x*b.x+a.y*b.y+a.z*b.z;} inline float dot(float4 a, float4 b){return a.x*b.x+a.y*b.y+a.z*b.z+a.w*b.w;}
inline float length(float2 v){return std::sqrt(dot(v,v));} inline float length(float3 v){return std::sqrt(dot(v,v));} inline float length(float4 v){return std::sqrt(dot(v,v));}
inline float distance(float2 a, float2 b){return length(a-b);} inline float distance(float3 a, float3 b){return length(a-b);} inline float distance(float4 a, float4 b){return length(a-b);}
inline float2 normalize(float2 v){return v/length(v);} inline float3 normalize(float3 v){return v/length(v);} inline float4 normalize(float4 v){return v/length(v);}
inline float3 cross(float3 a, float3 b){return {a.y*b.z-a.z*b.y, a.z*b.x-a.x*b.z, a.x*b.y-a.y*b.x};}
inline float2 reflect(float2 i, float2 n){return i-2.0f*dot(n,i)*n;} inline float3 reflect(float3 i, float3 n){return i-2.0f*dot(n,i)*n;} inline float4 reflect(float4 i, float4 n){return i-2.0f*dot(n,i)*n;}
inline float2 refract(float2 i, float2 n, float e){return i*e+n;} inline float3 refract(float3 i, float3 n, float e){return i*e+n;} inline float4 refract(float4 i, float4 n, float e){return i*e+n;}
template<typename X> struct texture2d { float4 read(uint2, uint=0) const { return float4(0.0f); } };
}
"#;

#[test]
fn hlsl_compiles_to_dxil_with_dxc() {
    let Some(dxc) = find_dxc() else {
        // silent-skip-ok: DXC not present on host (set DXC or install dxc on PATH).
        eprintln!("dxc missing: HLSL DXIL validation skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("morf_shade_dxc_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    for (name, src) in shaders() {
        let code = hlsl(&compile(&src).expect(&name));
        let (hp, dp) = (
            dir.join(format!("{name}.hlsl")),
            dir.join(format!("{name}.dxil")),
        );
        std::fs::write(&hp, &code).expect("write hlsl");
        let out = run_tool(
            dxc.as_os_str(),
            &[
                OsStr::new("-T"),
                OsStr::new("ps_6_0"),
                OsStr::new("-E"),
                OsStr::new("PSMain"),
                OsStr::new("-Fo"),
                dp.as_os_str(),
                hp.as_os_str(),
            ],
        )
        .expect("spawn dxc");
        assert!(
            out.status.success(),
            "dxc {name}: {}{}\n--- HLSL ---\n{code}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let dxil = std::fs::read(&dp).expect("read dxil");
        assert!(
            dxil.len() > 32 && &dxil[..4] == b"DXBC",
            "{name}: valid DXIL container"
        );
    }
    // Effect shaders (`sample(uv)`), including `#680` `chromatic.wgsl`.
    let chrom = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/chromatic.wgsl"),
    )
    .expect("read chromatic.wgsl");
    for (ename, esrc) in [("effect", EFFECT_SRC), ("chromatic", chrom.as_str())] {
        let eff = hlsl_effect(&compile_effect(esrc).expect(ename));
        let (ehp, edp) = (
            dir.join(format!("{ename}.hlsl")),
            dir.join(format!("{ename}.dxil")),
        );
        std::fs::write(&ehp, &eff).expect("write effect hlsl");
        let out = run_tool(
            dxc.as_os_str(),
            &[
                OsStr::new("-T"),
                OsStr::new("ps_6_0"),
                OsStr::new("-E"),
                OsStr::new("EffectPS"),
                OsStr::new("-Fo"),
                edp.as_os_str(),
                ehp.as_os_str(),
            ],
        )
        .expect("spawn dxc");
        assert!(
            out.status.success(),
            "dxc {ename}: {}{}\n--- HLSL ---\n{eff}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let dxil = std::fs::read(&edp).expect("read dxil");
        assert!(
            dxil.len() > 32 && &dxil[..4] == b"DXBC",
            "{ename}: valid DXIL container"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn msl_typechecks_with_clang() {
    let dir = std::env::temp_dir().join(format!("morf_shade_msl_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    std::fs::write(dir.join("metal_stdlib"), METAL_STDLIB_STUB).expect("write stub");
    let mut cases: Vec<(String, String)> = shaders()
        .into_iter()
        .map(|(n, s)| {
            let code = msl(&compile(&s).expect(&n));
            (n, code)
        })
        .collect();
    let chrom = std::fs::read_to_string(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/shaders/chromatic.wgsl"),
    )
    .expect("read chromatic.wgsl");
    cases.push((
        "effect.wgsl".into(),
        msl_effect(&compile_effect(EFFECT_SRC).expect("effect")),
    ));
    cases.push((
        "chromatic.wgsl".into(),
        msl_effect(&compile_effect(&chrom).expect("chromatic")),
    ));
    for (name, code) in cases {
        let mp = dir.join(format!("{name}.cpp"));
        std::fs::write(&mp, &code).expect("write msl");
        let Some(out) = run_tool(
            OsStr::new("clang++"),
            &[
                OsStr::new("-std=c++14"),
                OsStr::new("-fsyntax-only"),
                OsStr::new("-Werror"),
                OsStr::new("-Wno-unknown-attributes"),
                OsStr::new("-Wno-unused-function"),
                OsStr::new("-I"),
                dir.as_os_str(),
                mp.as_os_str(),
            ],
        ) else {
            // silent-skip-ok: clang++ not present on host.
            eprintln!("clang++ missing: MSL syntax check skipped");
            break;
        };
        assert!(
            out.status.success(),
            "clang++ MSL {name}: {}{}\n--- MSL ---\n{code}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
