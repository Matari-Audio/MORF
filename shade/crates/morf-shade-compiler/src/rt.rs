// The CPU maths both CPU routes share: the interpreter uses this module, and the generated Rust embeds this
// file's text, so the two evaluate every built-in with the same f32 operations in the same order. Vectors are
// `[f32; 4]` with `n` live components. Self-contained: it is pasted into user crates.

pub fn fract(x: f32) -> f32 {
    x - x.floor()
}
pub fn sign(x: f32) -> f32 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}
pub fn step(edge: f32, x: f32) -> f32 {
    if x < edge { 0.0 } else { 1.0 }
}
pub fn clamp(x: f32, lo: f32, hi: f32) -> f32 {
    x.max(lo).min(hi)
}
pub fn mix(a: f32, b: f32, t: f32) -> f32 {
    a * (1.0 - t) + b * t
}
pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
pub fn inverse_sqrt(x: f32) -> f32 {
    1.0 / x.sqrt()
}
pub fn dot(a: [f32; 4], b: [f32; 4], n: usize) -> f32 {
    a.iter().zip(&b).take(n).fold(0.0, |s, (x, y)| s + x * y)
}
pub fn length(a: [f32; 4], n: usize) -> f32 {
    dot(a, a, n).sqrt()
}
pub fn distance(a: [f32; 4], b: [f32; 4], n: usize) -> f32 {
    length([a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]], n)
}
pub fn normalize(a: [f32; 4], n: usize) -> [f32; 4] {
    let l = length(a, n);
    a.map(|c| c / l)
}
pub fn cross(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
        0.0,
    ]
}
pub fn reflect(i: [f32; 4], nr: [f32; 4], n: usize) -> [f32; 4] {
    let d = 2.0 * dot(nr, i, n);
    [
        i[0] - d * nr[0],
        i[1] - d * nr[1],
        i[2] - d * nr[2],
        i[3] - d * nr[3],
    ]
}
pub fn refract(i: [f32; 4], nr: [f32; 4], eta: f32, n: usize) -> [f32; 4] {
    let d = dot(nr, i, n);
    let k = 1.0 - eta * eta * (1.0 - d * d);
    if k < 0.0 {
        return [0.0; 4];
    }
    let s = eta * d + k.sqrt();
    [
        eta * i[0] - s * nr[0],
        eta * i[1] - s * nr[1],
        eta * i[2] - s * nr[2],
        eta * i[3] - s * nr[3],
    ]
}
pub fn srgb_to_linear_u8(b: u8) -> f32 {
    let u = f32::from(b) * (1.0 / 255.0);
    if u <= 0.04045 {
        u * (1.0 / 12.92)
    } else {
        ((u + 0.055) * (1.0 / 1.055)).powf(2.4)
    }
}
/// `f32::floor` of a texel coordinate. Without SSE4.1, which plugins cannot take for granted, `floor` is
/// a call into libm, and a shader samples its data many times for each pixel.
fn texel_floor(x: f32) -> i32 {
    let i = x as i32;
    if (i as f32) > x { i - 1 } else { i }
}
fn bilerp_coords(w: u32, h: u32, u: f32, v: f32) -> (u32, u32, u32, u32, f32, f32) {
    let (px, py) = (
        clamp(u, 0.0, 1.0) * w as f32 - 0.5,
        clamp(v, 0.0, 1.0) * h as f32 - 0.5,
    );
    let (x, y) = (texel_floor(px), texel_floor(py));
    let (wm1, hm1) = (w as i32 - 1, h as i32 - 1);
    let cl = |i: i32, hi: i32| i.clamp(0, hi) as u32;
    (
        cl(x, wm1),
        cl(x + 1, wm1),
        cl(y, hm1),
        cl(y + 1, hm1),
        px - x as f32,
        py - y as f32,
    )
}
pub fn sample_data(data: &[f32], w: u32, h: u32, u: f32, v: f32) -> f32 {
    if w == 0 || h == 0 || data.is_empty() {
        return 0.0;
    }
    let (x0, x1, y0, y1, tx, ty) = bilerp_coords(w, h, u, v);
    let at = |x: u32, y: u32| data.get((y * w + x) as usize).copied().unwrap_or(0.0);
    // A shader that reads a table aims at the middle of a value: closer to it than the 1/256 steps
    // of a GPU's filter, it is that one value.
    let on = |t: f32| t.min(1.0 - t) < 1.0 / 512.0;
    if on(tx) && on(ty) {
        return at(
            if tx < 0.5 { x0 } else { x1 },
            if ty < 0.5 { y0 } else { y1 },
        );
    }
    mix(
        mix(at(x0, y0), at(x1, y0), tx),
        mix(at(x0, y1), at(x1, y1), tx),
        ty,
    )
}
fn sample_image_with(
    rgba8: &[u8],
    w: u32,
    h: u32,
    u: f32,
    v: f32,
    rgb_decode: fn(u8) -> f32,
) -> [f32; 4] {
    if w == 0 || h == 0 || rgba8.len() < 4 {
        return [0.0; 4];
    }
    let (x0, x1, y0, y1, tx, ty) = bilerp_coords(w, h, u, v);
    let at = |x: u32, y: u32| -> [f32; 4] {
        let base = ((y * w + x) as usize) * 4;
        if base + 3 >= rgba8.len() {
            return [0.0; 4];
        }
        [
            rgb_decode(rgba8[base]),
            rgb_decode(rgba8[base + 1]),
            rgb_decode(rgba8[base + 2]),
            f32::from(rgba8[base + 3]) * (1.0 / 255.0),
        ]
    };
    let (c00, c10, c01, c11) = (at(x0, y0), at(x1, y0), at(x0, y1), at(x1, y1));
    [0, 1, 2, 3].map(|k| mix(mix(c00[k], c10[k], tx), mix(c01[k], c11[k], tx), ty))
}
fn linear_u8(b: u8) -> f32 {
    f32::from(b) * (1.0 / 255.0)
}
pub fn sample_image(rgba8: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 4] {
    sample_image_with(rgba8, w, h, u, v, srgb_to_linear_u8)
}
pub fn sample_image_linear(rgba8: &[u8], w: u32, h: u32, u: f32, v: f32) -> [f32; 4] {
    sample_image_with(rgba8, w, h, u, v, linear_u8)
}
pub fn sample_ramp(ramp: &[[f32; 4]], t: f32) -> [f32; 4] {
    if ramp.is_empty() {
        return [0.0; 4];
    }
    let n = ramp.len() as i32;
    let fx = clamp(t, 0.0, 1.0) * (n - 1) as f32;
    let fl = fx.floor();
    let (x0, x1, frac) = (
        (fl as i32).clamp(0, n - 1) as usize,
        (fl as i32 + 1).clamp(0, n - 1) as usize,
        fx - fl,
    );
    let (a, b) = (ramp[x0], ramp[x1]);
    [0, 1, 2, 3].map(|k| mix(a[k], b[k], frac))
}
