// MORF uber vertex + pixel shader (HLSL SM 5.0, vs_5_0 / ps_5_0, parity with quad.vert & quad.frag).
// Constant buffer b0 (32 B, 16-byte aligned for D3D11 FL 11_0):
//   pc = [viewport_w, viewport_h, origin_x (or -1.0 glyph bake), origin_y], first_instance, ldr_flag.
#ifndef HAS_CLIP
#define HAS_CLIP 1
#endif
struct Prim { float4 rect; uint4 meta; };
cbuffer Push : register(b0) { float4 pc; uint first_instance; uint ldr_flag; uint2 _pad; };
StructuredBuffer<Prim> prims : register(t0);
StructuredBuffer<float4> styles : register(t1);
Texture2D<float4> glyph_curves : register(t2);
Texture2D<float4> color_ramp : register(t3);
Texture2D<float4> backdrop : register(t4);
Texture2D<float4> images : register(t5);
StructuredBuffer<float4> records : register(t6);
Texture2D<float4> glyph_atlas : register(t7);
SamplerState samp : register(s0);

struct VsOut { float4 pos : SV_POSITION; float2 local_px : TEXCOORD0; nointerpolation uint inst : TEXCOORD1; };

static const float PI = 3.14159265358979f;
static const float TAU = 6.28318530717959f;
static const uint GLYPH_CURVE_WIDTH = 1024u;

float gl_mod(float a, float b) { return a - b * floor(a / b); }
float2 gl_mod2(float2 a, float2 b) { return a - b * floor(a / b); }
float3 sel3(bool3 c, float3 t, float3 f) { return float3(c.x ? t.x : f.x, c.y ? t.y : f.y, c.z ? t.z : f.z); }
float4 premul(float4 c) { float a = saturate(c.a); return float4(c.rgb * a, a); }
float aa(float x) { float t = saturate(0.5f - x); return t * t * (3.0f - 2.0f * t); }
float sd_box(float2 p, float2 hs, float r) { float2 q = abs(p) - (hs - float2(r, r)); return length(max(q, float2(0.0f, 0.0f))) + min(max(q.x, q.y), 0.0f) - r; }

float sd_arc(float2 p, float start, float sweep, float ra, float rb, bool caps) {
    float mid = start + sweep * 0.5f, c = cos(mid), s = sin(mid);
    float2 pr = float2(p.x * s - p.y * c, p.x * c + p.y * s);
    float ap = clamp(abs(sweep) * 0.5f, 1e-4f, PI);
    float2 sc = float2(sin(ap), cos(ap));
    float2 q = float2(abs(pr.x), pr.y);
    if (sc.y * q.x > sc.x * q.y) {
        if (caps) return length(q - sc * ra) - rb;
        float2 d = q - sc * ra;
        return length(float2(max(abs(dot(d, sc)) - rb, 0.0f), max(dot(d, float2(sc.y, -sc.x)), 0.0f)));
    }
    return abs(length(q) - ra) - rb;
}

float sd_wedge(float2 p, float start, float sweep, float r) {
    float ap = clamp(abs(sweep) * 0.5f, 1e-4f, PI);
    if (ap >= PI - 1e-4f) return length(p) - r;
    float mid = start + sweep * 0.5f, c = cos(mid), s = sin(mid);
    float2 pr = float2(p.x * s - p.y * c, p.x * c + p.y * s);
    float2 sc = float2(sin(ap), cos(ap));
    float2 q = float2(abs(pr.x), pr.y);
    float l = length(q) - r;
    float m = length(q - sc * clamp(dot(q, sc), 0.0f, r));
    return max(l, m * (float)sign(sc.y * q.x - sc.x * q.y));
}

float erf_approx(float x) {
    float a = abs(x), t = 1.0f + (0.278393f + (0.230389f + (0.000972f + 0.078108f * a) * a) * a) * a, t2 = t * t;
    float s = (float)sign(x);
    return s - s / (t2 * t2);
}

