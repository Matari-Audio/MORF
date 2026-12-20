#include <metal_stdlib>
using namespace metal;

// Vertex-extruded oriented segment quads with caps, bevels, and miter joins (Metal 2.1+, parity with stroke.{vert,frag}).
struct Prim { float4 rect; uint4 meta; };
struct StrokePush { float2 vp; uint prim_idx; uint mode; uint2 origin; uint2 win_origin; };
inline float2 u2f(uint2 v) { return float2(float(v.x), float(v.y)); }
struct StrokeOut {
    float4 pos [[position]];
    float4 v_ab [[flat]];
    float4 v_r_cuta [[flat]];
    float4 v_w_cutb [[flat]];
    float4 v_m01 [[flat]];
    float4 v_m23 [[flat]];
    float4 v_paint [[flat]];
    float4 v_clip [[flat]];
    uint4 v_info [[flat]];
    float4 v_prev_bb [[flat]];
    float4 v_next_bb [[flat]];
    uint v_clip_id [[flat]];
};

constant bool LDR [[function_constant(0)]];
constant bool HAS_CLIP [[function_constant(1)]];
constant bool STROKE_GRAD [[function_constant(2)]];
constant float TAU = 6.28318530717959f;

inline float gl_mod(float a, float b) { return a - b * floor(a / b); }
inline float4 premul(float4 c) { float a = clamp(c.a, 0.0f, 1.0f); return float4(c.rgb * a, a); }
inline float aa(float x) { float t = clamp(0.5f - x, 0.0f, 1.0f); return t * t * (3.0f - 2.0f * t); }

inline float sd_box_ex(float2 p, float2 h, float4 radii, float n) {
    float r = p.x >= 0.0f ? (p.y >= 0.0f ? radii.z : radii.y) : (p.y >= 0.0f ? radii.w : radii.x);
    float2 q = abs(p) - (h - float2(r)), o = max(q, float2(0.0f));
    float inner = min(max(q.x, q.y), 0.0f);
    if (abs(n - 2.0f) <= 1e-4f) return length(o) + inner - r;
    float lp = pow(pow(o.x, n) + pow(o.y, n), 1.0f / n);
    if (lp <= 1e-6f) return inner - r;
    return (lp - r) / max(length(float2(pow(o.x / lp, n - 1.0f), pow(o.y / lp, n - 1.0f))), 1e-4f);
}

inline float edge_area(float4 e, float2 lo) {
    float y0 = clamp(e.y, lo.y, lo.y + 1.0f), y1 = clamp(e.w, lo.y, lo.y + 1.0f), dy = y1 - y0;
    if (dy == 0.0f) return 0.0f;
    float k = (e.z - e.x) / (e.w - e.y);
    float u0 = lo.x + 1.0f - (e.x + (y0 - e.y) * k), u1 = lo.x + 1.0f - (e.x + (y1 - e.y) * k);
    float2 u = float2(u0, u1), g = mix(mix(float2(0.0f), 0.5f * u * u, step(float2(0.0f), u)), u - 0.5f, step(float2(1.0f), u));
    float f = abs(u1 - u0) < 1e-5f ? clamp(0.5f * (u0 + u1), 0.0f, 1.0f) : (g.y - g.x) / (u1 - u0);
    return dy * f;
}

inline float clip_coverage(const device float4* styles, uint raw_id, float2 p) {
    uint cid = raw_id & 0x0fffffffu;
    if (cid == 0u) return 1.0f;
    uint c3 = (cid - 1u) * 3u;
    float4 cl = styles[c3];
    if (p.x < cl.x || p.y < cl.y || p.x >= cl.x + cl.z || p.y >= cl.y + cl.w) return 0.0f;
    float4 hd = styles[c3 + 2u];
    uint cur = hd.x > 0.5f ? cid : uint(hd.y);
    if (cur == 0u) return 1.0f;
    float cov = 1.0f;
    float2 lo = floor(p);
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
            uint ebase = uint(pd.x), ecnt = uint(pd.y);
            float a = 0.0f;
            for (uint i = 0u; i < ecnt; i++) {
                a += edge_area(styles[ebase + i], lo);
            }
            cov *= pd.z > 0.5f ? (1.0f - abs(gl_mod(abs(a), 2.0f) - 1.0f)) : min(abs(a), 1.0f);
        }
        if (cov <= 0.0f) return 0.0f;
        cur = uint(nhd.y);
    }
    return cov;
}

