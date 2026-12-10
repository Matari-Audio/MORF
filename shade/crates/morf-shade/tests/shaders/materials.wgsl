// Procedural material pieces: Worley dimples over hammered bronze with patina, brushed-metal anisotropy, a
// dispersive crystal (per-channel refraction), porcelain and wood grain, picked by p.kind.
struct Params { kind: f32, tint: vec3<f32>, scale: f32, hue: f32 }

fn hash2(p: vec2<f32>) -> vec2<f32> {
    let q = vec2<f32>(dot(p, vec2<f32>(127.1, 311.7)), dot(p, vec2<f32>(269.5, 183.3)));
    return fract(sin(q) * 43758.5453);
}

fn worley(p: vec2<f32>) -> f32 {
    let cell = floor(p);
    let f = fract(p);
    var best = 8.0;
    for (var j = -1; j < 2; j++) {
        for (var i = -1; i < 2; i++) {
            let o = vec2<f32>(f32(i), f32(j));
            let d = distance(f, o + hash2(cell + o));
            best = min(best, d);
        }
    }
    return best;
}

fn bronze(uv: vec2<f32>, s: f32) -> vec3<f32> {
    let w = worley(uv * s);
    let dimple = smoothstep(0.0, 0.6, w);
    let patina = clamp(worley(uv * s * 0.37 + 3.1) * 1.4 - 0.5, 0.0, 1.0);
    let metal = mix(vec3<f32>(0.55, 0.33, 0.14), vec3<f32>(0.8, 0.55, 0.3), dimple);
    return mix(metal, oklab_to_linear(vec3<f32>(0.62, -0.09, 0.0)), patina * 0.6);
}

fn crystal(uv: vec2<f32>) -> vec3<f32> {
    let n = normalize(vec3<f32>(uv * 2.0 - 1.0, 1.0));
    let i = vec3<f32>(0.0, 0.0, -1.0);
    let r = refract(i, n, 1.0 / 1.51);
    let g = refract(i, n, 1.0 / 1.52);
    let b = refract(i, n, 1.0 / 1.53);
    let refl = reflect(i, n);
    let fres = pow(1.0 - max(dot(-i, n), 0.0), 5.0);
    let disp = vec3<f32>(abs(r.x), abs(g.x), abs(b.x));
    return mix(disp, vec3<f32>(0.9) * (0.5 + 0.5 * refl.y), fres);
}

fn wood(uv: vec2<f32>) -> vec3<f32> {
    let ring = fract(length(uv - vec2<f32>(0.2, -0.4)) * 18.0 + 0.3 * sin(uv.x * 9.0));
    let grain = step(0.5, ring) * 0.3 + 0.7 * smoothstep(0.0, 1.0, ring);
    return hsl(0.07, 0.55, 0.25 + 0.2 * grain);
}

fn brushed(uv: vec2<f32>, t: vec3<f32>) -> vec3<f32> {
    let streak = fract(sin(round(uv.y * 400.0) * 12.9898) * 43758.5453);
    let aniso = cross(normalize(vec3<f32>(uv, 1.0)), vec3<f32>(0.0, 1.0, 0.0));
    return t * (0.6 + 0.3 * streak + 0.1 * abs(aniso.x));
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let kind = trunc(p.kind) % 5.0;
    var c = vec3<f32>(0.0);
    if kind < 0.5 { c = bronze(in.uv, p.scale); }
    else if kind < 1.5 { c = brushed(in.uv, p.tint); }
    else if kind < 2.5 { c = crystal(in.uv); }
    else if kind < 3.5 { c = wood(in.uv); }
    else { c = vec3<f32>(0.92, 0.93, 0.9) * (0.9 + 0.1 * sign(sin(atan2(in.uv.y - 0.5, in.uv.x - 0.5) * 6.0))); }
    let lit = select(c, c * 1.1, in.sdf < -4.0 && !(in.coverage < 0.5));
    return premultiplied(saturate(lit), 1.0);
}
