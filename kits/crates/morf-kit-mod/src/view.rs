//! MORF 2 visual primitives for modulation routing: port badges, radial/pie depth rings, smooth
//! cubic Bézier cable overlays, and borderless tonal route-inspector rows.

use std::f32::consts::FRAC_PI_2;

use morf::Ui;
use morf::geometry::Point;
use morf::prelude::{A11y, Align, Color, Cursor, El, Len, col, row, spacer};
use morf::raw::{CanvasKey, Draw, Path, canvas_keyed};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{Face, ModReach, Tokens, Tone, Type, activated, hover, ink_text, press};

use crate::geometry::{cable_curve, pie_arc_angles, ring_arc_angles};
use crate::model::{ModMode, ModPolarity, ModRoute, ModRouteId, RouteInspectorRow};
use crate::state::PortHighlight;

/// Resolves a route's tokenized accent colour from an optional palette series slot.
#[must_use]
pub fn route_accent(t: &Tokens, accent_slot: Option<u8>) -> Color {
    match accent_slot {
        Some(slot) => t.color.series(slot),
        None => t.tone(Tone::Accent),
    }
}

/// Converts a [`ModRoute`] into a tokenized [`ModReach`] overlay for a knob control.
#[must_use]
pub fn mod_reach_for_route(
    t: &Tokens,
    route: &ModRoute,
    accent_slot: Option<u8>,
    base_norm: f32,
    live_value: Option<f32>,
    audition_offset: f32,
    any_solo: bool,
) -> ModReach {
    route
        .to_mod_reach(base_norm, live_value, audition_offset, any_solo)
        .with_color(route_accent(t, accent_slot))
}

/// Whether a port badge represents a modulation source or target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PortKind {
    Source,
    Target,
}

/// Visual specification for [`mod_port_badge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PortBadgeSpec {
    pub kind: PortKind,
    pub highlight: PortHighlight,
    pub accent_slot: Option<u8>,
    pub connected_count: usize,
}

impl PortBadgeSpec {
    /// Creates a neutral port badge specification.
    #[must_use]
    pub const fn new(kind: PortKind, accent_slot: Option<u8>) -> Self {
        Self {
            kind,
            highlight: PortHighlight::Neutral,
            accent_slot,
            connected_count: 0,
        }
    }
}

/// Renders a borderless tonal modulation port badge with live compatibility highlighting.
#[must_use]
pub fn mod_port_badge(
    ui: &mut Ui,
    t: &Tokens,
    id: &str,
    label: &str,
    spec: PortBadgeSpec,
) -> (El, bool) {
    let clicked = activated(ui, id);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let focus = ui.focus_visible(id);
    let accent = route_accent(t, spec.accent_slot);
    let ink = t.tone(Tone::Ink);
    let dim = t.tone(Tone::Dim);
    let danger = t.tone(Tone::Danger);
    let base_fill = match spec.highlight {
        PortHighlight::SourceActive | PortHighlight::CompatibleSnapped => {
            t.tone(Tone::Raised).mix(accent, 0.22)
        }
        PortHighlight::Compatible => t.tone(Tone::Surface).mix(accent, 0.12),
        PortHighlight::Incompatible => t.tone(Tone::Surface).mix(danger, 0.08),
        PortHighlight::Neutral => t.tone(Tone::Surface),
    };
    let fill = base_fill
        .mix(t.tone(Tone::Raised), h * 0.45)
        .mix(t.tone(Tone::Well), p * 0.2);
    let text_color = match spec.highlight {
        PortHighlight::Incompatible => dim,
        PortHighlight::SourceActive | PortHighlight::CompatibleSnapped => ink,
        _ => dim.mix(ink, (0.45 + 0.55 * h).clamp(0.0, 1.0)),
    };
    let socket_color = match spec.highlight {
        PortHighlight::Incompatible => danger.with_alpha(0.45),
        PortHighlight::SourceActive | PortHighlight::CompatibleSnapped => accent,
        PortHighlight::Compatible => accent.with_alpha(0.72),
        PortHighlight::Neutral if spec.connected_count > 0 => accent,
        PortHighlight::Neutral => dim.with_alpha(0.55 + 0.35 * h),
    };
    let socket_side = t.size.dot * 1.9;
    let ring_active = matches!(
        spec.highlight,
        PortHighlight::SourceActive | PortHighlight::CompatibleSnapped
    );
    let key = CanvasKey::new(0x6d70_7274)
        .color(socket_color)
        .color(accent)
        .bool(ring_active)
        .bool(spec.connected_count > 0)
        .f32(h)
        .finish();
    let socket = canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let rad = r.w.min(r.h) * 0.5;
        let mut out = Vec::with_capacity(3);
        if ring_active {
            out.push(Draw::fill(disc(c, rad), solid(accent.with_alpha(0.22))));
            out.push(Draw::stroke(
                disc(c, (rad - 1.0).max(1.0)),
                solid(accent),
                stroke(1.5, true),
            ));
        } else {
            out.push(Draw::stroke(
                disc(c, (rad - 1.0).max(1.0)),
                solid(socket_color.with_alpha(0.65)),
                stroke(1.25, true),
            ));
        }
        let dot_r = if spec.connected_count > 0 || ring_active {
            rad * 0.42
        } else {
            rad * 0.28
        };
        out.push(Draw::fill(disc(c, dot_r), solid(socket_color)));
        out
    })
    .size(socket_side, socket_side)
    .fixed();

    let text_el = ink_text(t, label, Type::Label, Face::Body, text_color).lines(1);
    let mut children = Vec::with_capacity(2);
    match spec.kind {
        PortKind::Source => {
            children.push(text_el);
            children.push(socket);
        }
        PortKind::Target => {
            children.push(socket);
            children.push(text_el);
        }
    }
    let role = match spec.kind {
        PortKind::Source => "modulation source",
        PortKind::Target => "modulation target",
    };
    let mut el = row(children)
        .align(Align::Center)
        .gap(t.space.xs)
        .pad((t.space.s, t.space.xxs))
        .radius(t.radius.pill)
        .fill(fill)
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(format!("{label} {role}"), "button"))
        .focusable()
        .id(id);
    if focus {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    }
    (el, clicked)
}

