#version 450
// MORF uber fragment shader: premultiplied linear light, `src_over` blended by the pipeline.
// kind 0 Quad (rounded box, Q4.4 border, OKLab COLOR_RAMP gradients, top specular rim),
// kind 1 SDF Arc (HDR emissive rings), kind 2 Glyph outline (morf-gpu `glyph`), kind 3 Backdrop blur (drawn alone, twice:
// pc.z = 1 erases its coverage from the target, pc.z = 2 adds the tinted blur; 0 in the main draw), kind 4 analytical erf Shadow,
// kind 6 Shape (SDF plates welded by smooth-min: per-corner radii, squircle, inset border; path paint), header style meta.w,
// kind 7 Path tile (morf-gpu `path`: exact-area fills, capsule/join strokes; records from style index meta.w),
// kind 8 Columns (meta.x >> 16 spans [lo, hi, rms_lo, rms_hi] as vec4s from vec4 index meta.w),
// kind 9 Image (texel rect styles[s3 + 1] in `images`, [ring origin, LUT flag, ramp row] styles[s3 + 2]; the CPU
// compositor's `composite_image` mapping: nearest texel to the pixel centre, exact box coverage of the rect).
// clip_id != 0: parent-linked clip chain in `styles[(clip_id - 1) * 3]`: intersected device-px bbox,
// optional rounded/squircle SDF rect (`kind == 1`), or exact-area path edges (`kind == 2`).
// Other kinds write transparent black (a blend no-op).
layout(location = 0) in vec2 local_px;
layout(location = 1) flat in uint inst;
layout(location = 0) out vec4 o;
struct Prim { vec4 rect; uvec4 meta; };
layout(std430, set = 0, binding = 0) readonly buffer Prims { Prim prims[]; };
layout(std430, set = 0, binding = 1) readonly buffer Styles { vec4 styles[]; };   // fill, border, specular
layout(set = 0, binding = 2) uniform sampler2D glyph_curves;   // RGBA32F outline records (morf-gpu `glyph`), read by texelFetch
layout(set = 0, binding = 3) uniform sampler2D color_ramp;   // 256 x 256 RGBA16F OKLab rows
layout(set = 0, binding = 4) uniform sampler2D backdrop;   // the blur window, box-blurred along x (post.frag mode 4)
layout(set = 0, binding = 5) uniform sampler2D images;   // RGBA8 images; value grids as (hi, lo) bytes of a 16-bit value
layout(std430, set = 0, binding = 6) readonly buffer Records { vec4 records[]; };   // persistent local path/stroke records
layout(set = 0, binding = 7) uniform sampler2D glyph_atlas;   // GPU-baked R16F glyph coverage atlas (built from glyph_curves)
layout(push_constant) uniform Push { vec4 pc; };   // [viewport_w, viewport_h, origin_x (or -1.0 glyph bake), origin_y]
// The pipeline that draws into the 8-bit sRGB target (frames without HDR content, no present pass): gradients dither there.
layout(constant_id = 0) const bool LDR = false;
// Set only on frames that actually carry a clip_id != 0; unclipped frames eliminate the clip loop and `discard`.
layout(constant_id = 1) const bool CLIP = false;
bool gradient = false;
const float PI = 3.14159265358979;
const float TAU = 6.28318530717959;
const uint GLYPH_CURVE_WIDTH = 1024u;   // morf-gpu `glyph::GLYPH_CURVE_WIDTH`
const int GLYPH_ATLAS_SIDE = 1024;      // morf-gpu `glyph::GLYPH_ATLAS_SIDE`

vec4 premul(vec4 c) { float a = clamp(c.a, 0.0, 1.0); return vec4(c.rgb * a, a); }
// t * t * (3 - 2 t), t = clamp(0.5 - x, 0, 1): the CPU `aa_coverage` ramp.
float aa(float x) { float t = clamp(0.5 - x, 0.0, 1.0); return t * t * (3.0 - 2.0 * t); }
float sd_box(vec2 p, vec2 hs, float r) { vec2 q = abs(p) - (hs - vec2(r)); return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r; }

