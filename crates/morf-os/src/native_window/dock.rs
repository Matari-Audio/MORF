#![forbid(unsafe_code)]
//! Pure cross-platform geometry and OS protocol helpers for desktop edge docking.

use crate::shell::{DockEdge, DockOptions, MAX_DOCK_THICKNESS_PX, MIN_DOCK_THICKNESS_PX};

/// Style of a parentless top-level window opened via [`super::NativeWindow::open_with_options`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TopLevelKind {
    /// Floating utility / plugin tool window (default for DAW popups and floating plugin editors).
    #[default]
    Utility,
    /// Standalone desktop application window: normal WM frame, app activation on macOS,
    /// Per-Monitor V2 DPI awareness and thread-wide message pumping on Windows, opaque-black
    /// background on X11, and logical-point initial dimensions on all backends.
    Standalone,
}

/// Interactive resize constraints for a top-level window, in logical points.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowResizeLimits {
    /// Minimum client size in logical points (`None` = unconstrained).
    pub min_size: Option<(u32, u32)>,
    /// Maximum client size in logical points (`None` = unconstrained).
    pub max_size: Option<(u32, u32)>,
    /// Resize step increment in logical points (`None` = 1 pt).
    pub size_increment: Option<(u32, u32)>,
    /// Locked client aspect ratio `(width, height)` (`None` = unconstrained).
    pub aspect_ratio: Option<(u32, u32)>,
}

/// Options passed to [`super::NativeWindow::open_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowOpenOptions {
    /// When `Some`, opens a top-level window docked to the requested desktop edge.
    pub dock: Option<DockOptions>,
    /// Requested window backdrop (clamped to platform capabilities via [`crate::Backdrop::grant`]).
    pub backdrop: crate::Backdrop,
    /// Top-level window kind when opened without a parent.
    pub kind: TopLevelKind,
    /// Whether a top-level window allows interactive user resizing (ignored for docks/embedded).
    pub resizable: bool,
    /// Whether a resizable top-level window exposes maximize / zoom controls.
    pub maximizable: bool,
    /// Initial resize limits in logical points for a top-level window.
    pub limits: WindowResizeLimits,
    /// Requests an unmanaged override-redirect popup window on X11 (for transient menus/popups).
    /// Never takes an active pointer grab (`XGrabPointer`); ignored for embedded and docked windows.
    pub override_redirect: bool,
}

impl Default for WindowOpenOptions {
    fn default() -> Self {
        Self {
            dock: None,
            backdrop: crate::Backdrop::default(),
            kind: TopLevelKind::Utility,
            resizable: true,
            maximizable: true,
            limits: WindowResizeLimits::default(),
            override_redirect: false,
        }
    }
}

/// Builds a clean lowercase ASCII slug for `zwlr_layer_shell_v1::get_layer_surface`
/// (e.g. `"MORF — Side Panel (Left)"` -> `"morf-dock"`, or uses `custom` if non-empty).
#[must_use]
pub fn wayland_layer_namespace(title: &str, custom: Option<&str>) -> String {
    let slug = |raw: &str| -> String {
        let (mut out, mut dash) = (String::new(), false);
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() {
                if dash && !out.is_empty() {
                    out.push('-');
                }
                out.push(ch.to_ascii_lowercase());
                dash = false;
            } else {
                dash = true;
            }
        }
        out
    };
    if let Some(ns) = custom.map(slug).filter(|s| !s.is_empty()) {
        return ns;
    }
    let prefix = title
        .split(['—', '–', '|', ':', '('])
        .next()
        .unwrap_or(title)
        .split(" - ")
        .next()
        .unwrap_or(title);
    let s = slug(prefix);
    if s.is_empty() {
        "morf-dock".to_owned()
    } else if s.ends_with("-dock") {
        s
    } else {
        format!("{s}-dock")
    }
}

