struct Params { shift: vec2<f32>, tint: vec4<f32>, mix_amt: f32 }

fn offset_tap(uv: vec2<f32>, d: vec2<f32>) -> vec4<f32> {
    return sample(uv + d);
}

fn shade(in: Input, p: Params) -> vec4<f32> {
    let r = offset_tap(in.uv, p.shift).r;
    let c = sample(in.uv);
    let b = offset_tap(in.uv, -p.shift).b;
    let shifted = vec4<f32>(r, c.g, b, c.a);
    return mix(shifted, p.tint * c.a, p.mix_amt);
}
