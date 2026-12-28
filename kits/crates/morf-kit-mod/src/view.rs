//! Modulation cables, depth badges, source/drop routing controls, and route inspector rows.

use morf::geometry::{Point, Rect};
use morf::prelude::{
    A11y, Align, Button, Color, El, IntoEl, Justify, Key, Len, block, row, spacer, stack,
};
use morf::raw::{CanvasKey, Draw, MemoToken, Path, canvas_keyed};
use morf::{Id, Ui};
use morf_kit::behavior::{
    Carry, Cx, Dismiss, DismissCause, DragValue, Edit, Landing, carried, landed, lift,
};
use morf_kit::paint::{disc, solid, stroke};
use morf_kit::{Face, Tokens, Tone, Type, activated, focus_line, hover, ink_text, press};

use crate::geometry::{cable_curve, ring_arc_angles};
use crate::model::{ModMode, ModPolarity, ModRouteId, RouteInspectorRow, format_depth_percent};

/// Vertical drag travel (logical px) across the full depth range of [`mod_depth_badge`].
const BADGE_DRAG_THROW_PX: f32 = 120.0;
/// Threshold for treating a committed drag delta as a genuine value change.
const COMMIT_EPSILON: f64 = 1e-6;

/// Resolves a route's tokenized accent colour from an optional palette series slot.
fn route_accent(t: &Tokens, accent_slot: Option<u8>) -> Color {
    match accent_slot {
        Some(slot) => t.color.series(slot),
        None => t.tone(Tone::Accent),
    }
}

/// Maps signed modulation depth into normalized `0.0..=1.0` space for [`DragValue`].
fn depth_to_norm(depth: f32, polarity: ModPolarity) -> (f64, f64) {
    let clamped = polarity.clamp_depth(depth);
    match polarity {
        ModPolarity::Bipolar => (f64::from((clamped + 1.0) * 0.5), 0.5),
        ModPolarity::Unipolar => (f64::from(clamped), 0.0),
    }
}