inline float4 rec_load(const device float4* styles, const device float4* records, bool persist, uint idx) {
    return persist ? records[idx] : styles[idx];
}

inline float3 load_pt(const device float4* styles, const device float4* records, bool persist, float2 shift, uint base, float width, uint k) {
    if (width >= 0.0f) {
        float4 v = rec_load(styles, records, persist, base + 1u + (k >> 1u));
        float2 p = (k & 1u) == 0u ? v.xy : v.zw;
        return float3(p + shift, width * 0.5f);
    }
    float4 v = rec_load(styles, records, persist, base + 1u + k);
    return float3(v.xy + shift, v.z);
}

inline float2 safe_norm(float2 v) { float l = length(v); return l > 1e-6f ? v / l : float2(0.0f); }
inline float2 encode_cut(float2 n, float offset, float r) { return n * max(offset + max(r, 0.5f) + 1.0f, 1e-3f); }

inline void eval_join(float2 p_prev, float2 p_cur, float2 p_next, float h, uint join, float miter_limit,
                      thread bool& has_miter, thread float2& qa, thread float2& qt, thread float2& qb, thread float2& cut) {
    has_miter = false; qa = float2(0.0f); qt = float2(0.0f); qb = float2(0.0f); cut = float2(0.0f);
    if (join == 1u) return;
    float2 t0 = safe_norm(p_cur - p_prev), t1 = safe_norm(p_next - p_cur);
    float2 n0 = float2(-t0.y, t0.x), n1 = float2(-t1.y, t1.x);
    float d = dot(n0, t1);
    float2 m0, m1;
    if (d < -1e-6f) { m0 = n0; m1 = n1; }
    else if (d > 1e-6f) { m0 = -n0; m1 = -n1; }
    else return;
    float denom = 1.0f + dot(m0, m1);
    if (join == 0u && denom > 1e-6f && sqrt(2.0f / denom) <= miter_limit) {
        has_miter = true; qa = p_cur + m0 * h; qb = p_cur + m1 * h; qt = p_cur + (m0 + m1) * (h / denom);
    } else {
        float2 bis = m0 + m1;
        cut = dot(bis, bis) > 1e-12f ? normalize(bis) : t0;
    }
}

inline float4 seg_aabb(const device float4* styles, const device float4* records, bool persist, float2 shift, uint base, float width, float miter_limit, uint n_pts, uint segs, bool closed, uint cap, uint join, uint k) {
    uint i1 = (k + 1u) < n_pts ? (k + 1u) : 0u;
    float3 p0r = load_pt(styles, records, persist, shift, base, width, k), p1r = load_pt(styles, records, persist, shift, base, width, i1);
    float2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    if (!closed && k == 0u && cap == 2u) a = a + safe_norm(a - b) * ra;
    if (!closed && k == segs - 1u && cap == 2u) b = b + safe_norm(b - a) * rb;
    float r = max(max(ra, rb), 0.5f) + 1.0f;
    float4 bb = float4(min(a, b) - float2(r), max(a, b) + float2(r));
    if (width >= 0.0f && join == 0u && (closed || k > 0u)) {
        uint ip = k > 0u ? (k - 1u) : (n_pts - 1u);
        float2 pp = load_pt(styles, records, persist, shift, base, width, ip).xy;
        bool hm; float2 qa, qt, qb, cut;
        eval_join(pp, p0r.xy, p1r.xy, width * 0.5f, join, miter_limit, hm, qa, qt, qb, cut);
        if (hm) { bb = float4(min(bb.xy, qt - float2(1.0f)), max(bb.zw, qt + float2(1.0f))); }
    }
    return bb;
}

