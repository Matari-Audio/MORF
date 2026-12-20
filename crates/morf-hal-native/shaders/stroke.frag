#version 450
// Analytic per-pixel AA fragment shader for vertex-extruded oriented stroke quads.
// Inspired by zgui `marks_polyline.wgsl` and `marks_composite.wgsl` (Apache-2.0, commits b1da38a and 4809ebd).
layout(location = 0) flat in vec4 v_ab;      // (a.xy, b.xy)
layout(location = 1) flat in vec4 v_r_cuta;  // (ra, rb, cut_a.xy)
layout(location = 2) flat in vec4 v_w_cutb;  // (weight, has_miter_a, cut_b.xy)
layout(location = 3) flat in vec4 v_m01;     // miter quad (q0.xy, q1.xy), or (win_origin.xy, 0, 0) in mode 2
layout(location = 4) flat in vec4 v_m23;     // miter quad (q2.xy, q3.xy)
layout(location = 5) flat in vec4 v_paint;   // solid RGBA (styles[s3])
layout(location = 6) flat in vec4 v_clip;    // clip [x0, y0, x1, y1], or (win_origin.xy, 0, 0) in mode 1
layout(location = 7) flat in uvec4 v_info;   // (seg_idx, base_vec4, s3, (is_grad << 31) | flags)
layout(location = 8) flat in vec4 v_prev_bb; // padded AABB of previous segment
layout(location = 9) flat in vec4 v_next_bb; // padded AABB of next segment
layout(location = 10) flat in uint v_clip_id; // parent-linked clip chain id (0 = unclipped)
layout(location = 0) out vec4 o;

layout(std430, set = 0, binding = 1) readonly buffer Styles { vec4 styles[]; };
layout(std430, set = 0, binding = 6) readonly buffer Records { vec4 records[]; };
layout(set = 0, binding = 3) uniform sampler2D color_ramp;
layout(set = 0, binding = 4) uniform sampler2D backdrop;
layout(push_constant) uniform Push { vec2 vp; uint prim_idx; uint mode; uvec2 origin; uvec2 win_origin; };
layout(constant_id = 0) const bool LDR = false;
layout(constant_id = 1) const bool CLIP = false;
layout(constant_id = 2) const bool GRAD = false;

const float TAU = 6.28318530717959;

vec4 premul(vec4 c) { float a = clamp(c.a, 0.0, 1.0); return vec4(c.rgb * a, a); }

float aa(float x) { float t = clamp(0.5 - x, 0.0, 1.0); return t * t * (3.0 - 2.0 * t); }

float sd_box_ex(vec2 p, vec2 h, vec4 radii, float n) {
    float r = p.x >= 0.0 ? (p.y >= 0.0 ? radii.z : radii.y) : (p.y >= 0.0 ? radii.w : radii.x);
    vec2 q = abs(p) - (h - vec2(r)), o = max(q, vec2(0.0));
    float inner = min(max(q.x, q.y), 0.0);
    if (abs(n - 2.0) <= 1e-4) return length(o) + inner - r;
    float lp = pow(pow(o.x, n) + pow(o.y, n), 1.0 / n);
    if (lp <= 1e-6) return inner - r;
    return (lp - r) / max(length(vec2(pow(o.x / lp, n - 1.0), pow(o.y / lp, n - 1.0))), 1e-4);
}

float edge_area(vec4 e, vec2 lo) {
    float y0 = clamp(e.y, lo.y, lo.y + 1.0), y1 = clamp(e.w, lo.y, lo.y + 1.0), dy = y1 - y0;
    if (dy == 0.0) return 0.0;
    float k = (e.z - e.x) / (e.w - e.y);
    float u0 = lo.x + 1.0 - (e.x + (y0 - e.y) * k), u1 = lo.x + 1.0 - (e.x + (y1 - e.y) * k);
    vec2 u = vec2(u0, u1), g = mix(mix(vec2(0.0), 0.5 * u * u, step(0.0, u)), u - 0.5, step(1.0, u));
    float f = abs(u1 - u0) < 1e-5 ? clamp(0.5 * (u0 + u1), 0.0, 1.0) : (g.y - g.x) / (u1 - u0);
    return dy * f;
}

