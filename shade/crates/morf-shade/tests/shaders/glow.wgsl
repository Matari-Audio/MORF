// The spec's meter glow: an edge glow that pulses with time.
struct Params { color: vec4<f32>, level: f32, spread: f32 }

fn shade(in: Input, p: Params) -> vec4<f32> {
    let edge = smoothstep(p.spread, 0.0, max(in.sdf, 0.0) + 0.5 * p.spread * (1.0 - in.uv.y));
    let pulse = 0.85 + 0.15 * sin(in.time * 6.0);
    return p.color * (edge * p.level * pulse);
}