vertex StrokeOut stroke_vs(uint v [[vertex_id]], uint inst [[instance_id]],
    const device Prim* prims [[buffer(0)]], const device float4* styles [[buffer(1)]],
    constant StrokePush& pc [[buffer(2)]], const device float4* records [[buffer(3)]]) {
    uint p_id = pc.prim_idx, i = inst;
    if (pc.mode == 3u) {
        float4 entry = styles[pc.prim_idx + (inst >> 1u)];
        float2 ps = (inst & 1u) == 0u ? entry.xy : entry.zw;
        p_id = uint(ps.x); i = uint(ps.y);
    }
    Prim prim = prims[p_id];
    uint s3 = prim.meta.y * 3u, flags = (prim.meta.x >> 8u) & 255u, base = prim.meta.w;
    bool is_grad = styles[s3 + 2u].x >= 0.5f;
    StrokeOut o;
    o.v_paint = styles[s3];
    uint cid = prim.meta.z & 0x0fffffffu;
    o.v_clip = cid != 0u ? float4(styles[(cid - 1u) * 3u].xy, styles[(cid - 1u) * 3u].xy + styles[(cid - 1u) * 3u].zw) : float4(-1e30f, -1e30f, 1e30f, 1e30f);
    o.v_info = uint4(i, base, s3, (is_grad ? 0x80000000u : 0u) | flags);
    o.v_clip_id = prim.meta.z;
    o.v_ab = float4(0.0f); o.v_r_cuta = float4(0.0f); o.v_w_cutb = float4(0.0f); o.v_m01 = float4(0.0f); o.v_m23 = float4(0.0f);
    o.v_prev_bb = float4(1e30f, 1e30f, -1e30f, -1e30f); o.v_next_bb = float4(1e30f, 1e30f, -1e30f, -1e30f);
    float2 corner = float2(float((26u >> v) & 1u), float((52u >> v) & 1u));
    if (pc.mode == 2u) {
        float2 lo = u2f(pc.win_origin), hi = ceil(prim.rect.xy + prim.rect.zw);
        float2 px = mix(lo, hi, corner) - u2f(pc.origin);
        o.v_m01 = float4(lo, 0.0f, 0.0f);
        o.pos = float4(px.x * 2.0f / pc.vp.x - 1.0f, 1.0f - px.y * 2.0f / pc.vp.y, 0.0f, 1.0f);
        return o;
    }
    bool persist = (flags & 64u) != 0u;
    float2 shift = styles[s3 + 2u].zw;
    float4 hd = rec_load(styles, records, persist, base);
    float miter_limit = hd.x, width = hd.y;
    uint n_pts = uint(hd.z), segs = uint(hd.w);
    bool closed = (flags & 2u) != 0u;
    uint cap = (flags >> 2u) & 3u, join = (flags >> 4u) & 3u;
    uint i1 = (i + 1u) < n_pts ? (i + 1u) : 0u;
    float3 p0r = load_pt(styles, records, persist, shift, base, width, i), p1r = load_pt(styles, records, persist, shift, base, width, i1);
    float2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    float weight = width >= 0.0f ? min(width, 1.0f) : min(ra + rb, 1.0f);
    float2 cut_a = float2(0.0f), cut_b = float2(0.0f);
    if (!closed && i == 0u && cap != 1u) { float2 t = safe_norm(a - b); if (cap == 2u) a = a + t * ra; cut_a = encode_cut(t, 0.0f, ra); }
    if (!closed && i == segs - 1u && cap != 1u) { float2 t = safe_norm(b - a); if (cap == 2u) b = b + t * rb; cut_b = encode_cut(t, 0.0f, rb); }
    bool has_miter_a = false;
    float2 qa = float2(0.0f), qt = float2(0.0f), qb = float2(0.0f);
    if (width >= 0.0f && join != 1u) {
        float2 seg_t = safe_norm(b - a);
        float r_eff = max(width * 0.5f, 0.5f);
        if (closed || i > 0u) {
            uint ip = i > 0u ? (i - 1u) : (n_pts - 1u);
            float2 c; eval_join(load_pt(styles, records, persist, shift, base, width, ip).xy, p0r.xy, p1r.xy, width * 0.5f, join, miter_limit, has_miter_a, qa, qt, qb, c);
            if (!has_miter_a && dot(c, c) > 0.0f) cut_a = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), ra);
        }
        if (closed || i + 1u < segs) {
            uint in2 = (i1 + 1u) < n_pts ? (i1 + 1u) : 0u;
            bool hm_b; float2 qab, qtb, qbb, c;
            eval_join(p0r.xy, p1r.xy, load_pt(styles, records, persist, shift, base, width, in2).xy, width * 0.5f, join, miter_limit, hm_b, qab, qtb, qbb, c);
            if (!hm_b && dot(c, c) > 0.0f) cut_b = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), rb);
        }
    }
    if (!closed && cap != 1u && segs > 1u) {
        float2 ab_c = b - a;
        float seg_len = length(ab_c);
        if (seg_len > 1e-6f) {
            if (i > 0u) {
                float3 s0 = load_pt(styles, records, persist, shift, base, width, 0u);
                float ra_eff = max(ra, 0.5f);
                float2 ds = a - s0.xy;
                if (dot(ds, ds) < 4.0f * ra_eff * ra_eff) {
                    float3 s1 = load_pt(styles, records, persist, shift, base, width, 1u);
                    float2 ts = safe_norm(s0.xy - s1.xy);
                    if (dot(ab_c, ts) < -1e-4f * seg_len) {
                        float2 ps = cap == 2u ? s0.xy + ts * s0.z : s0.xy;
                        float d = dot(ps - a, ts);
                        if (d >= -ra_eff && d < ra_eff) cut_a = encode_cut(ts, d, ra);
                    }
                }
            }
            if (i + 1u < segs) {
                float3 e0 = load_pt(styles, records, persist, shift, base, width, n_pts - 1u);
                float rb_eff = max(rb, 0.5f);
                float2 de = b - e0.xy;
                if (dot(de, de) < 4.0f * rb_eff * rb_eff) {
                    float3 e1 = load_pt(styles, records, persist, shift, base, width, n_pts - 2u);
                    float2 te = safe_norm(e0.xy - e1.xy);
                    if (dot(ab_c, te) > 1e-4f * seg_len) {
                        float2 pe = cap == 2u ? e0.xy + te * e0.z : e0.xy;
                        float d = dot(pe - b, te);
                        if (d >= -rb_eff && d < rb_eff) cut_b = encode_cut(te, d, rb);
                    }
                }
            }
        }
    }
    float2 ab = b - a;
    float len = length(ab);
    float2 dir = len > 1e-6f ? ab / len : float2(1.0f, 0.0f), nrm = float2(-dir.y, dir.x);
    float ea = max(ra, 0.5f) + 1.0f, eb = max(rb, 0.5f) + 1.0f, rm = max(ea, eb);
    float u_lo = -ea, u_hi = len + eb, v_lo = -rm, v_hi = rm;
    if (has_miter_a) {
        float2 dt = qt - a; float tu = dot(dt, dir), tv = dot(dt, nrm);
        u_lo = min(u_lo, tu - 1.0f); u_hi = max(u_hi, tu + 1.0f); v_lo = min(v_lo, tv - 1.0f); v_hi = max(v_hi, tv + 1.0f);
    }
    float2 px = a + dir * mix(u_lo, u_hi, corner.x) + nrm * mix(v_lo, v_hi, corner.y);
    float2 out_px = px - (pc.mode == 1u ? u2f(pc.win_origin) : u2f(pc.origin));
    o.pos = float4(out_px.x * 2.0f / pc.vp.x - 1.0f, 1.0f - out_px.y * 2.0f / pc.vp.y, 0.0f, 1.0f);
    o.v_ab = float4(a, b); o.v_r_cuta = float4(ra, rb, cut_a); o.v_w_cutb = float4(weight, has_miter_a ? 1.0f : 0.0f, cut_b);
    o.v_m01 = float4(p0r.xy, qa); o.v_m23 = float4(qt, qb);
    if (pc.mode == 1u) o.v_clip = float4(u2f(pc.win_origin), 0.0f, 0.0f);
    if (pc.mode == 0u || pc.mode == 3u) {
        if (closed || i > 0u) o.v_prev_bb = seg_aabb(styles, records, persist, shift, base, width, miter_limit, n_pts, segs, closed, cap, join, i > 0u ? (i - 1u) : (segs - 1u));
        if (closed || i + 1u < segs) o.v_next_bb = seg_aabb(styles, records, persist, shift, base, width, miter_limit, n_pts, segs, closed, cap, join, (i + 1u) < segs ? (i + 1u) : 0u);
    }
    return o;
}

