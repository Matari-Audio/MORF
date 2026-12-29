//! Liquid glass 2D SDF backdrop refraction, 3-tap RGB chromatic dispersion, and Fresnel rim.
//!
//! Strictly 0-Hz idle when static (no `reads: [Time]`), bounded inside the `12.0` logical px
//! capture reach at every positive scale (`0.5×`, `1×`, `2×`, `3×`), premultiplied-alpha safe
//! across transparent edges, and strictly inside opaque plugin windows without forcing OS window
//! transparency.

use morf::effect::{Effect, EffectChain, ShaderEffect};
use morf::prelude::{Color, El, Id, MotionPolicy, Rect, Size, Ui};
use morf_kit::{RadiusRole, Tokens, Tone, container, rim};

/// Spatial reach of [`LIQUID_GLASS_EFFECT`] in logical pixels.
pub const LIQUID_GLASS_REACH: f32 = 12.0;

/// Strict upper bound on pixel refraction + dispersion offset (logical px) kept strictly inside
/// [`LIQUID_GLASS_REACH`] so partial-damage capture never reads out-of-window pixels.
const MAX_REFRACT_PX: f32 = 11.5;

/// Minimum logical blur sigma that attaches a pre-refraction blur pass (matching MORF's
/// `MIN_BLUR_SIGMA`). Values strictly below this pass `0.0` to the shader so no phantom blur
/// padding is ever injected when no blur pass is attached.
const MIN_BLUR_SIGMA: f32 = 0.25;

/// Packed GPU/CPU uniform parameters for [`LIQUID_GLASS_EFFECT`].
#[derive(Debug, Clone, Copy, PartialEq, morf_shade::Params)]
#[repr(C)]
pub struct LiquidGlassParams {
    /// `[corner_radius_px, bevel_width_px, effective_blur_sigma_px, max_refract_logical_px]`.
    pub geom: [f32; 4],
    /// `[refract_logical_px, dispersion_logical_px, rim_strength, is_light]`.
    pub optics: [f32; 4],
    /// Linear translucent glass body tint (`[r, g, b, alpha]`).
    pub tint: [f32; 4],
    /// Linear Fresnel specular rim colour (`[r, g, b, alpha]`).
    pub rim_col: [f32; 4],
    /// Optional exact widget bounds in logical px: `[rect.x, rect.y, rect.w, rect.h]`.
    pub bounds: [f32; 4],
    /// `[clip_x0_logical, clip_y0_logical, viewport_w_logical, viewport_h_logical]`.
    pub clip_bounds: [f32; 4],
}

/// Reusable 2D SDF refraction, 3-tap chromatic dispersion, and Fresnel specular backdrop effect.
pub static LIQUID_GLASS_EFFECT: ShaderEffect<LiquidGlassParams> = morf_shade::effect! {
    name: "liquid-glass",
    params: LiquidGlassParams,
    reach: 12.0,
    file: "src/shaders/liquid_glass.wgsl",
};

/// Options configuring [`liquid_glass_effects`], [`liquid_glass_effect`], [`liquid_glass`], and
/// [`liquid_glass_with_ui`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LiquidGlassOpts {
    /// Optional corner radius override in logical px (`None` derives from `RadiusRole::Floating`).
    pub radius: Option<f32>,
    /// Width of the refractive edge bevel in logical px.
    pub bevel_px: f32,
    /// Peak Snell-like backdrop displacement at the bevel rim in logical px (clamped `<= 10.0`).
    pub refraction: f32,
    /// Peak RGB chromatic dispersion split along the bevel rim in logical px (clamped `<= 3.0`).
    pub dispersion: f32,
    /// Fresnel top-left specular rim intensity (`0.0..=1.5`).
    pub rim_strength: f32,
    /// Optional pre-refraction backdrop blur sigma in logical px (`0.0` = clear optical glass).
    pub blur: f32,
    /// Translucent overlay tint opacity (`0.0..=1.0`).
    pub tint_alpha: f32,
    /// Motion/effect degradation policy (`Reduced` skips chromatic dispersion; `Off` renders a
    /// crisp translucent tonal panel without backdrop effects).
    pub motion: MotionPolicy,
    /// Optional exact widget layout bounds and viewport size in logical px so viewport-edge
    /// clipped or small panels align their SDF bevel exactly to the widget rect.
    pub layout_bounds: Option<(Rect, Size)>,
    /// Optional ancestor compositor clip rect in logical px (e.g. a scrolling/clipped container)
    /// intersected with [`Self::layout_bounds`] when computing the backdrop capture window origin.
    pub ancestor_clip: Option<Rect>,
}

impl Default for LiquidGlassOpts {
    fn default() -> Self {
        Self::new()
    }
}

