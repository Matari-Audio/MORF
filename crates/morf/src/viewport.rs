#![forbid(unsafe_code)]
//! Centralized viewport, DPI, and diagonal resize policy state.
//!
//! [`ViewportState`] is the single source of truth for converting OS/host DPI,
//! host logical window dimensions, [`ResizePolicy`], and an optional Settings
//! `user_scale_override` into deterministic physical framebuffer dimensions,
//! effective UI zoom, and logical layout canvas size.

/// Declarative resize policy controlling how extra window space is split between
/// UI zoom and additional logical layout canvas area.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ResizePolicy {
    /// Extra window space goes 100% to logical layout canvas (`exponent = 0.0`).
    Reflow,
    /// Uniform UI zoom proportional to `min(w / base_w, h / base_h)` (`exponent = 1.0`).
    Proportional,
    /// Weighted hybrid split between UI zoom and logical canvas:
    /// `effective_zoom = diag_ratio.powf(exponent)`.
    /// Default is `Weighted { exponent: 0.5 }` (even 50/50 split).
    Weighted { exponent: f32 },
}

impl Default for ResizePolicy {
    #[inline]
    fn default() -> Self {
        Self::Weighted { exponent: 0.5 }
    }
}

impl ResizePolicy {
    /// Returns the effective power-law exponent in `[0.0, 1.0]`.
    #[inline]
    #[must_use]
    pub fn exponent(self) -> f32 {
        match self {
            Self::Reflow => 0.0,
            Self::Proportional => 1.0,
            Self::Weighted { exponent } => {
                if exponent.is_finite() {
                    exponent.clamp(0.0, 1.0)
                } else {
                    0.5
                }
            }
        }
    }
}

/// Declarative root-only plugin/window bounds, aspect ratio, [`ResizePolicy`], and built-in resize grip contract.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostBounds {
    /// Minimum allowed host logical window size `(width, height)`.
    pub min: (u32, u32),
    /// Default (1x base design) host logical window size `(width, height)`.
    pub default: (u32, u32),
    /// Optional maximum allowed host logical window size `(width, height)`.
    pub max: Option<(u32, u32)>,
    /// Optional fixed aspect ratio `(w, h)`. When `None` and `policy == ResizePolicy::Proportional`,
    /// [`Self::effective_aspect_ratio`] auto-derives `Some(default)`.
    pub aspect_ratio: Option<(u32, u32)>,
    /// Declarative resize policy (defaults to `ResizePolicy::Weighted { exponent: 0.5 }`).
    pub policy: ResizePolicy,
    /// Whether the built-in MORF window resize grip is enabled (defaults to `true` when resizable).
    pub resize_grip: bool,
}

impl Default for HostBounds {
    #[inline]
    fn default() -> Self {
        Self::new((960, 600), (480, 300))
    }
}

impl HostBounds {
    /// Creates resizable [`HostBounds`] with `default` and `min` logical dimensions,
    /// `policy = ResizePolicy::Weighted { exponent: 0.5 }`, and `resize_grip = true`.
    #[inline]
    #[must_use]
    pub const fn new(default: (u32, u32), min: (u32, u32)) -> Self {
        let min_sz = (
            if min.0 > 0 { min.0 } else { 1 },
            if min.1 > 0 { min.1 } else { 1 },
        );
        let def_sz = (
            if default.0 > 0 { default.0 } else { min_sz.0 },
            if default.1 > 0 { default.1 } else { min_sz.1 },
        );
        Self {
            min: min_sz,
            default: def_sz,
            max: None,
            aspect_ratio: None,
            policy: ResizePolicy::Weighted { exponent: 0.5 },
            resize_grip: true,
        }
    }

    /// Creates fixed-size, non-resizable [`HostBounds`] (`min == default == max == size`, `resize_grip = false`).
    #[inline]
    #[must_use]
    pub const fn fixed(size: (u32, u32)) -> Self {
        let sz = (
            if size.0 > 0 { size.0 } else { 1 },
            if size.1 > 0 { size.1 } else { 1 },
        );
        Self {
            min: sz,
            default: sz,
            max: Some(sz),
            aspect_ratio: None,
            policy: ResizePolicy::Weighted { exponent: 0.5 },
            resize_grip: false,
        }
    }

    /// Sets the maximum host logical dimensions `(width, height)`.
    /// If the resulting bounds are non-resizable, `resize_grip` defaults to `false`.
    #[inline]
    #[must_use]
    pub const fn with_max(mut self, max: (u32, u32)) -> Self {
        let mw = if max.0 > 0 { max.0 } else { self.min.0 };
        let mh = if max.1 > 0 { max.1 } else { self.min.1 };
        self.max = Some((mw, mh));
        if !self.can_resize() {
            self.resize_grip = false;
        }
        self
    }

