//! Cross-platform GPU layer and effect-chain descriptors passed alongside `GpuFrame`.

use morf_gpu::compositor::BlendMode;
use morf_gpu::effects::{BlurPlan, MAX_BLUR_STAGES};

use crate::ffi::FfiError;

/// One folded device-px effect step for a GPU layer or backdrop (`post.frag` + custom effect pipelines).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GpuEffectOp {
    /// Variance-compensated Gaussian pyramid blur (Visage algorithm), `sigma` in device px.
    Blur { sigma: f32 },
    /// Visage threshold + multi-octave bloom added onto the layer.
    Bloom {
        threshold: f32,
        radius: f32,
        intensity: f32,
    },
    /// Blurred alpha tinted by `styles[color_vec4]` * `intensity`, composited under content.
    Glow {
        color_vec4: u32,
        radius: f32,
        intensity: f32,
    },
    /// Offset blurred alpha tinted by `styles[color_vec4]`, composited under content.
    Shadow {
        offset: [f32; 2],
        radius: f32,
        color_vec4: u32,
    },
    /// Standalone 4x5 affine colour matrix stored in 5 consecutive vec4s starting at `styles[style_vec4]`.
    ColorMatrix { style_vec4: u32 },
    /// User effect shader (`slot` into `GpuFrameEffects::effect_shaders`), params at `styles[param_vec4]`.
    Custom {
        slot: u32,
        param_vec4: u32,
        time: f32,
        scale: f32,
    },
}

/// One `PushLayer` / `PopLayer` record for [`GpuFrameEffects::layers`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuLayer {
    /// Expanded device-px rect `[x, y, w, h]` clamped to the viewport.
    pub rect: [u32; 4],
    pub opacity: f32,
    pub blend: BlendMode,
    /// Optional tail-folded `ColorMatrix` vec4 offset in `styles` (`None` = identity).
    pub tail_matrix_vec4: Option<u32>,
    /// Optional alpha mask vec4 offset in `styles` (`None` = unmasked; 4 vec4s in layer-local coordinates).
    pub mask_vec4: Option<u32>,
    /// Range `effects_start .. effects_start + effects_len` into `GpuFrameEffects::effect_ops`.
    pub effects_start: u32,
    pub effects_len: u32,
    /// Parent device-px clip rect active when `PopLayer` composites (`None` = unclipped).
    pub clip: Option<[u32; 4]>,
}

/// One upgraded backdrop effect record for [`GpuFrameEffects::backdrops`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GpuBackdrop {
    /// Clipped destination pixel rect `[x0, y0, x1, y1)` in device px.
    pub pixels: [u32; 4],
    /// Source capture window `[sx0, sy0, sx1, sy1)` in device px (expanded by effects reach).
    pub window: [u32; 4],
    /// Style vec4 offset holding 4 vec4s: `tint_pm`, `radii`, `shape [cx-sx0, cy-sy0, hx, hy]`, `[tail_mat, 0, 0, 0]`.
    pub style_vec4: u32,
    /// Range `effects_start .. effects_start + effects_len` into `GpuFrameEffects::effect_ops`.
    pub effects_start: u32,
    pub effects_len: u32,
    /// Primitive index at which this backdrop runs (matches `Split::Backdrop`).
    pub prim: u32,
}

/// Layer, backdrop, and custom effect-shader tables passed alongside `GpuFrame`.
#[derive(Debug, Clone, Copy, Default)]
pub struct GpuFrameEffects<'a> {
    /// User effect shaders (SPIR-V/MSL/HLSL) by slot (`GpuEffectOp::Custom::slot`).
    pub effect_shaders: &'a [crate::ffi::GpuShader<'a>],
    /// Flat folded effect steps sliced by `GpuLayer` and `GpuBackdrop`.
    pub effect_ops: &'a [GpuEffectOp],
    /// Layer descriptors indexed by `Split::PushLayer` / `Split::PopLayer`.
    pub layers: &'a [GpuLayer],
    /// Push/Pop layer split points in ascending primitive order.
    pub layer_splits: &'a [crate::Split],
    /// Upgraded backdrop effect descriptors indexed by `BackdropBarrier::effect`.
    pub backdrops: &'a [GpuBackdrop],
}

