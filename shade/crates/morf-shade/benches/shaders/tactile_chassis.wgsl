// Pure-ALU procedural textured matte powder-coat chassis (Oren-Nayar diffuse + 2-octave stipple normals).
struct Params {
    base_col: vec4<f32>, // rgb: linear paint albedo, a: roughness (0.75..0.95 matte)
    rig:      vec4<f32>, // x: cam_dist px, y: light_z px, z: light_reaction (0..1), w: pool_falloff (0..1)
    light_xy: vec4<f32>, // xy: light center offset px, z: stipple_strength, w: micro_grain
}

fn hash21(p: vec2<f32>) -> f32 {
    let q = fract(p * vec2<f32>(0.1031, 0.1030));
    let d = dot(q, q.yx + 33.33);
    return fract((q.x + q.y) * d);
}

// Value noise + analytical spatial gradient (vec3(value, d/dx, d/dy)) in 1 pass -> zero finite-diff taps.
fn vnoise_grad(p: vec2<f32>) -> vec3<f32> {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let du = 6.0 * f * (1.0 - f);

    let a = hash21(i);
    let b = hash21(i + vec2<f32>(1.0, 0.0));
    let c = hash21(i + vec2<f32>(0.0, 1.0));
    let d = hash21(i + vec2<f32>(1.0, 1.0));

    let k1 = b - a;
    let k2 = c - a;
    let k3 = a - b - c + d;
    let val = a + k1 * u.x + k2 * u.y + k3 * u.x * u.y;
    let grad = du * vec2<f32>(k1 + k3 * u.y, k2 + k3 * u.x);
    return vec3<f32>(val, grad.x, grad.y);
}

fn schlick5(x: f32) -> f32 {
    let x2 = x * x;
    return x2 * x2 * x;
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let rel = in.local - in.size * 0.5;
    let cam_d = max(p.rig.x, 400.0);
    let l_z = max(p.rig.y, 200.0);
    let react = clamp(p.rig.z, 0.0, 1.0);
    let falloff = clamp(p.rig.w, 0.0, 1.0);

    // 2-octave powder-coat orange-peel + fine mineral stipple (analytical derivatives, zero loops)
    let px_pos = in.local * max(in.scale, 1.0);
    let macro_n = vnoise_grad(in.local * 0.14);
    let fine_n  = vnoise_grad(in.local * 0.58 + vec2<f32>(17.3, 41.9));
    let speckle = hash21(floor(px_pos)) - 0.5;

    let slope = (macro_n.yz * 0.45 + fine_n.yz * 0.55) * p.light_xy.z;
    let n = normalize(vec3<f32>(-slope.x, -slope.y, 1.0));

    let v = normalize(vec3<f32>(-rel.x, -rel.y, cam_d));
    let to_l = vec3<f32>(p.light_xy.x - rel.x, p.light_xy.y - rel.y, l_z);
    let l_dist = length(to_l);
    let l = to_l / max(l_dist, 1.0);

    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 0.001);

    // Oren-Nayar rough diffuse (keeps powder-coat matte flat & velvety instead of Lambertian plastic)
    let r = clamp(p.base_col.a + (fine_n.x - 0.5) * 0.08, 0.15, 0.98);
    let s2 = r * r;
    let a_on = 1.0 - 0.5 * (s2 / (s2 + 0.33));
    let b_on = 0.45 * (s2 / (s2 + 0.09));
    let v_perp = v.xy - n.xy * ndv;
    let l_perp = l.xy - n.xy * ndl;
    let cos_phi = clamp(dot(v_perp, l_perp) / max(length(v_perp) * length(l_perp), 1e-4), 0.0, 1.0);
    let sin_a = sqrt(max(1.0 - min(ndl, ndv) * min(ndl, ndv), 0.0));
    let tan_b = sqrt(max(1.0 - max(ndl, ndv) * max(ndl, ndv), 0.0)) / max(max(ndl, ndv), 0.05);
    let oren = ndl * (a_on + b_on * cos_phi * sin_a * tan_b);

    // Subtle overhead pool falloff + suppressed GGX sheen for dead-matte paint
    let pool = mix(1.0, clamp((l_z * l_z) / max(dot(to_l, to_l), 1.0), 0.35, 1.0), falloff);
    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let a = max(r * r, 0.04);
    let a2 = a * a;
    let den = ndh * ndh * (a2 - 1.0) + 1.0;
    let fres = 0.03 + 0.97 * schlick5(1.0 - max(dot(h, v), 0.0)) * (1.0 - r * 0.85);
    let spec = (a2 / (3.14159265 * den * den)) * fres * ndl * 0.18 * react;

    // Micro-cavity darkening in paint pores + subtle mineral grain
    let micro_ao = 1.0 - (1.0 - fine_n.x) * p.light_xy.w * 0.12;
    let alb = p.base_col.rgb * micro_ao + vec3<f32>(speckle * p.light_xy.w * 0.014);
    let lit = alb * mix(1.0, (0.42 + 0.58 * oren) * pool, react) + vec3<f32>(spec * pool);
    return vec4<f32>(max(lit, vec3<f32>(0.0)), 1.0);
}