float clip_coverage(uint raw_id, vec2 p) {
    uint cid = raw_id & 0x0fffffffu;
    if (cid == 0u) return 1.0;
    uint c3 = (cid - 1u) * 3u;
    vec4 cl = styles[c3];
    if (any(lessThan(p, cl.xy)) || any(greaterThanEqual(p, cl.xy + cl.zw))) return 0.0;
    vec4 hd = styles[c3 + 2u];
    uint cur = hd.x > 0.5 ? cid : uint(hd.y);
    if (cur == 0u) return 1.0;
    float cov = 1.0;
    vec2 lo = floor(p);
    for (uint depth = 0u; depth < 32u && cur != 0u; depth++) {
        uint n3 = (cur - 1u) * 3u;
        vec4 nhd = styles[n3 + 2u];
        if (nhd.x < 1.5) {
            vec4 rr = styles[n3 + 1u];
            if (rr.z <= 0.0 || rr.w <= 0.0) return 0.0;
            vec2 rh = rr.zw * 0.5;
            cov *= aa(sd_box_ex(p - (rr.xy + rh), rh, styles[n3 + 3u], nhd.z));
        } else {
            vec4 pd = styles[n3 + 1u];
            uint ebase = uint(pd.x), ecnt = uint(pd.y);
            float a = 0.0;
            for (uint i = 0u; i < ecnt; i++) {
                a += edge_area(styles[ebase + i], lo);
            }
            cov *= pd.z > 0.5 ? (1.0 - abs(mod(abs(a), 2.0) - 1.0)) : min(abs(a), 1.0);
        }
        if (cov <= 0.0) return 0.0;
        cur = uint(nhd.y);
    }
    return cov;
}

float sd_capsule(vec2 p, vec2 a, vec2 b, float ra, float rb) {
    p -= a; b -= a;
    float h = dot(b, b), d = ra - rb;
    if (h <= d * d + 1e-9) return min(length(p) - ra, length(p - b) - rb);
    vec2 q = vec2(abs(p.x * b.y - p.y * b.x), dot(p, b)) / h, c = vec2(sqrt(h - d * d), d);
    float k = c.x * q.y - c.y * q.x;
    if (k < 0.0) return sqrt(h * dot(q, q)) - ra;
    if (k > c.x) return sqrt(h * (dot(q, q) + 1.0 - 2.0 * q.y)) - rb;
    return dot(c, q) - ra;
}

float sd_quad(vec2 p, vec4 v01, vec4 v23) {
    vec2 v[4] = vec2[4](v01.xy, v01.zw, v23.xy, v23.zw);
    float d = 1e30, s = 1.0;
    for (int i = 0; i < 4; i++) {
        vec2 vi = v[i], vj = v[(i + 3) % 4], e = vj - vi, w = p - vi;
        vec2 b = w - e * clamp(dot(w, e) / max(dot(e, e), 1e-12), 0.0, 1.0);
        d = min(d, dot(b, b));
        bvec3 c = bvec3(p.y >= vi.y, p.y < vj.y, e.x * w.y > e.y * w.x);
        if (all(c) || !any(c)) s = -s;
    }
    return s * sqrt(d);
}

vec2 encode_cut(vec2 n, float offset, float r) {
    return n * max(offset + max(r, 0.5) + 1.0, 1e-3);
}

float cut_capsule_sd(vec2 p, vec2 a, vec2 b, float ra_in, float rb_in, vec2 cut_a, vec2 cut_b) {
    float ra = max(ra_in, 0.5), rb = max(rb_in, 0.5);
    float sd = sd_capsule(p, a, b, ra, rb);
    float l0 = length(cut_a);
    if (l0 > 0.0) sd = max(sd, dot(p - a, cut_a / l0) - (l0 - ra - 1.0));
    float l1 = length(cut_b);
    if (l1 > 0.0) sd = max(sd, dot(p - b, cut_b / l1) - (l1 - rb - 1.0));
    return sd;
}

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