// Analytic SDF of a circular arc rotated so its mid angle lies on +y.
float sd_arc(vec2 p, float start, float sweep, float ra, float rb, bool caps) {
    float mid = start + sweep * 0.5, c = cos(mid), s = sin(mid);
    vec2 pr = vec2(p.x * s - p.y * c, p.x * c + p.y * s);
    float ap = clamp(abs(sweep) * 0.5, 1e-4, PI);
    vec2 sc = vec2(sin(ap), cos(ap));
    vec2 q = vec2(abs(pr.x), pr.y);
    if (sc.y * q.x > sc.x * q.y) {
        if (caps) return length(q - sc * ra) - rb;
        vec2 d = q - sc * ra;
        return length(vec2(max(abs(dot(d, sc)) - rb, 0.0), max(dot(d, vec2(sc.y, -sc.x)), 0.0)));
    }
    return abs(length(q) - ra) - rb;
}

// Analytic SDF of a filled circular pie wedge (exact for all apertures 0 < |sweep| <= TAU).
float sd_wedge(vec2 p, float start, float sweep, float r) {
    float ap = clamp(abs(sweep) * 0.5, 1e-4, PI);
    if (ap >= PI - 1e-4) return length(p) - r;
    float mid = start + sweep * 0.5, c = cos(mid), s = sin(mid);
    vec2 pr = vec2(p.x * s - p.y * c, p.x * c + p.y * s);
    vec2 sc = vec2(sin(ap), cos(ap));
    vec2 q = vec2(abs(pr.x), pr.y);
    float l = length(q) - r;
    float m = length(q - sc * clamp(dot(q, sc), 0.0, r));
    return max(l, m * sign(sc.y * q.x - sc.x * q.y));
}

float erf_approx(float x) {
    float a = abs(x), t = 1.0 + (0.278393 + (0.230389 + (0.000972 + 0.078108 * a) * a) * a) * a, t2 = t * t;
    return sign(x) - sign(x) / (t2 * t2);
}

// Signed area of the pixel square at `lo` right of edge e = (a, b), weighted by its direction in y.
float edge_area(vec4 e, vec2 lo) {
    float y0 = clamp(e.y, lo.y, lo.y + 1.0), y1 = clamp(e.w, lo.y, lo.y + 1.0), dy = y1 - y0;
    if (dy == 0.0) return 0.0;
    float k = (e.z - e.x) / (e.w - e.y);
    float u0 = lo.x + 1.0 - (e.x + (y0 - e.y) * k), u1 = lo.x + 1.0 - (e.x + (y1 - e.y) * k);
    // Mean over the edge of clamp(u, 0, 1): the antiderivative G(u) = 0 | u^2 / 2 | u - 1/2.
    vec2 u = vec2(u0, u1), g = mix(mix(vec2(0.0), 0.5 * u * u, step(0.0, u)), u - 0.5, step(1.0, u));
    float f = abs(u1 - u0) < 1e-5 ? clamp(0.5 * (u0 + u1), 0.0, 1.0) : (g.y - g.x) / (u1 - u0);
    return dy * f;
}

// Texel i of the glyph curve texture.
vec4 gc(uint i) { return texelFetch(glyph_curves, ivec2(int(i % GLYPH_CURVE_WIDTH), int(i / GLYPH_CURVE_WIDTH)), 0); }

// Coverage of the pixel at `lo` by the glyph outline at base texel g, pen origin o (device px) and sc px per font
// unit, as morf-font `rasterize_outline_subpixel` computes it: each quadratic flattened by the same forward
// differences, the exact area right of each edge summed over the pixel's row, then |sum| clamped to 1.
float glyph_coverage(uint g, vec2 o, float sc, vec2 lo) {
    vec4 hd = gc(g + 1u);
    uint nb = uint(hd.x), b = nb;
    // The centre's band holds every curve of this pixel row while half a pixel fits in the band margin.
    if (0.5 / sc <= hd.w) b = uint(clamp(floor(((o.y - lo.y - 0.5) / sc - hd.y) / hd.z), 0.0, hd.x - 1.0));
    vec4 bt = gc(g + 2u + b / 2u);
    vec2 oc = (b & 1u) == 0u ? bt.xy : bt.zw;
    float a = 0.0, y0 = lo.y, y1 = lo.y + 1.0;
    for (uint i = 0u; i < uint(oc.y); i++) {
        uint c = g + uint(oc.x) + 2u * i;
        vec4 c0 = gc(c), c1 = gc(c + 1u);
        // Local px, y up (the CPU raster's frame); device = (o.x + x, o.y - y).
        vec2 p0 = c0.xy * sc, p1 = c0.zw * sc, p2 = c1.xy * sc;
        if (o.y - max(max(p0.y, p1.y), p2.y) >= y1 || o.y - min(min(p0.y, p1.y), p2.y) <= y0) continue;
        if (o.x + min(min(p0.x, p1.x), p2.x) >= lo.x + 1.0) continue;   // wholly right of the pixel: no area
        vec2 d0 = vec2(o.x + p0.x, o.y - p0.y), d2 = vec2(o.x + p2.x, o.y - p2.y);
        // Wholly left: each piece adds its clamped height, which telescopes to the ends'.
        if (o.x + max(max(p0.x, p1.x), p2.x) <= lo.x) { a += clamp(d2.y, y0, y1) - clamp(d0.y, y0, y1); continue; }
        vec2 q = p0 - 2.0 * p1 + p2;
        uint n = c1.z > 0.5 ? 1u : uint(clamp(ceil(sqrt(0.25 * length(q) / 0.1)), 1.0, 32.0));
        if (n == 1u) { a += edge_area(vec4(d0, d2), lo); continue; }
        float dt = 1.0 / float(n), dt2 = dt * dt;
        vec2 dd = 2.0 * q * dt2, dv = 2.0 * (p1 - p0) * dt + q * dt2, prev = p0;
        for (uint k = 1u; k < n; k++) {
            vec2 nx = prev + dv;
            dv += dd;
            a += edge_area(vec4(o.x + prev.x, o.y - prev.y, o.x + nx.x, o.y - nx.y), lo);
            prev = nx;
        }
        a += edge_area(vec4(o.x + prev.x, o.y - prev.y, d2), lo);
    }
    return min(abs(a), 1.0);
}