/// Clamps requested logical dock strip thickness (in points) to `MIN_DOCK_THICKNESS_PX..=MAX_DOCK_THICKNESS_PX`.
#[must_use]
pub fn clamp_dock_thickness(thickness_px: u32) -> u32 {
    thickness_px.clamp(MIN_DOCK_THICKNESS_PX, MAX_DOCK_THICKNESS_PX)
}

/// Scales a logical dock strip thickness (clamped to `MIN_DOCK_THICKNESS_PX..=MAX_DOCK_THICKNESS_PX`)
/// into physical pixels using `scale` (clamped to `[0.25, 8.0]`, defaulting to `1.0` if non-positive/NaN).
#[must_use]
pub fn scale_dock_thickness_px(logical_thickness_px: u32, scale: f64) -> u32 {
    let logical = clamp_dock_thickness(logical_thickness_px);
    let s = if scale.is_finite() && scale > 0.0 {
        scale.clamp(0.25, 8.0)
    } else {
        1.0
    };
    (f64::from(logical) * s).round().max(1.0) as u32
}

/// Computes `(anchor, width, height, exclusive_zone)` in logical points for `zwlr_layer_surface_v1`.
/// Anchors follow `wlr-layer-shell-unstable-v1.xml`: `TOP=1, BOTTOM=2, LEFT=4, RIGHT=8`.
#[must_use]
pub fn wayland_layer_spec(edge: DockEdge, thickness: u32) -> (u32, u32, u32, i32) {
    const TOP: u32 = 1;
    const BOTTOM: u32 = 2;
    const LEFT: u32 = 4;
    const RIGHT: u32 = 8;
    let t = clamp_dock_thickness(thickness);
    match edge {
        DockEdge::Left => (TOP | BOTTOM | LEFT, t, 0, t as i32),
        DockEdge::Right => (TOP | BOTTOM | RIGHT, t, 0, t as i32),
        DockEdge::Top => (TOP | LEFT | RIGHT, 0, t, t as i32),
        DockEdge::Bottom => (BOTTOM | LEFT | RIGHT, 0, t, t as i32),
    }
}

/// X11 dock panel rect `(x, y, w, h)`, `_NET_WM_STRUT_PARTIAL`, and optional legacy `_NET_WM_STRUT`.
pub type X11DockLayout = ((i32, i32, u32, u32), [u32; 12], Option<[u32; 4]>);

/// Returns `true` when another monitor in `all_monitors` intersects the outward half-strip
/// extending from `monitor_rect`'s `edge` toward the X11 root border.
#[must_use]
pub fn x11_edge_blocked_by_other_monitor(
    edge: DockEdge,
    monitor_rect: (i32, i32, u32, u32),
    all_monitors: &[(i32, i32, u32, u32)],
) -> bool {
    let (mx, my, mw, mh) = monitor_rect;
    let (m_l, m_t) = (i64::from(mx), i64::from(my));
    let (m_r, m_b) = (m_l + i64::from(mw), m_t + i64::from(mh));
    for &(ox, oy, ow, oh) in all_monitors {
        if ow == 0 || oh == 0 || (ox, oy, ow, oh) == monitor_rect {
            continue;
        }
        let (o_l, o_t) = (i64::from(ox), i64::from(oy));
        let (o_r, o_b) = (o_l + i64::from(ow), o_t + i64::from(oh));
        let blocked = match edge {
            DockEdge::Left => o_t < m_b && o_b > m_t && o_l < m_l,
            DockEdge::Right => o_t < m_b && o_b > m_t && o_r > m_r,
            DockEdge::Top => o_l < m_r && o_r > m_l && o_t < m_t,
            DockEdge::Bottom => o_l < m_r && o_r > m_l && o_b > m_b,
        };
        if blocked {
            return true;
        }
    }
    false
}