void eval_join(vec2 p_prev, vec2 p_cur, vec2 p_next, float h, uint join, float miter_limit,
               out bool has_miter, out vec2 qa, out vec2 qt, out vec2 qb, out vec2 cut) {
    has_miter = false;
    qa = vec2(0.0); qt = vec2(0.0); qb = vec2(0.0); cut = vec2(0.0);
    if (join == 1u) return;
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

// Evaluates segment k's (coverage, signed_distance) at device pixel centre p.
vec2 eval_seg(vec2 p, uint base, uint flags, vec2 shift, uint k) {
    bool persist = (flags & 64u) != 0u;
    vec4 hd = rec_load(persist, base);
    float miter_limit = hd.x, width = hd.y;
    uint n_pts = uint(hd.z), segs = uint(hd.w);
    bool closed = (flags & 2u) != 0u;
    uint cap = (flags >> 2u) & 3u;
    uint join = (flags >> 4u) & 3u;

    uint i1 = (k + 1u) < n_pts ? (k + 1u) : 0u;
    vec3 p0r = load_pt(persist, shift, base, width, k);
    vec3 p1r = load_pt(persist, shift, base, width, i1);
    vec2 a = p0r.xy, b = p1r.xy;
    float ra = p0r.z, rb = p1r.z;
    float weight = width >= 0.0 ? min(width, 1.0) : min(ra + rb, 1.0);
    vec2 cut_a = vec2(0.0), cut_b = vec2(0.0);

    if (!closed && k == 0u && cap != 1u) {
        vec2 t = safe_norm(a - b);
        if (cap == 2u) a += t * ra;
        cut_a = encode_cut(t, 0.0, ra);
    }
    if (!closed && k == segs - 1u && cap != 1u) {
        vec2 t = safe_norm(b - a);
        if (cap == 2u) b += t * rb;
        cut_b = encode_cut(t, 0.0, rb);
    }
    bool has_miter_a = false;
    vec2 qa = vec2(0.0), qt = vec2(0.0), qb = vec2(0.0);
    if (width >= 0.0 && join != 1u) {
        vec2 seg_t = safe_norm(b - a);
        float r_eff = max(width * 0.5, 0.5);
        if (closed || k > 0u) {
            uint ip = k > 0u ? (k - 1u) : (n_pts - 1u);
            vec2 pp = load_pt(persist, shift, base, width, ip).xy;
            vec2 c;
            eval_join(pp, p0r.xy, p1r.xy, width * 0.5, join, miter_limit, has_miter_a, qa, qt, qb, c);
            if (!has_miter_a && dot(c, c) > 0.0) cut_a = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), ra);
        }
        if (closed || k + 1u < segs) {
            uint in2 = (i1 + 1u) < n_pts ? (i1 + 1u) : 0u;
            vec2 pn = load_pt(persist, shift, base, width, in2).xy;
            bool hm_b; vec2 qab, qtb, qbb, c;
            eval_join(p0r.xy, p1r.xy, pn, width * 0.5, join, miter_limit, hm_b, qab, qtb, qbb, c);
            if (!hm_b && dot(c, c) > 0.0) cut_b = encode_cut(c, r_eff * abs(c.x * seg_t.y - c.y * seg_t.x), rb);
        }
    }
    if (!closed && cap != 1u && segs > 1u) {
        vec2 ab = b - a;
        float seg_len = length(ab);
        if (seg_len > 1e-6) {
            if (k > 0u) {
                vec3 s0 = load_pt(persist, shift, base, width, 0u);
                float ra_eff = max(ra, 0.5);
                vec2 ds = a - s0.xy;
                if (dot(ds, ds) < 4.0 * ra_eff * ra_eff) {
                    vec3 s1 = load_pt(persist, shift, base, width, 1u);
                    vec2 ts = safe_norm(s0.xy - s1.xy);
                    if (dot(ab, ts) < -1e-4 * seg_len) {
                        vec2 ps = cap == 2u ? s0.xy + ts * s0.z : s0.xy;
                        float d = dot(ps - a, ts);
                        if (d >= -ra_eff && d < ra_eff) cut_a = encode_cut(ts, d, ra);
                    }
                }
            }
            if (k + 1u < segs) {
                vec3 e0 = load_pt(persist, shift, base, width, n_pts - 1u);
                float rb_eff = max(rb, 0.5);
                vec2 de = b - e0.xy;
                if (dot(de, de) < 4.0 * rb_eff * rb_eff) {
                    vec3 e1 = load_pt(persist, shift, base, width, n_pts - 2u);
                    vec2 te = safe_norm(e0.xy - e1.xy);
                    if (dot(ab, te) > 1e-4 * seg_len) {
                        vec2 pe = cap == 2u ? e0.xy + te * e0.z : e0.xy;
                        float d = dot(pe - b, te);
                        if (d >= -rb_eff && d < rb_eff) cut_b = encode_cut(te, d, rb);
                    }
                }
            }
        }
    }
    float sd = cut_capsule_sd(p, a, b, ra, rb, cut_a, cut_b);
    if (has_miter_a) sd = min(sd, sd_quad(p, vec4(p0r.xy, qa), vec4(qt, qb)));
    return vec2(clamp(0.5 - sd, 0.0, 1.0) * weight, sd);
}