/// Maps normalized `0.0..=1.0` [`DragValue`] output back into signed modulation depth.
fn norm_to_depth(norm: f64, polarity: ModPolarity) -> f32 {
    let n = if norm.is_finite() {
        norm.clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    match polarity {
        ModPolarity::Bipolar => (n * 2.0 - 1.0).clamp(-1.0, 1.0),
        ModPolarity::Unipolar => n.clamp(0.0, 1.0),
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

// ---------------------------------------------------------------------------
// Compact circular modulation depth pie badge
// ---------------------------------------------------------------------------

/// Configuration for [`mod_depth_badge`].
#[derive(Debug, Clone, PartialEq)]
pub struct ModDepthBadge<'a> {
    pub id: Id,
    /// Signed normalized depth (`-1.0..=1.0` for bipolar, `0.0..=1.0` for unipolar).
    pub depth: f32,
    pub polarity: ModPolarity,
    /// Palette series slot for the source colour tint; `None` uses `Tone::Accent`.
    pub tone_slot: Option<u8>,
    /// Optional hover tooltip describing the route and depth.
    pub tooltip: Option<&'a str>,
    /// Screen-reader accessible label.
    pub a11y_label: &'a str,
    /// Highlights the badge when its route is selected or inspected.
    pub selected: bool,
    /// Renders dimmed when `false` (bypassed or muted route).
    pub audible: bool,
}

impl<'a> ModDepthBadge<'a> {
    /// Creates a bipolar audible depth badge with default accessible label.
    #[must_use]
    pub fn new(id: impl Into<Id>, depth: f32) -> Self {
        Self {
            id: id.into(),
            depth,
            polarity: ModPolarity::Bipolar,
            tone_slot: None,
            tooltip: None,
            a11y_label: "Modulation depth",
            selected: false,
            audible: true,
        }
    }

    #[must_use]
    pub const fn polarity(mut self, polarity: ModPolarity) -> Self {
        self.polarity = polarity;
        self
    }

    #[must_use]
    pub const fn tone_slot(mut self, slot: Option<u8>) -> Self {
        self.tone_slot = slot;
        self
    }

    #[must_use]
    pub const fn tooltip(mut self, tip: Option<&'a str>) -> Self {
        self.tooltip = tip;
        self
    }

    #[must_use]
    pub const fn a11y_label(mut self, label: &'a str) -> Self {
        self.a11y_label = label;
        self
    }

    #[must_use]
    pub const fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    #[must_use]
    pub const fn audible(mut self, audible: bool) -> Self {
        self.audible = audible;
        self
    }
}

/// User action emitted by [`mod_depth_badge`].
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ModBadgeAction {
    #[default]
    None,
    /// Live depth while dragging vertically (or restored depth on Escape cancel).
    SetDepth(f32),
    /// Committed depth on drag release, double-click reset, Alt-click reset, wheel, or arrow key.
    CommitDepth(f32),
    /// Single primary click without dragging: inspect or select this route.
    Inspect,
    /// Secondary (right) click: remove or disconnect this route.
    Remove,
}

#[derive(Default)]
struct BadgeClickGuard {
    suppress_next_click: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum DepthDragOutcome {
    None,
    Set(f32),
    Commit(f32),
}

/// Shared depth-edit reducer for both [`mod_depth_badge`] and [`inline_depth_bar`].
/// Preserves a release-frame return to the starting depth as `Set` when `current_depth`
/// differs from the final value, so a no-op delta commit never strands the route at the
/// previous frame's preview depth while keeping idempotent resets (e.g. Alt-click at `0.0`)
/// silent.
fn reduce_depth_drag(
    edits: &[Edit<f64>],
    current_depth: f32,
    polarity: ModPolarity,
) -> DepthDragOutcome {
    let mut preview = None;
    let mut commit = None;
    let mut noop_commit = None;
    let mut cancel = None;
    for edit in edits {
        match *edit {
            Edit::Begin { .. } => {}
            Edit::Preview { value } => preview = Some(norm_to_depth(value, polarity)),
            Edit::Commit { before, after } => {
                let d = norm_to_depth(after, polarity);
                if (after - before).abs() > COMMIT_EPSILON {
                    commit = Some(d);
                } else if (d - current_depth).abs() > COMMIT_EPSILON as f32 {
                    noop_commit = Some(d);
                }
            }
            Edit::Cancel { restore } => cancel = Some(norm_to_depth(restore, polarity)),
        }
    }
    if let Some(d) = commit {
        DepthDragOutcome::Commit(d)
    } else if let Some(d) = cancel.or(noop_commit) {
        DepthDragOutcome::Set(d)
    } else if let Some(d) = preview {
        if (d - current_depth).abs() > COMMIT_EPSILON as f32 {
            DepthDragOutcome::Set(d)
        } else {
            DepthDragOutcome::None
        }
    } else {
        DepthDragOutcome::None
    }
}

/// Renders a compact circular modulation depth pie badge.
///
/// Supports vertical drag (`-1.0..=1.0` bipolar or `0.0..=1.0` unipolar), `Shift` fine drag,
/// double-click / `Alt`-click reset to zero, `Escape` cancel, right-click to remove, and single
/// click to inspect.
#[must_use]
pub fn mod_depth_badge(ui: &mut Ui, t: &Tokens, spec: &ModDepthBadge<'_>) -> (El, ModBadgeAction) {
    let id = spec.id;
    let right_clicked = ui.clicked_with(id, Button::Secondary);
    let primary_clicked = ui.clicked(id);
    let double_clicked = ui.double_click(id);
    let key_inspect = ui.focus_visible(id)
        && ui.keys().iter().any(|k| {
            matches!(k.key, Key::Enter | Key::Space) && !k.mods.ctrl && !k.mods.meta && !k.mods.alt
        });

    let (mut norm, default_norm) = depth_to_norm(spec.depth, spec.polarity);
    let drag = DragValue::vertical()
        .throw(BADGE_DRAG_THROW_PX)
        .default(default_norm);
    let drag_action = Cx::new(ui).run(id, &drag, &mut norm);

    let drag_outcome = reduce_depth_drag(&drag_action.out, spec.depth, spec.polarity);

    // Only pointer-press resets (double-click or Alt-click) have a trailing release click to
    // suppress; wheel and arrow keys never open a pointer press and must not poison future clicks.
    if ui.edit(id) == Some(morf::Edit::Begin) && (double_clicked || ui.mods().alt) {
        ui.local::<BadgeClickGuard>(id).suppress_next_click = true;
    }
    let is_active = ui.active(id);
    let suppressed = {
        let guard = ui.local::<BadgeClickGuard>(id);
        let was = primary_clicked && guard.suppress_next_click;
        if primary_clicked || !is_active {
            guard.suppress_next_click = false;
        }
        was
    };

    let action = if right_clicked {
        ModBadgeAction::Remove
    } else {
        match drag_outcome {
            DepthDragOutcome::Commit(d) => ModBadgeAction::CommitDepth(d),
            DepthDragOutcome::Set(d) => ModBadgeAction::SetDepth(d),
            DepthDragOutcome::None if (primary_clicked && !suppressed) || key_inspect => {
                ModBadgeAction::Inspect
            }
            DepthDragOutcome::None => ModBadgeAction::None,
        }
    };

    let display_depth = norm_to_depth(norm, spec.polarity);
    let accent = route_accent(t, spec.tone_slot);
    let well = t.tone(Tone::Well);
    let raised = t.tone(Tone::Raised);
    let ink = t.tone(Tone::Ink);
    let h = hover(ui, t, id);
    let open = drag_action.open;
    let selected = spec.selected;
    let audible = spec.audible;
    let polarity = spec.polarity;
    let stroke_hair = t.stroke.hairline;
    let stroke_reg = t.stroke.regular;
    let stroke_bold = t.stroke.bold;
    let side = (t.size.control * 0.75).round().max(t.size.dot * 2.5);

    let key = CanvasKey::new(0x6d64_6264)
        .f32(display_depth)
        .u64(match polarity {
            ModPolarity::Unipolar => 0,
            ModPolarity::Bipolar => 1,
        })
        .color(accent)
        .color(well)
        .color(raised)
        .color(ink)
        .f32(h)
        .bool(open)
        .bool(selected)
        .bool(audible)
        .f32(stroke_hair)
        .f32(stroke_reg)
        .f32(stroke_bold)
        .finish();

    let mut el = canvas_keyed(key, move |r| {
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        let radius = (r.w.min(r.h) * 0.5 - stroke_hair).max(1.0);
        let alpha = if audible { 1.0 } else { 0.38 };
        let bg = well.mix(raised, h * 0.45 + if open { 0.35 } else { 0.0 });
        let arc_w = if open || selected {
            stroke_bold
        } else {
            stroke_reg
        };
        let arc_r = (radius - arc_w * 0.5).max(0.5);

        let mut out = Vec::with_capacity(6);
        out.push(Draw::fill(disc(c, radius), solid(bg)));
        out.push(Draw::stroke(
            disc(c, arc_r),
            solid(ink.with_alpha((0.16 + h * 0.14) * alpha)),
            stroke(stroke_hair.max(1.0), false),
        ));

        if let Some((start, sweep)) = ring_arc_angles(display_depth, polarity) {
            let mut wedge = Path::new();
            wedge.wedge(c, arc_r, start, sweep);
            out.push(Draw::fill(wedge, solid(accent.with_alpha(0.26 * alpha))));

            let mut arc = Path::new();
            arc.arc(c, arc_r, start, sweep);
            out.push(Draw::stroke(
                arc,
                solid(accent.with_alpha(0.95 * alpha)),
                stroke(arc_w, true),
            ));
        }

        let dot_color = if display_depth.abs() > 1e-4 {
            accent.with_alpha(0.9 * alpha)
        } else {
            ink.with_alpha(0.35 * alpha)
        };
        out.push(Draw::fill(
            disc(c, (radius * 0.22).max(1.2)),
            solid(dot_color),
        ));

        if selected || open || h > 0.01 {
            let ring_alpha = if selected || open { 0.9 } else { h * 0.55 };
            out.push(Draw::stroke(
                disc(c, radius),
                solid(accent.with_alpha(ring_alpha)),
                stroke(stroke_hair.max(1.0), false),
            ));
        }
        out
    })
    .size(side, side)
    .fixed()
    .radius(t.radius.pill)
    .control(A11y::new(spec.a11y_label, "slider"))
    .id(id);

    if let Some(tip) = spec.tooltip {
        el = el.tip(tip);
    }
    el = focus_line(t, el, ui.focus_visible(id));
    (el, action)
}

// ---------------------------------------------------------------------------
// Source pill + drop target (drag-and-drop AND click-to-arm + Escape cancel)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct ArmedEntry<S> {
    source: S,
    tone_slot: Option<u8>,
    pill_id: Id,
}

struct ModRoutingState<S> {
    token: Option<MemoToken>,
    armed: Option<ArmedEntry<S>>,
    drag_tone: Option<(S, Option<u8>)>,
    frame_landing: Option<Landing<S>>,
    frame_cancelled_armed: Option<S>,
    prev_primary: bool,
    prev_source_ids: Vec<Id>,
    prev_target_ids: Vec<Id>,
    cur_source_ids: Vec<Id>,
    cur_target_ids: Vec<Id>,
}

impl<S> Default for ModRoutingState<S> {
    fn default() -> Self {
        Self {
            token: None,
            armed: None,
            drag_tone: None,
            frame_landing: None,
            frame_cancelled_armed: None,
            prev_primary: false,
            prev_source_ids: Vec::new(),
            prev_target_ids: Vec::new(),
            cur_source_ids: Vec::new(),
            cur_target_ids: Vec::new(),
        }
    }
}

fn pointer_in_rect(ui: &Ui, id: Id) -> bool {
    let (Some(ptr), Some(r)) = (ui.last_pointer(), ui.rect(id)) else {
        return false;
    };
    ptr.x >= r.x && ptr.x <= r.x + r.w && ptr.y >= r.y && ptr.y <= r.y + r.h
}

/// Synchronizes drag-and-drop landing, router-ordered `Escape` dismissal, and empty-canvas click
/// cancellation once per frame, independent of build order between [`mod_source_pill`] and
/// [`mod_drop_target`].
fn poll_mod_routing_frame<S: Clone + PartialEq + Send + 'static>(ui: &mut Ui) {
    let token = ui.memo_token();
    if ui.local::<ModRoutingState<S>>(Id::default()).token == Some(token) {
        return;
    }

    let now_primary = ui.last_buttons().primary;
    let in_flight = carried::<S>(ui).is_some();
    let landing = if in_flight { None } else { landed::<S>(ui) };

    let (fresh_press, prev_sources, prev_targets, armed_snapshot) = {
        let st = ui.local::<ModRoutingState<S>>(Id::default());
        st.token = Some(token);
        std::mem::swap(&mut st.prev_source_ids, &mut st.cur_source_ids);
        st.cur_source_ids.clear();
        std::mem::swap(&mut st.prev_target_ids, &mut st.cur_target_ids);
        st.cur_target_ids.clear();

        let fresh_press = now_primary && !st.prev_primary;
        st.prev_primary = now_primary;
        st.frame_landing = landing;
        st.frame_cancelled_armed = None;
        if !in_flight && st.frame_landing.is_some() {
            st.drag_tone = None;
        }
        (
            fresh_press,
            st.prev_source_ids.clone(),
            st.prev_target_ids.clone(),
            st.armed.clone(),
        )
    };

    if in_flight {
        if let Some(prev) = ui.local::<ModRoutingState<S>>(Id::default()).armed.take() {
            let mut open = false;
            let _ = Cx::new(ui).dismiss(prev.pill_id, &[], &Dismiss::modal(), &mut open);
        }
        return;
    }

    let Some(armed) = armed_snapshot else {
        return;
    };

    // Route Escape through MORF's Dismiss layer stack so an open gesture or topmost modal/popup
    // receives Escape first without cascading into the armed modulation source.
    let mut open = true;
    let dismissed = Cx::new(ui).dismiss(armed.pill_id, &[], &Dismiss::modal(), &mut open);
    if dismissed == Some(DismissCause::Escape) {
        let st = ui.local::<ModRoutingState<S>>(Id::default());
        st.armed = None;
        st.frame_cancelled_armed = Some(armed.source);
        ui.request_frame();
        return;
    }

    // Disarm when pressing empty canvas or any unrelated surface, while preserving armed state on
    // registered source pills (handled on release) and drop targets (so clicking an incompatible
    // target rejects without disarming).
    if fresh_press {
        let hovered = ui.hovered_id();
        let on_source = prev_sources
            .iter()
            .any(|&sid| hovered == Some(sid) || ui.hovered_within(sid) || pointer_in_rect(ui, sid));
        let on_target = prev_targets.iter().any(|&tid| {
            hovered == Some(tid)
                || hovered == Some(tid.join("mod-arm-hit"))
                || ui.hovered_within(tid)
                || pointer_in_rect(ui, tid)
        });
        if !on_source && !on_target {
            let mut close = false;
            let _ = Cx::new(ui).dismiss(armed.pill_id, &[], &Dismiss::modal(), &mut close);
            let st = ui.local::<ModRoutingState<S>>(Id::default());
            st.armed = None;
            st.frame_cancelled_armed = Some(armed.source);
            ui.request_frame();
        }
    }
}

/// Returns the currently active modulation source for type `S`, whether carried by a pointer drag
/// or click-armed via [`mod_source_pill`].
#[must_use]
pub fn active_mod_source<S: Clone + PartialEq + Send + 'static>(ui: &mut Ui) -> Option<S> {
    poll_mod_routing_frame::<S>(ui);
    if let Some(carry) = carried::<S>(ui) {
        return Some(carry.item.clone());
    }
    ui.local::<ModRoutingState<S>>(Id::default())
        .armed
        .as_ref()
        .map(|entry| entry.source.clone())
}

