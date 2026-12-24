//! MORF 2 borderless tonal visual primitives for timeline rulers, grids, selection regions,
//! trim handles, markers, and playheads. Zero raw hex literals.

use morf::geometry::Point;
use morf::prelude::{A11y, Align, El, Key, Len, Rect, Ui, col, row, stack};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{fill_at, outline, solid, stroke};
use morf_kit::{Face, Tokens, Tone};

use crate::ruler::{RulerTicks, SnapTarget, TickKind};
use crate::state::{HitZone, TimelineEvent, TimelineState};
use crate::viewport::Orientation;

/// Alpha for subtle background grid lines (real data lines).
const GRID_MAJOR_ALPHA: f32 = 0.24;
const GRID_MINOR_ALPHA: f32 = 0.10;
/// Alpha for the borderless tonal selection region wash.
const SELECTION_FILL_ALPHA: f32 = 0.16;
/// Alpha for selection edge trim handles and active snap guides.
const SELECTION_HANDLE_ALPHA: f32 = 0.85;
const MARKER_LINE_ALPHA: f32 = 0.55;
const PLAYHEAD_CAP_HALF_RATIO: f32 = 0.6;

/// Borderless tonal ruler strip showing adaptive ticks, labels, marker flags, and playhead cap.
///
/// Handles pointer scrub, marker drag, wheel zoom/pan, Escape rollback, and Delete on a selected
/// marker. Returns the built element alongside any [`TimelineEvent`]s emitted this frame.
pub fn ruler_strip(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    state: &mut TimelineState,
) -> (El, Vec<TimelineEvent>) {
    let events = timeline_interact(ui, id, state, HitZone::Ruler);
    let el = build_ruler_el(ui, t, id, state);
    (el, events)
}

fn build_ruler_el(ui: &Ui, t: &Tokens, id: &str, state: &TimelineState) -> El {
    let orientation = state.viewport.orientation;
    let rect = ui.rect(id).unwrap_or_else(|| {
        if orientation.is_vertical() {
            Rect::new(0.0, 0.0, t.size.control * 1.5, 240.0)
        } else {
            Rect::new(0.0, 0.0, 480.0, t.size.control)
        }
    });
    let ticks = state.ticks_for(rect);
    let el = draw_ruler_canvas(t, state, &ticks)
        .clip()
        .id(id)
        .control(A11y::new("Timeline ruler", "group"));
    if orientation.is_vertical() {
        el.w(t.size.control * 1.5).h(Len::Pct(100.0))
    } else {
        el.w(Len::Pct(100.0)).h(t.size.control)
    }
}

/// Subtle grid lines aligned to `ticks`, ready to float behind or over lane content.
#[must_use]
pub fn grid_layer(t: &Tokens, state: &TimelineState, ticks: &RulerTicks) -> El {
    let orientation = state.viewport.orientation;
    let major_ink = t.tone(Tone::Hairline).with_alpha(GRID_MAJOR_ALPHA);
    let minor_ink = t.tone(Tone::Hairline).with_alpha(GRID_MINOR_ALPHA);
    let hair = t.stroke.hairline;

    let key = ticks
        .ticks
        .iter()
        .fold(
            CanvasKey::new(0x746c_6772)
                .u64(orientation as u64)
                .color(major_ink)
                .color(minor_ink)
                .f32(hair)
                .u64(ticks.ticks.len() as u64),
            |k, tk| k.f32(tk.norm as f32).u64(tk.kind as u64),
        )
        .finish();

    let norms: Vec<(f64, TickKind)> = ticks.ticks.iter().map(|tk| (tk.norm, tk.kind)).collect();
    canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(norms.len());
        for &(norm, kind) in &norms {
            if !(0.0..=1.0).contains(&norm) {
                continue;
            }
            let c = match kind {
                TickKind::Major => major_ink,
                TickKind::Minor => minor_ink,
            };
            let p = axis_line(r, orientation, norm, hair);
            out.push(Draw::stroke(p, solid(c), stroke(hair, false)));
        }
        out
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
    .pass_through()
}

