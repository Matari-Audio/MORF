//! Interactive 2D colour picker supporting HSV (saturation-value + hue) and perceptually uniform
//! OKLCH (lightness-chroma + constant-lightness hue) modes.

use morf::Ui;
use morf::geometry::{Point, Rect};
use morf::prelude::{A11y, Align, Color, Cursor, El, Key, Len, col};
use morf::raw::{CanvasKey, ColorStop, Draw, Gradient, Paint, Path, canvas_keyed};
use morf::theme::Oklch;
use morf_kit::Tokens;
use morf_kit::paint::{disc, solid, stroke};

/// Colour space for [`color_picker_with_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorPickerMode {
    /// Classic sRGB saturation-value plane (`{id}::sv`) + 360° hue strip (`{id}::hue`).
    #[default]
    Hsv,
    /// Perceptually uniform OKLCH lightness-chroma plane (`{id}::lc`) + constant-lightness hue
    /// strip (`{id}::hue`).
    Oklch,
}

const OKLCH_MAX_CHROMA: f32 = 0.34;
const HUE_MAX: f32 = 359.95;

#[derive(Debug, Clone, Copy)]
struct HsvPickerState {
    hue: f32,
    sat: f32,
    val: f32,
    last_rgba: [u8; 4],
    init: bool,
}

