//! Layer and backdrop post-processing effects (`Effect`, `EffectChain`, `ShaderEffect<P>`).
//! Built-in effects share one kernel definition across both the GPU (`post.frag`) and CPU (`morf-gpu::effects`).

pub use morf_gpu::{BlendMode, ColorMatrix, EffectFn, EffectOp, EffectShaderDesc};

use crate::{Color, ParamField, ShaderParams};

/// A user-authored layer/backdrop effect compiled by `morf_shade::effect!`, parameterised by `P`.
#[derive(Debug)]
pub struct ShaderEffect<P> {
    pub desc: EffectShaderDesc,
    pub params: &'static [ParamField],
    _params: core::marker::PhantomData<fn() -> P>,
}

impl<P> ShaderEffect<P> {
    #[must_use]
    pub const fn new(desc: EffectShaderDesc, params: &'static [ParamField]) -> Self {
        Self {
            desc,
            params,
            _params: core::marker::PhantomData,
        }
    }
}

/// One post-processing effect in an [`EffectChain`].
#[derive(Debug, Clone)]
pub enum Effect {
    /// Variance-compensated Gaussian pyramid blur (Visage algorithm), `radius` = sigma in logical px.
    Blur { radius: f32 },
    /// Threshold + multi-octave Visage bloom added onto the layer in linear HDR.
    Bloom {
        threshold: f32,
        radius: f32,
        intensity: f32,
    },
    /// Blurred alpha tinted by `color` * `intensity`, composited under the layer content.
    Glow {
        color: Color,
        radius: f32,
        intensity: f32,
    },
    /// Offset blurred alpha tinted by `color`, composited under the layer content.
    Shadow {
        offset: [f32; 2],
        radius: f32,
        color: Color,
    },
    /// 4x5 affine colour matrix on straight linear RGBA; consecutive matrices fold into one pass (zgui).
    ColorMatrix([f32; 20]),
    /// User effect shader (`morf_shade::effect!`) sampling the layer with `sample(uv)`.
    Custom {
        effect: &'static EffectShaderDesc,
        params: Vec<f32>,
        time: f32,
    },
}

impl PartialEq for Effect {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Blur { radius: a }, Self::Blur { radius: b }) => a == b,
            (
                Self::Bloom {
                    threshold: t1,
                    radius: r1,
                    intensity: i1,
                },
                Self::Bloom {
                    threshold: t2,
                    radius: r2,
                    intensity: i2,
                },
            ) => t1 == t2 && r1 == r2 && i1 == i2,
            (
                Self::Glow {
                    color: c1,
                    radius: r1,
                    intensity: i1,
                },
                Self::Glow {
                    color: c2,
                    radius: r2,
                    intensity: i2,
                },
            ) => c1 == c2 && r1 == r2 && i1 == i2,
            (
                Self::Shadow {
                    offset: o1,
                    radius: r1,
                    color: c1,
                },
                Self::Shadow {
                    offset: o2,
                    radius: r2,
                    color: c2,
                },
            ) => o1 == o2 && r1 == r2 && c1 == c2,
            (Self::ColorMatrix(a), Self::ColorMatrix(b)) => a == b,
            (
                Self::Custom {
                    effect: e1,
                    params: p1,
                    time: t1,
                },
                Self::Custom {
                    effect: e2,
                    params: p2,
                    time: t2,
                },
            ) => e1.id == e2.id && p1 == p2 && t1 == t2,
            _ => false,
        }
    }
}

/// An ordered chain of effects applied to a layer or backdrop.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EffectChain {
    pub effects: Vec<Effect>,
}

