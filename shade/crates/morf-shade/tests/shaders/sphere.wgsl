// A sphere-traced SDF sphere lit by one light: helper functions, a 128-step loop with an early exit, central
// difference normals.
struct Params { light: vec3<f32>, radius: f32, base: vec4<f32> }

const STEPS = 128;

fn map(p: vec3<f32>, r: f32) -> f32 { return length(p) - r; }

fn normal_at(p: vec3<f32>, r: f32) -> vec3<f32> {
    let e = 0.001;
    return normalize(vec3<f32>(
        map(p + vec3<f32>(e, 0.0, 0.0), r) - map(p - vec3<f32>(e, 0.0, 0.0), r),
        map(p + vec3<f32>(0.0, e, 0.0), r) - map(p - vec3<f32>(0.0, e, 0.0), r),
        map(p + vec3<f32>(0.0, 0.0, e), r) - map(p - vec3<f32>(0.0, 0.0, e), r)));
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let q = (in.uv * 2.0 - 1.0) * vec2<f32>(in.size.x / in.size.y, 1.0);
    let ro = vec3<f32>(0.0, 0.0, -3.0);
    let rd = normalize(vec3<f32>(q.x, -q.y, 1.6));
    var t = 0.0;
    var hit = false;
    for (var i = 0; i < STEPS; i++) {
        let d = map(ro + rd * t, p.radius);
        if d < 0.0005 { hit = true; break; }
        t += d;
        if t > 8.0 { break; }
    }
    if !hit { return vec4<f32>(0.02, 0.02, 0.03, 1.0); }
    let n = normal_at(ro + rd * t, p.radius);
    let l = normalize(p.light);
    let diffuse = max(dot(n, l), 0.0);
    let h = normalize(l - rd);
    let spec = pow(max(dot(n, h), 0.0), 48.0);
    let rgb = p.base.rgb * (0.08 + 0.92 * diffuse) + vec3<f32>(spec);
    return premultiplied(rgb, p.base.a);
}
