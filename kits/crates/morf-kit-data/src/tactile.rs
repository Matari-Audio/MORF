//! Procedural analytic brushed-metal / tactile machined surface fill.
//!
//! Purely procedural (no texture allocation; immune to sRGB normal-map decode mismatches),
//! strictly 0-Hz idle when static (zero `reads: [Time]` or pointer subscriptions), and subtle
//! enough to preserve MORF 2's flat tonal-plane hierarchy. Brushed grain pitch scales in logical
//! pixels across all positive DPI scales (`0.5×`, `1×`, `2×`, `3×`), while fine mineral speckle
//! stays anchored to the physical pixel grid.

use morf::ShaderFill;
use morf::prelude::{Align, Color, El, col};
use morf_kit::{Role, Skin, Tokens, Tone, container};

/// Orientation and texture character of a machined surface.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum TactileFinish {
    /// Horizontal brushed grain (classic rack faceplate).
    #[default]
    BrushedHorizontal,
    /// Vertical brushed grain (vertical module strip).
    BrushedVertical,
    /// Custom grain angle in radians.
    BrushedAngle(f32),
}

impl TactileFinish {
    #[must_use]
    const fn angle_rad(self) -> f32 {
        match self {
            Self::BrushedHorizontal => 0.0,
            Self::BrushedVertical => core::f32::consts::FRAC_PI_2,
            Self::BrushedAngle(rad) => rad,
        }
    }
}

/// Packed GPU/CPU uniform parameters for [`TACTILE_SURFACE`].
#[derive(Debug, Clone, Copy, PartialEq, morf_shade::Params)]
#[repr(C)]
pub struct TactileSurfaceParams {
    /// Base tonal plane colour (linear RGBA; `a` = surface opacity).
    pub base_col: [f32; 4],
    /// Emissive accent bounce colour (linear RGB) and `a` = `accent_strength` (`0.0..=1.0`).
    pub accent_col: [f32; 4],
    /// `[accent_pos.x, accent_pos.y, accent_radius_uv, grain_strength]`.
    pub accent_geom: [f32; 4],
    /// `[brush_angle_rad, bevel_px, light_strength, is_light]`.
    pub finish: [f32; 4],
}

/// Procedural brushed-metal and studio-lit machined surface fill shader.
pub static TACTILE_SURFACE: ShaderFill<TactileSurfaceParams> = morf_shade::shader! {
    name: "tactile-surface",
    params: TactileSurfaceParams,
    file: "src/shaders/tactile_surface.wgsl",
};

/// Options configuring [`tactile_surface_params`] and [`machined_surface`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TactileSurfaceOpts {
    /// Surface role determining concentric corner radius, padding, and default tonal plane.
    pub role: Role,
    /// Optional explicit tonal plane override (`None` derives from [`Self::role`]).
    pub tone: Option<Tone>,
    /// Brushed grain direction.
    pub finish: TactileFinish,
    /// Brushed micro-grain intensity (`0.0..=1.0`).
    pub grain: f32,
    /// Fixed overhead studio light and bevel depth intensity (`0.0..=1.0`).
    pub light: f32,
    /// Edge bevel width for top catchlight and bottom contact shadow (logical px).
    pub bevel_px: f32,
    /// Normalized `[0.0..=1.0, 0.0..=1.0]` UV origin of optional emissive/proximity accent bounce.
    pub accent_pos: [f32; 2],
    /// Optional emissive accent bounce colour (`None` uses `t.tone(Tone::Accent)`).
    pub accent_color: Option<Color>,
    /// Restrained emissive accent bounce strength (`0.0..=1.0`; `0.0` disables bounce).
    pub accent_strength: f32,
    /// Radial falloff radius of the accent bounce in aspect-corrected UV units.
    pub accent_radius: f32,
}

impl Default for TactileSurfaceOpts {
    fn default() -> Self {
        Self::new()
    }
}