/// Visual style for [`mod_depth_ring`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DepthRingSpec {
    /// Base normalized parameter position (`0.0..=1.0`).
    pub base_norm: f32,
    /// Modulation depth (`0.0..=1.0` unipolar, `-1.0..=1.0` bipolar).
    pub depth: f32,
    pub polarity: ModPolarity,
    /// Optional live instantaneous modulation value (`0.0..=1.0`).
    pub live_value: Option<f32>,
    pub bypassed: bool,
    pub auditioning: bool,
    pub accent_slot: Option<u8>,
    /// Diameter of the ring in logical pixels.
    pub diameter: f32,
    /// If `true`, draws a 270° knob-aligned sweep; otherwise a compact 360° badge ring.
    pub knob_aligned: bool,
}

impl DepthRingSpec {
    /// Creates a standard knob-aligned depth ring using `t.size.knob`.
    #[must_use]
    pub fn knob(t: &Tokens, base_norm: f32, depth: f32, polarity: ModPolarity) -> Self {
        Self {
            base_norm,
            depth,
            polarity,
            live_value: None,
            bypassed: false,
            auditioning: false,
            accent_slot: None,
            diameter: t.size.knob,
            knob_aligned: true,
        }
    }

    /// Creates a compact 360° badge ring sized to `diameter`.
    #[must_use]
    pub const fn badge(diameter: f32, depth: f32, polarity: ModPolarity) -> Self {
        Self {
            base_norm: 0.0,
            depth,
            polarity,
            live_value: None,
            bypassed: false,
            auditioning: false,
            accent_slot: None,
            diameter,
            knob_aligned: false,
        }
    }
}