/// Borderless tonal selection wash with edge trim handles and active snap indicator line.
#[must_use]
pub fn selection_layer(t: &Tokens, state: &TimelineState) -> El {
    let orientation = state.viewport.orientation;
    let accent = t.tone(Tone::Accent);
    let fill_col = accent.with_alpha(SELECTION_FILL_ALPHA);
    let handle_col = accent.with_alpha(SELECTION_HANDLE_ALPHA);
    let handle_w = (t.stroke.bold).max(2.0);
    let hair = t.stroke.hairline;

    let sel_norms = state.selection.map(|s| {
        (
            state.viewport.time.norm_of(s.start),
            state.viewport.time.norm_of(s.end),
        )
    });
    let snap_norm = state.active_snap().map(|snap| {
        let st = match snap {
            SnapTarget::Grid(time) | SnapTarget::Marker { time, .. } => time,
        };
        state.viewport.time.norm_of(st)
    });

    let mut kb = CanvasKey::new(0x746c_7365)
        .u64(orientation as u64)
        .color(fill_col)
        .color(handle_col)
        .f32(handle_w)
        .f32(hair);
    kb = match sel_norms {
        Some((a, b)) => kb.u64(1).f32(a as f32).f32(b as f32),
        None => kb.u64(0),
    };
    kb = match snap_norm {
        Some(n) => kb.u64(1).f32(n as f32),
        None => kb.u64(0),
    };
    let key = kb.finish();

    canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(4);
        if let Some((a, b)) = sel_norms {
            let na = a.clamp(0.0, 1.0);
            let nb = b.clamp(0.0, 1.0);
            if nb > na {
                let band = axis_band(r, orientation, na, nb);
                let mut p = Path::new();
                p.rect(geom_rect(band));
                out.push(Draw::fill(p, solid(fill_col)));
            }
            if (0.0..=1.0).contains(&a) {
                let p = axis_line(r, orientation, a, handle_w);
                out.push(Draw::stroke(p, solid(handle_col), stroke(handle_w, false)));
            }
            if (0.0..=1.0).contains(&b) {
                let p = axis_line(r, orientation, b, handle_w);
                out.push(Draw::stroke(p, solid(handle_col), stroke(handle_w, false)));
            }
        }
        if let Some(sn) = snap_norm
            && (0.0..=1.0).contains(&sn)
        {
            let p = axis_line(r, orientation, sn, hair);
            out.push(Draw::stroke(p, solid(handle_col), stroke(hair, false)));
        }
        out
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
    .pass_through()
}

/// Marker lines spanning the timeline lanes with subtle tonal color coding.
#[must_use]
pub fn marker_layer(t: &Tokens, state: &TimelineState) -> El {
    let orientation = state.viewport.orientation;
    let hair = t.stroke.hairline;
    let items: Vec<(f64, morf::theme::Color, bool)> = state
        .markers
        .iter()
        .map(|m| {
            let norm = state.viewport.time.norm_of(m.time);
            let color = t.tone(m.tone).with_alpha(MARKER_LINE_ALPHA);
            let selected = state.selected_marker() == Some(m.id);
            (norm, color, selected)
        })
        .collect();

    let key = items
        .iter()
        .fold(
            CanvasKey::new(0x746c_6d6b)
                .u64(orientation as u64)
                .f32(hair)
                .u64(items.len() as u64),
            |k, &(n, c, sel)| k.f32(n as f32).color(c).u64(u64::from(sel)),
        )
        .finish();

    canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(items.len());
        for &(norm, color, selected) in &items {
            if !(0.0..=1.0).contains(&norm) {
                continue;
            }
            let width = if selected { hair * 2.0 } else { hair };
            let p = axis_line(r, orientation, norm, width);
            out.push(Draw::stroke(p, solid(color), stroke(width, false)));
        }
        out
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
    .pass_through()
}

