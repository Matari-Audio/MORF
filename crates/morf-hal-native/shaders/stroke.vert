#version 450
// Vertex-extruded oriented segment quads with caps, bevels, and miter joins.
// Inspired by zgui `marks_polyline.wgsl` (Apache-2.0, commits b1da38a and 4809ebd).
//
// Push constants:
//   vp         = [target_w, target_h] (or scratch [ww, wh] in mode 1)
//   prim_idx   = index into prims[] of the PrimitiveKind::Stroke primitive
//   mode       = 0: direct Voronoi paint into target (prim_idx = prim index)
//                1: MAX-blend coverage into scratch (shifted by -win_origin)
//                2: composite scratch coverage into target (1 screen-aligned quad over [win_origin, hi])
//                3: batched direct Voronoi (prim_idx = vec4 table base of [prim, seg] pairs, 2 per vec4)
//   origin     = active layer origin in root framebuffer pixels (modes 0/2/3; [0, 0] in mode 1)
//   win_origin = clamped integer union-stroke window origin in root pixels (modes 1/2; [0, 0] in modes 0/3)
struct Prim { vec4 rect; uvec4 meta; };
layout(std430, set = 0, binding = 0) readonly buffer Prims { Prim prims[]; };
layout(std430, set = 0, binding = 1) readonly buffer Styles { vec4 styles[]; };
layout(std430, set = 0, binding = 6) readonly buffer Records { vec4 records[]; };
layout(push_constant) uniform Push { vec2 vp; uint prim_idx; uint mode; uvec2 origin; uvec2 win_origin; };

layout(location = 0) flat out vec4 v_ab;      // (a.xy, b.xy)
layout(location = 1) flat out vec4 v_r_cuta;  // (ra, rb, cut_a.xy)
layout(location = 2) flat out vec4 v_w_cutb;  // (weight, has_miter_a, cut_b.xy)
layout(location = 3) flat out vec4 v_m01;     // miter quad (q0.xy, q1.xy), or (win_origin.xy, 0, 0) in mode 2
layout(location = 4) flat out vec4 v_m23;     // miter quad (q2.xy, q3.xy)
layout(location = 5) flat out vec4 v_paint;   // solid RGBA (styles[s3])
layout(location = 6) flat out vec4 v_clip;    // clip [x0, y0, x1, y1] (huge if unclipped)
layout(location = 7) flat out uvec4 v_info;   // (seg_idx, base_vec4, s3, (is_grad << 31) | flags)
layout(location = 8) flat out vec4 v_prev_bb; // padded AABB of previous segment (or empty)
layout(location = 9) flat out vec4 v_next_bb; // padded AABB of next segment (or empty)
layout(location = 10) flat out uint v_clip_id; // parent-linked clip chain id (0 = unclipped)

vec4 rec_load(bool persist, uint idx) {
    return persist ? records[idx] : styles[idx];
}

vec3 load_pt(bool persist, vec2 shift, uint base, float width, uint k) {
    if (width >= 0.0) {
        vec4 v = rec_load(persist, base + 1u + (k >> 1u));
        vec2 p = (k & 1u) == 0u ? v.xy : v.zw;
        return vec3(p + shift, width * 0.5);
    }
    vec4 v = rec_load(persist, base + 1u + k);
    return vec3(v.xy + shift, v.z);
}

vec2 safe_norm(vec2 v) {
    float l = length(v);
    return l > 1e-6 ? v / l : vec2(0.0);
}

