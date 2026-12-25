//! Modulation cables and the route inspector row.

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{A11y, Align, Color, El, Len, row, spacer};
use morf::raw::{CanvasKey, Draw, canvas_keyed};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{Face, Tokens, Tone, Type, activated, hover, ink_text, press};

use crate::geometry::cable_curve;
use crate::model::{ModMode, ModPolarity, ModRouteId, RouteInspectorRow};

/// Resolves a route's tokenized accent colour from an optional palette series slot.
fn route_accent(t: &Tokens, accent_slot: Option<u8>) -> Color {
    match accent_slot {
        Some(slot) => t.color.series(slot),
        None => t.tone(Tone::Accent),
    }
}

/// Visual specification for one rendered modulation cable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CableVisual {
    pub id: ModRouteId,
    pub from: Point,
    pub to: Point,
    pub accent_slot: Option<u8>,
    pub selected: bool,
    pub auditioning: bool,
    pub audible: bool,
}

/// Visual specification for an in-flight drag-to-connect preview cable.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CablePreview {
    pub from: Point,
    pub to: Point,
    pub compatible: bool,
    pub snapped: bool,
    pub accent_slot: Option<u8>,
}

/// Renders a pass-through smooth cubic Bézier cable overlay using tokenized accent colours.
#[must_use]
pub fn cable_overlay(t: &Tokens, cables: &[CableVisual], preview: Option<CablePreview>) -> El {
    let well = t.tone(Tone::Well);
    let danger = t.tone(Tone::Danger);
    let stroke_base = t.stroke.regular;
    let stroke_bold = t.stroke.bold;
    let owned: Vec<(CableVisual, Color)> = cables
        .iter()
        .copied()
        .map(|c| (c, route_accent(t, c.accent_slot)))
        .collect();
    let preview_color = preview.map(|p| {
        if p.compatible {
            route_accent(t, p.accent_slot)
        } else {
            danger
        }
    });

    let mut key = CanvasKey::new(0x6d63_626c)
        .u64(owned.len() as u64)
        .color(well)
        .color(danger)
        .f32(stroke_base)
        .f32(stroke_bold);
    for &(c, col) in &owned {
        key = key
            .u64(c.id.0)
            .f32(c.from.x)
            .f32(c.from.y)
            .f32(c.to.x)
            .f32(c.to.y)
            .color(col)
            .bool(c.selected)
            .bool(c.auditioning)
            .bool(c.audible);
    }
    if let (Some(p), Some(pc)) = (preview, preview_color) {
        key = key
            .u64(1)
            .f32(p.from.x)
            .f32(p.from.y)
            .f32(p.to.x)
            .f32(p.to.y)
            .bool(p.compatible)
            .bool(p.snapped)
            .color(pc);
    } else {
        key = key.u64(0);
    }

    canvas_keyed(key.finish(), move |_r| {
        let mut out = Vec::with_capacity(owned.len() * 2 + 4);
        for &(c, accent) in &owned {
            let curve = cable_curve(c.from, c.to);
            if !curve.is_finite() {
                continue;
            }
            let path = curve.to_path();
            let active = c.selected || c.auditioning;
            let width = if active { stroke_bold } else { stroke_base };
            let alpha = if !c.audible {
                0.28
            } else if active {
                0.98
            } else {
                0.76
            };
            // Subtle dark tonal halo separates crossing cables without harsh borders.
            if active {
                out.push(Draw::stroke(
                    path.clone(),
                    solid(well.with_alpha(0.55)),
                    stroke(width + 2.5, true),
                ));
            }
            let mut style = stroke(width, true);
            if !c.audible {
                style.dash = vec![5.0, 5.0];
            }
            out.push(Draw::stroke(path, solid(accent.with_alpha(alpha)), style));
            out.push(Draw::fill(
                disc(curve.p0, width * 1.15),
                solid(accent.with_alpha(alpha)),
            ));
            out.push(Draw::fill(
                disc(curve.p3, width * 1.15),
                solid(accent.with_alpha(alpha)),
            ));
        }

        if let (Some(p), Some(pc)) = (preview, preview_color) {
            let curve = cable_curve(p.from, p.to);
            if curve.is_finite() {
                let path = curve.to_path();
                let mut style = stroke(stroke_bold, true);
                if !p.snapped {
                    style.dash = vec![6.0, 4.0];
                }
                out.push(Draw::stroke(
                    path.clone(),
                    solid(well.with_alpha(0.45)),
                    stroke(stroke_bold + 2.0, true),
                ));
                out.push(Draw::stroke(path, solid(pc.with_alpha(0.95)), style));
                out.push(Draw::fill(disc(curve.p0, stroke_bold * 1.25), solid(pc)));
                let tip_r = if p.snapped {
                    stroke_bold * 1.9
                } else {
                    stroke_bold * 1.15
                };
                out.push(Draw::fill(disc(curve.p3, tip_r), solid(pc)));
            }
        }
        out
    })
    .w(Len::Fill)
    .h(Len::Fill)
    .pass_through()
}

/// User actions emitted by [`mod_inspector_row`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ModInspectorAction {
    Select(ModRouteId),
    TogglePolarity(ModRouteId),
    ToggleMode(ModRouteId),
    EditRemap(ModRouteId),
    ToggleSolo(ModRouteId),
    ToggleBypass(ModRouteId),
    Delete(ModRouteId),
}

