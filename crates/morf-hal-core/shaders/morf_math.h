// Shared pure math helpers across MORF built-in shaders (Vulkan GLSL, Metal MSL, D3D11 HLSL).
// Strictly pure: zero texture, buffer, push-constant, or global state access.
//
// Each backend defines MORF_SHADER_GLSL, MORF_SHADER_HLSL, or MORF_SHADER_MSL before including
// or prepending this file.
#ifndef MORF_MATH_H
#define MORF_MATH_H

#if defined(MORF_SHADER_GLSL)
#define MORF_FN
#define MORF_CONST const
#define MORF_F2 vec2
#define MORF_F3 vec3
#define MORF_F4 vec4
#define MORF_B3 bvec3
#define MORF_F2_SPLAT(x) vec2(x)
#define MORF_F3_SPLAT(x) vec3(x)
#define MORF_OUT(T) out T
#define MORF_SAT(x) clamp((x), 0.0f, 1.0f)
#define MORF_SAT3(x) clamp((x), vec3(0.0f), vec3(1.0f))
#define MORF_MIX(a, b, t) mix((a), (b), (t))
#define MORF_SIGN(x) sign(x)
#define MORF_FRACT(x) fract(x)
#define MORF_MOD(a, b) mod((a), (b))
#define MORF_STEP2(s, v) step((s), (v))
#define MORF_LE3(a, b) lessThanEqual((a), (b))
#define MORF_SEL3(c, t, f) mix((f), (t), (c))
#define MORF_UNROLL
#define MORF_ARRAY4(T, a, b, c, d) T[4](a, b, c, d)
#elif defined(MORF_SHADER_HLSL)
#define MORF_FN
#define MORF_CONST static const
#define MORF_F2 float2
#define MORF_F3 float3
#define MORF_F4 float4
#define MORF_B3 bool3
#define MORF_F2_SPLAT(x) float2((x), (x))
#define MORF_F3_SPLAT(x) float3((x), (x), (x))
#define MORF_OUT(T) out T
#define MORF_SAT(x) saturate(x)
#define MORF_SAT3(x) saturate(x)
#define MORF_MIX(a, b, t) lerp((a), (b), (t))
#define MORF_SIGN(x) ((float)sign(x))
#define MORF_FRACT(x) frac(x)
#define MORF_MOD(a, b) gl_mod((a), (b))
#define MORF_STEP2(s, v) step(float2((s), (s)), (v))
#define MORF_LE3(a, b) ((a) <= (b))
#define MORF_SEL3(c, t, f) sel3((c), (t), (f))
#define MORF_UNROLL [unroll]
#define MORF_ARRAY4(T, a, b, c, d) { a, b, c, d }
#elif defined(MORF_SHADER_MSL)
#define MORF_FN inline
#define MORF_CONST constant
#define MORF_F2 float2
#define MORF_F3 float3
#define MORF_F4 float4
#define MORF_B3 bool3
#define MORF_F2_SPLAT(x) float2(x)
#define MORF_F3_SPLAT(x) float3(x)
#define MORF_OUT(T) thread T&
#define MORF_SAT(x) clamp((x), 0.0f, 1.0f)
#define MORF_SAT3(x) clamp((x), float3(0.0f), float3(1.0f))
#define MORF_MIX(a, b, t) mix((a), (b), (t))
#define MORF_SIGN(x) sign(x)
#define MORF_FRACT(x) ((x) - floor(x))
#define MORF_MOD(a, b) gl_mod((a), (b))
#define MORF_STEP2(s, v) step(float2(s), (v))
#define MORF_LE3(a, b) ((a) <= (b))
#define MORF_SEL3(c, t, f) select((f), (t), (c))
#define MORF_UNROLL
#define MORF_ARRAY4(T, a, b, c, d) { a, b, c, d }
#else
#error "Define MORF_SHADER_GLSL, MORF_SHADER_HLSL, or MORF_SHADER_MSL before including morf_math.h"
#endif

MORF_CONST float PI = 3.14159265358979f;
MORF_CONST float TAU = 6.28318530717959f;
MORF_CONST float MORF_SHADOW_NODES[4] = MORF_ARRAY4(float, -0.86113631f, -0.33998104f, 0.33998104f, 0.86113631f);
MORF_CONST float MORF_SHADOW_WEIGHTS[4] = MORF_ARRAY4(float, 0.34785485f, 0.65214515f, 0.65214515f, 0.34785485f);

#ifndef MORF_SHADER_GLSL
MORF_FN float gl_mod(float a_v, float b_v) { return a_v - b_v * floor(a_v / b_v); }
MORF_FN MORF_F2 gl_mod2(MORF_F2 a_v, MORF_F2 b_v) { return a_v - b_v * floor(a_v / b_v); }
#endif

