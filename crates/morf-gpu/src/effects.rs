//! Shared effect kernels, folded affine colour matrices, and the CPU layer effect runner.
//! Both the GPU (`post.frag` + Vulkan executor) and CPU (`LinearFramebuffer`) execute the exact same
//! variance-compensated Gaussian pyramid (Visage), multi-octave bloom, folded 4x5 colour matrix (zgui),
//! glow/shadow under-composite, and clamped/mirrored bilinear sampling.

use crate::ShaderInput;

/// Maximum downsample stages in the variance-compensated Gaussian pyramid (matches Visage).
pub const MAX_BLUR_STAGES: usize = 6;
/// Sigma of the base 21-tap separable Gaussian before downsampling kicks in (matches Visage `kKernelSigma`).
pub const BLUR_KERNEL_SIGMA: f32 = 3.3;
/// Minimum sigma that performs a blur pass (below this is identity).
pub const MIN_BLUR_SIGMA: f32 = 0.25;
/// Maximum half-width in taps for the separable Gaussian pass (`2 * 10 + 1 = 21` taps).
pub const MAX_GAUSS_RADIUS: usize = 10;
/// Maximum blur reach in pixels (bounds layer expansion against adversarial inputs).
pub const MAX_EFFECT_REACH: f32 = 512.0;

/// Exact 5-tap integer equivalent of Visage's `fs_small_blur.sc` (`5/17` center, `6/17` at `±4/3`).
pub const SMALL_BLUR_WEIGHTS: [f32; 5] =
    [2.0 / 17.0, 4.0 / 17.0, 5.0 / 17.0, 4.0 / 17.0, 2.0 / 17.0];

