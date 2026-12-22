#![forbid(unsafe_code)]
//! Built-in zero-allocation MORF window corner and edge resize grip overlay.

use std::sync::LazyLock;

use morf_geometry::Point;
use morf_geometry::vector::{Cap, Draw, Join, Paint, Path, StrokeStyle};

use crate::dsl::{CanvasKey, Cursor, El, Id, block, canvas_keyed, f32_bits, stack};
use crate::{Axis, HostBounds, Ui};

/// Hit-target dimension (logical layout units) of the bottom-right corner resize grip.
pub const WINDOW_RESIZE_GRIP_SIZE: f32 = 16.0;

/// Hit-target thickness (logical layout units) of optional East / South window resize edges.
pub const WINDOW_RESIZE_EDGE_THICKNESS: f32 = 6.0;

const GRIP_CANVAS_SEED: u64 = 0x4d4f_5246_4752_4950;

static GRIP_CORNER_ID: LazyLock<Id> = LazyLock::new(|| Id::of("__morf_window_grip_se"));
static GRIP_EAST_ID: LazyLock<Id> = LazyLock::new(|| Id::of("__morf_window_grip_e"));
static GRIP_SOUTH_ID: LazyLock<Id> = LazyLock::new(|| Id::of("__morf_window_grip_s"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GripZone {
    Corner,
    East,
    South,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct GripDragState {
    pub(crate) zone: GripZone,
    pub(crate) start_host: (f32, f32),
    pub(crate) accum_host: (f32, f32),
    pub(crate) last_requested: (u32, u32),
}

#[inline]
pub(crate) fn is_grip_id(id: Id) -> bool {
    id == *GRIP_CORNER_ID || id == *GRIP_EAST_ID || id == *GRIP_SOUTH_ID
}

/// Renders the built-in zero-allocation bottom-right tactile 3-line corner resize grip (`Cursor::NwseResize`)
/// and processes host-logical drag resizing against `bounds`.
///
/// Returns a no-op empty element when `!bounds.resize_grip || !bounds.can_resize()`.
#[inline]
#[must_use]
pub fn window_resize_grip(ui: &mut Ui, bounds: HostBounds) -> El {
    window_resize_grip_with_edges(ui, bounds, false)
}

/// Like [`window_resize_grip`], optionally adding East (`Cursor::EwResize`) and South (`Cursor::NsResize`)
/// edge resize hit zones when `edge_zones` is `true`.
#[must_use]
pub fn window_resize_grip_with_edges(ui: &mut Ui, bounds: HostBounds, edge_zones: bool) -> El {
    if !bounds.resize_grip || !bounds.can_resize() {
        *ui.grip_drag_state_mut() = None;
        return El::empty().size(0.0, 0.0).pass_through();
    }

    ui.mark_resize_grip_built();

    let corner_id = *GRIP_CORNER_ID;
    let east_id = *GRIP_EAST_ID;
    let south_id = *GRIP_SOUTH_ID;

    let active_zone = if ui.active(corner_id) {
        Some((GripZone::Corner, corner_id))
    } else if edge_zones && ui.active(east_id) {
        Some((GripZone::East, east_id))
    } else if edge_zones && ui.active(south_id) {
        Some((GripZone::South, south_id))
    } else {
        None
    };

    if let Some((zone, active_id)) = active_zone {
        let host_now = ui.viewport().host_logical;
        let zoom = ui.viewport().effective_zoom().max(1e-4);
        let delta_layout = ui.drag_delta_px(active_id);
        let dx_host = if delta_layout.x.is_finite() {
            delta_layout.x * zoom
        } else {
            0.0
        };
        let dy_host = if delta_layout.y.is_finite() {
            delta_layout.y * zoom
        } else {
            0.0
        };

        let req = {
            let slot = ui.grip_drag_state_mut();
            let state = match slot {
                Some(s) if s.zone == zone => s,
                _ => {
                    let init = bounds.clamp_size(host_now.0, host_now.1);
                    *slot = Some(GripDragState {
                        zone,
                        start_host: host_now,
                        accum_host: (0.0, 0.0),
                        last_requested: init,
                    });
                    slot.as_mut().expect("just inserted GripDragState")
                }
            };
            state.accum_host.0 += dx_host;
            state.accum_host.1 += dy_host;

            let (raw_w, raw_h, axis) = match zone {
                GripZone::Corner => (
                    state.start_host.0 + state.accum_host.0,
                    state.start_host.1 + state.accum_host.1,
                    None,
                ),
                GripZone::East => (
                    state.start_host.0 + state.accum_host.0,
                    state.start_host.1,
                    Some(Axis::X),
                ),
                GripZone::South => (
                    state.start_host.0,
                    state.start_host.1 + state.accum_host.1,
                    Some(Axis::Y),
                ),
            };
            let clamped = bounds.clamp_axis_resize(raw_w, raw_h, axis);
            if (dx_host.abs() > 0.0 || dy_host.abs() > 0.0) && clamped != state.last_requested {
                state.last_requested = clamped;
                Some(clamped)
            } else {
                None
            }
        };
        if let Some((w, h)) = req {
            ui.set_pending_host_resize(w, h);
        }
    } else {
        *ui.grip_drag_state_mut() = None;
    }

    let vis = ui.visible_layout_viewport();
    let gs = WINDOW_RESIZE_GRIP_SIZE;
    let cx = (vis.w - gs).max(0.0);
    let cy = (vis.h - gs).max(0.0);

    let can_x = bounds.can_resize_x();
    let can_y = bounds.can_resize_y();
    let aspect_locked = bounds.effective_aspect_ratio().is_some();
    let corner_cursor = match (can_x || aspect_locked, can_y || aspect_locked) {
        (true, false) => Cursor::EwResize,
        (false, true) => Cursor::NsResize,
        _ => Cursor::NwseResize,
    };

    let is_active = active_zone.is_some_and(|(z, _)| z == GripZone::Corner);
    let is_hovered = ui.hovered(corner_id);
    let (ink, accent) = ui.grip_colors();
    let base_col = if is_active {
        ink.mix(accent, 0.45)
    } else {
        ink
    };
    let alpha = if is_active {
        0.82
    } else if is_hovered {
        0.56
    } else {
        0.28
    };
    let mut rgba = base_col.to_linear_rgba().to_array();
    rgba[3] = (rgba[3] * alpha).clamp(0.0, 1.0);

    let key = CanvasKey::new(GRIP_CANVAS_SEED)
        .u64(u64::from(f32_bits(rgba[0])) << 32 | u64::from(f32_bits(rgba[1])))
        .u64(u64::from(f32_bits(rgba[2])) << 32 | u64::from(f32_bits(rgba[3])))
        .finish();

    let corner = canvas_keyed(key, move |rect| {
        let w = rect.w.max(8.0);
        let h = rect.h.max(8.0);
        let pad = 3.0_f32;
        let x1 = (w - pad).max(pad);
        let y1 = (h - pad).max(pad);
        let mut path = Path::new();
        for span in [8.5_f32, 5.0_f32, 1.8_f32] {
            path.move_to(Point::new((x1 - span).max(1.0), y1));
            path.line_to(Point::new(x1, (y1 - span).max(1.0)));
        }
        let stroke = StrokeStyle {
            width: 1.25,
            cap: Cap::Round,
            join: Join::Round,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
        };
        vec![Draw::stroke(path, Paint::Solid(rgba), stroke)]
    })
    .size(gs, gs)
    .id(corner_id)
    .capture_buttons(crate::Buttons::PRIMARY)
    .cursor(corner_cursor)
    .overlay_at(cx, cy);

    if !edge_zones {
        return corner;
    }

    let et = WINDOW_RESIZE_EDGE_THICKNESS;
    let allow_x = can_x || aspect_locked;
    let allow_y = can_y || aspect_locked;

    match (allow_x, allow_y) {
        (true, true) => {
            let east = block(et, (vis.h - gs).max(0.0))
                .id(east_id)
                .capture_buttons(crate::Buttons::PRIMARY)
                .cursor(Cursor::EwResize)
                .overlay_at((vis.w - et).max(0.0), 0.0);
            let south = block((vis.w - gs).max(0.0), et)
                .id(south_id)
                .capture_buttons(crate::Buttons::PRIMARY)
                .cursor(Cursor::NsResize)
                .overlay_at(0.0, (vis.h - et).max(0.0));
            stack([east, south, corner])
                .size(0.0, 0.0)
                .pass_through()
                .overlay_at(0.0, 0.0)
        }
        (true, false) => {
            let east = block(et, (vis.h - gs).max(0.0))
                .id(east_id)
                .capture_buttons(crate::Buttons::PRIMARY)
                .cursor(Cursor::EwResize)
                .overlay_at((vis.w - et).max(0.0), 0.0);
            stack([east, corner])
                .size(0.0, 0.0)
                .pass_through()
                .overlay_at(0.0, 0.0)
        }
        (false, true) => {
            let south = block((vis.w - gs).max(0.0), et)
                .id(south_id)
                .capture_buttons(crate::Buttons::PRIMARY)
                .cursor(Cursor::NsResize)
                .overlay_at(0.0, (vis.h - et).max(0.0));
            stack([south, corner])
                .size(0.0, 0.0)
                .pass_through()
                .overlay_at(0.0, 0.0)
        }
        (false, false) => corner,
    }
}