float edge_area(float4 e, float2 lo) {
    float y0 = clamp(e.y, lo.y, lo.y + 1.0f), y1 = clamp(e.w, lo.y, lo.y + 1.0f), dy = y1 - y0;
    if (dy == 0.0f) return 0.0f;
    float k = (e.z - e.x) / (e.w - e.y);
    float u0 = lo.x + 1.0f - (e.x + (y0 - e.y) * k), u1 = lo.x + 1.0f - (e.x + (y1 - e.y) * k);
    float2 u = float2(u0, u1), g = lerp(lerp((float2)0.0f, 0.5f * u * u, step((float2)0.0f, u)), u - 0.5f, step((float2)1.0f, u));
    float f = abs(u1 - u0) < 1e-5f ? saturate(0.5f * (u0 + u1)) : (g.y - g.x) / (u1 - u0);
    return dy * f;
}

float4 gc(uint i) { return glyph_curves.Load(int3((int)(i % GLYPH_CURVE_WIDTH), (int)(i / GLYPH_CURVE_WIDTH), 0)); }

float glyph_coverage(uint g, float2 o, float sc, float2 lo) {
    float4 hd = gc(g + 1u);
    uint nb = (uint)hd.x, b = nb;
    if (0.5f / sc <= hd.w) b = (uint)clamp(floor(((o.y - lo.y - 0.5f) / sc - hd.y) / hd.z), 0.0f, hd.x - 1.0f);
    float4 bt = gc(g + 2u + b / 2u);
    float2 oc = (b & 1u) == 0u ? bt.xy : bt.zw;
    float a = 0.0f, y0 = lo.y, y1 = lo.y + 1.0f;
    uint count = (uint)oc.y;
    [loop]
    for (uint i = 0u; i < count; i++) {
        uint c = g + (uint)oc.x + 2u * i;
        float4 c0 = gc(c), c1 = gc(c + 1u);
        float2 p0 = c0.xy * sc, p1 = c0.zw * sc, p2 = c1.xy * sc;
        if (o.y - max(max(p0.y, p1.y), p2.y) >= y1 || o.y - min(min(p0.y, p1.y), p2.y) <= y0) continue;
        if (o.x + min(min(p0.x, p1.x), p2.x) >= lo.x + 1.0f) continue;
        float2 d0 = float2(o.x + p0.x, o.y - p0.y), d2 = float2(o.x + p2.x, o.y - p2.y);
        if (o.x + max(max(p0.x, p1.x), p2.x) <= lo.x) { a += clamp(d2.y, y0, y1) - clamp(d0.y, y0, y1); continue; }
        float2 q = p0 - 2.0f * p1 + p2;
        uint n = c1.z > 0.5f ? 1u : (uint)clamp(ceil(sqrt(0.25f * length(q) / 0.1f)), 1.0f, 32.0f);
        if (n == 1u) { a += edge_area(float4(d0, d2), lo); continue; }
        float dt = 1.0f / (float)n, dt2 = dt * dt;
        float2 dd = 2.0f * q * dt2, dv = 2.0f * (p1 - p0) * dt + q * dt2, prev = p0;
        [loop]
        for (uint k = 1u; k < n; k++) {
            float2 nx = prev + dv;
            dv += dd;
            a += edge_area(float4(o.x + prev.x, o.y - prev.y, o.x + nx.x, o.y - nx.y), lo);
            prev = nx;
        }
        a += edge_area(float4(o.x + prev.x, o.y - prev.y, d2), lo);
    }
    return min(abs(a), 1.0f);
}

float sd_capsule(float2 p, float2 a, float2 b, float ra, float rb) {
    p -= a; b -= a;
    float h = dot(b, b), d = ra - rb;
    if (h <= d * d + 1e-9f) return min(length(p) - ra, length(p - b) - rb);
    float2 q = float2(abs(p.x * b.y - p.y * b.x), dot(p, b)) / h, c = float2(sqrt(h - d * d), d);
    float k = c.x * q.y - c.y * q.x;
    if (k < 0.0f) return sqrt(h * dot(q, q)) - ra;
    if (k > c.x) return sqrt(h * (dot(q, q) + 1.0f - 2.0f * q.y)) - rb;
    return dot(c, q) - ra;
}

float sd_quad(float2 p, float4 v01, float4 v23) {
    float2 v[4] = { v01.xy, v01.zw, v23.xy, v23.zw };
    float d = 1e30f, s = 1.0f;
    [unroll]
    for (int i = 0; i < 4; i++) {
        float2 vi = v[i], vj = v[(i + 3) % 4], e = vj - vi, w = p - vi;
        float2 b = w - e * saturate(dot(w, e) / max(dot(e, e), 1e-12f));
        d = min(d, dot(b, b));
        bool3 c = bool3(p.y >= vi.y, p.y < vj.y, e.x * w.y > e.y * w.x);
        if (all(c) || !any(c)) s = -s;
    }
    return s * sqrt(d);
}

