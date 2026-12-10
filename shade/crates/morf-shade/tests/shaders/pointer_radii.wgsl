struct Params {
    base: vec4<f32>,
    glow: vec4<f32>,
    radius_scale: f32,
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let d = distance(in.local, in.pointer) / max(min(in.size.x, in.size.y), 1.0);
    let spot = smoothstep(0.6, 0.0, d) * in.hovered;
    let r_avg = (in.radii.x + in.radii.y + in.radii.z + in.radii.w) * 0.25;
    let corner_tint = clamp(r_avg * p.radius_scale, 0.0, 1.0);
    let col = mix(p.base, p.glow, clamp(spot + corner_tint * 0.25, 0.0, 1.0));
    return premultiplied(col.rgb, col.a);
}
