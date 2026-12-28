//! Allocation-free policy shared by native frame encoders.
use crate::{
    FrameExecDesc,
    ffi::{
        FfiError, PresentAges, PresentConfig, PresentDamage, StrokeStreamSummary, scan_commands,
    },
};

type Rect = [u32; 4];

#[derive(Debug)]
pub struct TargetState<F> {
    pub current: Option<F>,
    pub direct: Option<F>,
    pub hdr: F,
    pub config: Option<PresentConfig>,
    pub opaque: bool,
    pub frames: u64,
    pub hdr_until: u64,
}

pub fn changed(damage: Option<Rect>) -> bool {
    damage.is_none_or(|d| d[2] > 0 && d[3] > 0)
}

impl<F: Copy + PartialEq> TargetState<F> {
    fn select(&self, peak: f32, effects: bool, damage: Option<Rect>) -> (F, bool, u64) {
        if !changed(damage)
            && let Some(current) = self.current
        {
            return (current, false, self.hdr_until);
        }
        let bloom = self
            .config
            .is_some_and(|c| c.bloom_intensity > 0.0 && peak > c.bloom_threshold);
        let hdr = peak > 1.0
            || effects
            || bloom
            || self.config.is_none_or(|c| !c.direct || c.exposure != 1.0);
        let until = if hdr && changed(damage) {
            self.frames.saturating_add(30)
        } else {
            self.hdr_until
        };
        let format = self
            .direct
            .filter(|_| !hdr && self.opaque && self.frames >= until)
            .unwrap_or(self.hdr);
        (format, bloom, until)
    }
    pub fn switches(&self, peak: f32, effects: bool, damage: Option<Rect>) -> bool {
        damage.is_some()
            && self
                .current
                .is_some_and(|f| f != self.select(peak, effects, damage).0)
    }
    pub fn plan<'a>(
        mut self,
        frame: &'a FrameExecDesc<'_, '_>,
    ) -> Result<FramePlan<'a, F>, FfiError> {
        let (strokes, fx, blend) = scan_commands(frame.stream);
        let has_fx = fx || !frame.fx.is_empty();
        if frame.damage.is_none() || frame.clear_color.is_some() {
            self.opaque = frame.clear_color.is_some_and(|c| c[3] >= 1.0);
        }
        let (format, bloom, hdr_until) = self.select(
            frame.hdr_peak,
            has_fx || blend || !frame.shaders.is_empty(),
            frame.damage,
        );
        if frame.damage.is_some() && self.current.is_some_and(|f| f != format) {
            return Err(FfiError::NeedsFullFrame);
        }
        // Effects replay the bounding scissor. Clear and propagate that same footprint to every image.
        let damage = frame.damage.as_ref().map(|bbox| {
            if frame.damage_tiles.is_empty() || fx || frame.fx.merges_tiles() {
                core::slice::from_ref(bbox)
            } else {
                frame.damage_tiles
            }
        });
        let clear_tiles = if !self.opaque && frame.clear_color.is_none() && changed(frame.damage) {
            damage.unwrap_or_default()
        } else {
            &[]
        };
        Ok(FramePlan {
            format,
            bloom,
            hdr_until,
            opaque: self.opaque,
            strokes,
            has_fx,
            damage,
            clear_tiles,
            pass_clears_target: frame.damage.is_none() && frame.clear_color.is_some(),
            viewport: frame.viewport,
        })
    }
}

#[derive(Debug)]
pub struct FramePlan<'a, F> {
    pub format: F,
    pub bloom: bool,
    pub opaque: bool,
    pub hdr_until: u64,
    pub strokes: StrokeStreamSummary,
    pub has_fx: bool,
    pub pass_clears_target: bool,
    pub clear_tiles: &'a [Rect],
    damage: Option<&'a [Rect]>,
    viewport: [u32; 2],
}

#[derive(Debug)]
pub struct PresentRegion {
    pub area: Rect,
    damage: PresentDamage,
}
impl PresentRegion {
    pub fn tiles(&self) -> &[Rect] {
        self.damage.rects()
    }
    pub fn rects(&self) -> &[Rect] {
        if self.tiles().is_empty() {
            core::slice::from_ref(&self.area)
        } else {
            self.tiles()
        }
    }
}
impl<F> FramePlan<'_, F> {
    pub fn present(
        &self,
        ages: &mut PresentAges,
        image: usize,
        extent: [u32; 2],
        force_full: bool,
    ) -> PresentRegion {
        let full = self.bloom || force_full || extent != self.viewport;
        if full {
            ages.invalidate();
        }
        let damage = if extent != self.viewport {
            PresentDamage::Full
        } else {
            ages.present_rects(image, if full { None } else { self.damage })
        };
        let mut area = damage.bbox(extent);
        if area[2] == 0 || area[3] == 0 {
            area = [0, 0, extent[0], extent[1]];
        }
        PresentRegion { area, damage }
    }
}

