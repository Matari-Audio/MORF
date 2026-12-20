//! Interactive 2D saturation-value field + 360° hue strip studio colour picker.

use morf::Ui;
use morf::geometry::{Point, Rect};
use morf::prelude::{
    A11y, Align, CanvasKey, Color, ColorStop, Cursor, Draw, El, Gradient, Key, Len, Paint, Path,
    canvas_keyed, col,
};
use morf_kit::Tokens;
use morf_kit::paint::{disc, solid, stroke};

#[derive(Debug, Clone, Copy)]
struct PickerState {
    hue: f32,
    sat: f32,
    val: f32,
    last_rgba: [u8; 4],
    init: bool,
}

impl Default for PickerState {
    fn default() -> Self {
        Self {
            hue: 210.0,
            sat: 0.5,
            val: 0.8,
            last_rgba: [0; 4],
            init: false,
        }
    }
}

fn srgb_to_hsv([r, g, b, _]: [u8; 4], fallback_hue: f32) -> (f32, f32, f32) {
    let (rf, gf, bf) = (
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    );
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let d = max - min;
    let hue = if d < 1e-4 {
        fallback_hue
    } else if (max - rf).abs() < 1e-5 {
        60.0 * (((gf - bf) / d).rem_euclid(6.0))
    } else if (max - gf).abs() < 1e-5 {
        60.0 * (((bf - rf) / d) + 2.0)
    } else {
        60.0 * (((rf - gf) / d) + 4.0)
    };
    let sat = if max < 1e-4 { 0.0 } else { d / max };
    (
        hue.rem_euclid(360.0),
        sat.clamp(0.0, 1.0),
        max.clamp(0.0, 1.0),
    )
}