// morf-gpu `sd_capsule`: exact distance to a capsule whose radius goes from ra at a to rb at b.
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

// morf-gpu `sd_quad`: exact distance to a convex (or degenerate) quad.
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

float apply_spread(float t, uint spread) {
    if (spread == 1u) return fract(t);
    if (spread == 2u) { float m = mod(t, 2.0); return m > 1.0 ? 2.0 - m : m; }
    return clamp(t, 0.0, 1.0);
}

// A path's paint at device px p: solid (aux.x = 0) or a linear / radial / conic / focal-radial gradient
// on ramp row aux.y; aux.x packs `kind (1..4) | (spread (0..2) << 3)`.
vec4 path_paint(uint s3, vec2 p) {
    vec4 aux = styles[s3 + 2u], g = styles[s3 + 1u];
    if (aux.x < 0.5) return styles[s3];
    gradient = true;
    uint code = uint(aux.x + 0.5), kind = code & 7u, spread = code >> 3u;
    float t;
    if (kind == 1u) {
        vec2 d = g.zw - g.xy; float l = dot(d, d);
        t = l <= 1e-12 ? 0.0 : apply_spread(dot(p - g.xy, d) / l, spread);
    } else if (kind == 2u) {
        t = g.z <= 1e-12 ? 1.0 : apply_spread(length(p - g.xy) / g.z, spread);
    } else if (kind == 3u) {
        vec2 d = p - g.xy;
        float a = mod(atan(d.y, d.x) - g.z, TAU);
        float sw = g.w == 0.0 ? TAU : g.w;
        float raw = abs(sw) <= 1e-6 ? 0.0 : (sw > 0.0 ? a / sw : (TAU - a) / (-sw));
        t = apply_spread(raw, spread);
    } else {
        vec4 f = styles[s3 + 3u];
        vec2 dp = p - f.xy, dc = g.xy - f.xy;
        float r0 = max(f.z, 0.0), dr = max(g.z, 0.0) - r0;
        float A = dot(dc, dc) - dr * dr, B = dot(dp, dc) + r0 * dr, C = dot(dp, dp) - r0 * r0;
        if (abs(A) <= 1e-6) {
            if (abs(B) <= 1e-12) {
                if (dr == 0.0 && dot(dc, dc) <= 1e-12) t = 1.0; else return vec4(0.0);
            } else {
                t = C / (2.0 * B);
                if (r0 + t * dr < 0.0) return vec4(0.0);
            }
        } else {
            float disc = B * B - A * C;
            if (disc < 0.0) return vec4(0.0);
            float s = sqrt(disc);
            float t1 = (B + s) / A, t2 = (B - s) / A;
            float t_hi = max(t1, t2), t_lo = min(t1, t2);
            if (r0 + t_hi * dr >= 0.0) t = t_hi;
            else if (r0 + t_lo * dr >= 0.0) t = t_lo;
            else return vec4(0.0);
        }
        t = apply_spread(t, spread);
    }
    return textureLod(color_ramp, vec2((t * 255.0 + 0.5) / 256.0, (aux.y + 0.5) / 256.0), 0.0);
}

