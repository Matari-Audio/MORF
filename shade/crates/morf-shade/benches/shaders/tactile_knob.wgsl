// Zero-loop O(1) physical knob with straight-down rectilinear micro-camera and finite overhead light.
struct Params {
    rel_height: vec4<f32>,
    rig:        vec4<f32>,
    light_xy:   vec4<f32>,
    arc_col:    vec4<f32>,
    body_col:   vec4<f32>,
}

fn hash12(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1030));
    let d = dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * d);
}

fn schlick5(x: f32) -> f32 {
    let x2 = x * x;
    return x2 * x2 * x;
}

fn ggx_spec(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, rough: f32, f0: vec3<f32>) -> vec3<f32> {
    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let ndv = max(dot(n, v), 0.001);
    let ndl = max(dot(n, l), 0.0);
    let a = max(rough * rough, 0.02);
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / (3.14159265 * denom * denom);
    let fres = f0 + (vec3<f32>(1.0) - f0) * schlick5(1.0 - max(dot(h, v), 0.0));
    let k = (rough + 1.0) * (rough + 1.0) * 0.125;
    let g = (ndv / (ndv * (1.0 - k) + k)) * (ndl / (ndl * (1.0 - k) + k));
    return (d * g * fres) / max(4.0 * ndv * ndl, 0.001) * ndl;
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let radius = max(p.rel_height.w, 1.0);
    let h_px   = max(p.rel_height.z, 0.0);
    let cam_d  = max(p.rig.x, h_px + 50.0);
    let l_z    = max(p.rig.y, h_px + 50.0);
    let l_rad  = max(p.rig.z, 1.0);
    let bevel  = clamp(p.rig.w, 0.02, 0.25);

    let q = (in.local - in.size * 0.5) / radius;
    let px = 1.0 / (radius * max(in.scale, 1.0));

    let rel_px = p.rel_height.xy;
    let cam_k  = h_px / (cam_d - h_px);
    let c1     = (rel_px * cam_k) / radius;
    let r1     = cam_d / (cam_d - h_px);

    let l_k    = h_px / (l_z - h_px);
    let s_off  = ((rel_px - p.light_xy.xy) * l_k) / radius;
    let penum  = clamp((l_rad * l_k) / radius, 0.06, 0.55);

    let v_dir = normalize(vec3<f32>(-rel_px.x, -rel_px.y, cam_d - h_px));
    let l_dir = normalize(vec3<f32>(p.light_xy.x - rel_px.x, p.light_xy.y - rel_px.y, l_z - h_px));
    let rim_l = normalize(vec3<f32>(rel_px.x * 0.3, rel_px.y * 0.3 + 220.0, 260.0));

    let s_len2 = dot(s_off, s_off);
    let t_s = select(0.0, clamp(dot(q, s_off) / max(s_len2, 1e-6), 0.0, 1.0), s_len2 > 1e-6);
    let d_cast = length(q - s_off * t_s) - 1.0;
    let cast_a = (1.0 - smoothstep(-penum * 0.35, penum, d_cast)) * 0.52;

    let d_base = length(q) - 1.0;
    let contact_a = (1.0 - smoothstep(-0.02, 0.14, d_base)) * 0.72;
    let shadow_a = clamp(max(cast_a, contact_a), 0.0, 0.88);

    let c1_len2 = dot(c1, c1);
    let t_wall = select(0.0, clamp(dot(q, c1) / max(c1_len2, 1e-6), 0.0, 1.0), c1_len2 > 1e-6);
    let w_center = c1 * t_wall;
    let w_rad = mix(1.0, r1, t_wall);
    let d_barrel = length(q - w_center) - w_rad;
    let barrel_mask = 1.0 - smoothstep(-px, px, d_barrel);

    let u = q - c1;
    let u_len = length(u);
    let r_cap = u_len / r1;
    let d_cap = u_len - r1;
    let cap_mask = 1.0 - smoothstep(-px, px, d_cap);

    let prox_boost = clamp((l_z * l_z) / max((l_z - h_px) * (l_z - h_px), 1.0), 1.0, 1.18);
    let grain = (hash12(in.local * in.scale) - 0.5) * 0.012;

    let w_off = q - w_center;
    let w_xy = w_off / max(length(w_off), 1e-5);
    let w_angle = atan2(w_xy.y, w_xy.x);
    let knurl = 0.90 + 0.10 * sin(w_angle * 64.0) * smoothstep(0.1, 0.85, t_wall);
    let n_wall = normalize(vec3<f32>(w_xy.x, w_xy.y, 0.16));
    let w_alb = (p.body_col.rgb * 0.72 + vec3<f32>(grain)) * knurl;
    let w_f0 = mix(vec3<f32>(0.04), w_alb * 4.5, p.body_col.a);
    let w_ao = mix(0.28, 1.0, smoothstep(0.0, 0.55, t_wall));
    let w_spec = ggx_spec(n_wall, v_dir, l_dir, 0.24, w_f0) * 1.4
               + ggx_spec(n_wall, v_dir, rim_l, 0.35, w_f0) * 0.35;
    let wall_rgb = (w_alb * (0.18 + 0.82 * max(dot(n_wall, l_dir), 0.0)) + w_spec) * w_ao * prox_boost;

    let r_hat = u / max(u_len, 1e-5);
    let raw_a = atan2(u.y, u.x);
    let norm_a = fract((raw_a - 2.3561945) / 6.2831853);
    let in_sweep = norm_a <= 0.75;
    let active_arc = in_sweep && (norm_a <= p.light_xy.z * 0.75);

    let outer_rim = smoothstep(1.0 - bevel - px, 1.0 - bevel * 0.35, r_cap);
    let trough_dist = abs(r_cap - 0.82) - 0.055;
    let in_trough = 1.0 - smoothstep(-px, px, trough_dist);

    var n_xy = -r_hat * (0.14 * r_cap);
    let trough_slope = clamp((r_cap - 0.82) / 0.06, -1.0, 1.0) * smoothstep(0.11, 0.04, abs(r_cap - 0.82));
    n_xy = mix(n_xy, r_hat * (0.65 * trough_slope), smoothstep(0.12, 0.06, abs(r_cap - 0.82)));
    n_xy = mix(n_xy, r_hat * 0.82, outer_rim);
    let n_cap = normalize(vec3<f32>(n_xy.x, n_xy.y, sqrt(max(1.0 - dot(n_xy, n_xy), 0.12))));

    let tang = vec2<f32>(-r_hat.y, r_hat.x);
    let h_cap = normalize(l_dir + v_dir);
    let aniso_t = 1.0 - abs(dot(tang, normalize(h_cap.xy + vec2<f32>(1e-4))));
    let aniso_t2 = aniso_t * aniso_t;
    let aniso = aniso_t2 * aniso_t2 * aniso_t2 * 0.06;

    let cap_metal = mix(p.body_col.a * 0.45, 0.92, outer_rim);
    let cap_rough = mix(0.36, 0.16, outer_rim);
    let cap_alb = mix(p.body_col.rgb + vec3<f32>(grain), vec3<f32>(0.16, 0.17, 0.19), outer_rim);
    let cap_f0 = mix(vec3<f32>(0.04), cap_alb * 3.0 + vec3<f32>(0.18), cap_metal);

    let cap_diff = cap_alb * (1.0 - cap_metal * 0.6) * (0.24 + 0.76 * max(dot(n_cap, l_dir), 0.0));
    let cap_spec = ggx_spec(n_cap, v_dir, l_dir, cap_rough, cap_f0) * (1.1 + 0.25 * p.light_xy.w)
                 + ggx_spec(n_cap, v_dir, rim_l, cap_rough + 0.12, cap_f0) * 0.30
                 + vec3<f32>(aniso) * (1.0 - outer_rim);

    let trough_base = vec3<f32>(0.008, 0.009, 0.012);
    let led_emit = select(vec3<f32>(0.02, 0.022, 0.026), p.arc_col.rgb * p.arc_col.a, active_arc);
    let led_core = smoothstep(0.055, 0.015, abs(r_cap - 0.82)) * select(0.0, 1.0, active_arc);
    let trough_rgb = mix(trough_base, led_emit * (0.75 + 0.65 * led_core), select(0.25, 1.0, in_sweep));

    let rim_bounce = p.arc_col.rgb * exp(-max(trough_dist, 0.0) * 16.0)
                   * select(0.0, 1.0, active_arc) * (0.22 + 0.35 * outer_rim) * p.arc_col.a;

    var cap_rgb = (cap_diff + cap_spec) * prox_boost + rim_bounce;
    cap_rgb = mix(cap_rgb, trough_rgb, in_trough);

    let body_mask = max(barrel_mask, cap_mask);
    let body_rgb = mix(wall_rgb, cap_rgb, cap_mask);
    let out_a = max(body_mask, shadow_a);
    let out_rgb = body_rgb * body_mask;
    return vec4<f32>(out_rgb, out_a);
}