/// Playhead line and subtle cap spanning the timeline lanes.
#[must_use]
pub fn playhead_layer(t: &Tokens, state: &TimelineState) -> El {
    let orientation = state.viewport.orientation;
    let ink = t.tone(Tone::Ink);
    let accent = t.tone(Tone::Accent);
    let line_w = t.stroke.regular.max(1.5);
    let cap_r = t.space.xs.max(4.0);
    let norm = state.viewport.time.norm_of(state.playhead);

    let key = CanvasKey::new(0x746c_7068)
        .u64(orientation as u64)
        .color(ink)
        .color(accent)
        .f32(line_w)
        .f32(cap_r)
        .f32(norm as f32)
        .finish();

    canvas_keyed(key, move |r| {
        if !(0.0..=1.0).contains(&norm) {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(2);
        let p = axis_line(r, orientation, norm, line_w);
        out.push(Draw::stroke(p, solid(ink), stroke(line_w, false)));
        let cap = playhead_cap_path(r, orientation, norm, cap_r);
        out.push(Draw::fill(cap, solid(accent)));
        out
    })
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
    .pass_through()
}

/// Composes grid, selection wash/handles, markers, and playhead into one pass-through overlay.
#[must_use]
pub fn timeline_overlay(t: &Tokens, state: &TimelineState, ticks: &RulerTicks) -> El {
    stack![
        grid_layer(t, state, ticks),
        selection_layer(t, state),
        marker_layer(t, state),
        playhead_layer(t, state),
    ]
    .w(Len::Pct(100.0))
    .h(Len::Pct(100.0))
    .pass_through()
}

/// Processes pointer press/drag/release, wheel zoom/pan, Escape rollback, and Delete on a
/// selected marker for element `id`.
pub fn timeline_interact(
    ui: &mut Ui,
    id: &str,
    state: &mut TimelineState,
    zone: HitZone,
) -> Vec<TimelineEvent> {
    let mut events = Vec::new();
    let Some(rect) = ui.rect(id) else {
        return events;
    };

    if ui.key_down(Key::Escape)
        && (state.drag_zone() == Some(zone) || (state.is_dragging() && state.drag_zone().is_none()))
        && let Some(ev) = state.cancel_drag()
    {
        events.push(ev);
        return events;
    }

    if (ui.focused(id) || ui.hovered(id))
        && (ui.key_down(Key::Delete) || ui.key_down(Key::Backspace))
        && let Some(mid) = state.selected_marker()
        && let Some(ev) = state.delete_marker(mid)
    {
        events.push(ev);
    }

    if !ui.active(id) {
        state.clear_cancelled_zone(zone);
    }

    if let Some(local) = ui.local_pos(id) {
        let pos = Point::new(rect.x + local.x, rect.y + local.y);
        let mods = ui.mods();
        if ui.active(id) {
            if state.cancelled_zone() != Some(zone) {
                if !state.is_dragging()
                    && let Some(ev) = state.begin_pointer(pos, rect, mods, zone)
                {
                    events.push(ev);
                } else if state.drag_zone() == Some(zone)
                    && let Some(ev) = state.update_pointer(pos, rect, mods.alt)
                {
                    events.push(ev);
                }
            }
        } else if state.drag_zone() == Some(zone)
            && let Some(ev) = state.end_pointer()
        {
            events.push(ev);
        }

        let wheel = ui.wheel_over(id);
        if wheel.x.abs() > 0.0 || wheel.y.abs() > 0.0 {
            let _ = state.handle_wheel(
                f64::from(wheel.x),
                f64::from(wheel.y),
                pos,
                rect,
                mods,
                zone,
            );
        }
    } else if !ui.active(id)
        && state.drag_zone() == Some(zone)
        && let Some(ev) = state.end_pointer()
    {
        events.push(ev);
    }

    events
}

/// Complete borderless timeline shell: tonal ruler strip + lane body + unified overlay + gestures.
///
/// Automatically arranges ruler and lanes vertically for [`Orientation::Horizontal`] and
/// side-by-side for vertical waterfall orientations.
pub fn timeline_view(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    state: &mut TimelineState,
    lanes: El,
) -> (El, Vec<TimelineEvent>) {
    let ruler_id = format!("{id}:ruler");
    let body_id = format!("{id}:body");
    // Run both interaction passes before constructing visuals so ruler and body never lag 1 frame.
    let mut events = timeline_interact(ui, &ruler_id, state, HitZone::Ruler);
    events.extend(timeline_interact(ui, &body_id, state, HitZone::Body));

    let ruler_el = build_ruler_el(ui, t, &ruler_id, state);
    let body_rect = ui
        .rect(&body_id)
        .unwrap_or_else(|| Rect::new(0.0, 0.0, 480.0, 200.0));
    let ticks = state.ticks_for(body_rect);
    let body = stack![lanes, timeline_overlay(t, state, &ticks)]
        .fill(t.tone(Tone::Well))
        .grow(1.0)
        .w(Len::Pct(100.0))
        .h(Len::Pct(100.0))
        .clip()
        .id(body_id)
        .control(A11y::new("Timeline", "group"));

    let el = if state.viewport.orientation.is_vertical() {
        row![ruler_el, body]
            .align(Align::Stretch)
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
            .id(id)
    } else {
        col![ruler_el, body]
            .align(Align::Stretch)
            .w(Len::Pct(100.0))
            .h(Len::Pct(100.0))
            .id(id)
    };
    (el, events)
}

fn draw_ruler_canvas(t: &Tokens, state: &TimelineState, ticks: &RulerTicks) -> El {
    let orientation = state.viewport.orientation;
    let bg = t.tone(Tone::Surface);
    let tick_ink = t.tone(Tone::Dim);
    let label_ink = t.tone(Tone::Dim);
    let playhead_col = t.tone(Tone::Accent);
    let font = t
        .fonts
        .get(Face::Mono)
        .or_else(|| t.fonts.get(Face::Body))
        .cloned();
    let text_px = t.text.caption;
    let pad = t.space.xxs;
    let hair = t.stroke.hairline;
    let playhead_norm = state.viewport.time.norm_of(state.playhead);

    let markers: Vec<(f64, morf::theme::Color, String)> = state
        .markers
        .iter()
        .map(|m| {
            (
                state.viewport.time.norm_of(m.time),
                t.tone(m.tone),
                m.label.clone(),
            )
        })
        .collect();

    let mut kb = CanvasKey::new(0x746c_7275)
        .u64(orientation as u64)
        .font(font.as_ref())
        .color(bg)
        .color(tick_ink)
        .color(playhead_col)
        .f32(text_px)
        .f32(pad)
        .f32(hair)
        .f32(playhead_norm as f32)
        .u64(ticks.ticks.len() as u64)
        .u64(markers.len() as u64);
    for tk in &ticks.ticks {
        kb = kb.f32(tk.norm as f32).u64(tk.kind as u64);
        if let Some(ref s) = tk.label {
            kb = kb.str(s);
        }
    }
    for (n, c, l) in &markers {
        kb = kb.f32(*n as f32).color(*c).str(l);
    }
    let key = kb.finish();

    let owned_ticks: Vec<(f64, TickKind, Option<String>)> = ticks
        .ticks
        .iter()
        .map(|tk| (tk.norm, tk.kind, tk.label.clone()))
        .collect();

    canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(owned_ticks.len() * 2 + markers.len() * 2 + 2);
        let mut bg_path = Path::new();
        bg_path.rect(geom_rect(r));
        out.push(Draw::fill(bg_path, solid(bg)));

        for (norm, kind, label) in &owned_ticks {
            if !(0.0..=1.0).contains(norm) {
                continue;
            }
            let frac = match kind {
                TickKind::Major => 1.0,
                TickKind::Minor => 0.35,
            };
            let tp = tick_line(r, orientation, *norm, frac, hair);
            out.push(Draw::stroke(tp, solid(tick_ink), stroke(hair, false)));

            if let Some(text) = label
                && let Some((path, b)) = font.as_ref().and_then(|f| outline(f, text, text_px))
            {
                let (dx, dy) = match orientation {
                    Orientation::Horizontal => {
                        let x = r.x + (*norm as f32) * r.w + pad;
                        if x + b.w <= r.x + r.w {
                            (x - b.x, r.y + pad - b.y)
                        } else {
                            continue;
                        }
                    }
                    Orientation::VerticalTopDown => {
                        let y = r.y + (*norm as f32) * r.h + pad;
                        if y + b.h <= r.y + r.h {
                            (r.x + pad - b.x, y - b.y)
                        } else {
                            continue;
                        }
                    }
                    Orientation::VerticalBottomUp => {
                        let y = r.y + (1.0 - *norm as f32) * r.h - pad - b.h;
                        if y >= r.y {
                            (r.x + pad - b.x, y - b.y)
                        } else {
                            continue;
                        }
                    }
                };
                out.push(fill_at(&path, dx, dy, label_ink));
            }
        }

        // Marker flag badges on the ruler edge.
        let flag_r = (text_px * 0.45).max(3.5);
        for (norm, color, label) in &markers {
            if !(0.0..=1.0).contains(norm) {
                continue;
            }
            let fp = marker_flag_path(r, orientation, *norm, flag_r);
            out.push(Draw::fill(fp, solid(*color)));
            if !label.is_empty()
                && let Some((path, b)) = font.as_ref().and_then(|f| outline(f, label, text_px))
            {
                let (dx, dy) = match orientation {
                    Orientation::Horizontal => {
                        let x = r.x + (*norm as f32) * r.w + flag_r + pad;
                        let y = r.y + r.h - pad - b.h;
                        if x + b.w <= r.x + r.w {
                            (x - b.x, y - b.y)
                        } else {
                            continue;
                        }
                    }
                    Orientation::VerticalTopDown => {
                        let x = r.x + r.w - flag_r - pad - b.w;
                        let y = r.y + (*norm as f32) * r.h + pad;
                        if x >= r.x && y + b.h <= r.y + r.h {
                            (x - b.x, y - b.y)
                        } else {
                            continue;
                        }
                    }
                    Orientation::VerticalBottomUp => {
                        let x = r.x + r.w - flag_r - pad - b.w;
                        let y = r.y + (1.0 - *norm as f32) * r.h - pad - b.h;
                        if x >= r.x && y >= r.y {
                            (x - b.x, y - b.y)
                        } else {
                            continue;
                        }
                    }
                };
                out.push(fill_at(&path, dx, dy, *color));
            }
        }

        // Playhead indicator on the ruler.
        if (0.0..=1.0).contains(&playhead_norm) {
            let cap = playhead_cap_path(r, orientation, playhead_norm, flag_r);
            out.push(Draw::fill(cap, solid(playhead_col)));
        }

        out
    })
}