impl GpuFrameEffects<'_> {
    pub const EMPTY: Self = Self {
        effect_shaders: &[],
        effect_ops: &[],
        layers: &[],
        layer_splits: &[],
        backdrops: &[],
    };

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.layers.is_empty() && self.backdrops.is_empty() && self.effect_shaders.is_empty()
    }

    /// Whether this frame emits backdrop/layer splits that require merging disjoint dirty tiles into one scissor bbox.
    #[inline]
    #[must_use]
    pub fn merges_tiles(&self) -> bool {
        !self.backdrops.is_empty()
            || self
                .layer_splits
                .iter()
                .any(|s| matches!(s, crate::Split::PushLayer { .. }))
    }
}

/// Intersects a layer/backdrop destination rect `[x, y, w, h]` (in parent-target coordinates) with an optional
/// device-px `clip` rect, parent `scissor` `[sx, sy, sw, sh]`, and parent `extent`, returning `[x, y, w, h]`.
#[must_use]
pub fn intersect_parent_area(
    rect: [u32; 4],
    clip: Option<[u32; 4]>,
    origin: [u32; 2],
    scissor: [u32; 4],
    extent: [u32; 2],
) -> Option<[u32; 4]> {
    let mut x0 = rect[0].max(scissor[0]);
    let mut y0 = rect[1].max(scissor[1]);
    let mut x1 = rect[0]
        .saturating_add(rect[2])
        .min(scissor[0].saturating_add(scissor[2]))
        .min(extent[0]);
    let mut y1 = rect[1]
        .saturating_add(rect[3])
        .min(scissor[1].saturating_add(scissor[3]))
        .min(extent[1]);
    if let Some([cx, cy, cw, ch]) = clip {
        let lx = cx.saturating_sub(origin[0]);
        let ly = cy.saturating_sub(origin[1]);
        x0 = x0.max(lx);
        y0 = y0.max(ly);
        x1 = x1.min(lx.saturating_add(cw));
        y1 = y1.min(ly.saturating_add(ch));
    }
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// One bucketed off-screen RGBA16F render target held inside [`TargetPool`].
#[derive(Debug)]
pub struct PooledTarget<T> {
    pub extent: [u32; 2],
    pub item: T,
    pub in_use: bool,
    pub last_used_frame: u64,
}

/// Per-frame pool of power-of-two RGBA16F render targets shared across Vulkan, D3D12, and Metal.
#[derive(Debug)]
pub struct TargetPool<T> {
    pub targets: Vec<PooledTarget<T>>,
    frame_tick: u64,
}

impl<T> Default for TargetPool<T> {
    fn default() -> Self {
        Self {
            targets: Vec::new(),
            frame_tick: 0,
        }
    }
}

impl<T> TargetPool<T> {
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.targets.len()
    }
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    pub fn reset_frame(&mut self) {
        self.frame_tick = self.frame_tick.saturating_add(1);
        for t in &mut self.targets {
            t.in_use = false;
        }
    }

    /// Advances the idle clock by one frame, marks all targets available, and evicts any target
    /// unused for at least `max_idle_frames` frames.
    pub fn reset_frame_and_evict(&mut self, max_idle_frames: u64, free: impl FnMut(T)) -> usize {
        self.reset_frame();
        self.evict_idle(max_idle_frames, free)
    }

    /// Evicts targets that are not currently in use and have not been acquired for at least
    /// `max_idle_frames` frames, invoking `free` for each reclaimed target.
    pub fn evict_idle(&mut self, max_idle_frames: u64, mut free: impl FnMut(T)) -> usize {
        let now = self.frame_tick;
        let mut evicted = 0usize;
        let mut i = 0usize;
        while i < self.targets.len() {
            let expired = !self.targets[i].in_use
                && now.saturating_sub(self.targets[i].last_used_frame) >= max_idle_frames;
            if expired {
                let removed = self.targets.swap_remove(i);
                free(removed.item);
                evicted += 1;
            } else {
                i += 1;
            }
        }
        evicted
    }

    pub fn acquire(
        &mut self,
        w: u32,
        h: u32,
        cap: Option<usize>,
        cap_err: &'static str,
        mut alloc: impl FnMut(u32, u32, usize) -> Result<T, FfiError>,
    ) -> Result<usize, FfiError> {
        let (bw, bh) = (w.max(16).next_power_of_two(), h.max(16).next_power_of_two());
        let best = self
            .targets
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                !t.in_use
                    && t.extent[0] >= w
                    && t.extent[1] >= h
                    && t.extent[0] <= bw * 2
                    && t.extent[1] <= bh * 2
            })
            .min_by_key(|(_, t)| u64::from(t.extent[0]) * u64::from(t.extent[1]))
            .map(|(i, _)| i);
        if let Some(i) = best {
            let t = &mut self.targets[i];
            t.in_use = true;
            t.last_used_frame = self.frame_tick;
            return Ok(i);
        }
        let idx = self.targets.len();
        if cap.is_some_and(|c| idx >= c) {
            return Err(FfiError::Backend(cap_err));
        }
        let item = alloc(bw, bh, idx)?;
        self.targets.push(PooledTarget {
            extent: [bw, bh],
            item,
            in_use: true,
            last_used_frame: self.frame_tick,
        });
        Ok(idx)
    }

    #[inline]
    pub fn release(&mut self, idx: usize) {
        if let Some(t) = self.targets.get_mut(idx) {
            t.in_use = false;
        }
    }

    pub fn drain_with(&mut self, mut free: impl FnMut(T)) {
        for t in self.targets.drain(..) {
            free(t.item);
        }
    }
}