impl TactileSurfaceOpts {
    /// Subtle, studio-lit horizontal brushed-metal defaults obeying MORF 2 tonal planes.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            role: Role::Group,
            tone: None,
            finish: TactileFinish::BrushedHorizontal,
            grain: 0.35,
            light: 0.35,
            bevel_px: 3.0,
            accent_pos: [0.5, 0.5],
            accent_color: None,
            accent_strength: 0.0,
            accent_radius: 0.42,
        }
    }

    #[must_use]
    pub const fn role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    #[must_use]
    pub const fn tone(mut self, tone: Tone) -> Self {
        self.tone = Some(tone);
        self
    }

    #[must_use]
    pub const fn finish(mut self, finish: TactileFinish) -> Self {
        self.finish = finish;
        self
    }

    #[must_use]
    pub const fn grain(mut self, strength: f32) -> Self {
        self.grain = strength;
        self
    }

    #[must_use]
    pub const fn light(mut self, strength: f32) -> Self {
        self.light = strength;
        self
    }

    #[must_use]
    pub const fn bevel(mut self, px: f32) -> Self {
        self.bevel_px = px;
        self
    }

    #[must_use]
    pub const fn accent_pos(mut self, uv: [f32; 2]) -> Self {
        self.accent_pos = uv;
        self
    }

    #[must_use]
    pub const fn accent_color(mut self, color: Color) -> Self {
        self.accent_color = Some(color);
        self
    }

    #[must_use]
    pub const fn accent_strength(mut self, strength: f32) -> Self {
        self.accent_strength = strength;
        self
    }

    #[must_use]
    pub const fn accent_radius(mut self, radius_uv: f32) -> Self {
        self.accent_radius = radius_uv;
        self
    }

    /// Convenience setter for static/state-derived emissive bounce `(pos_uv, color, strength)`.
    #[must_use]
    pub const fn accent(mut self, pos_uv: [f32; 2], color: Color, strength: f32) -> Self {
        self.accent_pos = pos_uv;
        self.accent_color = Some(color);
        self.accent_strength = strength;
        self
    }
}

fn sanitize(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

/// Derives theme-aware [`TactileSurfaceParams`] from `t` and `opts`.
#[must_use]
pub fn tactile_surface_params(t: &Tokens, opts: TactileSurfaceOpts) -> TactileSurfaceParams {
    let colors = t.color_tokens();
    let base_tone = opts
        .tone
        .unwrap_or_else(|| Tone::of(opts.role.assumed_plane()));
    let base_col = t.tone(base_tone).to_linear_rgba().to_array();

    let accent_strength = sanitize(opts.accent_strength, 0.0).clamp(0.0, 1.0);
    let accent_rgb = opts
        .accent_color
        .unwrap_or_else(|| t.tone(Tone::Accent))
        .to_linear_rgba()
        .to_array();
    let accent_col = [accent_rgb[0], accent_rgb[1], accent_rgb[2], accent_strength];

    let ax = sanitize(opts.accent_pos[0], 0.5).clamp(0.0, 1.0);
    let ay = sanitize(opts.accent_pos[1], 0.5).clamp(0.0, 1.0);
    let radius = sanitize(opts.accent_radius, 0.42).clamp(0.08, 2.0);
    let grain = sanitize(opts.grain, 0.35).clamp(0.0, 1.0);

    let angle = sanitize(opts.finish.angle_rad(), 0.0);
    let bevel = sanitize(opts.bevel_px, 3.0).clamp(1.0, 16.0);
    let light = sanitize(opts.light, 0.35).clamp(0.0, 1.0);

    TactileSurfaceParams {
        base_col,
        accent_col,
        accent_geom: [ax, ay, radius, grain],
        finish: [angle, bevel, light, f32::from(u8::from(colors.light))],
    }
}

/// A tactile machined surface container rendered purely procedurally by [`TACTILE_SURFACE`]
/// (no texture allocation, 0-Hz idle when static), preserving MORF 2 concentric radii and tonal
/// plane hierarchy.
#[must_use]
pub fn machined_surface(
    t: &Tokens,
    opts: TactileSurfaceOpts,
    children: impl IntoIterator<Item = El>,
) -> El {
    let params = tactile_surface_params(t, opts);
    let el = match opts.role {
        Role::Group => container::card(t, children),
        Role::Floating => container::popover(t, children),
        Role::Inset => container::well(t, children),
        other => {
            let r = t.rhythm();
            let body = col(children).gap(r.peer).align(Align::Stretch);
            Skin::new(other).apply(t, body.pad(r.group))
        }
    };
    el.shader(&TACTILE_SURFACE, params)
}
