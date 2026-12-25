//! Metal backend ABI, layout, 3-slot staging, L-shape damage, cache-path, and strict `clang++` MSL
//! shader parity tests (runs on Linux and macOS).

#![cfg(feature = "metal-ffi")]

use core::mem::{align_of, offset_of, size_of};
use std::path::PathBuf;
use std::process::Command;

use morf_hal_core::ffi::{FfiError, RenderPassDesc, ScissorRect};
use morf_hal_metal::{
    ATLAS_STAGING_BYTES, ATLAS_STAGING_GROW_STEP, CGSize, DEFAULT_FRAME_SPEC, DrawableTracker,
    FRAMES_IN_FLIGHT, MTLClearColor, MTLOrigin, MTLRegion, MTLScissorRect, MTLSize, MTLViewport,
    MetalEncoderCache, MetalPassState, MetalStagingPool, POST_MSL_SRC, QUAD_MSL_SRC,
    STROKE_MSL_SRC, atlas_staging_range, atlas_staging_range_for, builtin_shader_fingerprint,
    clamp_damage_tiles, consume_frame_spec, pipeline_cache_path, present_uv_scale, quad_spec_flags,
    resolve_atlas_slot_bytes, resolve_shader_binding, set_pipeline_cache_dir, staging_layout,
    staging_layout_with_atlas, stroke_spec_flags, stroke_window_extent,
};

/// Strict C++14 stub of `<metal_stdlib>` covering every MSL 2.1+ type, qualifier, texture op, and
/// math builtin used by `quad.metal`, `stroke.metal`, and `post.metal`.
const STRICT_METAL_STDLIB_HEADER: &str = r#"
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
struct bool3 {
    bool x, y, z;
    bool3(bool a = false, bool b = false, bool c = false) : x(a), y(b), z(c) {}
};
inline bool all(bool3 v) { return v.x && v.y && v.z; }
inline bool any(bool3 v) { return v.x || v.y || v.z; }

struct uint2 {
    uint x, y;
    uint2(uint a = 0, uint b = 0) : x(a), y(b) {}
};
struct uint4 {
    uint x, y, z, w;
    uint4(uint a = 0, uint b = 0, uint c = 0, uint d = 0) : x(a), y(b), z(c), w(d) {}
};
struct int2 {
    int x, y;
    int2() : x(0), y(0) {}
    int2(int a, int b) : x(a), y(b) {}
    explicit int2(int s) : x(s), y(s) {}
    int2 operator+(int2 o) const { return {x + o.x, y + o.y}; }
    int2 operator-(int2 o) const { return {x - o.x, y - o.y}; }
};

struct float2 {
    float x, y;
    float2() : x(0), y(0) {}
    explicit float2(float s) : x(s), y(s) {}
    float2(float a, float b) : x(a), y(b) {}
    explicit operator int2() const { return {static_cast<int>(x), static_cast<int>(y)}; }
    float2 operator-() const { return {-x, -y}; }
    float2 operator+(float2 o) const { return {x + o.x, y + o.y}; }
    float2 operator-(float2 o) const { return {x - o.x, y - o.y}; }
    float2 operator*(float2 o) const { return {x * o.x, y * o.y}; }
    float2 operator/(float2 o) const { return {x / o.x, y / o.y}; }
    float2 operator*(float s) const { return {x * s, y * s}; }
    float2 operator/(float s) const { return {x / s, y / s}; }
    float2 operator+(float s) const { return {x + s, y + s}; }
    float2 operator-(float s) const { return {x - s, y - s}; }
    float2& operator+=(float2 o) { x += o.x; y += o.y; return *this; }
};
inline float2 operator*(float s, float2 v) { return {s * v.x, s * v.y}; }

struct float3 {
    float x, y, z;
    float r, g, b;
    float3() : x(0), y(0), z(0), r(0), g(0), b(0) {}
    explicit float3(float s) : x(s), y(s), z(s), r(s), g(s), b(s) {}
    float3(float a, float b_, float c) : x(a), y(b_), z(c), r(a), g(b_), b(c) {}
    float3(float2 v, float c) : x(v.x), y(v.y), z(c), r(v.x), g(v.y), b(c) {}
    float2 xy;
    float3 operator+(float3 o) const { return {x + o.x, y + o.y, z + o.z}; }
    float3 operator-(float3 o) const { return {x - o.x, y - o.y, z - o.z}; }
    float3 operator*(float3 o) const { return {x * o.x, y * o.y, z * o.z}; }
    float3 operator/(float3 o) const { return {x / o.x, y / o.y, z / o.z}; }
    float3 operator+(float s) const { return {x + s, y + s, z + s}; }
    float3 operator-(float s) const { return {x - s, y - s, z - s}; }
    float3 operator*(float s) const { return {x * s, y * s, z * s}; }
    float3 operator/(float s) const { return {x / s, y / s, z / s}; }
    bool3 operator<=(float3 o) const { return {x <= o.x, y <= o.y, z <= o.z}; }
    bool3 operator>(float3 o) const { return {x > o.x, y > o.y, z > o.z}; }
};
inline float3 operator*(float s, float3 v) { return {s * v.x, s * v.y, s * v.z}; }
inline float3 operator-(float s, float3 v) { return {s - v.x, s - v.y, s - v.z}; }