/// Saved parent render-pass geometry shared by [`pop_layer`] and [`backdrop_effect`].
#[derive(Debug, Clone, Copy)]
pub struct ParentPass {
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: [u32; 4],
}

/// Minimal per-API primitive surface for the shared blur, bloom, effect-chain, layer, and backdrop drivers.
pub trait EffectOps {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError>;
    fn release(&mut self, idx: usize);
    #[allow(clippy::too_many_arguments)]
    fn pass_into(
        &mut self,
        dst: usize,
        w: u32,
        h: u32,
        src: usize,
        aux: Option<usize>,
        custom_slot: Option<u32>,
        push: [f32; 8],
    ) -> Result<(), FfiError>;
    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError>;
    fn draw_parent(
        &mut self,
        area: [u32; 4],
        src: usize,
        aux: Option<usize>,
        src_over: bool,
        push: [f32; 8],
    ) -> Result<(), FfiError>;
}

fn blur_hv(
    ops: &mut impl EffectOps,
    cur: usize,
    [w, h]: [u32; 2],
    sigma: f32,
    tap_radius: u32,
    mir: f32,
    owned: bool,
) -> Result<usize, FfiError> {
    let tmp = ops.acquire(w, h)?;
    ops.pass_into(
        tmp,
        w,
        h,
        cur,
        None,
        None,
        [
            w as f32,
            h as f32,
            6.0,
            sigma,
            1.0,
            0.0,
            tap_radius as f32,
            mir,
        ],
    )?;
    let dst = if owned { cur } else { ops.acquire(w, h)? };
    ops.pass_into(
        dst,
        w,
        h,
        tmp,
        None,
        None,
        [
            w as f32,
            h as f32,
            6.0,
            sigma,
            0.0,
            1.0,
            tap_radius as f32,
            mir,
        ],
    )?;
    ops.release(tmp);
    Ok(dst)
}

pub fn blur_gpu(
    ops: &mut impl EffectOps,
    src_idx: usize,
    w: u32,
    h: u32,
    sigma: f32,
    mirror: bool,
    keep_src: bool,
) -> Result<usize, FfiError> {
    let plan = BlurPlan::new(w, h, sigma);
    if plan.stages == 0 && plan.tap_radius == 0 {
        if keep_src {
            let dst = ops.acquire(w, h)?;
            ops.pass_into(
                dst,
                w,
                h,
                src_idx,
                None,
                None,
                [0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            )?;
            return Ok(dst);
        }
        return Ok(src_idx);
    }
    let mir = if mirror { 1.0 } else { 0.0 };
    let (mut cur, mut owned) = (src_idx, !keep_src);
    for s in 0..plan.stages {
        let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s + 1]);
        let next = ops.acquire(dw, dh)?;
        ops.pass_into(
            next,
            dw,
            dh,
            cur,
            None,
            None,
            [sw as f32, sh as f32, 5.0, mir, 0.0, 0.0, 0.0, 0.0],
        )?;
        if owned {
            ops.release(cur);
        }
        (cur, owned) = (next, true);
    }
    let [bw, bh] = plan.sizes[plan.stages];
    if plan.tap_radius > 0 {
        cur = blur_hv(
            ops,
            cur,
            [bw, bh],
            plan.sigma_eff,
            plan.tap_radius,
            mir,
            owned,
        )?;
        owned = true;
    }
    for s in (1..=plan.stages).rev() {
        let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s - 1]);
        let next = ops.acquire(dw, dh)?;
        ops.pass_into(
            next,
            dw,
            dh,
            cur,
            None,
            None,
            [
                sw as f32, sh as f32, 7.0, mir, dw as f32, dh as f32, 0.0, 0.0,
            ],
        )?;
        if owned {
            ops.release(cur);
        }
        (cur, owned) = (next, true);
    }
    Ok(cur)
}