#ifdef MORF_SHADER_HLSL
float3 sel3(bool3 c, float3 t, float3 f) { return float3(c.x ? t.x : f.x, c.y ? t.y : f.y, c.z ? t.z : f.z); }
#endif

MORF_FN MORF_F4 premul(MORF_F4 c) {
    float a = MORF_SAT(c.a);
    return MORF_F4(c.rgb * a, a);
}

// t * t * (3 - 2 t), t = clamp(0.5 - x, 0, 1): the CPU `aa_coverage` ramp.
MORF_FN float aa(float x) {
    float t = MORF_SAT(0.5f - x);
    return t * t * (3.0f - 2.0f * t);
}

MORF_FN float sd_box(MORF_F2 p, MORF_F2 hs, float r) {
    MORF_F2 q = abs(p) - (hs - MORF_F2_SPLAT(r));
    return length(max(q, MORF_F2_SPLAT(0.0f))) + min(max(q.x, q.y), 0.0f) - r;
}

// Analytic SDF of a rounded box with per-corner radii [tl, tr, br, bl].
MORF_FN float sd_box_r4(MORF_F2 p, MORF_F2 h, MORF_F4 radii) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    return sd_box(p, h, r);
}

// Analytic SDF of a rounded/squircle box: radii = [tl, tr, br, bl], corner exponent n (2 = circular).
MORF_FN float sd_box_ex(MORF_F2 p, MORF_F2 h, MORF_F4 radii, float n) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    MORF_F2 q = abs(p) - (h - MORF_F2_SPLAT(r)), o = max(q, MORF_F2_SPLAT(0.0f));
    float inner = min(max(q.x, q.y), 0.0f);
    if (abs(n - 2.0f) <= 1e-4f) return length(o) + inner - r;
    float lp = pow(pow(o.x, n) + pow(o.y, n), 1.0f / n);
    if (lp <= 1e-6f) return inner - r;
    return (lp - r) / max(length(MORF_F2(pow(o.x / lp, n - 1.0f), pow(o.y / lp, n - 1.0f))), 1e-4f);
}

// Analytic SDF of a circular arc (IQ sdArc with exact flat-cap fallback).
MORF_FN float sd_arc(MORF_F2 p, float start, float sweep, float ra, float rb, bool caps) {
    float mid = start + sweep * 0.5f, c = cos(mid), s = sin(mid);
    MORF_F2 pr = MORF_F2(p.x * s - p.y * c, p.x * c + p.y * s);
    float ap = clamp(abs(sweep) * 0.5f, 1e-4f, PI);
    MORF_F2 sc = MORF_F2(sin(ap), cos(ap));
    MORF_F2 q = MORF_F2(abs(pr.x), pr.y);
    if (sc.y * q.x > sc.x * q.y) {
        if (caps) return length(q - sc * ra) - rb;
        MORF_F2 d = q - sc * ra;
        return length(MORF_F2(max(abs(dot(d, sc)) - rb, 0.0f), max(dot(d, MORF_F2(sc.y, -sc.x)), 0.0f)));
    }
    return abs(length(q) - ra) - rb;
}

// Analytic SDF of a filled circular pie wedge (exact for all apertures 0 < |sweep| <= TAU).
MORF_FN float sd_wedge(MORF_F2 p, float start, float sweep, float r) {
    float ap = clamp(abs(sweep) * 0.5f, 1e-4f, PI);
    if (ap >= PI - 1e-4f) return length(p) - r;
    float mid = start + sweep * 0.5f, c = cos(mid), s = sin(mid);
    MORF_F2 pr = MORF_F2(p.x * s - p.y * c, p.x * c + p.y * s);
    MORF_F2 sc = MORF_F2(sin(ap), cos(ap));
    MORF_F2 q = MORF_F2(abs(pr.x), pr.y);
    float l = length(q) - r;
    float m = length(q - sc * clamp(dot(q, sc), 0.0f, r));
    return max(l, m * MORF_SIGN(sc.y * q.x - sc.x * q.y));
}

// Abramowitz & Stegun 7.1.27 erf approximation (max error ~5e-4).
MORF_FN float erf_approx(float x) {
    float a = abs(x), t = 1.0f + (0.278393f + (0.230389f + (0.000972f + 0.078108f * a) * a) * a) * a, t2 = t * t;
    float s = MORF_SIGN(x);
    return s - s / (t2 * t2);
}

