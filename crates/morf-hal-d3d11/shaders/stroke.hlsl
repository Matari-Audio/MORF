// Vertex-extruded oriented segment quads with caps, bevels, and miter joins (HLSL SM 5.0, vs_5_0 / ps_5_0).
#ifndef HAS_CLIP
#define HAS_CLIP 1
#endif
#ifndef STROKE_GRAD
#define STROKE_GRAD 1
#endif
struct Prim { float4 rect; uint4 meta; };
// mode_ldr packs `mode` in bits 0..8 and `ldr_flag` in bit 31 so StrokePush stays 32 B.
cbuffer StrokePush : register(b0) { float2 vp; uint prim_idx; uint mode_ldr; uint2 origin; uint2 win_origin; };
StructuredBuffer<Prim> prims : register(t0);
StructuredBuffer<float4> styles : register(t1);
Texture2D<float4> color_ramp : register(t3);
Texture2D<float4> backdrop : register(t4);
StructuredBuffer<float4> records : register(t6);
SamplerState samp : register(s0);

struct StrokeOut {
    float4 pos : SV_POSITION;
    nointerpolation float4 v_ab : TEXCOORD0;
    nointerpolation float4 v_r_cuta : TEXCOORD1;
    nointerpolation float4 v_w_cutb : TEXCOORD2;
    nointerpolation float4 v_m01 : TEXCOORD3;
    nointerpolation float4 v_m23 : TEXCOORD4;
    nointerpolation float4 v_paint : TEXCOORD5;
    nointerpolation float4 v_clip : TEXCOORD6;
    nointerpolation uint4 v_info : TEXCOORD7;
    nointerpolation float4 v_prev_bb : TEXCOORD8;
    nointerpolation float4 v_next_bb : TEXCOORD9;
    nointerpolation uint v_clip_id : TEXCOORD10;
};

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

float4 rec_load(bool persist, uint idx) {
    return persist ? records[idx] : styles[idx];
}

float3 load_pt(bool persist, float2 shift, uint base, float width, uint k) {
    if (width >= 0.0f) {
        float4 v = rec_load(persist, base + 1u + (k >> 1u));
        float2 p = (k & 1u) == 0u ? v.xy : v.zw;
        return float3(p + shift, width * 0.5f);
    }
    float4 v = rec_load(persist, base + 1u + k);
    return float3(v.xy + shift, v.z);
}

float4 seg_aabb(bool persist, float2 shift, uint base, float width, float miter_limit, uint n_pts, uint segs, bool closed, uint cap, uint join, uint k) {
    uint i1 = (k + 1u) < n_pts ? (k + 1u) : 0u;
    float3 p0r = load_pt(persist, shift, base, width, k), p1r = load_pt(persist, shift, base, width, i1);
    float2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    if (!closed && k == 0u && cap == 2u) a = a + safe_norm(a - b) * ra;
    if (!closed && k == segs - 1u && cap == 2u) b = b + safe_norm(b - a) * rb;
    float r = max(max(ra, rb), 0.5f) + 1.0f;
    float4 bb = float4(min(a, b) - float2(r, r), max(a, b) + float2(r, r));
    if (width >= 0.0f && join == 0u && (closed || k > 0u)) {
        uint ip = k > 0u ? (k - 1u) : (n_pts - 1u);
        float2 pp = load_pt(persist, shift, base, width, ip).xy;
        bool hm; float2 qa, qt, qb, cut;
        eval_join(pp, p0r.xy, p1r.xy, width * 0.5f, join, miter_limit, hm, qa, qt, qb, cut);
        if (hm) { bb = float4(min(bb.xy, qt - (float2)1.0f), max(bb.zw, qt + (float2)1.0f)); }
    }
    return bb;
}