#[allow(clippy::too_many_arguments)]
pub fn bloom_gpu(
    ops: &mut impl EffectOps,
    cur_idx: usize,
    w: u32,
    h: u32,
    threshold: f32,
    radius: f32,
    intensity: f32,
    mirror: bool,
    keep_src: bool,
) -> Result<usize, FfiError> {
    let plan = BlurPlan::new(w, h, radius);
    let mir = if mirror { 1.0 } else { 0.0 };
    let l0 = ops.acquire(w, h)?;
    ops.pass_into(
        l0,
        w,
        h,
        cur_idx,
        None,
        None,
        [0.0, 0.0, 8.0, threshold, 0.0, 0.0, 0.0, 0.0],
    )?;
    let bloom_idx = if plan.stages == 0 {
        if plan.tap_radius > 0 {
            let _ = blur_hv(ops, l0, [w, h], plan.sigma_eff, plan.tap_radius, mir, true)?;
        }
        l0
    } else {
        let mut levels = [0usize; MAX_BLUR_STAGES + 1];
        levels[0] = l0;
        for s in 0..plan.stages {
            let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s + 1]);
            let down = ops.acquire(dw, dh)?;
            ops.pass_into(
                down,
                dw,
                dh,
                levels[s],
                None,
                None,
                [sw as f32, sh as f32, 5.0, mir, 0.0, 0.0, 0.0, 0.0],
            )?;
            let small5 = s + 1 < plan.stages;
            if small5 || plan.tap_radius > 0 {
                let sig = if small5 { -1.0 } else { plan.sigma_eff };
                let _ = blur_hv(ops, down, [dw, dh], sig, plan.tap_radius, mir, true)?;
            }
            levels[s + 1] = down;
        }
        for s in (2..=plan.stages).rev() {
            let ([sw, sh], [dw, dh]) = (plan.sizes[s], plan.sizes[s - 1]);
            let blended = ops.acquire(dw, dh)?;
            ops.pass_into(
                blended,
                dw,
                dh,
                levels[s],
                Some(levels[s - 1]),
                None,
                [
                    sw as f32, sh as f32, 7.0, mir, dw as f32, dh as f32, 0.5, 0.0,
                ],
            )?;
            ops.release(levels[s]);
            ops.release(levels[s - 1]);
            levels[s - 1] = blended;
        }
        let ([sw, sh], [dw, dh]) = (plan.sizes[1], plan.sizes[0]);
        ops.pass_into(
            l0,
            dw,
            dh,
            levels[1],
            None,
            None,
            [
                sw as f32, sh as f32, 7.0, mir, dw as f32, dh as f32, 0.0, 0.0,
            ],
        )?;
        ops.release(levels[1]);
        l0
    };
    let out = ops.acquire(w, h)?;
    ops.pass_into(
        out,
        w,
        h,
        cur_idx,
        Some(bloom_idx),
        None,
        [0.0, 0.0, 9.0, intensity, 0.0, 0.0, 0.0, 0.0],
    )?;
    ops.release(bloom_idx);
    if !keep_src {
        ops.release(cur_idx);
    }
    Ok(out)
}