float apply_spread(float t, uint spread) {
    if (spread == 1u) return frac(t);
    if (spread == 2u) { float m = gl_mod(t, 2.0f); return m > 1.0f ? 2.0f - m : m; }
    return saturate(t);
}

float4 path_paint(uint s3, float2 p, inout bool gradient) {
    float4 aux = styles[s3 + 2u], g = styles[s3 + 1u];
    if (aux.x < 0.5f) return styles[s3];
    gradient = true;
    uint code = (uint)(aux.x + 0.5f), kind = code & 7u, spread = code >> 3u;
    float t;
    if (kind == 1u) {
        float2 d = g.zw - g.xy; float l = dot(d, d);
        t = l <= 1e-12f ? 0.0f : apply_spread(dot(p - g.xy, d) / l, spread);
    } else if (kind == 2u) {
        t = g.z <= 1e-12f ? 1.0f : apply_spread(length(p - g.xy) / g.z, spread);
    } else if (kind == 3u) {
        float2 d = p - g.xy;
        float a = gl_mod(atan2(d.y, d.x) - g.z, TAU);
        float sw = g.w == 0.0f ? TAU : g.w;
        float raw = abs(sw) <= 1e-6f ? 0.0f : (sw > 0.0f ? a / sw : (TAU - a) / (-sw));
        t = apply_spread(raw, spread);
    } else {
        float4 f = styles[s3 + 3u];
        float2 dp = p - f.xy, dc = g.xy - f.xy;
        float r0 = max(f.z, 0.0f), dr = max(g.z, 0.0f) - r0;
        float A = dot(dc, dc) - dr * dr, B = dot(dp, dc) + r0 * dr, C = dot(dp, dp) - r0 * r0;
        if (abs(A) <= 1e-6f) {
            if (abs(B) <= 1e-12f) {
                if (dr == 0.0f && dot(dc, dc) <= 1e-12f) t = 1.0f; else return (float4)0.0f;
            } else {
                t = C / (2.0f * B);
                if (r0 + t * dr < 0.0f) return (float4)0.0f;
            }
        } else {
            float disc = B * B - A * C;
            if (disc < 0.0f) return (float4)0.0f;
            float s = sqrt(disc);
            float t1 = (B + s) / A, t2 = (B - s) / A;
            float t_hi = max(t1, t2), t_lo = min(t1, t2);
            if (r0 + t_hi * dr >= 0.0f) t = t_hi;
            else if (r0 + t_lo * dr >= 0.0f) t = t_lo;
            else return (float4)0.0f;
        }
        t = apply_spread(t, spread);
    }
    return color_ramp.SampleLevel(samp, float2((t * 255.0f + 0.5f) / 256.0f, (aux.y + 0.5f) / 256.0f), 0.0f);
}

float sd_box_ex(float2 p, float2 h, float4 radii, float n) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    float2 q = abs(p) - (h - float2(r, r)), o = max(q, float2(0.0f, 0.0f));
    float inner = min(max(q.x, q.y), 0.0f);
    if (abs(n - 2.0f) <= 1e-4f) return length(o) + inner - r;
    float lp = pow(pow(o.x, n) + pow(o.y, n), 1.0f / n);
    if (lp <= 1e-6f) return inner - r;
    return (lp - r) / max(length(float2(pow(o.x / lp, n - 1.0f), pow(o.y / lp, n - 1.0f))), 1e-4f);
}

float sd_box_r4(float2 p, float2 h, float4 radii) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    return sd_box(p, h, r);
}

