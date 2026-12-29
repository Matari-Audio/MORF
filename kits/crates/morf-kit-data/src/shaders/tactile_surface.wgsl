// Procedural analytic brushed-metal / tactile machined surface fill.
// No texture allocation, zero time reads (0-Hz idle when static), and subtle contrast obeying
// MORF 2's flat tonal-plane law.
struct Params {
    // Base tonal plane colour (linear RGBA; `a` = surface opacity).
    base_col: vec4<f32>,
    // Emissive / proximity accent bounce colour (linear RGB; `a` = accent_strength 0..=1).
    accent_col: vec4<f32>,
    // [accent_pos.x, accent_pos.y, accent_radius_uv, grain_strength]
    accent_geom: vec4<f32>,
    // [brush_angle_rad, bevel_px, light_strength, is_light]
    finish: vec4<f32>,
}

fn hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1030));
    let d = dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * d);
}

fn vnoise(p: vec2<f32>) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    // Respect actual positive render scale (including sub-1x such as 0.5x):
    // - brushed streaks evaluate in logical px (`in.local / scale`) so grain pitch stays DPI-invariant;
    // - fine mineral speckle evaluates on the physical device pixel grid (`floor(in.local)`) so it
    //   stays crisp without aliasing or bloating at any scale.
    let scale = max(in.scale, 1e-4);
    let grain_amt = clamp(p.accent_geom.w, 0.0, 1.0);
    let light_amt = clamp(p.finish.z, 0.0, 1.0);
    let is_light = clamp(p.finish.w, 0.0, 1.0);

    // Anisotropic brushed micro-grain oriented along `brush_angle_rad` in logical px.
    let logical = in.local / scale;
    let angle = p.finish.x;
    let ca = cos(angle);
    let sa = sin(angle);
    let brush_u = logical.x * ca + logical.y * sa;
    let brush_v = -logical.x * sa + logical.y * ca;

    let streak_a = vnoise(vec2<f32>(brush_u * 0.035, brush_v * 0.78));
    let streak_b = vnoise(vec2<f32>(brush_u * 0.11 + 19.7, brush_v * 1.65 + 7.3));
    let speckle = hash21(floor(in.local)) - 0.5;
    let micro = (streak_a * 0.62 + streak_b * 0.38 - 0.5) * 0.048 + speckle * 0.012;

    // Fixed studio overhead key light: subtle vertical sheen + soft top-center pool.
    let rel_x = (in.uv.x - 0.5) * 2.0;
    let rel_y = (in.uv.y - 0.32) * 2.0;
    let pool = exp(-(rel_x * rel_x * 0.45 + rel_y * rel_y * 0.65));
    let overhead = (0.5 - in.uv.y) * 0.055 + (pool - 0.55) * 0.045;

    // Analytic bevel catchlight (top) and contact shadow (bottom) derived from `in.sdf`.
    let bevel_px = max(p.finish.y * scale, 0.5);
    let edge_dist = max(-in.sdf, 0.0);
    let rim_t = 1.0 - smoothstep(0.0, bevel_px, edge_dist);
    let top_catch = smoothstep(0.55, 0.0, in.uv.y) * rim_t;
    let bot_shadow = smoothstep(0.45, 1.0, in.uv.y) * rim_t;

    // Restrained tonal modulation so MORF 2 plane hierarchy remains calm and legible.
    let light_scale = mix(1.0, 0.65, is_light);
    let luma_mod = 1.0 + (micro * grain_amt + overhead * light_amt) * light_scale;
    var rgb = p.base_col.rgb * max(luma_mod, 0.0);

    // Top studio catchlight + bottom contact shadow.
    let catch_lift = mix(0.055, 0.035, is_light) * light_amt * top_catch;
    let shadow_cut = mix(0.24, 0.10, is_light) * light_amt * bot_shadow;
    rgb = rgb * (1.0 - shadow_cut) + vec3<f32>(catch_lift, catch_lift, catch_lift);

    // Optional restrained pointer-proximity / emissive-accent bounce tint (static/state-derived).
    let accent_strength = clamp(p.accent_col.a, 0.0, 1.0);
    if accent_strength > 0.0 {
        let aspect = in.size.x / max(in.size.y, 1.0);
        let delta = (in.uv - p.accent_geom.xy) * vec2<f32>(aspect, 1.0);
        let radius = max(p.accent_geom.z, 0.08);
        let dist2 = dot(delta, delta);
        let falloff = exp(-dist2 / (radius * radius) * 1.8);
        let grain_catch = 0.85 + 0.30 * streak_a;
        let bounce = falloff * grain_catch * accent_strength * 0.24;

        let dark_lit = rgb + p.accent_col.rgb * bounce;
        let light_lit = mix(rgb, p.accent_col.rgb, clamp(bounce * 0.90, 0.0, 0.28));
        rgb = mix(dark_lit, light_lit, is_light);
    }

    let alpha = clamp(p.base_col.a, 0.0, 1.0);
    return vec4<f32>(max(rgb, vec3<f32>(0.0, 0.0, 0.0)) * alpha, alpha);
}