pub fn run_chain(
    ops: &mut impl EffectOps,
    src_idx: usize,
    w: u32,
    h: u32,
    chain: &[GpuEffectOp],
    mirror: bool,
    keep_src: bool,
) -> Result<usize, FfiError> {
    let (mut cur, mut keep) = (src_idx, keep_src);
    for &op in chain {
        let next = match op {
            GpuEffectOp::Blur { sigma } => blur_gpu(ops, cur, w, h, sigma, mirror, keep)?,
            GpuEffectOp::Bloom {
                threshold,
                radius,
                intensity,
            } => bloom_gpu(ops, cur, w, h, threshold, radius, intensity, mirror, keep)?,
            GpuEffectOp::Glow {
                color_vec4,
                radius,
                intensity,
            } => {
                let blurred = blur_gpu(ops, cur, w, h, radius, mirror, true)?;
                let out = ops.acquire(w, h)?;
                ops.pass_into(
                    out,
                    w,
                    h,
                    cur,
                    Some(blurred),
                    None,
                    [
                        w as f32,
                        h as f32,
                        10.0,
                        intensity,
                        0.0,
                        0.0,
                        color_vec4 as f32,
                        0.0,
                    ],
                )?;
                ops.release(blurred);
                if !keep {
                    ops.release(cur);
                }
                out
            }
            GpuEffectOp::Shadow {
                offset,
                radius,
                color_vec4,
            } => {
                let blurred = blur_gpu(ops, cur, w, h, radius, mirror, true)?;
                let out = ops.acquire(w, h)?;
                ops.pass_into(
                    out,
                    w,
                    h,
                    cur,
                    Some(blurred),
                    None,
                    [
                        w as f32,
                        h as f32,
                        10.0,
                        1.0,
                        offset[0],
                        offset[1],
                        color_vec4 as f32,
                        0.0,
                    ],
                )?;
                ops.release(blurred);
                if !keep {
                    ops.release(cur);
                }
                out
            }
            GpuEffectOp::ColorMatrix { style_vec4 } => {
                let out = ops.acquire(w, h)?;
                ops.pass_into(
                    out,
                    w,
                    h,
                    cur,
                    None,
                    None,
                    [0.0, 0.0, 11.0, style_vec4 as f32, 0.0, 0.0, 0.0, 0.0],
                )?;
                if !keep {
                    ops.release(cur);
                }
                out
            }
            GpuEffectOp::Custom {
                slot,
                param_vec4,
                time,
                scale,
            } => {
                let out = ops.acquire(w, h)?;
                let push = [
                    w as f32,
                    h as f32,
                    time,
                    scale,
                    f32::from_bits(param_vec4),
                    f32::from_bits(u32::from(mirror)),
                    0.0,
                    0.0,
                ];
                ops.pass_into(out, w, h, cur, None, Some(slot), push)?;
                if !keep {
                    ops.release(cur);
                }
                out
            }
        };
        (cur, keep) = (next, false);
    }
    Ok(cur)
}

pub fn pop_layer(
    ops: &mut impl EffectOps,
    layer_idx: usize,
    layer: GpuLayer,
    parent: ParentPass,
    effect_ops: &[GpuEffectOp],
) -> Result<(), FfiError> {
    let [lx, ly, lw, lh] = layer.rect;
    if lw == 0 || lh == 0 {
        ops.release(layer_idx);
        return Ok(());
    }
    let slice = effect_ops
        .get(layer.effects_start as usize..(layer.effects_start + layer.effects_len) as usize)
        .unwrap_or(&[]);
    let res_idx = run_chain(ops, layer_idx, lw, lh, slice, false, false)?;
    let (dx, dy) = (
        lx.saturating_sub(parent.origin[0]),
        ly.saturating_sub(parent.origin[1]),
    );
    let Some(area) = intersect_parent_area(
        [dx, dy, lw, lh],
        layer.clip,
        parent.origin,
        parent.scissor,
        parent.pass_extent,
    ) else {
        ops.release(res_idx);
        return Ok(());
    };
    let tail = layer.tail_matrix_vec4.map_or(-1.0, |v| v as f32);
    let mask = layer.mask_vec4.map_or(-1.0, |v| v as f32);
    let bm = layer.blend as u32;
    let push = [
        dx as f32,
        dy as f32,
        12.0,
        layer.opacity.clamp(0.0, 1.0),
        tail,
        mask,
        bm as f32,
        0.0,
    ];
    if bm >= 2 {
        let pcopy = ops.acquire(lw, lh)?;
        ops.copy_parent(
            pcopy,
            lw,
            lh,
            [
                parent.pass_extent[0] as f32,
                parent.pass_extent[1] as f32,
                4.0,
                0.0,
                dx as f32,
                dy as f32,
                0.0,
                0.0,
            ],
        )?;
        ops.draw_parent(area, res_idx, Some(pcopy), false, push)?;
        ops.release(pcopy);
    } else {
        ops.draw_parent(area, res_idx, None, bm != 1, push)?;
    }
    ops.release(res_idx);
    Ok(())
}