inline float sd_capsule(float2 p, float2 a, float2 b, float ra, float rb) {
    p = p - a; b = b - a;
    float h = dot(b, b), d = ra - rb;
    if (h <= d * d + 1e-9f) return min(length(p) - ra, length(p - b) - rb);
    float2 q = float2(abs(p.x * b.y - p.y * b.x), dot(p, b)) / h, c = float2(sqrt(h - d * d), d);
    float k = c.x * q.y - c.y * q.x;
    if (k < 0.0f) return sqrt(h * dot(q, q)) - ra;
    if (k > c.x) return sqrt(h * (dot(q, q) + 1.0f - 2.0f * q.y)) - rb;
    return dot(c, q) - ra;
}

inline float sd_quad(float2 p, float4 v01, float4 v23) {
    float2 v[4] = { v01.xy, v01.zw, v23.xy, v23.zw };
    float d = 1e30f, s = 1.0f;
    for (int i = 0; i < 4; i++) {
        float2 vi = v[i], vj = v[(i + 3) % 4], e = vj - vi, w = p - vi;
        float2 b = w - e * clamp(dot(w, e) / max(dot(e, e), 1e-12f), 0.0f, 1.0f);
        d = min(d, dot(b, b));
        bool3 c = bool3(p.y >= vi.y, p.y < vj.y, e.x * w.y > e.y * w.x);
        if (all(c) || !any(c)) s = -s;
    }
    return s * sqrt(d);
}