impl LiquidGlassOpts {
    /// Balanced studio liquid-glass defaults: crisp bevel refraction, restrained dispersion,
    /// and theme-adaptive Fresnel rim.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            radius: None,
            bevel_px: 10.0,
            refraction: 5.5,
            dispersion: 1.5,
            rim_strength: 0.85,
            blur: 0.0,
            tint_alpha: 0.24,
            motion: MotionPolicy::Full,
            layout_bounds: None,
            ancestor_clip: None,
        }
    }

    #[must_use]
    pub const fn radius(mut self, px: f32) -> Self {
        self.radius = Some(px);
        self
    }

    #[must_use]
    pub const fn bevel(mut self, px: f32) -> Self {
        self.bevel_px = px;
        self
    }

    #[must_use]
    pub const fn refraction(mut self, px: f32) -> Self {
        self.refraction = px;
        self
    }

    #[must_use]
    pub const fn dispersion(mut self, px: f32) -> Self {
        self.dispersion = px;
        self
    }

    #[must_use]
    pub const fn rim_strength(mut self, strength: f32) -> Self {
        self.rim_strength = strength;
        self
    }

    #[must_use]
    pub const fn blur(mut self, sigma_px: f32) -> Self {
        self.blur = sigma_px;
        self
    }

    #[must_use]
    pub const fn tint_alpha(mut self, alpha: f32) -> Self {
        self.tint_alpha = alpha;
        self
    }

    #[must_use]
    pub const fn motion(mut self, policy: MotionPolicy) -> Self {
        self.motion = policy;
        self
    }

    /// Supplies exact widget `rect` and `viewport` bounds in logical px so asymmetrically
    /// viewport-clipped or small panels compute their SDF bevel at the exact widget edges.
    #[must_use]
    pub const fn bounds(mut self, rect: Rect, viewport: Size) -> Self {
        self.layout_bounds = Some((rect, viewport));
        self
    }

    /// Supplies an ancestor compositor clip `rect` in logical px (for glass panels hosted inside
    /// a clipped/scrollable ancestor) so the capture window origin matches
    /// `backdrop_effect_region` under ancestor clip intersection.
    #[must_use]
    pub const fn clip_rect(mut self, clip: Rect) -> Self {
        self.ancestor_clip = Some(clip);
        self
    }
}