float shadow_erf_box(float2 p, float2 hs, float4 radii, float sigma) {
    if (hs.x <= 0.0f || hs.y <= 0.0f) return 0.0f;
    if (sigma <= 1e-4f) return aa(sd_box_r4(p, hs, radii));
    float lo = max(-hs.y, p.y - 3.0f * sigma), hi = min(hs.y, p.y + 3.0f * sigma);
    if (hi <= lo) return 0.0f;
    float inv_sigma = 1.0f / sigma, inv_s = 0.70710678f * inv_sigma;
    if (lo >= -(hs.y - max(radii.x, radii.y)) && hi <= hs.y - max(radii.w, radii.z)) {
        float ex = 0.5f * (erf_approx((p.x + hs.x) * inv_s) - erf_approx((p.x - hs.x) * inv_s));
        float ey = 0.5f * (erf_approx((p.y + hs.y) * inv_s) - erf_approx((p.y - hs.y) * inv_s));
        return saturate(ex * ey);
    }
    static const float nodes[4] = { -0.86113631f, -0.33998104f, 0.33998104f, 0.86113631f };
    static const float weights[4] = { 0.34785485f, 0.65214515f, 0.65214515f, 0.34785485f };
    float mid = 0.5f * (lo + hi), span = 0.5f * (hi - lo), acc = 0.0f;
    bool sym = radii.x == radii.y && radii.w == radii.z;
    [unroll]
    for (int i = 0; i < 4; i++) {
        float y = mid + span * nodes[i], ay = abs(y);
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
        acc += weights[i] * ex * exp(-0.5f * u * u);
    }
    return saturate(acc * (0.19947114f * inv_sigma * span));
}

float trapezoid_cov(float py, float y0, float y1) {
    float top = py - 0.5f, bot = py + 0.5f, lo = min(y0, y1), hi = max(y0, y1);
    if (hi <= top) return 1.0f;
    if (lo >= bot) return 0.0f;
    float dy = hi - lo;
    if (dy < 1e-4f) return saturate(bot - 0.5f * (y0 + y1));
    float t0 = saturate((top - lo) / dy), t1 = saturate((bot - lo) / dy);
    return saturate(t0 + (t1 - t0) * saturate(bot - (lo + 0.5f * dy * (t0 + t1))));
}

float sample_graph_y(uint first_v, uint n, float x, float rx, float rw) {
    if (n <= 1u) return styles[first_v].x;
    float f = saturate((x - rx) / max(rw, 1e-4f)) * (float)(n - 1u);
    uint i0 = min((uint)floor(f), n - 1u), i1 = min(i0 + 1u, n - 1u);
    float4 v0 = styles[first_v + (i0 >> 2u)], v1 = styles[first_v + (i1 >> 2u)];
    uint l0 = i0 & 3u, l1 = i1 & 3u;
    float a = l0 == 0u ? v0.x : l0 == 1u ? v0.y : l0 == 2u ? v0.z : v0.w;
    float b = l1 == 0u ? v1.x : l1 == 1u ? v1.y : l1 == 2u ? v1.z : v1.w;
    return lerp(a, b, f - (float)i0);
}

float smin_poly(float a, float b, float k) {
    if (k <= 1e-4f) return min(a, b);
    float h = max(k - abs(a - b), 0.0f) / k;
    return min(a, b) - h * h * k * 0.25f;
}

float4 img_texel(float4 tx, float4 io, float2 ij, bool has_tm, float4 tm) {
    int2 tc = (int2)(tx.xy + gl_mod2(ij + io.xy, tx.zw));
    float4 t = images.Load(int3(tc, 0));
    if (io.z < 0.5f) {
        float3 lin = lerp(t.rgb / 12.92f, pow((t.rgb + 0.055f) / 1.055f, (float3)2.4f), step((float3)(0.04045f + 1e-7f), t.rgb));
        return float4(lin, t.a);
    }
    float v = (round(t.r * 255.0f) * 256.0f + round(t.g * 255.0f)) / 65535.0f;
    if (has_tm) {
        float u = saturate((v - tm.y) * tm.z);
        v = (v < tm.x || u <= 0.0f) ? 0.0f : pow(u, tm.w);
    }
    return color_ramp.SampleLevel(samp, float2((v * 255.0f + 0.5f) / 256.0f, (io.w + 0.5f) / 256.0f), 0.0f);
}

float slice_axis(float x, float dst_len, float src_len, float a, float b, float da, float db) {
    if (x < da) return da > 0.0f ? x * (a / da) : 0.0f;
    float mid_end = dst_len - db;
    if (x > mid_end) return db > 0.0f ? (src_len - b) + (x - mid_end) * (b / db) : src_len;
    return a + (x - da) * ((src_len - a - b) / max(mid_end - da, 1e-6f));
}