// Evaluates join at p_cur between p_prev -> p_cur and p_cur -> p_next.
// Returns miter tip in qt if has_miter, else bevel cut normal in cut (zero if straight/round).
void eval_join(vec2 p_prev, vec2 p_cur, vec2 p_next, float h, uint join, float miter_limit,
               out bool has_miter, out vec2 qa, out vec2 qt, out vec2 qb, out vec2 cut) {
    has_miter = false;
    qa = vec2(0.0); qt = vec2(0.0); qb = vec2(0.0); cut = vec2(0.0);
    if (join == 1u) return; // Round
    vec2 t0 = safe_norm(p_cur - p_prev);
    vec2 t1 = safe_norm(p_next - p_cur);
    vec2 n0 = vec2(-t0.y, t0.x);
    vec2 n1 = vec2(-t1.y, t1.x);
    float d = dot(n0, t1);
    vec2 m0, m1;
    if (d < -1e-6) { m0 = n0; m1 = n1; }
    else if (d > 1e-6) { m0 = -n0; m1 = -n1; }
    else return;
    float denom = 1.0 + dot(m0, m1);
    if (join == 0u && denom > 1e-6 && sqrt(2.0 / denom) <= miter_limit) {
        has_miter = true;
        qa = p_cur + m0 * h;
        qb = p_cur + m1 * h;
        qt = p_cur + (m0 + m1) * (h / denom);
    } else {
        vec2 bis = m0 + m1;
        cut = dot(bis, bis) > 1e-12 ? normalize(bis) : t0;
    }
}

// Exact padded AABB of segment `k` (including its caps and its start miter join, if any).
vec4 seg_aabb(bool persist, vec2 shift, uint base, float width, float miter_limit, uint n_pts, uint segs, bool closed, uint cap, uint join, uint k) {
    uint i1 = (k + 1u) < n_pts ? (k + 1u) : 0u;
    vec3 p0r = load_pt(persist, shift, base, width, k);
    vec3 p1r = load_pt(persist, shift, base, width, i1);
    vec2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    if (!closed && k == 0u && cap == 2u) a += safe_norm(a - b) * ra;
    if (!closed && k == segs - 1u && cap == 2u) b += safe_norm(b - a) * rb;
    float r = max(max(ra, rb), 0.5) + 1.0;
    vec4 bb = vec4(min(a, b) - vec2(r), max(a, b) + vec2(r));
    if (width >= 0.0 && join == 0u && (closed || k > 0u)) {
        uint ip = k > 0u ? (k - 1u) : (n_pts - 1u);
        vec2 pp = load_pt(persist, shift, base, width, ip).xy;
        bool hm; vec2 qa, qt, qb, cut;
        eval_join(pp, p0r.xy, p1r.xy, width * 0.5, join, miter_limit, hm, qa, qt, qb, cut);
        if (hm) {
            bb.xy = min(bb.xy, qt - vec2(1.0));
            bb.zw = max(bb.zw, qt + vec2(1.0));
        }
    }
    return bb;
}

