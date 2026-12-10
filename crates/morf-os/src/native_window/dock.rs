#![forbid(unsafe_code)]
//! Pure cross-platform geometry and OS protocol helpers for desktop edge docking.

use crate::shell::{DockEdge, DockOptions, MAX_DOCK_THICKNESS_PX, MIN_DOCK_THICKNESS_PX};

/// Options passed to [`super::NativeWindow::open_with_options`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowOpenOptions {
    /// When `Some`, opens a top-level window docked to the requested desktop edge.
    pub dock: Option<DockOptions>,
    /// Requested window backdrop (clamped to platform capabilities via [`crate::Backdrop::grant`]).
    pub backdrop: crate::Backdrop,
}

/// Builds a clean lowercase ASCII slug for `zwlr_layer_shell_v1::get_layer_surface`
/// (e.g. `"BUFFR — Waterfall (Left)"` -> `"buffr-dock"`, or uses `custom` if non-empty).
#[must_use]
pub fn wayland_layer_namespace(title: &str, custom: Option<&str>) -> String {
    let slug = |raw: &str| -> String {
        let (mut out, mut dash) = (String::new(), false);
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() {
                if dash && !out.is_empty() { out.push('-'); }
                out.push(ch.to_ascii_lowercase());
                dash = false;
            } else { dash = true; }
        }
        out
    };
    if let Some(ns) = custom.map(slug).filter(|s| !s.is_empty()) { return ns; }
    let prefix = title.split(['—', '–', '|', ':', '(']).next().unwrap_or(title).split(" - ").next().unwrap_or(title);
    let s = slug(prefix);
    if s.is_empty() { "morf-dock".to_owned() } else if s.ends_with("-dock") { s } else { format!("{s}-dock") }
}

/// Clamps requested dock strip thickness to `MIN_DOCK_THICKNESS_PX..=MAX_DOCK_THICKNESS_PX`.
#[must_use]
pub fn clamp_dock_thickness(thickness_px: u32) -> u32 {
    thickness_px.clamp(MIN_DOCK_THICKNESS_PX, MAX_DOCK_THICKNESS_PX)
}

/// Computes `(anchor, width, height, exclusive_zone)` for `zwlr_layer_surface_v1`.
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

/// X11 dock panel rect `(x, y, w, h)`, `_NET_WM_STRUT_PARTIAL`, and `_NET_WM_STRUT`.
pub type X11DockLayout = ((i32, i32, u32, u32), [u32; 12], [u32; 4]);

/// Computes X11 panel geometry `(x, y, w, h)`, `_NET_WM_STRUT_PARTIAL` (`[u32; 12]`),
/// and `_NET_WM_STRUT` (`[u32; 4]`), rejecting internal edges between adjacent monitors.
pub fn x11_dock_geometry_and_strut(
    edge: DockEdge,
    thickness: u32,
    monitor_rect: (i32, i32, u32, u32),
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
    let is_outer = match edge {
        DockEdge::Top => my == 0,
        DockEdge::Bottom => my.saturating_add_unsigned(mh) == i32::try_from(root_h).unwrap_or(i32::MAX),
        DockEdge::Left => mx == 0,
        DockEdge::Right => mx.saturating_add_unsigned(mw) == i32::try_from(root_w).unwrap_or(i32::MAX),
    };
    if !is_outer {
        return Err("this X11 monitor edge cannot be reserved without covering another display");
    }
    let span = match edge {
        DockEdge::Left | DockEdge::Right => mw,
        DockEdge::Top | DockEdge::Bottom => mh,
    };
    let t = clamp_dock_thickness(thickness).min(span.div_euclid(2).max(1));
    let rect = x11_edge_rect(edge, t, monitor_rect);
    let (partial, strut) = if visible {
        let (start, len) = match edge {
            DockEdge::Left | DockEdge::Right => (my as u32, mh),
            DockEdge::Top | DockEdge::Bottom => (mx as u32, mw),
        };
        let end = start.saturating_add(len).saturating_sub(1);
        match edge {
            DockEdge::Left => ([t, 0, 0, 0, start, end, 0, 0, 0, 0, 0, 0], [t, 0, 0, 0]),
            DockEdge::Right => ([0, t, 0, 0, 0, 0, start, end, 0, 0, 0, 0], [0, t, 0, 0]),
            DockEdge::Top => ([0, 0, t, 0, 0, 0, 0, 0, start, end, 0, 0], [0, 0, t, 0]),
            DockEdge::Bottom => ([0, 0, 0, t, 0, 0, 0, 0, 0, 0, start, end], [0, 0, 0, t]),
        }
    } else {
        ([0; 12], [0; 4])
    };
    Ok((rect, partial, strut))
}