/// Computes X11 physical panel geometry `(x, y, w, h)`, root-border-relative `_NET_WM_STRUT_PARTIAL`
/// (`[u32; 12]`), and optional legacy `_NET_WM_STRUT` (`Some([u32; 4])` iff the monitor covers the
/// full orthogonal root dimension), rejecting internal edges blocked by another display.
pub fn x11_dock_geometry_and_strut(
    edge: DockEdge,
    logical_thickness: u32,
    scale: f64,
    monitor_rect: (i32, i32, u32, u32),
    all_monitors: &[(i32, i32, u32, u32)],
    root_size: (u32, u32),
    visible: bool,
) -> Result<X11DockLayout, &'static str> {
    let (mx, my, mw, mh) = monitor_rect;
    let (root_w, root_h) = root_size;
    if mw == 0 || mh == 0 || root_w == 0 || root_h == 0 {
        return Err("invalid X11 monitor or root geometry");
    }
    if mx < 0 || my < 0 {
        return Err("monitor origin is outside X11 root");
    }
    let mx_u = mx as u32;
    let my_u = my as u32;
    let m_right = mx_u
        .checked_add(mw)
        .ok_or("X11 monitor X extent overflow")?;
    let m_bottom = my_u
        .checked_add(mh)
        .ok_or("X11 monitor Y extent overflow")?;
    if m_right > root_w || m_bottom > root_h {
        return Err("monitor extent exceeds X11 root");
    }
    // If monitor topology is unknown (empty slice), fall back to requiring contact with the root border.
    let blocked = if all_monitors.is_empty() {
        match edge {
            DockEdge::Top => my_u != 0,
            DockEdge::Bottom => m_bottom != root_h,
            DockEdge::Left => mx_u != 0,
            DockEdge::Right => m_right != root_w,
        }
    } else {
        x11_edge_blocked_by_other_monitor(edge, monitor_rect, all_monitors)
    };
    if blocked {
        return Err("this X11 monitor edge cannot be reserved without covering another display");
    }
    let span = match edge {
        DockEdge::Left | DockEdge::Right => mw,
        DockEdge::Top | DockEdge::Bottom => mh,
    };
    let t = scale_dock_thickness_px(logical_thickness, scale).min(span.div_euclid(2).max(1));
    let rect = x11_edge_rect(edge, t, monitor_rect);
    let full_orthogonal_span = match edge {
        DockEdge::Left | DockEdge::Right => my_u == 0 && mh == root_h,
        DockEdge::Top | DockEdge::Bottom => mx_u == 0 && mw == root_w,
    };
    let (partial, legacy_strut) = if visible {
        let (start, len) = match edge {
            DockEdge::Left | DockEdge::Right => (my_u, mh),
            DockEdge::Top | DockEdge::Bottom => (mx_u, mw),
        };
        let end = start.saturating_add(len).saturating_sub(1);
        let (p12, s4) = match edge {
            DockEdge::Left => {
                let s = mx_u.saturating_add(t);
                ([s, 0, 0, 0, start, end, 0, 0, 0, 0, 0, 0], [s, 0, 0, 0])
            }
            DockEdge::Right => {
                let s = (root_w - m_right).saturating_add(t);
                ([0, s, 0, 0, 0, 0, start, end, 0, 0, 0, 0], [0, s, 0, 0])
            }
            DockEdge::Top => {
                let s = my_u.saturating_add(t);
                ([0, 0, s, 0, 0, 0, 0, 0, start, end, 0, 0], [0, 0, s, 0])
            }
            DockEdge::Bottom => {
                let s = (root_h - m_bottom).saturating_add(t);
                ([0, 0, 0, s, 0, 0, 0, 0, 0, 0, start, end], [0, 0, 0, s])
            }
        };
        (p12, full_orthogonal_span.then_some(s4))
    } else {
        ([0; 12], full_orthogonal_span.then_some([0; 4]))
    };
    Ok((rect, partial, legacy_strut))
}