inline float cut_capsule_sd(float2 p, float2 a, float2 b, float ra_in, float rb_in, float2 cut_a, float2 cut_b) {
    float ra = max(ra_in, 0.5f), rb = max(rb_in, 0.5f);
    float sd = sd_capsule(p, a, b, ra, rb);
    float l0 = length(cut_a);
    if (l0 > 0.0f) sd = max(sd, dot(p - a, cut_a / l0) - (l0 - ra - 1.0f));
    float l1 = length(cut_b);
    if (l1 > 0.0f) sd = max(sd, dot(p - b, cut_b / l1) - (l1 - rb - 1.0f));
    return sd;
}

inline float2 eval_seg(const device float4* styles, const device float4* records, float2 p, uint base, uint flags, float2 shift, uint k) {
    bool persist = (flags & 64u) != 0u;
    float4 hd = rec_load(styles, records, persist, base);
    float miter_limit = hd.x, width = hd.y;
    uint n_pts = uint(hd.z), segs = uint(hd.w);
    bool closed = (flags & 2u) != 0u;
    uint cap = (flags >> 2u) & 3u, join = (flags >> 4u) & 3u;
    uint i1 = (k + 1u) < n_pts ? (k + 1u) : 0u;
    float3 p0r = load_pt(styles, records, persist, shift, base, width, k), p1r = load_pt(styles, records, persist, shift, base, width, i1);
    float2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z, weight = width >= 0.0f ? min(width, 1.0f) : min(ra + rb, 1.0f);
    float2 cut_a = float2(0.0f), cut_b = float2(0.0f);
    if (!closed && k == 0u && cap != 1u) { float2 t = safe_norm(a - b); if (cap == 2u) a = a + t * ra; cut_a = encode_cut(t, 0.0f, ra); }
    if (!closed && k == segs - 1u && cap != 1u) { float2 t = safe_norm(b - a); if (cap == 2u) b = b + t * rb; cut_b = encode_cut(t, 0.0f, rb); }
    bool has_miter_a = false; float2 qa = float2(0.0f), qt = float2(0.0f), qb = float2(0.0f);
    if (width >= 0.0f && join != 1u) {
        float2 seg_t = safe_norm(b - a);
        float r_eff = max(width * 0.5f, 0.5f);
        if (closed || k > 0u) {
            uint ip = k > 0u ? (k - 1u) : (n_pts - 1u); float2 c;
            eval_join(load_pt(styles, records, persist, shift, base, width, ip).xy, p0r.xy, p1r.xy, width * 0.5f, join, miter_limit, has_miter_a, qa, qt, qb, c);
            if (!has_miter_a && dot(c, c) > 0.0f) cut_a = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), ra);
        }
        if (closed || k + 1u < segs) {
            uint in2 = (i1 + 1u) < n_pts ? (i1 + 1u) : 0u; bool hm_b; float2 qab, qtb, qbb, c;
            eval_join(p0r.xy, p1r.xy, load_pt(styles, records, persist, shift, base, width, in2).xy, width * 0.5f, join, miter_limit, hm_b, qab, qtb, qbb, c);
            if (!hm_b && dot(c, c) > 0.0f) cut_b = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), rb);
        }
    }
    if (!closed && cap != 1u && segs > 1u) {
        float2 ab = b - a;
        float seg_len = length(ab);
        if (seg_len > 1e-6f) {
            if (k > 0u) {
                float3 s0 = load_pt(styles, records, persist, shift, base, width, 0u);
                float ra_eff = max(ra, 0.5f);
                float2 ds = a - s0.xy;
                if (dot(ds, ds) < 4.0f * ra_eff * ra_eff) {
                    float3 s1 = load_pt(styles, records, persist, shift, base, width, 1u);
                    float2 ts = safe_norm(s0.xy - s1.xy);
                    if (dot(ab, ts) < -1e-4f * seg_len) {
                        float2 ps = cap == 2u ? s0.xy + ts * s0.z : s0.xy;
                        float d = dot(ps - a, ts);
                        if (d >= -ra_eff && d < ra_eff) cut_a = encode_cut(ts, d, ra);
                    }
                }
            }
            if (k + 1u < segs) {
                float3 e0 = load_pt(styles, records, persist, shift, base, width, n_pts - 1u);
                float rb_eff = max(rb, 0.5f);
                float2 de = b - e0.xy;
                if (dot(de, de) < 4.0f * rb_eff * rb_eff) {
                    float3 e1 = load_pt(styles, records, persist, shift, base, width, n_pts - 2u);
                    float2 te = safe_norm(e0.xy - e1.xy);
                    if (dot(ab, te) > 1e-4f * seg_len) {
                        float2 pe = cap == 2u ? e0.xy + te * e0.z : e0.xy;
                        float d = dot(pe - b, te);
                        if (d >= -rb_eff && d < rb_eff) cut_b = encode_cut(te, d, rb);
                    }
                }
            }
        }
    }
    float sd = cut_capsule_sd(p, a, b, ra, rb, cut_a, cut_b);
    if (has_miter_a) sd = min(sd, sd_quad(p, float4(p0r.xy, qa), float4(qt, qb)));
    return float2(clamp(0.5f - sd, 0.0f, 1.0f) * weight, sd);
}