struct float4 {
    float x, y, z, w;
    float r, g, b, a;
    float2 xy, zw;
    float3 rgb;
    float4() : x(0), y(0), z(0), w(0), r(0), g(0), b(0), a(0), xy(), zw(), rgb() {}
    explicit float4(float s) : x(s), y(s), z(s), w(s), r(s), g(s), b(s), a(s), xy(s), zw(s), rgb(s) {}
    float4(float a_, float b_, float c_, float d_) : x(a_), y(b_), z(c_), w(d_), r(a_), g(b_), b(c_), a(d_), xy(a_, b_), zw(c_, d_), rgb(a_, b_, c_) {}
    float4(float2 p, float2 q) : float4(p.x, p.y, q.x, q.y) {}
    float4(float2 p, float c_, float d_) : float4(p.x, p.y, c_, d_) {}
    float4(float a_, float b_, float2 q) : float4(a_, b_, q.x, q.y) {}
    float4(float3 v, float d_) : float4(v.x, v.y, v.z, d_) {}
    float4 operator+(float4 o) const { return {x + o.x, y + o.y, z + o.z, w + o.w}; }
    float4 operator-(float4 o) const { return {x - o.x, y - o.y, z - o.z, w - o.w}; }
    float4 operator*(float4 o) const { return {x * o.x, y * o.y, z * o.z, w * o.w}; }
    float4 operator*(float s) const { return {x * s, y * s, z * s, w * s}; }
    float4 operator/(float s) const { return {x / s, y / s, z / s, w / s}; }
    float4& operator*=(float s) { x *= s; y *= s; z *= s; w *= s; return *this; }
    float4& operator*=(float4 o) { x *= o.x; y *= o.y; z *= o.z; w *= o.w; return *this; }
};

struct sampler {};
struct level { float v; explicit level(float x) : v(x) {} };

template<typename T>
struct texture2d {
    uint get_width() const { return 1024u; }
    uint get_height() const { return 1024u; }
    float4 read(uint2 coord, uint lod = 0) const { (void)coord; (void)lod; return float4(0.0f); }
    float4 sample(sampler s, float2 uv, level l = level(0.0f)) const { (void)s; (void)uv; (void)l; return float4(0.0f); }
};

inline void discard_fragment() {}
template<typename Dst, typename Src> inline Dst as_type(Src v) { Dst d; std::memcpy(&d, &v, sizeof(Dst)); return d; }

inline float abs(float x) { return std::fabs(x); }
inline float2 abs(float2 v) { return {std::fabs(v.x), std::fabs(v.y)}; }
inline float floor(float x) { return std::floor(x); }
inline float2 floor(float2 v) { return {std::floor(v.x), std::floor(v.y)}; }
inline float ceil(float x) { return std::ceil(x); }
inline float2 ceil(float2 v) { return {std::ceil(v.x), std::ceil(v.y)}; }
inline float rint(float x) { return std::rint(x); }
inline float sqrt(float x) { return std::sqrt(x); }
inline float sin(float x) { return std::sin(x); }
inline float cos(float x) { return std::cos(x); }
inline float atan2(float y, float x) { return std::atan2(y, x); }
inline float exp(float x) { return std::exp(x); }
inline float pow(float a, float b) { return std::pow(a, b); }
inline float3 pow(float3 a, float3 b) { return {std::pow(a.x, b.x), std::pow(a.y, b.y), std::pow(a.z, b.z)}; }
inline float sign(float x) { return x > 0.0f ? 1.0f : (x < 0.0f ? -1.0f : 0.0f); }
inline float min(float a, float b) { return a < b ? a : b; }
inline uint min(uint a, uint b) { return a < b ? a : b; }
inline int max(int a, int b) { return a > b ? a : b; }
inline float max(float a, float b) { return a > b ? a : b; }
inline uint max(uint a, uint b) { return a > b ? a : b; }
inline float2 min(float2 a, float2 b) { return {min(a.x, b.x), min(a.y, b.y)}; }
inline float2 max(float2 a, float2 b) { return {max(a.x, b.x), max(a.y, b.y)}; }
inline float3 max(float3 a, float3 b) { return {max(a.x, b.x), max(a.y, b.y), max(a.z, b.z)}; }
inline float4 max(float4 a, float4 b) { return {max(a.x, b.x), max(a.y, b.y), max(a.z, b.z), max(a.w, b.w)}; }
inline int clamp(int x, int lo, int hi) { return x < lo ? lo : (x > hi ? hi : x); }
inline float clamp(float x, float lo, float hi) { return x < lo ? lo : (x > hi ? hi : x); }
inline float2 clamp(float2 x, float2 lo, float2 hi) { return {clamp(x.x, lo.x, hi.x), clamp(x.y, lo.y, hi.y)}; }
inline float3 clamp(float3 x, float3 lo, float3 hi) { return {clamp(x.x, lo.x, hi.x), clamp(x.y, lo.y, hi.y), clamp(x.z, lo.z, hi.z)}; }
inline float dot(float2 a, float2 b) { return a.x * b.x + a.y * b.y; }
inline float dot(float4 a, float4 b) { return a.x * b.x + a.y * b.y + a.z * b.z + a.w * b.w; }
inline float length(float2 v) { return std::sqrt(dot(v, v)); }
inline float2 normalize(float2 v) { return v / length(v); }
inline float mix(float a, float b, float t) { return a + (b - a) * t; }
inline float2 mix(float2 a, float2 b, float2 t) { return {mix(a.x, b.x, t.x), mix(a.y, b.y, t.y)}; }
inline float2 mix(float2 a, float2 b, float t) { return {mix(a.x, b.x, t), mix(a.y, b.y, t)}; }
inline float3 mix(float3 a, float3 b, float3 t) { return {mix(a.x, b.x, t.x), mix(a.y, b.y, t.y), mix(a.z, b.z, t.z)}; }
inline float4 mix(float4 a, float4 b, float t) { return {mix(a.x, b.x, t), mix(a.y, b.y, t), mix(a.z, b.z, t), mix(a.w, b.w, t)}; }
inline float2 step(float2 edge, float2 x) { return {x.x < edge.x ? 0.0f : 1.0f, x.y < edge.y ? 0.0f : 1.0f}; }
inline float3 step(float3 edge, float3 x) { return {x.x < edge.x ? 0.0f : 1.0f, x.y < edge.y ? 0.0f : 1.0f, x.z < edge.z ? 0.0f : 1.0f}; }
inline float3 select(float3 a, float3 b, bool3 c) { return {c.x ? b.x : a.x, c.y ? b.y : a.y, c.z ? b.z : a.z}; }
} // namespace metal
"#;