    /// Sets an explicit window aspect ratio `(w, h)` (ignored if either component is `0`).
    #[inline]
    #[must_use]
    pub const fn with_aspect_ratio(mut self, w: u32, h: u32) -> Self {
        self.aspect_ratio = if w > 0 && h > 0 { Some((w, h)) } else { None };
        self
    }

    /// Sets the declarative [`ResizePolicy`].
    #[inline]
    #[must_use]
    pub const fn with_policy(mut self, policy: ResizePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Explicitly enables or disables the built-in MORF window resize grip.
    #[inline]
    #[must_use]
    pub const fn with_resize_grip(mut self, enabled: bool) -> Self {
        self.resize_grip = enabled;
        self
    }

    /// Returns `true` if at least one axis permits resizing (`min.0 < max_w || min.1 < max_h`).
    #[inline]
    #[must_use]
    pub const fn can_resize(&self) -> bool {
        let (max_w, max_h) = match self.max {
            Some((w, h)) => (w, h),
            None => (u32::MAX, u32::MAX),
        };
        self.min.0 < max_w || self.min.1 < max_h
    }

    /// Returns `true` if the horizontal axis permits resizing (`min.0 < max_w`).
    #[inline]
    #[must_use]
    pub const fn can_resize_x(&self) -> bool {
        let max_w = match self.max {
            Some((w, _)) => w,
            None => u32::MAX,
        };
        self.min.0 < max_w
    }

    /// Returns `true` if the vertical axis permits resizing (`min.1 < max_h`).
    #[inline]
    #[must_use]
    pub const fn can_resize_y(&self) -> bool {
        let max_h = match self.max {
            Some((_, h)) => h,
            None => u32::MAX,
        };
        self.min.1 < max_h
    }

    /// Effective aspect ratio `(w, h)`: returns the explicit `aspect_ratio` if set, or auto-derives
    /// `Some(default)` when `policy == ResizePolicy::Proportional`.
    #[inline]
    #[must_use]
    pub const fn effective_aspect_ratio(&self) -> Option<(u32, u32)> {
        if let Some((aw, ah)) = self.aspect_ratio
            && aw > 0
            && ah > 0
        {
            return Some((aw, ah));
        }
        if matches!(self.policy, ResizePolicy::Proportional)
            && self.default.0 > 0
            && self.default.1 > 0
        {
            Some(self.default)
        } else {
            None
        }
    }

    /// Clamps a candidate host logical `(width, height)` against `min`, `max`, and [`Self::effective_aspect_ratio`].
    #[inline]
    #[must_use]
    pub fn clamp_size(&self, width: f32, height: f32) -> (u32, u32) {
        self.clamp_axis_resize(width, height, None)
    }

    pub(crate) fn clamp_axis_resize(
        &self,
        width: f32,
        height: f32,
        axis: Option<crate::Axis>,
    ) -> (u32, u32) {
        let min_w = self.min.0.max(1);
        let min_h = self.min.1.max(1);
        let (max_w, max_h) = match self.max {
            Some((mw, mh)) => (mw.max(min_w), mh.max(min_h)),
            None => (u32::MAX, u32::MAX),
        };
        let def_w = f64::from(self.default.0.max(1));
        let def_h = f64::from(self.default.1.max(1));
        let w = if width.is_finite() {
            f64::from(width).max(1.0)
        } else {
            def_w
        };
        let h = if height.is_finite() {
            f64::from(height).max(1.0)
        } else {
            def_h
        };

        if let Some((aw_u, ah_u)) = self.effective_aspect_ratio() {
            let (aw, ah) = (f64::from(aw_u), f64::from(ah_u));
            let s_min = (f64::from(min_w) / aw).max(f64::from(min_h) / ah);
            let s_max = (f64::from(max_w) / aw)
                .min(f64::from(max_h) / ah)
                .max(s_min);
            let s_raw = match axis {
                Some(crate::Axis::X) => w / aw,
                Some(crate::Axis::Y) => h / ah,
                None => (w * aw + h * ah) / (aw * aw + ah * ah),
            };
            let s = s_raw.clamp(s_min, s_max);
            let cw = (s * aw).round().clamp(f64::from(min_w), f64::from(max_w)) as u32;
            let ch = (s * ah).round().clamp(f64::from(min_h), f64::from(max_h)) as u32;
            (cw, ch)
        } else {
            let cw = w.round().clamp(f64::from(min_w), f64::from(max_w)) as u32;
            let ch = h.round().clamp(f64::from(min_h), f64::from(max_h)) as u32;
            (cw, ch)
        }
    }
}

/// Deterministic resolved viewport metrics computed by [`ViewportState::resolve`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedViewport {
    /// Effective DPI scale (`host_override.unwrap_or(os_dpi)`), clamped to `[0.25, 8.0]`.
    pub dpi_scale: f64,
    /// Physical framebuffer dimensions `(round(host_logical.0 * dpi_scale), round(host_logical.1 * dpi_scale))`.
    pub phys_size: (u32, u32),
    /// Effective UI zoom factor (combining [`ResizePolicy`] and `user_scale_override`).
    pub effective_zoom: f32,
    /// Logical layout canvas size `(host_logical.0 / effective_zoom, host_logical.1 / effective_zoom)`.
    pub layout_size: crate::Size,
    /// Combined physical-pixels-per-layout-unit scale (`dpi_scale * effective_zoom`).
    pub ui_scale: f64,
}