/// Computes fallback floating borderless strip geometry on a monitor edge (no strut).
#[must_use]
pub fn x11_fallback_dock_rect(
    edge: DockEdge,
    logical_thickness: u32,
    scale: f64,
    monitor_rect: (i32, i32, u32, u32),
) -> (i32, i32, u32, u32) {
    let (_, _, mw, mh) = monitor_rect;
    let span = match edge {
        DockEdge::Left | DockEdge::Right => mw.max(1),
        DockEdge::Top | DockEdge::Bottom => mh.max(1),
    };
    let t = scale_dock_thickness_px(logical_thickness, scale).min(span.div_euclid(2).max(1));
    x11_edge_rect(
        edge,
        t,
        (monitor_rect.0, monitor_rect.1, mw.max(1), mh.max(1)),
    )
}

fn x11_edge_rect(
    edge: DockEdge,
    t: u32,
    (mx, my, mw, mh): (i32, i32, u32, u32),
) -> (i32, i32, u32, u32) {
    let ti = t as i32;
    match edge {
        DockEdge::Top => (mx, my, mw, t),
        DockEdge::Bottom => (mx, my.saturating_add_unsigned(mh).saturating_sub(ti), mw, t),
        DockEdge::Left => (mx, my, t, mh),
        DockEdge::Right => (mx.saturating_add_unsigned(mw).saturating_sub(ti), my, t, mh),
    }
}

/// Computes Win32 `(uEdge, (left, top, right, bottom))` in physical pixels for `SHAppBarMessage`,
/// scaling `logical_thickness` by `scale` (`dpi / 96.0`).
/// `ABE_LEFT=0, ABE_TOP=1, ABE_RIGHT=2, ABE_BOTTOM=3`. Supports negative secondary monitor coords.
#[must_use]
pub fn win32_appbar_edge_and_rect(
    edge: DockEdge,
    logical_thickness: u32,
    scale: f64,
    monitor_rect: (i32, i32, i32, i32),
) -> (u32, (i32, i32, i32, i32)) {
    let (l, t, r, b) = monitor_rect;
    let mw = r.saturating_sub(l).max(1);
    let mh = b.saturating_sub(t).max(1);
    let span = match edge {
        DockEdge::Left | DockEdge::Right => mw,
        DockEdge::Top | DockEdge::Bottom => mh,
    };
    let thick =
        (scale_dock_thickness_px(logical_thickness, scale) as i32).min((span.max(2) / 2).max(1));
    match edge {
        DockEdge::Left => (0, (l, t, l.saturating_add(thick), b)),
        DockEdge::Top => (1, (l, t, r, t.saturating_add(thick))),
        DockEdge::Right => (2, (r.saturating_sub(thick), t, r, b)),
        DockEdge::Bottom => (3, (l, b.saturating_sub(thick), r, b)),
    }
}

/// Computes AppKit `(x, y, width, height)` in bottom-left screen coordinates from `visibleFrame`.
#[must_use]
pub fn macos_dock_frame(
    edge: DockEdge,
    thickness: u32,
    visible_frame: (f64, f64, f64, f64),
) -> (f64, f64, f64, f64) {
    let (vx, vy, vw, vh) = visible_frame;
    let t = f64::from(clamp_dock_thickness(thickness));
    match edge {
        DockEdge::Top => {
            let h = t.min(vh);
            (vx, vy + vh - h, vw, h)
        }
        DockEdge::Bottom => {
            let h = t.min(vh);
            (vx, vy, vw, h)
        }
        DockEdge::Left => {
            let w = t.min(vw);
            (vx, vy, w, vh)
        }
        DockEdge::Right => {
            let w = t.min(vw);
            (vx + vw - w, vy, w, vh)
        }
    }
}

