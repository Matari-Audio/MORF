#![forbid(unsafe_code)]
//! Viewport state: DPI, host window size, and the user's UI scale.
//!
//! A window resize only changes the layout canvas. The one thing that zooms the UI is the
//! user's own UI scale, so a drag never rescales text, strokes, or widgets.

/// Declarative root-only plugin/window bounds, aspect ratio, and built-in resize grip contract.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HostBounds {
    /// Minimum allowed host logical window size `(width, height)`.
    pub min: (u32, u32),
    /// Default (1x base design) host logical window size `(width, height)`.
    pub default: (u32, u32),
    /// Optional maximum allowed host logical window size `(width, height)`.
    pub max: Option<(u32, u32)>,
    /// Optional fixed aspect ratio `(w, h)`.
    pub aspect_ratio: Option<(u32, u32)>,
    /// Whether the built-in MORF window resize grip is enabled (defaults to `true` when resizable).
    pub resize_grip: bool,
    /// Set by [`Self::with_fit_scale`]. `None`: a resize only reflows.
    pub max_fit_scale: Option<f32>,
}

/// UI scale steps per `1.0`. Coarse on purpose: a drag must not rescale text on every pixel.
const FIT_STEPS: f32 = 20.0;

impl Default for HostBounds {
    #[inline]
    fn default() -> Self {
        Self::new((960, 600), (480, 300))
    }
}

impl HostBounds {
    /// Creates resizable [`HostBounds`] with `default` and `min` logical dimensions
    /// and the built-in resize grip.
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
            resize_grip: true,
            max_fit_scale: None,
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
            resize_grip: false,
            max_fit_scale: None,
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

    /// Explicitly enables or disables the built-in MORF window resize grip.
    #[inline]
    #[must_use]
    pub const fn with_resize_grip(mut self, enabled: bool) -> Self {
        self.resize_grip = enabled;
        self
    }

    /// Scales the UI in steps of 5 % so that the [`Self::default`] layout fits the window, up to
    /// `max`. Use `1.0` for an editor that reflows when it grows but cannot reflow smaller, and more
    /// for a small fixed panel that has nothing to show in extra space. A user UI scale wins.
    #[inline]
    #[must_use]
    pub const fn with_fit_scale(mut self, max: f32) -> Self {
        self.max_fit_scale = Some(max);
        self
    }

