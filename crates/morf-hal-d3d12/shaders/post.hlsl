// Post chain, layer effects, and backdrop effects over premultiplied linear RGBA16F targets (HLSL SM 5.1/6.0, parity with post.frag).
// Modes 0..3: frame-wide Dual-Kawase bloom + HDR present.
// Modes 4..13: unified layer/backdrop effect chain (copy, 2x2 downsample, separable Gaussian / Visage 5-tap,
//   exact bilinear upsample/blend, Visage bloom threshold, bloom add, glow/shadow under-composite,
//   4x5 affine ColorMatrix, layer composite w/ opacity+tail-matrix+alpha-mask+blend, backdrop SDF composite).
cbuffer PostPush : register(b0) { float4 a; float4 b; };
Texture2D<float4> src : register(t0);
Texture2D<float4> aux : register(t1);
StructuredBuffer<float4> styles : register(t2);
Texture2D<float4> color_ramp : register(t3);
SamplerState samp : register(s0);

struct PostVsOut { float4 pos : SV_POSITION; };

static const float TAU = 6.28318530718f;

PostVsOut PostVS(uint v : SV_VertexID) {
    float2 xy = float2((float)((v << 1u) & 2u), (float)(v & 2u));
    PostVsOut o;
    o.pos = float4(xy.x * 2.0f - 1.0f, 1.0f - xy.y * 2.0f, 0.0f, 1.0f);
    return o;
}

float gl_mod(float a_v, float b_v) { return a_v - b_v * floor(a_v / b_v); }
float3 tap(float2 uv) { return src.SampleLevel(samp, uv, 0.0f).rgb; }
float3 sel3(bool3 c, float3 t, float3 f) { return float3(c.x ? t.x : f.x, c.y ? t.y : f.y, c.z ? t.z : f.z); }

int wrap_idx(int i, int n, bool mirror) {
    if (n <= 1) return 0;
    if (!mirror) return clamp(i, 0, n - 1);
    int p = 2 * n;
    int m = ((i % p) + p) % p;
    return m >= n ? (p - 1 - m) : m;
}

float4 sample_bilerp(Texture2D<float4> tex, int2 sz, float2 uv, bool mirror) {
    float2 p = uv * float2((float)sz.x, (float)sz.y) - (float2)0.5f;
    float2 fl = floor(p);
    float2 f = p - fl;
    int x0 = wrap_idx((int)fl.x, sz.x, mirror), x1 = wrap_idx((int)fl.x + 1, sz.x, mirror);
    int y0 = wrap_idx((int)fl.y, sz.y, mirror), y1 = wrap_idx((int)fl.y + 1, sz.y, mirror);
    float4 c00 = tex.Load(int3(x0, y0, 0)), c10 = tex.Load(int3(x1, y0, 0));
    float4 c01 = tex.Load(int3(x0, y1, 0)), c11 = tex.Load(int3(x1, y1, 0));
    return lerp(lerp(c00, c10, f.x), lerp(c01, c11, f.x), f.y);
}

float4 fetch_zero(Texture2D<float4> tex, int2 sz, int x, int y) {
    if (x < 0 || y < 0 || x >= sz.x || y >= sz.y) return (float4)0.0f;
    return tex.Load(int3(x, y, 0));
}

float4 sample_bilerp_zero(Texture2D<float4> tex, int2 sz, float2 p_px) {
    float2 p = p_px - (float2)0.5f;
    float2 fl = floor(p);
    float2 f = p - fl;
    int x0 = (int)fl.x, y0 = (int)fl.y;
    float4 c00 = fetch_zero(tex, sz, x0, y0), c10 = fetch_zero(tex, sz, x0 + 1, y0);
    float4 c01 = fetch_zero(tex, sz, x0, y0 + 1), c11 = fetch_zero(tex, sz, x0 + 1, y0 + 1);
    return lerp(lerp(c00, c10, f.x), lerp(c01, c11, f.x), f.y);
}

float4 apply_color_matrix(float4 pm, uint base) {
    float al = saturate(pm.a);
    float4 s = float4(al > 1e-6f ? pm.rgb / al : (float3)0.0f, al);
    float4 off = styles[base + 4u];
    float4 res = float4(
        dot(styles[base + 0u], s) + off.x,
        dot(styles[base + 1u], s) + off.y,
        dot(styles[base + 2u], s) + off.z,
        saturate(dot(styles[base + 3u], s) + off.w)
    );
    return float4(res.rgb * res.a, res.a);
}