/// Renders a radial/pie modulation depth indicator ring around a knob or target port.
#[must_use]
pub fn mod_depth_ring(ui: &Ui, t: &Tokens, id: &str, spec: DepthRingSpec) -> El {
    let accent = route_accent(t, spec.accent_slot);
    let track = t.tone(Tone::Hairline).with_alpha(0.55);
    let well = t.tone(Tone::Well);
    let focus = ui.focus_visible(id);
    let focus_c = focus.then(|| t.tone(t.chrome.focus_ring));
    let fw = t.chrome.focus_width;
    let dia = if spec.diameter.is_finite() {
        spec.diameter.max(8.0)
    } else {
        t.size.knob
    };
    let key = CanvasKey::new(0x6d64_7267)
        .f32(spec.base_norm)
        .f32(spec.depth)
        .bool(spec.polarity == ModPolarity::Bipolar)
        .opt_f32(spec.live_value)
        .bool(spec.bypassed)
        .bool(spec.auditioning)
        .bool(spec.knob_aligned)
        .f32(dia)
        .color(accent)
        .color(track)
        .color(well)
        .opt_color(focus_c)
        .f32(fw)
        .finish();
    canvas_keyed(key, move |r| {
        if r.w <= 0.0 || r.h <= 0.0 {
            return vec![];
        }
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let outer = r.w.min(r.h) * 0.5;
        let stroke_w = (outer * 0.16).clamp(1.75, 3.25);
        let ring_r = (outer - stroke_w * 0.5 - 1.0).max(2.0);
        let mut out = Vec::with_capacity(6);

        // Background track ring.
        let track_path = if spec.knob_aligned {
            let mut p = Path::new();
            p.arc(
                c,
                ring_r,
                0.75 * std::f32::consts::PI,
                1.5 * std::f32::consts::PI,
            );
            p
        } else {
            disc(c, ring_r)
        };
        out.push(Draw::stroke(
            track_path,
            solid(track),
            stroke(stroke_w, true),
        ));

        let arc_opt = if spec.knob_aligned {
            pie_arc_angles(spec.base_norm, spec.depth, spec.polarity)
        } else {
            ring_arc_angles(spec.depth, spec.polarity)
        };
        if let Some((start, sweep)) = arc_opt {
            let mut p = Path::new();
            p.arc(c, ring_r, start, sweep);
            let alpha = if spec.bypassed {
                0.35
            } else if spec.auditioning {
                1.0
            } else {
                0.85
            };
            let mut style = stroke(
                if spec.auditioning {
                    stroke_w * 1.2
                } else {
                    stroke_w
                },
                true,
            );
            if spec.bypassed {
                style.dash = vec![stroke_w * 1.5, stroke_w * 1.5];
            }
            out.push(Draw::stroke(p, solid(accent.with_alpha(alpha)), style));
        }

        if let Some(live) = spec.live_value
            && live.is_finite()
        {
            let live_norm = live.clamp(0.0, 1.0);
            let angle = if spec.knob_aligned {
                0.75 * std::f32::consts::PI + 1.5 * std::f32::consts::PI * live_norm
            } else {
                -FRAC_PI_2 + std::f32::consts::TAU * live_norm
            };
            let dot_pt = Point::new(c.x + ring_r * angle.cos(), c.y + ring_r * angle.sin());
            out.push(Draw::fill(disc(dot_pt, stroke_w * 0.85), solid(well)));
            out.push(Draw::fill(disc(dot_pt, stroke_w * 0.58), solid(accent)));
        }

        if spec.polarity == ModPolarity::Bipolar {
            // Neutral 12 o'clock origin tick on both 270° knob sweeps and 360° badge rings.
            let tick_angle = -FRAC_PI_2;
            let inner = (ring_r - stroke_w * 0.9).max(0.0);
            let outer_pt = ring_r + stroke_w * 0.7;
            let mut tick = Path::new();
            tick.move_to(Point::new(
                c.x + inner * tick_angle.cos(),
                c.y + inner * tick_angle.sin(),
            ));
            tick.line_to(Point::new(
                c.x + outer_pt * tick_angle.cos(),
                c.y + outer_pt * tick_angle.sin(),
            ));
            out.push(Draw::stroke(
                tick,
                solid(well),
                stroke(stroke_w * 0.9, false),
            ));
        }

        if let Some(fc) = focus_c {
            out.push(Draw::stroke(
                disc(c, (outer - fw * 0.5).max(0.0)),
                solid(fc),
                stroke(fw, false),
            ));
        }
        out
    })
    .size(dia, dia)
    .fixed()
    .id(id)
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

/// User actions emitted by [`mod_inspector_row`] and [`mod_inspector`].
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
        .cursor(Cursor::Pointer)
        .a11y(A11y::new(a11y_name, "button"))
        .focusable()
        .id(id);
    if focus {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    }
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

    let title = spec
        .caption
        .clone()
        .unwrap_or_else(|| format!("{} → {}", spec.source_label, spec.target_label));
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
    .cursor(Cursor::Pointer)
    .a11y(A11y::new("Modulation route", "listitem"))
    .focusable()
    .id(&row_id);
    if ui.focus_visible(&row_id) {
        el = el.stroke(t.tone(t.chrome.focus_ring), t.chrome.focus_width);
    }
    (el, actions)
}

/// Renders a vertical stack of borderless tonal route-inspector rows.
#[must_use]
pub fn mod_inspector(
    ui: &mut Ui,
    t: &Tokens,
    rows: &[RouteInspectorRow],
) -> (El, Vec<ModInspectorAction>) {
    let mut actions = Vec::new();
    let mut children = Vec::with_capacity(rows.len());
    for item in rows {
        let (el, row_actions) = mod_inspector_row(ui, t, item);
        children.push(el);
        actions.extend(row_actions);
    }
    let container = col(children).gap(t.space.xxs);
    (container, actions)
}
