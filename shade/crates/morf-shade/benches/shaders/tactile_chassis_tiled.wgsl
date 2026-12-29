// 1-fetch tiled procedural matte paint: samples a 256x256 seamless baked (height, nx, ny, rough) tile.
struct Params {
    base_col: vec4<f32>, // rgb: linear paint albedo, a: roughness (0.75..0.95)
    rig:      vec4<f32>, // x: cam_dist px, y: light_z px, z: light_reaction (0..1), w: pool_falloff (0..1)
    light_xy: vec4<f32>, // xy: light center offset px, z: normal_scale, w: inv_tile_px (e.g. 1/256)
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

    // Seamless wrapped UV inside the 256x256 atlas slot (inset by 0.5 texel to prevent border bleed)
    let tile_uv = fract(in.local * p.light_xy.w);
    let safe_uv = tile_uv * (255.0 / 256.0) + vec2<f32>(0.5 / 256.0);
    let mat = sample_image_linear(safe_uv); // r: height/AO, gb: packed normal xy, a: roughness delta

    let n_xy = (mat.gb * 2.0 - vec2<f32>(1.0)) * p.light_xy.z;
    let n = normalize(vec3<f32>(n_xy.x, n_xy.y, 1.0));
    let v = normalize(vec3<f32>(-rel.x, -rel.y, cam_d));
    let to_l = vec3<f32>(p.light_xy.x - rel.x, p.light_xy.y - rel.y, l_z);
    let l = to_l / max(length(to_l), 1.0);

    let ndl = max(dot(n, l), 0.0);
    let r = clamp(p.base_col.a + (mat.a - 0.5) * 0.16, 0.15, 0.98);
    let pool = mix(1.0, clamp((l_z * l_z) / max(dot(to_l, to_l), 1.0), 0.35, 1.0), falloff);

    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let a = max(r * r, 0.04);
    let a2 = a * a;
    let den = ndh * ndh * (a2 - 1.0) + 1.0;
    let fres = 0.03 + 0.97 * schlick5(1.0 - max(dot(h, v), 0.0)) * (1.0 - r * 0.85);
    let spec = (a2 / (3.14159265 * den * den)) * fres * ndl * 0.18 * react;

    let alb = p.base_col.rgb * (0.90 + 0.18 * mat.r);
    let lit = alb * mix(1.0, (0.42 + 0.58 * ndl) * pool, react) + vec3<f32>(spec * pool);
    return vec4<f32>(max(lit, vec3<f32>(0.0)), 1.0);
}