float mask_alpha(uint base, float2 p) {
    float4 bd = styles[base];
    if (p.x < bd.x || p.x >= bd.x + bd.z || p.y < bd.y || p.y >= bd.y + bd.w) return 0.0f;
    float4 auxv = styles[base + 3u], g = styles[base + 2u];
    if (auxv.x < 0.5f) return saturate(styles[base + 1u].a);
    float t;
    if (auxv.x < 1.5f) { float2 d = g.zw - g.xy; float l = dot(d, d); t = l <= 1e-12f ? 0.0f : saturate(dot(p - g.xy, d) / l); }
    else if (auxv.x < 2.5f) { t = g.z <= 1e-12f ? 1.0f : saturate(length(p - g.xy) / g.z); }
    else { float2 d = p - g.xy; t = gl_mod(atan2(d.y, d.x) - g.z, TAU) / TAU; }
    return saturate(color_ramp.SampleLevel(samp, float2((t * 255.0f + 0.5f) / 256.0f, (auxv.y + 0.5f) / 256.0f), 0.0f).a);
}

float4 blend_premul(float4 s, float4 d, int mode) {
    if (mode == 1) return s;
    if (mode == 2) return s + d;
    if (mode == 3) return float4(d.rgb - s.rgb, d.a);
    if (mode == 4) return float4(s.rgb * d.rgb + d.rgb * (1.0f - s.a) + s.rgb * (1.0f - d.a), s.a * (1.0f - d.a) + d.a);
    if (mode == 5) return float4(s.rgb + d.rgb * (1.0f - s.rgb), s.a + d.a * (1.0f - s.a));
    if (mode == 6) return float4(d.rgb, s.a + d.a * (1.0f - s.a));
    if (mode == 7) return float4(d.rgb, d.a - s.a);
    if (mode == 8) return d * s.a;
    // mode == 9: Overlay (separable)
    float sa = saturate(s.a), da = saturate(d.a);
    float inv_sa = 1.0f - sa, inv_da = 1.0f - da;
    float3 cs = sa > 1e-6f ? saturate(s.rgb / sa) : (float3)0.0f;
    float3 cd = da > 1e-6f ? saturate(d.rgb / da) : (float3)0.0f;
    float3 bl = sel3(cd <= (float3)0.5f, 2.0f * cd * cs, (float3)1.0f - 2.0f * ((float3)1.0f - cd) * ((float3)1.0f - cs));
    return float4(inv_da * s.rgb + inv_sa * d.rgb + sa * da * bl, sa + d.a * inv_sa);
}

float sd_box_ex(float2 p, float2 h, float4 radii) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    float2 q = abs(p) - (h - float2(r, r));
    return length(max(q, (float2)0.0f)) + min(max(q.x, q.y), 0.0f) - r;
}

float aa(float sd) { float t = saturate(0.5f - sd); return t * t * (3.0f - 2.0f * t); }