fn sanitize(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

fn effective_blur_sigma(blur: f32) -> f32 {
    let clamped = sanitize(blur, 0.0).clamp(0.0, 24.0);
    if clamped >= MIN_BLUR_SIGMA {
        clamped
    } else {
        0.0
    }
}

fn linear_rgba(c: Color) -> [f32; 4] {
    c.to_linear_rgba().to_array()
}

/// Derives theme-adaptive [`LiquidGlassParams`] from `t` and `opts`.
#[must_use]
pub fn liquid_glass_params(t: &Tokens, opts: LiquidGlassOpts) -> LiquidGlassParams {
    let colors = t.color_tokens();
    let is_light = colors.light;
    let radius = sanitize(
        opts.radius
            .unwrap_or_else(|| t.radius_for(RadiusRole::Floating)),
        t.radius_for(RadiusRole::Floating),
    )
    .max(0.0);
    let bevel = sanitize(opts.bevel_px, 10.0).clamp(1.0, 32.0);
    let blur = effective_blur_sigma(opts.blur);

    let refract = sanitize(opts.refraction, 5.5).clamp(0.0, 10.0);
    let disp = sanitize(opts.dispersion, 1.5).clamp(0.0, 3.0);
    let rim_strength = sanitize(opts.rim_strength, 0.85).clamp(0.0, 1.5);
    let tint_alpha = sanitize(opts.tint_alpha, 0.24).clamp(0.0, 0.92);

    let overlay = t.tone(Tone::Overlay);
    let tint = linear_rgba(overlay.with_alpha(tint_alpha));

    // Derive Fresnel specular highlight strictly from theme tokens so dark and light themes
    // both get crisp, balanced specular catchlights without hard-coded colour literals.
    let rim_base = if is_light {
        t.tone(Tone::Canvas).mix(t.tone(Tone::Overlay), 0.2)
    } else {
        t.tone(Tone::Ink).mix(overlay, 0.15)
    };
    let rim_alpha = if is_light { 0.88 } else { 0.62 };
    let rim_col = linear_rgba(rim_base.with_alpha(rim_alpha));

    let (bounds, clip_bounds) = match opts.layout_bounds {
        Some((r, vp))
            if r.x.is_finite()
                && r.y.is_finite()
                && r.w.is_finite()
                && r.h.is_finite()
                && vp.w.is_finite()
                && vp.h.is_finite()
                && r.w > 0.0
                && r.h > 0.0
                && vp.w > 0.0
                && vp.h > 0.0 =>
        {
            let (cx0, cy0) = match opts.ancestor_clip {
                Some(c)
                    if c.x.is_finite()
                        && c.y.is_finite()
                        && c.w.is_finite()
                        && c.h.is_finite()
                        && c.w > 0.0
                        && c.h > 0.0 =>
                {
                    (c.x.clamp(0.0, vp.w), c.y.clamp(0.0, vp.h))
                }
                _ => (0.0, 0.0),
            };
            ([r.x, r.y, r.w, r.h], [cx0, cy0, vp.w, vp.h])
        }
        _ => ([0.0; 4], [0.0; 4]),
    };

    LiquidGlassParams {
        geom: [radius, bevel, blur, MAX_REFRACT_PX],
        optics: [refract, disp, rim_strength, f32::from(u8::from(is_light))],
        tint,
        rim_col,
        bounds,
        clip_bounds,
    }
}

/// Builds the full backdrop [`EffectChain`] for `opts`, honouring `opts.blur` and [`MotionPolicy`]
/// degradation (`Full` = optional pre-blur when `blur >= 0.25` + [`LIQUID_GLASS_EFFECT`];
/// `Reduced` = lightweight blur only; `Off` = `None`).
#[must_use]
pub fn liquid_glass_effects(t: &Tokens, opts: LiquidGlassOpts) -> Option<EffectChain> {
    match opts.motion {
        MotionPolicy::Off => None,
        MotionPolicy::Reduced => {
            let blur = sanitize(opts.blur, 0.0).clamp(0.0, 24.0);
            let sigma = if blur > 0.0 { blur * 0.5 } else { t.space.m };
            Some(EffectChain::new().blur(sigma))
        }
        MotionPolicy::Full => {
            let blur = effective_blur_sigma(opts.blur);
            let params = liquid_glass_params(t, opts.blur(blur));
            let mut chain = EffectChain::new();
            if blur > 0.0 {
                chain = chain.blur(blur);
            }
            Some(chain.custom(&LIQUID_GLASS_EFFECT, params))
        }
    }
}

/// Builds a standalone single-pass [`Effect`] for [`LIQUID_GLASS_EFFECT`] without a pre-blur
/// pass. Returns `None` when [`LiquidGlassOpts::motion`] is not [`MotionPolicy::Full`] and
/// zeroes `blur` in the shader parameters so patch padding is never inflated for an unattached
/// blur pass. Use [`liquid_glass_effects`] when pre-refraction blur or `MotionPolicy::Reduced`
/// blur fallback is desired.
#[must_use]
pub fn liquid_glass_effect(t: &Tokens, opts: LiquidGlassOpts) -> Option<Effect> {
    if opts.motion != MotionPolicy::Full {
        return None;
    }
    let params = liquid_glass_params(t, opts.blur(0.0));
    EffectChain::new()
        .custom(&LIQUID_GLASS_EFFECT, params)
        .effects
        .pop()
}

/// A floating translucent container using [`LIQUID_GLASS_EFFECT`] for 2D SDF bevel refraction,
/// 3-tap RGB chromatic dispersion, and a theme-adaptive Fresnel specular rim.
///
/// Stays strictly inside opaque plugin windows (never requests OS window transparency) and
/// degrades cleanly under [`MotionPolicy::Reduced`] (simple frost blur without chromatic
/// dispersion) and [`MotionPolicy::Off`] (crisp translucent tonal panel with zero backdrop pass).
/// When the panel can touch or clip against viewport edges, supply [`LiquidGlassOpts::bounds`]
/// or use [`liquid_glass_with_ui`].
#[must_use]
pub fn liquid_glass(
    t: &Tokens,
    opts: LiquidGlassOpts,
    children: impl IntoIterator<Item = El>,
) -> El {
    let mut el = container::popover(t, children);
    if let Some(radius) = opts.radius
        && radius.is_finite()
        && radius >= 0.0
    {
        el = el.radius(radius);
    }
    match liquid_glass_effects(t, opts) {
        Some(chain) => {
            // In Full mode the shader composites `opts.tint_alpha` itself; keep the element fill
            // transparent so `composite_backdrop_effect` does not double-tint the refracted glass.
            // In Reduced mode only the blur runs, so apply a crisp translucent overlay fill.
            let fill = match opts.motion {
                MotionPolicy::Full => t.tone(Tone::Overlay).with_alpha(0.0),
                MotionPolicy::Reduced | MotionPolicy::Off => t
                    .tone(Tone::Overlay)
                    .with_alpha(opts.tint_alpha.clamp(0.68, 0.92)),
            };
            let el = el.fill(fill).backdrop_effects(chain);
            if opts.motion == MotionPolicy::Reduced {
                rim(el, t.stroke.hairline, t.tone(Tone::Hairline))
            } else {
                el
            }
        }
        None => {
            let fallback_alpha = opts.tint_alpha.clamp(0.84, 0.96);
            rim(
                el.fill(t.tone(Tone::Overlay).with_alpha(fallback_alpha)),
                t.stroke.hairline,
                t.tone(Tone::Hairline),
            )
        }
    }
}

/// Like [`liquid_glass`], automatically populating exact widget and viewport bounds from `ui`
/// (`ui.rect(id)` and `ui.viewport().layout_size()`) so edge-clipped and small panels align their
/// SDF bevel exactly without requesting extra frames (0-Hz idle).
#[must_use]
pub fn liquid_glass_with_ui(
    ui: &Ui,
    id: impl Into<Id>,
    t: &Tokens,
    mut opts: LiquidGlassOpts,
    children: impl IntoIterator<Item = El>,
) -> El {
    let id = id.into();
    if opts.layout_bounds.is_none()
        && let Some(rect) = ui.rect(id)
    {
        opts.layout_bounds = Some((rect, ui.viewport().layout_size()));
    }
    liquid_glass(t, opts, children).id(id)
}
