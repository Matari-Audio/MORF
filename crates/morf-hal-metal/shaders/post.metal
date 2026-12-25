#include <metal_stdlib>
using namespace metal;

// Post chain, layer effects, and backdrop effects over premultiplied linear RGBA16F targets (Metal 2.1+, parity with post.frag).
// Modes 0..3: frame-wide Dual-Kawase bloom + HDR present.
// Modes 4..13: unified layer/backdrop effect chain (copy, 2x2 downsample, separable Gaussian / Visage 5-tap,
//   exact bilinear upsample/blend, Visage bloom threshold, bloom add, glow/shadow under-composite,
//   4x5 affine ColorMatrix, layer composite w/ opacity+tail-matrix+alpha-mask+blend, backdrop SDF composite).
struct PostPush { float4 a; float4 b; };
struct PostVsOut { float4 pos [[position]]; };

constant float TAU = 6.28318530718f;
constant float VISAGE_BLUR_WEIGHTS[5] = { 2.0f / 17.0f, 4.0f / 17.0f, 5.0f / 17.0f, 4.0f / 17.0f, 2.0f / 17.0f };

vertex PostVsOut post_vs(uint v [[vertex_id]]) {
    float2 xy = float2(float((v << 1u) & 2u), float(v & 2u));
    PostVsOut o;
    o.pos = float4(xy.x * 2.0f - 1.0f, 1.0f - xy.y * 2.0f, 0.0f, 1.0f);
    return o;
}

inline float gl_mod(float a, float b) { return a - b * floor(a / b); }
inline float3 tap(texture2d<float> src, sampler samp, float2 uv) { return src.sample(samp, uv, level(0.0f)).rgb; }

inline int wrap_idx(int i, int n, bool mirror) {
    if (n <= 1) return 0;
    if (!mirror) return clamp(i, 0, n - 1);
    int p = 2 * n;
    int m = ((i % p) + p) % p;
    return m >= n ? (p - 1 - m) : m;
}