/// Single source of truth for window DPI, host logical size, resize policy, and UI zoom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportState {
    /// OS monitor DPI scale factor (e.g. `1.0`, `1.25`, `1.5`, `2.0`).
    pub os_dpi: f64,
    /// Explicit DAW host DPI scale override. `Some(1.0)` is respected over `os_dpi`.
    pub host_override: Option<f64>,
    /// Declarative resize policy (defaults to `ResizePolicy::Weighted { exponent: 0.5 }`).
    pub policy: ResizePolicy,
    /// Base (1x) design logical size `(width, height)`.
    pub base_size: (f32, f32),
    /// Explicit Settings UI scale override (`None` = Auto / follow `policy`, `Some(s)` = fixed zoom).
    pub user_scale_override: Option<f32>,
    /// Current host logical window size `(width, height)`.
    pub host_logical: (f32, f32),
    /// Lower bound for `effective_zoom` (default `0.5`).
    pub min_zoom: f32,
    /// Upper bound for `effective_zoom` (default `4.0`).
    pub max_zoom: f32,
    /// Internal legacy override when a `View` uses `View::zoom()` without opting into `ResizePolicy`.
    legacy_zoom: Option<f32>,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self::new((960.0, 600.0))
    }
}

impl ViewportState {
    /// Creates a new `ViewportState` with `ResizePolicy::Weighted { exponent: 0.5 }`,
    /// `os_dpi = 1.0`, `host_override = None`, `user_scale_override = None`, and `host_logical = base_size`.
    #[inline]
    #[must_use]
    pub fn new(base_size: (f32, f32)) -> Self {
        let base = sanitize_size(base_size, (960.0, 600.0));
        Self {
            os_dpi: 1.0,
            host_override: None,
            policy: ResizePolicy::default(),
            base_size: base,
            user_scale_override: None,
            host_logical: base,
            min_zoom: 0.5,
            max_zoom: 4.0,
            legacy_zoom: None,
        }
    }