/// Clears any click-armed modulation source for type `S`.
pub fn clear_armed_mod_source<S: Clone + PartialEq + Send + 'static>(ui: &mut Ui) {
    if let Some(prev) = ui.local::<ModRoutingState<S>>(Id::default()).armed.take() {
        let mut open = false;
        let _ = Cx::new(ui).dismiss(prev.pill_id, &[], &Dismiss::modal(), &mut open);
    }
}

/// Configuration for [`mod_source_pill`].
#[derive(Debug, Clone, PartialEq)]
pub struct ModSourcePill<'a> {
    pub id: Id,
    pub label: &'a str,
    /// Palette series slot for this source's colour tint; `None` uses `Tone::Accent`.
    pub tone_slot: Option<u8>,
    /// Optional active route count badge shown when non-zero.
    pub route_count: usize,
    /// Optional hover tooltip.
    pub tooltip: Option<&'a str>,
}

impl<'a> ModSourcePill<'a> {
    /// Creates a source pill with no count badge or tooltip.
    #[must_use]
    pub fn new(id: impl Into<Id>, label: &'a str) -> Self {
        Self {
            id: id.into(),
            label,
            tone_slot: None,
            route_count: 0,
            tooltip: None,
        }
    }

    #[must_use]
    pub const fn tone_slot(mut self, slot: Option<u8>) -> Self {
        self.tone_slot = slot;
        self
    }