float4 PostPS(PostVsOut input) : SV_TARGET {
    int mode = (int)(a.z + 0.5f);
    int2 q = (int2)floor(input.pos.xy);
    if (mode <= 1) {
        float2 t = a.xy, uv = input.pos.xy * t, h = 0.5f * t, d = float2(h.x, -h.y);
        float3 s = (tap(uv) * 4.0f + tap(uv - h) + tap(uv + h) + tap(uv + d) + tap(uv - d)) * 0.125f;
        if (mode == 0) { float m = max(max(s.r, s.g), s.b); s *= saturate((m - a.w) / max(m, 1e-4f)); }
        return float4(s, 0.0f);
    } else if (mode == 2) {
        float2 t = a.xy, uv = input.pos.xy * t, h = t, d = float2(h.x, -h.y);
        float3 s = tap(uv + float2(2.0f * h.x, 0.0f)) + tap(uv - float2(2.0f * h.x, 0.0f))
            + tap(uv + float2(0.0f, 2.0f * h.y)) + tap(uv - float2(0.0f, 2.0f * h.y))
            + 2.0f * (tap(uv + h) + tap(uv - h) + tap(uv + d) + tap(uv - d));
        return float4(s / 12.0f, 0.0f);
    } else if (mode == 3) {
        float2 uv = input.pos.xy * a.xy;
        float4 raw = src.SampleLevel(samp, uv, 0.0f);
        float alpha = saturate(raw.a);
        float3 straight = alpha > 1e-6f ? max(raw.rgb, (float3)0.0f) / alpha : (float3)0.0f;
        float3 glow = max(aux.SampleLevel(samp, uv, 0.0f).rgb, (float3)0.0f) * b.x;
        float3 hdr = max(straight * b.y + glow, (float3)0.0f);
        float3 over = max(hdr - 0.95f, (float3)0.0f);
        float3 c = saturate(sel3(hdr > (float3)0.95f, 0.95f + 0.05f * (over / (0.05f + over)), hdr));
        if (b.w > 0.5f) c = sel3(c <= (float3)0.0031308f, c * 12.92f, 1.055f * pow(c, (float3)(1.0f / 2.4f)) - 0.055f);
        if (b.z > 0.0f) c = saturate(c + (frac(52.982918f * frac(dot(floor(input.pos.xy), float2(0.06711056f, 0.00583715f)))) - 0.5f) * b.z);
        float out_a = max(alpha, saturate(max(glow.r, max(glow.g, glow.b))));
        if (a.w > 0.5f) c = c * out_a;
        return float4(c, out_a);
    } else if (mode == 4) {
        return src.Load(int3(q + (int2)b.xy, 0));
    } else if (mode == 5) {
        int2 sz = (int2)a.xy;
        bool mirror = a.w > 0.5f;
        int x0 = wrap_idx(2 * q.x, sz.x, mirror), x1 = wrap_idx(2 * q.x + 1, sz.x, mirror);
        int y0 = wrap_idx(2 * q.y, sz.y, mirror), y1 = wrap_idx(2 * q.y + 1, sz.y, mirror);
        return (src.Load(int3(x0, y0, 0)) + src.Load(int3(x1, y0, 0))
            + src.Load(int3(x0, y1, 0)) + src.Load(int3(x1, y1, 0))) * 0.25f;
    } else if (mode == 6) {
        int2 sz = (int2)a.xy, ax = (int2)b.xy;
        bool mirror = b.w > 0.5f;
        if (a.w < 0.0f) {
            static const float sw[5] = { 2.0f / 17.0f, 4.0f / 17.0f, 5.0f / 17.0f, 4.0f / 17.0f, 2.0f / 17.0f };
            float4 acc = (float4)0.0f;
            [unroll]
            for (int k = -2; k <= 2; k++) {
                int2 p = int2(wrap_idx(q.x + k * ax.x, sz.x, mirror), wrap_idx(q.y + k * ax.y, sz.y, mirror));
                acc += src.Load(int3(p, 0)) * sw[k + 2];
            }
            return acc;
        } else {
            int r = clamp((int)(b.z + 0.5f), 1, 10);
            float inv2s2 = -0.5f / max(a.w * a.w, 1e-6f);
            float4 acc = (float4)0.0f;
            float wsum = 0.0f;
            for (int k = -r; k <= r; k++) {
                float wgt = exp((float)(k * k) * inv2s2);
                int2 p = int2(wrap_idx(q.x + k * ax.x, sz.x, mirror), wrap_idx(q.y + k * ax.y, sz.y, mirror));
                acc += src.Load(int3(p, 0)) * wgt;
                wsum += wgt;
            }
            return acc / max(wsum, 1e-12f);
        }
    } else if (mode == 7) {
        float4 up = sample_bilerp(src, (int2)a.xy, input.pos.xy / b.xy, a.w > 0.5f);
        return b.z > 0.25f ? (aux.Load(int3(q, 0)) + up) * 0.5f : up;
    } else if (mode == 8) {
        float4 c = max(src.Load(int3(q, 0)), (float4)0.0f);
        float v = max(max(c.r, c.g), c.b) + 1e-4f;
        float m = max(0.0f, 1.0f - a.w / v);
        return float4(c.rgb * m, 0.0f);
    } else if (mode == 9) {
        return src.Load(int3(q, 0)) + float4(aux.Load(int3(q, 0)).rgb * a.w, 0.0f);
    } else if (mode == 10) {
        float4 orig = src.Load(int3(q, 0));
        float ba = sample_bilerp_zero(aux, (int2)a.xy, input.pos.xy - b.xy).a;
        float4 col = styles[(uint)(b.z + 0.5f)];
        float raw_a = ba * col.a * a.w;
        float4 under = float4(col.rgb * raw_a, saturate(raw_a));
        return orig + under * saturate(1.0f - orig.a);
    } else if (mode == 11) {
        return apply_color_matrix(src.Load(int3(q, 0)), (uint)(a.w + 0.5f));
    } else if (mode == 12) {
        int2 lq = q - (int2)a.xy;
        float4 c = src.Load(int3(lq, 0));
        if (b.x >= 0.0f) c = apply_color_matrix(c, (uint)(b.x + 0.5f));
        if (b.y >= 0.0f) c *= mask_alpha((uint)(b.y + 0.5f), input.pos.xy - a.xy);
        c *= a.w;
        int bm = (int)(b.z + 0.5f);
        return (bm >= 2) ? blend_premul(c, aux.Load(int3(lq, 0)), bm) : c;
    } else {
        uint base = (uint)(a.w + 0.5f);
        int2 lq = q - (int2)a.xy;
        float4 blurred = src.Load(int3(lq, 0));
        float4 meta = styles[base + 3u];
        if (meta.x >= 0.0f) blurred = apply_color_matrix(blurred, (uint)(meta.x + 0.5f));
        float4 orig = aux.Load(int3(lq, 0));
        float4 tint = styles[base];
        float4 radii = styles[base + 1u];
        float4 sh = styles[base + 2u];
        float4 tinted = tint + blurred * (1.0f - tint.a);
        float cov = aa(sd_box_ex((input.pos.xy - a.xy) - sh.xy, sh.zw, radii));
        return lerp(orig, tinted, cov);
    }
}