/// Strips Metal `[[...]]` attributes (replacing `[[function_constant(N)]]` with concrete `= true/false`
/// values for each specialization permutation) and validates full syntax & types with `clang++`.
fn check_msl_permutation(dir: &std::path::Path, name: &str, src: &str, consts: &[(&str, bool)]) {
    let mut patched = src.to_string();
    for &(cname, val) in consts {
        let needle_prefix = format!("constant bool {cname} [[function_constant(");
        let start = patched
            .find(&needle_prefix)
            .unwrap_or_else(|| panic!("{name} missing `{needle_prefix}`"));
        let end = patched[start..]
            .find(';')
            .expect("function_constant declaration ends with ';'")
            + start;
        let replacement = format!(
            "constant bool {cname} = {}",
            if val { "true" } else { "false" }
        );
        patched.replace_range(start..end, &replacement);
    }
    // Strip remaining Metal [[...]] attributes so standard clang++ C++14 parses every declaration strictly.
    let mut cleaned = String::with_capacity(patched.len());
    let bytes = patched.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'[' && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            while j + 1 < bytes.len() && !(bytes[j] == b']' && bytes[j + 1] == b']') {
                j += 1;
            }
            i = (j + 2).min(bytes.len());
        } else {
            cleaned.push(bytes[i] as char);
            i += 1;
        }
    }
    let tag: String = consts
        .iter()
        .map(|&(k, v)| format!("_{k}{}", u8::from(v)))
        .collect();
    let cpp = dir.join(format!("{name}{tag}.cpp"));
    std::fs::write(&cpp, cleaned).expect("write msl cpp");
    let out = Command::new("clang++")
        .args([
            "-std=c++14",
            "-fsyntax-only",
            "-Wall",
            "-Wextra",
            "-Wno-unused-parameter",
            "-I",
        ])
        .arg(dir)
        .arg(&cpp)
        .output()
        .expect("spawn clang++");
    assert!(
        out.status.success(),
        "clang++ failed on {name}{tag}:\n{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn strict_clang_msl_validates_all_shaders_and_specialization_permutations() {
    let dir = std::env::temp_dir().join(format!("morf_metal_msl_check_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("tmp dir");
    std::fs::write(dir.join("metal_stdlib"), STRICT_METAL_STDLIB_HEADER)
        .expect("write metal_stdlib");

    // Verify exact function_constant indices and glyph_atlas binding slot.
    assert!(QUAD_MSL_SRC.contains("constant bool LDR [[function_constant(0)]];"));
    assert!(QUAD_MSL_SRC.contains("constant bool HAS_CLIP [[function_constant(1)]];"));
    assert!(QUAD_MSL_SRC.contains("texture2d<float> glyph_atlas [[texture(5)]]"));
    assert!(STROKE_MSL_SRC.contains("constant bool LDR [[function_constant(0)]];"));
    assert!(STROKE_MSL_SRC.contains("constant bool HAS_CLIP [[function_constant(1)]];"));
    assert!(STROKE_MSL_SRC.contains("constant bool STROKE_GRAD [[function_constant(2)]];"));

    // MSL strictly forbids declaring `constant` address-space variables at function scope (brace depth > 0);
    // verify before running the C++14 `#define constant const` check so Linux catches it immediately.
    for (name, src) in [
        ("quad.metal", QUAD_MSL_SRC),
        ("post.metal", POST_MSL_SRC),
        ("stroke.metal", STROKE_MSL_SRC),
    ] {
        let mut depth = 0usize;
        for (line_idx, raw_line) in src.lines().enumerate() {
            let line = raw_line.split("//").next().unwrap_or("");
            if depth > 0 {
                let has_constant_kw = line
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|tok| tok == "constant");
                assert!(
                    !has_constant_kw,
                    "{name}:{} uses forbidden function-scope `constant` address space (move to program scope): {}",
                    line_idx + 1,
                    raw_line.trim()
                );
            }
            for ch in line.chars() {
                match ch {
                    '{' => depth += 1,
                    '}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
        }
    }

    for ldr in [false, true] {
        for has_clip in [false, true] {
            check_msl_permutation(
                &dir,
                "quad",
                QUAD_MSL_SRC,
                &[("LDR", ldr), ("HAS_CLIP", has_clip)],
            );
            for stroke_grad in [false, true] {
                check_msl_permutation(
                    &dir,
                    "stroke",
                    STROKE_MSL_SRC,
                    &[
                        ("LDR", ldr),
                        ("HAS_CLIP", has_clip),
                        ("STROKE_GRAD", stroke_grad),
                    ],
                );
            }
        }
    }
    check_msl_permutation(&dir, "post", POST_MSL_SRC, &[]);

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn darwin_64bit_metal_struct_abi_layouts_are_exact() {
    // Verified against Apple SDK 64-bit LP64 headers (aarch64-apple-darwin & x86_64-apple-darwin).
    assert_eq!(
        (size_of::<MTLScissorRect>(), align_of::<MTLScissorRect>()),
        (32, 8)
    );
    assert_eq!(
        (
            offset_of!(MTLScissorRect, x),
            offset_of!(MTLScissorRect, y),
            offset_of!(MTLScissorRect, width),
            offset_of!(MTLScissorRect, height)
        ),
        (0, 8, 16, 24)
    );
    assert_eq!((size_of::<MTLOrigin>(), align_of::<MTLOrigin>()), (24, 8));
    assert_eq!(
        (
            offset_of!(MTLOrigin, x),
            offset_of!(MTLOrigin, y),
            offset_of!(MTLOrigin, z)
        ),
        (0, 8, 16)
    );
    assert_eq!((size_of::<MTLSize>(), align_of::<MTLSize>()), (24, 8));
    assert_eq!(
        (
            offset_of!(MTLSize, width),
            offset_of!(MTLSize, height),
            offset_of!(MTLSize, depth)
        ),
        (0, 8, 16)
    );
    assert_eq!((size_of::<MTLRegion>(), align_of::<MTLRegion>()), (48, 8));
    assert_eq!(
        (offset_of!(MTLRegion, origin), offset_of!(MTLRegion, size)),
        (0, 24)
    );
    assert_eq!(
        (size_of::<MTLViewport>(), align_of::<MTLViewport>()),
        (48, 8)
    );
    assert_eq!(
        (
            offset_of!(MTLViewport, origin_x),
            offset_of!(MTLViewport, origin_y),
            offset_of!(MTLViewport, width),
            offset_of!(MTLViewport, height),
            offset_of!(MTLViewport, znear),
            offset_of!(MTLViewport, zfar),
        ),
        (0, 8, 16, 24, 32, 40)
    );
    assert_eq!(
        (size_of::<MTLClearColor>(), align_of::<MTLClearColor>()),
        (32, 8)
    );
    assert_eq!(
        (
            offset_of!(MTLClearColor, r),
            offset_of!(MTLClearColor, g),
            offset_of!(MTLClearColor, b),
            offset_of!(MTLClearColor, a)
        ),
        (0, 8, 16, 24)
    );
    assert_eq!((size_of::<CGSize>(), align_of::<CGSize>()), (16, 8));
    assert_eq!(
        (offset_of!(CGSize, width), offset_of!(CGSize, height)),
        (0, 8)
    );
}

#[test]
fn three_slot_staging_layout_is_disjoint_and_aligned() {
    assert_eq!(FRAMES_IN_FLIGHT, 3);
    let (ring_cap, total_cap) = staging_layout(100_000).expect("valid staging layout");
    assert_eq!(ring_cap % 256, 0);
    assert!(ring_cap >= 100_000);
    assert_eq!(total_cap, ring_cap + FRAMES_IN_FLIGHT * ATLAS_STAGING_BYTES);

    let mut prev_end = ring_cap;
    for slot in 0..FRAMES_IN_FLIGHT {
        let (start, end) = atlas_staging_range(ring_cap, slot);
        assert_eq!(
            start, prev_end,
            "slot {slot} must be contiguous and non-overlapping"
        );
        assert_eq!(end - start, ATLAS_STAGING_BYTES);
        assert!(end <= total_cap);
        prev_end = end;
    }
    assert_eq!(prev_end, total_cap);
    assert_eq!(
        atlas_staging_range(ring_cap, FRAMES_IN_FLIGHT),
        atlas_staging_range(ring_cap, 0)
    );
    assert_eq!(staging_layout(usize::MAX), None);
}

#[test]
#[allow(unsafe_code)]
fn dynamic_atlas_staging_grows_for_40mib_upload_and_preserves_disjoint_slots() {
    use morf_hal_core::atlas::{
        AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect,
    };
    use morf_hal_core::atlas_uploads_bytes;

    // 40 MiB single-frame RGBA8 atlas upload (4096 x 2560 x 4 = 41,943,040 bytes).
    const WIDTH: u32 = 4096;
    const HEIGHT: u32 = 2560;
    const UPLOAD_BYTES: usize = (WIDTH as usize) * (HEIGHT as usize) * 4;
    assert_eq!(UPLOAD_BYTES, 40 << 20);
    const { assert!(UPLOAD_BYTES > ATLAS_STAGING_BYTES) };

    let atlas_desc = AtlasTextureDesc {
        id: AtlasTextureId(1),
        width: WIDTH,
        height: HEIGHT,
        format: AtlasFormat::Rgba8Unorm,
        storage: false,
    };
    let mut payload = vec![0u8; UPLOAD_BYTES];
    payload[0..8].copy_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88]);
    payload[UPLOAD_BYTES - 8..].copy_from_slice(&[0xde, 0xad, 0xbe, 0xef, 0xca, 0xfe, 0xba, 0xbe]);
    let upload = AtlasUploadDesc {
        texture: AtlasTextureId(1),
        rect: AtlasUploadRect {
            x: 0,
            y: 0,
            width: WIDTH,
            height: HEIGHT,
        },
        format: AtlasFormat::Rgba8Unorm,
        bytes: &payload,
        bytes_per_row: WIDTH * 4,
    };
    let needed_atlas = atlas_uploads_bytes(&[upload]);
    assert_eq!(needed_atlas, UPLOAD_BYTES);

    // 1) Fixed 20 MiB slot rejects the 40 MiB upload with AtlasStagingFull.
    let mut pool: MetalStagingPool<Vec<u8>> = MetalStagingPool::new();
    pool.ensure(100_000, 0, 0, 0, 0, usize::MAX, |n| Ok(vec![0u8; n]))
        .expect("initial 20 MiB staging allocation");
    assert_eq!(pool.atlas_slot_bytes(), ATLAS_STAGING_BYTES);
    let (fixed_start, fixed_end) = pool.atlas_staging_slice(1);
    assert_eq!(fixed_end - fixed_start, ATLAS_STAGING_BYTES);
    {
        // SAFETY: `pool.ptr()` maps `pool.staging_capacity() >= fixed_end` writable bytes.
        let mut state =
            unsafe { MetalPassState::new(pool.ptr(), pool.ring_capacity(), fixed_start) };
        assert_eq!(
            state.stage_atlas_upload(fixed_end, (WIDTH * 4) as usize, &upload, &atlas_desc),
            Err(FfiError::AtlasStagingFull {
                required: fixed_start + UPLOAD_BYTES,
                capacity: fixed_end,
            })
        );
    }

    // 2) Dynamic growth expands each slot to 40 MiB and stages the full 40 MiB upload cleanly.
    pool.ensure(100_000, needed_atlas, 0, 0, 0, usize::MAX, |n| {
        Ok(vec![0u8; n])
    })
    .expect("40 MiB dynamic staging growth");
    assert_eq!(pool.atlas_slot_bytes(), UPLOAD_BYTES);
    assert_eq!(
        pool.staging_capacity(),
        pool.ring_capacity() + FRAMES_IN_FLIGHT * UPLOAD_BYTES
    );

    // 3) All FRAMES_IN_FLIGHT slots remain strictly non-overlapping, contiguous, and 256-byte aligned.
    let ring_cap = pool.ring_capacity();
    let slot_bytes = pool.atlas_slot_bytes();
    let mut prev_end = ring_cap;
    for slot in 0..FRAMES_IN_FLIGHT {
        let (start, end) = pool.atlas_staging_slice(slot);
        assert_eq!(
            (start, end),
            atlas_staging_range_for(ring_cap, slot_bytes, slot)
        );
        assert_eq!(
            start % 256,
            0,
            "slot {slot} start must stay 256-byte aligned"
        );
        assert_eq!(
            start, prev_end,
            "slot {slot} must be contiguous and non-overlapping"
        );
        assert_eq!(end - start, UPLOAD_BYTES);
        assert!(end <= pool.staging_capacity());
        prev_end = end;
    }
    assert_eq!(prev_end, pool.staging_capacity());
    assert_eq!(
        pool.atlas_staging_slice(FRAMES_IN_FLIGHT),
        pool.atlas_staging_slice(0)
    );

    let (grown_start, grown_end) = pool.atlas_staging_slice(1);
    {
        // SAFETY: `pool.ptr()` maps `pool.staging_capacity() >= grown_end` writable bytes.
        let mut state =
            unsafe { MetalPassState::new(pool.ptr(), pool.ring_capacity(), grown_start) };
        let (offset, staged) = state
            .stage_atlas_upload(grown_end, (WIDTH * 4) as usize, &upload, &atlas_desc)
            .expect("40 MiB upload must succeed after dynamic growth");
        assert_eq!(offset, grown_start);
        assert_eq!(staged, UPLOAD_BYTES);
    }
    let backing = pool.buffer().expect("backing buffer");
    assert_eq!(&backing[grown_start..grown_start + 8], &payload[0..8]);
    assert_eq!(
        &backing[grown_start + UPLOAD_BYTES - 8..grown_start + UPLOAD_BYTES],
        &payload[UPLOAD_BYTES - 8..]
    );

    // 4) Non-aligned requests above 20 MiB round up cleanly in 4 MiB steps and reject overflow.
    assert_eq!(
        resolve_atlas_slot_bytes(ATLAS_STAGING_BYTES, UPLOAD_BYTES + 1),
        Some(UPLOAD_BYTES + ATLAS_STAGING_GROW_STEP)
    );
    assert_eq!(resolve_atlas_slot_bytes(0, 1), Some(ATLAS_STAGING_BYTES));
    assert_eq!(
        resolve_atlas_slot_bytes(ATLAS_STAGING_BYTES, usize::MAX),
        None
    );
    assert_eq!(
        staging_layout_with_atlas(1024, ATLAS_STAGING_BYTES, usize::MAX / 2),
        None
    );
}

#[test]
#[allow(unsafe_code)]
fn dynamic_atlas_staging_preserves_ring_bytes_retires_old_buffer_and_never_shrinks() {
    let mut pool: MetalStagingPool<Vec<u8>> = MetalStagingPool::new();
    let mut alloc_count = 0usize;
    pool.ensure(8192, 0, 0, 0, 0, usize::MAX, |n| {
        alloc_count += 1;
        Ok(vec![0u8; n])
    })
    .expect("initial staging");
    assert_eq!(alloc_count, 1);
    assert_eq!(pool.atlas_slot_bytes(), ATLAS_STAGING_BYTES);

    // Write a deterministic SSBO/record payload into the active ring region before dynamic growth.
    let ring_used = 4096usize;
    let pattern: Vec<u8> = (0..ring_used)
        .map(|i| ((i.wrapping_mul(131).wrapping_add(17)) & 0xff) as u8)
        .collect();
    // SAFETY: `pool.ptr()` maps `pool.ring_capacity() >= ring_used` writable bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(pattern.as_ptr(), pool.ptr(), ring_used);
    }

    // Grow to 40 MiB while frame 2 is still in flight (`done_frame = 1`), preserving written ring bytes.
    let want_40mib = 40 << 20;
    pool.ensure(ring_used, want_40mib, ring_used, 2, 1, usize::MAX, |n| {
        alloc_count += 1;
        Ok(vec![0u8; n])
    })
    .expect("growth with ring preservation");
    assert_eq!(alloc_count, 2);
    assert_eq!(pool.atlas_slot_bytes(), want_40mib);
    assert_eq!(
        pool.retired_count(),
        1,
        "old staging buffer must stay alive in retirement while frame 2 is in flight"
    );

    // Every previously written ring byte must survive growth exact byte-for-byte.
    // SAFETY: `pool.ptr()` maps `pool.ring_capacity() >= ring_used` readable bytes.
    let preserved = unsafe { core::slice::from_raw_parts(pool.ptr(), ring_used) };
    assert_eq!(preserved, pattern.as_slice());

    // Retirement drains only once frame 2 completes (`done_frame >= 2`).
    pool.drain_retired(1);
    assert_eq!(pool.retired_count(), 1);
    pool.drain_retired(2);
    assert_eq!(pool.retired_count(), 0);

    // Subsequent smaller atlas requests never shrink below the 20 MiB floor or high-water mark,
    // and never trigger redundant reallocations.
    for small in [0usize, 4096, 1 << 20, ATLAS_STAGING_BYTES, want_40mib] {
        pool.ensure(ring_used, small, 0, 2, 2, usize::MAX, |_| {
            alloc_count += 1;
            unreachable!("smaller atlas request must not reallocate or shrink");
        })
        .expect("reuse grown staging");
        assert_eq!(pool.atlas_slot_bytes(), want_40mib);
    }
    assert_eq!(alloc_count, 2);

    // Requests exceeding `max_buffer_len` fail cleanly with AtlasStagingFull without mutating state.
    let err = pool.ensure(ring_used, 64 << 20, ring_used, 3, 2, 160 << 20, |_| {
        alloc_count += 1;
        unreachable!("ceiling failure must happen before allocator invocation");
    });
    assert_eq!(
        err,
        Err(FfiError::AtlasStagingFull {
            required: 64 << 20,
            capacity: want_40mib,
        })
    );
    assert_eq!(pool.atlas_slot_bytes(), want_40mib);
    assert_eq!(alloc_count, 2);
    // SAFETY: existing ring bytes remain intact after failed growth attempt.
    assert_eq!(
        unsafe { core::slice::from_raw_parts(pool.ptr(), ring_used) },
        pattern.as_slice()
    );

    // Undersized allocator responses fail cleanly before copying or mutating pool state.
    let short_err = pool.ensure(ring_used, 64 << 20, ring_used, 3, 2, usize::MAX, |_| {
        Ok(vec![0u8; 16])
    });
    assert_eq!(
        short_err,
        Err(FfiError::Backend(
            "Metal staging buffer shorter than requested capacity"
        ))
    );
    assert_eq!(pool.atlas_slot_bytes(), want_40mib);
    // SAFETY: existing ring bytes remain intact after undersized allocation failure.
    assert_eq!(
        unsafe { core::slice::from_raw_parts(pool.ptr(), ring_used) },
        pattern.as_slice()
    );
}

#[test]
fn l_shape_damage_clamping_and_present_uv_scale() {
    // L-shaped resize damage (right strip + bottom strip) on 1200x800 viewport.
    let tiles = [
        [1000, 0, 250, 800], // clamped to [1000, 0, 200, 800]
        [0, 650, 1000, 200], // clamped to [0, 650, 1000, 150]
        [1200, 0, 50, 50],   // wholly outside -> dropped
        [10, 10, 0, 40],     // zero width -> dropped
    ];
    let mut out = [[0u32; 4]; 16];
    let n = clamp_damage_tiles(&tiles, [1200, 800], &mut out);
    assert_eq!(n, 2);
    assert_eq!(out[0], [1000, 0, 200, 800]);
    assert_eq!(out[1], [0, 650, 1000, 150]);
    let strip_px: u64 = out[..n]
        .iter()
        .map(|r| u64::from(r[2]) * u64::from(r[3]))
        .sum();
    let merged_bbox_px: u64 = 1200 * 800;
    assert!(
        strip_px < merged_bbox_px / 2,
        "L-shape strips ({strip_px}) must be far smaller than merged bbox ({merged_bbox_px})"
    );

    // Regression test: non-256-aligned viewport 300x200 on 512x256 pooled target must map output [0..300, 0..200]
    // onto [0..300/512, 0..200/256] of the target texture, never [0..1, 0..1].
    let uv = present_uv_scale([300, 200], [512, 256], [300, 200]);
    assert!((uv[0] * 300.0 - 300.0 / 512.0).abs() < 1e-6);
    assert!((uv[1] * 200.0 - 200.0 / 256.0).abs() < 1e-6);
}

#[test]
fn drawable_tracker_assigns_stable_indices_across_rotating_drawables() {
    let mut tr = DrawableTracker::default();
    assert_eq!(tr.slot_for(0x1000), (0, false));
    assert_eq!(tr.slot_for(0x2000), (1, false));
    assert_eq!(tr.slot_for(0x3000), (2, false));
    // Re-acquiring existing drawables in any order keeps exact indices without eviction.
    assert_eq!(tr.slot_for(0x1000), (0, false));
    assert_eq!(tr.slot_for(0x3000), (2, false));
    assert_eq!(tr.slot_for(0x2000), (1, false));
    // 4th drawable gets slot 3; 5th forces FIFO eviction at slot 0.
    assert_eq!(tr.slot_for(0x4000), (3, false));
    assert_eq!(tr.slot_for(0x5000), (0, true));
    tr.reset();
    assert_eq!(tr.slot_for(0x9000), (0, false));
}

#[test]
fn pipeline_cache_path_and_specialization_flags() {
    let fp = builtin_shader_fingerprint();
    assert_ne!(fp, 0);
    let custom = PathBuf::from("/tmp/morf-metal-cache-unit-test");
    set_pipeline_cache_dir(Some(Some(custom.clone())));
    let p = pipeline_cache_path(0x1234_5678_9abc_def0, fp).expect("override path");
    assert_eq!(p.parent(), Some(custom.as_path()));
    let fname = p.file_name().expect("filename").to_string_lossy();
    assert!(fname.contains("123456789abcdef0") && fname.ends_with(".mtlarc"));

    set_pipeline_cache_dir(Some(None));
    assert_eq!(pipeline_cache_path(0x1, fp), None);
    set_pipeline_cache_dir(None);

    assert_eq!(quad_spec_flags(false, false), 0);
    assert_eq!(quad_spec_flags(true, false), 1);
    assert_eq!(quad_spec_flags(false, true), 2);
    assert_eq!(quad_spec_flags(true, true), 3);
    assert_eq!(stroke_spec_flags(true, true, true), 7);
    assert_eq!(stroke_spec_flags(false, false, true), 4);
}

#[test]
#[allow(unsafe_code)]
fn executor_validates_pass_and_scissor_bounds() {
    let mut staging = [0u8; 64];
    // SAFETY: `staging` is live and writable for the duration of the test.
    let mut state = unsafe { MetalPassState::new(staging.as_mut_ptr(), staging.len(), 0) };
    assert_eq!(
        state.begin_pass(RenderPassDesc {
            width: 0,
            height: 10,
            clear_color: None
        }),
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 10
        })
    );
    state
        .begin_pass(RenderPassDesc {
            width: 100,
            height: 80,
            clear_color: None,
        })
        .expect("begin");
    assert_eq!(
        state.begin_pass(RenderPassDesc {
            width: 100,
            height: 80,
            clear_color: None
        }),
        Err(FfiError::NestedRenderPass)
    );
    assert!(matches!(
        state.set_scissor(ScissorRect {
            x: 90,
            y: 0,
            width: 20,
            height: 10
        }),
        Err(FfiError::ScissorOutOfBounds { .. })
    ));
    assert!(matches!(
        state.set_scissor(ScissorRect {
            x: 0,
            y: 0,
            width: 0,
            height: 10
        }),
        Err(FfiError::ScissorOutOfBounds { .. })
    ));
    assert_eq!(state.finish(), Err(FfiError::UnclosedRenderPass));
}