    #[must_use]
    pub const fn route_count(mut self, count: usize) -> Self {
        self.route_count = count;
        self
    }

    #[must_use]
    pub const fn tooltip(mut self, tip: Option<&'a str>) -> Self {
        self.tooltip = tip;
        self
    }
}

/// Lifecycle action emitted by [`mod_source_pill`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ModSourceAction {
    #[default]
    None,
    /// Clicked to arm this source for click-to-connect routing.
    Armed,
    /// Clicked while already armed, disarming it.
    Disarmed,
    /// Dragged past threshold and lifted into flight.
    DragStarted,
    /// Active drag or click-to-arm for this source was cancelled (e.g. via `Escape`).
    Cancelled,
}

/// Renders a modulation source pill supporting both drag-and-drop (via `morf_kit::behavior::drag_drop`)
/// and click-to-arm routing (cancelled with `Escape` or clicking again).
#[must_use]
pub fn mod_source_pill<S: Clone + PartialEq + Send + 'static>(
    ui: &mut Ui,
    t: &Tokens,
    spec: &ModSourcePill<'_>,
    source: S,
) -> (El, ModSourceAction) {
    poll_mod_routing_frame::<S>(ui);
    let id = spec.id;
    {
        let st = ui.local::<ModRoutingState<S>>(Id::default());
        if !st.cur_source_ids.contains(&id) {
            st.cur_source_ids.push(id);
        }
    }

    let lifted = lift(ui, id, source.clone());
    let clicked = activated(ui, id);

    let action = if lifted {
        let prev_armed_pill = {
            let st = ui.local::<ModRoutingState<S>>(Id::default());
            st.drag_tone = Some((source.clone(), spec.tone_slot));
            st.armed.take().map(|a| a.pill_id)
        };
        if let Some(prev_pill) = prev_armed_pill {
            let mut open = false;
            let _ = Cx::new(ui).dismiss(prev_pill, &[], &Dismiss::modal(), &mut open);
        }
        ui.request_frame();
        ModSourceAction::DragStarted
    } else if clicked
        && carried::<S>(ui).is_none()
        && ui
            .local::<ModRoutingState<S>>(Id::default())
            .frame_landing
            .is_none()
    {
        let (act, prev_pill, new_pill) = {
            let st = ui.local::<ModRoutingState<S>>(Id::default());
            let prev = st.armed.as_ref().map(|a| (a.source == source, a.pill_id));
            match prev {
                Some((true, prev_id)) => {
                    st.armed = None;
                    (ModSourceAction::Disarmed, Some(prev_id), None)
                }
                Some((false, prev_id)) => {
                    st.armed = Some(ArmedEntry {
                        source: source.clone(),
                        tone_slot: spec.tone_slot,
                        pill_id: id,
                    });
                    (ModSourceAction::Armed, Some(prev_id), Some(id))
                }
                None => {
                    st.armed = Some(ArmedEntry {
                        source: source.clone(),
                        tone_slot: spec.tone_slot,
                        pill_id: id,
                    });
                    (ModSourceAction::Armed, None, Some(id))
                }
            }
        };
        if let Some(prev_id) = prev_pill {
            let mut open = false;
            let _ = Cx::new(ui).dismiss(prev_id, &[], &Dismiss::modal(), &mut open);
        }
        if let Some(next_id) = new_pill {
            let mut open = true;
            let _ = Cx::new(ui).dismiss(next_id, &[], &Dismiss::modal(), &mut open);
        }
        ui.request_frame();
        act
    } else {
        let st = ui.local::<ModRoutingState<S>>(Id::default());
        let drag_cancelled = matches!(
            &st.frame_landing,
            Some(Landing::Cancelled(carry)) if carry.item == source
        );
        let armed_cancelled = st.frame_cancelled_armed.as_ref() == Some(&source);
        if drag_cancelled || armed_cancelled {
            ModSourceAction::Cancelled
        } else {
            ModSourceAction::None
        }
    };

    let is_dragging = carried::<S>(ui).is_some_and(|c| c.item == source);
    let is_armed = ui
        .local::<ModRoutingState<S>>(Id::default())
        .armed
        .as_ref()
        .is_some_and(|entry| entry.source == source);
    let active = is_dragging || is_armed;

    let accent = route_accent(t, spec.tone_slot);
    let h = hover(ui, t, id);
    let p = press(ui, t, id);
    let base = if active {
        t.tone(Tone::Raised).mix(accent, 0.24)
    } else {
        t.tone(Tone::Surface)
    };
    let fill = base
        .mix(t.tone(Tone::Raised), h * 0.55)
        .mix(t.tone(Tone::Well), p * 0.2);
    let ink = if active {
        t.tone(Tone::Ink)
    } else {
        t.tone(Tone::Dim).mix(t.tone(Tone::Ink), 0.75 + h * 0.25)
    };

    let dot_side = t.size.dot;
    let dot_key = CanvasKey::new(0x6d73_7064)
        .color(accent)
        .bool(active)
        .finish();
    let dot_el = canvas_keyed(dot_key, move |r| {
        let c = Point::new(r.x + r.w * 0.5, r.y + r.h * 0.5);
        vec![Draw::fill(disc(c, r.w.min(r.h) * 0.45), solid(accent))]
    })
    .size(dot_side, dot_side)
    .fixed();

    let mut children = vec![
        dot_el,
        ink_text(t, spec.label, Type::Label, Face::Body, ink).lines(1),
    ];
    if spec.route_count > 0 {
        children.push(
            ink_text(
                t,
                spec.route_count.to_string(),
                Type::Caption,
                Face::Mono,
                accent,
            )
            .lines(1),
        );
    }

    let mut el = row(children)
        .align(Align::Center)
        .gap(t.space.xs)
        .pad((t.space.s, t.space.xs))
        .radius(t.radius.pill)
        .fill(fill)
        .control(A11y::new(spec.label, "button"))
        .id(id);
    if active {
        el = el.inset_shadow(0.0, 0.0, 0.0, t.stroke.bold, accent);
    }
    if let Some(tip) = spec.tooltip {
        el = el.tip(tip);
    }
    el = focus_line(t, el, ui.focus_visible(id));
    (el, action)
}

