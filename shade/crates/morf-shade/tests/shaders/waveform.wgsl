struct Params {
    thickness: f32,
    image_mix: f32,
}

fn wave_at(u: f32) -> f32 {
    return sample_data(vec2<f32>(u, 0.5));
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let amp = wave_at(in.uv.x);
    let y = 0.5 - 0.45 * amp;
    let dist = abs(in.uv.y - y);
    let trace = smoothstep(p.thickness, 0.0, dist);
    let ramp = sample_ramp(clamp(abs(amp), 0.0, 1.0));
    let tex = sample_image(in.uv);
    let rgb = mix(ramp.rgb, tex.rgb, p.image_mix) * trace;
    return vec4<f32>(rgb, trace);
}