    /// Sets the [`ResizePolicy`] using builder style.
    #[inline]
    #[must_use]
    pub const fn with_policy(mut self, policy: ResizePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Sets `[min_zoom, max_zoom]` bounds using builder style.
    #[inline]
    #[must_use]
    pub fn with_zoom_bounds(mut self, min_zoom: f32, max_zoom: f32) -> Self {
        let lo = if min_zoom.is_finite() && min_zoom > 0.0 {
            min_zoom
        } else {
            0.5
        };
        let hi = if max_zoom.is_finite() && max_zoom >= lo {
            max_zoom
        } else {
            lo.max(4.0)
        };
        self.min_zoom = lo;
        self.max_zoom = hi;
        self
    }

    /// Sets the internal legacy zoom (used by [`crate::host::Driver`] when a legacy `View`
    /// implements `View::zoom()` without opting into `ResizePolicy`).
    #[inline]
    pub(crate) fn set_legacy_zoom(&mut self, zoom: Option<f32>) {
        self.legacy_zoom = zoom.filter(|z| z.is_finite() && *z > 0.0);
    }

    /// Returns the diagonal ratio `min(w / base_w, h / base_h)` (or `1.0` if degenerate).
    #[inline]
    #[must_use]
    pub fn diag_ratio(&self) -> f32 {
        let (bw, bh) = self.base_size;
        let (w, h) = self.host_logical;
        if bw.is_finite()
            && bh.is_finite()
            && bw > 0.0
            && bh > 0.0
            && w.is_finite()
            && h.is_finite()
            && w > 0.0
            && h > 0.0
        {
            (w / bw).min(h / bh)
        } else {
            1.0
        }
    }

    /// Deterministically computes all derived viewport metrics from current state.
    #[inline]
    #[must_use]
    pub fn resolve(&self) -> ResolvedViewport {
        let dpi_scale = clamp_dpi(self.host_override.unwrap_or(self.os_dpi));
        let (hw, hh) = sanitize_size(self.host_logical, self.base_size);
        let phys_w = (f64::from(hw) * dpi_scale).round().max(1.0) as u32;
        let phys_h = (f64::from(hh) * dpi_scale).round().max(1.0) as u32;

        let lo = if self.min_zoom.is_finite() && self.min_zoom > 0.0 {
            self.min_zoom
        } else {
            0.5
        };
        let hi = if self.max_zoom.is_finite() && self.max_zoom >= lo {
            self.max_zoom
        } else {
            lo.max(4.0)
        };

        let effective_zoom =
            if let Some(lz) = self.legacy_zoom.filter(|z| z.is_finite() && *z > 0.0) {
                lz
            } else if let Some(s) = self
                .user_scale_override
                .filter(|s| s.is_finite() && *s > 0.0)
            {
                s.clamp(lo, hi)
            } else {
                let ratio = self.diag_ratio();
                let exp = self.policy.exponent();
                let z = if exp == 0.0 { 1.0 } else { ratio.powf(exp) };
                if z.is_finite() && z > 0.0 {
                    z.clamp(lo, hi)
                } else {
                    1.0
                }
            };

        let layout_size = crate::Size::new(hw / effective_zoom, hh / effective_zoom);
        let ui_scale = dpi_scale * f64::from(effective_zoom);

        ResolvedViewport {
            dpi_scale,
            phys_size: (phys_w, phys_h),
            effective_zoom,
            layout_size,
            ui_scale,
        }
    }

    /// Effective DPI scale (`host_override.unwrap_or(os_dpi)`).
    #[inline]
    #[must_use]
    pub fn dpi_scale(&self) -> f64 {
        self.resolve().dpi_scale
    }

    /// Physical framebuffer dimensions `(phys_w, phys_h)`.
    #[inline]
    #[must_use]
    pub fn phys_size(&self) -> (u32, u32) {
        self.resolve().phys_size
    }

    /// Effective UI zoom factor.
    #[inline]
    #[must_use]
    pub fn effective_zoom(&self) -> f32 {
        self.resolve().effective_zoom
    }

    /// Logical layout canvas size `(host_logical / effective_zoom)`.
    #[inline]
    #[must_use]
    pub fn layout_size(&self) -> crate::Size {
        self.resolve().layout_size
    }

    /// Combined physical-pixels-per-layout-unit scale (`dpi_scale * effective_zoom`).
    #[inline]
    #[must_use]
    pub fn ui_scale(&self) -> f64 {
        self.resolve().ui_scale
    }

    /// Solves in closed form for the minimal integer host logical window size `(W, H)`
    /// (`W >= host_logical.0`, `H >= host_logical.1`) satisfying `W / z(W, H) >= floor.w`
    /// and `H / z(W, H) >= floor.h` in a single resize step without multi-frame ratcheting.
    #[must_use]
    pub fn solve_host_size_for_floor(&self, floor: crate::Size) -> (u32, u32) {
        let (hw, hh) = sanitize_size(self.host_logical, self.base_size);
        let (w0, h0) = (f64::from(hw), f64::from(hh));
        let fw = if floor.w.is_finite() && floor.w > 0.0 {
            f64::from(floor.w)
        } else {
            0.0
        };
        let fh = if floor.h.is_finite() && floor.h > 0.0 {
            f64::from(floor.h)
        } else {
            0.0
        };

        let z0 = f64::from(self.effective_zoom());
        if w0 + 0.5 >= fw * z0 && h0 + 0.5 >= fh * z0 {
            return (w0.ceil().max(1.0) as u32, h0.ceil().max(1.0) as u32);
        }

        let lo_f = if self.min_zoom.is_finite() && self.min_zoom > 0.0 {
            self.min_zoom
        } else {
            0.5
        };
        let hi_f = if self.max_zoom.is_finite() && self.max_zoom >= lo_f {
            self.max_zoom
        } else {
            lo_f.max(4.0)
        };
        let (lo, hi) = (f64::from(lo_f), f64::from(hi_f));

        let alpha_f = self.policy.exponent();
        let is_const_or_prop = self
            .legacy_zoom
            .filter(|z| z.is_finite() && *z > 0.0)
            .is_some()
            || self
                .user_scale_override
                .filter(|s| s.is_finite() && *s > 0.0)
                .is_some()
            || alpha_f <= 1e-6
            || alpha_f >= 1.0 - 1e-5;

        if is_const_or_prop {
            let w = (fw * z0).max(w0).ceil().max(1.0) as u32;
            let h = (fh * z0).max(h0).ceil().max(1.0) as u32;
            return (w, h);
        }

        let alpha = f64::from(alpha_f);
        let (bw_f, bh_f) = sanitize_size(self.base_size, (960.0, 600.0));
        let (bw, bh) = (f64::from(bw_f), f64::from(bh_f));
        let p = alpha / (1.0 - alpha);

        let zw = (w0 / bw)
            .powf(alpha)
            .max(if fw > 0.0 { (fw / bw).powf(p) } else { 0.0 });
        let zh = (h0 / bh)
            .powf(alpha)
            .max(if fh > 0.0 { (fh / bh).powf(p) } else { 0.0 });
        let z_star = zw.min(zh).clamp(lo, hi);

        let mut w = (fw * z_star).max(w0).ceil().max(1.0) as u32;
        let mut h = (fh * z_star).max(h0).ceil().max(1.0) as u32;

        for _ in 0..2 {
            let mut check = *self;
            check.host_logical = (w as f32, h as f32);
            let z_check = f64::from(check.effective_zoom());
            let nw = (fw * z_check).max(w0).ceil().max(1.0) as u32;
            let nh = (fh * z_check).max(h0).ceil().max(1.0) as u32;
            if nw <= w && nh <= h {
                break;
            }
            w = w.max(nw);
            h = h.max(nh);
        }

        (w, h)
    }

    /// Computes in closed form the minimal integer host logical window size `(W, H)` satisfying
    /// `W / z(W, H) >= floor.w` and `H / z(W, H) >= floor.h`, **independent** of the current
    /// `host_logical` `(w0, h0)` so enlarging a `Proportional` or `Weighted` window never ratchets
    /// the minimum window size upward or prevents shrinking back down.
    #[must_use]
    pub fn min_host_size_for_floor(&self, floor: crate::Size) -> (u32, u32) {
        #[inline]
        fn ceil_pos(v: f64) -> u32 {
            (v - 1e-9).ceil().max(1.0) as u32
        }

        let fw = if floor.w.is_finite() && floor.w > 0.0 {
            f64::from(floor.w)
        } else {
            0.0
        };
        let fh = if floor.h.is_finite() && floor.h > 0.0 {
            f64::from(floor.h)
        } else {
            0.0
        };
        if fw <= 0.0 && fh <= 0.0 {
            return (1, 1);
        }

        let lo_f = if self.min_zoom.is_finite() && self.min_zoom > 0.0 {
            self.min_zoom
        } else {
            0.5
        };
        let hi_f = if self.max_zoom.is_finite() && self.max_zoom >= lo_f {
            self.max_zoom
        } else {
            lo_f.max(4.0)
        };
        let (lo, hi) = (f64::from(lo_f), f64::from(hi_f));

        if let Some(lz) = self.legacy_zoom.filter(|z| z.is_finite() && *z > 0.0) {
            let z = f64::from(lz);
            return (ceil_pos(fw * z), ceil_pos(fh * z));
        }
        if let Some(s) = self
            .user_scale_override
            .filter(|s| s.is_finite() && *s > 0.0)
        {
            let z = f64::from(s.clamp(lo_f, hi_f));
            return (ceil_pos(fw * z), ceil_pos(fh * z));
        }

        let alpha_f = self.policy.exponent();
        if alpha_f <= 1e-6 {
            let z = 1.0_f64.clamp(lo, hi);
            return (ceil_pos(fw * z), ceil_pos(fh * z));
        }

        let (bw_f, bh_f) = sanitize_size(self.base_size, (960.0, 600.0));
        let (bw, bh) = (f64::from(bw_f), f64::from(bh_f));

        if alpha_f >= 1.0 - 1e-5 {
            let zw = if fw <= bw { lo } else { hi };
            let zh = if fh <= bh { lo } else { hi };
            let z = zw.max(zh);
            return (ceil_pos(fw * z), ceil_pos(fh * z));
        }

        let alpha = f64::from(alpha_f);
        let p = alpha / (1.0 - alpha);
        let zw = if fw > 0.0 {
            (fw / bw).powf(p).clamp(lo, hi)
        } else {
            lo
        };
        let zh = if fh > 0.0 {
            (fh / bh).powf(p).clamp(lo, hi)
        } else {
            lo
        };
        let mut w = ceil_pos(fw * zw);
        let mut h = ceil_pos(fh * zh);

        for _ in 0..2 {
            let mut check = *self;
            check.host_logical = (w as f32, h as f32);
            let z_check = f64::from(check.effective_zoom());
            let nw = ceil_pos(fw * z_check);
            let nh = ceil_pos(fh * z_check);
            if nw <= w && nh <= h {
                break;
            }
            w = w.max(nw);
            h = h.max(nh);
        }

        (w, h)
    }
}

#[inline]
fn clamp_dpi(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    }
}