/// Result of wrapping a target control or pill in [`mod_drop_target`].
#[derive(Debug, Clone)]
pub struct ModDropTarget<S> {
    pub el: El,
    /// Modulation source connected on this frame via drag-and-drop or click-while-armed.
    pub connected: Option<S>,
    /// `true` while a compatible source is armed or being dragged.
    pub ready: bool,
    /// `true` while `ready` and the pointer hovers this target.
    pub hovered: bool,
}

impl<S> IntoEl for ModDropTarget<S> {
    fn into_el(self) -> El {
        self.el
    }
}

/// Wraps any target control or pill so it accepts modulation connections from [`mod_source_pill`]
/// via both drag-and-drop and click-to-arm routing.
///
/// Draws a tokenized drop-target highlight ring whenever a compatible source (`accepts(&source)`)
/// is armed or dragged, intensifying on hover.
#[must_use]
pub fn mod_drop_target<S: Clone + PartialEq + Send + 'static>(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    child: El,
    accepts: impl Fn(&S) -> bool,
) -> ModDropTarget<S> {
    poll_mod_routing_frame::<S>(ui);
    let target_id = id.into();
    let arm_hit_id = target_id.join("mod-arm-hit");
    {
        let st = ui.local::<ModRoutingState<S>>(Id::default());
        if !st.cur_target_ids.contains(&target_id) {
            st.cur_target_ids.push(target_id);
        }
    }

    // 1. Check drag-and-drop completion first (only consuming the drop when compatible).
    let mut connected = None;
    let dropped_compatible = matches!(
        &ui.local::<ModRoutingState<S>>(Id::default()).frame_landing,
        Some(Landing::Dropped(carry)) if accepts(&carry.item)
    );
    if dropped_compatible && let Some(carry) = ui.dropped_on::<Carry<S>>(target_id) {
        connected = Some(carry.item);
    }

    // 2. Check click-to-arm connection.
    let armed_candidate = ui.local::<ModRoutingState<S>>(Id::default()).armed.clone();
    if connected.is_none()
        && let Some(entry) = armed_candidate.as_ref()
        && accepts(&entry.source)
    {
        let hit = activated(ui, arm_hit_id) || activated(ui, target_id);
        if hit {
            let mut close = false;
            let _ = Cx::new(ui).dismiss(entry.pill_id, &[], &Dismiss::modal(), &mut close);
            ui.local::<ModRoutingState<S>>(Id::default()).armed = None;
            ui.request_frame();
            connected = Some(entry.source.clone());
        }
    }

    // 3. Determine active ready/hover visual state after any connection consumption.
    let carried_item = carried::<S>(ui).map(|c| c.item.clone());
    let (active_source, is_click_armed, tone_slot) = if let Some(item) = carried_item {
        let slot = ui
            .local::<ModRoutingState<S>>(Id::default())
            .drag_tone
            .as_ref()
            .filter(|(s, _)| *s == item)
            .and_then(|(_, slot)| *slot);
        (Some(item), false, slot)
    } else if let Some(entry) = ui.local::<ModRoutingState<S>>(Id::default()).armed.clone() {
        (Some(entry.source), true, entry.tone_slot)
    } else {
        (None, false, None)
    };

    let ready = active_source.as_ref().is_some_and(&accepts);
    let hovered =
        ready && (ui.hovered(target_id) || ui.hovered(arm_hit_id) || ui.hovered_within(target_id));

    let mut layers = vec![child];
    if ready {
        let accent = route_accent(t, tone_slot);
        let (ring_w, ring_alpha, wash_alpha) = if hovered {
            (t.stroke.bold, 0.95, 0.14)
        } else {
            (t.stroke.regular, 0.55, 0.05)
        };
        let ring = block(0.0, 0.0)
            .full()
            .radius(t.radius.control)
            .fill(accent.with_alpha(wash_alpha))
            .inset_shadow(0.0, 0.0, 0.0, ring_w, accent.with_alpha(ring_alpha))
            .pass_through();
        layers.push(ring);

        if is_click_armed {
            // Catch clicks anywhere on the wrapped control while armed so clicking a knob or
            // slider connects the armed source instead of nudging the parameter.
            let catcher = block(0.0, 0.0)
                .full()
                .radius(t.radius.control)
                .control(A11y::new("Connect armed modulation source", "button"))
                .id(arm_hit_id);
            layers.push(catcher);
        }
    }

    let el = stack(layers).id(target_id);
    ModDropTarget {
        el,
        connected,
        ready,
        hovered,
    }
}

