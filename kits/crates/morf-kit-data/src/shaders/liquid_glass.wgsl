// Liquid glass backdrop refraction, 3-tap RGB chromatic dispersion, and Fresnel specular rim.
// Purely spatial (zero time reads -> 0-Hz idle when static) and uses only `sample(uv)` so all
// four backends (SPIR-V, MSL, HLSL, CPU) execute identically.
struct Params {
    // [corner_radius_px, bevel_width_px, effective_blur_sigma_px, max_refract_logical_px]
    geom: vec4<f32>,
    // [refract_logical_px, dispersion_logical_px, rim_strength, is_light]
    optics: vec4<f32>,
    // Linear translucent glass body tint (RGB + alpha).
    tint: vec4<f32>,
    // Linear Fresnel rim highlight colour (RGB + alpha).
    rim_col: vec4<f32>,
    // Optional exact widget bounds in logical px: [rect.x, rect.y, rect.w, rect.h] (rw <= 0 = unset).
    bounds: vec4<f32>,
    // [clip_x0_logical, clip_y0_logical, viewport_w_logical, viewport_h_logical]
    clip_bounds: vec4<f32>,
}

fn sd_rbox(p: vec2<f32>, half_size: vec2<f32>, r: f32) -> f32 {
    let q = abs(p) - (half_size - vec2<f32>(r, r));
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn clamp_offset(off: vec2<f32>, limit: f32) -> vec2<f32> {
    let len = length(off);
    if len <= limit || len < 1e-5 {
        return off;
    }
    return off * (limit / len);
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    // Respect actual positive render scale (including sub-1x such as 0.5x) so displacement
    // stays strictly within MORF's declared `reach * scale` capture window.
    let scale = max(in.scale, 1e-4);

    // Match `EffectChain::reach_px` + `morf_gpu::backdrop_effect_region` exact device-px padding
    // (`MAX_EFFECT_REACH = 512.0` px; blur reaches `ceil(sigma_dev * 3.0)` when `sigma_dev >= 0.25`;
    // custom effect reach contributes `ceil(12.0 * scale)`).
    let blur_dev = max(p.geom.z, 0.0) * scale;
    let blur_reach = select(0.0, min(ceil(blur_dev * 3.0), 512.0), blur_dev >= 0.25);
    let custom_reach = ceil(12.0 * scale);
    let reach_pad = ceil(clamp(blur_reach + custom_reach, 0.0, 512.0));

    var hs = vec2<f32>(0.5, 0.5);
    var q = vec2<f32>(0.0, 0.0);
    if p.bounds.z > 0.0 && p.bounds.w > 0.0 {
        // Exact widget bounds relative to the viewport- and ancestor-clip-intersected capture window
        // (matching `compositor.rs::backdrop_effect_region`).
        let rx = p.bounds.x * scale;
        let ry = p.bounds.y * scale;
        let rw = max(p.bounds.z * scale, 1.0);
        let rh = max(p.bounds.w * scale, 1.0);
        let vw = max(p.clip_bounds.z * scale, 1.0);
        let vh = max(p.clip_bounds.w * scale, 1.0);
        let clip_x0 = clamp(p.clip_bounds.x * scale, 0.0, vw);
        let clip_y0 = clamp(p.clip_bounds.y * scale, 0.0, vh);
        let x0 = clamp(floor(max(rx - 1.0, clip_x0)), 0.0, vw);
        let y0 = clamp(floor(max(ry - 1.0, clip_y0)), 0.0, vh);
        let sx0 = max(x0 - reach_pad, 0.0);
        let sy0 = max(y0 - reach_pad, 0.0);
        let center = vec2<f32>(rx + rw * 0.5 - sx0, ry + rh * 0.5 - sy0);
        hs = vec2<f32>(rw * 0.5, rh * 0.5);
        q = in.local - center;
    } else {
        // Unclipped fallback: subtract exact symmetric 1 px AA margin + reach padding (no 0.25 cap
        // that would distort small panels).
        let sym_inset = 1.0 + reach_pad;
        hs = max(in.size * 0.5 - vec2<f32>(sym_inset, sym_inset), vec2<f32>(0.5, 0.5));
        q = in.local - in.size * 0.5;
    }

    let min_half = min(hs.x, hs.y);
    let rad = clamp(p.geom.x * scale, 0.0, min_half);
    let sd = sd_rbox(q, hs, rad);
    let edge_dist = max(-sd, 0.0);

    // Central-difference analytic normal of the rounded-rect SDF (smooth at straight edges & corners).
    let eps = min(0.5, max(min_half * 0.25, 0.125));
    let gx = sd_rbox(q + vec2<f32>(eps, 0.0), hs, rad) - sd_rbox(q - vec2<f32>(eps, 0.0), hs, rad);
    let gy = sd_rbox(q + vec2<f32>(0.0, eps), hs, rad) - sd_rbox(q - vec2<f32>(0.0, eps), hs, rad);
    let g_len = length(vec2<f32>(gx, gy));
    let n2 = select(vec2<f32>(0.0, -1.0), vec2<f32>(gx, gy) / max(g_len, 1e-5), g_len > 1e-4);

    // Curved convex bevel profile: steepest at the rim, flat across the interior.
    let bevel_px = clamp(p.geom.y * scale, min(1.0 * scale, min_half), max(min_half, 0.5));
    let bevel_t = 1.0 - smoothstep(0.0, bevel_px, edge_dist);
    let slope = bevel_t * bevel_t * (3.0 - 2.0 * bevel_t);

    let nz = sqrt(max(1.0 - slope * slope * 0.4225, 0.12));
    let n3 = normalize(vec3<f32>(n2.x * slope * 0.65, n2.y * slope * 0.65, nz));

    // Bounded Snell-like refraction + 3-tap RGB chromatic dispersion strictly inside `reach * scale`.
    let max_px = min(max(p.geom.w, 0.0) * scale, min(in.size.x, in.size.y) * 0.45);
    let refract_px = clamp(p.optics.x, 0.0, 11.5) * scale;
    let disp_px = clamp(p.optics.y, 0.0, 4.0) * scale;

    let base_off = -n2 * (slope * refract_px);
    let chroma_off = n2 * (slope * disp_px);

    let inv_size = vec2<f32>(1.0 / max(in.size.x, 1.0), 1.0 / max(in.size.y, 1.0));
    let uv_r = clamp(in.uv + clamp_offset(base_off + chroma_off, max_px) * inv_size, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
    let uv_g = clamp(in.uv + clamp_offset(base_off, max_px) * inv_size, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
    let uv_b = clamp(in.uv + clamp_offset(base_off - chroma_off, max_px) * inv_size, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));

    let tap_r = sample(uv_r);
    let tap_g = sample(uv_g);
    let tap_b = sample(uv_b);

    // Reconcile independently premultiplied RGB taps so transparent boundaries never emit
    // `rgb > a`, while opaque backdrops retain exact `alpha == 1.0`.
    let a_r = clamp(tap_r.a, 0.0, 1.0);
    let a_g = clamp(tap_g.a, 0.0, 1.0);
    let a_b = clamp(tap_b.a, 0.0, 1.0);
    let ref_a = max(max(a_r, a_g), a_b);
    let ref_rgb = vec3<f32>(
        clamp(tap_r.r, 0.0, a_r),
        clamp(tap_g.g, 0.0, a_g),
        clamp(tap_b.b, 0.0, a_b)
    );

    // Top-left studio overhead key specular + Fresnel rim highlight.
    let key_l = normalize(vec3<f32>(-0.55, -0.72, 0.42));
    let view_v = vec3<f32>(0.0, 0.0, 1.0);
    let half_v = normalize(key_l + view_v);
    let spec_key = pow(max(dot(n3, half_v), 0.0), 22.0) * bevel_t;

    let rim_width = max(2.2 * scale, 0.75);
    let rim_band = (1.0 - smoothstep(0.0, rim_width, edge_dist)) * smoothstep(-1.0, 0.5, -sd);
    let tl_bias = clamp(dot(n2, vec2<f32>(-0.65, -0.76)) * 0.5 + 0.5, 0.0, 1.0);
    let one_m_nz = clamp(1.0 - n3.z, 0.0, 1.0);
    let fresnel = one_m_nz * one_m_nz * one_m_nz;

    let rim_strength = clamp(p.optics.z, 0.0, 1.5);
    let rim_amt = clamp(
        (rim_band * (0.28 + 0.72 * tl_bias) + spec_key * 0.55 + fresnel * bevel_t * 0.35) * rim_strength,
        0.0,
        1.0
    );

    // Porter-Duff src-over of premultiplied glass body tint over reconciled refracted backdrop.
    let tint_a = clamp(p.tint.a, 0.0, 1.0);
    let tint_pm = clamp(p.tint.rgb, vec3<f32>(0.0, 0.0, 0.0), vec3<f32>(1.0, 1.0, 1.0)) * tint_a;
    let body_rgb = tint_pm + ref_rgb * (1.0 - tint_a);
    let out_a = clamp(tint_a + ref_a * (1.0 - tint_a), 0.0, 1.0);

    // Subtle dark counter-edge on light themes keeps the rim crisp against bright grounds.
    let counter_rim = rim_band * (1.0 - tl_bias) * 0.14 * rim_strength * p.optics.w;
    let rim_rgb = clamp(p.rim_col.rgb, vec3<f32>(0.0, 0.0, 0.0), vec3<f32>(1.0, 1.0, 1.0));
    let lit_rgb = body_rgb * (1.0 - counter_rim) + rim_rgb * (clamp(p.rim_col.a, 0.0, 1.0) * rim_amt * out_a);

    // Strictly enforce premultiplied linear RGBA invariant: 0 <= r, g, b <= out_a <= 1.
    return vec4<f32>(clamp(lit_rgb, vec3<f32>(0.0, 0.0, 0.0), vec3<f32>(out_a, out_a, out_a)), out_a);
}
