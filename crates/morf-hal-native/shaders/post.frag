#version 450
// Post chain, layer effects, and backdrop effects over premultiplied linear RGBA16F targets.
// Modes 0..3: frame-wide Dual-Kawase bloom + HDR present.
// Modes 4..13: unified layer/backdrop effect chain (copy, 2x2 downsample, separable Gaussian / Visage 5-tap,
//   exact bilinear upsample/blend, Visage bloom threshold, bloom add, glow/shadow under-composite,
//   4x5 affine ColorMatrix, layer composite w/ opacity+tail-matrix+alpha-mask+blend, backdrop SDF composite).
layout(set = 0, binding = 0) uniform sampler2D src;
layout(set = 0, binding = 1) uniform sampler2D aux;
layout(std430, set = 0, binding = 2) readonly buffer Styles { vec4 styles[]; };
layout(set = 0, binding = 3) uniform sampler2D color_ramp;
layout(push_constant) uniform Push { vec4 a; vec4 b; } pc;
layout(location = 0) out vec4 o;

const float TAU = 6.28318530718;

vec3 tap(vec2 uv) { return textureLod(src, uv, 0.0).rgb; }

int wrap_idx(int i, int n, bool mirror) {
    if (n <= 1) return 0;
    if (!mirror) return clamp(i, 0, n - 1);
    int p = 2 * n;
    int m = ((i % p) + p) % p;
    return m >= n ? (p - 1 - m) : m;
}