pub fn backdrop_effect(
    ops: &mut impl EffectOps,
    bd: GpuBackdrop,
    parent: ParentPass,
    effect_ops: &[GpuEffectOp],
) -> Result<(), FfiError> {
    let [sx0, sy0, sx1, sy1] = bd.window;
    let (ww, wh) = (sx1.saturating_sub(sx0), sy1.saturating_sub(sy0));
    if ww == 0 || wh == 0 {
        return Ok(());
    }
    let [px0, py0, px1, py1] = bd.pixels;
    let (dx, dy) = (
        px0.saturating_sub(parent.origin[0]),
        py0.saturating_sub(parent.origin[1]),
    );
    let Some(area) = intersect_parent_area(
        [dx, dy, px1.saturating_sub(px0), py1.saturating_sub(py0)],
        None,
        parent.origin,
        parent.scissor,
        parent.pass_extent,
    ) else {
        return Ok(());
    };
    let wx = sx0 as i32 - parent.origin[0] as i32;
    let wy = sy0 as i32 - parent.origin[1] as i32;
    let orig_idx = ops.acquire(ww, wh)?;
    ops.copy_parent(
        orig_idx,
        ww,
        wh,
        [
            parent.pass_extent[0] as f32,
            parent.pass_extent[1] as f32,
            4.0,
            0.0,
            wx as f32,
            wy as f32,
            0.0,
            0.0,
        ],
    )?;
    let slice = effect_ops
        .get(bd.effects_start as usize..(bd.effects_start + bd.effects_len) as usize)
        .unwrap_or(&[]);
    let res_idx = if slice.is_empty() {
        orig_idx
    } else {
        run_chain(ops, orig_idx, ww, wh, slice, true, true)?
    };
    ops.draw_parent(
        area,
        res_idx,
        Some(orig_idx),
        false,
        [
            wx as f32,
            wy as f32,
            13.0,
            bd.style_vec4 as f32,
            0.0,
            0.0,
            0.0,
            0.0,
        ],
    )?;
    if res_idx != orig_idx {
        ops.release(res_idx);
    }
    ops.release(orig_idx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_pool_evicts_unused_targets_after_idle_frames() {
        let mut pool = TargetPool::<u32>::default();
        let mut next_id = 1u32;
        let a = pool
            .acquire(100, 100, None, "", |_, _, _| {
                let id = next_id;
                next_id += 1;
                Ok(id)
            })
            .unwrap();
        let b = pool
            .acquire(200, 200, None, "", |_, _, _| {
                let id = next_id;
                next_id += 1;
                Ok(id)
            })
            .unwrap();
        assert_eq!(pool.len(), 2);
        pool.release(a);
        pool.release(b);

        let mut freed = Vec::new();
        for _ in 0..4 {
            assert_eq!(pool.reset_frame_and_evict(5, |id| freed.push(id)), 0);
        }
        assert_eq!(pool.len(), 2);

        // Keep `b` alive by acquiring it on frame 4; `a` remains idle.
        let reused_b = pool
            .acquire(200, 200, None, "", |_, _, _| {
                let id = next_id;
                next_id += 1;
                Ok(id)
            })
            .unwrap();
        assert_eq!(pool.targets[reused_b].item, 2);

        // Frame 5: `a` reaches 5 idle frames and is evicted; `b` is still retained.
        assert_eq!(pool.reset_frame_and_evict(5, |id| freed.push(id)), 1);
        assert_eq!(freed, vec![1]);
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.targets[0].item, 2);

        // Frame 6..=8 keep `b` (idle 2..=4 frames); frame 9 reaches 5 idle frames and evicts it to zero.
        for _ in 0..3 {
            assert_eq!(pool.reset_frame_and_evict(5, |id| freed.push(id)), 0);
        }
        assert_eq!(pool.len(), 1);
        assert_eq!(pool.reset_frame_and_evict(5, |id| freed.push(id)), 1);
        assert_eq!(freed, vec![1, 2]);
        assert!(pool.is_empty());
    }
}