/// Computes headless docked `(width, height)` for a work area `(x, y, w, h)`.
#[must_use]
pub fn headless_dock_size(
    edge: DockEdge,
    thickness: u32,
    work_area: (i32, i32, u32, u32),
) -> (u32, u32) {
    let t = clamp_dock_thickness(thickness);
    let (aw, ah) = (work_area.2.max(1), work_area.3.max(1));
    match edge {
        DockEdge::Top | DockEdge::Bottom => (aw, t.min(ah)),
        DockEdge::Left | DockEdge::Right => (t.min(aw), ah),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thickness_clamps_to_bounds() {
        assert_eq!(clamp_dock_thickness(0), 100);
        assert_eq!(clamp_dock_thickness(50), 100);
        assert_eq!(clamp_dock_thickness(180), 180);
        assert_eq!(clamp_dock_thickness(2000), 1024);
    }

    #[test]
    fn wayland_layer_spec_covers_all_edges_and_clamping() {
        assert_eq!(
            wayland_layer_spec(DockEdge::Top, 180),
            (1 | 4 | 8, 0, 180, 180)
        );
        assert_eq!(
            wayland_layer_spec(DockEdge::Bottom, 50),
            (2 | 4 | 8, 0, 100, 100)
        );
        assert_eq!(
            wayland_layer_spec(DockEdge::Left, 240),
            (1 | 2 | 4, 240, 0, 240)
        );
        assert_eq!(
            wayland_layer_spec(DockEdge::Right, 2000),
            (1 | 2 | 8, 1024, 0, 1024)
        );
    }

    #[test]
    fn x11_outer_edges_and_invisible_zero_strut() {
        let mon = (0, 0, 1920, 1080);
        let mons = [mon];
        let root = (1920, 1080);
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Top, 160, 1.0, mon, &mons, root, true),
            Ok((
                (0, 0, 1920, 160),
                [0, 0, 160, 0, 0, 0, 0, 0, 0, 1919, 0, 0],
                Some([0, 0, 160, 0])
            ))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Bottom, 160, 1.0, mon, &mons, root, true),
            Ok((
                (0, 920, 1920, 160),
                [0, 0, 0, 160, 0, 0, 0, 0, 0, 0, 0, 1919],
                Some([0, 0, 0, 160])
            ))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Left, 200, 1.0, mon, &mons, root, true),
            Ok((
                (0, 0, 200, 1080),
                [200, 0, 0, 0, 0, 1079, 0, 0, 0, 0, 0, 0],
                Some([200, 0, 0, 0])
            ))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Right, 200, 1.0, mon, &mons, root, true),
            Ok((
                (1720, 0, 200, 1080),
                [0, 200, 0, 0, 0, 0, 0, 1079, 0, 0, 0, 0],
                Some([0, 200, 0, 0])
            ))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Left, 200, 1.0, mon, &mons, root, false),
            Ok(((0, 0, 200, 1080), [0; 12], Some([0; 4])))
        );
    }

    #[test]
    fn x11_rejects_internal_edges_and_omits_legacy_strut_on_partial_spans() {
        let side_root = (3840, 1080);
        let left_mon = (0, 0, 1920, 1080);
        let right_mon = (1920, 0, 1920, 1080);
        let side_mons = [left_mon, right_mon];
        assert!(
            x11_dock_geometry_and_strut(
                DockEdge::Right,
                180,
                1.0,
                left_mon,
                &side_mons,
                side_root,
                true
            )
            .is_err()
        );
        assert!(
            x11_dock_geometry_and_strut(
                DockEdge::Left,
                180,
                1.0,
                right_mon,
                &side_mons,
                side_root,
                true
            )
            .is_err()
        );
        assert_eq!(
            x11_dock_geometry_and_strut(
                DockEdge::Left,
                180,
                1.0,
                left_mon,
                &side_mons,
                side_root,
                true
            ),
            Ok((
                (0, 0, 180, 1080),
                [180, 0, 0, 0, 0, 1079, 0, 0, 0, 0, 0, 0],
                Some([180, 0, 0, 0])
            ))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(
                DockEdge::Right,
                180,
                1.0,
                right_mon,
                &side_mons,
                side_root,
                true
            ),
            Ok((
                (3660, 0, 180, 1080),
                [0, 180, 0, 0, 0, 0, 0, 1079, 0, 0, 0, 0],
                Some([0, 180, 0, 0])
            ))
        );
        // Top on right_mon spans only half of root_w -> legacy 4-cardinal _NET_WM_STRUT must be None!
        assert_eq!(
            x11_dock_geometry_and_strut(
                DockEdge::Top,
                160,
                1.0,
                right_mon,
                &side_mons,
                side_root,
                true
            ),
            Ok((
                (1920, 0, 1920, 160),
                [0, 0, 160, 0, 0, 0, 0, 0, 1920, 3839, 0, 0],
                None
            ))
        );

        let stacked_root = (1920, 2160);
        let top_mon = (0, 0, 1920, 1080);
        let bot_mon = (0, 1080, 1920, 1080);
        let stacked_mons = [top_mon, bot_mon];
        assert!(
            x11_dock_geometry_and_strut(
                DockEdge::Bottom,
                160,
                1.0,
                top_mon,
                &stacked_mons,
                stacked_root,
                true
            )
            .is_err()
        );
        assert!(
            x11_dock_geometry_and_strut(
                DockEdge::Top,
                160,
                1.0,
                bot_mon,
                &stacked_mons,
                stacked_root,
                true
            )
            .is_err()
        );
        assert_eq!(
            x11_dock_geometry_and_strut(
                DockEdge::Top,
                160,
                1.0,
                top_mon,
                &stacked_mons,
                stacked_root,
                true
            ),
            Ok((
                (0, 0, 1920, 160),
                [0, 0, 160, 0, 0, 0, 0, 0, 0, 1919, 0, 0],
                Some([0, 0, 160, 0])
            ))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(
                DockEdge::Bottom,
                160,
                1.0,
                bot_mon,
                &stacked_mons,
                stacked_root,
                true
            ),
            Ok((
                (0, 2000, 1920, 160),
                [0, 0, 0, 160, 0, 0, 0, 0, 0, 0, 0, 1919],
                Some([0, 0, 0, 160])
            ))
        );
        // Left on top_mon spans only half of root_h -> legacy _NET_WM_STRUT must be None!
        assert_eq!(
            x11_dock_geometry_and_strut(
                DockEdge::Left,
                200,
                1.0,
                top_mon,
                &stacked_mons,
                stacked_root,
                true
            ),
            Ok((
                (0, 0, 200, 1080),
                [200, 0, 0, 0, 0, 1079, 0, 0, 0, 0, 0, 0],
                None
            ))
        );
    }

    #[test]
    fn x11_asymmetric_multi_monitor_outward_ray_and_root_relative_struts() {
        // Left 1080p monitor top-aligned next to Right 1440p monitor: root = (4480, 1440).
        // Nothing lies below left_mon (y in 1080..1440 is dead root space), so Bottom is valid
        // and root-relative bottom strut = (1440 - 1080) + 160 = 520!
        let root = (4480, 1440);
        let left_1080 = (0, 0, 1920, 1080);
        let right_1440 = (1920, 0, 2560, 1440);
        let mons = [left_1080, right_1440];
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Bottom, 160, 1.0, left_1080, &mons, root, true),
            Ok((
                (0, 920, 1920, 160),
                [0, 0, 0, 520, 0, 0, 0, 0, 0, 0, 0, 1919],
                None
            ))
        );
        assert!(
            x11_dock_geometry_and_strut(DockEdge::Right, 160, 1.0, left_1080, &mons, root, true)
                .is_err()
        );

        // Bottom-aligned left monitor (0, 360, 1920, 1080): Top outward ray is clear,
        // root-relative top strut = 360 + 150 = 510!
        let left_bot = (0, 360, 1920, 1080);
        let mons_bot = [left_bot, right_1440];
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Top, 150, 1.0, left_bot, &mons_bot, root, true),
            Ok((
                (0, 360, 1920, 150),
                [0, 0, 510, 0, 0, 0, 0, 0, 0, 1919, 0, 0],
                None
            ))
        );
    }

    #[test]
    fn logical_dock_thickness_scales_consistently_across_dpi_factors() {
        assert_eq!(scale_dock_thickness_px(200, 0.5), 100);
        assert_eq!(scale_dock_thickness_px(200, 1.0), 200);
        assert_eq!(scale_dock_thickness_px(200, 1.5), 300);
        assert_eq!(
            scale_dock_thickness_px(600, 2.0),
            1200,
            "logical 600pt @ 2x = 1200 physical px"
        );

        let uhd = (0, 0, 3840, 2160);
        assert_eq!(
            win32_appbar_edge_and_rect(DockEdge::Left, 600, 2.0, (0, 0, 3840, 2160)),
            (0, (0, 0, 1200, 2160))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Left, 200, 1.5, uhd, &[uhd], (3840, 2160), true),
            Ok((
                (0, 0, 300, 2160),
                [300, 0, 0, 0, 0, 2159, 0, 0, 0, 0, 0, 0],
                Some([300, 0, 0, 0])
            ))
        );
        assert_eq!(
            x11_fallback_dock_rect(DockEdge::Right, 200, 1.5, uhd),
            (3540, 0, 300, 2160)
        );
    }

    #[test]
    fn win32_appbar_handles_all_edges_and_negative_secondary_coords() {
        let neg_mon = (-1920, -1080, 0, 0);
        assert_eq!(
            win32_appbar_edge_and_rect(DockEdge::Left, 180, 1.0, neg_mon),
            (0, (-1920, -1080, -1740, 0))
        );
        assert_eq!(
            win32_appbar_edge_and_rect(DockEdge::Top, 160, 1.0, neg_mon),
            (1, (-1920, -1080, 0, -920))
        );
        assert_eq!(
            win32_appbar_edge_and_rect(DockEdge::Right, 200, 1.0, neg_mon),
            (2, (-200, -1080, 0, 0))
        );
        assert_eq!(
            win32_appbar_edge_and_rect(DockEdge::Bottom, 50, 1.0, neg_mon),
            (3, (-1920, -100, 0, 0))
        );
    }

    #[test]
    fn macos_dock_frame_uses_bottom_left_appkit_coords() {
        let vf = (0.0, 48.0, 1440.0, 827.0);
        assert_eq!(
            macos_dock_frame(DockEdge::Top, 150, vf),
            (0.0, 725.0, 1440.0, 150.0)
        );
        assert_eq!(
            macos_dock_frame(DockEdge::Bottom, 150, vf),
            (0.0, 48.0, 1440.0, 150.0)
        );
        assert_eq!(
            macos_dock_frame(DockEdge::Left, 220, vf),
            (0.0, 48.0, 220.0, 827.0)
        );
        assert_eq!(
            macos_dock_frame(DockEdge::Right, 220, vf),
            (1220.0, 48.0, 220.0, 827.0)
        );
    }

    #[test]
    fn wayland_layer_namespace_sanitizes_titles_and_honors_custom_override() {
        assert_eq!(
            wayland_layer_namespace("MORF — Side Panel (Left)", None),
            "morf-dock"
        );
        assert_eq!(wayland_layer_namespace("MORF - Panel", None), "morf-dock");
        assert_eq!(wayland_layer_namespace("panel-dock", None), "panel-dock");
        assert_eq!(wayland_layer_namespace("", None), "morf-dock");
        assert_eq!(
            wayland_layer_namespace("MORF — Panel", Some("My_Custom Layer!")),
            "my-custom-layer"
        );
        assert_eq!(
            wayland_layer_namespace("MORF — Panel", Some("   ")),
            "morf-dock"
        );
    }
}