vec4 sample_bilerp(sampler2D tex, ivec2 sz, vec2 uv, bool mirror) {
    vec2 p = uv * vec2(sz) - vec2(0.5);
    vec2 fl = floor(p);
    vec2 f = p - fl;
    int x0 = wrap_idx(int(fl.x), sz.x, mirror), x1 = wrap_idx(int(fl.x) + 1, sz.x, mirror);
    int y0 = wrap_idx(int(fl.y), sz.y, mirror), y1 = wrap_idx(int(fl.y) + 1, sz.y, mirror);
    vec4 c00 = texelFetch(tex, ivec2(x0, y0), 0), c10 = texelFetch(tex, ivec2(x1, y0), 0);
    vec4 c01 = texelFetch(tex, ivec2(x0, y1), 0), c11 = texelFetch(tex, ivec2(x1, y1), 0);
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

vec4 fetch_zero(sampler2D tex, ivec2 sz, int x, int y) {
    if (x < 0 || y < 0 || x >= sz.x || y >= sz.y) return vec4(0.0);
    return texelFetch(tex, ivec2(x, y), 0);
}

vec4 sample_bilerp_zero(sampler2D tex, ivec2 sz, vec2 p_px) {
    vec2 p = p_px - vec2(0.5);
    vec2 fl = floor(p);
    vec2 f = p - fl;
    int x0 = int(fl.x), y0 = int(fl.y);
    vec4 c00 = fetch_zero(tex, sz, x0, y0), c10 = fetch_zero(tex, sz, x0 + 1, y0);
    vec4 c01 = fetch_zero(tex, sz, x0, y0 + 1), c11 = fetch_zero(tex, sz, x0 + 1, y0 + 1);
    return mix(mix(c00, c10, f.x), mix(c01, c11, f.x), f.y);
}

vec4 apply_color_matrix(vec4 pm, uint base) {
    float a = clamp(pm.a, 0.0, 1.0);
    vec4 s = vec4(a > 1e-6 ? pm.rgb / a : vec3(0.0), a);
    vec4 off = styles[base + 4u];
    vec4 res = vec4(
        dot(styles[base + 0u], s) + off.x,
        dot(styles[base + 1u], s) + off.y,
        dot(styles[base + 2u], s) + off.z,
        clamp(dot(styles[base + 3u], s) + off.w, 0.0, 1.0)
    );
    return vec4(res.rgb * res.a, res.a);
}

float mask_alpha(uint base, vec2 p) {
    vec4 bd = styles[base];
    if (p.x < bd.x || p.x >= bd.x + bd.z || p.y < bd.y || p.y >= bd.y + bd.w) return 0.0;
    vec4 auxv = styles[base + 3u], g = styles[base + 2u];
    if (auxv.x < 0.5) return clamp(styles[base + 1u].a, 0.0, 1.0);
    float t;
    if (auxv.x < 1.5) { vec2 d = g.zw - g.xy; float l = dot(d, d); t = l <= 1e-12 ? 0.0 : clamp(dot(p - g.xy, d) / l, 0.0, 1.0); }
    else if (auxv.x < 2.5) { t = g.z <= 1e-12 ? 1.0 : clamp(length(p - g.xy) / g.z, 0.0, 1.0); }
    else { vec2 d = p - g.xy; t = mod(atan(d.y, d.x) - g.z, TAU) / TAU; }
    return clamp(textureLod(color_ramp, vec2((t * 255.0 + 0.5) / 256.0, (auxv.y + 0.5) / 256.0), 0.0).a, 0.0, 1.0);
}

vec4 blend_premul(vec4 s, vec4 d, int mode) {
    if (mode == 1) return s;
    if (mode == 2) return s + d;
    if (mode == 3) return vec4(d.rgb - s.rgb, d.a);
    if (mode == 4) return vec4(s.rgb * d.rgb + d.rgb * (1.0 - s.a) + s.rgb * (1.0 - d.a), s.a * (1.0 - d.a) + d.a);
    if (mode == 5) return vec4(s.rgb + d.rgb * (1.0 - s.rgb), s.a + d.a * (1.0 - s.a));
    if (mode == 6) return vec4(d.rgb, s.a + d.a * (1.0 - s.a));
    if (mode == 7) return vec4(d.rgb, d.a - s.a);
    if (mode == 8) return d * s.a;
    // mode == 9: Overlay (separable)
    float sa = clamp(s.a, 0.0, 1.0), da = clamp(d.a, 0.0, 1.0);
    float inv_sa = 1.0 - sa, inv_da = 1.0 - da;
    vec3 cs = sa > 1e-6 ? clamp(s.rgb / sa, vec3(0.0), vec3(1.0)) : vec3(0.0);
    vec3 cd = da > 1e-6 ? clamp(d.rgb / da, vec3(0.0), vec3(1.0)) : vec3(0.0);
    vec3 bl = mix(1.0 - 2.0 * (1.0 - cd) * (1.0 - cs), 2.0 * cd * cs, lessThanEqual(cd, vec3(0.5)));
    return vec4(inv_da * s.rgb + inv_sa * d.rgb + sa * da * bl, sa + d.a * inv_sa);
}

float sd_box_ex(vec2 p, vec2 h, vec4 radii) {
    float r = p.x >= 0.0 ? (p.y >= 0.0 ? radii.z : radii.y) : (p.y >= 0.0 ? radii.w : radii.x);
    vec2 q = abs(p) - (h - vec2(r));
    return length(max(q, vec2(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

float aa(float sd) { float t = clamp(0.5 - sd, 0.0, 1.0); return t * t * (3.0 - 2.0 * t); }

void main() {
    int mode = int(pc.a.z + 0.5);
    ivec2 q = ivec2(floor(gl_FragCoord.xy));
    if (mode <= 1) {
        vec2 t = pc.a.xy, uv = gl_FragCoord.xy * t, h = 0.5 * t, d = vec2(h.x, -h.y);
        vec3 s = (tap(uv) * 4.0 + tap(uv - h) + tap(uv + h) + tap(uv + d) + tap(uv - d)) * 0.125;
        if (mode == 0) { float m = max(max(s.r, s.g), s.b); s *= clamp((m - pc.a.w) / max(m, 1e-4), 0.0, 1.0); }
        o = vec4(s, 0.0);
    } else if (mode == 2) {
        vec2 t = pc.a.xy, uv = gl_FragCoord.xy * t, h = t, d = vec2(h.x, -h.y);
        vec3 s = tap(uv + vec2(2.0 * h.x, 0.0)) + tap(uv - vec2(2.0 * h.x, 0.0)) + tap(uv + vec2(0.0, 2.0 * h.y)) + tap(uv - vec2(0.0, 2.0 * h.y))
            + 2.0 * (tap(uv + h) + tap(uv - h) + tap(uv + d) + tap(uv - d));
        o = vec4(s / 12.0, 0.0);
    } else if (mode == 3) {
        vec2 uv = gl_FragCoord.xy * pc.a.xy;
        vec4 raw = textureLod(src, uv, 0.0);
        float alpha = clamp(raw.a, 0.0, 1.0);
        vec3 straight = alpha > 1e-6 ? max(raw.rgb, vec3(0.0)) / alpha : vec3(0.0);
        vec3 glow = max(textureLod(aux, uv, 0.0).rgb, vec3(0.0)) * pc.b.x;
        vec3 hdr = max(straight * pc.b.y + glow, vec3(0.0));
        vec3 over = max(hdr - 0.95, vec3(0.0));
        vec3 c = clamp(mix(hdr, 0.95 + 0.05 * (over / (0.05 + over)), greaterThan(hdr, vec3(0.95))), 0.0, 1.0);
        if (pc.b.w > 0.5) c = mix(1.055 * pow(c, vec3(1.0 / 2.4)) - 0.055, c * 12.92, lessThanEqual(c, vec3(0.0031308)));
        if (pc.b.z > 0.0) c = clamp(c + (fract(52.982918 * fract(dot(floor(gl_FragCoord.xy), vec2(0.06711056, 0.00583715)))) - 0.5) * pc.b.z, 0.0, 1.0);
        float out_a = max(alpha, clamp(max(glow.r, max(glow.g, glow.b)), 0.0, 1.0));
        if (pc.a.w > 0.5) c *= out_a;
        o = vec4(c, out_a);
    } else if (mode == 4) {
        ivec2 p = q + ivec2(pc.b.xy);
        ivec2 sz = ivec2(pc.a.xy);
        o = (sz.x > 0 && sz.y > 0) ? fetch_zero(src, sz, p.x, p.y) : texelFetch(src, p, 0);
    } else if (mode == 5) {
        ivec2 sz = ivec2(pc.a.xy);
        bool mirror = pc.a.w > 0.5;
        int x0 = wrap_idx(2 * q.x, sz.x, mirror), x1 = wrap_idx(2 * q.x + 1, sz.x, mirror);
        int y0 = wrap_idx(2 * q.y, sz.y, mirror), y1 = wrap_idx(2 * q.y + 1, sz.y, mirror);
        o = (texelFetch(src, ivec2(x0, y0), 0) + texelFetch(src, ivec2(x1, y0), 0)
            + texelFetch(src, ivec2(x0, y1), 0) + texelFetch(src, ivec2(x1, y1), 0)) * 0.25;
    } else if (mode == 6) {
        ivec2 sz = ivec2(pc.a.xy), ax = ivec2(pc.b.xy);
        bool mirror = pc.b.w > 0.5;
        if (pc.a.w < 0.0) {
            const float sw[5] = float[5](2.0 / 17.0, 4.0 / 17.0, 5.0 / 17.0, 4.0 / 17.0, 2.0 / 17.0);
            vec4 acc = vec4(0.0);
            for (int k = -2; k <= 2; k++) {
                ivec2 p = ivec2(wrap_idx(q.x + k * ax.x, sz.x, mirror), wrap_idx(q.y + k * ax.y, sz.y, mirror));
                acc += texelFetch(src, p, 0) * sw[k + 2];
            }
            o = acc;
        } else {
            int r = clamp(int(pc.b.z + 0.5), 1, 10);
            float inv2s2 = -0.5 / max(pc.a.w * pc.a.w, 1e-6);
            vec4 acc = vec4(0.0);
            float wsum = 0.0;
            for (int k = -r; k <= r; k++) {
                float wgt = exp(float(k * k) * inv2s2);
                ivec2 p = ivec2(wrap_idx(q.x + k * ax.x, sz.x, mirror), wrap_idx(q.y + k * ax.y, sz.y, mirror));
                acc += texelFetch(src, p, 0) * wgt;
                wsum += wgt;
            }
            o = acc / max(wsum, 1e-12);
        }
    } else if (mode == 7) {
        vec4 up = sample_bilerp(src, ivec2(pc.a.xy), gl_FragCoord.xy / pc.b.xy, pc.a.w > 0.5);
        o = pc.b.z > 0.25 ? (texelFetch(aux, q, 0) + up) * 0.5 : up;
    } else if (mode == 8) {
        vec4 c = max(texelFetch(src, q, 0), vec4(0.0));
        float v = max(max(c.r, c.g), c.b) + 1e-4;
        float m = max(0.0, 1.0 - pc.a.w / v);
        o = vec4(c.rgb * m, 0.0);
    } else if (mode == 9) {
        o = texelFetch(src, q, 0) + vec4(texelFetch(aux, q, 0).rgb * pc.a.w, 0.0);
    } else if (mode == 10) {
        vec4 orig = texelFetch(src, q, 0);
        float ba = sample_bilerp_zero(aux, ivec2(pc.a.xy), gl_FragCoord.xy - pc.b.xy).a;
        vec4 col = styles[uint(pc.b.z + 0.5)];
        float raw_a = ba * col.a * pc.a.w;
        vec4 under = vec4(col.rgb * raw_a, clamp(raw_a, 0.0, 1.0));
        o = orig + under * clamp(1.0 - orig.a, 0.0, 1.0);
    } else if (mode == 11) {
        o = apply_color_matrix(texelFetch(src, q, 0), uint(pc.a.w + 0.5));
    } else if (mode == 12) {
        ivec2 lq = q - ivec2(pc.a.xy);
        vec4 c = texelFetch(src, lq, 0);
        if (pc.b.x >= 0.0) c = apply_color_matrix(c, uint(pc.b.x + 0.5));
        if (pc.b.y >= 0.0) c *= mask_alpha(uint(pc.b.y + 0.5), gl_FragCoord.xy - pc.a.xy);
        c *= pc.a.w;
        int bm = int(pc.b.z + 0.5);
        o = (bm >= 2) ? blend_premul(c, texelFetch(aux, lq, 0), bm) : c;
    } else {
        uint base = uint(pc.a.w + 0.5);
        ivec2 lq = q - ivec2(pc.a.xy);
        vec4 blurred = texelFetch(src, lq, 0);
        vec4 meta = styles[base + 3u];
        if (meta.x >= 0.0) blurred = apply_color_matrix(blurred, uint(meta.x + 0.5));
        vec4 orig = texelFetch(aux, lq, 0);
        vec4 tint = styles[base];
        vec4 radii = styles[base + 1u];
        vec4 sh = styles[base + 2u];
        vec4 tinted = tint + blurred * (1.0 - tint.a);
        float cov = aa(sd_box_ex((gl_FragCoord.xy - pc.a.xy) - sh.xy, sh.zw, radii));
        o = mix(orig, tinted, cov);
    }
}
