// MORF Next: WeldN Smooth-Min Plate Joining Shader (Linear Light, up to 8 plates)

struct WeldPlate {
    rect: vec4<f32>,        // x, y, w, h in device px
    radius_pad: vec4<f32>,  // corner_radius, weld_k, 0, 0
    color_lin: vec4<f32>,   // linear-light premultiplied RGBA
};

struct WeldBatch {
    count: u32,
    k: f32,
    _pad0: f32,
    _pad1: f32,
    plates: array<WeldPlate, 8>,
};

@group(0) @binding(0) var<uniform> batch: WeldBatch;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) vid: u32) -> VsOut {
    let x = f32((vid << 1u) & 2u);
    let y = f32(vid & 2u);
    var out: VsOut;
    out.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    return out;
}

fn sd_rrect(p: vec2<f32>, rect: vec4<f32>, r: f32) -> f32 {
    let half = rect.zw * 0.5;
    let center = rect.xy + half;
    let q = abs(p - center) - half + vec2<f32>(r, r);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0, 0.0))) - r;
}

fn smin_poly(a: f32, b: f32, k: f32) -> vec2<f32> {
    if (k <= 1e-4) {
        return vec2<f32>(min(a, b), select(1.0, 0.0, a <= b));
    }
    let h = max(k - abs(a - b), 0.0) / k;
    let d = min(a, b) - h * h * k * 0.25;
    let blend = select(1.0 - h * 0.5, h * 0.5, a <= b);
    return vec2<f32>(d, blend);
}

@fragment
fn fs_weld(in: VsOut) -> @location(0) vec4<f32> {
    let count = min(batch.count, 8u);
    if (count == 0u) {
        discard;
    }
    let p = in.pos.xy;
    var d = sd_rrect(p, batch.plates[0].rect, batch.plates[0].radius_pad.x);
    var col = batch.plates[0].color_lin;

    for (var i: u32 = 1u; i < count; i = i + 1u) {
        let di = sd_rrect(p, batch.plates[i].rect, batch.plates[i].radius_pad.x);
        let res = smin_poly(d, di, batch.k);
        d = res.x;
        col = mix(col, batch.plates[i].color_lin, res.y);
    }

    let aa = clamp(0.5 - d, 0.0, 1.0);
    if (aa <= 0.0) {
        discard;
    }
    return vec4<f32>(col.rgb * aa, col.a * aa);
}