// Strict total order: returns true if `other` strictly beats `own`.
bool other_beats(vec2 own, uint own_idx, vec2 other, uint other_idx) {
    if (other.x != own.x) return other.x > own.x;
    if (other.y != own.y) return other.y < own.y;
    return other_idx < own_idx;
}

float apply_spread(float t, uint spread) {
    if (spread == 1u) return fract(t);
    if (spread == 2u) { float m = mod(t, 2.0); return m > 1.0 ? 2.0 - m : m; }
    return clamp(t, 0.0, 1.0);
}

vec4 shade_paint(vec2 p, float cov) {
    vec4 raw = v_paint;
    bool is_grad = false;
    if (GRAD) {
        is_grad = (v_info.w & 0x80000000u) != 0u;
    if (is_grad) {
        uint s3 = v_info.z;
        vec4 aux = styles[s3 + 2u], g = styles[s3 + 1u];
        uint code = uint(aux.x + 0.5), kind = code & 7u, spread = code >> 3u;
        float t;
        bool valid = true;
        if (kind == 1u) {
            vec2 d = g.zw - g.xy; float l = dot(d, d);
            t = l <= 1e-12 ? 0.0 : apply_spread(dot(p - g.xy, d) / l, spread);
        } else if (kind == 2u) {
            t = g.z <= 1e-12 ? 1.0 : apply_spread(length(p - g.xy) / g.z, spread);
        } else if (kind == 3u) {
            vec2 d = p - g.xy;
            float a = mod(atan(d.y, d.x) - g.z, TAU);
            float sw = g.w == 0.0 ? TAU : g.w;
            float raw_t = abs(sw) <= 1e-6 ? 0.0 : (sw > 0.0 ? a / sw : (TAU - a) / (-sw));
            t = apply_spread(raw_t, spread);
        } else {
            vec4 f = styles[s3 + 3u];
            vec2 dp = p - f.xy, dc = g.xy - f.xy;
            float r0 = max(f.z, 0.0), dr = max(g.z, 0.0) - r0;
            float A = dot(dc, dc) - dr * dr, B = dot(dp, dc) + r0 * dr, C = dot(dp, dp) - r0 * r0;
            if (abs(A) <= 1e-6) {
                if (abs(B) <= 1e-12) {
                    if (dr == 0.0 && dot(dc, dc) <= 1e-12) t = 1.0; else valid = false;
                } else {
                    t = C / (2.0 * B);
                    if (r0 + t * dr < 0.0) valid = false;
                }
            } else {
                float disc = B * B - A * C;
                if (disc < 0.0) valid = false;
                else {
                    float s = sqrt(disc);
                    float t1 = (B + s) / A, t2 = (B - s) / A;
                    float t_hi = max(t1, t2), t_lo = min(t1, t2);
                    if (r0 + t_hi * dr >= 0.0) t = t_hi;
                    else if (r0 + t_lo * dr >= 0.0) t = t_lo;
                    else valid = false;
                }
            }
            if (valid) t = apply_spread(t, spread);
        }
        raw = valid ? textureLod(color_ramp, vec2((t * 255.0 + 0.5) / 256.0, (aux.y + 0.5) / 256.0), 0.0) : vec4(0.0);
    }
    }
    vec4 col = premul(raw) * cov;
    if (GRAD) {
    if (LDR && is_grad && col.a > 1e-6) {
        vec3 s = clamp(col.rgb / col.a, 0.0, 1.0);
        vec3 e = mix(1.055 * pow(s, vec3(1.0 / 2.4)) - 0.055, s * 12.92, lessThanEqual(s, vec3(0.0031308)));
        e = clamp(e + (fract(52.982918 * fract(dot(floor(p), vec2(0.06711056, 0.00583715)))) - 0.5) / 255.0, 0.0, 1.0);
        col = vec4(mix(pow((e + 0.055) / 1.055, vec3(2.4)), e / 12.92, lessThanEqual(e, vec3(0.04045))) * col.a, col.a);
    }
    }
    return col;
}