void main() {
    uint v = uint(gl_VertexIndex);
    uint inst = uint(gl_InstanceIndex);
    uint p_id = prim_idx;
    uint i = inst;
    if (mode == 3u) {
        vec4 entry = styles[prim_idx + (inst >> 1u)];
        vec2 ps = (inst & 1u) == 0u ? entry.xy : entry.zw;
        p_id = uint(ps.x);
        i = uint(ps.y);
    }
    Prim prim = prims[p_id];
    uint s3 = prim.meta.y * 3u;
    uint flags = (prim.meta.x >> 8u) & 255u;
    uint base = prim.meta.w;
    bool is_grad = styles[s3 + 2u].x >= 0.5;
    v_paint = styles[s3];
    uint cid = prim.meta.z & 0x0fffffffu;
    if (cid != 0u) {
        vec4 cl = styles[(cid - 1u) * 3u];
        v_clip = vec4(cl.xy, cl.xy + cl.zw);
    } else {
        v_clip = vec4(-1e30, -1e30, 1e30, 1e30);
    }
    v_info = uvec4(i, base, s3, (is_grad ? 0x80000000u : 0u) | flags);
    v_clip_id = prim.meta.z;
    v_ab = vec4(0.0); v_r_cuta = vec4(0.0); v_w_cutb = vec4(0.0);
    v_m01 = vec4(0.0); v_m23 = vec4(0.0);
    v_prev_bb = vec4(1e30, 1e30, -1e30, -1e30);
    v_next_bb = vec4(1e30, 1e30, -1e30, -1e30);

    vec2 corner = vec2(float((26u >> v) & 1u), float((52u >> v) & 1u));
    if (mode == 2u) {
        vec2 lo = vec2(win_origin);
        vec2 hi = ceil(prim.rect.xy + prim.rect.zw);
        vec2 px = mix(lo, hi, corner) - vec2(origin);
        v_m01 = vec4(lo, 0.0, 0.0);
        gl_Position = vec4(px * 2.0 / vp - 1.0, 0.0, 1.0);
        return;
    }

    bool persist = (flags & 64u) != 0u;
    vec2 shift = styles[s3 + 2u].zw;
    vec4 hd = rec_load(persist, base);
    float miter_limit = hd.x, width = hd.y;
    uint n_pts = uint(hd.z), segs = uint(hd.w);
    bool closed = (flags & 2u) != 0u;
    uint cap = (flags >> 2u) & 3u;
    uint join = (flags >> 4u) & 3u;

    uint i1 = (i + 1u) < n_pts ? (i + 1u) : 0u;
    vec3 p0r = load_pt(persist, shift, base, width, i);
    vec3 p1r = load_pt(persist, shift, base, width, i1);
    vec2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    float weight = width >= 0.0 ? min(width, 1.0) : min(ra + rb, 1.0);
    vec2 cut_a = vec2(0.0), cut_b = vec2(0.0);

    if (!closed && i == 0u && cap != 1u) {
        vec2 t = safe_norm(a - b);
        if (cap == 2u) a += t * ra;
        cut_a = t * max(max(ra, 0.5) + 1.0, 1e-3);
    }
    if (!closed && i == segs - 1u && cap != 1u) {
        vec2 t = safe_norm(b - a);
        if (cap == 2u) b += t * rb;
        cut_b = t * max(max(rb, 0.5) + 1.0, 1e-3);
    }

    bool has_miter_a = false;
    vec2 qa = vec2(0.0), qt = vec2(0.0), qb = vec2(0.0);
    if (width >= 0.0 && join != 1u) {
        vec2 seg_t = safe_norm(b - a);
        float r_eff = max(width * 0.5, 0.5);
        if (closed || i > 0u) {
            uint ip = i > 0u ? (i - 1u) : (n_pts - 1u);
            vec2 pp = load_pt(persist, shift, base, width, ip).xy;
            vec2 c;
            eval_join(pp, p0r.xy, p1r.xy, width * 0.5, join, miter_limit, has_miter_a, qa, qt, qb, c);
            if (!has_miter_a && dot(c, c) > 0.0) cut_a = c * max(r_eff * abs(c.x * seg_t.y - c.y * seg_t.x) + max(ra, 0.5) + 1.0, 1e-3);
        }
        if (closed || i + 1u < segs) {
            uint in2 = (i1 + 1u) < n_pts ? (i1 + 1u) : 0u;
            vec2 pn = load_pt(persist, shift, base, width, in2).xy;
            bool hm_b; vec2 qab, qtb, qbb, c;
            eval_join(p0r.xy, p1r.xy, pn, width * 0.5, join, miter_limit, hm_b, qab, qtb, qbb, c);
            if (!hm_b && dot(c, c) > 0.0) cut_b = c * max(r_eff * abs(c.x * seg_t.y - c.y * seg_t.x) + max(rb, 0.5) + 1.0, 1e-3);
        }
    }
    if (!closed && cap != 1u && segs > 1u) {
        vec2 ab_c = b - a;
        float seg_len = length(ab_c);
        if (seg_len > 1e-6) {
            if (i > 0u) {
                vec3 s0 = load_pt(persist, shift, base, width, 0u);
                float ra_eff = max(ra, 0.5);
                vec2 ds = a - s0.xy;
                if (dot(ds, ds) < 4.0 * ra_eff * ra_eff) {
                    vec3 s1 = load_pt(persist, shift, base, width, 1u);
                    vec2 ts = safe_norm(s0.xy - s1.xy);
                    if (dot(ab_c, ts) < -1e-4 * seg_len) {
                        vec2 ps = cap == 2u ? s0.xy + ts * s0.z : s0.xy;
                        float d = dot(ps - a, ts);
                        if (d >= -ra_eff && d < ra_eff) cut_a = ts * max(d + ra_eff + 1.0, 1e-3);
                    }
                }
            }
            if (i + 1u < segs) {
                vec3 e0 = load_pt(persist, shift, base, width, n_pts - 1u);
                float rb_eff = max(rb, 0.5);
                vec2 de = b - e0.xy;
                if (dot(de, de) < 4.0 * rb_eff * rb_eff) {
                    vec3 e1 = load_pt(persist, shift, base, width, n_pts - 2u);
                    vec2 te = safe_norm(e0.xy - e1.xy);
                    if (dot(ab_c, te) > 1e-4 * seg_len) {
                        vec2 pe = cap == 2u ? e0.xy + te * e0.z : e0.xy;
                        float d = dot(pe - b, te);
                        if (d >= -rb_eff && d < rb_eff) cut_b = te * max(d + rb_eff + 1.0, 1e-3);
                    }
                }
            }
        }
    }

    // Oriented bounding quad around capsule(a, b, ra, rb) + optional start miter tip qt.
    vec2 ab = b - a;
    float len = length(ab);
    vec2 dir = len > 1e-6 ? ab / len : vec2(1.0, 0.0);
    vec2 nrm = vec2(-dir.y, dir.x);
    float ea = max(ra, 0.5) + 1.0, eb = max(rb, 0.5) + 1.0, rm = max(ea, eb);
    float u_lo = -ea, u_hi = len + eb, v_lo = -rm, v_hi = rm;
    if (has_miter_a) {
        vec2 dt = qt - a;
        float tu = dot(dt, dir), tv = dot(dt, nrm);
        u_lo = min(u_lo, tu - 1.0); u_hi = max(u_hi, tu + 1.0);
        v_lo = min(v_lo, tv - 1.0); v_hi = max(v_hi, tv + 1.0);
    }
    vec2 px = a + dir * mix(u_lo, u_hi, corner.x) + nrm * mix(v_lo, v_hi, corner.y);
    vec2 out_px = px - (mode == 1u ? vec2(win_origin) : vec2(origin));
    gl_Position = vec4(out_px * 2.0 / vp - 1.0, 0.0, 1.0);

    v_ab = vec4(a, b);
    v_r_cuta = vec4(ra, rb, cut_a);
    v_w_cutb = vec4(weight, has_miter_a ? 1.0 : 0.0, cut_b);
    v_m01 = vec4(p0r.xy, qa);
    v_m23 = vec4(qt, qb);
    if (mode == 1u) v_clip = vec4(vec2(win_origin), 0.0, 0.0);

    if (mode == 0u || mode == 3u) {
        vec4 bbs[2] = vec4[2](vec4(1e30, 1e30, -1e30, -1e30), vec4(1e30, 1e30, -1e30, -1e30));
        for (int s = 0; s < 2; s++) {
            bool has = s == 0 ? (closed || i > 0u) : (closed || i + 1u < segs);
            if (!has) continue;
            uint nb = s == 0 ? (i > 0u ? (i - 1u) : (segs - 1u)) : ((i + 1u) < segs ? (i + 1u) : 0u);
            bbs[s] = seg_aabb(persist, shift, base, width, miter_limit, n_pts, segs, closed, cap, join, nb);
        }
        v_prev_bb = bbs[0];
        v_next_bb = bbs[1];
    }
}
