#![forbid(unsafe_code)]
//! On-demand extraction of the solved nested UI surface hierarchy from the retained [`SlotTree`].

use morf_core::Rect;
use morf_geometry::Point;
use morf_geometry::vector::{Border, Paint};
use morf_theme::{Color, Plane, PlaneRole};

use crate::dsl::{A11yRole, El, TextStr};
use crate::renderer::intersect_core;
use crate::slot_tree::{
    EmitShift, SF_CLIP, SF_DISABLED, SF_FOCUSABLE, SF_IN_OVERLAY, SF_OVERLAY_ROOT, SF_SURFACE,
    Slot, SlotId, SlotTree, TAG_BLOCK, TAG_CANVAS, TAG_COL, TAG_FITS, TAG_GRID, TAG_ICON,
    TAG_IMAGE, TAG_ROW, TAG_SPACER, TAG_STACK, TAG_TEXT, el_kind_tag,
};

/// One resolved surface or container node in the live retained UI hierarchy, returned in
/// preorder by [`crate::Ui::surface_tree`].
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceNode {
    /// Index of this node's parent in the returned preorder `Vec`, or `None` for the root.
    pub parent: Option<usize>,
    /// Stable element identifier if this node has an explicit non-empty [`crate::Id`].
    pub id: Option<String>,
    /// Resolved logical bounding rectangle `[x, y, w, h]`, clipped to active ancestor clip bounds.
    pub rect: [f32; 4],
    /// Semantic surface kind (`"panel"`, `"stack"`, `"row"`, `"col"`, `"grid"`, `"block"`,
    /// `"fits"`, `"control"`, `"text"`, `"icon"`, `"image"`, `"canvas"`, `"spacer"`).
    pub kind: &'static str,
    /// Accessible name (`A11y::name`) if non-empty, else rendered text/icon content.
    pub label: Option<String>,
    /// Accessible ARIA role (e.g. `"button"`, `"slider"`, `"switch"`) if present.
    pub role: Option<String>,
    /// Resolved corner radii `[tl, tr, br, bl]` in logical pixels (zeroed on clipped edges).
    pub radii: [f32; 4],
    /// Accessible value (`A11y::value`, e.g. `"-6.0 dB"`, `"on"`) if present.
    pub value: Option<String>,
    /// Active ancestor clip rectangle `[x, y, w, h]` constraining this node, if any.
    pub clip_rect: Option<[f32; 4]>,
    /// Whether this node clips its descendants to its own bounds (`El::clip` / `El::scroll`).
    pub clips_children: bool,
    /// Resolved tonal plane (`Well`, `Page`, `Panel`, `Raised`, `Overlay`).
    pub plane: Plane,
    /// Whether this node sits inside an overlay stacking context.
    pub overlay: bool,
    /// Resolved solid fill color in linear RGBA (`[r, g, b, a]`), or text color for text nodes.
    pub fill: Option<[f32; 4]>,
    /// Resolved border/stroke color in linear RGBA (`[r, g, b, a]`), if any.
    pub stroke: Option<[f32; 4]>,
    /// Resolved border/stroke width in logical pixels (`0.0` when absent).
    pub stroke_width: f32,
    /// Effective opacity (`0.0..=1.0`), folded top-down from ancestors.
    pub opacity: f32,
    /// Whether this node is an interactive focusable or accessible control.
    pub interactive: bool,
    /// Whether this node (or an ancestor) is disabled.
    pub disabled: bool,
    /// Stable generational retained slot handle (tracks both named and anonymous nodes across frames).
    pub slot: SlotId,
    /// This node's commands, children included, in the frame's [`crate::ResolvedScene::commands`].
    /// Every node's range lies inside its parent's, except an overlay's: those follow the root's
    /// range, each popup by itself.
    pub commands: Option<std::ops::Range<usize>>,
}

/// Scratch capture populated during `emit_slot_resolved` when feature `surface-tree` is enabled.
pub(crate) struct SurfaceCapture {
    fill: Option<[f32; 4]>,
    stroke: Option<[f32; 4]>,
    stroke_width: f32,
    has_surface: bool,
    text: Option<TextStr>,
}

impl SurfaceCapture {
    #[inline]
    pub(crate) fn new(el: &El) -> Self {
        let has_surface = el.plane != PlaneRole::Inherit
            || el.overlay
            || el.style.extra.as_deref().is_some_and(|e| {
                e.shader.is_some()
                    || e.backdrop_blur.is_some_and(|b| b > 0.0)
                    || e.backdrop_effects.as_ref().is_some_and(|c| !c.is_empty())
                    || e.shadows.as_ref().is_some_and(|s| !s.is_empty())
            });
        Self {
            fill: None,
            stroke: None,
            stroke_width: 0.0,
            has_surface,
            text: None,
        }
    }