StrokeOut StrokeVS(uint v : SV_VertexID, uint inst : SV_InstanceID) {
    uint mode = mode_ldr & 0xffu;
    uint p_id = prim_idx, i = inst;
    if (mode == 3u) {
        float4 entry = styles[prim_idx + (inst >> 1u)];
        float2 ps = (inst & 1u) == 0u ? entry.xy : entry.zw;
        p_id = (uint)ps.x; i = (uint)ps.y;
    }
    Prim prim = prims[p_id];
    uint s3 = prim.meta.y * 3u, flags = (prim.meta.x >> 8u) & 255u, base = prim.meta.w;
    bool is_grad = styles[s3 + 2u].x >= 0.5f;
    StrokeOut o;
    o.v_paint = styles[s3];
    uint cid = prim.meta.z & 0x0fffffffu;
    if (cid != 0u) {
        float4 cl = styles[(cid - 1u) * 3u];
        o.v_clip = float4(cl.xy, cl.xy + cl.zw);
    } else {
        o.v_clip = float4(-1e30f, -1e30f, 1e30f, 1e30f);
    }
    o.v_info = uint4(i, base, s3, (is_grad ? 0x80000000u : 0u) | flags);
    o.v_clip_id = prim.meta.z;
    o.v_ab = (float4)0.0f; o.v_r_cuta = (float4)0.0f; o.v_w_cutb = (float4)0.0f; o.v_m01 = (float4)0.0f; o.v_m23 = (float4)0.0f;
    o.v_prev_bb = float4(1e30f, 1e30f, -1e30f, -1e30f); o.v_next_bb = float4(1e30f, 1e30f, -1e30f, -1e30f);
    float2 corner = float2((float)((26u >> v) & 1u), (float)((52u >> v) & 1u));
    if (mode == 2u) {
        float2 lo = float2(win_origin), hi = ceil(prim.rect.xy + prim.rect.zw);
        float2 px = lerp(lo, hi, corner) - float2(origin);
        o.v_m01 = float4(lo, 0.0f, 0.0f);
        o.pos = float4(px.x * 2.0f / vp.x - 1.0f, 1.0f - px.y * 2.0f / vp.y, 0.0f, 1.0f);
        return o;
    }
    bool persist = (flags & 64u) != 0u;
    float2 shift = styles[s3 + 2u].zw;
    float4 hd = rec_load(persist, base);
    float miter_limit = hd.x, width = hd.y;
    uint n_pts = (uint)hd.z, segs = (uint)hd.w;
    bool closed = (flags & 2u) != 0u;
    uint cap = (flags >> 2u) & 3u, join = (flags >> 4u) & 3u;
    uint i1 = (i + 1u) < n_pts ? (i + 1u) : 0u;
    float3 p0r = load_pt(persist, shift, base, width, i), p1r = load_pt(persist, shift, base, width, i1);
    float2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    float weight = width >= 0.0f ? min(width, 1.0f) : min(ra + rb, 1.0f);
    float2 cut_a = (float2)0.0f, cut_b = (float2)0.0f;
    if (!closed && i == 0u && cap != 1u) { float2 t = safe_norm(a - b); if (cap == 2u) a = a + t * ra; cut_a = encode_cut(t, 0.0f, ra); }
    if (!closed && i == segs - 1u && cap != 1u) { float2 t = safe_norm(b - a); if (cap == 2u) b = b + t * rb; cut_b = encode_cut(t, 0.0f, rb); }
    bool has_miter_a = false;
    float2 qa = (float2)0.0f, qt = (float2)0.0f, qb = (float2)0.0f;
    if (width >= 0.0f && join != 1u) {
        float2 seg_t = safe_norm(b - a);
        float r_eff = max(width * 0.5f, 0.5f);
        if (closed || i > 0u) {
            uint ip = i > 0u ? (i - 1u) : (n_pts - 1u);
            float2 c; eval_join(load_pt(persist, shift, base, width, ip).xy, p0r.xy, p1r.xy, width * 0.5f, join, miter_limit, has_miter_a, qa, qt, qb, c);
            if (!has_miter_a && dot(c, c) > 0.0f) cut_a = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), ra);
        }
        if (closed || i + 1u < segs) {
            uint in2 = (i1 + 1u) < n_pts ? (i1 + 1u) : 0u;
            bool hm_b; float2 qab, qtb, qbb, c;
            eval_join(p0r.xy, p1r.xy, load_pt(persist, shift, base, width, in2).xy, width * 0.5f, join, miter_limit, hm_b, qab, qtb, qbb, c);
            if (!hm_b && dot(c, c) > 0.0f) cut_b = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), rb);
        }
    }
    if (!closed && cap != 1u && segs > 1u) {
        float2 ab_c = b - a;
        float seg_len = length(ab_c);
        if (seg_len > 1e-6f) {
            if (i > 0u) {
                float3 s0 = load_pt(persist, shift, base, width, 0u);
                float ra_eff = max(ra, 0.5f);
                float2 ds = a - s0.xy;
                if (dot(ds, ds) < 4.0f * ra_eff * ra_eff) {
                    float3 s1 = load_pt(persist, shift, base, width, 1u);
                    float2 ts = safe_norm(s0.xy - s1.xy);
                    if (dot(ab_c, ts) < -1e-4f * seg_len) {
                        float2 ps = cap == 2u ? s0.xy + ts * s0.z : s0.xy;
                        float d = dot(ps - a, ts);
                        if (d >= -ra_eff && d < ra_eff) cut_a = encode_cut(ts, d, ra);
                    }
                }
            }
            if (i + 1u < segs) {
                float3 e0 = load_pt(persist, shift, base, width, n_pts - 1u);
                float rb_eff = max(rb, 0.5f);
                float2 de = b - e0.xy;
                if (dot(de, de) < 4.0f * rb_eff * rb_eff) {
                    float3 e1 = load_pt(persist, shift, base, width, n_pts - 2u);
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
    float2 px = a + dir * lerp(u_lo, u_hi, corner.x) + nrm * lerp(v_lo, v_hi, corner.y);
    float2 out_px = px - (mode == 1u ? float2(win_origin) : float2(origin));
    o.pos = float4(out_px.x * 2.0f / vp.x - 1.0f, 1.0f - out_px.y * 2.0f / vp.y, 0.0f, 1.0f);
    o.v_ab = float4(a, b); o.v_r_cuta = float4(ra, rb, cut_a); o.v_w_cutb = float4(weight, has_miter_a ? 1.0f : 0.0f, cut_b);
    o.v_m01 = float4(p0r.xy, qa); o.v_m23 = float4(qt, qb);
    if (mode == 1u) o.v_clip = float4(float2(win_origin), 0.0f, 0.0f);
    if (mode == 0u || mode == 3u) {
        if (closed || i > 0u) o.v_prev_bb = seg_aabb(persist, shift, base, width, miter_limit, n_pts, segs, closed, cap, join, i > 0u ? (i - 1u) : (segs - 1u));
        if (closed || i + 1u < segs) o.v_next_bb = seg_aabb(persist, shift, base, width, miter_limit, n_pts, segs, closed, cap, join, (i + 1u) < segs ? (i + 1u) : 0u);
    }
    return o;
}

float2 eval_seg(float2 p, uint base, uint flags, float2 shift, uint k) {
    bool persist = (flags & 64u) != 0u;
    float4 hd = rec_load(persist, base);
    float miter_limit = hd.x, width = hd.y;
    uint n_pts = (uint)hd.z, segs = (uint)hd.w;
    bool closed = (flags & 2u) != 0u;
    uint cap = (flags >> 2u) & 3u, join = (flags >> 4u) & 3u;
    uint i1 = (k + 1u) < n_pts ? (k + 1u) : 0u;
    float3 p0r = load_pt(persist, shift, base, width, k), p1r = load_pt(persist, shift, base, width, i1);
    float2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z, weight = width >= 0.0f ? min(width, 1.0f) : min(ra + rb, 1.0f);
    float2 cut_a = (float2)0.0f, cut_b = (float2)0.0f;
    if (!closed && k == 0u && cap != 1u) { float2 t = safe_norm(a - b); if (cap == 2u) a = a + t * ra; cut_a = encode_cut(t, 0.0f, ra); }
    if (!closed && k == segs - 1u && cap != 1u) { float2 t = safe_norm(b - a); if (cap == 2u) b = b + t * rb; cut_b = encode_cut(t, 0.0f, rb); }
    bool has_miter_a = false; float2 qa = (float2)0.0f, qt = (float2)0.0f, qb = (float2)0.0f;
    if (width >= 0.0f && join != 1u) {
        float2 seg_t = safe_norm(b - a);
        float r_eff = max(width * 0.5f, 0.5f);
        if (closed || k > 0u) {
            uint ip = k > 0u ? (k - 1u) : (n_pts - 1u); float2 c;
            eval_join(load_pt(persist, shift, base, width, ip).xy, p0r.xy, p1r.xy, width * 0.5f, join, miter_limit, has_miter_a, qa, qt, qb, c);
            if (!has_miter_a && dot(c, c) > 0.0f) cut_a = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), ra);
        }
        if (closed || k + 1u < segs) {
            uint in2 = (i1 + 1u) < n_pts ? (i1 + 1u) : 0u; bool hm_b; float2 qab, qtb, qbb, c;
            eval_join(p0r.xy, p1r.xy, load_pt(persist, shift, base, width, in2).xy, width * 0.5f, join, miter_limit, hm_b, qab, qtb, qbb, c);
            if (!hm_b && dot(c, c) > 0.0f) cut_b = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), rb);
        }
    }
    if (!closed && cap != 1u && segs > 1u) {
        float2 ab = b - a;
        float seg_len = length(ab);
        if (seg_len > 1e-6f) {
            if (k > 0u) {
                float3 s0 = load_pt(persist, shift, base, width, 0u);
                float ra_eff = max(ra, 0.5f);
                float2 ds = a - s0.xy;
                if (dot(ds, ds) < 4.0f * ra_eff * ra_eff) {
                    float3 s1 = load_pt(persist, shift, base, width, 1u);
                    float2 ts = safe_norm(s0.xy - s1.xy);
                    if (dot(ab, ts) < -1e-4f * seg_len) {
                        float2 ps = cap == 2u ? s0.xy + ts * s0.z : s0.xy;
                        float d = dot(ps - a, ts);
                        if (d >= -ra_eff && d < ra_eff) cut_a = encode_cut(ts, d, ra);
                    }
                }
            }
            if (k + 1u < segs) {
                float3 e0 = load_pt(persist, shift, base, width, n_pts - 1u);
                float rb_eff = max(rb, 0.5f);
                float2 de = b - e0.xy;
                if (dot(de, de) < 4.0f * rb_eff * rb_eff) {
                    float3 e1 = load_pt(persist, shift, base, width, n_pts - 2u);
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
    return float2(saturate(0.5f - sd) * weight, sd);
}

float4 shade_paint(float4 v_paint, uint4 v_info, float2 p, float cov) {
    float4 raw = v_paint;
#if STROKE_GRAD
    bool is_grad = (v_info.w & 0x80000000u) != 0u;
    if (is_grad) {
        uint s3 = v_info.z;
        float4 aux = styles[s3 + 2u], g = styles[s3 + 1u];
        uint code = (uint)(aux.x + 0.5f), kind = code & 7u, spread = code >> 3u;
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
        raw = valid ? color_ramp.SampleLevel(samp, float2((t * 255.0f + 0.5f) / 256.0f, (aux.y + 0.5f) / 256.0f), 0.0f) : (float4)0.0f;
    }
#endif
    float4 col = premul(raw) * cov;
#if STROKE_GRAD
    if ((mode_ldr & 0x80000000u) != 0u && is_grad && col.a > 1e-6f) {
        float3 s = saturate(col.rgb / col.a);
        float3 e = sel3(s <= (float3)0.0031308f, s * 12.92f, 1.055f * pow(s, (float3)(1.0f / 2.4f)) - 0.055f);
        e = saturate(e + (frac(52.982918f * frac(dot(floor(p), float2(0.06711056f, 0.00583715f)))) - 0.5f) / 255.0f);
        float3 lin = sel3(e <= (float3)0.04045f, e / 12.92f, pow((e + 0.055f) / 1.055f, (float3)2.4f));
        col = float4(lin * col.a, col.a);
    }
#endif
    return col;
}

float4 StrokePS(StrokeOut input) : SV_TARGET {
    uint mode = mode_ldr & 0xffu;
    if (mode == 1u) {
        float2 dp = input.pos.xy + input.v_clip.xy;
        float sd = cut_capsule_sd(dp, input.v_ab.xy, input.v_ab.zw, input.v_r_cuta.x, input.v_r_cuta.y, input.v_r_cuta.zw, input.v_w_cutb.zw);
        if (input.v_w_cutb.y > 0.5f) sd = min(sd, sd_quad(dp, input.v_m01, input.v_m23));
        return float4(saturate(0.5f - sd) * input.v_w_cutb.x, 0.0f, 0.0f, 0.0f);
    }
    float2 p = input.pos.xy + float2(origin);
#if HAS_CLIP
    float cc = clip_coverage(input.v_clip_id, p);
    if (cc <= 0.0f) discard;
#endif
    float cov;
    if (mode == 2u) {
        int2 tc = (int2)floor(p) - (int2)input.v_m01.xy;
        cov = backdrop.Load(int3(tc, 0)).x;
    } else {
        float sd = cut_capsule_sd(p, input.v_ab.xy, input.v_ab.zw, input.v_r_cuta.x, input.v_r_cuta.y, input.v_r_cuta.zw, input.v_w_cutb.zw);
        if (input.v_w_cutb.y > 0.5f) sd = min(sd, sd_quad(p, input.v_m01, input.v_m23));
        cov = saturate(0.5f - sd) * input.v_w_cutb.x;
        if (cov <= 0.0f) return (float4)0.0f;
        bool in_prev = p.x >= input.v_prev_bb.x && p.y >= input.v_prev_bb.y && p.x <= input.v_prev_bb.z && p.y <= input.v_prev_bb.w;
        bool in_next = p.x >= input.v_next_bb.x && p.y >= input.v_next_bb.y && p.x <= input.v_next_bb.z && p.y <= input.v_next_bb.w;
        if (in_prev || in_next) {
            uint seg_idx = input.v_info.x, base = input.v_info.y, flags = input.v_info.w & 255u;
            bool persist = (flags & 64u) != 0u;
            float2 shift = styles[input.v_info.z + 2u].zw;
            uint segs = (uint)rec_load(persist, base).w;
            float2 own = (float2)0.0f;
            [loop]
            for (int side = -1; side < 2; side++) {
                if (side == 0 && !in_prev) continue;
                if (side == 1 && !in_next) continue;
                uint idx = side < 0 ? seg_idx
                    : side == 0 ? (seg_idx > 0u ? (seg_idx - 1u) : (segs - 1u))
                    : ((seg_idx + 1u) < segs ? (seg_idx + 1u) : 0u);
                float2 ev = eval_seg(p, base, flags, shift, idx);
                if (side < 0) {
                    own = ev;
                    cov = own.x;
                    if (cov <= 0.0f) return (float4)0.0f;
                } else if (other_beats(own, seg_idx, ev, idx)) {
                    return (float4)0.0f;
                }
            }
        }
    }
#if HAS_CLIP
    cov *= cc;
#endif
    return cov > 0.0f ? shade_paint(input.v_paint, input.v_info, p, cov) : (float4)0.0f;
}