/// Split transparent damage into copies from a fixed 256² zero source, clipping edge tiles.
pub fn clear_blocks(tiles: &[Rect], [w, h]: [u32; 2]) -> impl Iterator<Item = Rect> + '_ {
    tiles.iter().flat_map(move |&[x, y, width, height]| {
        let right = x.saturating_add(width).min(w);
        let bottom = y.saturating_add(height).min(h);
        (y..bottom).step_by(256).flat_map(move |top| {
            (x..right)
                .step_by(256)
                .map(move |left| [left, top, (right - left).min(256), (bottom - top).min(256)])
        })
    })
}

/// Distinguish built-in fills from user shader ID zero, and fills from post effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKey {
    Builtin,
    Fill(u64),
    Effect(u64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineKey<F> {
    pub shader: ShaderKey,
    pub format: F,
    pub blend: crate::BlendMode,
    pub uncovered: bool,
    pub clip: bool,
}

pub fn lookup<K: PartialEq, V: Clone>(cache: &[(K, V)], key: K) -> Option<V> {
    cache.iter().find(|s| s.0 == key).map(|s| s.1.clone())
}

pub fn binding<P: Clone>(
    pipelines: &[P],
    blends: &[crate::BlendEntry<P>],
    slot: Option<u32>,
    blend: crate::BlendMode,
) -> Result<(P, Option<P>), FfiError> {
    if let Some((_, _, pipe, second)) = blends.iter().find(|e| e.0 == slot && e.1 == blend) {
        return Ok((pipe.clone(), second.clone()));
    }
    if blend == crate::BlendMode::SrcOver {
        let idx = slot.map_or(0, |s| s as usize + 1);
        return Ok((
            pipelines
                .get(idx)
                .ok_or(FfiError::Backend("shader slot outside the frame's shaders"))?
                .clone(),
            None,
        ));
    }
    Err(FfiError::Backend("shader/blend pipeline missing"))
}

/// Backend constants for the shared premultiplied blend equations.
#[derive(Debug)]
pub struct BlendFactors<F, O, M> {
    pub zero: F,
    pub one: F,
    pub src_alpha: F,
    pub inv_src_alpha: F,
    pub inv_dst_alpha: F,
    pub dst_color: F,
    pub inv_src_color: F,
    pub add: O,
    pub rev_sub: O,
    pub rgba: M,
    pub alpha: M,
}
impl<F: Copy, O: Copy, M: Copy> BlendFactors<F, O, M> {
    #[allow(clippy::type_complexity)]
    pub fn resolve(&self, mode: crate::BlendMode, uncovered: bool) -> (bool, F, F, O, F, F, O, M) {
        use crate::BlendMode::*;
        let Self {
            zero,
            one,
            src_alpha,
            inv_src_alpha,
            inv_dst_alpha,
            dst_color,
            inv_src_color,
            add,
            rev_sub,
            rgba,
            alpha,
        } = *self;
        let over = (one, inv_src_alpha, add);
        let keep = (zero, one, add);
        let color = if uncovered {
            (inv_dst_alpha, one, add)
        } else {
            match mode {
                SrcOver | Overlay | MaskAdd => over,
                Opaque => (one, zero, add),
                Add => (one, one, add),
                Sub | MaskRemove => (one, one, rev_sub),
                Multiply => (dst_color, inv_src_alpha, add),
                Screen => (one, inv_src_color, add),
                MaskMult => (zero, src_alpha, add),
            }
        };
        let (sa, da, oa) = match (mode, uncovered) {
            (Sub | Multiply, false) => keep,
            (Screen, false) => over,
            _ => color,
        };
        let mask = if !uncovered && matches!(mode, MaskAdd | MaskRemove) {
            alpha
        } else {
            rgba
        };
        (
            uncovered || mode != Opaque,
            color.0,
            color.1,
            color.2,
            sa,
            da,
            oa,
            mask,
        )
    }
}

/// Three downsample passes followed by two additive upsample passes, in binding order.
pub fn bloom_passes(
    extent: [u32; 2],
    threshold: f32,
) -> impl Iterator<Item = (usize, [u32; 2], bool, [f32; 8])> {
    [0, 1, 2, 1, 0]
        .into_iter()
        .enumerate()
        .map(move |(i, level)| {
            let size = extent.map(|n| (n >> (level + 1)).max(1));
            let mode = match i {
                0 => 0.0,
                1 | 2 => 1.0,
                _ => 2.0,
            };
            (
                level,
                size,
                i > 2,
                [
                    1.0 / size[0] as f32,
                    1.0 / size[1] as f32,
                    mode,
                    threshold,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                ],
            )
        })
}
impl PresentConfig {
    pub fn present_push(self, uv: [f32; 2], bloom: bool, premul: bool, srgb_hw: bool) -> [f32; 8] {
        [
            uv[0],
            uv[1],
            3.0,
            if premul { 1.0 } else { 0.0 },
            if bloom { self.bloom_intensity } else { 0.0 },
            self.exposure,
            if self.dither { 1.0 / 255.0 } else { 0.0 },
            if srgb_hw { 0.0 } else { 1.0 },
        ]
    }
}

impl PresentAges {
    /// Only a successfully displayed frame may advance the image's history.
    pub fn commit_outcome(&mut self, outcome: crate::PresentOutcome) -> crate::PresentOutcome {
        if outcome != crate::PresentOutcome::Shown {
            self.invalidate();
        }
        outcome
    }
}
#[inline]
fn linear_to_srgb_channel(c: f32) -> f32 {
    let c = c.clamp(0.0, 1.0);
    if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

/// Encodes a premultiplied linear target clear color into the exact RGBA clear value expected by
/// `out` (`record_post` when `cfg.is_some()`, direct opaque LDR `record_copy` when `cfg.is_none()`).
///
/// Hardware sRGB attachments perform the transfer automatically.
#[must_use]
pub fn encode_clear_for_output(
    linear: [f32; 4],
    cfg: Option<PresentConfig>,
    srgb_hw: bool,
    premul: bool,
) -> [f32; 4] {
    if let Some(post_cfg) = cfg {
        let alpha = linear[3].clamp(0.0, 1.0);
        let mut rgb = [0.0f32; 3];
        for (dst, &ch) in rgb.iter_mut().zip(&linear[..3]) {
            let straight = if alpha > 1e-6 {
                ch.max(0.0) / alpha
            } else {
                0.0
            };
            let hdr = (straight * post_cfg.exposure).max(0.0);
            let mapped = if hdr > 0.95 {
                let over = hdr - 0.95;
                (0.95 + 0.05 * (over / (0.05 + over))).clamp(0.0, 1.0)
            } else {
                hdr.clamp(0.0, 1.0)
            };
            let encoded = if srgb_hw {
                mapped
            } else {
                linear_to_srgb_channel(mapped)
            };
            *dst = if premul { encoded * alpha } else { encoded };
        }
        [rgb[0], rgb[1], rgb[2], alpha]
    } else {
        let mut rgb = [0.0f32; 3];
        for (dst, &ch) in rgb.iter_mut().zip(&linear[..3]) {
            let c = ch.clamp(0.0, 1.0);
            *dst = if srgb_hw {
                c
            } else {
                linear_to_srgb_channel(c)
            };
        }
        [rgb[0], rgb[1], rgb[2], 1.0]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CommandEncoder, GpuFrameEffects, PresentOutcome};
    #[test]
    fn transparent_damage_and_failed_present_preserve_the_correct_pixels() {
        let enc = CommandEncoder::with_capacity(4);
        let stream = enc.finish().unwrap();
        let tiles = [[0, 0, 8, 8], [280, 260, 40, 32]];
        let frame = FrameExecDesc {
            stream: &stream,
            glyph_bake: None,
            frame_spec: 0,
            damage_tiles: &tiles,
            ssbo: [(0, 0); 2],
            record_copies: &[],
            atlas: &[],
            clear_color: None,
            viewport: [300, 270],
            hdr_peak: 1.0,
            damage: Some([0, 0, 300, 270]),
            shaders: &[],
            fx: &GpuFrameEffects::EMPTY,
        };
        let state = TargetState {
            current: Some(16),
            direct: Some(8),
            hdr: 16,
            config: Some(PresentConfig::default()),
            opaque: false,
            frames: 0,
            hdr_until: 0,
        };
        let plan = state.plan(&frame).unwrap();
        assert_eq!(plan.clear_tiles, tiles);
        assert_eq!(
            clear_blocks(plan.clear_tiles, frame.viewport).collect::<Vec<_>>(),
            [[0, 0, 8, 8], [280, 260, 20, 10]]
        );
        let mut ages = PresentAges::default();
        ages.reset(2, frame.viewport);
        assert_eq!(
            plan.present(&mut ages, 0, frame.viewport, false).area,
            [0, 0, 300, 270]
        );
        assert_eq!(
            plan.present(&mut ages, 0, frame.viewport, false)
                .tiles()
                .len(),
            2
        );
        ages.commit_outcome(PresentOutcome::Busy);
        assert!(
            plan.present(&mut ages, 0, frame.viewport, false)
                .tiles()
                .is_empty()
        );
        assert_eq!(
            plan.present(&mut ages, 0, [512, 512], false).rects(),
            [[0, 0, 512, 512]]
        );
    }
    #[test]
    fn exposure_and_hold_are_identical_for_all_formats() {
        let mut state = TargetState {
            current: Some(8),
            direct: Some(8),
            hdr: 16,
            config: Some(PresentConfig {
                exposure: 1.00001,
                ..Default::default()
            }),
            opaque: true,
            frames: 4,
            hdr_until: 0,
        };
        assert!(!state.switches(1.0, false, Some([0; 4])));
        assert!(state.switches(1.0, false, Some([0, 0, 1, 1])));
        let (format, _, until) = state.select(1.0, false, None);
        assert_eq!((format, until), (16, 34));
        state.config = Some(PresentConfig::default());
        state.hdr_until = until;
        state.frames = 33;
        assert_eq!(state.select(1.0, false, None).0, 16);
        state.frames = 34;
        assert_eq!(state.select(1.0, false, None).0, 8);
    }
}