impl EffectChain {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            effects: Vec::new(),
        }
    }
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.effects.is_empty()
    }
    #[inline]
    #[must_use]
    pub fn push(mut self, effect: Effect) -> Self {
        self.effects.push(effect);
        self
    }
    #[inline]
    #[must_use]
    pub fn blur(self, radius: f32) -> Self {
        self.push(Effect::Blur { radius })
    }
    #[inline]
    #[must_use]
    pub fn bloom(self, threshold: f32, radius: f32, intensity: f32) -> Self {
        self.push(Effect::Bloom {
            threshold,
            radius,
            intensity,
        })
    }
    #[inline]
    #[must_use]
    pub fn glow(self, color: Color, radius: f32, intensity: f32) -> Self {
        self.push(Effect::Glow {
            color,
            radius,
            intensity,
        })
    }
    #[inline]
    #[must_use]
    pub fn shadow(self, offset: [f32; 2], radius: f32, color: Color) -> Self {
        self.push(Effect::Shadow {
            offset,
            radius,
            color,
        })
    }
    #[inline]
    #[must_use]
    pub fn color_matrix(self, m: [f32; 20]) -> Self {
        self.push(Effect::ColorMatrix(m))
    }
    #[inline]
    #[must_use]
    pub fn matrix(self, m: ColorMatrix) -> Self {
        self.push(Effect::ColorMatrix(m.0))
    }
    #[inline]
    #[must_use]
    pub fn brightness(self, amount: f32) -> Self {
        self.matrix(ColorMatrix::brightness(amount))
    }
    #[inline]
    #[must_use]
    pub fn contrast(self, amount: f32) -> Self {
        self.matrix(ColorMatrix::contrast(amount))
    }
    #[inline]
    #[must_use]
    pub fn saturate(self, amount: f32) -> Self {
        self.matrix(ColorMatrix::saturate(amount))
    }
    #[inline]
    #[must_use]
    pub fn grayscale(self, amount: f32) -> Self {
        self.matrix(ColorMatrix::grayscale(amount))
    }
    #[inline]
    #[must_use]
    pub fn hue_rotate(self, radians: f32) -> Self {
        self.matrix(ColorMatrix::hue_rotate(radians))
    }
    #[inline]
    #[must_use]
    pub fn invert(self, amount: f32) -> Self {
        self.matrix(ColorMatrix::invert(amount))
    }
    #[inline]
    #[must_use]
    pub fn sepia(self, amount: f32) -> Self {
        self.matrix(ColorMatrix::sepia(amount))
    }

    /// Appends a user effect shader (`morf_shade::effect!`) with typed parameters `P`.
    #[must_use]
    pub fn custom<P: ShaderParams>(self, effect: &'static ShaderEffect<P>, params: P) -> Self {
        let mut packed = Vec::with_capacity(P::LEN);
        params.pack(&mut packed);
        self.push(Effect::Custom {
            effect: &effect.desc,
            params: packed,
            time: 0.0,
        })
    }

    /// Whether any custom effect in the chain reads `in.time`.
    #[must_use]
    pub fn reads_time(&self) -> bool {
        self.effects
            .iter()
            .any(|e| matches!(e, Effect::Custom { effect, .. } if effect.reads_time))
    }

    /// Total spatial reach in device pixels at scale `s` (for layer target expansion and damage propagation).
    #[must_use]
    pub fn reach_px(&self, s: f32) -> f32 {
        let mut total = 0.0f32;
        for e in &self.effects {
            total += match e {
                Effect::Blur { radius } => morf_gpu::blur_reach_px(*radius * s),
                Effect::Bloom {
                    radius, intensity, ..
                } if *intensity > 0.0 => morf_gpu::blur_reach_px(*radius * s),
                Effect::Glow {
                    radius,
                    intensity,
                    color,
                } if *intensity > 0.0 && color.0.a > 0.0 => morf_gpu::blur_reach_px(*radius * s),
                Effect::Shadow {
                    offset,
                    radius,
                    color,
                } if color.0.a > 0.0 => {
                    offset[0].abs().max(offset[1].abs()) * s + morf_gpu::blur_reach_px(*radius * s)
                }
                Effect::Custom { effect, .. } => (effect.reach.max(0.0) * s).ceil(),
                _ => 0.0,
            };
        }
        total.min(morf_gpu::effects::MAX_EFFECT_REACH)
    }

    /// How far this chain can carry a changed pixel, in device px at scale `s`: the full support of its filters,
    /// whose faint tails [`Self::reach_px`] leaves out. Infinite when a shadow offset or a custom effect does not bound it.
    pub(crate) fn spread_px(&self, s: f32) -> f32 {
        let blur = |radius: f32| {
            let plan = morf_gpu::effects::BlurPlan::new(u32::MAX, u32::MAX, radius * s);
            match (plan.stages, plan.tap_radius as f32) {
                (0, tap) => tap,
                // Each halving and doubling reads beside its texel, and the steps between blur by two more.
                (n, tap) => (tap + 5.0) * (1u32 << n) as f32,
            }
        };
        self.effects
            .iter()
            .map(|e| match e {
                Effect::Blur { radius }
                | Effect::Bloom { radius, .. }
                | Effect::Glow { radius, .. } => blur(*radius),
                Effect::Shadow { offset, radius, .. } => {
                    if offset.iter().all(|v| v.is_finite()) {
                        offset[0].abs().max(offset[1].abs()) * s + 1.0 + blur(*radius)
                    } else {
                        f32::INFINITY
                    }
                }
                Effect::Custom { effect, .. } => {
                    let reach = effect.reach * s;
                    if reach.is_finite() {
                        reach.max(0.0).ceil()
                    } else {
                        f32::INFINITY
                    }
                }
                _ => 0.0,
            })
            .sum()
    }

    /// Lowers this chain into device-px [`EffectOp`]s shared by both CPU and GPU renderers.
    #[must_use]
    pub fn to_ops(&self, s: f32) -> Vec<EffectOp> {
        self.effects
            .iter()
            .map(|e| match e {
                Effect::Blur { radius } => EffectOp::Blur {
                    radius: *radius * s,
                },
                Effect::Bloom {
                    threshold,
                    radius,
                    intensity,
                } => EffectOp::Bloom {
                    threshold: *threshold,
                    radius: *radius * s,
                    intensity: *intensity,
                },
                Effect::Glow {
                    color,
                    radius,
                    intensity,
                } => EffectOp::Glow {
                    color: color.to_linear_rgba().to_array(),
                    radius: *radius * s,
                    intensity: *intensity,
                },
                Effect::Shadow {
                    offset,
                    radius,
                    color,
                } => EffectOp::Shadow {
                    offset: [offset[0] * s, offset[1] * s],
                    radius: *radius * s,
                    color: color.to_linear_rgba().to_array(),
                },
                Effect::ColorMatrix(m) => EffectOp::ColorMatrix(ColorMatrix(*m)),
                Effect::Custom {
                    effect,
                    params,
                    time,
                } => EffectOp::Custom {
                    desc: effect,
                    params: params.clone(),
                    time: *time,
                    scale: s,
                },
            })
            .collect()
    }
}

impl From<Effect> for EffectChain {
    #[inline]
    fn from(e: Effect) -> Self {
        Self { effects: vec![e] }
    }
}