fn inspector_chip(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: &str,
    a11y_name: &str,
    active: bool,
    active_tone: Color,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let focus = ui.focus_visible(id);
    let base = if active {
        t.tone(Tone::Raised).mix(active_tone, 0.24)
    } else {
        t.tone(Tone::Surface)
    };
    let fill = base
        .mix(t.tone(Tone::Raised), h * 0.55)
        .mix(t.tone(Tone::Well), p * 0.2);
    let ink = if active {
        t.tone(Tone::Ink)
    } else {
        t.tone(Tone::Dim).mix(t.tone(Tone::Ink), h)
    };
    let mut el = row([ink_text(t, label, Type::Label, Face::Body, ink).lines(1)])
        .align(Align::Center)
        .pad((t.space.xs, t.space.xxs))
        .radius(t.radius.control)
        .fill(fill)
        .control(A11y::new(a11y_name, "button"))
        .id(id);
    el = morf_kit::focus_line(t, el, focus);
    (el, clicked)
}

/// Renders one borderless tonal route-inspector row.
#[must_use]
pub fn mod_inspector_row(
    ui: &mut Ui,
    t: &Tokens,
    spec: &RouteInspectorRow,
) -> (El, Vec<ModInspectorAction>) {
    let mut actions = Vec::new();
    let row_id = format!("mod-route-{}", spec.id.0);
    let pol_id = format!("mod-route-{}-pol", spec.id.0);
    let mode_id = format!("mod-route-{}-mode", spec.id.0);
    let remap_id = format!("mod-route-{}-remap", spec.id.0);
    let solo_id = format!("mod-route-{}-solo", spec.id.0);
    let byp_id = format!("mod-route-{}-byp", spec.id.0);
    let del_id = format!("mod-route-{}-del", spec.id.0);

    let clicked = activated(ui, &row_id);
    if clicked {
        actions.push(ModInspectorAction::Select(spec.id));
    }
    let h = hover(ui, t, &row_id);
    let accent = route_accent(t, spec.accent_slot);
    let base_fill = if spec.selected {
        t.tone(Tone::Raised).mix(accent, 0.14)
    } else if spec.auditioning {
        t.tone(Tone::Raised).mix(accent, 0.08)
    } else {
        t.tone(Tone::Surface)
    };
    let fill = base_fill.mix(t.tone(Tone::Raised), h * 0.45);
    let ink = if spec.audible {
        t.tone(Tone::Ink)
    } else {
        t.tone(Tone::Dim)
    };

    let dot_side = t.size.dot;
    let audible = spec.audible;
    let dot_key = CanvasKey::new(0x6d69_6474)
        .color(accent)
        .bool(audible)
        .finish();
    let dot_el = canvas_keyed(dot_key, move |r| {
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let alpha = if audible { 1.0 } else { 0.35 };
        vec![Draw::fill(
            disc(c, r.w.min(r.h) * 0.45),
            solid(accent.with_alpha(alpha)),
        )]
    })
    .size(dot_side, dot_side)
    .fixed();

    let title = format!("{} → {}", spec.source_label, spec.target_label);
    let label_el = ink_text(t, title, Type::Label, Face::Body, ink).lines(1);
    let depth_el = ink_text(
        t,
        spec.depth_text.clone(),
        Type::Label,
        Face::Mono,
        if spec.audible {
            accent
        } else {
            t.tone(Tone::Dim)
        },
    )
    .lines(1);

    let (pol_el, pol_hit) = inspector_chip(
        ui,
        t,
        &pol_id,
        spec.polarity.short_label(),
        "Toggle modulation polarity",
        spec.polarity == ModPolarity::Bipolar,
        accent,
    );
    if pol_hit {
        actions.push(ModInspectorAction::TogglePolarity(spec.id));
    }

    let (mode_el, mode_hit) = inspector_chip(
        ui,
        t,
        &mode_id,
        spec.mode.short_label(),
        "Toggle additive or multiplicative mode",
        spec.mode == ModMode::Multiply,
        accent,
    );
    if mode_hit {
        actions.push(ModInspectorAction::ToggleMode(spec.id));
    }

    let (remap_el, remap_hit) = inspector_chip(
        ui,
        t,
        &remap_id,
        "MAP",
        "Edit route remap curve",
        spec.has_remap,
        accent,
    );
    if remap_hit {
        actions.push(ModInspectorAction::EditRemap(spec.id));
    }

    let (solo_el, solo_hit) = inspector_chip(
        ui,
        t,
        &solo_id,
        "S",
        "Solo route",
        spec.solo,
        t.tone(Tone::Warning),
    );
    if solo_hit {
        actions.push(ModInspectorAction::ToggleSolo(spec.id));
    }

    let (byp_el, byp_hit) = inspector_chip(
        ui,
        t,
        &byp_id,
        "B",
        "Bypass route",
        spec.bypassed,
        t.tone(Tone::Dim),
    );
    if byp_hit {
        actions.push(ModInspectorAction::ToggleBypass(spec.id));
    }

    let (del_el, del_hit) = inspector_chip(
        ui,
        t,
        &del_id,
        "×",
        "Delete route",
        false,
        t.tone(Tone::Danger),
    );
    if del_hit {
        actions.push(ModInspectorAction::Delete(spec.id));
    }

    let mut el = row([
        dot_el,
        label_el,
        spacer(),
        depth_el,
        pol_el,
        mode_el,
        remap_el,
        solo_el,
        byp_el,
        del_el,
    ])
    .align(Align::Center)
    .gap(t.space.xs)
    .pad((t.space.s, t.space.xs))
    .radius(t.radius.control)
    .fill(fill)
    .control(A11y::new("Modulation route", "listitem"))
    .id(&row_id);
    el = morf_kit::focus_line(t, el, ui.focus_visible(&row_id));
    (el, actions)
}