// ---------------------------------------------------------------------------
// Route inspector row (backwards-compatible + opt-in inline depth bar & Invert)
// ---------------------------------------------------------------------------

/// User actions emitted by [`mod_inspector_row`], [`mod_inspector_row_with`], and
/// [`mod_inspector_row_interactive`].
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum ModInspectorAction {
    Select(ModRouteId),
    TogglePolarity(ModRouteId),
    ToggleMode(ModRouteId),
    EditRemap(ModRouteId),
    ToggleSolo(ModRouteId),
    ToggleBypass(ModRouteId),
    Delete(ModRouteId),
    /// Live preview depth emitted while dragging the inline depth bar (or on Escape cancel).
    SetDepth(ModRouteId, f32),
    /// Committed depth emitted on release, double-click/Alt-click reset, wheel, or arrow key.
    CommitDepth(ModRouteId, f32),
    /// Emitted when the inline `INV` chip is clicked to invert route depth.
    Invert(ModRouteId),
}

/// Optional feature configuration for [`mod_inspector_row_with`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ModInspectorRowConfig {
    /// Replaces the static depth readout with an inline horizontal draggable depth bar.
    pub inline_depth_bar: bool,
    /// Shows an inline `INV` chip emitting [`ModInspectorAction::Invert`].
    pub show_invert: bool,
    /// Shows the `MAP` remap chip.
    pub show_remap: bool,
    /// Shows the `S` solo chip.
    pub show_solo: bool,
}