// compositor `sd_rounded_box_ex`: per-corner radii (tl, tr, br, bl) and a superellipse exponent n >= 2.
float sd_box_ex(vec2 p, vec2 h, vec4 radii, float n) {
    float r = p.x >= 0.0 ? (p.y >= 0.0 ? radii.z : radii.y) : (p.y >= 0.0 ? radii.w : radii.x);
    vec2 q = abs(p) - (h - vec2(r)), o = max(q, vec2(0.0));
    float inner = min(max(q.x, q.y), 0.0);
    if (abs(n - 2.0) <= 1e-4) return length(o) + inner - r;
    float lp = pow(pow(o.x, n) + pow(o.y, n), 1.0 / n);
    if (lp <= 1e-6) return inner - r;
    return (lp - r) / max(length(vec2(pow(o.x / lp, n - 1.0), pow(o.y / lp, n - 1.0))), 1e-4);
}

// Per-corner circular rounded box SDF (n == 2.0; avoids dragging pow() into crisp/inset shadow paths).
float sd_box_r4(vec2 p, vec2 h, vec4 radii) {
    float r = p.x >= 0.0 ? (p.y >= 0.0 ? radii.z : radii.y) : (p.y >= 0.0 ? radii.w : radii.x);
    return sd_box(p, h, r);
}

// 2D Gaussian-convolved rounded box with per-corner radii (tl, tr, br, bl): exact erf along x,
// 4-node Gauss-Legendre along y, matching CPU `compositor::shadow_erf_box`.
float shadow_erf_box(vec2 p, vec2 hs, vec4 radii, float sigma) {
    if (hs.x <= 0.0 || hs.y <= 0.0) return 0.0;
    if (sigma <= 1e-4) return aa(sd_box_r4(p, hs, radii));
    float lo = max(-hs.y, p.y - 3.0 * sigma), hi = min(hs.y, p.y + 3.0 * sigma);
    if (hi <= lo) return 0.0;
    float inv_sigma = 1.0 / sigma, inv_s = 0.70710678 * inv_sigma;
    // Exact separable 2D Gaussian when the +/-3*sigma y-window never enters any corner arc.
    if (lo >= -(hs.y - max(radii.x, radii.y)) && hi <= hs.y - max(radii.w, radii.z)) {
        float ex = 0.5 * (erf_approx((p.x + hs.x) * inv_s) - erf_approx((p.x - hs.x) * inv_s));
        float ey = 0.5 * (erf_approx((p.y + hs.y) * inv_s) - erf_approx((p.y - hs.y) * inv_s));
        return clamp(ex * ey, 0.0, 1.0);
    }
    const float nodes[4] = float[4](-0.86113631, -0.33998104, 0.33998104, 0.86113631);
    const float weights[4] = float[4](0.34785485, 0.65214515, 0.65214515, 0.34785485);
    float mid = 0.5 * (lo + hi), span = 0.5 * (hi - lo), acc = 0.0;
    bool sym = radii.x == radii.y && radii.w == radii.z;
    for (int i = 0; i < 4; i++) {
        float y = mid + span * nodes[i], ay = abs(y);
        float rl = y < 0.0 ? radii.x : radii.w;
        float dyl = ay - (hs.y - rl);
        float hxl = max(hs.x - (dyl > 0.0 ? rl - sqrt(max(rl * rl - dyl * dyl, 0.0)) : 0.0), 0.0);
        float hxr = hxl;
        if (!sym) {
            float rr = y < 0.0 ? radii.y : radii.z;
            float dyr = ay - (hs.y - rr);
            hxr = max(hs.x - (dyr > 0.0 ? rr - sqrt(max(rr * rr - dyr * dyr, 0.0)) : 0.0), 0.0);
        }
        float ex = erf_approx((p.x + hxl) * inv_s) - erf_approx((p.x - hxr) * inv_s);
        float u = (y - p.y) * inv_sigma;
        acc += weights[i] * ex * exp(-0.5 * u * u);
    }
    return clamp(acc * (0.19947114 * inv_sigma * span), 0.0, 1.0);
}