    #[inline]
    pub(crate) fn record_color(&mut self, color: Color, marks_surface: bool) {
        self.fill = Some(color.to_linear_rgba().to_array());
        if marks_surface {
            self.has_surface = true;
        }
    }

    #[inline]
    pub(crate) fn record_fill(&mut self, fill: Option<&Paint>, rect: Rect) {
        if let Some(paint) = fill {
            self.fill = Some(paint_rgba(paint, rect));
            self.has_surface = true;
        }
    }

    #[inline]
    pub(crate) fn record_border(&mut self, border: Option<&Border>, rect: Rect) {
        if let Some(b) = border
            && b.width > 0.0
        {
            self.stroke = Some(paint_rgba(&b.paint, rect));
            self.stroke_width = b.width;
            self.has_surface = true;
        }
    }

    #[inline]
    pub(crate) fn record_text(&mut self, text: &TextStr, color: Color) {
        self.text = Some(text.clone());
        self.fill = Some(color.to_linear_rgba().to_array());
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_to_slot(
        self,
        slot: &mut Slot,
        el: &mut El,
        owned: bool,
        is_disabled: bool,
        is_overlay: bool,
        plane: Plane,
        radii: [f32; 4],
    ) {
        let mut flags = 0u8;
        if el.clip {
            flags |= SF_CLIP;
        }
        if el.overlay {
            flags |= SF_OVERLAY_ROOT;
        }
        if el.focusable {
            flags |= SF_FOCUSABLE;
        }
        if is_disabled {
            flags |= SF_DISABLED;
        }
        if self.has_surface {
            flags |= SF_SURFACE;
        }
        if is_overlay {
            flags |= SF_IN_OVERLAY;
        }

        let sf = &mut slot.surface;
        sf.kind_tag = el_kind_tag(&el.kind);
        sf.flags = flags;
        sf.plane = plane;
        sf.radii = radii;
        sf.fill = self.fill;
        sf.stroke = self.stroke;
        sf.stroke_width = self.stroke_width;
        sf.opacity = el
            .style
            .extra
            .as_deref()
            .and_then(|e| e.opacity)
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        if sf.text != self.text {
            sf.text = self.text;
        }
        if owned {
            sf.a11y = el.a11y.take();
        } else if sf.a11y.as_deref() != el.a11y.as_deref() {
            sf.a11y = el.a11y.clone();
        }
    }
}

#[inline]
fn paint_rgba(paint: &Paint, rect: Rect) -> [f32; 4] {
    match paint {
        Paint::Solid(rgba) => *rgba,
        Paint::Gradient(g) => g.sample(Point {
            x: rect.x + rect.w * 0.5,
            y: rect.y + rect.h * 0.5,
        }),
    }
}

#[inline]
const fn is_control_role(role: A11yRole) -> bool {
    matches!(
        role,
        A11yRole::Button
            | A11yRole::Checkbox
            | A11yRole::ComboBox
            | A11yRole::Link
            | A11yRole::MenuItem
            | A11yRole::MenuItemCheckbox
            | A11yRole::Option
            | A11yRole::Radio
            | A11yRole::Slider
            | A11yRole::SpinButton
            | A11yRole::Switch
            | A11yRole::Tab
            | A11yRole::TextBox
    )
}

#[inline]
const fn surface_kind(kind_tag: u8, interactive: bool, has_surface: bool) -> &'static str {
    match kind_tag {
        TAG_TEXT => "text",
        TAG_ICON => "icon",
        TAG_IMAGE => "image",
        TAG_CANVAS => "canvas",
        TAG_SPACER => "spacer",
        _ if interactive => "control",
        TAG_STACK => "stack",
        TAG_GRID => "grid",
        _ if has_surface => "panel",
        TAG_COL => "col",
        TAG_ROW => "row",
        TAG_FITS => "fits",
        TAG_BLOCK => "block",
        _ => "panel",
    }
}

pub(crate) fn collect_surface_tree(slots: &SlotTree) -> Vec<SurfaceNode> {
    let Some(root_id) = slots.root() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(slots.live_slots());
    collect_slot(slots, root_id, None, None, 1.0, &Span::default(), &mut out);
    out
}