    fn fit_scale(&self, (w, h): (f32, f32)) -> Option<f32> {
        let max = self.max_fit_scale?;
        let fit = (w / self.default.0 as f32).min(h / self.default.1 as f32);
        // The small bias keeps an exact step such as 616 / 440 = 1.4 from rounding down.
        Some(((fit.min(max) * FIT_STEPS + 0.01).floor() / FIT_STEPS).max(1.0 / FIT_STEPS))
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

    /// Clamps a candidate host logical `(width, height)` against `min`, `max`, and `aspect_ratio`.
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

        if let Some((aw_u, ah_u)) = self.aspect_ratio {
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
    /// Effective DPI scale (`host_override.or(granted_scale).unwrap_or(os_dpi)`), clamped to `[0.25, 8.0]`.
    pub dpi_scale: f64,
    /// Physical framebuffer dimensions `(round(host_logical.0 * dpi_scale), round(host_logical.1 * dpi_scale))`.
    pub phys_size: (u32, u32),
    /// Effective UI zoom factor (the clamped user UI scale, or `1.0`).
    pub effective_zoom: f32,
    /// Logical layout canvas size `(host_logical.0 / effective_zoom, host_logical.1 / effective_zoom)`.
    pub layout_size: crate::Size,
    /// Combined physical-pixels-per-layout-unit scale (`dpi_scale * effective_zoom`).
    pub ui_scale: f64,
}

/// Single source of truth for window DPI, host logical size, and UI zoom.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportState {
    /// OS monitor DPI scale factor (e.g. `1.0`, `1.25`, `1.5`, `2.0`).
    pub os_dpi: f64,
    /// Explicit DAW host DPI scale override. `Some(1.0)` is respected over `os_dpi`.
    pub host_override: Option<f64>,
    /// Retained presentation DPI scale when a host refuses a scale-driven resize while
    /// `host_override` is `None`. Keeps resolved physical/UI scaling aligned with the host-granted
    /// surface without clobbering real `os_dpi` telemetry.
    pub granted_scale: Option<f64>,
    /// Explicit Settings UI scale override (`None` = `1.0`).
    pub user_scale_override: Option<f32>,
    /// The view's window bounds, for [`HostBounds::with_fit_scale`].
    pub bounds: Option<HostBounds>,
    /// Current host logical window size `(width, height)`.
    pub host_logical: (f32, f32),
    /// Lower bound for `effective_zoom` (default `0.5`).
    pub min_zoom: f32,
    /// Upper bound for `effective_zoom` (default `4.0`).
    pub max_zoom: f32,
}

impl Default for ViewportState {
    fn default() -> Self {
        Self::new((960.0, 600.0))
    }
}

impl ViewportState {
    /// Creates a new `ViewportState` with
    /// `os_dpi = 1.0`, no host DPI override, and no user UI scale.
    #[inline]
    #[must_use]
    pub fn new(host_logical: (f32, f32)) -> Self {
        Self {
            os_dpi: 1.0,
            host_override: None,
            granted_scale: None,
            user_scale_override: None,
            bounds: None,
            host_logical: sanitize_size(host_logical),
            min_zoom: 0.5,
            max_zoom: 4.0,
        }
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

    /// Deterministically computes all derived viewport metrics from current state.
    #[inline]
    #[must_use]
    pub fn resolve(&self) -> ResolvedViewport {
        let dpi_scale = clamp_dpi(
            self.host_override
                .or(self.granted_scale)
                .unwrap_or(self.os_dpi),
        );
        let (hw, hh) = sanitize_size(self.host_logical);
        let phys_w = (f64::from(hw) * dpi_scale).round().max(1.0) as u32;
        let phys_h = (f64::from(hh) * dpi_scale).round().max(1.0) as u32;

        let effective_zoom = self.zoom_at((hw, hh));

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

    fn zoom_at(&self, host: (f32, f32)) -> f32 {
        self.user_scale_override
            .filter(|s| s.is_finite() && *s > 0.0)
            .map(|s| s.clamp(self.min_zoom, self.max_zoom.max(self.min_zoom)))
            .or_else(|| self.bounds?.fit_scale(host))
            .unwrap_or(1.0)
    }

    /// Effective DPI scale (`host_override.or(granted_scale).unwrap_or(os_dpi)`).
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

    /// Smallest host logical size whose layout canvas holds `floor`: at the user's UI scale, or at
    /// the smallest scale the window may shrink to.
    #[must_use]
    pub fn host_size_for_layout(&self, floor: crate::Size) -> (u32, u32) {
        let smallest = self
            .bounds
            .map_or(self.host_logical, |b| (b.min.0 as f32, b.min.1 as f32));
        let zoom = f64::from(self.zoom_at(smallest));
        let axis = |v: f32| {
            if v.is_finite() && v > 0.0 {
                (f64::from(v) * zoom - 1e-4).ceil().max(1.0) as u32
            } else {
                1
            }
        };
        (axis(floor.w), axis(floor.h))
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
fn sanitize_size(size: (f32, f32)) -> (f32, f32) {
    let axis = |v: f32, fallback| {
        if v.is_finite() && v > 0.0 {
            v
        } else {
            fallback
        }
    };
    (axis(size.0, 960.0), axis(size.1, 600.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_resize_never_zooms_and_only_the_user_scale_does() {
        let mut vp = ViewportState::new((800.0, 500.0));
        for scale in [None, Some(1.25)] {
            vp.user_scale_override = scale;
            let zoom = scale.unwrap_or(1.0);
            for step in 0..200 {
                vp.host_logical = (800.0 + step as f32, 500.0 + step as f32 * 0.5);
                let r = vp.resolve();
                assert_eq!(r.effective_zoom, zoom);
                assert!((r.layout_size.w * zoom - vp.host_logical.0).abs() < 1e-2);
            }
        }
        vp.user_scale_override = Some(9.0);
        assert_eq!(vp.effective_zoom(), vp.max_zoom);
    }

    #[test]
    fn fit_scale_moves_in_steps_and_keeps_the_design_inside() {
        let bounds = HostBounds::new((440, 156), (220, 78)).with_fit_scale(2.0);
        let mut vp = ViewportState::new((440.0, 156.0));
        vp.bounds = Some(bounds);
        let mut scales = Vec::new();
        for w in bounds.min.0..=1200 {
            vp.host_logical = (w as f32, w as f32 * 156.0 / 440.0);
            let (zoom, layout) = (vp.effective_zoom(), vp.layout_size());
            assert!(
                layout.w > 439.0 && layout.h > 155.0 && zoom <= 2.0,
                "{w}: {layout:?}"
            );
            scales.push(zoom);
        }
        assert!(scales.is_sorted());
        scales.dedup();
        assert_eq!(scales.len(), 31, "0.5 to 2.0 in 0.05 steps");
        // The window may shrink until the design reaches its smallest scale.
        assert_eq!(
            vp.host_size_for_layout(crate::Size::new(440.0, 156.0)),
            bounds.min
        );
        vp.user_scale_override = Some(1.5);
        assert_eq!(vp.effective_zoom(), 1.5);
    }

    #[test]
    fn host_size_for_layout_holds_the_floor_and_ignores_the_current_size() {
        let floor = crate::Size::new(481.0, 300.5);
        let mut vp = ViewportState::new((800.0, 500.0));
        for scale in [0.75, 1.0, 1.5] {
            vp.user_scale_override = Some(scale);
            vp.host_logical = (800.0, 500.0);
            let min = vp.host_size_for_layout(floor);
            vp.host_logical = (min.0 as f32, min.1 as f32);
            assert_eq!(vp.host_size_for_layout(floor), min);
            let layout = vp.layout_size();
            assert!(layout.w + 1e-2 >= floor.w && layout.h + 1e-2 >= floor.h);
        }
    }

    #[test]
    fn host_override_is_respected_over_os_dpi() {
        let mut vp = ViewportState::new((800.0, 500.0));
        vp.os_dpi = 2.0;
        assert_eq!(vp.resolve().phys_size, (1600, 1000));
        vp.host_override = Some(1.0);
        assert_eq!(vp.resolve().phys_size, (800, 500));
    }

    #[test]
    fn host_bounds_clamp_to_limits_and_aspect() {
        let free = HostBounds::new((800, 500), (400, 250));
        assert!(free.can_resize() && free.resize_grip);
        assert_eq!(free.clamp_size(200.0, 900.0), (400, 900));

        let horizontal = HostBounds::new((800, 500), (400, 500)).with_max((1200, 500));
        assert!(horizontal.can_resize_x() && !horizontal.can_resize_y());

        let fixed = HostBounds::fixed((800, 500));
        assert!(!fixed.can_resize() && !fixed.resize_grip);
        assert_eq!(fixed.clamp_size(1200.0, 300.0), (800, 500));

        let locked = free.with_aspect_ratio(8, 5).with_max((1600, 1000));
        assert_eq!(locked.clamp_size(2400.0, 1500.0), (1600, 1000));
        assert_eq!(locked.clamp_size(200.0, 100.0), (400, 250));
    }
}