impl Default for HsvPickerState {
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

#[derive(Debug, Clone, Copy)]
struct OklchPickerState {
    l: f32,
    c: f32,
    h: f32,
    last_bits: [u32; 3],
    init: bool,
}

impl Default for OklchPickerState {
    fn default() -> Self {
        Self {
            l: 0.65,
            c: 0.14,
            h: 220.0,
            last_bits: [0; 3],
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

fn oklch_bits(c: Color) -> [u32; 3] {
    [c.0.l.to_bits(), c.0.c.to_bits(), c.0.h.to_bits()]
}

fn extract_oklch(c: Color, fallback_hue: f32) -> Oklch {
    let o = c.0;
    let l = if o.l.is_finite() {
        o.l.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let chroma = if o.c.is_finite() {
        o.c.clamp(0.0, OKLCH_MAX_CHROMA)
    } else {
        0.0
    };
    let hue = if chroma < 1e-4 || !o.h.is_finite() {
        fallback_hue.rem_euclid(360.0).min(HUE_MAX)
    } else {
        o.h.rem_euclid(360.0).min(HUE_MAX)
    };
    let alpha = if o.a.is_finite() {
        o.a.clamp(0.0, 1.0)
    } else {
        1.0
    };
    Oklch::new(l, chroma, hue).with_alpha(alpha)
}

fn wheel_dir(ui: &Ui, id: &str) -> f32 {
    let w = ui.wheel_over(id);
    if w.y.abs() >= w.x.abs() {
        if w.y.abs() > 1e-4 { -w.y.signum() } else { 0.0 }
    } else if w.x.abs() > 1e-4 {
        w.x.signum()
    } else {
        0.0
    }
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

fn focus_rect_draw(r: morf::Rect, focus_color: Color, focus_w: f32, radius: f32) -> Draw {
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
    Draw::stroke(p, solid(focus_color), stroke(focus_w, false))
}

/// Interactive 2D saturation-value square + hue bar. Mutates `color` live and returns `(element, changed)`.
pub fn color_picker(ui: &mut Ui, t: &Tokens, id: &str, color: &mut Color) -> (El, bool) {
    color_picker_with_mode(ui, t, id, color, ColorPickerMode::Hsv)
}

/// Interactive perceptually uniform OKLCH lightness-chroma plane (`{id}::lc`) + hue strip
/// (`{id}::hue`). Mutates `color` live using [`morf::theme::Oklch`] and returns `(element, changed)`.
pub fn color_picker_oklch(ui: &mut Ui, t: &Tokens, id: &str, color: &mut Color) -> (El, bool) {
    color_picker_with_mode(ui, t, id, color, ColorPickerMode::Oklch)
}

/// Interactive 2D colour picker in either [`ColorPickerMode::Hsv`] or [`ColorPickerMode::Oklch`].
pub fn color_picker_with_mode(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    color: &mut Color,
    mode: ColorPickerMode,
) -> (El, bool) {
    match mode {
        ColorPickerMode::Hsv => color_picker_hsv(ui, t, id, color),
        ColorPickerMode::Oklch => color_picker_oklch_impl(ui, t, id, color),
    }
}

struct PadSpec {
    pad_suffix: &'static str,
    pad_tag: u64,
    hue_tag: u64,
    pad_a11y: &'static str,
    hue_a11y: &'static str,
    x_max: f32,
    x_quant: f32,
    key_step_x: f32,
    key_step_y: f32,
}

fn drive_pad_and_hue(
    ui: &Ui,
    pad_id: &str,
    hue_id: &str,
    spec: &PadSpec,
    x: &mut f32,
    y: &mut f32,
    hue: &mut f32,
) -> bool {
    let mut changed = false;
    if (ui.active(pad_id) || ui.dragged(pad_id))
        && let (Some(r), Some(pos)) = (ui.rect(pad_id), ui.local_pos(pad_id))
        && r.w > 1.0
        && r.h > 1.0
    {
        let nx = (pos.x / r.w).clamp(0.0, 1.0) * spec.x_max;
        let ny = (1.0 - pos.y / r.h).clamp(0.0, 1.0);
        if (nx - *x).abs() > 1e-4 || (ny - *y).abs() > 1e-4 {
            (*x, *y, changed) = (nx, ny, true);
        }
    }
    if (ui.active(hue_id) || ui.dragged(hue_id))
        && let (Some(r), Some(pos)) = (ui.rect(hue_id), ui.local_pos(hue_id))
        && r.w > 1.0
    {
        let nh = ((pos.x / r.w).clamp(0.0, 1.0) * 360.0).min(HUE_MAX);
        if (nh - *hue).abs() > 1e-3 {
            (*hue, changed) = (nh, true);
        }
    }
    let fine = if ui.mods().shift { 0.1 } else { 1.0 };
    let pad_wheel = wheel_dir(ui, pad_id);
    if pad_wheel != 0.0 {
        let ny = (*y + pad_wheel * 0.04 * fine).clamp(0.0, 1.0);
        if (ny - *y).abs() > 1e-5 {
            (*y, changed) = (ny, true);
        }
    }
    let hue_wheel = wheel_dir(ui, hue_id);
    if hue_wheel != 0.0 {
        let nh = (*hue + hue_wheel * 12.0 * fine).clamp(0.0, HUE_MAX);
        if (nh - *hue).abs() > 1e-4 {
            (*hue, changed) = (nh, true);
        }
    }
    if ui.focused(pad_id) {
        for k in ui.keys() {
            let kf = if k.mods.shift { 0.1 } else { 1.0 };
            let (nx, ny) = match k.key {
                Key::Left => ((*x - spec.key_step_x * kf).clamp(0.0, spec.x_max), *y),
                Key::Right => ((*x + spec.key_step_x * kf).clamp(0.0, spec.x_max), *y),
                Key::Down => (*x, (*y - spec.key_step_y * kf).clamp(0.0, 1.0)),
                Key::Up => (*x, (*y + spec.key_step_y * kf).clamp(0.0, 1.0)),
                _ => continue,
            };
            if (nx - *x).abs() > 1e-5 || (ny - *y).abs() > 1e-5 {
                (*x, *y, changed) = (nx, ny, true);
            }
        }
    } else if ui.focused(hue_id) {
        for k in ui.keys() {
            let d = 18.0 * if k.mods.shift { 0.1 } else { 1.0 };
            let nh = match k.key {
                Key::Left | Key::Down => (*hue - d).clamp(0.0, HUE_MAX),
                Key::Right | Key::Up => (*hue + d).clamp(0.0, HUE_MAX),
                _ => continue,
            };
            if (nh - *hue).abs() > 1e-4 {
                (*hue, changed) = (nh, true);
            }
        }
    }
    changed
}

fn paint_pad_and_hue<FBand, FHue>(
    ui: &Ui,
    t: &Tokens,
    (id, pad_id, hue_id): (&str, String, String),
    spec: &PadSpec,
    [x, y, hue]: [f32; 3],
    band_stops: FBand,
    hue_stops: FHue,
) -> El
where
    FBand: Fn(f32, f32) -> Vec<ColorStop> + Send + Sync + 'static,
    FHue: Fn() -> Vec<ColorStop> + Send + Sync + 'static,
{
    let pad_focus = ui
        .focus_visible(&pad_id)
        .then(|| t.tone(t.chrome.focus_ring));
    let hue_focus = ui
        .focus_visible(&hue_id)
        .then(|| t.tone(t.chrome.focus_ring));
    let focus_w = t.chrome.focus_width;
    let radius = t.chrome.field.radius;
    let x_frac = (x / spec.x_max).clamp(0.0, 1.0);
    let pad_key = CanvasKey::new(spec.pad_tag)
        .f32((hue * 8.0).round())
        .f32((x * spec.x_quant).round())
        .f32((y * 512.0).round())
        .opt_color(pad_focus)
        .f32(focus_w)
        .f32(radius)
        .finish();
    let pad_el = canvas_keyed(pad_key, move |r| {
        if r.w <= 1.0 || r.h <= 1.0 {
            return vec![];
        }
        let bands = (r.h.ceil() as usize).clamp(32, 256);
        let mut draws = Vec::with_capacity(bands + 4);
        let bh = r.h / bands as f32;
        for b in 0..bands {
            let y_mid = 1.0 - (b as f32 + 0.5) / bands as f32;
            let y0 = r.y + b as f32 * bh;
            let h_band = if b + 1 == bands {
                r.h - b as f32 * bh
            } else {
                bh + 0.75
            };
            draws.push(Draw::fill(
                box_path(r.x, y0, r.w, h_band),
                Paint::Gradient(Gradient::linear(
                    Point::new(r.x, y0),
                    Point::new(r.x + r.w, y0),
                    band_stops(y_mid, hue),
                )),
            ));
        }
        let pt = Point::new(
            (r.x + x_frac * r.w).clamp(r.x + 4.0, r.x + r.w - 4.0),
            (r.y + (1.0 - y) * r.h).clamp(r.y + 4.0, r.y + r.h - 4.0),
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
        if let Some(fc) = pad_focus {
            draws.push(focus_rect_draw(r, fc, focus_w, radius));
        }
        draws
    })
    .w(Len::Fill)
    .h(116.0)
    .radius(radius)
    .clip()
    .cursor(Cursor::Crosshair)
    .control(A11y::new(spec.pad_a11y, "slider"))
    .id(pad_id);

    let hue_key = CanvasKey::new(spec.hue_tag)
        .f32((hue * 8.0).round())
        .opt_color(hue_focus)
        .f32(focus_w)
        .f32(radius)
        .finish();
    let hue_el = canvas_keyed(hue_key, move |r| {
        if r.w <= 1.0 || r.h <= 1.0 {
            return vec![];
        }
        let mut draws = vec![Draw::fill(
            box_path(r.x, r.y, r.w, r.h),
            Paint::Gradient(Gradient::linear(
                Point::new(r.x, r.y),
                Point::new(r.x + r.w, r.y),
                hue_stops(),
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
            draws.push(focus_rect_draw(r, fc, focus_w, radius));
        }
        draws
    })
    .w(Len::Fill)
    .h(14.0)
    .radius(radius)
    .clip()
    .cursor(Cursor::EwResize)
    .control(A11y::new(spec.hue_a11y, "slider"))
    .id(hue_id);

    col([pad_el, hue_el])
        .gap(t.space.xs)
        .align(Align::Stretch)
        .w(Len::Fill)
        .id(id)
}

const HSV_SPEC: PadSpec = PadSpec {
    pad_suffix: "sv",
    pad_tag: 0x6370_7376,
    hue_tag: 0x6370_6875,
    pad_a11y: "Saturation and brightness",
    hue_a11y: "Hue",
    x_max: 1.0,
    x_quant: 512.0,
    key_step_x: 0.05,
    key_step_y: 0.05,
};

const OKLCH_SPEC: PadSpec = PadSpec {
    pad_suffix: "lc",
    pad_tag: 0x6370_6c63,
    hue_tag: 0x6370_6f68,
    pad_a11y: "OKLCH chroma and lightness",
    hue_a11y: "OKLCH hue",
    x_max: OKLCH_MAX_CHROMA,
    x_quant: 1024.0,
    key_step_x: 0.02,
    key_step_y: 0.05,
};

fn color_picker_hsv(ui: &mut Ui, t: &Tokens, id: &str, color: &mut Color) -> (El, bool) {
    let pad_id = format!("{id}::{}", HSV_SPEC.pad_suffix);
    let hue_id = format!("{id}::hue");
    let cur_rgba = color.to_srgb_rgba8();

    let mut state = *ui.local::<HsvPickerState>(id);
    if !state.init || state.last_rgba != cur_rgba {
        (state.hue, state.sat, state.val) = srgb_to_hsv(cur_rgba, state.hue);
        state.last_rgba = cur_rgba;
        state.init = true;
    }

    let changed = drive_pad_and_hue(
        ui,
        &pad_id,
        &hue_id,
        &HSV_SPEC,
        &mut state.sat,
        &mut state.val,
        &mut state.hue,
    );
    if changed {
        *color = hsv_to_color(state.hue, state.sat, state.val);
        state.last_rgba = color.to_srgb_rgba8();
    }
    *ui.local::<HsvPickerState>(id) = state;

    let root = paint_pad_and_hue(
        ui,
        t,
        (id, pad_id, hue_id),
        &HSV_SPEC,
        [state.sat, state.val, state.hue],
        |v_mid, hue| {
            vec![
                stop(0.0, hsv_to_color(hue, 0.0, v_mid)),
                stop(0.5, hsv_to_color(hue, 0.5, v_mid)),
                stop(1.0, hsv_to_color(hue, 1.0, v_mid)),
            ]
        },
        || {
            [0.0, 60.0, 120.0, 180.0, 240.0, 300.0, 360.0]
                .into_iter()
                .map(|deg| stop(deg / 360.0, hsv_to_color(deg, 1.0, 1.0)))
                .collect()
        },
    );
    (root, changed)
}

fn color_picker_oklch_impl(ui: &mut Ui, t: &Tokens, id: &str, color: &mut Color) -> (El, bool) {
    let pad_id = format!("{id}::{}", OKLCH_SPEC.pad_suffix);
    let hue_id = format!("{id}::hue");
    let cur_bits = oklch_bits(*color);

    let mut state = *ui.local::<OklchPickerState>(id);
    if !state.init || state.last_bits != cur_bits {
        let o = extract_oklch(*color, state.h);
        (state.l, state.c, state.h) = (o.l, o.c, o.h);
        state.last_bits = cur_bits;
        state.init = true;
    }

    let changed = drive_pad_and_hue(
        ui,
        &pad_id,
        &hue_id,
        &OKLCH_SPEC,
        &mut state.c,
        &mut state.l,
        &mut state.h,
    );
    if changed {
        let alpha = if color.0.a.is_finite() {
            color.0.a.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let picked = Oklch::new(state.l, state.c, state.h).with_alpha(alpha);
        *color = Color::oklcha(picked.l, picked.c, picked.h, picked.a);
        state.last_bits = oklch_bits(*color);
    }
    *ui.local::<OklchPickerState>(id) = state;

    let root = paint_pad_and_hue(
        ui,
        t,
        (id, pad_id, hue_id),
        &OKLCH_SPEC,
        [state.c, state.l, state.h],
        |l_mid, h| {
            [0.0, 0.125, 0.25, 0.375, 0.5, 0.625, 0.75, 0.875, 1.0]
                .into_iter()
                .map(|t| stop(t, Color::oklch(l_mid, t * OKLCH_MAX_CHROMA, h)))
                .collect()
        },
        || {
            (0..=12)
                .map(|i| {
                    let frac = i as f32 / 12.0;
                    stop(frac, Color::oklch(0.72, 0.18, frac * 360.0))
                })
                .collect()
        },
    );
    (root, changed)
}