/// CPU route for a user layer or backdrop effect (`morf_shade::effect!`): receives pixel input, packed params,
/// and a `sample(uv)` closure over the input layer buffer (bilinear, clamped or mirrored).
pub type EffectFn = fn(&ShaderInput<'_>, &[f32], &dyn Fn([f32; 2]) -> [f32; 4]) -> [f32; 4];

/// What `morf_shade::effect!` compiles: fullscreen SPIR-V words, MSL/HLSL source, CPU route, reach in logical px, and time flag.
#[derive(Debug)]
pub struct EffectShaderDesc {
    pub name: &'static str,
    pub id: u64,
    pub spirv: &'static [u32],
    pub msl: &'static str,
    pub hlsl: &'static str,
    pub cpu: EffectFn,
    pub reach: f32,
    pub reads_time: bool,
}

/// 4x5 affine colour matrix in row-major order acting on straight linear RGBA, with zgui-style exact folding.
/// Output channel `i`: `m[5*i]*r + m[5*i+1]*g + m[5*i+2]*b + m[5*i+3]*a + m[5*i+4]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorMatrix(pub [f32; 20]);

impl Default for ColorMatrix {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl ColorMatrix {
    pub const IDENTITY: Self = Self([
        1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0,
        1.0, 0.0,
    ]);

    #[inline]
    #[must_use]
    pub const fn identity() -> Self {
        Self::IDENTITY
    }
    #[inline]
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.0 == Self::IDENTITY.0
    }

    /// Exact affine composition: applies `self` first, then `next`.
    #[must_use]
    pub fn then(self, next: Self) -> Self {
        let (a, b) = (self.0, next.0);
        let mut out = [0.0f32; 20];
        for r in 0..4 {
            for c in 0..4 {
                out[5 * r + c] = b[5 * r] * a[c]
                    + b[5 * r + 1] * a[5 + c]
                    + b[5 * r + 2] * a[10 + c]
                    + b[5 * r + 3] * a[15 + c];
            }
            out[5 * r + 4] = b[5 * r + 4]
                + b[5 * r] * a[4]
                + b[5 * r + 1] * a[9]
                + b[5 * r + 2] * a[14]
                + b[5 * r + 3] * a[19];
        }
        Self(out)
    }

    const fn diag(s: f32, o: f32, a: f32) -> Self {
        Self([
            s, 0.0, 0.0, 0.0, o, 0.0, s, 0.0, 0.0, o, 0.0, 0.0, s, 0.0, o, 0.0, 0.0, 0.0, a, 0.0,
        ])
    }

    const fn rgb3x3(m: [[f32; 3]; 3]) -> Self {
        Self([
            m[0][0], m[0][1], m[0][2], 0.0, 0.0, m[1][0], m[1][1], m[1][2], 0.0, 0.0, m[2][0],
            m[2][1], m[2][2], 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0,
        ])
    }

    #[must_use]
    pub fn brightness(amount: f32) -> Self {
        Self::diag(amount.max(0.0), 0.0, 1.0)
    }
    #[must_use]
    pub fn contrast(amount: f32) -> Self {
        let s = amount.max(0.0);
        Self::diag(s, 0.5 - 0.5 * s, 1.0)
    }
    #[must_use]
    pub fn saturate(amount: f32) -> Self {
        let s = amount.max(0.0);
        let (sr, sg, sb) = ((1.0 - s) * 0.2126, (1.0 - s) * 0.7152, (1.0 - s) * 0.0722);
        Self::rgb3x3([[sr + s, sg, sb], [sr, sg + s, sb], [sr, sg, sb + s]])
    }
    #[must_use]
    pub fn grayscale(amount: f32) -> Self {
        Self::saturate(1.0 - amount.clamp(0.0, 1.0))
    }
    #[must_use]
    pub fn invert(amount: f32) -> Self {
        let t = amount.clamp(0.0, 1.0);
        Self::diag(1.0 - 2.0 * t, t, 1.0)
    }
    #[must_use]
    pub fn sepia(amount: f32) -> Self {
        let t = amount.clamp(0.0, 1.0);
        let i = 1.0 - t;
        Self::rgb3x3([
            [i + t * 0.393, t * 0.769, t * 0.189],
            [t * 0.349, i + t * 0.686, t * 0.168],
            [t * 0.272, t * 0.534, i + t * 0.131],
        ])
    }
    #[must_use]
    pub fn hue_rotate(radians: f32) -> Self {
        let (s, c) = radians.sin_cos();
        Self::rgb3x3([
            [
                0.213 + c * 0.787 - s * 0.213,
                0.715 - c * 0.715 - s * 0.715,
                0.072 - c * 0.072 + s * 0.928,
            ],
            [
                0.213 - c * 0.213 + s * 0.143,
                0.715 + c * 0.285 + s * 0.140,
                0.072 - c * 0.072 - s * 0.283,
            ],
            [
                0.213 - c * 0.213 - s * 0.787,
                0.715 - c * 0.715 + s * 0.715,
                0.072 + c * 0.928 + s * 0.072,
            ],
        ])
    }
    #[must_use]
    pub fn opacity(amount: f32) -> Self {
        Self::diag(1.0, 0.0, amount.clamp(0.0, 1.0))
    }

    /// Applies this matrix to a premultiplied linear RGBA pixel (matches `post.frag` `apply_color_matrix`).
    #[inline]
    #[must_use]
    pub fn apply_premul(&self, pm: [f32; 4]) -> [f32; 4] {
        let a = pm[3].clamp(0.0, 1.0);
        let inv = if a > 1e-6 { 1.0 / a } else { 0.0 };
        let (r, g, b) = (pm[0] * inv, pm[1] * inv, pm[2] * inv);
        let m = &self.0;
        let or = m[0] * r + m[1] * g + m[2] * b + m[3] * a + m[4];
        let og = m[5] * r + m[6] * g + m[7] * b + m[8] * a + m[9];
        let ob = m[10] * r + m[11] * g + m[12] * b + m[13] * a + m[14];
        let oa = (m[15] * r + m[16] * g + m[17] * b + m[18] * a + m[19]).clamp(0.0, 1.0);
        [or * oa, og * oa, ob * oa, oa]
    }
}

/// Shared pyramid plan for Visage's variance-compensated Gaussian blur and bloom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BlurPlan {
    pub stages: usize,
    pub sizes: [[u32; 2]; MAX_BLUR_STAGES + 1],
    pub sigma_eff: f32,
    pub tap_radius: u32,
}