#[test]
fn frame_spec_defaults_conservatively_and_consumes_override_once() {
    assert_eq!(DEFAULT_FRAME_SPEC, 6);
    assert_eq!(DEFAULT_FRAME_SPEC, stroke_spec_flags(false, true, true));

    // Unspecialized caller (`None`) must conservatively enable HAS_CLIP (bit 1) and STROKE_GRAD (bit 2).
    let mut slot: Option<u32> = None;
    let default_bits = consume_frame_spec(&mut slot);
    assert_eq!(default_bits, 6);
    assert_ne!(
        default_bits & 2,
        0,
        "default frame_spec must keep HAS_CLIP enabled"
    );
    assert_ne!(
        default_bits & 4,
        0,
        "default frame_spec must keep STROKE_GRAD enabled"
    );
    assert_eq!(slot, None);

    // Explicit per-frame override is consumed exactly once, then subsequent frames revert to conservative 6.
    for bits in [0u32, 2, 4, 6] {
        slot = Some(bits);
        assert_eq!(consume_frame_spec(&mut slot), bits);
        assert_eq!(slot, None);
        assert_eq!(consume_frame_spec(&mut slot), 6);
    }
}

#[test]
fn malformed_stroke_window_saturates_without_underflow() {
    assert_eq!(stroke_window_extent([100, 50, 20, 10]), [0, 0]);
    assert_eq!(stroke_window_extent([100, 10, 20, 50]), [0, 40]);
    assert_eq!(stroke_window_extent([10, 100, 50, 20]), [40, 0]);
    assert_eq!(stroke_window_extent([u32::MAX, u32::MAX, 0, 0]), [0, 0]);
    assert_eq!(stroke_window_extent([10, 20, 10, 20]), [0, 0]);
    assert_eq!(stroke_window_extent([10, 20, 110, 80]), [100, 60]);
}

