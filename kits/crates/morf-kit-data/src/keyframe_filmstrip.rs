//! Frameless interactive horizontal keyframe filmstrip timeline: displays a quiet recessed track
//! with a centered spine, compact mini spectral silhouette cards aligned to an optional time-warp
//! curve, active/hover millisecond readouts, and select/drag/double-click-to-add interaction.

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{A11y, Align, Cursor, El, Justify, Len, Rect, row, stack};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{fill_at, outline, solid, stroke};
use morf_kit::{Face, Tokens, Tone, Type, ink_text};

use crate::signal_plot::{PlotView, round_box_at};

/// Default logical height of [`keyframe_filmstrip`] and [`keyframe_filmstrip_warped`].
pub const KEYFRAME_FILMSTRIP_H: f32 = 44.0;
/// Subtle hint displayed in the open track when one or fewer keyframes are present.
pub const SINGLE_KEYFRAME_HINT: &str = "Double-click timeline to add morph keyframes";

const INSET: f32 = 10.0;
const CARD_PAD_Y: f32 = 5.0;
const DRAG_DEADZONE_PX: f32 = 3.0;

/// One keyframe entry rendered inside [`keyframe_filmstrip`] and [`keyframe_filmstrip_warped`].
#[derive(Clone, Copy, Debug)]
pub struct KeyframeThumb<'a> {
    /// Normalized position along the timeline (`0.0..=1.0`).
    pub position: f32,
    /// Mini spectral magnitude slice (`0.0..=1.0`, resampled across the thumbnail width).
    pub spectrum: &'a [f32],
}

/// Interaction emitted by [`keyframe_filmstrip`] and [`keyframe_filmstrip_warped`] on the current frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum FilmstripAction {
    /// Pointer click selected keyframe `index`.
    Select(usize),
    /// Pointer drag moved keyframe `index` to normalized `position` (`0.0..=1.0`).
    Move { index: usize, position: f32 },
    /// Double-click on empty timeline space requested adding a keyframe at normalized `position`.
    AddAt(f32),
}

/// Frame output from [`keyframe_filmstrip`] and [`keyframe_filmstrip_warped`].
#[derive(Clone, Debug)]
pub struct FilmstripOutput {
    pub el: El,
    pub action: Option<FilmstripAction>,
    pub hovered: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default)]
struct FilmstripDrag {
    pressed_idx: Option<usize>,
    start_x: f32,
    dragging: bool,
}

fn clean_bend(bend: f32) -> f32 {
    if bend.is_finite() { bend.max(0.0) } else { 0.0 }
}

fn warp_view(bend: f32) -> PlotView {
    PlotView {
        bend: clean_bend(bend),
        time: [0.0, 1.0],
        value: [0.0, 1.0],
        ..PlotView::default()
    }
}

fn track_x_warped(strip_w: f32, pos: f32, bend: f32) -> f32 {
    let track_w = (strip_w - 2.0 * INSET).max(1.0);
    let clamped = if pos.is_finite() {
        pos.clamp(0.0, 1.0)
    } else {
        0.0
    };
    INSET + warp_view(bend).warp(clamped) * track_w
}

fn pos_at_x_warped(strip_w: f32, local_x: f32, bend: f32) -> f32 {
    let track_w = (strip_w - 2.0 * INSET).max(1.0);
    let x = ((local_x - INSET) / track_w).clamp(0.0, 1.0);
    warp_view(bend).unwarp(x).clamp(0.0, 1.0)
}

/// Returns the local bounding rect of a keyframe thumbnail card inside a strip of width `strip_w`
/// and height [`KEYFRAME_FILMSTRIP_H`], warped identically to [`PlotView::warp`] with `bend`.
/// Shared by rendering and hit-testing.
#[must_use]
pub fn filmstrip_card_rect_warped(strip_w: f32, pos: f32, count: usize, bend: f32) -> Rect {
    let track_w = (strip_w - 2.0 * INSET).max(1.0);
    let n = count.max(1) as f32;
    let card_w = (track_w / n - 6.0).clamp(26.0, 52.0).min(track_w);
    let card_h = (KEYFRAME_FILMSTRIP_H - 2.0 * CARD_PAD_Y).max(16.0);
    let cx = track_x_warped(strip_w, pos, bend);
    let max_x = (INSET + track_w - card_w).max(INSET);
    Rect::new(
        (cx - card_w * 0.5).clamp(INSET, max_x),
        CARD_PAD_Y,
        card_w,
        card_h,
    )
}

/// Returns the linear (`bend = 0.0`) local bounding rect of a keyframe thumbnail card inside a
/// strip of width `strip_w` and height [`KEYFRAME_FILMSTRIP_H`].
#[must_use]
pub fn filmstrip_card_rect(strip_w: f32, pos: f32, count: usize) -> Rect {
    filmstrip_card_rect_warped(strip_w, pos, count, 0.0)
}