inline float4 sample_bilerp(texture2d<float> tex, int2 sz, float2 uv, bool mirror) {
    float2 p = uv * float2(float(sz.x), float(sz.y)) - float2(0.5f);
    float2 fl = floor(p);
    float2 f = p - fl;
    int x0 = wrap_idx(int(fl.x), sz.x, mirror), x1 = wrap_idx(int(fl.x) + 1, sz.x, mirror);
    int y0 = wrap_idx(int(fl.y), sz.y, mirror), y1 = wrap_idx(int(fl.y) + 1, sz.y, mirror);
    float4 c00 = tex.read(uint2(uint(x0), uint(y0)), 0), c10 = tex.read(uint2(uint(x1), uint(y0)), 0);
    float4 c01 = tex.read(uint2(uint(x0), uint(y1)), 0), c11 = tex.read(uint2(uint(x1), uint(y1)), 0);
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

inline float4 fetch_zero(texture2d<float> tex, int2 sz, int x, int y) {
    if (x < 0 || y < 0 || x >= sz.x || y >= sz.y) return float4(0.0f);
    return tex.read(uint2(uint(x), uint(y)), 0);
}

inline float4 sample_bilerp_zero(texture2d<float> tex, int2 sz, float2 p_px) {
    float2 p = p_px - float2(0.5f);
    float2 fl = floor(p);
    float2 f = p - fl;
    int x0 = int(fl.x), y0 = int(fl.y);
    float4 c00 = fetch_zero(tex, sz, x0, y0), c10 = fetch_zero(tex, sz, x0 + 1, y0);
    float4 c01 = fetch_zero(tex, sz, x0, y0 + 1), c11 = fetch_zero(tex, sz, x0 + 1, y0 + 1);
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

inline float4 apply_color_matrix(const device float4* styles, float4 pm, uint base) {
    float a = clamp(pm.a, 0.0f, 1.0f);
    float4 s = float4(a > 1e-6f ? pm.rgb / a : float3(0.0f), a);
    float4 off = styles[base + 4u];
    float4 res = float4(
        dot(styles[base + 0u], s) + off.x,
        dot(styles[base + 1u], s) + off.y,
        dot(styles[base + 2u], s) + off.z,
        clamp(dot(styles[base + 3u], s) + off.w, 0.0f, 1.0f)
    );
    return float4(res.rgb * res.a, res.a);
}

inline float mask_alpha(const device float4* styles, texture2d<float> color_ramp, sampler samp, uint base, float2 p) {
    float4 bd = styles[base];
    if (p.x < bd.x || p.x >= bd.x + bd.z || p.y < bd.y || p.y >= bd.y + bd.w) return 0.0f;
    float4 auxv = styles[base + 3u], g = styles[base + 2u];
    if (auxv.x < 0.5f) return clamp(styles[base + 1u].a, 0.0f, 1.0f);
    float t;
    if (auxv.x < 1.5f) { float2 d = g.zw - g.xy; float l = dot(d, d); t = l <= 1e-12f ? 0.0f : clamp(dot(p - g.xy, d) / l, 0.0f, 1.0f); }
    else if (auxv.x < 2.5f) { t = g.z <= 1e-12f ? 1.0f : clamp(length(p - g.xy) / g.z, 0.0f, 1.0f); }
    else { float2 d = p - g.xy; t = gl_mod(atan2(d.y, d.x) - g.z, TAU) / TAU; }
    return clamp(color_ramp.sample(samp, float2((t * 255.0f + 0.5f) / 256.0f, (auxv.y + 0.5f) / 256.0f), level(0.0f)).a, 0.0f, 1.0f);
}

inline float4 blend_premul(float4 s, float4 d, int mode) {
    if (mode == 1) return s;
    if (mode == 2) return s + d;
    if (mode == 3) return float4(d.rgb - s.rgb, d.a);
    if (mode == 4) return float4(s.rgb * d.rgb + d.rgb * (1.0f - s.a) + s.rgb * (1.0f - d.a), s.a * (1.0f - d.a) + d.a);
    if (mode == 5) return float4(s.rgb + d.rgb * (1.0f - s.rgb), s.a + d.a * (1.0f - s.a));
    if (mode == 6) return float4(d.rgb, s.a + d.a * (1.0f - s.a));
    if (mode == 7) return float4(d.rgb, d.a - s.a);
    if (mode == 8) return d * s.a;
    // mode == 9: Overlay (separable)
    float sa = clamp(s.a, 0.0f, 1.0f), da = clamp(d.a, 0.0f, 1.0f);
    float inv_sa = 1.0f - sa, inv_da = 1.0f - da;
    float3 cs = sa > 1e-6f ? clamp(s.rgb / sa, float3(0.0f), float3(1.0f)) : float3(0.0f);
    float3 cd = da > 1e-6f ? clamp(d.rgb / da, float3(0.0f), float3(1.0f)) : float3(0.0f);
    float3 bl = select(float3(1.0f) - 2.0f * (float3(1.0f) - cd) * (float3(1.0f) - cs), 2.0f * cd * cs, cd <= float3(0.5f));
    return float4(inv_da * s.rgb + inv_sa * d.rgb + sa * da * bl, sa + d.a * inv_sa);
}

inline float sd_box_ex(float2 p, float2 h, float4 radii) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    float2 q = abs(p) - (h - float2(r));
    return length(max(q, float2(0.0f))) + min(max(q.x, q.y), 0.0f) - r;
}

inline float aa(float sd) { float t = clamp(0.5f - sd, 0.0f, 1.0f); return t * t * (3.0f - 2.0f * t); }

fragment float4 post_fs(PostVsOut in [[stage_in]],
    constant PostPush& pc [[buffer(0)]], const device float4* styles [[buffer(1)]],
    texture2d<float> src [[texture(0)]], texture2d<float> aux [[texture(1)]],
    texture2d<float> color_ramp [[texture(2)]], sampler samp [[sampler(0)]]) {
    int mode = int(pc.a.z + 0.5f);
    int2 q = int2(floor(in.pos.xy));
    if (mode <= 1) {
        float2 t = pc.a.xy, uv = in.pos.xy * t, h = 0.5f * t, d = float2(h.x, -h.y);
        float3 s = (tap(src, samp, uv) * 4.0f + tap(src, samp, uv - h) + tap(src, samp, uv + h) + tap(src, samp, uv + d) + tap(src, samp, uv - d)) * 0.125f;
        if (mode == 0) { float m = max(max(s.r, s.g), s.b); s = s * clamp((m - pc.a.w) / max(m, 1e-4f), 0.0f, 1.0f); }
        return float4(s, 0.0f);
    } else if (mode == 2) {
        float2 t = pc.a.xy, uv = in.pos.xy * t, h = t, d = float2(h.x, -h.y);
        float3 s = tap(src, samp, uv + float2(2.0f * h.x, 0.0f)) + tap(src, samp, uv - float2(2.0f * h.x, 0.0f))
            + tap(src, samp, uv + float2(0.0f, 2.0f * h.y)) + tap(src, samp, uv - float2(0.0f, 2.0f * h.y))
            + 2.0f * (tap(src, samp, uv + h) + tap(src, samp, uv - h) + tap(src, samp, uv + d) + tap(src, samp, uv - d));
        return float4(s / 12.0f, 0.0f);
    } else if (mode == 3) {
        float2 uv = in.pos.xy * pc.a.xy;
        float4 raw = src.sample(samp, uv, level(0.0f));
        float alpha = clamp(raw.a, 0.0f, 1.0f);
        float3 straight = alpha > 1e-6f ? max(raw.rgb, float3(0.0f)) / alpha : float3(0.0f);
        float3 glow = max(aux.sample(samp, uv, level(0.0f)).rgb, float3(0.0f)) * pc.b.x;
        float3 hdr = max(straight * pc.b.y + glow, float3(0.0f));
        float3 over = max(hdr - float3(0.95f), float3(0.0f));
        float3 c = clamp(select(hdr, float3(0.95f) + 0.05f * (over / (float3(0.05f) + over)), hdr > float3(0.95f)), float3(0.0f), float3(1.0f));
        if (pc.b.w > 0.5f) c = select(1.055f * pow(c, float3(1.0f / 2.4f)) - 0.055f, c * 12.92f, c <= float3(0.0031308f));
        if (pc.b.z > 0.0f) {
            float ign = dot(floor(in.pos.xy), float2(0.06711056f, 0.00583715f));
            ign = ign - floor(ign);
            float d = 52.982918f * ign;
            d = d - floor(d);
            c = clamp(c + float3((d - 0.5f) * pc.b.z), float3(0.0f), float3(1.0f));
        }
        float out_a = max(alpha, clamp(max(glow.r, max(glow.g, glow.b)), 0.0f, 1.0f));
        if (pc.a.w > 0.5f) c = c * out_a;
        return float4(c, out_a);
    } else if (mode == 4) {
        int2 p = q + int2(pc.b.xy);
        int2 sz = int2(pc.a.xy);
        return (sz.x > 0 && sz.y > 0) ? fetch_zero(src, sz, p.x, p.y) : src.read(uint2(uint(p.x), uint(p.y)), 0);
    } else if (mode == 5) {
        int2 sz = int2(pc.a.xy);
        bool mirror = pc.a.w > 0.5f;
        int x0 = wrap_idx(2 * q.x, sz.x, mirror), x1 = wrap_idx(2 * q.x + 1, sz.x, mirror);
        int y0 = wrap_idx(2 * q.y, sz.y, mirror), y1 = wrap_idx(2 * q.y + 1, sz.y, mirror);
        return (src.read(uint2(uint(x0), uint(y0)), 0) + src.read(uint2(uint(x1), uint(y0)), 0)
            + src.read(uint2(uint(x0), uint(y1)), 0) + src.read(uint2(uint(x1), uint(y1)), 0)) * 0.25f;
    } else if (mode == 6) {
        int2 sz = int2(pc.a.xy), ax = int2(pc.b.xy);
        bool mirror = pc.b.w > 0.5f;
        if (pc.a.w < 0.0f) {
            float4 acc = float4(0.0f);
            for (int k = -2; k <= 2; k++) {
                int px = wrap_idx(q.x + k * ax.x, sz.x, mirror), py = wrap_idx(q.y + k * ax.y, sz.y, mirror);
                acc = acc + src.read(uint2(uint(px), uint(py)), 0) * VISAGE_BLUR_WEIGHTS[k + 2];
            }
            return acc;
        } else {
            int r = clamp(int(pc.b.z + 0.5f), 1, 10);
            float inv2s2 = -0.5f / max(pc.a.w * pc.a.w, 1e-6f);
            float4 acc = float4(0.0f);
            float wsum = 0.0f;
            for (int k = -r; k <= r; k++) {
                float wgt = exp(float(k * k) * inv2s2);
                int px = wrap_idx(q.x + k * ax.x, sz.x, mirror), py = wrap_idx(q.y + k * ax.y, sz.y, mirror);
                acc = acc + src.read(uint2(uint(px), uint(py)), 0) * wgt;
                wsum += wgt;
            }
            return acc / max(wsum, 1e-12f);
        }
    } else if (mode == 7) {
        float4 up = sample_bilerp(src, int2(pc.a.xy), in.pos.xy / pc.b.xy, pc.a.w > 0.5f);
        return pc.b.z > 0.25f ? (aux.read(uint2(uint(q.x), uint(q.y)), 0) + up) * 0.5f : up;
    } else if (mode == 8) {
        float4 c = max(src.read(uint2(uint(q.x), uint(q.y)), 0), float4(0.0f));
        float v = max(max(c.r, c.g), c.b) + 1e-4f;
        float m = max(0.0f, 1.0f - pc.a.w / v);
        return float4(c.rgb * m, 0.0f);
    } else if (mode == 9) {
        return src.read(uint2(uint(q.x), uint(q.y)), 0) + float4(aux.read(uint2(uint(q.x), uint(q.y)), 0).rgb * pc.a.w, 0.0f);
    } else if (mode == 10) {
        float4 orig = src.read(uint2(uint(q.x), uint(q.y)), 0);
        float ba = sample_bilerp_zero(aux, int2(pc.a.xy), in.pos.xy - pc.b.xy).a;
        float4 col = styles[uint(pc.b.z + 0.5f)];
        float raw_a = ba * col.a * pc.a.w;
        float4 under = float4(col.rgb * raw_a, clamp(raw_a, 0.0f, 1.0f));
        return orig + under * clamp(1.0f - orig.a, 0.0f, 1.0f);
    } else if (mode == 11) {
        return apply_color_matrix(styles, src.read(uint2(uint(q.x), uint(q.y)), 0), uint(pc.a.w + 0.5f));
    } else if (mode == 12) {
        int2 lq = q - int2(pc.a.xy);
        float4 c = src.read(uint2(uint(lq.x), uint(lq.y)), 0);
        if (pc.b.x >= 0.0f) c = apply_color_matrix(styles, c, uint(pc.b.x + 0.5f));
        if (pc.b.y >= 0.0f) c *= mask_alpha(styles, color_ramp, samp, uint(pc.b.y + 0.5f), in.pos.xy - pc.a.xy);
        c *= pc.a.w;
        int bm = int(pc.b.z + 0.5f);
        return (bm >= 2) ? blend_premul(c, aux.read(uint2(uint(lq.x), uint(lq.y)), 0), bm) : c;
    } else {
        uint base = uint(pc.a.w + 0.5f);
        int2 lq = q - int2(pc.a.xy);
        float4 blurred = src.read(uint2(uint(lq.x), uint(lq.y)), 0);
        float4 meta = styles[base + 3u];
        if (meta.x >= 0.0f) blurred = apply_color_matrix(styles, blurred, uint(meta.x + 0.5f));
        float4 orig = aux.read(uint2(uint(lq.x), uint(lq.y)), 0);
        float4 tint = styles[base];
        float4 radii = styles[base + 1u];
        float4 sh = styles[base + 2u];
        float4 tinted = tint + blurred * (1.0f - tint.a);
        float cov = aa(sd_box_ex((in.pos.xy - pc.a.xy) - sh.xy, sh.zw, radii));
        return mix(orig, tinted, cov);
    }
}