// Analytical Gaussian-convolved rounded-box shadow (exact separable erf in the straight-edge
// core, 4-point Gauss-Legendre y-quadrature over the corner-arc region).
MORF_FN float shadow_erf_box(MORF_F2 p, MORF_F2 hs, MORF_F4 radii, float sigma) {
    if (hs.x <= 0.0f || hs.y <= 0.0f) return 0.0f;
    if (sigma <= 1e-4f) return aa(sd_box_r4(p, hs, radii));
    float lo = max(-hs.y, p.y - 3.0f * sigma), hi = min(hs.y, p.y + 3.0f * sigma);
    if (hi <= lo) return 0.0f;
    float inv_sigma = 1.0f / sigma, inv_s = 0.70710678f * inv_sigma;
    if (lo >= -(hs.y - max(radii.x, radii.y)) && hi <= hs.y - max(radii.w, radii.z)) {
        float ex = 0.5f * (erf_approx((p.x + hs.x) * inv_s) - erf_approx((p.x - hs.x) * inv_s));
        float ey = 0.5f * (erf_approx((p.y + hs.y) * inv_s) - erf_approx((p.y - hs.y) * inv_s));
        return MORF_SAT(ex * ey);
    }
    float mid = 0.5f * (lo + hi), span = 0.5f * (hi - lo), acc = 0.0f;
    bool sym = radii.x == radii.y && radii.w == radii.z;
    MORF_UNROLL
    for (int i = 0; i < 4; i++) {
        float y = mid + span * MORF_SHADOW_NODES[i], ay = abs(y);
        float rl = y < 0.0f ? radii.x : radii.w;
        float dyl = ay - (hs.y - rl);
        float hxl = max(hs.x - (dyl > 0.0f ? rl - sqrt(max(rl * rl - dyl * dyl, 0.0f)) : 0.0f), 0.0f);
        float hxr = hxl;
        if (!sym) {
            float rr = y < 0.0f ? radii.y : radii.z;
            float dyr = ay - (hs.y - rr);
            hxr = max(hs.x - (dyr > 0.0f ? rr - sqrt(max(rr * rr - dyr * dyr, 0.0f)) : 0.0f), 0.0f);
        }
        float ex = erf_approx((p.x + hxl) * inv_s) - erf_approx((p.x - hxr) * inv_s);
        float u = (y - p.y) * inv_sigma;
        acc += MORF_SHADOW_WEIGHTS[i] * ex * exp(-0.5f * u * u);
    }
    return MORF_SAT(acc * (0.19947114f * inv_sigma * span));
}

// Signed area contribution of one directed edge `e = (x0, y0, x1, y1)` across the unit pixel
// `[lo.x, lo.x + 1] x [lo.y, lo.y + 1]` (exact analytical integration of clamp(u, 0, 1)).
MORF_FN float edge_area(MORF_F4 e, MORF_F2 lo) {
    float y0 = clamp(e.y, lo.y, lo.y + 1.0f), y1 = clamp(e.w, lo.y, lo.y + 1.0f), dy = y1 - y0;
    if (dy == 0.0f) return 0.0f;
    float k = (e.z - e.x) / (e.w - e.y);
    float u0 = lo.x + 1.0f - (e.x + (y0 - e.y) * k), u1 = lo.x + 1.0f - (e.x + (y1 - e.y) * k);
    // Mean over the edge of clamp(u, 0, 1): the antiderivative G(u) = 0 | u^2 / 2 | u - 1/2.
    MORF_F2 u = MORF_F2(u0, u1);
    MORF_F2 g = MORF_MIX(MORF_MIX(MORF_F2_SPLAT(0.0f), 0.5f * u * u, MORF_STEP2(0.0f, u)), u - 0.5f, MORF_STEP2(1.0f, u));
    float f = abs(u1 - u0) < 1e-5f ? MORF_SAT(0.5f * (u0 + u1)) : (g.y - g.x) / (u1 - u0);
    return dy * f;
}

// Exact signed distance to an uneven capsule (a, ra) -> (b, rb) (IQ sdUnevenCapsule).
MORF_FN float sd_capsule(MORF_F2 p, MORF_F2 a, MORF_F2 b, float ra, float rb) {
    p = p - a; b = b - a;
    float h = dot(b, b), d = ra - rb;
    if (h <= d * d + 1e-9f) return min(length(p) - ra, length(p - b) - rb);
    MORF_F2 q = MORF_F2(abs(p.x * b.y - p.y * b.x), dot(p, b)) / h, c = MORF_F2(sqrt(h - d * d), d);
    float k = c.x * q.y - c.y * q.x;
    if (k < 0.0f) return sqrt(h * dot(q, q)) - ra;
    if (k > c.x) return sqrt(h * (dot(q, q) + 1.0f - 2.0f * q.y)) - rb;
    return dot(c, q) - ra;
}