fn rect_hit(r: Rect, p: morf::prelude::Vec2) -> bool {
    p.x >= r.x && p.x <= r.x + r.w && p.y >= r.y && p.y <= r.y + r.h
}

fn hit_card(
    strip_w: f32,
    keyframes: &[KeyframeThumb<'_>],
    active_index: usize,
    pos: morf::prelude::Vec2,
    bend: f32,
) -> Option<usize> {
    let count = keyframes.len();
    if let Some(kf) = keyframes.get(active_index)
        && rect_hit(
            filmstrip_card_rect_warped(strip_w, kf.position, count, bend),
            pos,
        )
    {
        return Some(active_index);
    }
    for (i, kf) in keyframes.iter().enumerate().rev() {
        if i != active_index
            && rect_hit(
                filmstrip_card_rect_warped(strip_w, kf.position, count, bend),
                pos,
            )
        {
            return Some(i);
        }
    }
    None
}

fn format_ms(ms: f32) -> String {
    let ms = if ms.is_finite() { ms.max(0.0) } else { 0.0 };
    if ms >= 1000.0 {
        format!("{:.1} s", ms / 1000.0)
    } else if ms < 10.0 && ms > 0.0 {
        format!("{ms:.1} ms")
    } else {
        format!("{} ms", ms.round() as u32)
    }
}

fn line_path(a: Point, b: Point) -> Path {
    let mut p = Path::new();
    p.move_to(a).line_to(b);
    p
}

fn sample_spectrum(spec: &[f32], u: f32) -> f32 {
    if spec.is_empty() {
        return 0.0;
    }
    if spec.len() == 1 {
        let v = spec[0];
        return if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }
    let idx_f = u.clamp(0.0, 1.0) * (spec.len() - 1) as f32;
    let i0 = idx_f.floor() as usize;
    let i1 = (i0 + 1).min(spec.len() - 1);
    let frac = idx_f - i0 as f32;
    let v0 = if spec[i0].is_finite() {
        spec[i0].clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v1 = if spec[i1].is_finite() {
        spec[i1].clamp(0.0, 1.0)
    } else {
        0.0
    };
    v0 + (v1 - v0) * frac
}

/// Renders a frameless `44 px` recessed keyframe filmstrip whose horizontal positions and pointer
/// hit-testing follow [`PlotView::warp`] / [`PlotView::unwarp`] for the given time `bend`.
pub fn keyframe_filmstrip_warped(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    keyframes: &[KeyframeThumb<'_>],
    total_duration_ms: f32,
    active_index: usize,
    bend: f32,
) -> FilmstripOutput {
    let bend = clean_bend(bend);
    let duration_ms = if total_duration_ms.is_finite() {
        total_duration_ms.max(0.0)
    } else {
        0.0
    };
    let mut drag = *ui.local::<FilmstripDrag>(id);
    let mut action: Option<FilmstripAction> = None;
    let mut hovered: Option<usize> = None;

    if let Some(r) = ui.rect(id) {
        let local = if ui.hovered(id) || ui.active(id) || ui.dragged(id) || ui.double_click(id) {
            ui.local_pos(id)
        } else {
            None
        };
        hovered = local.and_then(|p| hit_card(r.w, keyframes, active_index, p, bend));

        if ui.double_click(id)
            && let Some(p) = local
            && hit_card(r.w, keyframes, active_index, p, bend).is_none()
        {
            action = Some(FilmstripAction::AddAt(pos_at_x_warped(r.w, p.x, bend)));
            drag = FilmstripDrag::default();
        } else if ui.active(id) || ui.dragged(id) {
            if let Some(p) = local {
                if drag.pressed_idx.is_none() && !drag.dragging {
                    drag.pressed_idx = hit_card(r.w, keyframes, active_index, p, bend);
                    drag.start_x = p.x;
                }
                if let Some(idx) = drag.pressed_idx {
                    if !drag.dragging && (p.x - drag.start_x).abs() > DRAG_DEADZONE_PX {
                        drag.dragging = true;
                    }
                    if drag.dragging && idx < keyframes.len() {
                        action = Some(FilmstripAction::Move {
                            index: idx,
                            position: pos_at_x_warped(r.w, p.x, bend),
                        });
                    }
                }
            }
        } else if let Some(idx) = drag.pressed_idx.take() {
            if !drag.dragging && idx < keyframes.len() {
                action = Some(FilmstripAction::Select(idx));
            }
            drag.dragging = false;
        }
    }
    *ui.local::<FilmstripDrag>(id) = drag;

    let bg = t.tone(Tone::Well);
    let surface = t.tone(Tone::Surface);
    let ink = t.tone(Tone::Ink);
    let dim = t.tone(Tone::Dim);
    let accent = t.tone(Tone::Accent);
    let hairline = t.tone(Tone::Hairline);
    let radius = t.chrome.field.radius;
    let card_radius = (radius - 1.5).max(3.0);
    let font = t.fonts.mono.clone().or_else(|| t.fonts.body.clone());
    let owned_kfs: Vec<(f32, Vec<f32>)> = keyframes
        .iter()
        .map(|k| (k.position, k.spectrum.to_vec()))
        .collect();

    let mut key = CanvasKey::new(0x6b66_666e)
        .color(bg)
        .color(surface)
        .color(ink)
        .color(dim)
        .color(accent)
        .color(hairline)
        .f32(radius)
        .f32(duration_ms)
        .f32(bend)
        .font(font.as_ref())
        .u64(active_index as u64)
        .u64(hovered.map_or(u64::MAX, |i| i as u64))
        .u64(owned_kfs.len() as u64);
    for (pos, spec) in &owned_kfs {
        key = key.f32(*pos).u64(spec.len() as u64);
        for &v in spec {
            key = key.f32(v);
        }
    }

    let canvas = canvas_keyed(key.finish(), move |size| {
        let mut draws = Vec::new();
        let track_w = (size.w - 2.0 * INSET).max(1.0);
        let x0 = INSET;
        let x1 = INSET + track_w;

        // Quiet centered horizontal timeline spine.
        let spine_y = size.h * 0.5;
        draws.push(Draw::stroke(
            line_path(Point::new(x0, spine_y), Point::new(x1, spine_y)),
            solid(hairline.with_alpha(0.45)),
            stroke(1.0, false),
        ));

        let count = owned_kfs.len();
        let paint_card = |draws: &mut Vec<Draw>, i: usize, pos: f32, spec: &[f32]| {
            let card = filmstrip_card_rect_warped(size.w, pos, count, bend);
            let is_active = i == active_index;
            let is_hot = hovered == Some(i);

            let card_path = round_box_at(
                Point::new(card.x, card.y),
                Point::new(card.x + card.w, card.y + card.h),
                card_radius,
            );
            let card_fill = if is_active {
                surface.mix(accent, 0.12)
            } else if is_hot {
                bg.mix(surface, 0.88).mix(ink, 0.03)
            } else {
                bg.mix(surface, 0.65)
            };
            draws.push(Draw::fill(card_path.clone(), solid(card_fill)));

            // Smooth mini spectral silhouette inside the card.
            let ix0 = card.x + 2.5;
            let ix1 = (card.x + card.w - 2.5).max(ix0 + 1.0);
            let iy0 = card.y + 4.0;
            let iy1 = (card.y + card.h - 2.5).max(iy0 + 1.0);
            let bins = ((ix1 - ix0).round() as usize).clamp(8, 32);
            let mut spec_line = Path::new();
            let mut spec_fill = Path::new();
            spec_fill.move_to(Point::new(ix0, iy1));
            for b in 0..=bins {
                let u = b as f32 / bins as f32;
                let mag = sample_spectrum(spec, u);
                let px = ix0 + u * (ix1 - ix0);
                let py = iy1 - mag * (iy1 - iy0);
                let pt = Point::new(px, py);
                if b == 0 {
                    spec_line.move_to(pt);
                } else {
                    spec_line.line_to(pt);
                }
                spec_fill.line_to(pt);
            }
            spec_fill.line_to(Point::new(ix1, iy1)).close();
            let spec_col = if is_active {
                accent
            } else {
                ink.with_alpha(0.62)
            };
            draws.push(Draw::fill(
                spec_fill,
                solid(spec_col.with_alpha(if is_active { 0.24 } else { 0.18 })),
            ));
            draws.push(Draw::stroke(
                spec_line,
                solid(spec_col.with_alpha(if is_active { 0.92 } else { 0.60 })),
                stroke(1.1, true),
            ));

            // Crisp subtle accent ring on active; faint hairline on inactive.
            let (border_col, border_w) = if is_active {
                (accent.with_alpha(0.85), 1.25)
            } else if is_hot {
                (accent.with_alpha(0.50), 1.0)
            } else {
                (hairline.with_alpha(0.55), 1.0)
            };
            draws.push(Draw::stroke(
                card_path,
                solid(border_col),
                stroke(border_w, true),
            ));

            // Subtle ms readout only on active or hovered keyframe, tucked inside bottom corner.
            if (is_active || is_hot)
                && let Some(f) = &font
            {
                let clamped_pos = if pos.is_finite() {
                    pos.clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let label = format_ms(duration_ms * clamped_pos);
                if let Some((path, b)) = outline(f, &label, 7.5) {
                    let lx = (card.x + 3.0).min((card.x + card.w - b.w - 2.0).max(card.x + 2.0));
                    draws.push(fill_at(
                        &path,
                        lx - b.x,
                        card.y + card.h - 3.0,
                        if is_active {
                            accent.with_alpha(0.92)
                        } else {
                            dim.with_alpha(0.82)
                        },
                    ));
                }
            }
        };

        for (i, (pos, spec)) in owned_kfs.iter().enumerate() {
            if i != active_index {
                paint_card(&mut draws, i, *pos, spec);
            }
        }
        if let Some((pos, spec)) = owned_kfs.get(active_index) {
            paint_card(&mut draws, active_index, *pos, spec);
        }
        draws
    })
    .full()
    .pass_through();

    let mut layers = vec![canvas];
    if keyframes.len() <= 1 {
        let on_left = keyframes.first().is_some_and(|k| k.position > 0.5);
        let hint_text = ink_text(
            t,
            SINGLE_KEYFRAME_HINT,
            Type::Caption,
            Face::Body,
            t.tone(Tone::Dim).with_alpha(0.65),
        )
        .lines(1)
        .pass_through()
        .id(format!("{id}::hint"));
        let hint_row = row([hint_text])
            .align(Align::Center)
            .justify(if on_left {
                Justify::Start
            } else {
                Justify::End
            })
            .pad((INSET, 0.0))
            .w(Len::Fill)
            .h(KEYFRAME_FILMSTRIP_H)
            .pass_through();
        layers.push(hint_row);
    }

    let cursor = if drag.dragging {
        Cursor::Grabbing
    } else if hovered.is_some() {
        Cursor::Grab
    } else {
        Cursor::Pointer
    };
    let el = stack(layers)
        .radius(t.chrome.field.radius)
        .fill(bg)
        .clip()
        .cursor(cursor)
        .control(A11y::new("Keyframe filmstrip", "list"))
        .w(Len::Fill)
        .h(KEYFRAME_FILMSTRIP_H)
        .fixed()
        .id(id);
    FilmstripOutput {
        el,
        action,
        hovered,
    }
}

/// Renders the linear (`bend = 0.0`) frameless `44 px` horizontal keyframe filmstrip.
pub fn keyframe_filmstrip(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    keyframes: &[KeyframeThumb<'_>],
    total_duration_ms: f32,
    active_index: usize,
) -> FilmstripOutput {
    keyframe_filmstrip_warped(ui, t, id, keyframes, total_duration_ms, active_index, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use morf::prelude::{Input, PointerInput, Vec2, block, col};
    use morf_kit::testing::Bench;

    #[test]
    fn filmstrip_does_not_consume_pointer_pos_when_pointer_is_outside() {
        let t = Tokens::studio();
        let spec = [0.2_f32, 0.6, 0.4, 0.8];
        let kfs = [
            KeyframeThumb {
                position: 0.0,
                spectrum: &spec,
            },
            KeyframeThumb {
                position: 0.5,
                spectrum: &spec,
            },
        ];
        let mut bench = Bench::new((320.0, 140.0));
        let mut build = |ui: &mut Ui| {
            let strip = keyframe_filmstrip_warped(ui, &t, "film", &kfs, 400.0, 0, 0.0);
            col([strip.el, block(Len::Fill, 80.0).id("below")]).full()
        };

        // Initial frame without pointer: must not mark pointer-pos consumer.
        bench.frame(Input::default(), &mut build);
        assert!(
            !bench.ui.has_pointer_pos_consumer(),
            "idle filmstrip must not register a pointer_pos consumer"
        );

        let film_r = bench.rect("film");
        let below_r = bench.rect("below");

        // Moving pointer outside the filmstrip must keep `has_pointer_pos_consumer()` false
        // so `Driver::advance` `skip_hover` remains active.
        let outside = Input::from(PointerInput {
            pos: Some(Vec2::new(
                below_r.x + below_r.w * 0.5,
                below_r.y + below_r.h * 0.5,
            )),
            ..PointerInput::default()
        });
        bench.frame(outside.clone(), &mut build);
        assert!(
            !bench.ui.has_pointer_pos_consumer(),
            "pointer outside filmstrip must keep has_pointer_pos_consumer() false"
        );

        // Moving pointer inside the filmstrip activates local_pos for card hover.
        let inside = Input::from(PointerInput {
            pos: Some(Vec2::new(
                film_r.x + film_r.w * 0.5,
                film_r.y + film_r.h * 0.5,
            )),
            ..PointerInput::default()
        });
        bench.frame(inside, &mut build);
        assert!(
            bench.ui.has_pointer_pos_consumer(),
            "pointer hovered inside filmstrip must query local_pos for card hit-testing"
        );

        // Moving back outside restores skip_hover eligibility.
        bench.frame(outside.clone(), &mut build);
        assert!(
            !bench.ui.has_pointer_pos_consumer(),
            "leaving filmstrip must clear has_pointer_pos_consumer()"
        );
    }
}