#[inline]
fn sanitize_size(size: (f32, f32), fallback: (f32, f32)) -> (f32, f32) {
    let w = if size.0.is_finite() && size.0 > 0.0 {
        size.0
    } else {
        fallback.0.max(1.0)
    };
    let h = if size.1.is_finite() && size.1 > 0.0 {
        size.1
    } else {
        fallback.1.max(1.0)
    };
    (w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_is_even_50_50_weighted() {
        let vp = ViewportState::new((800.0, 500.0));
        assert_eq!(vp.policy, ResizePolicy::Weighted { exponent: 0.5 });
        let r = vp.resolve();
        assert!((r.effective_zoom - 1.0).abs() < 1e-6);
        assert!((r.layout_size.w - 800.0).abs() < 1e-4);
        assert!((r.layout_size.h - 500.0).abs() < 1e-4);
        assert_eq!(r.phys_size, (800, 500));
        assert!((r.dpi_scale - 1.0).abs() < 1e-9);
    }

    #[test]
    fn weighted_2x_diagonal_splits_sqrt2_zoom_and_sqrt2_canvas() {
        let mut vp = ViewportState::new((800.0, 500.0));
        vp.host_logical = (1600.0, 1000.0);
        let r = vp.resolve();
        let expected_zoom = std::f32::consts::SQRT_2;
        assert!(
            (r.effective_zoom - expected_zoom).abs() < 1e-5,
            "got {}",
            r.effective_zoom
        );
        assert!((r.layout_size.w - 800.0 * expected_zoom).abs() < 1e-2);
        assert!((r.layout_size.h - 500.0 * expected_zoom).abs() < 1e-2);
        // Logical canvas area doubles (1.414x * 1.414x = 2.0x).
        let area_ratio = (r.layout_size.w * r.layout_size.h) / (800.0 * 500.0);
        assert!(
            (area_ratio - 2.0).abs() < 1e-3,
            "area ratio got {area_ratio}"
        );
    }

    #[test]
    fn horizontal_only_drag_keeps_1x_zoom_and_gives_100pct_width_to_canvas() {
        let mut vp = ViewportState::new((800.0, 500.0));
        vp.host_logical = (1600.0, 500.0);
        let r = vp.resolve();
        assert!((vp.diag_ratio() - 1.0).abs() < 1e-6);
        assert!((r.effective_zoom - 1.0).abs() < 1e-6);
        assert!((r.layout_size.w - 1600.0).abs() < 1e-4);
        assert!((r.layout_size.h - 500.0).abs() < 1e-4);
    }

    #[test]
    fn reflow_and_proportional_policies_work_declaratively() {
        let mut reflow = ViewportState::new((800.0, 500.0)).with_policy(ResizePolicy::Reflow);
        reflow.host_logical = (1600.0, 1000.0);
        let rr = reflow.resolve();
        assert!((rr.effective_zoom - 1.0).abs() < 1e-6);
        assert!((rr.layout_size.w - 1600.0).abs() < 1e-4);
        assert!((rr.layout_size.h - 1000.0).abs() < 1e-4);

        let mut prop = ViewportState::new((800.0, 500.0)).with_policy(ResizePolicy::Proportional);
        prop.host_logical = (1600.0, 1000.0);
        let rp = prop.resolve();
        assert!((rp.effective_zoom - 2.0).abs() < 1e-6);
        assert!((rp.layout_size.w - 800.0).abs() < 1e-4);
        assert!((rp.layout_size.h - 500.0).abs() < 1e-4);
    }

    #[test]
    fn settings_user_scale_override_takes_precedence_and_clamps() {
        let mut vp = ViewportState::new((800.0, 500.0));
        vp.host_logical = (1600.0, 1000.0);
        vp.user_scale_override = Some(1.5);
        let r = vp.resolve();
        assert!((r.effective_zoom - 1.5).abs() < 1e-6);
        assert!((r.layout_size.w - (1600.0 / 1.5)).abs() < 1e-3);
        assert!((r.layout_size.h - (1000.0 / 1.5)).abs() < 1e-3);

        // Clamping to [min_zoom, max_zoom]
        vp.user_scale_override = Some(9.0);
        assert!((vp.effective_zoom() - vp.max_zoom).abs() < 1e-6);
        vp.user_scale_override = Some(0.1);
        assert!((vp.effective_zoom() - vp.min_zoom).abs() < 1e-6);
    }

    #[test]
    fn host_override_some_1_0_is_respected_over_os_dpi() {
        let mut vp = ViewportState::new((800.0, 500.0));
        vp.os_dpi = 2.0;
        vp.host_override = None;
        let auto_r = vp.resolve();
        assert!((auto_r.dpi_scale - 2.0).abs() < 1e-9);
        assert_eq!(auto_r.phys_size, (1600, 1000));

        vp.host_override = Some(1.0);
        let forced_r = vp.resolve();
        assert!((forced_r.dpi_scale - 1.0).abs() < 1e-9);
        assert_eq!(forced_r.phys_size, (800, 500));
    }

    #[test]
    fn host_bounds_contract_can_resize_proportional_auto_aspect_and_fixed() {
        let resizable = HostBounds::new((800, 500), (400, 250));
        assert_eq!(resizable.default, (800, 500));
        assert_eq!(resizable.min, (400, 250));
        assert_eq!(resizable.max, None);
        assert_eq!(resizable.policy, ResizePolicy::Weighted { exponent: 0.5 });
        assert!(resizable.resize_grip);
        assert!(resizable.can_resize());
        assert_eq!(resizable.effective_aspect_ratio(), None);
        assert_eq!(resizable.clamp_size(200.0, 900.0), (400, 900));

        // 1D horizontal-only resizable bounds
        let horiz_only = HostBounds::new((800, 500), (400, 500)).with_max((1200, 500));
        assert!(horiz_only.can_resize());
        assert!(horiz_only.can_resize_x());
        assert!(!horiz_only.can_resize_y());
        assert!(horiz_only.resize_grip);

        // Fixed size disables resizing and built-in grip
        let fixed = HostBounds::fixed((800, 500));
        assert_eq!(fixed.min, (800, 500));
        assert_eq!(fixed.default, (800, 500));
        assert_eq!(fixed.max, Some((800, 500)));
        assert!(!fixed.can_resize());
        assert!(!fixed.resize_grip);
        assert_eq!(fixed.clamp_size(1200.0, 300.0), (800, 500));

        // Proportional auto-derives effective_aspect_ratio = Some(default) unless explicitly overridden
        let prop = HostBounds::new((800, 500), (400, 250))
            .with_policy(ResizePolicy::Proportional)
            .with_max((1600, 1000));
        assert_eq!(prop.effective_aspect_ratio(), Some((800, 500)));
        assert_eq!(prop.clamp_size(960.0, 600.0), (960, 600));
        assert_eq!(prop.clamp_size(2400.0, 1500.0), (1600, 1000));
        assert_eq!(prop.clamp_size(200.0, 100.0), (400, 250));

        let prop_explicit = prop.with_aspect_ratio(16, 9);
        assert_eq!(prop_explicit.effective_aspect_ratio(), Some((16, 9)));
    }

    #[test]
    fn closed_form_floor_solver_hits_exact_fixed_point_in_one_shot() {
        // Symmetric 2D floor > base_size under Weighted { exponent: 0.5 }
        let vp = ViewportState::new((800.0, 500.0));
        let (tw, th) = vp.solve_host_size_for_floor(crate::Size::new(1000.0, 625.0));
        assert_eq!((tw, th), (1250, 782));
        let mut after = vp;
        after.host_logical = (tw as f32, th as f32);
        let r = after.resolve();
        assert!((r.effective_zoom - 1.25).abs() < 1e-4);
        assert!(
            r.layout_size.w + 1e-3 >= 1000.0,
            "layout_w={}",
            r.layout_size.w
        );
        assert!(
            r.layout_size.h + 1e-3 >= 625.0,
            "layout_h={}",
            r.layout_size.h
        );
        // Re-running from solved size must be an exact idempotent fixed point!
        assert_eq!(
            after.solve_host_size_for_floor(crate::Size::new(1000.0, 625.0)),
            (tw, th)
        );

        // 1D horizontal floor > base_size (height stays at base 500 -> zoom stays 1.0 -> minimal host width is 1000, NOT 1250!)
        let (w1, h1) = vp.solve_host_size_for_floor(crate::Size::new(1000.0, 400.0));
        assert_eq!((w1, h1), (1000, 500));

        // Non-0.5 weighted exponent (alpha = 0.25)
        let vp_q = ViewportState::new((800.0, 500.0))
            .with_policy(ResizePolicy::Weighted { exponent: 0.25 });
        let (wq, hq) = vp_q.solve_host_size_for_floor(crate::Size::new(1080.0, 675.0));
        let mut after_q = vp_q;
        after_q.host_logical = (wq as f32, hq as f32);
        let rq = after_q.resolve();
        assert!(rq.layout_size.w + 1e-3 >= 1080.0 && rq.layout_size.h + 1e-3 >= 675.0);
        assert_eq!(
            after_q.solve_host_size_for_floor(crate::Size::new(1080.0, 675.0)),
            (wq, hq)
        );
    }

    #[test]
    fn holonomic_1d_vs_2d_invariant_and_scale_override_reflow() {
        let (bw, bh) = (800.0_f32, 500.0_f32);

        for k in [1.25_f32, 1.5, 2.0, 3.0] {
            // (k * Bw, Bh): 0% zoom change (1.0x), 100% horizontal layout canvas expansion
            let mut h_drag = ViewportState::new((bw, bh));
            h_drag.host_logical = (k * bw, bh);
            let rh = h_drag.resolve();
            assert!((rh.effective_zoom - 1.0).abs() < 1e-6);
            assert!((rh.layout_size.w - k * bw).abs() < 1e-4);
            assert!((rh.layout_size.h - bh).abs() < 1e-4);

            // (Bw, k * Bh): 0% zoom change (1.0x), 100% vertical layout canvas expansion
            let mut v_drag = ViewportState::new((bw, bh));
            v_drag.host_logical = (bw, k * bh);
            let rv = v_drag.resolve();
            assert!((rv.effective_zoom - 1.0).abs() < 1e-6);
            assert!((rv.layout_size.w - bw).abs() < 1e-4);
            assert!((rv.layout_size.h - k * bh).abs() < 1e-4);
        }

        // (2 * Bw, 2 * Bh): sqrt(2) zoom + sqrt(2) logical canvas on each axis
        let mut diag = ViewportState::new((bw, bh));
        diag.host_logical = (2.0 * bw, 2.0 * bh);
        let rd = diag.resolve();
        let s2 = std::f32::consts::SQRT_2;
        assert!((rd.effective_zoom - s2).abs() < 1e-5);
        assert!((rd.layout_size.w - bw * s2).abs() < 1e-3);
        assert!((rd.layout_size.h - bh * s2).abs() < 1e-3);

        // Some(1.5) user_scale_override: pure reflow at fixed 1.5x zoom across all window sizes
        for (w, h) in [
            (bw, bh),
            (2.0 * bw, bh),
            (bw, 2.0 * bh),
            (2.0 * bw, 2.0 * bh),
        ] {
            let mut ov = ViewportState::new((bw, bh));
            ov.user_scale_override = Some(1.5);
            ov.host_logical = (w, h);
            let ro = ov.resolve();
            assert!((ro.effective_zoom - 1.5).abs() < 1e-6);
            assert!((ro.layout_size.w - w / 1.5).abs() < 1e-3);
            assert!((ro.layout_size.h - h / 1.5).abs() < 1e-3);
        }
    }

    #[test]
    fn min_host_size_for_floor_is_independent_of_current_enlarged_host_logical() {
        let floor = crate::Size::new(480.0, 300.0);

        // Proportional at 1x vs 2x host_logical: min_host_size_for_floor stays (240, 150) at min_zoom=0.5.
        let mut prop_1x = ViewportState::new((800.0, 500.0));
        prop_1x.policy = ResizePolicy::Proportional;
        let mut prop_2x = prop_1x;
        prop_2x.host_logical = (1600.0, 1000.0);
        assert_eq!(prop_1x.min_host_size_for_floor(floor), (240, 150));
        assert_eq!(prop_2x.min_host_size_for_floor(floor), (240, 150));

        // Weighted { 0.5 } at 1x vs 2x host_logical: min_host_size_for_floor is identical and satisfies layout >= floor.
        let w_1x = ViewportState::new((800.0, 500.0));
        let mut w_2x = w_1x;
        w_2x.host_logical = (1600.0, 1000.0);
        let min_w_1x = w_1x.min_host_size_for_floor(floor);
        let min_w_2x = w_2x.min_host_size_for_floor(floor);
        assert_eq!(min_w_1x, min_w_2x);
        assert!(min_w_2x.0 < 480 && min_w_2x.1 < 300);
        let mut check_w = w_1x;
        check_w.host_logical = (min_w_2x.0 as f32, min_w_2x.1 as f32);
        let rw = check_w.resolve();
        assert!(rw.layout_size.w + 1e-4 >= floor.w && rw.layout_size.h + 1e-4 >= floor.h);

        // Reflow stays (480, 300); explicit user_scale_override = Some(1.5) scales floor to (720, 450).
        let mut reflow = w_2x;
        reflow.policy = ResizePolicy::Reflow;
        assert_eq!(reflow.min_host_size_for_floor(floor), (480, 300));
        let mut scaled = w_2x;
        scaled.user_scale_override = Some(1.5);
        assert_eq!(scaled.min_host_size_for_floor(floor), (720, 450));
    }
}