// Exact signed distance to a 4-vertex polygon v01=(v0,v1), v23=(v2,v3).
MORF_FN float sd_quad(MORF_F2 p, MORF_F4 v01, MORF_F4 v23) {
    MORF_F2 v[4] = MORF_ARRAY4(MORF_F2, v01.xy, v01.zw, v23.xy, v23.zw);
    float d = 1e30f, s = 1.0f;
    MORF_UNROLL
    for (int i = 0; i < 4; i++) {
        MORF_F2 vi = v[i], vj = v[(i + 3) % 4], e = vj - vi, w = p - vi;
        MORF_F2 b = w - e * MORF_SAT(dot(w, e) / max(dot(e, e), 1e-12f));
        d = min(d, dot(b, b));
        MORF_B3 c = MORF_B3(p.y >= vi.y, p.y < vj.y, e.x * w.y > e.y * w.x);
        if (all(c) || !any(c)) s = -s;
    }
    return s * sqrt(d);
}

MORF_FN float apply_spread(float t, uint spread) {
    if (spread == 1u) return MORF_FRACT(t);
    if (spread == 2u) { float m = MORF_MOD(t, 2.0f); return m > 1.0f ? 2.0f - m : m; }
    return MORF_SAT(t);
}

// Analytical area of pixel row [py - 0.5, py + 0.5] below the linear graph segment y0..y1.
MORF_FN float trapezoid_cov(float py, float y0, float y1) {
    float top = py - 0.5f, bot = py + 0.5f, lo = min(y0, y1), hi = max(y0, y1);
    if (hi <= top) return 1.0f;
    if (lo >= bot) return 0.0f;
    float dy = hi - lo;
    if (dy < 1e-4f) return MORF_SAT(bot - 0.5f * (y0 + y1));
    float t0 = MORF_SAT((top - lo) / dy), t1 = MORF_SAT((bot - lo) / dy);
    return MORF_SAT(t0 + (t1 - t0) * MORF_SAT(bot - (lo + 0.5f * dy * (t0 + t1))));
}

// Polynomial smooth-min matching CPU `smin_poly` (IQ quadratic smin).
MORF_FN float smin_poly(float a, float b, float k) {
    if (k <= 1e-4f) return min(a, b);
    float h = max(k - abs(a - b), 0.0f) / k;
    return min(a, b) - h * h * k * 0.25f;
}

// 9-slice axis mapping: maps destination pixel coordinate `x` in [0, dst_len] to source texel coordinate.
MORF_FN float slice_axis(float x, float dst_len, float src_len, float a, float b, float da, float db) {
    if (x < da) return da > 0.0f ? x * (a / da) : 0.0f;
    float mid_end = dst_len - db;
    if (x > mid_end) return db > 0.0f ? (src_len - b) + (x - mid_end) * (b / db) : src_len;
    return a + (x - da) * ((src_len - a - b) / max(mid_end - da, 1e-6f));
}

MORF_FN int wrap_idx(int i, int n, bool mirror) {
    if (n <= 1) return 0;
    if (!mirror) return clamp(i, 0, n - 1);
    int p = 2 * n;
    int m = ((i % p) + p) % p;
    return m >= n ? (p - 1 - m) : m;
}

// Premultiplied-alpha layer blend modes (1..9: Copy, Add, Subtract, Multiply, Screen, Mask, Erase, Clip, Overlay).
MORF_FN MORF_F4 blend_premul(MORF_F4 s, MORF_F4 d, int mode) {
    if (mode == 1) return s;
    if (mode == 2) return s + d;
    if (mode == 3) return MORF_F4(d.rgb - s.rgb, d.a);
    if (mode == 4) return MORF_F4(s.rgb * d.rgb + d.rgb * (1.0f - s.a) + s.rgb * (1.0f - d.a), s.a * (1.0f - d.a) + d.a);
    if (mode == 5) return MORF_F4(s.rgb + d.rgb * (1.0f - s.rgb), s.a + d.a * (1.0f - s.a));
    if (mode == 6) return MORF_F4(d.rgb, s.a + d.a * (1.0f - s.a));
    if (mode == 7) return MORF_F4(d.rgb, d.a - s.a);
    if (mode == 8) return d * s.a;
    // mode == 9: Overlay (separable)
    float sa = MORF_SAT(s.a), da = MORF_SAT(d.a);
    float inv_sa = 1.0f - sa, inv_da = 1.0f - da;
    MORF_F3 cs = sa > 1e-6f ? MORF_SAT3(s.rgb / sa) : MORF_F3_SPLAT(0.0f);
    MORF_F3 cd = da > 1e-6f ? MORF_SAT3(d.rgb / da) : MORF_F3_SPLAT(0.0f);
    MORF_F3 bl = MORF_SEL3(
        MORF_LE3(cd, MORF_F3_SPLAT(0.5f)),
        2.0f * cd * cs,
        MORF_F3_SPLAT(1.0f) - 2.0f * (MORF_F3_SPLAT(1.0f) - cd) * (MORF_F3_SPLAT(1.0f) - cs)
    );
    return MORF_F4(inv_da * s.rgb + inv_sa * d.rgb + sa * da * bl, sa + d.a * inv_sa);
}