fn geom_rect(r: Rect) -> morf::geometry::Rect {
    morf::geometry::Rect::new(r.x, r.y, r.w, r.h)
}

fn axis_coord(r: Rect, orientation: Orientation, norm: f64) -> f32 {
    let n = norm as f32;
    match orientation {
        Orientation::Horizontal => r.x + n * r.w,
        Orientation::VerticalTopDown => r.y + n * r.h,
        Orientation::VerticalBottomUp => r.y + (1.0 - n) * r.h,
    }
}

fn axis_line(r: Rect, orientation: Orientation, norm: f64, width: f32) -> Path {
    let c = axis_coord(r, orientation, norm).round() + width * 0.5;
    let mut p = Path::new();
    if orientation.is_vertical() {
        p.move_to(Point::new(r.x, c));
        p.line_to(Point::new(r.x + r.w, c));
    } else {
        p.move_to(Point::new(c, r.y));
        p.line_to(Point::new(c, r.y + r.h));
    }
    p
}

fn tick_line(r: Rect, orientation: Orientation, norm: f64, frac: f32, width: f32) -> Path {
    let c = axis_coord(r, orientation, norm).round() + width * 0.5;
    let mut p = Path::new();
    if orientation.is_vertical() {
        let len = r.w * frac;
        p.move_to(Point::new(r.x + r.w - len, c));
        p.line_to(Point::new(r.x + r.w, c));
    } else {
        let len = r.h * frac;
        p.move_to(Point::new(c, r.y + r.h - len));
        p.line_to(Point::new(c, r.y + r.h));
    }
    p
}