// Exact analytical pixel-area coverage below linear segment (y0, y1) across unit pixel [py - 0.5, py + 0.5].
float trapezoid_cov(float py, float y0, float y1) {
    float top = py - 0.5, bot = py + 0.5, lo = min(y0, y1), hi = max(y0, y1);
    if (hi <= top) return 1.0;
    if (lo >= bot) return 0.0;
    float dy = hi - lo;
    if (dy < 1e-4) return clamp(bot - 0.5 * (y0 + y1), 0.0, 1.0);
    float t0 = clamp((top - lo) / dy, 0.0, 1.0), t1 = clamp((bot - lo) / dy, 0.0, 1.0);
    return clamp(t0 + (t1 - t0) * clamp(bot - (lo + 0.5 * dy * (t0 + t1)), 0.0, 1.0), 0.0, 1.0);
}

float sample_graph_y(uint first_v, uint n, float x, float rx, float rw) {
    if (n <= 1u) return styles[first_v].x;
    float f = clamp((x - rx) / max(rw, 1e-4), 0.0, 1.0) * float(n - 1u);
    uint i0 = min(uint(floor(f)), n - 1u), i1 = min(i0 + 1u, n - 1u);
    return mix(styles[first_v + (i0 >> 2u)][i0 & 3u], styles[first_v + (i1 >> 2u)][i1 & 3u], f - float(i0));
}

// compositor `smin_poly`: polynomial smooth minimum (the weld).
float smin_poly(float a, float b, float k) {
    if (k <= 1e-4) return min(a, b);
    float h = max(k - abs(a - b), 0.0) / k;
    return min(a, b) - h * h * k * 0.25;
}

vec4 img_texel(vec4 tx, vec4 io, vec2 ij, bool has_tm, vec4 tm) {
    vec4 t = texelFetch(images, ivec2(tx.xy + mod(ij + io.xy, tx.zw)), 0);
    if (io.z < 0.5) {
        vec3 lin = mix(t.rgb / 12.92, pow((t.rgb + 0.055) / 1.055, vec3(2.4)), step(vec3(0.04045 + 1e-7), t.rgb));
        return vec4(lin, t.a);
    }
    float v = (round(t.r * 255.0) * 256.0 + round(t.g * 255.0)) / 65535.0;
    if (has_tm) {
        float u = clamp((v - tm.y) * tm.z, 0.0, 1.0);
        v = (v < tm.x || u <= 0.0) ? 0.0 : pow(u, tm.w);
    }
    return textureLod(color_ramp, vec2((v * 255.0 + 0.5) / 256.0, (io.w + 0.5) / 256.0), 0.0);
}