impl BlurPlan {
    /// Plans the downsample pyramid and residual Gaussian sigma for a `width` x `height` region.
    #[must_use]
    pub fn new(width: u32, height: u32, sigma: f32) -> Self {
        let sigma = if sigma.is_finite() {
            sigma.clamp(0.0, 300.0)
        } else {
            0.0
        };
        let mut sizes = [[width.max(1), height.max(1)]; MAX_BLUR_STAGES + 1];
        let kernel_sigma = |s: usize| -> f32 {
            let rv = (((1u32 << (2 * s + 2)) - 4) as f32) * (2.0 / 9.0);
            (sigma * sigma - rv).max(0.0).sqrt() / (1u32 << s) as f32
        };
        let mut stages = 0usize;
        while sigma >= MIN_BLUR_SIGMA
            && stages < MAX_BLUR_STAGES
            && kernel_sigma(stages) > BLUR_KERNEL_SIGMA
        {
            let [pw, ph] = sizes[stages];
            if pw <= 2 && ph <= 2 {
                break;
            }
            sizes[stages + 1] = [pw.div_ceil(2).max(1), ph.div_ceil(2).max(1)];
            stages += 1;
        }
        let sigma_eff = if sigma < MIN_BLUR_SIGMA {
            0.0
        } else {
            kernel_sigma(stages)
        };
        let tap_radius = if sigma_eff < 0.1 {
            0
        } else {
            (sigma_eff * 3.0).ceil().clamp(1.0, MAX_GAUSS_RADIUS as f32) as u32
        };
        Self {
            stages,
            sizes,
            sigma_eff,
            tap_radius,
        }
    }
}

/// Device-px reach (padding) needed around a region for a blur of `sigma` device px.
#[inline]
#[must_use]
pub fn blur_reach_px(sigma: f32) -> f32 {
    if !sigma.is_finite() || sigma < MIN_BLUR_SIGMA {
        0.0
    } else {
        (sigma * 3.0).ceil().min(MAX_EFFECT_REACH)
    }
}

/// Clamped or mirrored integer texel coordinate inside `0..n` (matches `post.frag` `wrap_idx`).
#[inline]
#[must_use]
pub fn wrap_idx(i: i32, n: i32, mirror: bool) -> i32 {
    if n <= 1 {
        return 0;
    }
    if !mirror {
        return i.clamp(0, n - 1);
    }
    let p = 2 * n;
    let m = i.rem_euclid(p);
    if m >= n { p - 1 - m } else { m }
}

#[inline]
fn bilerp4(
    c00: [f32; 4],
    c10: [f32; 4],
    c01: [f32; 4],
    c11: [f32; 4],
    fx: f32,
    fy: f32,
) -> [f32; 4] {
    core::array::from_fn(|k| {
        let (top, bot) = (
            c00[k] + (c10[k] - c00[k]) * fx,
            c01[k] + (c11[k] - c01[k]) * fx,
        );
        top + (bot - top) * fy
    })
}

#[inline]
#[must_use]
pub fn sample_bilerp(pixels: &[[f32; 4]], w: u32, h: u32, uv: [f32; 2], mirror: bool) -> [f32; 4] {
    let (wi, hi, stride) = (w.max(1) as i32, h.max(1) as i32, w as usize);
    let (u, v) = (uv[0] * wi as f32 - 0.5, uv[1] * hi as f32 - 0.5);
    let (x0, y0, fx, fy) = (
        u.floor() as i32,
        v.floor() as i32,
        u - u.floor(),
        v - v.floor(),
    );
    let (ix0, ix1) = (
        wrap_idx(x0, wi, mirror) as usize,
        wrap_idx(x0 + 1, wi, mirror) as usize,
    );
    let (iy0, iy1) = (
        wrap_idx(y0, hi, mirror) as usize,
        wrap_idx(y0 + 1, hi, mirror) as usize,
    );
    bilerp4(
        pixels[iy0 * stride + ix0],
        pixels[iy0 * stride + ix1],
        pixels[iy1 * stride + ix0],
        pixels[iy1 * stride + ix1],
        fx,
        fy,
    )
}

#[inline]
#[must_use]
pub fn sample_bilerp_zero(pixels: &[[f32; 4]], w: u32, h: u32, p: [f32; 2]) -> [f32; 4] {
    let (wi, hi) = (w as i32, h as i32);
    let (u, v) = (p[0] - 0.5, p[1] - 0.5);
    let (x0, y0, fx, fy) = (
        u.floor() as i32,
        v.floor() as i32,
        u - u.floor(),
        v - v.floor(),
    );
    let fetch = |x: i32, y: i32| {
        if x < 0 || y < 0 || x >= wi || y >= hi {
            [0.0; 4]
        } else {
            pixels[y as usize * w as usize + x as usize]
        }
    };
    bilerp4(
        fetch(x0, y0),
        fetch(x0 + 1, y0),
        fetch(x0, y0 + 1),
        fetch(x0 + 1, y0 + 1),
        fx,
        fy,
    )
}