/// Where a slot's commands may lie, and how far its ancestors have moved them since it was emitted.
#[derive(Clone, Default)]
struct Span {
    shift: EmitShift,
    inside: Option<std::ops::Range<usize>>,
    lost: bool,
}

fn collect_slot(
    slots: &SlotTree,
    slot_id: SlotId,
    parent: Option<usize>,
    clip_rect: Option<Rect>,
    parent_opacity: f32,
    span: &Span,
    out: &mut Vec<SurfaceNode>,
) {
    let Some(slot) = slots.get(slot_id) else {
        return;
    };
    if !slot.attached || slot.surface.kind_tag == 0 {
        return;
    }

    let sf = &slot.surface;
    let is_overlay_root = (sf.flags & SF_OVERLAY_ROOT) != 0;
    let eff_clip = if is_overlay_root { None } else { clip_rect };
    let raw = slot.layout.rect;
    let clipped = eff_clip.map_or(raw, |c| intersect_core(raw, c));
    let range = slot.emit.ranges.cmds(&span.shift);
    let in_overlay = (sf.flags & SF_IN_OVERLAY) != 0;
    let commands = if in_overlay {
        let at = |v: u32| slots.overlay_base + v as usize;
        slot.overlay_cmds.as_ref().map(|r| at(r.start)..at(r.end))
    } else {
        (!span.lost
            && span
                .inside
                .as_ref()
                .is_none_or(|p| range.start >= p.start && range.end <= p.end))
        .then_some(range)
    };
    let mut shift = span.shift;
    shift.add_assign(slot.child_shift);
    let child_span = Span {
        shift,
        lost: !in_overlay && commands.is_none(),
        inside: commands.clone().filter(|_| !in_overlay),
    };
    let clipped_out = eff_clip.is_some() && (clipped.w <= 0.0 || clipped.h <= 0.0);
    let eff_opacity = (parent_opacity * sf.opacity).clamp(0.0, 1.0);

    if clipped_out {
        if sf.flags & SF_CLIP == 0 {
            // An overflowing child can still intersect the inherited clip.
            visit_children(slots, slot, parent, eff_clip, eff_opacity, &child_span, out);
        } else if slot.has_overlay_descendant {
            let empty_clip = Some(Rect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            });
            visit_children(
                slots,
                slot,
                parent,
                empty_clip,
                eff_opacity,
                &child_span,
                out,
            );
        }
        return;
    }

    let id = slot
        .el_id
        .filter(|id| id.is_named())
        .map(|id| id.as_str().to_owned());
    let has_a11y = sf.a11y.is_some();
    let has_surface = (sf.flags & SF_SURFACE) != 0;
    let has_children = if slot.is_fits {
        slot.layout
            .fits_chosen
            .and_then(|idx| slot.children.get(idx))
            .is_some()
    } else {
        !slot.children.is_empty()
    };

    let is_invisible_spacer =
        sf.kind_tag == TAG_SPACER && id.is_none() && !has_a11y && !has_surface && !has_children;
    let is_empty_leaf =
        (clipped.w <= 0.0 || clipped.h <= 0.0) && id.is_none() && !has_a11y && !has_children;

    if is_invisible_spacer || is_empty_leaf {
        return;
    }

    let mut radii = sf.radii;
    if eff_clip.is_some() {
        const EPS: f32 = 1e-3;
        if clipped.y > raw.y + EPS {
            radii[0] = 0.0;
            radii[1] = 0.0;
        }
        if clipped.y + clipped.h < raw.y + raw.h - EPS {
            radii[2] = 0.0;
            radii[3] = 0.0;
        }
        if clipped.x > raw.x + EPS {
            radii[0] = 0.0;
            radii[3] = 0.0;
        }
        if clipped.x + clipped.w < raw.x + raw.w - EPS {
            radii[1] = 0.0;
            radii[2] = 0.0;
        }
    }
    let max_r = (clipped.w.min(clipped.h) * 0.5).max(0.0);
    for r in &mut radii {
        *r = r.max(0.0).min(max_r);
    }

    let focusable = (sf.flags & SF_FOCUSABLE) != 0;
    let interactive = focusable || sf.a11y.as_deref().is_some_and(|a| is_control_role(a.role));
    let kind = surface_kind(sf.kind_tag, interactive, has_surface);

    let (label, role, value) = match sf.a11y.as_deref() {
        Some(a) => {
            let label = if !a.name.is_empty() {
                Some(a.name.clone())
            } else {
                sf.text
                    .as_ref()
                    .filter(|t| !t.is_empty())
                    .map(|t| t.as_str().to_owned())
            };
            (label, Some(a.role.as_str().to_owned()), a.value.clone())
        }
        None => (
            sf.text
                .as_ref()
                .filter(|t| !t.is_empty())
                .map(|t| t.as_str().to_owned()),
            None,
            None,
        ),
    };

    let clips_children = (sf.flags & SF_CLIP) != 0;
    let node_idx = out.len();
    out.push(SurfaceNode {
        parent,
        id,
        rect: [clipped.x, clipped.y, clipped.w, clipped.h],
        kind,
        label,
        role,
        radii,
        value,
        clip_rect: eff_clip.map(|c| [c.x, c.y, c.w, c.h]),
        clips_children,
        plane: sf.plane,
        overlay: (sf.flags & SF_IN_OVERLAY) != 0,
        fill: sf.fill,
        stroke: sf.stroke,
        stroke_width: sf.stroke_width,
        opacity: eff_opacity,
        interactive,
        disabled: (sf.flags & SF_DISABLED) != 0,
        slot: slot_id,
        commands,
    });

    let child_clip = if clips_children {
        Some(clipped)
    } else {
        eff_clip
    };
    visit_children(
        slots,
        slot,
        Some(node_idx),
        child_clip,
        eff_opacity,
        &child_span,
        out,
    );
}