impl ModInspectorRowConfig {
    /// Compact read-only-depth configuration matching [`mod_inspector_row`].
    #[must_use]
    pub const fn compact() -> Self {
        Self {
            inline_depth_bar: false,
            show_invert: false,
            show_remap: true,
            show_solo: true,
        }
    }

    /// Interactive configuration with an inline draggable depth bar and `INV` chip.
    #[must_use]
    pub const fn interactive() -> Self {
        Self {
            inline_depth_bar: true,
            show_invert: true,
            show_remap: true,
            show_solo: true,
        }
    }
}

impl Default for ModInspectorRowConfig {
    fn default() -> Self {
        Self::compact()
    }
}

fn inspector_chip(
    ui: &mut Ui,
    t: &Tokens,
    id: impl Into<Id>,
    label: &str,
    a11y_name: &str,
    active: bool,
    active_tone: Color,
) -> (El, bool) {
    let id = id.into();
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
    el = focus_line(t, el, focus);
    (el, clicked)
}

fn inline_depth_bar(
    ui: &mut Ui,
    t: &Tokens,
    id: Id,
    spec: &RouteInspectorRow,
    accent: Color,
    actions: &mut Vec<ModInspectorAction>,
) -> El {
    let (mut norm, default_norm) = depth_to_norm(spec.depth, spec.polarity);
    let drag = DragValue::horizontal().default(default_norm);
    let drag_action = Cx::new(ui).run(id, &drag, &mut norm);

    let changed = match reduce_depth_drag(&drag_action.out, spec.depth, spec.polarity) {
        DepthDragOutcome::Commit(d) => {
            actions.push(ModInspectorAction::CommitDepth(spec.id, d));
            true
        }
        DepthDragOutcome::Set(d) => {
            actions.push(ModInspectorAction::SetDepth(spec.id, d));
            true
        }
        DepthDragOutcome::None => false,
    };

    let display_depth = norm_to_depth(norm, spec.polarity);
    let h = hover(ui, t, id);
    let open = drag_action.open;
    let well = t.tone(Tone::Well);
    let raised = t.tone(Tone::Raised);
    let ink = t.tone(Tone::Ink);
    let audible = spec.audible;
    let bipolar = spec.polarity == ModPolarity::Bipolar;
    let stroke_hair = t.stroke.hairline;
    let stroke_reg = t.stroke.regular;

    let key = CanvasKey::new(0x6d69_6462)
        .f32(display_depth)
        .bool(bipolar)
        .bool(audible)
        .bool(open)
        .f32(h)
        .color(accent)
        .color(well)
        .color(raised)
        .color(ink)
        .f32(stroke_hair)
        .f32(stroke_reg)
        .finish();

    let bar_h = t.size.line + t.space.xs;
    let bar_canvas = canvas_keyed(key, move |r| {
        let mut out = Vec::with_capacity(4);
        let bg = well.mix(raised, h * 0.35 + if open { 0.25 } else { 0.0 });
        let mut bg_path = Path::new();
        bg_path.rect(Rect::new(r.x, r.y, r.w, r.h));
        out.push(Draw::fill(bg_path, solid(bg)));

        let alpha = if audible { 1.0 } else { 0.35 };
        let (x0, x1, edge_x) = if bipolar {
            let mid = r.x + r.w * 0.5;
            let pos = r.x + r.w * ((display_depth + 1.0) * 0.5);
            (mid.min(pos), mid.max(pos), pos)
        } else {
            let pos = r.x + r.w * display_depth.clamp(0.0, 1.0);
            (r.x, pos, pos)
        };

        if (x1 - x0) > 0.5 {
            let mut fill_path = Path::new();
            fill_path.rect(Rect::new(x0, r.y, x1 - x0, r.h));
            out.push(Draw::fill(
                fill_path,
                solid(accent.with_alpha(0.34 * alpha)),
            ));

            let mut cap = Path::new();
            cap.move_to(Point::new(edge_x, r.y));
            cap.line_to(Point::new(edge_x, r.y + r.h));
            out.push(Draw::stroke(
                cap,
                solid(accent.with_alpha(0.95 * alpha)),
                stroke(stroke_reg.max(1.5), false),
            ));
        }

        if bipolar {
            let mid = r.x + r.w * 0.5;
            let mut center_tick = Path::new();
            center_tick.move_to(Point::new(mid, r.y));
            center_tick.line_to(Point::new(mid, r.y + r.h));
            out.push(Draw::stroke(
                center_tick,
                solid(ink.with_alpha(0.22)),
                stroke(stroke_hair.max(1.0), false),
            ));
        }
        out
    })
    .full()
    .pass_through();

    let readout = if open || changed {
        format_depth_percent(display_depth, spec.polarity)
    } else {
        spec.depth_text.clone()
    };
    let text_el = row([ink_text(
        t,
        readout,
        Type::Caption,
        Face::Mono,
        if audible { ink } else { t.tone(Tone::Dim) },
    )
    .lines(1)])
    .full()
    .align(Align::Center)
    .justify(Justify::Center)
    .pass_through();

    let el = stack([bar_canvas, text_el])
        .min_w(t.size.control * 2.5)
        .h(bar_h)
        .grow(1.0)
        .radius(t.radius.control)
        .clip()
        .control(A11y::new("Modulation route depth", "slider"))
        .id(id);
    focus_line(t, el, ui.focus_visible(id))
}