/// One resolved device-px effect step (shared input for zgui-style folding on CPU and GPU).
#[derive(Debug, Clone)]
pub enum EffectOp {
    Blur {
        radius: f32,
    },
    Bloom {
        threshold: f32,
        radius: f32,
        intensity: f32,
    },
    Glow {
        color: [f32; 4],
        radius: f32,
        intensity: f32,
    },
    Shadow {
        offset: [f32; 2],
        radius: f32,
        color: [f32; 4],
    },
    ColorMatrix(ColorMatrix),
    Custom {
        desc: &'static EffectShaderDesc,
        params: Vec<f32>,
        time: f32,
        scale: f32,
    },
}

/// Folds consecutive `ColorMatrix` steps (zgui's exact affine product), drops no-ops, and splits off any
/// trailing `ColorMatrix` so it folds into the final composite pass for zero extra targets.
#[must_use]
pub fn fold_effects(ops: &[EffectOp]) -> (Vec<EffectOp>, ColorMatrix) {
    let mut steps: Vec<EffectOp> = Vec::with_capacity(ops.len());
    for op in ops {
        match op {
            EffectOp::ColorMatrix(m) => match steps.last_mut() {
                Some(EffectOp::ColorMatrix(held)) => *held = held.then(*m),
                _ => steps.push(EffectOp::ColorMatrix(*m)),
            },
            EffectOp::Blur { radius } if !radius.is_finite() || *radius < MIN_BLUR_SIGMA => {}
            EffectOp::Bloom { intensity, .. } if !intensity.is_finite() || *intensity <= 0.0 => {}
            EffectOp::Glow {
                color, intensity, ..
            } if !intensity.is_finite() || *intensity <= 0.0 || color[3] <= 0.0 => {}
            EffectOp::Shadow { color, .. } if color[3] <= 0.0 => {}
            other => steps.push(other.clone()),
        }
    }
    steps.retain(|s| !matches!(s, EffectOp::ColorMatrix(m) if m.is_identity()));
    let tail = if let Some(&EffectOp::ColorMatrix(m)) = steps.last() {
        steps.pop();
        m
    } else {
        ColorMatrix::IDENTITY
    };
    (steps, tail)
}

fn downsample_2x2(
    src: &[[f32; 4]],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
    mirror: bool,
) -> Vec<[f32; 4]> {
    let (swi, shi) = (sw as i32, sh as i32);
    let mut dst = vec![[0.0f32; 4]; (dw * dh) as usize];
    for y in 0..dh as i32 {
        let (y0, y1) = (
            wrap_idx(2 * y, shi, mirror) as usize,
            wrap_idx(2 * y + 1, shi, mirror) as usize,
        );
        for x in 0..dw as i32 {
            let (x0, x1) = (
                wrap_idx(2 * x, swi, mirror) as usize,
                wrap_idx(2 * x + 1, swi, mirror) as usize,
            );
            let (a, b) = (src[y0 * sw as usize + x0], src[y0 * sw as usize + x1]);
            let (c, d) = (src[y1 * sw as usize + x0], src[y1 * sw as usize + x1]);
            dst[y as usize * dw as usize + x as usize] =
                core::array::from_fn(|k| (a[k] + b[k] + c[k] + d[k]) * 0.25);
        }
    }
    dst
}

fn upsample_bilerp(
    src: &[[f32; 4]],
    [sw, sh]: [u32; 2],
    [dw, dh]: [u32; 2],
    mirror: bool,
    dst: &mut [[f32; 4]],
    blend_half: bool,
) {
    let (inv_w, inv_h) = (1.0 / dw as f32, 1.0 / dh as f32);
    for y in 0..dh {
        let v = (y as f32 + 0.5) * inv_h;
        for x in 0..dw {
            let u = (x as f32 + 0.5) * inv_w;
            let s = sample_bilerp(src, sw, sh, [u, v], mirror);
            let idx = (y * dw + x) as usize;
            dst[idx] = if blend_half {
                core::array::from_fn(|k| (dst[idx][k] + s[k]) * 0.5)
            } else {
                s
            };
        }
    }
}

#[derive(Clone, Copy)]
struct BlurKernel {
    sigma: f32,
    radius: u32,
    small5: bool,
    mirror: bool,
}

