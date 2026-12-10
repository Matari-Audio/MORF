#![forbid(unsafe_code)]
//! OS shell integration: 4-layer scaling algebra, mixed-DPI monitor resolution,
//! BUFFR-style edge docking, infinite-drag cursor locking, and OS preferences.

use crate::{LogicalPoint, LogicalRect, LogicalSize, PhysicalSize, ScaleFactor};

pub const MIN_USER_ZOOM: f32 = 0.5;
pub const MAX_USER_ZOOM: f32 = 3.0;
pub const MIN_FLOOR_SQUEEZE: f32 = 0.25;
pub const MAX_FLOOR_SQUEEZE: f32 = 1.0;
pub const MIN_DOCK_THICKNESS_PX: u32 = 100;
pub const MAX_DOCK_THICKNESS_PX: u32 = 1024;

#[inline]
fn clamp_finite(value: f32, min: f32, max: f32, fallback: f32) -> f32 {
    if value.is_finite() { value.clamp(min, max) } else { fallback }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EffectiveScale(f32);

impl EffectiveScale {
    #[must_use]
    pub fn new(factor: f32) -> Self {
        Self(if factor.is_finite() && factor > 0.0 { factor } else { 1.0 })
    }
    #[must_use]
    pub const fn get(self) -> f32 { self.0 }
    #[must_use]
    pub fn wayland_scale_120(self) -> u32 { (self.0 * 120.0).max(1.0).round() as u32 }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScalingContext {
    pub os_dpi: ScaleFactor,
    pub host_override: Option<ScaleFactor>,
    pub user_zoom: f32,
    pub floor_squeeze: f32,
}

impl ScalingContext {
    #[must_use]
    pub fn new(os_dpi: ScaleFactor, host_override: Option<ScaleFactor>, user_zoom: f32, floor_squeeze: f32) -> Self {
        Self {
            os_dpi,
            host_override,
            user_zoom: clamp_finite(user_zoom, MIN_USER_ZOOM, MAX_USER_ZOOM, 1.0),
            floor_squeeze: clamp_finite(floor_squeeze, MIN_FLOOR_SQUEEZE, MAX_FLOOR_SQUEEZE, 1.0),
        }
    }
    #[must_use]
    pub fn backing_scale(&self) -> f32 { self.host_override.unwrap_or(self.os_dpi).get() }
    #[must_use]
    pub fn ui_scale(&self) -> f32 {
        clamp_finite(self.user_zoom, MIN_USER_ZOOM, MAX_USER_ZOOM, 1.0)
            * clamp_finite(self.floor_squeeze, MIN_FLOOR_SQUEEZE, MAX_FLOOR_SQUEEZE, 1.0)
    }
    #[must_use]
    pub fn effective_scale(&self) -> f32 { self.backing_scale() * self.ui_scale() }
    #[must_use]
    pub fn effective(&self) -> EffectiveScale { EffectiveScale::new(self.effective_scale()) }
    #[must_use]
    pub fn logical_to_physical(&self, size: LogicalSize) -> PhysicalSize {
        let s = self.effective_scale();
        PhysicalSize { width: (size.width * s).max(0.0).round() as u32, height: (size.height * s).max(0.0).round() as u32 }
    }
    #[must_use]
    pub fn physical_to_logical(&self, size: PhysicalSize) -> LogicalSize {
        let s = self.effective_scale();
        let inv = if s > 0.0 { 1.0 / s } else { 1.0 };
        LogicalSize { width: (size.width as f32) * inv, height: (size.height as f32) * inv }
    }
    #[must_use]
    pub fn wayland_scale_120(&self) -> u32 { self.effective().wayland_scale_120() }
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonitorDesc {
    pub id: u32,
    pub name: String,
    pub work_area: LogicalRect,
    pub scale: ScaleFactor,
    pub primary: bool,
}

impl MonitorDesc {
    #[must_use]
    pub fn contains_point(&self, pt: LogicalPoint) -> bool {
        let r = self.work_area;
        pt.x >= r.x && pt.x < r.x + r.width && pt.y >= r.y && pt.y < r.y + r.height
    }
}

#[must_use]
pub fn resolve_monitor_for_point(monitors: &[MonitorDesc], pt: LogicalPoint) -> Option<&MonitorDesc> {
    monitors
        .iter()
        .find(|m| m.contains_point(pt))
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DockEdge { Top, Bottom, Left, Right }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockOptions {
    pub edge: DockEdge,
    pub thickness_px: u32,
    pub output: Option<String>,
    pub namespace: Option<String>,
}

impl DockOptions {
    #[must_use]
    pub fn new(edge: DockEdge, thickness_px: u32, output: Option<String>) -> Self {
        Self { edge, thickness_px: thickness_px.clamp(MIN_DOCK_THICKNESS_PX, MAX_DOCK_THICKNESS_PX), output, namespace: None }
    }
    #[must_use]
    pub fn with_namespace(mut self, namespace: impl Into<String>) -> Self {
        self.namespace = Some(namespace.into());
        self
    }
}

#[must_use]
pub fn resolve_dock_rect(monitors: &[MonitorDesc], opts: &DockOptions) -> Option<(u32, LogicalRect, ScaleFactor)> {
    let monitor = opts
        .output
        .as_deref()
        .and_then(|name| monitors.iter().find(|m| m.name == name))
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first())?;
    let a = monitor.work_area;
    let t = opts.thickness_px.clamp(MIN_DOCK_THICKNESS_PX, MAX_DOCK_THICKNESS_PX) as f32;
    let rect = match opts.edge {
        DockEdge::Top => LogicalRect { x: a.x, y: a.y, width: a.width, height: t.min(a.height) },
        DockEdge::Bottom => { let h = t.min(a.height); LogicalRect { x: a.x, y: a.y + a.height - h, width: a.width, height: h } }
        DockEdge::Left => LogicalRect { x: a.x, y: a.y, width: t.min(a.width), height: a.height },
        DockEdge::Right => { let w = t.min(a.width); LogicalRect { x: a.x + a.width - w, y: a.y, width: w, height: a.height } }
    };
    Some((monitor.id, rect, monitor.scale))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FrostStyle { #[default] None, AcrylicWin10, MicaWin11, HudWindowMacOs, WaylandBackgroundEffect }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WindowLevel { #[default] Normal, Floating, AlwaysOnTopSticky }

#[derive(Debug, Clone, PartialEq)]
pub struct DetachedWindowSpec {
    pub title: String,
    pub bounds: LogicalRect,
    pub dock: Option<DockOptions>,
    pub frost: FrostStyle,
    pub level: WindowLevel,
    pub resizable: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CursorCommand { HideAndConfine(LogicalPoint), WarpTo(LogicalPoint), ShowAt(LogicalPoint) }

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CursorLockSession { anchor: Option<LogicalPoint> }

impl CursorLockSession {
    #[must_use]
    pub const fn new() -> Self { Self { anchor: None } }
    #[must_use]
    pub const fn is_active(&self) -> bool { self.anchor.is_some() }
    #[must_use]
    pub fn begin(&mut self, anchor: LogicalPoint) -> CursorCommand {
        self.anchor = Some(anchor);
        CursorCommand::HideAndConfine(anchor)
    }
    #[must_use]
    pub fn on_pointer_sample(&self, pos: LogicalPoint) -> (f32, f32, Option<CursorCommand>) {
        let Some(anchor) = self.anchor else { return (0.0, 0.0, None); };
        let (dx, dy) = (pos.x - anchor.x, pos.y - anchor.y);
        if dx == 0.0 && dy == 0.0 { (0.0, 0.0, None) } else { (dx, dy, Some(CursorCommand::WarpTo(anchor))) }
    }
    #[must_use]
    pub fn release(&mut self) -> Option<CursorCommand> { self.anchor.take().map(CursorCommand::ShowAt) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorScheme { #[default] Dark, Light }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SystemPreferences {
    pub color_scheme: ColorScheme,
    pub reduced_motion: bool,
    pub high_contrast: bool,
}

impl SystemPreferences {
    #[must_use]
    pub const fn diff_changed(&self, other: &Self) -> bool {
        !matches!((self.color_scheme, other.color_scheme), (ColorScheme::Dark, ColorScheme::Dark) | (ColorScheme::Light, ColorScheme::Light))
            || self.reduced_motion != other.reduced_motion
            || self.high_contrast != other.high_contrast
    }
}