/// Renders one borderless tonal route-inspector row with compact static depth readout.
#[must_use]
pub fn mod_inspector_row(
    ui: &mut Ui,
    t: &Tokens,
    spec: &RouteInspectorRow,
) -> (El, Vec<ModInspectorAction>) {
    mod_inspector_row_with(ui, t, spec, ModInspectorRowConfig::compact())
}

/// Renders one borderless tonal route-inspector row with an inline draggable depth bar and
/// `INV` chip.
#[must_use]
pub fn mod_inspector_row_interactive(
    ui: &mut Ui,
    t: &Tokens,
    spec: &RouteInspectorRow,
) -> (El, Vec<ModInspectorAction>) {
    mod_inspector_row_with(ui, t, spec, ModInspectorRowConfig::interactive())
}

/// Renders one borderless tonal route-inspector row using explicit [`ModInspectorRowConfig`]
/// feature toggles.
#[must_use]
pub fn mod_inspector_row_with(
    ui: &mut Ui,
    t: &Tokens,
    spec: &RouteInspectorRow,
    config: ModInspectorRowConfig,
) -> (El, Vec<ModInspectorAction>) {
    let mut actions = Vec::new();
    let row_id = Id::from(format!("mod-route-{}", spec.id.0));
    let depth_id = row_id.join("depth");
    let inv_id = row_id.join("inv");
    let pol_id = format!("mod-route-{}-pol", spec.id.0);
    let mode_id = format!("mod-route-{}-mode", spec.id.0);
    let remap_id = format!("mod-route-{}-remap", spec.id.0);
    let solo_id = format!("mod-route-{}-solo", spec.id.0);
    let byp_id = format!("mod-route-{}-byp", spec.id.0);
    let del_id = format!("mod-route-{}-del", spec.id.0);

    let clicked = activated(ui, row_id);
    if clicked {
        actions.push(ModInspectorAction::Select(spec.id));
    }
    let h = hover(ui, t, row_id);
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
    let label_el = ink_text(t, title, Type::Label, Face::Body, ink)
        .lines(1)
        .min_w(0.0)
        .shrink(1.0)
        .clip();

    let mut children = Vec::with_capacity(11);
    children.push(dot_el);
    children.push(label_el);

    if config.inline_depth_bar {
        children.push(inline_depth_bar(
            ui,
            t,
            depth_id,
            spec,
            accent,
            &mut actions,
        ));
    } else {
        children.push(spacer());
        children.push(
            ink_text(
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
            .lines(1),
        );
    }

    if config.show_invert {
        let (inv_el, inv_hit) = inspector_chip(
            ui,
            t,
            inv_id,
            "INV",
            "Invert modulation depth",
            spec.depth < 0.0,
            accent,
        );
        if inv_hit {
            actions.push(ModInspectorAction::Invert(spec.id));
        }
        children.push(inv_el);
    }

    let (pol_el, pol_hit) = inspector_chip(
        ui,
        t,
        pol_id,
        spec.polarity.short_label(),
        "Toggle modulation polarity",
        spec.polarity == ModPolarity::Bipolar,
        accent,
    );
    if pol_hit {
        actions.push(ModInspectorAction::TogglePolarity(spec.id));
    }
    children.push(pol_el);

    let (mode_el, mode_hit) = inspector_chip(
        ui,
        t,
        mode_id,
        spec.mode.short_label(),
        "Toggle additive or multiplicative mode",
        spec.mode == ModMode::Multiply,
        accent,
    );
    if mode_hit {
        actions.push(ModInspectorAction::ToggleMode(spec.id));
    }
    children.push(mode_el);

    if config.show_remap {
        let (remap_el, remap_hit) = inspector_chip(
            ui,
            t,
            remap_id,
            "MAP",
            "Edit route remap curve",
            spec.has_remap,
            accent,
        );
        if remap_hit {
            actions.push(ModInspectorAction::EditRemap(spec.id));
        }
        children.push(remap_el);
    }

    if config.show_solo {
        let (solo_el, solo_hit) = inspector_chip(
            ui,
            t,
            solo_id,
            "S",
            "Solo route",
            spec.solo,
            t.tone(Tone::Warning),
        );
        if solo_hit {
            actions.push(ModInspectorAction::ToggleSolo(spec.id));
        }
        children.push(solo_el);
    }

    let (byp_el, byp_hit) = inspector_chip(
        ui,
        t,
        byp_id,
        "B",
        "Bypass route",
        spec.bypassed,
        t.tone(Tone::Dim),
    );
    if byp_hit {
        actions.push(ModInspectorAction::ToggleBypass(spec.id));
    }
    children.push(byp_el);

    let (del_el, del_hit) = inspector_chip(
        ui,
        t,
        del_id,
        "×",
        "Delete route",
        false,
        t.tone(Tone::Danger),
    );
    if del_hit {
        actions.push(ModInspectorAction::Delete(spec.id));
    }
    children.push(del_el);

    let mut el = row(children)
        .align(Align::Center)
        .gap(t.space.xs)
        .pad((t.space.s, t.space.xs))
        .radius(t.radius.control)
        .fill(fill)
        .control(A11y::new("Modulation route", "listitem"))
        .id(row_id);
    el = focus_line(t, el, ui.focus_visible(row_id));
    (el, actions)
}