void main() {
    if (mode == 1u) {
        vec2 dp = gl_FragCoord.xy + v_clip.xy;
        float sd = cut_capsule_sd(dp, v_ab.xy, v_ab.zw, v_r_cuta.x, v_r_cuta.y, v_r_cuta.zw, v_w_cutb.zw);
        if (v_w_cutb.y > 0.5) sd = min(sd, sd_quad(dp, v_m01, v_m23));
        float cov = clamp(0.5 - sd, 0.0, 1.0) * v_w_cutb.x;
        o = vec4(cov, 0.0, 0.0, 0.0);
        return;
    }
    vec2 p = gl_FragCoord.xy + vec2(origin);

    float cc = 1.0;
    if (CLIP) {
        cc = clip_coverage(v_clip_id, p);
        if (cc <= 0.0) discard;
    }

    float cov;
    if (mode == 2u) {
        cov = texelFetch(backdrop, ivec2(floor(p)) - ivec2(v_m01.xy), 0).r;
    } else {
        // Mode 0: direct Voronoi single-pass paint.
        float sd = cut_capsule_sd(p, v_ab.xy, v_ab.zw, v_r_cuta.x, v_r_cuta.y, v_r_cuta.zw, v_w_cutb.zw);
        if (v_w_cutb.y > 0.5) sd = min(sd, sd_quad(p, v_m01, v_m23));
        cov = clamp(0.5 - sd, 0.0, 1.0) * v_w_cutb.x;
        if (cov <= 0.0) { o = vec4(0.0); return; }

        bool in_prev = p.x >= v_prev_bb.x && p.y >= v_prev_bb.y && p.x <= v_prev_bb.z && p.y <= v_prev_bb.w;
        bool in_next = p.x >= v_next_bb.x && p.y >= v_next_bb.y && p.x <= v_next_bb.z && p.y <= v_next_bb.w;
        if (in_prev || in_next) {
            uint seg_idx = v_info.x, base = v_info.y, flags = v_info.w & 255u;
            bool persist = (flags & 64u) != 0u;
            vec2 shift = styles[v_info.z + 2u].zw;
            uint segs = uint(rec_load(persist, base).w);
            // Single `eval_seg` call site: side = -1 evaluates `own` through the exact same path as neighbors
            // so 1-ULP vertex-vs-fragment rounding differences can never cause both sides of a join to yield.
            vec2 own = vec2(0.0);
            for (int side = -1; side < 2; side++) {
                if (side == 0 && !in_prev) continue;
                if (side == 1 && !in_next) continue;
                uint idx = side < 0 ? seg_idx
                    : side == 0 ? (seg_idx > 0u ? (seg_idx - 1u) : (segs - 1u))
                    : ((seg_idx + 1u) < segs ? (seg_idx + 1u) : 0u);
                vec2 ev = eval_seg(p, base, flags, shift, idx);
                if (side < 0) {
                    own = ev;
                    cov = own.x;
                    if (cov <= 0.0) { o = vec4(0.0); return; }
                } else if (other_beats(own, seg_idx, ev, idx)) {
                    o = vec4(0.0); return;
                }
            }
        }
    }
    o = cov > 0.0 ? shade_paint(p, CLIP ? cov * cc : cov) : vec4(0.0);
}