inline bool other_beats(float2 own, uint own_idx, float2 other, uint other_idx) {
    if (other.x != own.x) return other.x > own.x;
    if (other.y != own.y) return other.y < own.y;
    return other_idx < own_idx;
}

inline float apply_spread(float t, uint spread) {
    if (spread == 1u) return t - floor(t);
    if (spread == 2u) { float m = gl_mod(t, 2.0f); return m > 1.0f ? 2.0f - m : m; }
    return clamp(t, 0.0f, 1.0f);
}

inline float4 shade_paint(const device float4* styles, texture2d<float> color_ramp, sampler samp, float4 v_paint, uint4 v_info, float2 p, float cov) {
    float4 raw = v_paint;
    bool is_grad = false;
    if (STROKE_GRAD) {
        is_grad = (v_info.w & 0x80000000u) != 0u;
        if (is_grad) {
            uint s3 = v_info.z;
            float4 aux = styles[s3 + 2u], g = styles[s3 + 1u];
            uint code = uint(aux.x + 0.5f), kind = code & 7u, spread = code >> 3u;
            float t = 0.0f;
            bool valid = true;
            if (kind == 1u) {
                float2 d = g.zw - g.xy; float l = dot(d, d);
                t = l <= 1e-12f ? 0.0f : apply_spread(dot(p - g.xy, d) / l, spread);
            } else if (kind == 2u) {
                t = g.z <= 1e-12f ? 1.0f : apply_spread(length(p - g.xy) / g.z, spread);
            } else if (kind == 3u) {
                float2 d = p - g.xy;
                float a = gl_mod(atan2(d.y, d.x) - g.z, TAU);
                float sw = g.w == 0.0f ? TAU : g.w;
                float raw_t = abs(sw) <= 1e-6f ? 0.0f : (sw > 0.0f ? a / sw : (TAU - a) / (-sw));
                t = apply_spread(raw_t, spread);
            } else {
                float4 f = styles[s3 + 3u];
                float2 dp = p - f.xy, dc = g.xy - f.xy;
                float r0 = max(f.z, 0.0f), dr = max(g.z, 0.0f) - r0;
                float A = dot(dc, dc) - dr * dr, B = dot(dp, dc) + r0 * dr, C = dot(dp, dp) - r0 * r0;
                if (abs(A) <= 1e-6f) {
                    if (abs(B) <= 1e-12f) {
                        if (dr == 0.0f && dot(dc, dc) <= 1e-12f) t = 1.0f; else valid = false;
                    } else {
                        t = C / (2.0f * B);
                        if (r0 + t * dr < 0.0f) valid = false;
                    }
                } else {
                    float disc = B * B - A * C;
                    if (disc < 0.0f) valid = false;
                    else {
                        float s = sqrt(disc);
                        float t1 = (B + s) / A, t2 = (B - s) / A;
                        float t_hi = max(t1, t2), t_lo = min(t1, t2);
                        if (r0 + t_hi * dr >= 0.0f) t = t_hi;
                        else if (r0 + t_lo * dr >= 0.0f) t = t_lo;
                        else valid = false;
                    }
                }
                if (valid) t = apply_spread(t, spread);
            }
            raw = valid ? color_ramp.sample(samp, float2((t * 255.0f + 0.5f) / 256.0f, (aux.y + 0.5f) / 256.0f), level(0.0f)) : float4(0.0f);
        }
    }
    float4 col = premul(raw) * cov;
    if (STROKE_GRAD) {
        if (LDR && is_grad && col.a > 1e-6f) {
            float3 s = clamp(col.rgb / col.a, float3(0.0f), float3(1.0f));
            float3 e = select(1.055f * pow(s, float3(1.0f / 2.4f)) - 0.055f, s * 12.92f, s <= float3(0.0031308f));
            float ign = dot(floor(p), float2(0.06711056f, 0.00583715f)); ign = ign - floor(ign);
            float d = 52.982918f * ign; d = d - floor(d);
            e = clamp(e + float3((d - 0.5f) / 255.0f), float3(0.0f), float3(1.0f));
            col = float4(select(pow((e + 0.055f) / 1.055f, float3(2.4f)), e / 12.92f, e <= float3(0.04045f)) * col.a, col.a);
        }
    }
    return col;
}