float slice_axis(float x, float dst_len, float src_len, float a, float b, float da, float db) {
    if (x < da) return da > 0.0 ? x * (a / da) : 0.0;
    float mid_end = dst_len - db;
    if (x > mid_end) return db > 0.0 ? (src_len - b) + (x - mid_end) * (b / db) : src_len;
    return a + (x - da) * ((src_len - a - b) / max(mid_end - da, 1e-6));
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

void main() {
    bool bake = pc.z < -0.5;
    vec2 frag_px = bake ? gl_FragCoord.xy : gl_FragCoord.xy + pc.zw;
    vec4 rect = prims[inst].rect;
    uvec4 meta = prims[inst].meta;
    float clip_cov = 1.0;
    if (CLIP) {
        clip_cov = clip_coverage(meta.z, frag_px);
        if (clip_cov <= 0.0) discard;
    }
    uint kind = meta.x & 255u, flags = (meta.x >> 8) & 255u, s3 = meta.y * 3u;
    float param = float(meta.x >> 16) / 256.0, payload = uintBitsToFloat(meta.w);
    vec4 fill = styles[s3];
    vec2 hs = rect.zw * 0.5;
    vec4 col = vec4(0.0);
    if (kind == 0u) {
        // payload >= 1: OKLab ramp, code = floor(payload) - 1 = row * 4 + dir.
        if (payload >= 1.0) {
            gradient = true;
            float code = floor(payload) - 1.0, row = floor(code / 4.0), dir = code - row * 4.0;
            vec2 luv = clamp((local_px + hs) / max(rect.zw, vec2(1.0)), 0.0, 1.0);
            float t = dir < 0.5 ? luv.x : dir < 1.5 ? luv.y : dir < 2.5 ? 0.5 * (luv.x + luv.y) : clamp(length(luv * 2.0 - 1.0), 0.0, 1.0);
            // Texel i holds the ramp at t = i / 255: map t onto texel centres.
            fill = textureLod(color_ramp, vec2((t * 255.0 + 0.5) / 256.0, (row + 0.5) / 256.0), 0.0);
        }
        vec4 f = premul(fill), spec = styles[s3 + 2u];
        float r = min(param, min(hs.x, hs.y)), bw = float(flags) / 16.0;
        vec2 q = abs(local_px) - hs;
        float sd = r > 0.0 ? sd_box(local_px, hs, r) : max(q.x, q.y), a_mid = aa(sd);
        vec4 c = f * a_mid;
        if (bw > 0.0) {
            vec4 b = premul(styles[s3 + 1u]);
            float a_in = aa(sd + bw);
            c = f * (a_mid - (a_mid - a_in) * b.a) + b * (a_mid - a_in);
        }
        if (spec.a > 0.0) {
            float rim = local_px.y + hs.y < 1.5 ? spec.a * clamp(1.0 - abs(sd + 0.5), 0.0, 1.0) : 0.0;
            c = vec4(spec.rgb * rim, rim) * a_mid + c * (1.0 - rim);
        }
        col = c;
    } else if (kind == 1u) {
        float start = -2.35619449, sweep = clamp(payload, 0.0, 1.0) * 4.71238898;
        if ((flags & 4u) != 0u) {
            start = (float(meta.w & 65535u) / 65535.0 * 2.0 - 1.0) * PI;
            sweep = (float(meta.w >> 16) - 16384.0) / 15360.0 * TAU;
        }
        float cov = 0.0;
        if (abs(sweep) > 1e-5) {
            if ((flags & 8u) != 0u) {
                cov = clamp(0.5 - sd_wedge(local_px, start, sweep, min(hs.x, hs.y)), 0.0, 1.0);
            } else {
                float rb = max(param, 1.0) * 0.5, weight = min(param, 1.0), ra = max(min(hs.x, hs.y) - rb, 0.5);
                cov = clamp(0.5 - sd_arc(local_px, start, sweep, ra, rb, (flags & 1u) != 0u), 0.0, 1.0) * weight;
            }
        }
        vec4 c = (flags & 2u) != 0u ? path_paint(s3, frag_px) : fill;
        float a = clamp(c.a, 0.0, 1.0) * cov;
        col = vec4(c.rgb * a, a);   // rgb is not clamped: HDR emissive rings feed the bloom.
    } else if (kind == 2u) {
        // Cached glyphs (flags & 1) read the GPU-baked coverage atlas; misses (pc.z > 2.5) bake into it,
        // and uncached oversized glyphs evaluate `glyph_coverage` inline via the single call site below.
        uint g = meta.w;
        if (!bake && (flags & 1u) != 0u) {
            ivec2 atl = ivec2(int(g & 65535u), int(g >> 16));
            ivec2 loc = ivec2(floor(frag_px)) - ivec2(floor(rect.xy));
            ivec2 sz = ivec2(rect.zw);
            float cov = 0.0;
            if (loc.x >= 0 && loc.y >= 0 && loc.x < sz.x && loc.y < sz.y) {
                ivec2 tc = clamp(atl + loc, ivec2(0), ivec2(GLYPH_ATLAS_SIDE - 1));
                cov = texelFetch(glyph_atlas, tc, 0).r;
            }
            col = premul(fill) * cov;
        } else {
            vec4 bb = gc(g);
            float sc = bake ? fill.z : styles[s3 + 1u].x;
            vec2 off = bake ? fill.xy : vec2(0.5);
            vec2 pen = vec2(rect.x + off.x - bb.x * sc, rect.y + off.y + bb.w * sc);
            float cov = glyph_coverage(g, pen, sc, floor(frag_px));
            if (bake) { o = vec4(cov, 0.0, 0.0, 1.0); return; }
            col = premul(fill) * cov;
        }
    } else if (kind == 3u) {
        col = vec4(0.0); // backdrop effects run via post.frag mode 13
    } else if (kind == 4u) {
        vec2 p = frag_px;
        vec4 sbox = styles[s3 + 1u], srad = styles[s3 + 2u];
        float sigma = max(payload, 0.0);
        bool inset = (flags & 1u) != 0u;
        float outer = inset ? aa(sd_box_r4(local_px, hs, styles[s3 + 3u])) : 1.0;
        float cov = outer > 0.0 ? shadow_erf_box(p - sbox.xy, sbox.zw, srad, sigma) : 0.0;
        if (inset) cov = outer * (1.0 - cov);
        float a = clamp(fill.a, 0.0, 1.0) * cov;
        col = vec4(fill.rgb * a, a);
    } else if (kind == 6u) {
        // Header [border width, k, plate count, n] + [border rgba] + [inset, outset, border_style+1, 0]; plates follow.
        vec2 p = frag_px;
        vec4 hd = styles[meta.w * 3u], bh = styles[meta.w * 3u + 2u];
        float d = 1e30;
        for (uint i = 0u; i < uint(hd.z); i++) {
            uint q = (meta.w + 1u + i) * 3u;
            float di = sd_box_ex(p - styles[q].xy, styles[q].zw, styles[q + 1u], hd.w);
            d = i == 0u ? di : smin_poly(d, di, hd.y);
        }
        vec4 f = premul(path_paint(s3, p));
        if (hd.x > 0.0) {
            vec4 b = premul(bh.z > 0.5 ? path_paint((uint(bh.z) - 1u) * 3u, p) : styles[meta.w * 3u + 1u]);
            float a_in = aa(d + bh.x), a_mid = aa(d), a_out = aa(d - bh.y);
            col = f * (a_mid - (a_mid - a_in) * b.a) + b * (a_out - a_in);
        } else {
            col = f * aa(d);
        }
    } else if (kind == 7u) {
        vec2 shift = styles[s3 + 2u].zw;
        vec2 p = frag_px - shift, lo = floor(frag_px) - shift;
        bool persist = (flags & 4u) != 0u;
        // n = 65535: a wide tile (morf-gpu `WIDE_COUNT`); its count heads the list and the records follow.
        uint n = meta.x >> 16, first = meta.w;
        if (n == 65535u) { n = uint((persist ? records[first * 3u] : styles[first * 3u]).x); first += 1u; }
        float a = 0.0;
        if (n == 0u) a = 1.0;
        else if ((flags & 1u) == 0u) {
            for (uint i = 0u; i < n; i++) {
                uint r = (first + i) * 3u;
                vec4 e = persist ? records[r] : styles[r];
                float tag = persist ? records[r + 2u].x : styles[r + 2u].x;
                a += tag < 0.5 ? edge_area(e, lo) : e.z * max(min(e.y, lo.y + 1.0) - max(e.x, lo.y), 0.0);
            }
            a = (flags & 2u) != 0u ? (1.0 - abs(mod(abs(a), 2.0) - 1.0)) : min(abs(a), 1.0);
        } else {
            for (uint i = 0u; i < n; i++) {
                uint r = (first + i) * 3u;
                vec4 v0 = persist ? records[r] : styles[r];
                vec4 v1 = persist ? records[r + 1u] : styles[r + 1u];
                vec4 v2 = persist ? records[r + 2u] : styles[r + 2u];
                float sd;
                if (v2.x < 2.5) {
                    float ra = max(v1.x, 0.5), rb = max(v1.y, 0.5);
                    sd = sd_capsule(p, v0.xy, v0.zw, ra, rb);
                    float l0 = length(v1.zw);
                    if (l0 > 0.0) sd = max(sd, dot(p - v0.xy, v1.zw / l0) - (l0 - ra - 1.0));
                    float l1 = length(v2.zw);
                    if (l1 > 0.0) sd = max(sd, dot(p - v0.zw, v2.zw / l1) - (l1 - rb - 1.0));
                } else sd = sd_quad(p, v0, v1);
                a = max(a, clamp(0.5 - sd, 0.0, 1.0) * v2.y);
            }
        }
        col = premul(path_paint(s3, frag_px)) * a;
    } else if (kind == 8u) {
        vec2 p = frag_px;
        uint n = meta.x >> 16, first = meta.w;
        if (n == 65535u) { n = uint(styles[first].x); first += 1u; }
        n = max(n, 1u);
        if ((flags & 1u) != 0u) {
            float base = styles[s3 + 2u].x;
            float y0 = sample_graph_y(first, n, p.x - 0.5, rect.x, rect.z);
            float y1 = sample_graph_y(first, n, p.x + 0.5, rect.x, rect.z);
            float cb = clamp(p.y + 0.5 - base, 0.0, 1.0), pos_c = 0.0, neg_c = 0.0;
            if ((y0 < base && y1 > base) || (y0 > base && y1 < base)) {
                float tc = (base - y0) / (y1 - y0);
                if (y0 < base) {
                    pos_c = tc * max(trapezoid_cov(p.y, y0, base) - cb, 0.0);
                    neg_c = (1.0 - tc) * max(cb - trapezoid_cov(p.y, base, y1), 0.0);
                } else {
                    neg_c = tc * max(cb - trapezoid_cov(p.y, y0, base), 0.0);
                    pos_c = (1.0 - tc) * max(trapezoid_cov(p.y, base, y1) - cb, 0.0);
                }
            } else {
                float ca = trapezoid_cov(p.y, y0, y1);
                pos_c = max(ca - cb, 0.0);
                neg_c = max(cb - ca, 0.0);
            }
            col = premul(fill) * pos_c + premul(styles[s3 + 1u]) * neg_c;
        } else {
            uint c = min(uint(max(floor((p.x - rect.x) * float(n) / rect.z), 0.0)), n - 1u);
            vec4 sp = styles[first + c];
            float t = floor(p.y), cp = clamp(min(sp.y, t + 1.0) - max(sp.x, t), 0.0, 1.0), cr = clamp(min(sp.w, t + 1.0) - max(sp.z, t), 0.0, 1.0);
            vec4 pk = premul(fill) * cp, rm = premul(styles[s3 + 1u]) * cr;
            col = rm + pk * (1.0 - rm.a);
        }
    } else if (kind == 9u) {
        vec4 tint = styles[s3], tx = styles[s3 + 1u], io = styles[s3 + 2u];
        vec2 p = frag_px, lo = floor(p);
        bool lin = (flags & 1u) != 0u, ext = (flags & 2u) != 0u, has_tm = (flags & 4u) != 0u;
        uint e3 = meta.w * 3u;
        vec4 tm = vec4(0.0);
        if (has_tm) tm = styles[ext ? (e3 + 6u) : e3];
        vec4 img_r = ext ? styles[e3] : rect;
        vec2 uv;
        if (ext && styles[e3 + 5u].y > 0.5) {
            vec4 ss = styles[e3 + 3u], sd = styles[e3 + 4u];
            uv = vec2(slice_axis(p.x - img_r.x, img_r.z, tx.z, ss.x, ss.y, sd.x, sd.y),
                      slice_axis(p.y - img_r.y, img_r.w, tx.w, ss.z, ss.w, sd.z, sd.w));
        } else {
            uv = (p - img_r.xy) * tx.zw / max(img_r.zw, vec2(1e-6));
        }
        vec4 pm;
        if (!lin) {
            pm = premul(img_texel(tx, io, clamp(floor(uv), vec2(0.0), tx.zw - 1.0), has_tm, tm));
        } else {
            vec2 fc = clamp(uv - 0.5, vec2(0.0), max(tx.zw - 1.0, vec2(0.0)));
            vec2 i0 = floor(fc), i1 = min(i0 + 1.0, tx.zw - 1.0), f = fc - i0;
            vec4 c00 = premul(img_texel(tx, io, i0, has_tm, tm)), c10 = premul(img_texel(tx, io, vec2(i1.x, i0.y), has_tm, tm));
            vec4 c01 = premul(img_texel(tx, io, vec2(i0.x, i1.y), has_tm, tm)), c11 = premul(img_texel(tx, io, i1, has_tm, tm));
            pm = mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
        }
        pm *= premul(tint);
        float cov;
        if (ext && styles[e3 + 5u].x > 0.5) {
            vec4 cr = styles[e3 + 1u];
            vec2 ic = clamp(min(lo + 1.0, img_r.xy + img_r.zw) - max(lo, img_r.xy), 0.0, 1.0);
            cov = ic.x * ic.y * aa(sd_box_ex(p - (cr.xy + cr.zw * 0.5), cr.zw * 0.5, styles[e3 + 2u], 2.0));
        } else {
            vec2 vc = clamp(min(lo + 1.0, rect.xy + rect.zw) - max(lo, rect.xy), 0.0, 1.0);
            cov = vc.x * vc.y;
        }
        col = pm * cov;
    }
    if (LDR && gradient && col.a > 1e-6) {
        // The present pass's IGN dither, applied before the target's sRGB encode rounds: +-half an 8-bit step in sRGB.
        vec3 s = clamp(col.rgb / col.a, 0.0, 1.0);
        vec3 e = mix(1.055 * pow(s, vec3(1.0 / 2.4)) - 0.055, s * 12.92, lessThanEqual(s, vec3(0.0031308)));
        e = clamp(e + (fract(52.982918 * fract(dot(floor(frag_px), vec2(0.06711056, 0.00583715)))) - 0.5) / 255.0, 0.0, 1.0);
        col = vec4(mix(pow((e + 0.055) / 1.055, vec3(2.4)), e / 12.92, lessThanEqual(e, vec3(0.04045))) * col.a, col.a);
    }
    if (CLIP) col *= clip_cov;
    o = col;
}