/// Computes fallback floating borderless strip geometry on a monitor edge (no strut).
#[must_use]
pub fn x11_fallback_dock_rect(edge: DockEdge, thickness: u32, monitor_rect: (i32, i32, u32, u32)) -> (i32, i32, u32, u32) {
    let (_, _, mw, mh) = monitor_rect;
    let span = match edge {
        DockEdge::Left | DockEdge::Right => mw.max(1),
        DockEdge::Top | DockEdge::Bottom => mh.max(1),
    };
    let t = clamp_dock_thickness(thickness).min(span.div_euclid(2).max(1));
    x11_edge_rect(edge, t, (monitor_rect.0, monitor_rect.1, mw.max(1), mh.max(1)))
}

fn x11_edge_rect(edge: DockEdge, t: u32, (mx, my, mw, mh): (i32, i32, u32, u32)) -> (i32, i32, u32, u32) {
    let ti = t as i32;
    match edge {
        DockEdge::Top => (mx, my, mw, t),
        DockEdge::Bottom => (mx, my.saturating_add_unsigned(mh).saturating_sub(ti), mw, t),
        DockEdge::Left => (mx, my, t, mh),
        DockEdge::Right => (mx.saturating_add_unsigned(mw).saturating_sub(ti), my, t, mh),
    }
}

/// Computes Win32 `(uEdge, (left, top, right, bottom))` for `SHAppBarMessage`.
/// `ABE_LEFT=0, ABE_TOP=1, ABE_RIGHT=2, ABE_BOTTOM=3`. Supports negative secondary monitor coords.
#[must_use]
pub fn win32_appbar_edge_and_rect(edge: DockEdge, thickness: u32, monitor_rect: (i32, i32, i32, i32)) -> (u32, (i32, i32, i32, i32)) {
    let (l, t, r, b) = monitor_rect;
    let mw = r.saturating_sub(l).max(1);
    let mh = b.saturating_sub(t).max(1);
    let thick = clamp_dock_thickness(thickness) as i32;
    match edge {
        DockEdge::Left => (0, (l, t, l.saturating_add(thick.min(mw)), b)),
        DockEdge::Top => (1, (l, t, r, t.saturating_add(thick.min(mh)))),
        DockEdge::Right => (2, (r.saturating_sub(thick.min(mw)), t, r, b)),
        DockEdge::Bottom => (3, (l, b.saturating_sub(thick.min(mh)), r, b)),
    }
}

/// Computes AppKit `(x, y, width, height)` in bottom-left screen coordinates from `visibleFrame`.
#[must_use]
pub fn macos_dock_frame(edge: DockEdge, thickness: u32, visible_frame: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let (vx, vy, vw, vh) = visible_frame;
    let t = f64::from(clamp_dock_thickness(thickness));
    match edge {
        DockEdge::Top => { let h = t.min(vh); (vx, vy + vh - h, vw, h) }
        DockEdge::Bottom => { let h = t.min(vh); (vx, vy, vw, h) }
        DockEdge::Left => { let w = t.min(vw); (vx, vy, w, vh) }
        DockEdge::Right => { let w = t.min(vw); (vx + vw - w, vy, w, vh) }
    }
}