#[test]
fn darwin_hardening_invariants_rtld_present_mode_tmp_paths_and_shared_registry() {
    use morf_hal_metal::{
        DARWIN_DLOPEN_FLAGS, DARWIN_RTLD_LOCAL, DARWIN_RTLD_NOW, MetalPresentMode,
        SharedDeviceRegistry, resolve_present_mode, unique_cache_tmp_path,
    };

    assert_eq!(DARWIN_DLOPEN_FLAGS, DARWIN_RTLD_NOW | DARWIN_RTLD_LOCAL);
    assert_eq!(DARWIN_DLOPEN_FLAGS, 0x2 | 0x4);
    assert_eq!(resolve_present_mode(false, false), MetalPresentMode::Async);
    assert_eq!(
        resolve_present_mode(true, false),
        MetalPresentMode::Transaction
    );
    assert_eq!(
        resolve_present_mode(false, true),
        MetalPresentMode::Transaction
    );

    let p = PathBuf::from("/tmp/morf-metal-parity/cache.mtlarc");
    let t1 = unique_cache_tmp_path(&p);
    let t2 = unique_cache_tmp_path(&p);
    assert_ne!(t1, t2);
    assert_eq!(t1.parent(), p.parent());

    let reg: SharedDeviceRegistry<u64> = SharedDeviceRegistry::new();
    let d1 = reg.acquire::<()>(|| Ok(42)).expect("d1");
    let d2 = reg.acquire::<()>(|| Ok(99)).expect("d2");
    assert_eq!(*d1, 42);
    assert_eq!(*d2, 42);
    assert_eq!(reg.live_count(), 2);
    drop(d1);
    drop(d2);
    assert_eq!(reg.live_count(), 0);
}