MORF_FN MORF_F2 safe_norm(MORF_F2 v) {
    float l = length(v);
    return l > 1e-6f ? v / l : MORF_F2_SPLAT(0.0f);
}

MORF_FN MORF_F2 encode_cut(MORF_F2 n, float offset, float r) {
    return n * max(offset + max(r, 0.5f) + 1.0f, 1e-3f);
}

// Evaluates a stroke vertex join: outputs either a miter quad `(qa, qt, qb)` or a bevel cut direction `cut`.
MORF_FN void eval_join(
    MORF_F2 p_prev, MORF_F2 p_cur, MORF_F2 p_next, float h, uint join, float miter_limit,
    MORF_OUT(bool) has_miter, MORF_OUT(MORF_F2) qa, MORF_OUT(MORF_F2) qt, MORF_OUT(MORF_F2) qb, MORF_OUT(MORF_F2) cut
) {
    has_miter = false;
    qa = MORF_F2_SPLAT(0.0f); qt = MORF_F2_SPLAT(0.0f); qb = MORF_F2_SPLAT(0.0f); cut = MORF_F2_SPLAT(0.0f);
    if (join == 1u) return;
    MORF_F2 t0 = safe_norm(p_cur - p_prev);
    MORF_F2 t1 = safe_norm(p_next - p_cur);
    MORF_F2 n0 = MORF_F2(-t0.y, t0.x);
    MORF_F2 n1 = MORF_F2(-t1.y, t1.x);
    float d = dot(n0, t1);
    MORF_F2 m0, m1;
    if (d < -1e-6f) { m0 = n0; m1 = n1; }
    else if (d > 1e-6f) { m0 = -n0; m1 = -n1; }
    else return;
    float denom = 1.0f + dot(m0, m1);
    if (join == 0u && denom > 1e-6f && sqrt(2.0f / denom) <= miter_limit) {
        has_miter = true;
        qa = p_cur + m0 * h;
        qb = p_cur + m1 * h;
        qt = p_cur + (m0 + m1) * (h / denom);
    } else {
        MORF_F2 bis = m0 + m1;
        cut = dot(bis, bis) > 1e-12f ? normalize(bis) : t0;
    }
}

MORF_FN float cut_capsule_sd(MORF_F2 p, MORF_F2 a, MORF_F2 b, float ra_in, float rb_in, MORF_F2 cut_a, MORF_F2 cut_b) {
    float ra = max(ra_in, 0.5f), rb = max(rb_in, 0.5f);
    float sd = sd_capsule(p, a, b, ra, rb);
    float l0 = length(cut_a);
    if (l0 > 0.0f) sd = max(sd, dot(p - a, cut_a / l0) - (l0 - ra - 1.0f));
    float l1 = length(cut_b);
    if (l1 > 0.0f) sd = max(sd, dot(p - b, cut_b / l1) - (l1 - rb - 1.0f));
    return sd;
}

MORF_FN bool other_beats(MORF_F2 own, uint own_idx, MORF_F2 other, uint other_idx) {
    if (other.x != own.x) return other.x > own.x;
    if (other.y != own.y) return other.y < own.y;
    return other_idx < own_idx;
}

#undef MORF_FN
#undef MORF_CONST
#undef MORF_F2
#undef MORF_F3
#undef MORF_F4
#undef MORF_B3
#undef MORF_F2_SPLAT
#undef MORF_F3_SPLAT
#undef MORF_OUT
#undef MORF_SAT
#undef MORF_SAT3
#undef MORF_MIX
#undef MORF_SIGN
#undef MORF_FRACT
#undef MORF_MOD
#undef MORF_STEP2
#undef MORF_LE3
#undef MORF_SEL3
#undef MORF_UNROLL
#undef MORF_ARRAY4

#endif // MORF_MATH_H