/// Computes headless docked `(width, height)` for a work area `(x, y, w, h)`.
#[must_use]
pub fn headless_dock_size(edge: DockEdge, thickness: u32, work_area: (i32, i32, u32, u32)) -> (u32, u32) {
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
        assert_eq!(wayland_layer_spec(DockEdge::Top, 180), (1 | 4 | 8, 0, 180, 180));
        assert_eq!(wayland_layer_spec(DockEdge::Bottom, 50), (2 | 4 | 8, 0, 100, 100));
        assert_eq!(wayland_layer_spec(DockEdge::Left, 240), (1 | 2 | 4, 240, 0, 240));
        assert_eq!(wayland_layer_spec(DockEdge::Right, 2000), (1 | 2 | 8, 1024, 0, 1024));
    }

    #[test]
    fn x11_outer_edges_and_invisible_zero_strut() {
        let mon = (0, 0, 1920, 1080);
        let root = (1920, 1080);
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Top, 160, mon, root, true),
            Ok(((0, 0, 1920, 160), [0, 0, 160, 0, 0, 0, 0, 0, 0, 1919, 0, 0], [0, 0, 160, 0]))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Bottom, 160, mon, root, true),
            Ok(((0, 920, 1920, 160), [0, 0, 0, 160, 0, 0, 0, 0, 0, 0, 0, 1919], [0, 0, 0, 160]))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Left, 200, mon, root, true),
            Ok(((0, 0, 200, 1080), [200, 0, 0, 0, 0, 1079, 0, 0, 0, 0, 0, 0], [200, 0, 0, 0]))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Right, 200, mon, root, true),
            Ok(((1720, 0, 200, 1080), [0, 200, 0, 0, 0, 0, 0, 1079, 0, 0, 0, 0], [0, 200, 0, 0]))
        );
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Left, 200, mon, root, false),
            Ok(((0, 0, 200, 1080), [0; 12], [0; 4]))
        );
    }

    #[test]
    fn x11_rejects_internal_edges_on_dual_monitors() {
        let side_root = (3840, 1080);
        let left_mon = (0, 0, 1920, 1080);
        let right_mon = (1920, 0, 1920, 1080);
        assert!(x11_dock_geometry_and_strut(DockEdge::Right, 180, left_mon, side_root, true).is_err());
        assert!(x11_dock_geometry_and_strut(DockEdge::Left, 180, right_mon, side_root, true).is_err());
        assert!(x11_dock_geometry_and_strut(DockEdge::Left, 180, left_mon, side_root, true).is_ok());
        assert_eq!(
            x11_dock_geometry_and_strut(DockEdge::Right, 180, right_mon, side_root, true),
            Ok(((3660, 0, 180, 1080), [0, 180, 0, 0, 0, 0, 0, 1079, 0, 0, 0, 0], [0, 180, 0, 0]))
        );

        let stacked_root = (1920, 2160);
        let top_mon = (0, 0, 1920, 1080);
        let bot_mon = (0, 1080, 1920, 1080);
        assert!(x11_dock_geometry_and_strut(DockEdge::Bottom, 160, top_mon, stacked_root, true).is_err());
        assert!(x11_dock_geometry_and_strut(DockEdge::Top, 160, bot_mon, stacked_root, true).is_err());
        assert!(x11_dock_geometry_and_strut(DockEdge::Top, 160, top_mon, stacked_root, true).is_ok());
        assert!(x11_dock_geometry_and_strut(DockEdge::Bottom, 160, bot_mon, stacked_root, true).is_ok());
    }

    #[test]
    fn win32_appbar_handles_all_edges_and_negative_secondary_coords() {
        let neg_mon = (-1920, -1080, 0, 0);
        assert_eq!(win32_appbar_edge_and_rect(DockEdge::Left, 180, neg_mon), (0, (-1920, -1080, -1740, 0)));
        assert_eq!(win32_appbar_edge_and_rect(DockEdge::Top, 160, neg_mon), (1, (-1920, -1080, 0, -920)));
        assert_eq!(win32_appbar_edge_and_rect(DockEdge::Right, 200, neg_mon), (2, (-200, -1080, 0, 0)));
        assert_eq!(win32_appbar_edge_and_rect(DockEdge::Bottom, 50, neg_mon), (3, (-1920, -100, 0, 0)));
    }

    #[test]
    fn macos_dock_frame_uses_bottom_left_appkit_coords() {
        let vf = (0.0, 48.0, 1440.0, 827.0);
        assert_eq!(macos_dock_frame(DockEdge::Top, 150, vf), (0.0, 725.0, 1440.0, 150.0));
        assert_eq!(macos_dock_frame(DockEdge::Bottom, 150, vf), (0.0, 48.0, 1440.0, 150.0));
        assert_eq!(macos_dock_frame(DockEdge::Left, 220, vf), (0.0, 48.0, 220.0, 827.0));
        assert_eq!(macos_dock_frame(DockEdge::Right, 220, vf), (1220.0, 48.0, 220.0, 827.0));
    }

    #[test]
    fn wayland_layer_namespace_sanitizes_titles_and_honors_custom_override() {
        assert_eq!(wayland_layer_namespace("BUFFR — Waterfall (Left)", None), "buffr-dock");
        assert_eq!(wayland_layer_namespace("BUFFR - Panel", None), "buffr-dock");
        assert_eq!(wayland_layer_namespace("buffr-dock", None), "buffr-dock");
        assert_eq!(wayland_layer_namespace("", None), "morf-dock");
        assert_eq!(wayland_layer_namespace("BUFFR — Waterfall", Some("My_Custom Layer!")), "my-custom-layer");
        assert_eq!(wayland_layer_namespace("BUFFR — Waterfall", Some("   ")), "buffr-dock");
    }
}