#[test]
fn encoder_cache_suppresses_redundant_state_and_tracks_push_lengths() {
    let mut cache = MetalEncoderCache::new();
    assert!(cache.needs_pipe(0x100));
    assert!(!cache.needs_pipe(0x100));
    assert!(cache.needs_pipe(0x200));

    assert!(cache.needs_scissor([0, 0, 100, 80]));
    assert!(!cache.needs_scissor([0, 0, 100, 80]));
    assert!(cache.needs_scissor([10, 10, 20, 20]));

    assert!(cache.needs_vbuf(0, 0xA000, 0));
    assert!(!cache.needs_vbuf(0, 0xA000, 0));
    assert!(cache.needs_vbuf(0, 0xA000, 256));
    assert!(cache.needs_fbuf(1, 0xA000, 512));
    assert!(!cache.needs_fbuf(1, 0xA000, 512));

    // Switching from 4-word quad push constants to 8-word stroke push constants must invalidate.
    assert!(cache.needs_vbytes(&[1, 2, 3, 4]));
    assert!(!cache.needs_vbytes(&[1, 2, 3, 4]));
    assert!(cache.needs_vbytes(&[1, 2, 3, 4, 0, 0, 0, 0]));
    assert!(!cache.needs_vbytes(&[1, 2, 3, 4, 0, 0, 0, 0]));
    assert!(cache.needs_fbytes(&[1, 2, 3, 4]));
    assert!(!cache.needs_fbytes(&[1, 2, 3, 4]));

    assert!(cache.needs_ftex(2, 0xB000));
    assert!(!cache.needs_ftex(2, 0xB000));
    assert!(cache.needs_fsamp(0xC000));
    assert!(!cache.needs_fsamp(0xC000));

    cache.reset();
    assert!(cache.needs_pipe(0x200));
    assert!(cache.needs_scissor([10, 10, 20, 20]));
    assert!(cache.needs_vbuf(0, 0xA000, 256));
    assert!(cache.needs_fbuf(1, 0xA000, 512));
    assert!(cache.needs_vbytes(&[1, 2, 3, 4, 0, 0, 0, 0]));
    assert!(cache.needs_fbytes(&[1, 2, 3, 4]));
    assert!(cache.needs_ftex(2, 0xB000));
    assert!(cache.needs_fsamp(0xC000));
}