fn visit_children(
    slots: &SlotTree,
    slot: &Slot,
    parent: Option<usize>,
    child_clip: Option<Rect>,
    parent_opacity: f32,
    span: &Span,
    out: &mut Vec<SurfaceNode>,
) {
    if slot.is_fits {
        if let Some(idx) = slot.layout.fits_chosen
            && let Some(&cid) = slot.children.get(idx)
        {
            collect_slot(slots, cid, parent, child_clip, parent_opacity, span, out);
        }
    } else {
        for &cid in &slot.children {
            collect_slot(slots, cid, parent, child_clip, parent_opacity, span, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prelude::*;
    use crate::raw::{CanvasKey, Draw, Paint, Path, canvas_sized};
    use crate::{A11y, Plane, Size, Ui, Vec2};

    fn run_frame(ui: &mut Ui, viewport: Size, root: El) {
        ui.begin_frame(Input::default(), viewport, 1.0 / 60.0);
        let _ = ui.end_frame(root);
    }

    #[test]
    fn surface_tree_preserves_nested_hierarchy_anonymous_containers_and_metadata() {
        let mut ui = Ui::new(Look::StudioDark);
        let vp = Size::new(400.0, 260.0);

        let build = |ui: &mut Ui| {
            let memo_badge = ui.memo(42, CanvasKey::new(42).finish(), |_| {
                row([text("LIVE")])
                    .id("memo_badge")
                    .pad(4.0)
                    .plane(PlaneRole::Card)
            });
            let bypass = block(84.0, 24.0)
                .id("bypass")
                .pill()
                .fill(Color::oklch(0.65, 0.14, 145.0))
                .control(A11y::new("Bypass", "switch").value("on"));
            let header_inner = row([text("Signal"), spacer(), bypass]).gap(6.0);
            let header = col([header_inner])
                .id("header")
                .plane(PlaneRole::Card)
                .radius(10.0)
                .pad(8.0)
                .stroke(Color::oklch(0.5, 0.02, 260.0), 1.5);

            let scope = canvas_sized(|b| {
                let mut p = Path::new();
                p.rect(morf_geometry::Rect {
                    x: b.x,
                    y: b.y,
                    w: b.w,
                    h: b.h,
                });
                vec![Draw::fill(p, Paint::Solid([0.1, 0.8, 0.5, 1.0]))]
            })
            .id("scope")
            .size(180.0, 80.0);

            let responsive = fits![
                block(600.0, 20.0).id("too_wide"),
                block(120.0, 20.0)
                    .id("chosen_fit")
                    .fill(Color::oklch(0.4, 0.04, 240.0)),
            ]
            .id("fit_box");

            let well = col([scope, responsive, memo_badge])
                .id("plot_well")
                .plane(PlaneRole::Well)
                .radius(8.0)
                .pad(8.0)
                .gap(4.0);

            let stage = stack([well]).id("stage").grow(1.0);

            col([header, stage])
                .id("root")
                .plane(PlaneRole::Page)
                .pad(12.0)
                .gap(8.0)
        };

        let root_el = build(&mut ui);
        run_frame(&mut ui, vp, root_el);
        let tree = ui.surface_tree();

        assert!(!tree.is_empty());
        assert_eq!(tree[0].parent, None);
        assert_eq!(tree[0].id.as_deref(), Some("root"));
        assert_eq!(tree[0].kind, "panel");
        assert_eq!(tree[0].plane, Plane::Page);
        assert_eq!(tree[0].rect, [0.0, 0.0, 400.0, 260.0]);

        // Strict preorder invariant: every parent precedes its child.
        for (idx, node) in tree.iter().enumerate() {
            if let Some(p) = node.parent {
                assert!(
                    p < idx,
                    "node {idx} ({:?}) parent {p} must precede it",
                    node.id
                );
            }
        }

        let by_id = |name: &str| -> (usize, &SurfaceNode) {
            tree.iter()
                .enumerate()
                .find(|(_, n)| n.id.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("missing surface node {name:?}"))
        };

        let (header_idx, header) = by_id("header");
        assert_eq!(header.parent, Some(0));
        assert_eq!(header.kind, "panel");
        assert_eq!(header.plane, Plane::Panel);
        assert_eq!(header.radii, [10.0; 4]);
        assert!(header.fill.is_some());
        assert!(header.stroke.is_some());
        assert!((header.stroke_width - 1.5).abs() < 1e-4);

        // Anonymous row container between `header` and its children is preserved.
        let (anon_row_idx, anon_row) = tree
            .iter()
            .enumerate()
            .find(|(_, n)| n.parent == Some(header_idx) && n.id.is_none() && n.kind == "row")
            .expect("anonymous row container should be retained under header");
        assert!(anon_row.rect[2] > 0.0 && anon_row.rect[3] > 0.0);

        let text_node = tree
            .iter()
            .find(|n| n.parent == Some(anon_row_idx) && n.kind == "text")
            .expect("text child should live under anonymous row");
        assert_eq!(text_node.label.as_deref(), Some("Signal"));
        assert!(text_node.fill.is_some());

        // Invisible anonymous spacer should be omitted.
        assert!(
            !tree
                .iter()
                .any(|n| n.parent == Some(anon_row_idx) && n.kind == "spacer"),
            "invisible anonymous spacer should not clutter surface tree"
        );

        let (_, bypass) = by_id("bypass");
        assert_eq!(bypass.parent, Some(anon_row_idx));
        assert_eq!(bypass.kind, "control");
        assert_eq!(bypass.label.as_deref(), Some("Bypass"));
        assert_eq!(bypass.role.as_deref(), Some("switch"));
        assert_eq!(bypass.value.as_deref(), Some("on"));
        assert!(bypass.interactive);
        assert_eq!(bypass.radii, [12.0; 4]);

        let (stage_idx, stage) = by_id("stage");
        assert_eq!(stage.kind, "stack");
        let (well_idx, well) = by_id("plot_well");
        assert_eq!(well.parent, Some(stage_idx));
        assert_eq!(well.plane, Plane::Well);
        assert_eq!(well.radii, [8.0; 4]);

        let (_, scope) = by_id("scope");
        assert_eq!(scope.parent, Some(well_idx));
        assert_eq!(scope.kind, "canvas");
        assert_eq!(scope.rect[2], 180.0);
        assert_eq!(scope.rect[3], 80.0);

        // `Fits` includes only its chosen branch and skips unchosen branches.
        let (fit_idx, _) = by_id("fit_box");
        let (_, chosen) = by_id("chosen_fit");
        assert_eq!(chosen.parent, Some(fit_idx));
        assert!(
            !tree.iter().any(|n| n.id.as_deref() == Some("too_wide")),
            "unchosen fits branch must not appear in surface tree"
        );

        // Memoized subtree and its text child are present.
        let (memo_idx, memo) = by_id("memo_badge");
        assert_eq!(memo.parent, Some(well_idx));
        assert!(
            tree.iter()
                .any(|n| n.parent == Some(memo_idx) && n.label.as_deref() == Some("LIVE"))
        );

        // Clean steady spliced frame preserves identical surface tree and stable slot IDs.
        let root_el2 = build(&mut ui);
        run_frame(&mut ui, vp, root_el2);
        let tree2 = ui.surface_tree();
        assert_eq!(tree, tree2);
    }

    #[test]
    fn surface_tree_clips_scroll_descendants_and_preserves_escaping_overlays() {
        let mut ui = Ui::new(Look::StudioDark);
        let vp = Size::new(360.0, 200.0);

        let build = || {
            let cards = (0..4).map(|i| {
                block(200.0, 40.0)
                    .id(format!("card_{i}"))
                    .radius(8.0)
                    .fill(Color::oklch(0.35 + i as f32 * 0.05, 0.04, 240.0))
            });
            let popover = block(100.0, 50.0)
                .id("floating_tip")
                .radius(6.0)
                .fill(Color::oklch(0.55, 0.06, 200.0))
                .overlay_at(220.0, 20.0);

            let mut list_items: Vec<El> = cards.collect();
            list_items.push(popover);

            let scroller = col(list_items).id("scroller").size(200.0, 100.0).scroll_y();
            col([scroller]).id("root")
        };

        run_frame(&mut ui, vp, build());
        let tree = ui.surface_tree();

        let find = |id: &str| tree.iter().find(|n| n.id.as_deref() == Some(id));
        let scroller = find("scroller").expect("scroller present");
        assert!(scroller.clips_children);
        assert_eq!(scroller.rect, [0.0, 0.0, 200.0, 100.0]);

        let c0 = find("card_0").expect("card_0 visible");
        assert_eq!(c0.rect, [0.0, 0.0, 200.0, 40.0]);
        assert_eq!(c0.radii, [8.0; 4]);
        assert_eq!(c0.clip_rect, Some([0.0, 0.0, 200.0, 100.0]));

        let c1 = find("card_1").expect("card_1 visible");
        assert_eq!(c1.rect, [0.0, 40.0, 200.0, 40.0]);

        // Partially clipped card keeps top radii and flattens clipped bottom edge.
        let c2 = find("card_2").expect("card_2 partially visible");
        assert_eq!(c2.rect, [0.0, 80.0, 200.0, 20.0]);
        assert_eq!(c2.radii, [8.0, 8.0, 0.0, 0.0]);

        // Fully offscreen card is culled.
        assert!(find("card_3").is_none(), "offscreen card_3 must be culled");

        // Escaping overlay inside clipped scroller remains visible and unclipped.
        let tip = find("floating_tip").expect("escaping overlay must remain visible");
        assert!(tip.overlay);
        assert_eq!(tip.clip_rect, None);
        assert_eq!(tip.rect, [220.0, 20.0, 100.0, 50.0]);

        // Scrolling down reveals card_3 and culls card_0.
        ui.set_scroll_offset("scroller", Vec2::new(0.0, 40.0));
        run_frame(&mut ui, vp, build());
        let scrolled = ui.surface_tree();
        assert!(scrolled.iter().all(|n| n.id.as_deref() != Some("card_0")));
        let c3 = scrolled
            .iter()
            .find(|n| n.id.as_deref() == Some("card_3"))
            .expect("card_3 should become visible after scroll");
        assert_eq!(c3.rect, [0.0, 80.0, 200.0, 20.0]);
    }

    #[test]
    fn surface_tree_keeps_overflow_of_a_scrolled_out_parent() {
        let mut ui = Ui::new(Look::StudioDark);
        let build = || {
            let short = col([block(80.0, 60.0).shrink(0.0).id("overflow")]).size(80.0, 20.0);
            col([short, block(80.0, 180.0)])
                .id("scroll")
                .size(80.0, 100.0)
                .scroll_y()
        };
        let viewport = Size::new(80.0, 100.0);
        run_frame(&mut ui, viewport, build());
        ui.set_scroll_offset("scroll", Vec2::new(0.0, 30.0));
        run_frame(&mut ui, viewport, build());
        let tree = ui.surface_tree();
        let node = tree
            .iter()
            .find(|n| n.id.as_deref() == Some("overflow"))
            .unwrap();
        assert_eq!(node.rect, [0.0, 0.0, 80.0, 30.0]);
        assert_eq!(node.parent, Some(0));
    }

    #[test]
    fn surface_tree_empty_before_first_frame_and_skips_empty_leaves() {
        let mut ui = Ui::new(Look::StudioDark);
        assert!(ui.surface_tree().is_empty());

        let root = row([El::empty(), El::empty().overlay(), text("Only")])
            .id("root")
            .size(120.0, 30.0);
        run_frame(&mut ui, Size::new(120.0, 30.0), root);
        let tree = ui.surface_tree();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].id.as_deref(), Some("root"));
        assert_eq!(tree[1].parent, Some(0));
        assert_eq!(tree[1].kind, "text");
        assert_eq!(tree[1].label.as_deref(), Some("Only"));
    }
}