float clip_coverage(uint raw_id, float2 p) {
    uint cid = raw_id & 0x0fffffffu;
    if (cid == 0u) return 1.0f;
    uint c3 = (cid - 1u) * 3u;
    float4 cl = styles[c3];
    if (p.x < cl.x || p.y < cl.y || p.x >= cl.x + cl.z || p.y >= cl.y + cl.w) return 0.0f;
    float4 hd = styles[c3 + 2u];
    uint cur = hd.x > 0.5f ? cid : (uint)hd.y;
    if (cur == 0u) return 1.0f;
    float cov = 1.0f;
    float2 lo = floor(p);
    [loop]
    for (uint depth = 0u; depth < 32u && cur != 0u; depth++) {
        uint n3 = (cur - 1u) * 3u;
        float4 nhd = styles[n3 + 2u];
        if (nhd.x < 1.5f) {
            float4 rr = styles[n3 + 1u];
            if (rr.z <= 0.0f || rr.w <= 0.0f) return 0.0f;
            float2 rh = rr.zw * 0.5f;
            cov *= aa(sd_box_ex(p - (rr.xy + rh), rh, styles[n3 + 3u], nhd.z));
        } else {
            float4 pd = styles[n3 + 1u];
            uint ebase = (uint)pd.x, ecnt = (uint)pd.y;
            float a = 0.0f;
            [loop]
            for (uint i = 0u; i < ecnt; i++) {
                a += edge_area(styles[ebase + i], lo);
            }
            cov *= pd.z > 0.5f ? (1.0f - abs(gl_mod(abs(a), 2.0f) - 1.0f)) : min(abs(a), 1.0f);
        }
        if (cov <= 0.0f) return 0.0f;
        cur = (uint)nhd.y;
    }
    return cov;
}

VsOut VSMain(uint v : SV_VertexID, uint iid : SV_InstanceID) {
    uint i = iid + first_instance;
    float4 rect = prims[i].rect;
    uint4 meta = prims[i].meta;
    float2 e = float2((float)((26u >> v) & 1u), (float)((52u >> v) & 1u)) * 2.0f - 1.0f;
    float2 hs = rect.zw * 0.5f;
    uint k = meta.x & 255u;
    float pad = (k == 2u || k == 3u || (k >= 6u && k <= 8u)) ? 0.0f : 1.0f;
    float2 lp = e * (hs + float2(pad, pad));
    float2 px = rect.xy + hs + lp - (pc.z < -0.5f ? (float2)0.0f : pc.zw);
    VsOut o;
    o.pos = float4(px.x * 2.0f / pc.x - 1.0f, 1.0f - px.y * 2.0f / pc.y, 0.0f, 1.0f);
    o.local_px = lp;
    o.inst = i;
    return o;
}