fn hsv_to_color(h: f32, s: f32, v: f32) -> Color {
    let h = h.rem_euclid(360.0);
    let s = s.clamp(0.0, 1.0);
    let v = v.clamp(0.0, 1.0);
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = v - c;
    let (r1, g1, b1) = match (h / 60.0).floor() as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let to_u8 = |f: f32| ((f + m).clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::from_rgba8(to_u8(r1), to_u8(g1), to_u8(b1), 255)
}

fn box_path(x: f32, y: f32, w: f32, h: f32) -> Path {
    let mut p = Path::new();
    p.move_to(Point::new(x, y))
        .line_to(Point::new(x + w, y))
        .line_to(Point::new(x + w, y + h))
        .line_to(Point::new(x, y + h))
        .close();
    p
}

fn stop(offset: f32, c: Color) -> ColorStop {
    ColorStop {
        offset,
        rgba: c.to_linear_rgba().to_array(),
    }
}

/// Interactive 2D saturation-value square + hue bar. Mutates `color` live and returns `(element, changed)`.
pub fn color_picker(ui: &mut Ui, t: &Tokens, id: &str, color: &mut Color) -> (El, bool) {
    let sv_id = format!("{id}::sv");
    let hue_id = format!("{id}::hue");
    let cur_rgba = color.to_srgb_rgba8();

    let mut state = *ui.local::<PickerState>(id);
    if !state.init || state.last_rgba != cur_rgba {
        let (h, s, v) = srgb_to_hsv(cur_rgba, state.hue);
        state.hue = h;
        state.sat = s;
        state.val = v;
        state.last_rgba = cur_rgba;
        state.init = true;
    }

    let mut changed = false;
    if (ui.active(&sv_id) || ui.dragged(&sv_id))
        && let (Some(r), Some(pos)) = (ui.rect(&sv_id), ui.local_pos(&sv_id))
        && r.w > 1.0
        && r.h > 1.0
    {
        let ns = (pos.x / r.w).clamp(0.0, 1.0);
        let nv = (1.0 - pos.y / r.h).clamp(0.0, 1.0);
        if (ns - state.sat).abs() > 1e-4 || (nv - state.val).abs() > 1e-4 {
            state.sat = ns;
            state.val = nv;
            changed = true;
        }
    }
    if (ui.active(&hue_id) || ui.dragged(&hue_id))
        && let (Some(r), Some(pos)) = (ui.rect(&hue_id), ui.local_pos(&hue_id))
        && r.w > 1.0
    {
        let nh = ((pos.x / r.w).clamp(0.0, 1.0) * 360.0).min(359.95);
        if (nh - state.hue).abs() > 1e-3 {
            state.hue = nh;
            changed = true;
        }
    }
    if ui.focused(&sv_id) {
        const STEP: f32 = 0.05;
        for k in ui.keys() {
            let fine = if k.mods.shift { 0.1 } else { 1.0 };
            let d = STEP * fine;
            let (ns, nv) = match k.key {
                Key::Left => ((state.sat - d).clamp(0.0, 1.0), state.val),
                Key::Right => ((state.sat + d).clamp(0.0, 1.0), state.val),
                Key::Down => (state.sat, (state.val - d).clamp(0.0, 1.0)),
                Key::Up => (state.sat, (state.val + d).clamp(0.0, 1.0)),
                _ => continue,
            };
            if (ns - state.sat).abs() > 1e-5 || (nv - state.val).abs() > 1e-5 {
                state.sat = ns;
                state.val = nv;
                changed = true;
            }
        }
    } else if ui.focused(&hue_id) {
        const HUE_STEP: f32 = 18.0;
        for k in ui.keys() {
            let fine = if k.mods.shift { 0.1 } else { 1.0 };
            let d = HUE_STEP * fine;
            let nh = match k.key {
                Key::Left | Key::Down => (state.hue - d).clamp(0.0, 359.95),
                Key::Right | Key::Up => (state.hue + d).clamp(0.0, 359.95),
                _ => continue,
            };
            if (nh - state.hue).abs() > 1e-4 {
                state.hue = nh;
                changed = true;
            }
        }
    }

    if changed {
        *color = hsv_to_color(state.hue, state.sat, state.val);
        state.last_rgba = color.to_srgb_rgba8();
    }
    *ui.local::<PickerState>(id) = state;

    let (hue, sat, val) = (state.hue, state.sat, state.val);
    let sv_focus = ui
        .focus_visible(&sv_id)
        .then(|| t.tone(t.chrome.focus_ring));
    let hue_focus = ui
        .focus_visible(&hue_id)
        .then(|| t.tone(t.chrome.focus_ring));
    let focus_w = t.chrome.focus_width;
    let radius = t.chrome.field.radius;
    let sv_key = CanvasKey::new(0x6370_7376)
        .f32((hue * 8.0).round())
        .f32((sat * 512.0).round())
        .f32((val * 512.0).round())
        .opt_color(sv_focus)
        .f32(focus_w)
        .f32(radius)
        .finish();
    let sv_el = canvas_keyed(sv_key, move |r| {
        if r.w <= 1.0 || r.h <= 1.0 {
            return vec![];
        }
        const BANDS: usize = 20;
        let mut draws = Vec::with_capacity(BANDS + 4);
        let bh = r.h / BANDS as f32;
        for b in 0..BANDS {
            let v_mid = 1.0 - (b as f32 + 0.5) / BANDS as f32;
            let y0 = r.y + b as f32 * bh;
            let h_band = if b + 1 == BANDS {
                r.h - b as f32 * bh
            } else {
                bh + 0.6
            };
            let c0 = hsv_to_color(hue, 0.0, v_mid);
            let cm = hsv_to_color(hue, 0.5, v_mid);
            let c1 = hsv_to_color(hue, 1.0, v_mid);
            draws.push(Draw::fill(
                box_path(r.x, y0, r.w, h_band),
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, y0),
                    Point::new(r.x + r.w, y0),
                    vec![stop(0.0, c0), stop(0.5, cm), stop(1.0, c1)],
                )),
            ));
        }
        let cx = r.x + sat * r.w;
        let cy = r.y + (1.0 - val) * r.h;
        let pt = Point::new(
            cx.clamp(r.x + 4.0, r.x + r.w - 4.0),
            cy.clamp(r.y + 4.0, r.y + r.h - 4.0),
        );
        draws.push(Draw::stroke(
            disc(pt, 5.8),
            solid(Color::from_rgba8(0, 0, 0, 180)),
            stroke(1.8, false),
        ));
        draws.push(Draw::stroke(
            disc(pt, 4.8),
            solid(Color::from_rgba8(255, 255, 255, 245)),
            stroke(1.5, false),
        ));
        if let Some(fc) = sv_focus {
            let half = focus_w * 0.5;
            let mut p = Path::new();
            p.rounded_rect(
                Rect {
                    x: r.x + half,
                    y: r.y + half,
                    w: (r.w - focus_w).max(0.0),
                    h: (r.h - focus_w).max(0.0),
                },
                (radius - half).max(0.0),
            );
            draws.push(Draw::stroke(p, solid(fc), stroke(focus_w, false)));
        }
        draws
    })
    .w(Len::Fill)
    .h(116.0)
    .radius(radius)
    .clip()
    .cursor(Cursor::Crosshair)
    .a11y(A11y::new("Saturation and brightness", "slider"))
    .focusable()
    .id(sv_id);

    let hue_key = CanvasKey::new(0x6370_6875)
        .f32((hue * 8.0).round())
        .opt_color(hue_focus)
        .f32(focus_w)
        .f32(radius)
        .finish();
    let hue_el = canvas_keyed(hue_key, move |r| {
        if r.w <= 1.0 || r.h <= 1.0 {
            return vec![];
        }
        let stops: Vec<_> = [0.0, 60.0, 120.0, 180.0, 240.0, 300.0, 360.0]
            .into_iter()
            .map(|deg| stop(deg / 360.0, hsv_to_color(deg, 1.0, 1.0)))
            .collect();
        let mut draws = vec![Draw::fill(
            box_path(r.x, r.y, r.w, r.h),
            Paint::Gradient(Gradient::linear(
                Point::new(r.x, r.y),
                Point::new(r.x + r.w, r.y),
                stops,
            )),
        )];
        let tx = (r.x + (hue / 360.0) * r.w).clamp(r.x + 3.0, r.x + r.w - 3.0);
        draws.push(Draw::stroke(
            box_path(tx - 2.5, r.y + 1.0, 5.0, (r.h - 2.0).max(1.0)),
            solid(Color::from_rgba8(0, 0, 0, 190)),
            stroke(2.0, false),
        ));
        draws.push(Draw::stroke(
            box_path(tx - 2.0, r.y + 1.5, 4.0, (r.h - 3.0).max(1.0)),
            solid(Color::from_rgba8(255, 255, 255, 248)),
            stroke(1.4, false),
        ));
        if let Some(fc) = hue_focus {
            let half = focus_w * 0.5;
            let mut p = Path::new();
            p.rounded_rect(
                Rect {
                    x: r.x + half,
                    y: r.y + half,
                    w: (r.w - focus_w).max(0.0),
                    h: (r.h - focus_w).max(0.0),
                },
                (radius - half).max(0.0),
            );
            draws.push(Draw::stroke(p, solid(fc), stroke(focus_w, false)));
        }
        draws
    })
    .w(Len::Fill)
    .h(14.0)
    .radius(radius)
    .clip()
    .cursor(Cursor::EwResize)
    .a11y(A11y::new("Hue", "slider"))
    .focusable()
    .id(hue_id);

    let root = col([sv_el, hue_el])
        .gap(t.space.xs)
        .align(Align::Stretch)
        .w(Len::Fill)
        .id(id);
    (root, changed)
}