fragment float4 stroke_fs(StrokeOut in [[stage_in]],
    const device float4* styles [[buffer(1)]], constant StrokePush& pc [[buffer(2)]],
    const device float4* records [[buffer(3)]],
    texture2d<float> color_ramp [[texture(1)]], texture2d<float> backdrop [[texture(2)]], sampler samp [[sampler(0)]]) {
    if (pc.mode == 1u) {
        float2 dp = in.pos.xy + in.v_clip.xy;
        float sd = cut_capsule_sd(dp, in.v_ab.xy, in.v_ab.zw, in.v_r_cuta.x, in.v_r_cuta.y, in.v_r_cuta.zw, in.v_w_cutb.zw);
        if (in.v_w_cutb.y > 0.5f) sd = min(sd, sd_quad(dp, in.v_m01, in.v_m23));
        return float4(clamp(0.5f - sd, 0.0f, 1.0f) * in.v_w_cutb.x, 0.0f, 0.0f, 0.0f);
    }
    float2 p = in.pos.xy + u2f(pc.origin);
    float cc = 1.0f;
    if (HAS_CLIP) {
        cc = clip_coverage(styles, in.v_clip_id, p);
        if (cc <= 0.0f) discard_fragment();
    }
    float cov;
    if (pc.mode == 2u) {
        int2 tc = int2(floor(p)) - int2(in.v_m01.xy);
        cov = backdrop.read(uint2(uint(tc.x), uint(tc.y)), 0).x;
    } else {
        float sd = cut_capsule_sd(p, in.v_ab.xy, in.v_ab.zw, in.v_r_cuta.x, in.v_r_cuta.y, in.v_r_cuta.zw, in.v_w_cutb.zw);
        if (in.v_w_cutb.y > 0.5f) sd = min(sd, sd_quad(p, in.v_m01, in.v_m23));
        cov = clamp(0.5f - sd, 0.0f, 1.0f) * in.v_w_cutb.x;
        if (cov <= 0.0f) return float4(0.0f);
        bool in_prev = p.x >= in.v_prev_bb.x && p.y >= in.v_prev_bb.y && p.x <= in.v_prev_bb.z && p.y <= in.v_prev_bb.w;
        bool in_next = p.x >= in.v_next_bb.x && p.y >= in.v_next_bb.y && p.x <= in.v_next_bb.z && p.y <= in.v_next_bb.w;
        if (in_prev || in_next) {
            uint seg_idx = in.v_info.x, base = in.v_info.y, flags = in.v_info.w & 255u;
            bool persist = (flags & 64u) != 0u;
            float2 shift = styles[in.v_info.z + 2u].zw;
            uint segs = uint(rec_load(styles, records, persist, base).w);
            // Single `eval_seg` call site: side = -1 evaluates `own` through the exact same path as neighbors
            // so 1-ULP vertex-vs-fragment rounding differences can never cause both sides of a join to yield.
            float2 own = float2(0.0f);
            for (int side = -1; side < 2; side++) {
                if (side == 0 && !in_prev) continue;
                if (side == 1 && !in_next) continue;
                uint idx = side < 0 ? seg_idx
                    : side == 0 ? (seg_idx > 0u ? (seg_idx - 1u) : (segs - 1u))
                    : ((seg_idx + 1u) < segs ? (seg_idx + 1u) : 0u);
                float2 ev = eval_seg(styles, records, p, base, flags, shift, idx);
                if (side < 0) {
                    own = ev;
                    cov = own.x;
                    if (cov <= 0.0f) return float4(0.0f);
                } else if (other_beats(own, seg_idx, ev, idx)) {
                    return float4(0.0f);
                }
            }
        }
    }
    return cov > 0.0f ? shade_paint(styles, color_ramp, samp, in.v_paint, in.v_info, p, HAS_CLIP ? cov * cc : cov) : float4(0.0f);
}