float4 PSMain(VsOut input) : SV_TARGET {
    bool bake = pc.z < -0.5f;
    float2 frag_px = bake ? input.pos.xy : input.pos.xy + pc.zw;
    float4 rect = prims[input.inst].rect;
    uint4 meta = prims[input.inst].meta;
#if HAS_CLIP
    float clip_cov = clip_coverage(meta.z, frag_px);
    if (clip_cov <= 0.0f) discard;
#endif
    uint kind = meta.x & 255u, flags = (meta.x >> 8u) & 255u, s3 = meta.y * 3u;
    float param = (float)(meta.x >> 16u) / 256.0f, payload = asfloat(meta.w);
    float4 fill = styles[s3];
    float2 hs = rect.zw * 0.5f;
    float4 col = (float4)0.0f;
    bool gradient = false;
    if (kind == 0u) {
        if (payload >= 1.0f) {
            gradient = true;
            float code = floor(payload) - 1.0f, row = floor(code / 4.0f), dir = code - row * 4.0f;
            float2 luv = saturate((input.local_px + hs) / max(rect.zw, (float2)1.0f));
            float t = dir < 0.5f ? luv.x : dir < 1.5f ? luv.y : dir < 2.5f ? 0.5f * (luv.x + luv.y) : saturate(length(luv * 2.0f - 1.0f));
            fill = color_ramp.SampleLevel(samp, float2((t * 255.0f + 0.5f) / 256.0f, (row + 0.5f) / 256.0f), 0.0f);
        }
        float4 f = premul(fill), spec = styles[s3 + 2u];
        float r = min(param, min(hs.x, hs.y)), bw = (float)flags / 16.0f;
        float2 q = abs(input.local_px) - hs;
        float sd = r > 0.0f ? sd_box(input.local_px, hs, r) : max(q.x, q.y), a_mid = aa(sd);
        float4 c = f * a_mid;
        if (bw > 0.0f) {
            float4 b = premul(styles[s3 + 1u]);
            float a_in = aa(sd + bw);
            c = f * (a_mid - (a_mid - a_in) * b.a) + b * (a_mid - a_in);
        }
        if (spec.a > 0.0f) {
            float rim = input.local_px.y + hs.y < 1.5f ? spec.a * saturate(1.0f - abs(sd + 0.5f)) : 0.0f;
            c = float4(spec.rgb * rim, rim) * a_mid + c * (1.0f - rim);
        }
        col = c;
    } else if (kind == 1u) {
        float start = -2.35619449f, sweep = saturate(payload) * 4.71238898f;
        if ((flags & 4u) != 0u) {
            start = ((float)(meta.w & 65535u) / 65535.0f * 2.0f - 1.0f) * PI;
            sweep = ((float)(meta.w >> 16u) - 16384.0f) / 15360.0f * TAU;
        }
        float cov = 0.0f;
        if (abs(sweep) > 1e-5f) {
            if ((flags & 8u) != 0u) {
                cov = saturate(0.5f - sd_wedge(input.local_px, start, sweep, min(hs.x, hs.y)));
            } else {
                float rb = max(param, 1.0f) * 0.5f, weight = min(param, 1.0f), ra = max(min(hs.x, hs.y) - rb, 0.5f);
                cov = saturate(0.5f - sd_arc(input.local_px, start, sweep, ra, rb, (flags & 1u) != 0u)) * weight;
            }
        }
        float4 c = (flags & 2u) != 0u ? path_paint(s3, frag_px, gradient) : fill;
        float a = saturate(c.a) * cov;
        col = float4(c.rgb * a, a);
    } else if (kind == 2u) {
        uint g = meta.w;
        if (!bake && (flags & 1u) != 0u) {
            int2 atl = int2((int)(g & 65535u), (int)(g >> 16u));
            int2 loc = (int2)floor(frag_px) - (int2)floor(rect.xy);
            int2 sz = (int2)rect.zw;
            float cov = 0.0f;
            if (loc.x >= 0 && loc.y >= 0 && loc.x < sz.x && loc.y < sz.y) {
                int2 tc = clamp(atl + loc, int2(0, 0), int2(1023, 1023));
                cov = glyph_atlas.Load(int3(tc, 0)).r;
            }
            col = premul(fill) * cov;
        } else {
            float4 bb = gc(g);
            float sc = bake ? fill.z : styles[s3 + 1u].x;
            float2 off = bake ? fill.xy : float2(0.5f, 0.5f);
            float2 pen = float2(rect.x + off.x - bb.x * sc, rect.y + off.y + bb.w * sc);
            float cov = glyph_coverage(g, pen, sc, floor(frag_px));
            if (bake) return float4(cov, 0.0f, 0.0f, 1.0f);
            col = premul(fill) * cov;
        }
    } else if (kind == 3u) {
        col = (float4)0.0f;
    } else if (kind == 4u) {
        float2 p = frag_px;
        float4 sbox = styles[s3 + 1u], srad = styles[s3 + 2u];
        float sigma = max(payload, 0.0f);
        bool inset = (flags & 1u) != 0u;
        float outer = inset ? aa(sd_box_r4(input.local_px, hs, styles[s3 + 3u])) : 1.0f;
        float cov = outer > 0.0f ? shadow_erf_box(p - sbox.xy, sbox.zw, srad, sigma) : 0.0f;
        if (inset) cov = outer * (1.0f - cov);
        float a = saturate(fill.a) * cov;
        col = float4(fill.rgb * a, a);
    } else if (kind == 6u) {
        float2 p = frag_px;
        float4 hd = styles[meta.w * 3u], bh = styles[meta.w * 3u + 2u];
        float d = 1e30f;
        uint plates = (uint)hd.z;
        [loop]
        for (uint i = 0u; i < plates; i++) {
            uint q = (meta.w + 1u + i) * 3u;
            float di = sd_box_ex(p - styles[q].xy, styles[q].zw, styles[q + 1u], hd.w);
            d = i == 0u ? di : smin_poly(d, di, hd.y);
        }
        float4 f = premul(path_paint(s3, p, gradient));
        if (hd.x > 0.0f) {
            float4 b = premul(bh.z > 0.5f ? path_paint(((uint)bh.z - 1u) * 3u, p, gradient) : styles[meta.w * 3u + 1u]);
            float a_in = aa(d + bh.x), a_mid = aa(d), a_out = aa(d - bh.y);
            col = f * (a_mid - (a_mid - a_in) * b.a) + b * (a_out - a_in);
        } else {
            col = f * aa(d);
        }
    } else if (kind == 7u) {
        float2 shift = styles[s3 + 2u].zw;
        float2 p = frag_px - shift, lo = floor(frag_px) - shift;
        bool persist = (flags & 4u) != 0u;
        uint n = meta.x >> 16u, first = meta.w;
        if (n == 65535u) { n = (uint)(persist ? records[first * 3u] : styles[first * 3u]).x; first += 1u; }
        float a = 0.0f;
        if (n == 0u) a = 1.0f;
        else if ((flags & 1u) == 0u) {
            [loop]
            for (uint i = 0u; i < n; i++) {
                uint r = (first + i) * 3u;
                float4 e = persist ? records[r] : styles[r];
                float tag = persist ? records[r + 2u].x : styles[r + 2u].x;
                a += tag < 0.5f ? edge_area(e, lo) : e.z * max(min(e.y, lo.y + 1.0f) - max(e.x, lo.y), 0.0f);
            }
            a = (flags & 2u) != 0u ? (1.0f - abs(gl_mod(abs(a), 2.0f) - 1.0f)) : min(abs(a), 1.0f);
        } else {
            [loop]
            for (uint i = 0u; i < n; i++) {
                uint r = (first + i) * 3u;
                float4 v0 = persist ? records[r] : styles[r];
                float4 v1 = persist ? records[r + 1u] : styles[r + 1u];
                float4 v2 = persist ? records[r + 2u] : styles[r + 2u];
                float sd;
                if (v2.x < 2.5f) {
                    float ra = max(v1.x, 0.5f), rb = max(v1.y, 0.5f);
                    sd = sd_capsule(p, v0.xy, v0.zw, ra, rb);
                    float l0 = length(v1.zw);
                    if (l0 > 0.0f) sd = max(sd, dot(p - v0.xy, v1.zw / l0) - (l0 - ra - 1.0f));
                    float l1 = length(v2.zw);
                    if (l1 > 0.0f) sd = max(sd, dot(p - v0.zw, v2.zw / l1) - (l1 - rb - 1.0f));
                } else sd = sd_quad(p, v0, v1);
                a = max(a, saturate(0.5f - sd) * v2.y);
            }
        }
        col = premul(path_paint(s3, frag_px, gradient)) * a;
    } else if (kind == 8u) {
        float2 p = frag_px;
        uint n = meta.x >> 16u, first = meta.w;
        if (n == 65535u) { n = (uint)styles[first].x; first += 1u; }
        n = max(n, 1u);
        if ((flags & 1u) != 0u) {
            float base = styles[s3 + 2u].x;
            float y0 = sample_graph_y(first, n, p.x - 0.5f, rect.x, rect.z);
            float y1 = sample_graph_y(first, n, p.x + 0.5f, rect.x, rect.z);
            float cb = saturate(p.y + 0.5f - base), pos_c = 0.0f, neg_c = 0.0f;
            if ((y0 < base && y1 > base) || (y0 > base && y1 < base)) {
                float tc = (base - y0) / (y1 - y0);
                if (y0 < base) {
                    pos_c = tc * max(trapezoid_cov(p.y, y0, base) - cb, 0.0f);
                    neg_c = (1.0f - tc) * max(cb - trapezoid_cov(p.y, base, y1), 0.0f);
                } else {
                    neg_c = tc * max(cb - trapezoid_cov(p.y, y0, base), 0.0f);
                    pos_c = (1.0f - tc) * max(trapezoid_cov(p.y, base, y1) - cb, 0.0f);
                }
            } else {
                float ca = trapezoid_cov(p.y, y0, y1);
                pos_c = max(ca - cb, 0.0f);
                neg_c = max(cb - ca, 0.0f);
            }
            col = premul(fill) * pos_c + premul(styles[s3 + 1u]) * neg_c;
        } else {
            uint c = min((uint)max(floor((p.x - rect.x) * (float)n / rect.z), 0.0f), n - 1u);
            float4 sp = styles[first + c];
            float t = floor(p.y), cp = saturate(min(sp.y, t + 1.0f) - max(sp.x, t)), cr = saturate(min(sp.w, t + 1.0f) - max(sp.z, t));
            float4 pk = premul(fill) * cp, rm = premul(styles[s3 + 1u]) * cr;
            col = rm + pk * (1.0f - rm.a);
        }
    } else if (kind == 9u) {
        float4 tint = styles[s3], tx = styles[s3 + 1u], io = styles[s3 + 2u];
        float2 p = frag_px, lo = floor(p);
        bool lin = (flags & 1u) != 0u, ext = (flags & 2u) != 0u, has_tm = (flags & 4u) != 0u;
        uint e3 = meta.w * 3u;
        float4 tm = (float4)0.0f;
        if (has_tm) tm = styles[ext ? (e3 + 6u) : e3];
        float4 img_r = ext ? styles[e3] : rect;
        float2 uv;
        if (ext && styles[e3 + 5u].y > 0.5f) {
            float4 ss = styles[e3 + 3u], sd = styles[e3 + 4u];
            uv = float2(slice_axis(p.x - img_r.x, img_r.z, tx.z, ss.x, ss.y, sd.x, sd.y),
                        slice_axis(p.y - img_r.y, img_r.w, tx.w, ss.z, ss.w, sd.z, sd.w));
        } else {
            uv = (p - img_r.xy) * tx.zw / max(img_r.zw, (float2)1e-6f);
        }
        float4 pm;
        if (!lin) {
            pm = premul(img_texel(tx, io, clamp(floor(uv), (float2)0.0f, tx.zw - 1.0f), has_tm, tm));
        } else {
            float2 fc = clamp(uv - 0.5f, (float2)0.0f, max(tx.zw - 1.0f, (float2)0.0f));
            float2 i0 = floor(fc), i1 = min(i0 + 1.0f, tx.zw - 1.0f), f = fc - i0;
            float4 c00 = premul(img_texel(tx, io, i0, has_tm, tm)), c10 = premul(img_texel(tx, io, float2(i1.x, i0.y), has_tm, tm));
            float4 c01 = premul(img_texel(tx, io, float2(i0.x, i1.y), has_tm, tm)), c11 = premul(img_texel(tx, io, i1, has_tm, tm));
            pm = lerp(lerp(c00, c10, f.x), lerp(c01, c11, f.x), f.y);
        }
        pm *= premul(tint);
        float cov;
        if (ext && styles[e3 + 5u].x > 0.5f) {
            float4 cr = styles[e3 + 1u];
            float2 ic = saturate(min(lo + 1.0f, img_r.xy + img_r.zw) - max(lo, img_r.xy));
            cov = ic.x * ic.y * aa(sd_box_ex(p - (cr.xy + cr.zw * 0.5f), cr.zw * 0.5f, styles[e3 + 2u], 2.0f));
        } else {
            float2 vc = saturate(min(lo + 1.0f, rect.xy + rect.zw) - max(lo, rect.xy));
            cov = vc.x * vc.y;
        }
        col = pm * cov;
    }
    if (ldr_flag != 0u && gradient && col.a > 1e-6f) {
        float3 s = saturate(col.rgb / col.a);
        float3 e = sel3(s <= (float3)0.0031308f, s * 12.92f, 1.055f * pow(s, (float3)(1.0f / 2.4f)) - 0.055f);
        e = saturate(e + (frac(52.982918f * frac(dot(floor(frag_px), float2(0.06711056f, 0.00583715f)))) - 0.5f) / 255.0f);
        float3 lin = sel3(e <= (float3)0.04045f, e / 12.92f, pow((e + 0.055f) / 1.055f, (float3)2.4f));
        col = float4(lin * col.a, col.a);
    }
#if HAS_CLIP
    col *= clip_cov;
#endif
    return col;
}