fn axis_band(r: Rect, orientation: Orientation, na: f64, nb: f64) -> Rect {
    match orientation {
        Orientation::Horizontal => {
            let x0 = r.x + (na as f32) * r.w;
            let x1 = r.x + (nb as f32) * r.w;
            Rect::new(x0, r.y, (x1 - x0).max(0.0), r.h)
        }
        Orientation::VerticalTopDown => {
            let y0 = r.y + (na as f32) * r.h;
            let y1 = r.y + (nb as f32) * r.h;
            Rect::new(r.x, y0, r.w, (y1 - y0).max(0.0))
        }
        Orientation::VerticalBottomUp => {
            let y0 = r.y + (1.0 - nb as f32) * r.h;
            let y1 = r.y + (1.0 - na as f32) * r.h;
            Rect::new(r.x, y0, r.w, (y1 - y0).max(0.0))
        }
    }
}

fn playhead_cap_path(r: Rect, orientation: Orientation, norm: f64, radius: f32) -> Path {
    let c = axis_coord(r, orientation, norm);
    let half = radius * PLAYHEAD_CAP_HALF_RATIO;
    let mut p = Path::new();
    if orientation.is_vertical() {
        p.move_to(Point::new(r.x + r.w, c));
        p.line_to(Point::new(r.x + r.w - radius * 1.4, c - half));
        p.line_to(Point::new(r.x + r.w - radius * 1.4, c + half));
        p.close();
    } else {
        p.move_to(Point::new(c, r.y + radius * 1.4));
        p.line_to(Point::new(c - half, r.y));
        p.line_to(Point::new(c + half, r.y));
        p.close();
    }
    p
}

fn marker_flag_path(r: Rect, orientation: Orientation, norm: f64, radius: f32) -> Path {
    let c = axis_coord(r, orientation, norm);
    let mut p = Path::new();
    if orientation.is_vertical() {
        let edge = r.x + r.w;
        p.move_to(Point::new(edge, c));
        p.line_to(Point::new(edge - radius, c - radius * 0.7));
        p.line_to(Point::new(edge - radius, c + radius * 0.7));
        p.close();
    } else {
        let edge = r.y + r.h;
        p.move_to(Point::new(c, edge));
        p.line_to(Point::new(c - radius * 0.7, edge - radius));
        p.line_to(Point::new(c + radius * 0.7, edge - radius));
        p.close();
    }
    p
}