fn blur_1d(
    src: &[[f32; 4]],
    dst: &mut [[f32; 4]],
    [w, h]: [u32; 2],
    horizontal: bool,
    k: BlurKernel,
) {
    let mut weights = [0.0f32; 2 * MAX_GAUSS_RADIUS + 1];
    let r = if k.small5 {
        2i32
    } else {
        (k.radius as usize).min(MAX_GAUSS_RADIUS) as i32
    };
    if k.small5 {
        weights[..5].copy_from_slice(&SMALL_BLUR_WEIGHTS);
    } else {
        let inv2s2 = -0.5 / (k.sigma * k.sigma).max(1e-6);
        let mut sum = 0.0f32;
        for tap in -r..=r {
            let wgt = ((tap * tap) as f32 * inv2s2).exp();
            weights[(tap + r) as usize] = wgt;
            sum += wgt;
        }
        let inv_sum = 1.0 / sum.max(1e-12);
        for wgt in &mut weights[..(2 * r + 1) as usize] {
            *wgt *= inv_sum;
        }
    }
    let (wi, hi) = (w as i32, h as i32);
    for y in 0..hi {
        for x in 0..wi {
            let mut acc = [0.0f32; 4];
            for tap in -r..=r {
                let (sx, sy) = if horizontal {
                    (wrap_idx(x + tap, wi, k.mirror), y)
                } else {
                    (x, wrap_idx(y + tap, hi, k.mirror))
                };
                let c = src[(sy * wi + sx) as usize];
                let wgt = weights[(tap + r) as usize];
                for ch in 0..4 {
                    acc[ch] += c[ch] * wgt;
                }
            }
            dst[(y * wi + x) as usize] = acc;
        }
    }
}

fn blur_hv(
    buf: &mut [[f32; 4]],
    w: u32,
    h: u32,
    sigma: f32,
    radius: u32,
    small5: bool,
    mirror: bool,
) {
    let mut tmp = vec![[0.0f32; 4]; buf.len()];
    let k = BlurKernel {
        sigma,
        radius,
        small5,
        mirror,
    };
    blur_1d(buf, &mut tmp, [w, h], true, k);
    blur_1d(&tmp, buf, [w, h], false, k);
}

/// Runs Visage's variance-compensated Gaussian pyramid blur in place on `buf` (`w` x `h`).
pub fn blur_pyramid(buf: &mut Vec<[f32; 4]>, w: u32, h: u32, sigma: f32, mirror: bool) {
    let plan = BlurPlan::new(w, h, sigma);
    if plan.stages == 0 && plan.tap_radius == 0 {
        return;
    }
    let mut cur = core::mem::take(buf);
    for s in 0..plan.stages {
        let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s + 1]);
        cur = downsample_2x2(&cur, sw, sh, dw, dh, mirror);
    }
    let [bw, bh] = plan.sizes[plan.stages];
    if plan.tap_radius > 0 {
        blur_hv(
            &mut cur,
            bw,
            bh,
            plan.sigma_eff,
            plan.tap_radius,
            false,
            mirror,
        );
    }
    for s in (1..=plan.stages).rev() {
        let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s - 1]);
        let mut up = vec![[0.0f32; 4]; (dw * dh) as usize];
        upsample_bilerp(&cur, [sw, sh], [dw, dh], mirror, &mut up, false);
        cur = up;
    }
    *buf = cur;
}