#[test]
fn stroke_window_validator_rejects_inverted_root_oob_and_scratch_overflow() {
    use morf_hal_core::ffi::{
        LayerOrigin, PassPx, RootPx, ValidatedStrokeWindow, validate_stroke_window,
    };

    assert_eq!(
        validate_stroke_window([10, 20, 15, 27], [80, 64], [5, 7]),
        Ok(ValidatedStrokeWindow {
            origin: RootPx { x: 10, y: 20 },
            width: 5,
            height: 7,
        })
    );
    assert_eq!(
        validate_stroke_window([15, 20, 10, 27], [80, 64], [64, 64]),
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 7
        })
    );
    assert_eq!(
        validate_stroke_window([10, 20, 81, 27], [80, 64], [128, 64]),
        Err(FfiError::InvalidDimensions {
            width: 71,
            height: 7
        })
    );
    assert_eq!(
        validate_stroke_window([10, 20, 16, 27], [80, 64], [5, 7]),
        Err(FfiError::InvalidDimensions {
            width: 6,
            height: 7
        })
    );
    assert_eq!(
        LayerOrigin::new(12, 8).to_root(PassPx { x: 3, y: 4 }),
        RootPx { x: 15, y: 12 }
    );
}

#[test]
#[allow(unsafe_code)]
fn consolidated_metal_executor_validates_uploads_draws_and_shader_bindings() {
    use morf_hal_core::BlendMode;
    use morf_hal_core::atlas::{
        AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect,
    };
    use morf_hal_metal::metal_device_id;

    let mut staging = [0u8; 64];
    let atlas_desc = AtlasTextureDesc {
        id: AtlasTextureId(1),
        width: 4,
        height: 4,
        format: AtlasFormat::Rgba8Unorm,
        storage: false,
    };
    let atlases = [((), atlas_desc)];
    // SAFETY: `staging` is live and writable for the duration of the test.
    let mut state = unsafe { MetalPassState::new(staging.as_mut_ptr(), staging.len(), 0) };
    // Upload slice copies bytes into staging and rejects out-of-bounds.
    assert_eq!(state.upload_slice(8, &[1, 2, 3, 4], false), Ok(4));
    assert_eq!(&staging[8..12], &[1, 2, 3, 4]);
    assert!(matches!(
        state.upload_slice(60, &[0u8; 8], false),
        Err(FfiError::UploadOutOfBounds { .. })
    ));

    // Commands outside a render pass fail with exact FfiError variants.
    assert_eq!(
        state.require_in_pass("DrawInstanced"),
        Err(FfiError::CommandOutsideRenderPass("DrawInstanced"))
    );
    assert_eq!(
        state.require_in_pass("BindShader"),
        Err(FfiError::CommandOutsideRenderPass("BindShader"))
    );
    assert_eq!(state.exit_pass(), Err(FfiError::NoActiveRenderPass));

    // Inside a pass, atlas upload rejects; unknown shaders/blends reject via shared resolver.
    state
        .begin_pass(RenderPassDesc {
            width: 64,
            height: 64,
            clear_color: None,
        })
        .expect("begin pass");
    assert_eq!(
        state
            .prepare_atlas_upload(
                &atlases,
                &AtlasUploadDesc {
                    texture: AtlasTextureId(1),
                    rect: AtlasUploadRect {
                        x: 0,
                        y: 0,
                        width: 1,
                        height: 1
                    },
                    format: AtlasFormat::Rgba8Unorm,
                    bytes: &[0u8; 4],
                    bytes_per_row: 4,
                },
            )
            .map(|_| ()),
        Err(FfiError::UploadInsideRenderPass)
    );
    assert_eq!(
        state.require_bound_in_pass("DrawStroke"),
        Err(FfiError::NoPipelineBound)
    );
    let pipelines: &[u32] = &[];
    let blend_pipes: &[(Option<u32>, BlendMode, u32, Option<u32>)] = &[];
    assert_eq!(
        resolve_shader_binding(
            pipelines,
            blend_pipes,
            Some(9),
            BlendMode::SrcOver,
            |&(s, b, p1, p2)| { (s == Some(9) && b == BlendMode::SrcOver).then_some((p1, p2)) }
        ),
        Err(FfiError::Backend("shader slot outside the frame's shaders"))
    );
    assert_eq!(
        resolve_shader_binding(
            pipelines,
            blend_pipes,
            None,
            BlendMode::Multiply,
            |&(s, b, p1, p2)| { (s.is_none() && b == BlendMode::Multiply).then_some((p1, p2)) }
        ),
        Err(FfiError::Backend("shader/blend pipeline missing"))
    );
    assert_eq!(state.exit_pass(), Ok(()));
    assert_eq!(state.finish(), Ok(()));

    // Metal 64-bit registryID -> non-zero 32-bit device_id mapping.
    assert_eq!(metal_device_id(0x0000_0001_0000_042a), 0x0000_042a);
    assert_eq!(metal_device_id(0x0000_0002_0000_0000), 0x0000_0002);
    assert_eq!(metal_device_id(0), 0);
}