/// Runs Visage's threshold + multi-octave bloom pyramid, adding the glow onto `buf`.
pub fn bloom_pyramid(
    buf: &mut [[f32; 4]],
    w: u32,
    h: u32,
    threshold: f32,
    radius: f32,
    intensity: f32,
    mirror: bool,
) {
    if !intensity.is_finite() || intensity <= 0.0 {
        return;
    }
    let plan = BlurPlan::new(w, h, radius);
    let mut level0: Vec<[f32; 4]> = buf
        .iter()
        .map(|&c| {
            let (r, g, b) = (c[0].max(0.0), c[1].max(0.0), c[2].max(0.0));
            let m = (1.0 - threshold / (r.max(g).max(b) + 1e-4)).max(0.0);
            [r * m, g * m, b * m, 0.0]
        })
        .collect();
    let bloom = if plan.stages == 0 {
        if plan.tap_radius > 0 {
            blur_hv(
                &mut level0,
                w,
                h,
                plan.sigma_eff,
                plan.tap_radius,
                false,
                mirror,
            );
        }
        level0
    } else {
        let mut levels: Vec<Vec<[f32; 4]>> = Vec::with_capacity(plan.stages + 1);
        levels.push(level0);
        for s in 0..plan.stages {
            let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s + 1]);
            let mut down = downsample_2x2(&levels[s], sw, sh, dw, dh, mirror);
            let small5 = s + 1 < plan.stages;
            if small5 || plan.tap_radius > 0 {
                blur_hv(
                    &mut down,
                    dw,
                    dh,
                    plan.sigma_eff,
                    plan.tap_radius,
                    small5,
                    mirror,
                );
            }
            levels.push(down);
        }
        for s in (2..=plan.stages).rev() {
            let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s - 1]);
            let src = levels.pop().unwrap_or_default();
            if let Some(dst) = levels.last_mut() {
                upsample_bilerp(&src, [sw, sh], [dw, dh], mirror, dst, true);
            }
        }
        let ([sw, sh], [dw, dh]) = (plan.sizes[1], plan.sizes[0]);
        let mut out = vec![[0.0f32; 4]; (dw * dh) as usize];
        upsample_bilerp(&levels[1], [sw, sh], [dw, dh], mirror, &mut out, false);
        out
    };
    for (dst, g) in buf.iter_mut().zip(&bloom) {
        for k in 0..3 {
            dst[k] += g[k] * intensity;
        }
    }
}

/// Runs a folded sequence of [`EffectOp`] steps on a `w` x `h` premultiplied linear RGBA buffer.
pub fn run_effect_chain(buf: &mut Vec<[f32; 4]>, w: u32, h: u32, steps: &[EffectOp], mirror: bool) {
    if w == 0 || h == 0 || buf.len() != (w * h) as usize {
        return;
    }
    for step in steps {
        match step {
            EffectOp::Blur { radius } => blur_pyramid(buf, w, h, *radius, mirror),
            EffectOp::Bloom {
                threshold,
                radius,
                intensity,
            } => bloom_pyramid(buf, w, h, *threshold, *radius, *intensity, mirror),
            EffectOp::Glow {
                color,
                radius,
                intensity,
            } => {
                let mut blurred = buf.clone();
                blur_pyramid(&mut blurred, w, h, *radius, mirror);
                for (orig, b) in buf.iter_mut().zip(&blurred) {
                    let raw_a = b[3] * color[3] * *intensity;
                    let under = [
                        color[0] * raw_a,
                        color[1] * raw_a,
                        color[2] * raw_a,
                        raw_a.clamp(0.0, 1.0),
                    ];
                    let inv = (1.0 - orig[3]).clamp(0.0, 1.0);
                    for k in 0..4 {
                        orig[k] += under[k] * inv;
                    }
                }
            }
            EffectOp::Shadow {
                offset,
                radius,
                color,
            } => {
                let mut blurred = buf.clone();
                blur_pyramid(&mut blurred, w, h, *radius, mirror);
                for y in 0..h {
                    for x in 0..w {
                        let sa = (sample_bilerp_zero(
                            &blurred,
                            w,
                            h,
                            [x as f32 + 0.5 - offset[0], y as f32 + 0.5 - offset[1]],
                        )[3] * color[3])
                            .clamp(0.0, 1.0);
                        let orig = &mut buf[(y * w + x) as usize];
                        let inv = (1.0 - orig[3]).clamp(0.0, 1.0);
                        for k in 0..3 {
                            orig[k] += color[k] * sa * inv;
                        }
                        orig[3] += sa * inv;
                    }
                }
            }
            EffectOp::ColorMatrix(m) => {
                for p in buf.iter_mut() {
                    *p = m.apply_premul(*p);
                }
            }
            EffectOp::Custom {
                desc,
                params,
                time,
                scale,
            } => {
                let src = buf.clone();
                let sampler = |uv: [f32; 2]| sample_bilerp(&src, w, h, uv, mirror);
                let (wf, hf) = (w as f32, h as f32);
                for y in 0..h {
                    let ly = y as f32 + 0.5;
                    for x in 0..w {
                        let lx = x as f32 + 0.5;
                        let input = ShaderInput {
                            local: [lx, ly],
                            size: [wf, hf],
                            uv: [lx / wf, ly / hf],
                            sdf: 0.0,
                            coverage: 1.0,
                            time: *time,
                            scale: *scale,
                            ..ShaderInput::default()
                        };
                        buf[(y * w + x) as usize] = (desc.cpu)(&input, params, &sampler);
                    }
                }
            }
        }
    }
}
