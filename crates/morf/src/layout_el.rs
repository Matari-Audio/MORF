#![forbid(unsafe_code)]
//! Direct 2-pass Flex / Grid / Stack / Fits / Wrap / Scroll layout engine over the retained `SlotTree`.

use morf_core::{Rect, Size};
use morf_interact::Vec2;
use morf_text::wrap_lines;
use morf_theme::Theme;

use crate::dsl::{
    Align, CanvasKey, El, ElKind, ElRare, FastMap, Font, GridTrack, Id, Justify, Len, f32_bits,
    measure_text_with_face_and_features,
};
use crate::runtime::MemoStore;
use crate::slot_tree::{DirtyFlags, SlotId, SlotLayoutIn, SlotLayoutNode, SlotTree};

#[derive(Clone, Copy)]
struct LayoutEnv<'a> {
    memos: &'a MemoStore,
    viewport: Size,
    rects: &'a FastMap<Id, Rect>,
    default_font: Option<&'a Font>,
    theme: &'a Theme,
    scroll_offsets: &'a FastMap<Id, Vec2>,
}

/// Reusable scratch buffers for layout passes (zero per-frame heap allocations once warm).
#[derive(Default)]
pub(crate) struct LayoutScratch {
    flow_indices: Vec<usize>,
    measured: Vec<Size>,
    bases: Vec<f32>,
    grows: Vec<f32>,
    shrinks: Vec<f32>,
    frozen: Vec<bool>,
    cross_sizes: Vec<(f32, Align)>,
    wrap_items: Vec<(usize, Size)>,
    wrap_lines: Vec<(usize, usize)>,
    grid_cws: Vec<f32>,
    grid_row_h: Vec<f32>,
    child_rects: Vec<Rect>,
    /// Scratch slot-id stack for recursion without cloning `slot.children`.
    child_slots: Vec<SlotId>,
}

/// Extracted own layout metadata for one [`El`] during [`SlotTree::reconcile`].
pub(crate) struct OwnLayoutParts {
    pub full_hash: u64,
    pub non_text_hash: u64,
    pub is_plain_text: bool,
    pub fixed_outer: bool,
    pub scroll_x: bool,
    pub scroll_y: bool,
    pub has_min_w: bool,
    pub has_min_h: bool,
    pub own_floor_w: bool,
    pub own_floor_h: bool,
    pub own_content_floor_h: bool,
    pub is_dynamic_self: bool,
    pub has_overlay_self: bool,
    pub has_spring_self: bool,
    pub is_weld_self: bool,
}

/// Computes `el`'s own layout key (exhaustive over all layout-affecting fields) plus relayout-boundary
/// and dynamic-dependency metadata for [`SlotTree::reconcile`].
pub(crate) fn el_own_layout_key_parts(
    el: &El,
    rects: &FastMap<Id, Rect>,
    scroll_offsets: &FastMap<Id, Vec2>,
    _default_font: Option<&Font>,
    _theme: &Theme,
) -> OwnLayoutParts {
    // Exhaustive destructuring: adding a field to `El` fails to compile until accounted for here.
    let El {
        kind,
        id,
        children: _,
        style: _,
        gap,
        pad,
        width,
        height,
        grow,
        shrink,
        basis,
        align,
        align_self,
        justify,
        scroll,
        clip: _,
        disabled: _,
        focusable: _,
        pass_through: _,
        overlay,
        plane: _,
        accent: _,
        tip: _,
        a11y: _,
        rare,
    } = el;

    let mut non_text = CanvasKey::raw(0);
    let mut text_str: Option<&str> = None;
    non_text = match kind {
        ElKind::Col => non_text.u64(1),
        ElKind::Row => non_text.u64(2),
        ElKind::Stack => non_text.u64(3),
        ElKind::Grid(n) => non_text.u64(4).u64(*n as u64),
        ElKind::Fits => non_text.u64(5),
        ElKind::Block => non_text.u64(6),
        ElKind::Spacer => non_text.u64(7),
        ElKind::Text(t) => {
            text_str = Some(t.as_str());
            non_text.u64(8)
        }
        ElKind::Icon(c) => non_text.u64(9).u64(u64::from(*c)),
        ElKind::Image(i) => non_text
            .u64(10)
            .u64(u64::from(i.width()) << 32 | u64::from(i.height())),
        ElKind::Canvas(_) => non_text.u64(11),
        ElKind::Memo(u, id) => non_text.u64(12).u64(*u).u64(*id),
    };
    for v in [*gap, pad[0], pad[1], pad[2], pad[3], *grow, *shrink] {
        non_text = non_text.f32_norm(v);
    }
    non_text = non_text
        .len(*width)
        .len(*height)
        .opt_f32_norm(*basis)
        .u64(align.map_or(0, |a| a as u64 + 1))
        .u64(align_self.map_or(0, |a| a as u64 + 1))
        .u64(justify.map_or(0, |j| j as u64 + 1))
        .u64(u64::from(*scroll) | u64::from(*overlay) << 1);

    let mut has_overlay_self = *overlay;
    let mut is_dynamic_self =
        *overlay || matches!(width, Len::Container(_)) || matches!(height, Len::Container(_));
    let mut has_spring_self = false;
    let mut is_weld_self = false;
    let mut has_min_w = false;
    let mut has_min_h = false;
    let mut is_wrapped_text = false;

    if let Some(r) = rare.as_deref() {
        let ElRare {
            min_w,
            min_h,
            max_w,
            max_h,
            text_size,
            text_align,
            wrap_text,
            max_lines,
            scroll_key: _,
            scroll_axis,
            wrap,
            aspect,
            weld_k,
            cursor: _,
            centered,
            font,
            axes,
            features,
            overlay_pos,
            pin_to,
            min_col,
            grid_tracks,
            reserve,
            reserve_all,
            line_gap,
            rotation: _,
            no_scrollbar: _,
            layout_spring,
            anchor,
            union_weld,
            concave_radius: _,
            nudge,
            outline: _,
            capture_buttons: _,
            pass_through_buttons: _,
        } = r;
        has_min_w = min_w.is_some();
        has_min_h = min_h.is_some();
        is_wrapped_text = *wrap_text || max_lines.is_some();
        if layout_spring.is_some() {
            has_spring_self = true;
            is_dynamic_self = true;
        }
        if weld_k.is_some() || *union_weld {
            is_weld_self = true;
        }
        non_text = non_text.u64(1);
        for v in [
            *min_w, *min_h, *max_w, *max_h, *text_size, *aspect, *min_col,
        ] {
            non_text = non_text.opt_f32_norm(v);
        }
        non_text = non_text
            .f32_norm(nudge.0)
            .f32_norm(nudge.1)
            .u64(
                *text_align as u64
                    | u64::from(*wrap_text) << 8
                    | u64::from(*wrap) << 9
                    | u64::from(*centered) << 10
                    | (*scroll_axis as u64) << 12,
            )
            .u64(max_lines.map_or(0, |n| n as u64 + 1))
            .font(font.as_ref())
            .u64(axes.len() as u64);
        for (tag, v) in axes {
            non_text = non_text
                .u64(u64::from(u32::from_le_bytes(*tag)))
                .f32_norm(*v);
        }
        non_text = non_text.u64(features.len() as u64);
        for &(tag, on) in features {
            non_text = non_text
                .u64(u64::from(u32::from_le_bytes(tag)))
                .u64(u64::from(on));
        }
        non_text = match overlay_pos {
            Some((x, y)) => non_text.u64(1).f32_norm(*x).f32_norm(*y),
            None => non_text.u64(0),
        };
        if let Some(morf_layout::Pin {
            anchor,
            edge,
            align,
            gap,
            match_width,
        }) = pin_to
        {
            has_overlay_self = true;
            is_dynamic_self = true;
            non_text = non_text
                .u64(*edge as u64 | (*align as u64) << 8 | u64::from(*match_width) << 16)
                .f32_norm(*gap);
            non_text = match anchor {
                morf_layout::PinAnchor::Id(id) => {
                    let k = non_text.u64(1).str(id);
                    match rects.get(&Id::of(id)) {
                        Some(r) => k
                            .u64(1)
                            .f32_norm(r.x)
                            .f32_norm(r.y)
                            .f32_norm(r.w)
                            .f32_norm(r.h),
                        None => k.u64(0),
                    }
                }
                morf_layout::PinAnchor::Rect(r) => non_text
                    .u64(2)
                    .f32_norm(r.x)
                    .f32_norm(r.y)
                    .f32_norm(r.w)
                    .f32_norm(r.h),
            };
        }
        non_text = non_text.u64(grid_tracks.len() as u64);
        for t in grid_tracks {
            non_text = match t {
                GridTrack::Px(v) => non_text.u64(1).f32_norm(*v),
                GridTrack::Fr(v) => non_text.u64(2).f32_norm(*v),
                GridTrack::Auto => non_text.u64(3),
            };
        }
        non_text = reserve
            .as_deref()
            .map_or(non_text.u64(0), |s| non_text.u64(1).str(s));
        non_text = non_text
            .opt_f32_norm(*line_gap)
            .u64(reserve_all.len() as u64);
        for s in reserve_all {
            non_text = non_text.str(s);
        }
        non_text =
            non_text.u64(anchor.map_or(0, |(ax, ay)| 1 | ((ax as u64) << 4) | ((ay as u64) << 8)));
    } else {
        non_text = non_text.u64(0);
    }

    if *scroll && let Some(id) = id {
        is_dynamic_self = true;
        let off = scroll_offsets.get(id).copied();
        non_text = non_text
            .str(id)
            .opt_f32_norm(off.map(|v| v.x))
            .opt_f32_norm(off.map(|v| v.y));
    }

    let (scroll_x, scroll_y) = el.resolved_scroll_axes();
    let fixed_outer = matches!(width, Len::Px(_)) && matches!(height, Len::Px(_));
    let pad_x = sanitize(pad[1]) + sanitize(pad[3]);
    let pad_y = sanitize(pad[0]) + sanitize(pad[2]);
    let gap_pos = sanitize(*gap) > 0.0;
    let wrap = rare.as_deref().is_some_and(|r| r.wrap);
    let has_min_col = rare.as_deref().is_some_and(|r| r.min_col.is_some());
    let grid_cols_gt1 = matches!(kind, ElKind::Grid(cols) if !has_min_col && *cols > 1);
    let own_floor_w = has_min_w
        || (*shrink == 0.0 && matches!(width, Len::Px(_)))
        || pad_x > 0.0
        || (!scroll_x
            && gap_pos
            && ((matches!(kind, ElKind::Row) && !wrap && el.children.len() > 1) || grid_cols_gt1));
    let own_floor_h = has_min_h
        || (*shrink == 0.0 && matches!(height, Len::Px(_)))
        || pad_y > 0.0
        || (!scroll_y
            && gap_pos
            && matches!(kind, ElKind::Col | ElKind::Grid(_))
            && el.children.len() > 1);
    let own_content_floor_h = has_min_h
        || pad_y > 0.0
        || (!scroll_y && gap_pos && matches!(kind, ElKind::Col) && el.children.len() > 1)
        || matches!(kind, ElKind::Text(_) | ElKind::Icon(_))
        || (matches!(kind, ElKind::Canvas(_) | ElKind::Image(_)) && matches!(height, Len::Px(_)));

    let non_text_hash = non_text.finish();
    let full_hash = match text_str {
        Some(s) => non_text.str(s).finish(),
        None => non_text_hash,
    };

    OwnLayoutParts {
        full_hash,
        non_text_hash,
        is_plain_text: text_str.is_some() && !is_wrapped_text,
        fixed_outer,
        scroll_x,
        scroll_y,
        has_min_w,
        has_min_h,
        own_floor_w,
        own_floor_h,
        own_content_floor_h,
        is_dynamic_self,
        has_overlay_self,
        has_spring_self,
        is_weld_self,
    }
}

/// Computes the layout-relevant intrinsic signature `[eff_w_bits, eff_h_bits, floor_h_bits]` for a
/// non-wrapping `ElKind::Text` leaf so dynamic label updates inside fixed or `.reserve(...)` boxes
/// never trigger `DIRTY_LAYOUT` when their measured size is unchanged.
pub(crate) fn text_intrinsic_key(
    el: &El,
    default_font: Option<&Font>,
    theme: &Theme,
) -> Option<[u32; 3]> {
    let ElKind::Text(s) = &el.kind else {
        return None;
    };
    if el_wrap_text(el) || el.rare.as_deref().and_then(|r| r.max_lines).is_some() {
        return None;
    }
    let m = measure_text_el(el, s, f32::INFINITY, default_font, theme);
    let mut res_w = el
        .rare
        .as_deref()
        .and_then(|r| r.reserve.as_deref())
        .map_or(0.0, |rs| {
            measure_text_el(el, rs, f32::INFINITY, default_font, theme).w
        });
    if let Some(samples) = el.rare.as_deref().map(|r| r.reserve_all.as_slice()) {
        for rs in samples {
            res_w = res_w.max(measure_text_el(el, rs, f32::INFINITY, default_font, theme).w);
        }
    }
    let eff_w = if matches!(el.width, Len::Px(_)) {
        0.0
    } else {
        m.w.max(res_w)
    };
    let eff_h = if matches!(el.height, Len::Px(_)) {
        0.0
    } else {
        m.h
    };
    let pad_y = sanitize(el.pad[0]) + sanitize(el.pad[2]);
    let floor_h = if let Some(mh) = el.rare.as_deref().and_then(|r| r.min_h) {
        sanitize(mh)
    } else if el.resolved_scroll_axes().1 {
        if let Len::Px(v) = el.height {
            pad_y.min(sanitize(v))
        } else {
            pad_y
        }
    } else {
        let h = m.h + pad_y;
        if let Len::Px(v) = el.height {
            h.min(sanitize(v))
        } else {
            h
        }
    };
    Some([f32_bits(eff_w), f32_bits(eff_h), f32_bits(floor_h)])
}

/// Scans a freshly built memo subtree for whether any descendant uses `scroll_key`.
pub(crate) fn memo_has_scroll_key(el: &El) -> bool {
    if matches!(el.kind, ElKind::Memo(_, _)) {
        return true;
    }
    if el.scroll && el.id.is_some() && el.rare.as_deref().and_then(|r| r.scroll_key).is_some() {
        return true;
    }
    el.children.iter().any(memo_has_scroll_key)
}

#[inline]
pub(crate) fn env_text_key(default_font: Option<&Font>, theme: &Theme) -> u64 {
    CanvasKey::raw(0)
        .font(default_font)
        .f32_norm(theme.body_px)
        .finish()
}

#[inline]
fn sanitize(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}
#[inline]
fn clamp_dim(v: f32, min: Option<f32>, max: Option<f32>) -> f32 {
    let lo = min.filter(|x| x.is_finite()).unwrap_or(0.0).max(0.0);
    let hi = max
        .filter(|x| x.is_finite())
        .unwrap_or(f32::INFINITY)
        .max(lo);
    sanitize(v).clamp(lo, hi)
}
#[inline]
fn clamp_w(el: &El, w: f32) -> f32 {
    el.rare
        .as_deref()
        .map_or_else(|| sanitize(w), |r| clamp_dim(w, r.min_w, r.max_w))
}
#[inline]
fn clamp_h(el: &El, h: f32) -> f32 {
    el.rare
        .as_deref()
        .map_or_else(|| sanitize(h), |r| clamp_dim(h, r.min_h, r.max_h))
}
#[inline]
fn el_axes(el: &El) -> &[([u8; 4], f32)] {
    el.rare.as_deref().map_or(&[], |r| r.axes.as_slice())
}
#[inline]
fn el_features(el: &El) -> &[([u8; 4], bool)] {
    el.rare.as_deref().map_or(&[], |r| r.features.as_slice())
}
#[inline]
fn el_grid_tracks(el: &El) -> &[GridTrack] {
    el.rare.as_deref().map_or(&[], |r| r.grid_tracks.as_slice())
}
#[inline]
fn el_wrap(el: &El) -> bool {
    el.rare.as_deref().is_some_and(|r| r.wrap)
}
#[inline]
fn el_wrap_text(el: &El) -> bool {
    el.rare.as_deref().is_some_and(|r| r.wrap_text)
}
#[inline]
fn el_centered(el: &El) -> bool {
    el.rare.as_deref().is_some_and(|r| r.centered)
}
#[inline]
fn len_needs_content(len: Len, avail: f32, c_avail: f32) -> bool {
    match len {
        Len::Px(_) => false,
        Len::Pct(_) | Len::Fill | Len::Clamp { .. } => !avail.is_finite(),
        Len::Container(_) => !c_avail.is_finite(),
        Len::Fit => true,
    }
}
#[inline]
fn resolve_len(len: Len, avail: f32, c_avail: f32, content: f32) -> f32 {
    match len {
        Len::Px(v) => sanitize(v),
        Len::Pct(p) if avail.is_finite() => sanitize(avail) * (sanitize(p) * 0.01),
        Len::Container(p) if c_avail.is_finite() => sanitize(c_avail) * (sanitize(p) * 0.01),
        Len::Clamp { min, pct, max } => {
            let (lo, hi) = (sanitize(min), sanitize(max).max(sanitize(min)));
            let base = if avail.is_finite() {
                sanitize(avail) * (sanitize(pct) * 0.01)
            } else {
                sanitize(content)
            };
            base.clamp(lo, hi)
        }
        Len::Fill if avail.is_finite() => sanitize(avail),
        Len::Fit | Len::Fill | Len::Pct(_) | Len::Container(_) => sanitize(content),
    }
}
#[inline]
fn align_off(avail: f32, size: f32, align: Align) -> f32 {
    match align {
        Align::Start | Align::Stretch | Align::Baseline => 0.0,
        Align::Center => ((avail - size) * 0.5).max(0.0),
        Align::End => (avail - size).max(0.0),
    }
}
#[inline]
fn justify_off(avail: f32, size: f32, justify: Justify) -> f32 {
    match justify {
        Justify::Start | Justify::SpaceBetween => 0.0,
        Justify::Center | Justify::SpaceAround | Justify::SpaceEvenly => {
            ((avail - size) * 0.5).max(0.0)
        }
        Justify::End => (avail - size).max(0.0),
    }
}

pub(crate) fn text_size_for(el: &El, default_font: Option<&Font>, theme: &Theme) -> f32 {
    let r = el.rare.as_deref();
    sanitize(
        r.and_then(|r| r.text_size)
            .or_else(|| r.and_then(|r| r.font.as_ref().map(|f| f.size_px)))
            .or_else(|| default_font.map(|f| f.size_px))
            .unwrap_or(theme.body_px),
    )
}
pub(crate) fn face_for<'a>(
    el: &'a El,
    default_font: Option<&'a Font>,
) -> Option<&'a morf_font::FontFace> {
    el.rare
        .as_deref()
        .and_then(|r| r.font.as_ref())
        .and_then(|f| f.face.as_deref())
        .or_else(|| default_font.and_then(|f| f.face.as_deref()))
}

fn measure_text_el(
    el: &El,
    s: &str,
    max_w: f32,
    default_font: Option<&Font>,
    theme: &Theme,
) -> Size {
    let (sz, face, axes, features) = (
        text_size_for(el, default_font, theme),
        face_for(el, default_font),
        el_axes(el),
        el_features(el),
    );
    let weight = el
        .rare
        .as_deref()
        .and_then(|r| r.font.as_ref())
        .or(default_font)
        .map_or(400, |f| f.weight);
    let (mut ax_buf, mut ax_len) = ([([0u8; 4], 0.0f32); 4], 0usize);
    for &a in axes.iter().take(4) {
        ax_buf[ax_len] = a;
        ax_len += 1;
    }
    if weight != 400 && ax_len < 4 && !ax_buf[..ax_len].iter().any(|(t, _)| t == b"wght") {
        ax_buf[ax_len] = (*b"wght", f32::from(weight));
        ax_len += 1;
    }
    let eff_axes = &ax_buf[..ax_len];
    let max_lines = el.rare.as_deref().and_then(|r| r.max_lines);
    if (el_wrap_text(el) || max_lines.is_some()) && max_w.is_finite() && max_w > 0.0 {
        let single = measure_text_with_face_and_features(face, "M", sz, eff_axes, features);
        let lines = wrap_lines(s, max_w, max_lines, |line| {
            measure_text_with_face_and_features(face, line, sz, eff_axes, features).w
        });
        let w = lines
            .iter()
            .map(|l| measure_text_with_face_and_features(face, l, sz, eff_axes, features).w)
            .fold(0.0f32, f32::max);
        Size::new(w.min(max_w), single.h * lines.len().max(1) as f32)
    } else {
        measure_text_with_face_and_features(face, s, sz, eff_axes, features)
    }
}

fn el_ascent(el: &El, h: f32, default_font: Option<&Font>, theme: &Theme) -> f32 {
    match &el.kind {
        ElKind::Text(_) | ElKind::Icon(_) => {
            let sz = text_size_for(el, default_font, theme);
            let asc = face_for(el, default_font)
                .filter(|f| f.units_per_em > 0)
                .map_or(sz * 0.8, |f| {
                    f32::from(f.ascent.max(0)) * (sz / f32::from(f.units_per_em))
                });
            sanitize(el.pad[0]) + asc
        }
        _ => h,
    }
}

#[inline]
fn outer_avail(len: Len, avail: f32, c_avail: f32, min: Option<f32>, max: Option<f32>) -> f32 {
    let base = if !len_needs_content(len, avail, c_avail) {
        clamp_dim(resolve_len(len, avail, c_avail, 0.0), min, max)
    } else if avail.is_finite() {
        avail.max(0.0)
    } else {
        f32::INFINITY
    };
    max.filter(|x| x.is_finite()).map_or(base, |hi| {
        base.min(hi.max(min.filter(|x| x.is_finite()).unwrap_or(0.0).max(0.0)))
    })
}

#[inline]
fn eff_grid_cols(el: &El, cols: usize, inner_w: f32) -> usize {
    if let Some(mc) = el
        .rare
        .as_deref()
        .and_then(|r| r.min_col)
        .filter(|v| v.is_finite() && *v > 0.0)
        && inner_w.is_finite()
    {
        ((inner_w / mc).floor().max(1.0) as usize).min(el.children.len().max(1))
    } else if !el_grid_tracks(el).is_empty() {
        el_grid_tracks(el).len().max(1)
    } else {
        cols.max(1)
    }
}

#[allow(clippy::too_many_arguments)]
fn grid_col_widths(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    env: LayoutEnv<'_>,
    cols: usize,
    inner: Size,
    gap: f32,
    c_avail: Size,
) -> usize {
    let (inner_w, avail_h) = (inner.w, inner.h);
    let base = scratch.grid_cws.len();
    let tracks = el_grid_tracks(el);
    if tracks.is_empty()
        || el.rare.as_deref().and_then(|r| r.min_col).is_some()
        || !inner_w.is_finite()
    {
        let cw = if inner_w.is_finite() {
            ((inner_w - gap * (cols - 1) as f32) / cols as f32).max(0.0)
        } else {
            f32::INFINITY
        };
        scratch.grid_cws.resize(base + cols, cw);
        return base;
    }
    scratch.grid_cws.resize(base + cols, 0.0);
    let (mut used, mut fr_sum, mut has_auto) = (gap * cols.saturating_sub(1) as f32, 0.0f32, false);
    for (c, tr) in tracks.iter().take(cols).enumerate() {
        match *tr {
            GridTrack::Px(v) => {
                let w = sanitize(v);
                scratch.grid_cws[base + c] = w;
                used += w;
            }
            GridTrack::Auto => has_auto = true,
            GridTrack::Fr(f) => fr_sum += sanitize(f),
        }
    }
    if has_auto {
        let mut flow_i = 0usize;
        for (raw_i, ch) in el.children.iter().enumerate() {
            let ch = env.memos.resolve(ch);
            if ch.overlay {
                continue;
            }
            let c = flow_i % cols;
            flow_i += 1;
            if matches!(tracks[c], GridTrack::Auto) {
                let cid = slots.slot(slot_id).children[raw_i];
                let w = measure_slot(
                    slots,
                    scratch,
                    ch,
                    cid,
                    env,
                    Size::new(f32::INFINITY, avail_h),
                    c_avail,
                )
                .w;
                scratch.grid_cws[base + c] = scratch.grid_cws[base + c].max(w);
            }
        }
        for (c, tr) in tracks.iter().take(cols).enumerate() {
            if matches!(*tr, GridTrack::Auto) {
                used += scratch.grid_cws[base + c];
            }
        }
    }
    let rem = (inner_w - used).max(0.0);
    if fr_sum > 0.0 {
        for (c, tr) in tracks.iter().take(cols).enumerate() {
            if let GridTrack::Fr(f) = *tr {
                scratch.grid_cws[base + c] = rem * (sanitize(f) / fr_sum);
            }
        }
    }
    base
}

fn measure_slot(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    env: LayoutEnv<'_>,
    avail: Size,
    c_avail: Size,
) -> Size {
    let el = env.memos.resolve(el);
    if !len_needs_content(el.width, avail.w, c_avail.w)
        && !len_needs_content(el.height, avail.h, c_avail.h)
    {
        return Size::new(
            clamp_w(el, resolve_len(el.width, avail.w, c_avail.w, 0.0)),
            clamp_h(el, resolve_len(el.height, avail.h, c_avail.h, 0.0)),
        );
    }
    let mkey = [
        f32_bits(avail.w),
        f32_bits(avail.h),
        f32_bits(c_avail.w),
        f32_bits(c_avail.h),
    ];
    if let Some(hit) = slots.slot(slot_id).lookup_measure(mkey) {
        return hit;
    }

    let (pad, gap) = (el.pad.map(sanitize), sanitize(el.gap));
    let (pad_x, pad_y) = (pad[1] + pad[3], pad[0] + pad[2]);
    let (min_w, max_w, min_h, max_h) = el.rare.as_deref().map_or((None, None, None, None), |r| {
        (r.min_w, r.max_w, r.min_h, r.max_h)
    });
    let (ow, oh) = (
        outer_avail(el.width, avail.w, c_avail.w, min_w, max_w),
        outer_avail(el.height, avail.h, c_avail.h, min_h, max_h),
    );
    let inner_avail = Size::new(
        if ow.is_finite() {
            (ow - pad_x).max(0.0)
        } else {
            f32::INFINITY
        },
        if oh.is_finite() {
            (oh - pad_y).max(0.0)
        } else {
            f32::INFINITY
        },
    );
    let next_c = Size::new(
        if el.width != Len::Fit && ow.is_finite() {
            inner_avail.w
        } else {
            c_avail.w
        },
        if el.height != Len::Fit && oh.is_finite() {
            inner_avail.h
        } else {
            c_avail.h
        },
    );
    let mut res_w = el
        .rare
        .as_deref()
        .and_then(|r| r.reserve.as_deref())
        .map_or(0.0, |s| {
            measure_text_el(el, s, f32::INFINITY, env.default_font, env.theme).w
        });
    if let Some(samples) = el.rare.as_deref().map(|r| r.reserve_all.as_slice()) {
        for s in samples {
            res_w = res_w.max(measure_text_el(el, s, f32::INFINITY, env.default_font, env.theme).w);
        }
    }

    let mut content = match &el.kind {
        ElKind::Text(s) => measure_text_el(el, s, inner_avail.w, env.default_font, env.theme),
        ElKind::Icon(ch) => {
            let mut buf = [0u8; 4];
            measure_text_with_face_and_features(
                face_for(el, env.default_font),
                ch.encode_utf8(&mut buf),
                text_size_for(el, env.default_font, env.theme),
                el_axes(el),
                el_features(el),
            )
        }
        ElKind::Image(img) => Size::new(img.width() as f32, img.height() as f32),
        ElKind::Stack => {
            let (scroll_x, scroll_y) = el.resolved_scroll_axes();
            let ca = Size::new(
                if scroll_x {
                    f32::INFINITY
                } else {
                    inner_avail.w
                },
                if scroll_y {
                    f32::INFINITY
                } else {
                    inner_avail.h
                },
            );
            let has_intrinsic_w = el.width == Len::Fit
                && el
                    .children
                    .iter()
                    .map(|c| env.memos.resolve(c))
                    .any(|c| !c.overlay && !matches!(c.width, Len::Fill | Len::Pct(_)));
            let has_intrinsic_h = el.height == Len::Fit
                && el
                    .children
                    .iter()
                    .map(|c| env.memos.resolve(c))
                    .any(|c| !c.overlay && !matches!(c.height, Len::Fill | Len::Pct(_)));
            let mut acc = Size::new(0.0, 0.0);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = env.memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let cs = measure_slot(slots, scratch, c, cid, env, ca, next_c);
                let cw = if has_intrinsic_w && matches!(c.width, Len::Fill | Len::Pct(_)) {
                    0.0
                } else {
                    cs.w
                };
                let ch = if has_intrinsic_h && matches!(c.height, Len::Fill | Len::Pct(_)) {
                    0.0
                } else {
                    cs.h
                };
                acc = Size::new(acc.w.max(cw), acc.h.max(ch));
            }
            acc
        }
        ElKind::Block | ElKind::Spacer | ElKind::Canvas(_) | ElKind::Memo(_, _) => {
            let (scroll_x, scroll_y) = el.resolved_scroll_axes();
            let ca = Size::new(
                if scroll_x {
                    f32::INFINITY
                } else {
                    inner_avail.w
                },
                if scroll_y {
                    f32::INFINITY
                } else {
                    inner_avail.h
                },
            );
            let mut acc = Size::new(0.0, 0.0);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = env.memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let cs = measure_slot(slots, scratch, c, cid, env, ca, next_c);
                acc = Size::new(acc.w.max(cs.w), acc.h.max(cs.h));
            }
            acc
        }
        ElKind::Row if el_wrap(el) && inner_avail.w.is_finite() => {
            let row_gap = el
                .rare
                .as_deref()
                .and_then(|r| r.line_gap)
                .map_or(gap, sanitize);
            let (mut lw, mut lh, mut mw, mut th, mut cnt) =
                (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0usize);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = env.memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let cs = measure_slot(slots, scratch, c, cid, env, inner_avail, next_c);
                let cw = c.basis.map_or(cs.w, |b| clamp_w(c, sanitize(b)));
                if cnt > 0 && lw + gap + cw > inner_avail.w + 0.5 {
                    mw = mw.max(lw);
                    th += lh + row_gap;
                    (lw, lh, cnt) = (cw, cs.h, 1);
                } else {
                    lw += if cnt > 0 { gap + cw } else { cw };
                    lh = lh.max(cs.h);
                    cnt += 1;
                }
            }
            Size::new(mw.max(lw), th + lh)
        }
        ElKind::Row | ElKind::Col => {
            let is_row = matches!(el.kind, ElKind::Row);
            let (scroll_x, scroll_y) = el.resolved_scroll_axes();
            let ca = Size::new(
                if scroll_x {
                    f32::INFINITY
                } else {
                    inner_avail.w
                },
                if scroll_y {
                    f32::INFINITY
                } else {
                    inner_avail.h
                },
            );
            let (mut main_sum, mut cross_max, mut n) = (0.0f32, 0.0f32, 0usize);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = env.memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let cs = measure_slot(slots, scratch, c, cid, env, ca, next_c);
                main_sum += c.basis.map_or(if is_row { cs.w } else { cs.h }, |b| {
                    if is_row {
                        clamp_w(c, sanitize(b))
                    } else {
                        clamp_h(c, sanitize(b))
                    }
                });
                cross_max = cross_max.max(if is_row { cs.h } else { cs.w });
                n += 1;
            }
            let main = main_sum + gap * n.saturating_sub(1) as f32;
            if is_row {
                Size::new(main, cross_max)
            } else {
                Size::new(cross_max, main)
            }
        }
        ElKind::Grid(cols) => {
            let (_, scroll_y) = el.resolved_scroll_axes();
            let cell_h = if scroll_y {
                f32::INFINITY
            } else {
                inner_avail.h
            };
            let cols = eff_grid_cols(el, *cols, inner_avail.w);
            let cws_base = grid_col_widths(
                slots,
                scratch,
                el,
                slot_id,
                env,
                cols,
                inner_avail,
                gap,
                next_c,
            );
            let (mut total_h, mut max_cw, mut rh, mut n) = (0.0f32, 0.0f32, 0.0f32, 0usize);
            for (raw_i, ch) in el.children.iter().enumerate() {
                let ch = env.memos.resolve(ch);
                if ch.overlay {
                    continue;
                }
                let c = n % cols;
                if c == 0 && n > 0 {
                    total_h += rh;
                    rh = 0.0;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let cw_col = scratch.grid_cws[cws_base + c];
                let cs = measure_slot(
                    slots,
                    scratch,
                    ch,
                    cid,
                    env,
                    Size::new(cw_col, cell_h),
                    next_c,
                );
                rh = rh.max(cs.h);
                max_cw = max_cw.max(cs.w);
                n += 1;
            }
            scratch.grid_cws.truncate(cws_base);
            if n > 0 {
                total_h += rh;
            }
            let row_gap = el
                .rare
                .as_deref()
                .and_then(|r| r.line_gap)
                .map_or(gap, sanitize);
            let rows = n.div_ceil(cols);
            let w = if inner_avail.w.is_finite() {
                inner_avail.w
            } else {
                max_cw * cols as f32 + gap * (cols - 1) as f32
            };
            Size::new(w, total_h + row_gap * rows.saturating_sub(1) as f32)
        }
        ElKind::Fits => pick_fits_child(slots, scratch, el, slot_id, env, inner_avail, next_c)
            .map_or(Size::new(0.0, 0.0), |i| {
                let cid = slots.slot(slot_id).children[i];
                measure_slot(
                    slots,
                    scratch,
                    &el.children[i],
                    cid,
                    env,
                    inner_avail,
                    next_c,
                )
            }),
    };
    content.w = content.w.max(res_w);
    let (mut w, mut h) = (
        clamp_w(
            el,
            resolve_len(el.width, avail.w, c_avail.w, content.w + pad_x),
        ),
        clamp_h(
            el,
            resolve_len(el.height, avail.h, c_avail.h, content.h + pad_y),
        ),
    );
    if let Some(r) = el
        .rare
        .as_deref()
        .and_then(|r| r.aspect)
        .filter(|r| r.is_finite() && *r > 0.0)
    {
        if el.height == Len::Fit && w > 0.0 {
            h = clamp_h(el, w / r);
        } else if el.width == Len::Fit && h > 0.0 {
            w = clamp_w(el, h * r);
        }
    }
    let out = Size::new(w, h);
    slots.slot_mut(slot_id).store_measure(mkey, out);
    out
}

fn content_floor_h(el: &El, default_font: Option<&Font>, theme: &Theme, memos: &MemoStore) -> f32 {
    let el = memos.resolve(el);
    if let Some(mh) = el.rare.as_deref().and_then(|r| r.min_h) {
        return sanitize(mh);
    }
    let (pad, gap) = (sanitize(el.pad[0]) + sanitize(el.pad[2]), sanitize(el.gap));
    if el.resolved_scroll_axes().1 {
        let h = pad;
        return if let Len::Px(v) = el.height {
            h.min(sanitize(v))
        } else {
            h
        };
    }
    let inner = match &el.kind {
        ElKind::Text(s) => measure_text_el(el, s, f32::INFINITY, default_font, theme).h,
        ElKind::Icon(_) => measure_text_el(el, "M", f32::INFINITY, default_font, theme).h,
        ElKind::Row => el
            .children
            .iter()
            .map(|c| memos.resolve(c))
            .filter(|c| !c.overlay)
            .map(|c| content_floor_h(c, default_font, theme, memos))
            .fold(0.0f32, f32::max),
        ElKind::Col => {
            let (mut sh, mut n) = (0.0f32, 0usize);
            for c in el
                .children
                .iter()
                .map(|c| memos.resolve(c))
                .filter(|c| !c.overlay)
            {
                sh += content_floor_h(c, default_font, theme, memos);
                n += 1;
            }
            sh + gap * n.saturating_sub(1) as f32
        }
        ElKind::Canvas(_) | ElKind::Image(_) => {
            if let Len::Px(v) = el.height {
                return sanitize(v);
            } else {
                el.children
                    .iter()
                    .map(|c| memos.resolve(c))
                    .filter(|c| !c.overlay)
                    .map(|c| content_floor_h(c, default_font, theme, memos))
                    .fold(0.0f32, f32::max)
            }
        }
        ElKind::Stack | ElKind::Block | ElKind::Spacer => el
            .children
            .iter()
            .map(|c| memos.resolve(c))
            .filter(|c| !c.overlay)
            .map(|c| content_floor_h(c, default_font, theme, memos))
            .fold(0.0f32, f32::max),
        _ => 0.0,
    };
    let h = inner + pad;
    if let Len::Px(v) = el.height {
        h.min(sanitize(v))
    } else {
        h
    }
}

fn compute_floor_slot(slots: &mut SlotTree, el: &El, slot_id: SlotId, memos: &MemoStore) -> Size {
    if let Some(hit) = slots.slot(slot_id).floor_cache {
        return hit;
    }
    let el = memos.resolve(el);
    let (pad, gap) = (el.pad.map(sanitize), sanitize(el.gap));
    let (scroll_x, scroll_y) = el.resolved_scroll_axes();
    let raw_content = match &el.kind {
        ElKind::Row | ElKind::Col => {
            let (mut sw, mut sh, mut mw, mut mh, mut n) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0usize);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let f = compute_floor_slot(slots, c, cid, memos);
                sw += f.w;
                sh += f.h;
                mw = mw.max(f.w);
                mh = mh.max(f.h);
                n += 1;
            }
            let g = gap * n.saturating_sub(1) as f32;
            if matches!(el.kind, ElKind::Row) {
                Size::new(if el_wrap(el) { mw } else { sw + g }, mh)
            } else {
                Size::new(mw, sh + g)
            }
        }
        ElKind::Fits => {
            let mut acc: Option<Size> = None;
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let f = compute_floor_slot(slots, c, cid, memos);
                acc = Some(acc.map_or(f, |a| Size::new(a.w.min(f.w), a.h.min(f.h))));
            }
            acc.unwrap_or(Size::new(0.0, 0.0))
        }
        ElKind::Grid(cols) => {
            let cols = if el.rare.as_deref().and_then(|r| r.min_col).is_some() {
                1
            } else {
                (*cols).max(1)
            };
            let (mut mcw, mut th, mut rh, mut n) = (0.0f32, 0.0f32, 0.0f32, 0usize);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let f = compute_floor_slot(slots, c, cid, memos);
                if n % cols == 0 && n > 0 {
                    th += rh;
                    rh = 0.0;
                }
                mcw = mcw.max(f.w);
                rh = rh.max(f.h);
                n += 1;
            }
            if n > 0 {
                th += rh;
            }
            Size::new(
                mcw * cols as f32 + gap * (cols - 1) as f32,
                th + gap * n.div_ceil(cols).saturating_sub(1) as f32,
            )
        }
        ElKind::Stack | ElKind::Block | ElKind::Canvas(_) | ElKind::Spacer | ElKind::Memo(_, _) => {
            let mut acc = Size::new(0.0, 0.0);
            for (raw_i, c) in el.children.iter().enumerate() {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[raw_i];
                let f = compute_floor_slot(slots, c, cid, memos);
                acc = Size::new(acc.w.max(f.w), acc.h.max(f.h));
            }
            acc
        }
        _ => Size::new(0.0, 0.0),
    };
    let content = Size::new(
        if scroll_x { 0.0 } else { raw_content.w },
        if scroll_y { 0.0 } else { raw_content.h },
    );
    let mut fw = el
        .rare
        .as_deref()
        .and_then(|r| r.min_w)
        .map_or(content.w + pad[1] + pad[3], sanitize);
    let mut fh = el
        .rare
        .as_deref()
        .and_then(|r| r.min_h)
        .map_or(content.h + pad[0] + pad[2], sanitize);
    if el.shrink == 0.0 {
        if let Len::Px(v) = el.width {
            fw = fw.max(sanitize(v));
        }
        if let Len::Px(v) = el.height {
            fh = fh.max(sanitize(v));
        }
    }
    let out = Size::new(fw, fh);
    slots.slot_mut(slot_id).floor_cache = Some(out);
    out
}

fn pick_fits_child(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    env: LayoutEnv<'_>,
    avail: Size,
    c_avail: Size,
) -> Option<usize> {
    if el.children.is_empty() {
        return None;
    }
    for (i, c) in el.children.iter().enumerate() {
        let cid = slots.slot(slot_id).children[i];
        let s = measure_slot(
            slots,
            scratch,
            c,
            cid,
            env,
            Size::new(f32::INFINITY, avail.h),
            c_avail,
        );
        if s.w <= avail.w + 0.5 && s.h <= avail.h + 0.5 {
            return Some(i);
        }
    }
    Some(el.children.len() - 1)
}

/// Runs incremental slot-tree layout over `root_slot`.
///
/// Returns `((min_size, preferred_size), any_geometry_changed, ran_layout)`.
/// - When no slot has `DIRTY_LAYOUT | DIRTY_SUBTREE_LAYOUT` and viewport/text env are unchanged,
///   returns immediately in O(1) with `ran_layout = false`.
/// - When only descendants inside relayout boundaries are dirty, descends ONLY along the dirty path
///   without re-laying out ancestors or unrelated sibling subtrees.
#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_slots(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    root: &El,
    root_slot: SlotId,
    memos: &MemoStore,
    viewport: Size,
    default_font: Option<&Font>,
    theme: &Theme,
    scroll_offsets: &FastMap<Id, Vec2>,
    rects: &FastMap<Id, Rect>,
) -> ((Size, Size), bool, bool) {
    let (vw, vh) = (sanitize(viewport.w), sanitize(viewport.h));
    let vp_bits = [f32_bits(vw), f32_bits(vh)];
    let et_key = env_text_key(default_font, theme);
    let vp_changed = slots.last_viewport != Some(vp_bits);
    let env_changed = slots.last_env_text_key != et_key;

    if vp_changed || env_changed {
        let rs = slots.slot_mut(root_slot);
        rs.dirty.insert(DirtyFlags::DIRTY_LAYOUT);
        rs.clear_layout_caches();
    }

    let root_dirty = slots.slot(root_slot).dirty;
    if !root_dirty.intersects(DirtyFlags::ANY_LAYOUT) {
        slots.stats.layout_reused_slots += 1;
        return (slots.last_root_sizes, false, false);
    }

    let env = LayoutEnv {
        memos,
        viewport: Size::new(vw, vh),
        rects,
        default_font,
        theme,
        scroll_offsets,
    };

    scratch.grid_cws.clear();
    scratch.child_rects.clear();
    scratch.child_slots.clear();

    let mut any_geometry_changed = false;

    // Relayout-boundary partial descent: root's own layout is clean (and viewport/text env unchanged),
    // so only dirty relayout boundaries below need layout.
    if !root_dirty.contains(DirtyFlags::DIRTY_LAYOUT)
        && !vp_changed
        && !env_changed
        && let Some(root_in) = slots.slot(root_slot).layout_in
    {
        let (r, c_avail) = root_in.to_rect_and_c();
        layout_slot(
            slots,
            scratch,
            root,
            root_slot,
            r,
            c_avail,
            env,
            &mut any_geometry_changed,
        );
        return (slots.last_root_sizes, any_geometry_changed, true);
    }

    let root_el = memos.resolve(root);
    let min_sz = compute_floor_slot(slots, root_el, root_slot, memos);
    let pref_sz = measure_slot(
        slots,
        scratch,
        root_el,
        root_slot,
        env,
        Size::new(f32::INFINITY, f32::INFINITY),
        env.viewport,
    );
    let (w, h) = (
        clamp_w(root_el, resolve_len(root_el.width, vw, vw, vw)),
        clamp_h(root_el, resolve_len(root_el.height, vh, vh, vh)),
    );
    layout_slot(
        slots,
        scratch,
        root_el,
        root_slot,
        Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        },
        env.viewport,
        env,
        &mut any_geometry_changed,
    );
    slots.last_viewport = Some(vp_bits);
    slots.last_env_text_key = et_key;
    slots.last_root_sizes = (min_sz, pref_sz);
    ((min_sz, pref_sz), any_geometry_changed, true)
}

#[allow(clippy::too_many_arguments)]
fn layout_children(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    rects_base: usize,
    next_c: Size,
    env: LayoutEnv<'_>,
    any_geometry_changed: &mut bool,
) {
    let n = el.children.len();
    let slots_base = scratch.child_slots.len();
    scratch
        .child_slots
        .extend_from_slice(&slots.slot(slot_id).children);
    for i in 0..n {
        let cid = scratch.child_slots[slots_base + i];
        let c = env.memos.resolve(&el.children[i]);
        if c.overlay {
            layout_positioned_overlay(slots, scratch, c, cid, env, any_geometry_changed);
        } else {
            let r = scratch.child_rects[rects_base + i];
            layout_slot(slots, scratch, c, cid, r, next_c, env, any_geometry_changed);
        }
    }
    scratch.child_slots.truncate(slots_base);
}

#[allow(clippy::too_many_arguments)]
fn layout_slot(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    rect: Rect,
    c_avail: Size,
    env: LayoutEnv<'_>,
    any_geometry_changed: &mut bool,
) {
    let el = env.memos.resolve(el);
    let in_key = SlotLayoutIn::new(rect, c_avail);
    let (dirty, same_in, has_overlay_desc) = {
        let s = slots.slot(slot_id);
        (
            s.dirty,
            s.layout_in == Some(in_key),
            s.has_overlay_descendant,
        )
    };

    // O(1) clean subtree early return: neither this slot nor any descendant needs layout,
    // incoming constraints are identical, and no viewport-relative overlay hides inside.
    if !dirty.intersects(DirtyFlags::ANY_LAYOUT) && same_in && !has_overlay_desc {
        slots.stats.layout_reused_slots += 1;
        return;
    }

    // Relayout-boundary descent: this container's own layout is clean and its incoming rect
    // is unchanged; descend ONLY into children that have `ANY_LAYOUT`, using their retained `layout_in`!
    if !dirty.contains(DirtyFlags::DIRTY_LAYOUT) && same_in && !has_overlay_desc {
        slots.stats.layout_reused_slots += 1;
        let is_fits = matches!(el.kind, ElKind::Fits);
        let fits_chosen = slots.slot(slot_id).layout.fits_chosen;
        let slots_base = scratch.child_slots.len();
        scratch
            .child_slots
            .extend_from_slice(&slots.slot(slot_id).children);
        let n = el.children.len();
        for i in 0..n {
            let cid = scratch.child_slots[slots_base + i];
            if is_fits && fits_chosen != Some(i) {
                clear_unchosen_layout_dirty(slots, cid);
                continue;
            }
            let child_dirty = slots.slot(cid).dirty;
            if !child_dirty.intersects(DirtyFlags::ANY_LAYOUT) {
                continue;
            }
            let c = env.memos.resolve(&el.children[i]);
            if c.overlay {
                layout_positioned_overlay(slots, scratch, c, cid, env, any_geometry_changed);
            } else if let Some(cin) = slots.slot(cid).layout_in {
                let (cr, cc) = cin.to_rect_and_c();
                layout_slot(slots, scratch, c, cid, cr, cc, env, any_geometry_changed);
            }
        }
        scratch.child_slots.truncate(slots_base);
        slots.slot_mut(slot_id).dirty.remove(DirtyFlags::ANY_LAYOUT);
        return;
    }

    slots.stats.layout_computed_slots += 1;
    layout_slot_uncached(
        slots,
        scratch,
        el,
        slot_id,
        rect,
        c_avail,
        in_key,
        env,
        any_geometry_changed,
    );
}

/// Clears `ANY_LAYOUT` dirty flags, invalidates retained `layout_in`, and resets stale layout
/// rects on an unchosen `Fits` branch or un-laid-out leaf children so unchanged steady frames
/// stay O(1) clean and match a fresh layout bit-for-bit.
fn clear_unchosen_layout_dirty(slots: &mut SlotTree, slot_id: SlotId) {
    let s = slots.slot_mut(slot_id);
    if !s.dirty.intersects(DirtyFlags::ANY_LAYOUT)
        && s.layout_in.is_none()
        && s.layout.bit_eq(&SlotLayoutNode::default())
    {
        return;
    }
    s.dirty.remove(DirtyFlags::ANY_LAYOUT);
    s.layout_in = None;
    s.layout = SlotLayoutNode::default();
    let n = s.children.len();
    for i in 0..n {
        let cid = slots.slot(slot_id).children[i];
        clear_unchosen_layout_dirty(slots, cid);
    }
}

fn commit_slot_layout(
    slots: &mut SlotTree,
    slot_id: SlotId,
    new_layout: SlotLayoutNode,
    in_key: SlotLayoutIn,
    any_geometry_changed: &mut bool,
) -> bool {
    let (changed, parent, fits_changed) = {
        let s = slots.slot_mut(slot_id);
        let had_prev = s.layout_in.is_some();
        let changed = !had_prev || !s.layout.bit_eq(&new_layout);
        let fits_changed = s.layout.fits_chosen != new_layout.fits_chosen;
        s.layout = new_layout;
        s.target_rect = new_layout.rect;
        s.layout_in = Some(in_key);
        s.dirty.remove(DirtyFlags::ANY_LAYOUT);
        if changed {
            s.dirty
                .insert(DirtyFlags::DIRTY_PAINT.union(DirtyFlags::DIRTY_HIT));
        }
        (changed, s.parent, fits_changed)
    };
    if changed {
        *any_geometry_changed = true;
        slots.mark_ancestors(
            parent,
            DirtyFlags::DIRTY_SUBTREE_PAINT.union(DirtyFlags::DIRTY_SUBTREE_HIT),
        );
    }
    if fits_changed && let Some(chosen) = new_layout.fits_chosen {
        let cid = slots.slot(slot_id).children.get(chosen).copied();
        if let Some(cid) = cid {
            slots
                .slot_mut(cid)
                .dirty
                .insert(DirtyFlags::DIRTY_PAINT.union(DirtyFlags::DIRTY_HIT));
        }
    }
    changed
}

#[allow(clippy::too_many_arguments)]
fn layout_slot_uncached(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    rect: Rect,
    c_avail: Size,
    in_key: SlotLayoutIn,
    env: LayoutEnv<'_>,
    any_geometry_changed: &mut bool,
) {
    let nudge = el.rare.as_deref().map_or((0.0, 0.0), |r| r.nudge);
    let rect = Rect {
        x: rect.x + nudge.0,
        y: rect.y + nudge.1,
        ..rect
    };
    let (pad, gap) = (el.pad.map(sanitize), sanitize(el.gap));
    let (inner_x, inner_y) = (rect.x + pad[3], rect.y + pad[0]);
    let (inner_w, inner_h) = (
        (rect.w - pad[1] - pad[3]).max(0.0),
        (rect.h - pad[0] - pad[2]).max(0.0),
    );
    let inner_avail = Size::new(inner_w, inner_h);
    let next_c = Size::new(
        if el.width != Len::Fit {
            inner_w
        } else {
            c_avail.w
        },
        if el.height != Len::Fit {
            inner_h
        } else {
            c_avail.h
        },
    );

    if matches!(el.kind, ElKind::Row) && el_wrap(el) {
        let rects_base = scratch.child_rects.len();
        scratch
            .child_rects
            .resize(rects_base + el.children.len(), Rect::default());
        scratch.wrap_items.clear();
        scratch.wrap_lines.clear();
        let (mut line_start, mut cur_w) = (0usize, 0.0f32);
        for (idx, c) in el.children.iter().enumerate() {
            let c = env.memos.resolve(c);
            if c.overlay {
                continue;
            }
            let cid = slots.slot(slot_id).children[idx];
            let m = measure_slot(slots, scratch, c, cid, env, inner_avail, next_c);
            let cw = clamp_w(c, c.basis.map_or(m.w, sanitize));
            if scratch.wrap_items.len() > line_start && cur_w + gap + cw > inner_w + 0.5 {
                scratch
                    .wrap_lines
                    .push((line_start, scratch.wrap_items.len()));
                (line_start, cur_w) = (scratch.wrap_items.len(), 0.0);
            }
            cur_w += if scratch.wrap_items.len() == line_start {
                cw
            } else {
                gap + cw
            };
            scratch.wrap_items.push((idx, Size::new(cw, m.h)));
        }
        if scratch.wrap_items.len() > line_start {
            scratch
                .wrap_lines
                .push((line_start, scratch.wrap_items.len()));
        }
        let mut y = inner_y;
        let row_gap = el
            .rare
            .as_deref()
            .and_then(|r| r.line_gap)
            .map_or(gap, sanitize);
        let parent_align = el.align.unwrap_or(if el_centered(el) {
            Align::Center
        } else {
            Align::Start
        });
        let (scroll_x, scroll_y) = el.resolved_scroll_axes();
        let mut content_w = 0.0f32;
        for li in 0..scratch.wrap_lines.len() {
            let (s, e) = scratch.wrap_lines[li];
            let count = e - s;
            let line_h = scratch.wrap_items[s..e]
                .iter()
                .fold(0.0f32, |m, it| m.max(it.1.h));
            let used_w: f32 = scratch.wrap_items[s..e]
                .iter()
                .map(|it| it.1.w)
                .sum::<f32>()
                + gap * count.saturating_sub(1) as f32;
            let extra_w = (inner_w - used_w).max(0.0);
            let total_grow: f32 = scratch.wrap_items[s..e]
                .iter()
                .map(|&(idx, _)| sanitize(env.memos.resolve(&el.children[idx]).grow))
                .sum();
            let mut x = inner_x;
            for k in s..e {
                let (idx, sz) = scratch.wrap_items[k];
                let c = env.memos.resolve(&el.children[idx]);
                let g = sanitize(c.grow);
                let w = if total_grow > 0.0 && g > 0.0 {
                    clamp_w(c, sz.w + extra_w * (g / total_grow))
                } else {
                    sz.w
                };
                let eff_a = c
                    .align_self
                    .or(if el_centered(c) {
                        Some(Align::Center)
                    } else {
                        None
                    })
                    .unwrap_or(parent_align);
                let h = if eff_a == Align::Stretch && matches!(c.height, Len::Fit) {
                    clamp_h(c, line_h)
                } else {
                    sz.h
                };
                let y_off = align_off(line_h, h, eff_a);
                scratch.child_rects[rects_base + idx] = Rect {
                    x,
                    y: y + y_off,
                    w,
                    h,
                };
                x += w + gap;
            }
            content_w = content_w.max((x - inner_x - gap).max(0.0));
            y += line_h + row_gap;
        }
        let content_h = (y - inner_y - row_gap).max(0.0);
        if scroll_x || scroll_y {
            let raw = el
                .id
                .and_then(|id| env.scroll_offsets.get(&id).copied())
                .unwrap_or(Vec2::ZERO);
            let sx = if scroll_x {
                raw.x.clamp(0.0, (content_w - inner_w).max(0.0))
            } else {
                0.0
            };
            let sy = if scroll_y {
                raw.y.clamp(0.0, (content_h - inner_h).max(0.0))
            } else {
                0.0
            };
            if sx != 0.0 || sy != 0.0 {
                for &(idx, _) in &scratch.wrap_items {
                    scratch.child_rects[rects_base + idx].x -= sx;
                    scratch.child_rects[rects_base + idx].y -= sy;
                }
            }
        }
        commit_slot_layout(
            slots,
            slot_id,
            SlotLayoutNode {
                rect,
                fits_chosen: None,
                content_w: if scroll_x { content_w } else { inner_w },
                content_h,
            },
            in_key,
            any_geometry_changed,
        );
        layout_children(
            slots,
            scratch,
            el,
            slot_id,
            rects_base,
            next_c,
            env,
            any_geometry_changed,
        );
        scratch.child_rects.truncate(rects_base);
        return;
    }

    let is_row = matches!(el.kind, ElKind::Row);
    if is_row || matches!(el.kind, ElKind::Col) {
        let rects_base = scratch.child_rects.len();
        scratch
            .child_rects
            .resize(rects_base + el.children.len(), Rect::default());
        scratch.flow_indices.clear();
        for (i, c) in el.children.iter().enumerate() {
            if !env.memos.resolve(c).overlay {
                scratch.flow_indices.push(i);
            }
        }
        let (scroll_x, scroll_y) = el.resolved_scroll_axes();
        let (n, is_scroll_main, is_scroll_cross) = (
            scratch.flow_indices.len(),
            if is_row { scroll_x } else { scroll_y },
            if is_row { scroll_y } else { scroll_x },
        );
        let child_avail = Size::new(
            if scroll_x { f32::INFINITY } else { inner_w },
            if scroll_y { f32::INFINITY } else { inner_h },
        );
        let (main_avail, cross_avail) = if is_row {
            (inner_w, inner_h)
        } else {
            (inner_h, inner_w)
        };
        let (main_c, cross_c) = if is_row {
            (next_c.w, next_c.h)
        } else {
            (next_c.h, next_c.w)
        };
        let total_gaps = gap * n.saturating_sub(1) as f32;

        scratch.measured.clear();
        scratch.bases.clear();
        scratch.grows.clear();
        scratch.shrinks.clear();
        for fi in 0..n {
            let orig_i = scratch.flow_indices[fi];
            let c = env.memos.resolve(&el.children[orig_i]);
            let cid = slots.slot(slot_id).children[orig_i];
            let m = measure_slot(slots, scratch, c, cid, env, child_avail, next_c);
            scratch.measured.push(m);
            let (main_len, m_main, g) = (
                if is_row { c.width } else { c.height },
                if is_row { m.w } else { m.h },
                sanitize(c.grow),
            );
            let raw_base = c.basis.map_or_else(
                || match main_len {
                    Len::Fill if !is_scroll_main => 0.0,
                    Len::Fit => m_main,
                    _ if !is_scroll_main => resolve_len(main_len, main_avail, main_c, m_main),
                    _ => m_main,
                },
                sanitize,
            );
            let base = if is_row {
                clamp_w(c, raw_base)
            } else {
                clamp_h(c, raw_base)
            };
            scratch.bases.push(base);
            scratch.grows.push(if is_scroll_main {
                0.0
            } else if g > 0.0 {
                g
            } else if main_len == Len::Fill {
                1.0
            } else {
                0.0
            });
            scratch.shrinks.push(if is_scroll_main {
                0.0
            } else {
                sanitize(c.shrink) * base
            });
        }

        let free = main_avail - (scratch.bases.iter().sum::<f32>() + total_gaps);
        if !is_scroll_main && free.abs() > 1e-4 {
            let growing = free > 0.0;
            let floors_h: Option<Vec<f32>> = (!growing && !is_row).then(|| {
                (0..n)
                    .map(|i| {
                        content_floor_h(
                            &el.children[scratch.flow_indices[i]],
                            env.default_font,
                            env.theme,
                            env.memos,
                        )
                        .min(scratch.bases[i])
                    })
                    .collect()
            });
            scratch.frozen.clear();
            scratch.frozen.extend(
                (if growing {
                    &scratch.grows
                } else {
                    &scratch.shrinks
                })
                .iter()
                .map(|&w| w <= 0.0),
            );
            loop {
                let diff = main_avail - (scratch.bases.iter().sum::<f32>() + total_gaps);
                let weights = if growing {
                    &scratch.grows
                } else {
                    &scratch.shrinks
                };
                let total_w: f32 = (0..n)
                    .filter(|&i| !scratch.frozen[i])
                    .map(|i| weights[i])
                    .sum();
                if (growing && diff <= 1e-4) || (!growing && diff >= -1e-4) || total_w <= 0.0 {
                    break;
                }
                let mut any_clamped = false;
                for i in 0..n {
                    if scratch.frozen[i] {
                        continue;
                    }
                    let c = env.memos.resolve(&el.children[scratch.flow_indices[i]]);
                    let w = if growing {
                        scratch.grows[i]
                    } else {
                        scratch.shrinks[i]
                    };
                    let target = scratch.bases[i] + diff * (w / total_w);
                    let floor = floors_h.as_ref().map_or(0.0, |f| f[i]);
                    let clamped = if is_row {
                        clamp_w(c, target.max(0.0))
                    } else {
                        clamp_h(c, target.max(floor))
                    };
                    if (clamped - target).abs() > 1e-4 {
                        (scratch.bases[i], scratch.frozen[i], any_clamped) = (clamped, true, true);
                    }
                }
                if !any_clamped {
                    for i in 0..n {
                        if !scratch.frozen[i] {
                            let w = if growing {
                                scratch.grows[i]
                            } else {
                                scratch.shrinks[i]
                            };
                            scratch.bases[i] = (scratch.bases[i] + diff * (w / total_w))
                                .max(floors_h.as_ref().map_or(0.0, |f| f[i]));
                        }
                    }
                    break;
                }
            }
        }

        if is_row {
            let row_cross_avail = if scroll_y { f32::INFINITY } else { cross_avail };
            for i in 0..n {
                let orig_i = scratch.flow_indices[i];
                let c = env.memos.resolve(&el.children[orig_i]);
                if c.height == Len::Fit
                    && (el_wrap_text(c)
                        || el_wrap(c)
                        || matches!(
                            c.kind,
                            ElKind::Fits | ElKind::Grid(_) | ElKind::Col | ElKind::Row
                        ))
                {
                    let b = scratch.bases[i];
                    let cid = slots.slot(slot_id).children[orig_i];
                    scratch.measured[i] = measure_slot(
                        slots,
                        scratch,
                        c,
                        cid,
                        env,
                        Size::new(b, row_cross_avail),
                        next_c,
                    );
                }
            }
        }

        let final_used: f32 = scratch.bases.iter().sum::<f32>() + total_gaps;
        let rem = (main_avail - final_used).max(0.0);
        let (mut cursor, step_gap) = match el.justify.unwrap_or(if el_centered(el) {
            Justify::Center
        } else {
            Justify::Start
        }) {
            Justify::Start => (0.0, gap),
            Justify::Center => (rem * 0.5, gap),
            Justify::End => (rem, gap),
            Justify::SpaceBetween => (
                0.0,
                if n > 1 {
                    gap + rem / (n - 1) as f32
                } else {
                    0.0
                },
            ),
            Justify::SpaceAround => {
                let ex = rem / n.max(1) as f32;
                (ex * 0.5, gap + ex)
            }
            Justify::SpaceEvenly => {
                let ex = rem / (n + 1) as f32;
                (ex, gap + ex)
            }
        };

        let parent_align = el.align.unwrap_or(if el_centered(el) {
            Align::Center
        } else {
            Align::Stretch
        });
        scratch.cross_sizes.clear();
        let mut max_ascent = 0.0f32;
        let mut max_cross = 0.0f32;
        for i in 0..n {
            let (c, c_main) = (
                env.memos.resolve(&el.children[scratch.flow_indices[i]]),
                scratch.bases[i],
            );
            let (cross_len, m_cross) = if is_row {
                (c.height, scratch.measured[i].h)
            } else {
                (c.width, scratch.measured[i].w)
            };
            let eff_align = c
                .align_self
                .or(if el_centered(c) {
                    Some(Align::Center)
                } else {
                    None
                })
                .unwrap_or(parent_align);
            let raw_cross = match cross_len {
                Len::Fit => {
                    if let Some(r) = c
                        .rare
                        .as_deref()
                        .and_then(|r| r.aspect)
                        .filter(|r| r.is_finite() && *r > 0.0)
                    {
                        if is_row { c_main / r } else { c_main * r }
                    } else if eff_align == Align::Stretch
                        && (el.align == Some(Align::Stretch)
                            || c.is_container()
                            || c.align_self == Some(Align::Stretch))
                    {
                        if is_scroll_cross {
                            cross_avail.max(m_cross)
                        } else {
                            cross_avail
                        }
                    } else {
                        m_cross
                    }
                }
                _ => resolve_len(cross_len, cross_avail, cross_c, m_cross),
            };
            let c_cross = if is_row {
                clamp_h(c, raw_cross)
            } else {
                clamp_w(c, raw_cross)
            };
            if is_row && eff_align == Align::Baseline {
                max_ascent = max_ascent.max(el_ascent(c, c_cross, env.default_font, env.theme));
            }
            max_cross = max_cross.max(c_cross);
            scratch.cross_sizes.push((c_cross, eff_align));
        }
        let (content_w, content_h) = if is_row {
            (final_used, if scroll_y { max_cross } else { inner_h })
        } else {
            (if scroll_x { max_cross } else { inner_w }, final_used)
        };
        let raw_off = if scroll_x || scroll_y {
            el.id
                .and_then(|id| env.scroll_offsets.get(&id).copied())
                .unwrap_or(Vec2::ZERO)
        } else {
            Vec2::ZERO
        };
        let sx = if scroll_x {
            raw_off.x.clamp(0.0, (content_w - inner_w).max(0.0))
        } else {
            0.0
        };
        let sy = if scroll_y {
            raw_off.y.clamp(0.0, (content_h - inner_h).max(0.0))
        } else {
            0.0
        };
        for i in 0..n {
            let idx = scratch.flow_indices[i];
            let (c, c_main, (c_cross, eff_align)) = (
                env.memos.resolve(&el.children[idx]),
                scratch.bases[i],
                scratch.cross_sizes[i],
            );
            let cross_off = if is_row && eff_align == Align::Baseline {
                (max_ascent - el_ascent(c, c_cross, env.default_font, env.theme))
                    .clamp(0.0, (cross_avail - c_cross).max(0.0))
            } else {
                align_off(cross_avail, c_cross, eff_align)
            };
            scratch.child_rects[rects_base + idx] = if is_row {
                Rect {
                    x: inner_x + cursor - sx,
                    y: inner_y + cross_off - sy,
                    w: c_main,
                    h: c_cross,
                }
            } else {
                Rect {
                    x: inner_x + cross_off - sx,
                    y: inner_y + cursor - sy,
                    w: c_cross,
                    h: c_main,
                }
            };
            cursor += c_main + step_gap;
        }
        commit_slot_layout(
            slots,
            slot_id,
            SlotLayoutNode {
                rect,
                fits_chosen: None,
                content_w,
                content_h,
            },
            in_key,
            any_geometry_changed,
        );
        layout_children(
            slots,
            scratch,
            el,
            slot_id,
            rects_base,
            next_c,
            env,
            any_geometry_changed,
        );
        scratch.child_rects.truncate(rects_base);
        return;
    }

    match &el.kind {
        ElKind::Stack | ElKind::Block => {
            let align = el.align.unwrap_or(if el_centered(el) {
                Align::Center
            } else {
                Align::Start
            });
            let justify = el.justify.unwrap_or(if el_centered(el) {
                Justify::Center
            } else {
                Justify::Start
            });
            let (scroll_x, scroll_y) = el.resolved_scroll_axes();
            let child_avail = Size::new(
                if scroll_x { f32::INFINITY } else { inner_w },
                if scroll_y { f32::INFINITY } else { inner_h },
            );
            let rects_base = scratch.child_rects.len();
            scratch
                .child_rects
                .resize(rects_base + el.children.len(), Rect::default());
            let (mut content_w, mut content_h) = (0.0f32, 0.0f32);
            for (i, c) in el.children.iter().enumerate() {
                let c = env.memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let cid = slots.slot(slot_id).children[i];
                let m = measure_slot(slots, scratch, c, cid, env, child_avail, next_c);
                let (ax, ay) = if let Some((x, y)) = c.rare.as_deref().and_then(|r| r.anchor) {
                    (Some(x), y)
                } else {
                    (
                        None,
                        c.align_self
                            .or(if el_centered(c) {
                                Some(Align::Center)
                            } else {
                                None
                            })
                            .unwrap_or(align),
                    )
                };
                let raw_w = if ax == Some(Align::Stretch) && matches!(c.width, Len::Fit) {
                    if scroll_x { inner_w.max(m.w) } else { inner_w }
                } else {
                    resolve_len(c.width, inner_w, next_c.w, m.w)
                };
                let raw_h = if ay == Align::Stretch && matches!(c.height, Len::Fit) {
                    if scroll_y { inner_h.max(m.h) } else { inner_h }
                } else {
                    resolve_len(c.height, inner_h, next_c.h, m.h)
                };
                let (cw, ch) = (clamp_w(c, raw_w), clamp_h(c, raw_h));
                let x_off = match ax {
                    Some(x_align) => align_off(inner_w, cw, x_align),
                    None => justify_off(
                        inner_w,
                        cw,
                        if el_centered(c) {
                            Justify::Center
                        } else {
                            justify
                        },
                    ),
                };
                let y_off = align_off(inner_h, ch, ay);
                let cnudge = c.rare.as_deref().map_or((0.0, 0.0), |r| r.nudge);
                content_w = content_w.max((x_off + cnudge.0 + cw).max(0.0));
                content_h = content_h.max((y_off + cnudge.1 + ch).max(0.0));
                scratch.child_rects[rects_base + i] = Rect {
                    x: inner_x + x_off,
                    y: inner_y + y_off,
                    w: cw,
                    h: ch,
                };
            }
            let (out_cw, out_ch) = (
                if scroll_x { content_w } else { inner_w },
                if scroll_y { content_h } else { inner_h },
            );
            if scroll_x || scroll_y {
                let raw = el
                    .id
                    .and_then(|id| env.scroll_offsets.get(&id).copied())
                    .unwrap_or(Vec2::ZERO);
                let sx = if scroll_x {
                    raw.x.clamp(0.0, (content_w - inner_w).max(0.0))
                } else {
                    0.0
                };
                let sy = if scroll_y {
                    raw.y.clamp(0.0, (content_h - inner_h).max(0.0))
                } else {
                    0.0
                };
                if sx != 0.0 || sy != 0.0 {
                    for (i, c) in el.children.iter().enumerate() {
                        if !env.memos.resolve(c).overlay {
                            scratch.child_rects[rects_base + i].x -= sx;
                            scratch.child_rects[rects_base + i].y -= sy;
                        }
                    }
                }
            }
            commit_slot_layout(
                slots,
                slot_id,
                SlotLayoutNode {
                    rect,
                    fits_chosen: None,
                    content_w: out_cw,
                    content_h: out_ch,
                },
                in_key,
                any_geometry_changed,
            );
            layout_children(
                slots,
                scratch,
                el,
                slot_id,
                rects_base,
                next_c,
                env,
                any_geometry_changed,
            );
            scratch.child_rects.truncate(rects_base);
        }
        ElKind::Grid(cols) => {
            let (scroll_x, scroll_y) = el.resolved_scroll_axes();
            let cell_h = if scroll_y { f32::INFINITY } else { inner_h };
            let cols = eff_grid_cols(el, *cols, inner_w);
            let rects_base = scratch.child_rects.len();
            scratch
                .child_rects
                .resize(rects_base + el.children.len(), Rect::default());
            let cws_base = grid_col_widths(
                slots,
                scratch,
                el,
                slot_id,
                env,
                cols,
                Size::new(inner_w, inner_h),
                gap,
                next_c,
            );
            scratch.flow_indices.clear();
            for (i, c) in el.children.iter().enumerate() {
                if !env.memos.resolve(c).overlay {
                    scratch.flow_indices.push(i);
                }
            }
            let (n, rows) = (
                scratch.flow_indices.len(),
                scratch.flow_indices.len().div_ceil(cols),
            );
            scratch.grid_row_h.clear();
            scratch.grid_row_h.resize(rows, 0.0);
            scratch.measured.clear();
            for pos in 0..n {
                let cw = scratch.grid_cws[cws_base + pos % cols];
                let orig_i = scratch.flow_indices[pos];
                let cid = slots.slot(slot_id).children[orig_i];
                let m = measure_slot(
                    slots,
                    scratch,
                    &el.children[orig_i],
                    cid,
                    env,
                    Size::new(cw, cell_h),
                    next_c,
                );
                scratch.measured.push(m);
                let rh = &mut scratch.grid_row_h[pos / cols];
                *rh = rh.max(m.h);
            }
            if rows == 1 && !scroll_y && inner_h.is_finite() {
                let wants_fill = (0..n).any(|pos| {
                    let c = env.memos.resolve(&el.children[scratch.flow_indices[pos]]);
                    c.grow > 0.0 || matches!(c.height, Len::Fill | Len::Pct(_))
                });
                if wants_fill && scratch.grid_row_h[0] < inner_h {
                    scratch.grid_row_h[0] = inner_h;
                }
                if scratch.grid_row_h[0] > inner_h {
                    let all_overflow_shrinkable = (0..n).all(|pos| {
                        let m = scratch.measured[pos];
                        if m.h <= inner_h {
                            return true;
                        }
                        let c = env.memos.resolve(&el.children[scratch.flow_indices[pos]]);
                        !matches!(c.height, Len::Px(px) if px > inner_h)
                            && c.rare
                                .as_deref()
                                .and_then(|r| r.min_h)
                                .is_none_or(|mn| mn <= inner_h)
                            && (c.shrink > 0.0 || c.grow > 0.0)
                    });
                    if all_overflow_shrinkable {
                        scratch.grid_row_h[0] = inner_h;
                    }
                }
            }
            let align = el.align.unwrap_or(if el_centered(el) {
                Align::Center
            } else {
                Align::Stretch
            });
            let justify = el.justify.unwrap_or(if el_centered(el) {
                Justify::Center
            } else {
                Justify::Start
            });
            let row_gap = el
                .rare
                .as_deref()
                .and_then(|r| r.line_gap)
                .map_or(gap, sanitize);
            let content_w = scratch.grid_cws[cws_base..cws_base + cols]
                .iter()
                .sum::<f32>()
                + gap * cols.saturating_sub(1) as f32;
            let content_h =
                scratch.grid_row_h.iter().sum::<f32>() + row_gap * rows.saturating_sub(1) as f32;
            let raw_off = if scroll_x || scroll_y {
                el.id
                    .and_then(|id| env.scroll_offsets.get(&id).copied())
                    .unwrap_or(Vec2::ZERO)
            } else {
                Vec2::ZERO
            };
            let sx = if scroll_x {
                raw_off.x.clamp(0.0, (content_w - inner_w).max(0.0))
            } else {
                0.0
            };
            let sy = if scroll_y {
                raw_off.y.clamp(0.0, (content_h - inner_h).max(0.0))
            } else {
                0.0
            };
            let (mut x, mut y) = (inner_x, inner_y);
            for pos in 0..n {
                let idx = scratch.flow_indices[pos];
                let (c, r, col_idx, m) = (
                    env.memos.resolve(&el.children[idx]),
                    pos / cols,
                    pos % cols,
                    scratch.measured[pos],
                );
                if pos > 0 {
                    if col_idx == 0 {
                        x = inner_x;
                        y += scratch.grid_row_h[r - 1] + row_gap;
                    } else {
                        x += scratch.grid_cws[cws_base + col_idx - 1] + gap;
                    }
                }
                let (col_w, row_h) = (scratch.grid_cws[cws_base + col_idx], scratch.grid_row_h[r]);
                let eff_j = if el_centered(c) {
                    Justify::Center
                } else {
                    justify
                };
                let eff_a = c
                    .align_self
                    .or(if el_centered(c) {
                        Some(Align::Center)
                    } else {
                        None
                    })
                    .unwrap_or(align);
                let raw_w = match c.width {
                    Len::Fit => {
                        if eff_j == Justify::Start && !el_centered(c) && el.justify.is_none() {
                            col_w
                        } else {
                            m.w.min(col_w)
                        }
                    }
                    _ => resolve_len(c.width, col_w, next_c.w, m.w),
                };
                let raw_h = match c.height {
                    Len::Fit => {
                        if eff_a == Align::Stretch {
                            row_h
                        } else {
                            m.h
                        }
                    }
                    _ => resolve_len(c.height, row_h, next_c.h, m.h),
                };
                let (cw, ch) = (clamp_w(c, raw_w), clamp_h(c, raw_h));
                scratch.child_rects[rects_base + idx] = Rect {
                    x: x + justify_off(col_w, cw, eff_j) - sx,
                    y: y + align_off(row_h, ch, eff_a) - sy,
                    w: cw,
                    h: ch,
                };
            }
            scratch.grid_cws.truncate(cws_base);
            commit_slot_layout(
                slots,
                slot_id,
                SlotLayoutNode {
                    rect,
                    fits_chosen: None,
                    content_w: if scroll_x { content_w } else { inner_w },
                    content_h,
                },
                in_key,
                any_geometry_changed,
            );
            layout_children(
                slots,
                scratch,
                el,
                slot_id,
                rects_base,
                next_c,
                env,
                any_geometry_changed,
            );
            scratch.child_rects.truncate(rects_base);
        }
        ElKind::Fits => {
            let chosen = pick_fits_child(slots, scratch, el, slot_id, env, inner_avail, next_c);
            commit_slot_layout(
                slots,
                slot_id,
                SlotLayoutNode {
                    rect,
                    fits_chosen: chosen,
                    content_w: inner_w,
                    content_h: inner_h,
                },
                in_key,
                any_geometry_changed,
            );
            let slots_base = scratch.child_slots.len();
            scratch
                .child_slots
                .extend_from_slice(&slots.slot(slot_id).children);
            for (i, child_el) in el.children.iter().enumerate() {
                let cid = scratch.child_slots[slots_base + i];
                if chosen == Some(i) {
                    let c = env.memos.resolve(child_el);
                    let m = measure_slot(slots, scratch, c, cid, env, inner_avail, next_c);
                    let crect = Rect {
                        x: inner_x,
                        y: inner_y,
                        w: clamp_w(c, resolve_len(c.width, inner_w, next_c.w, m.w)),
                        h: clamp_h(c, resolve_len(c.height, inner_h, next_c.h, m.h)),
                    };
                    layout_slot(
                        slots,
                        scratch,
                        c,
                        cid,
                        crect,
                        next_c,
                        env,
                        any_geometry_changed,
                    );
                } else {
                    clear_unchosen_layout_dirty(slots, cid);
                }
            }
            scratch.child_slots.truncate(slots_base);
        }
        _ => {
            commit_slot_layout(
                slots,
                slot_id,
                SlotLayoutNode {
                    rect,
                    fits_chosen: None,
                    content_w: inner_w,
                    content_h: inner_h,
                },
                in_key,
                any_geometry_changed,
            );
            let n = slots.slot(slot_id).children.len();
            if n > 0 {
                for i in 0..n {
                    let cid = slots.slot(slot_id).children[i];
                    clear_unchosen_layout_dirty(slots, cid);
                }
            }
        }
    }
}

fn layout_positioned_overlay(
    slots: &mut SlotTree,
    scratch: &mut LayoutScratch,
    el: &El,
    slot_id: SlotId,
    env: LayoutEnv<'_>,
    any_geometry_changed: &mut bool,
) {
    let el = env.memos.resolve(el);
    let m = measure_slot(slots, scratch, el, slot_id, env, env.viewport, env.viewport);
    let (mut w, h) = (
        clamp_w(
            el,
            resolve_len(el.width, env.viewport.w, env.viewport.w, m.w),
        ),
        clamp_h(
            el,
            resolve_len(el.height, env.viewport.h, env.viewport.h, m.h),
        ),
    );
    let r = if let Some(pin) = el.rare.as_deref().and_then(|r| r.pin_to.as_ref())
        && let Some(anchor) = match &pin.anchor {
            morf_layout::PinAnchor::Id(id) => env.rects.get(&Id::of(id)).copied(),
            morf_layout::PinAnchor::Rect(rect) => Some(*rect),
        } {
        if pin.match_width {
            w = clamp_w(el, anchor.w);
        }
        morf_layout::resolve_pin_rect(
            anchor,
            Size::new(w, h),
            env.viewport,
            pin.edge,
            pin.align,
            pin.gap,
        )
    } else {
        let (ox, oy) = el
            .rare
            .as_deref()
            .and_then(|r| r.overlay_pos)
            .unwrap_or((0.0, 0.0));
        Rect {
            x: sanitize(ox).clamp(0.0, (env.viewport.w - w).max(0.0)),
            y: sanitize(oy).clamp(0.0, (env.viewport.h - h).max(0.0)),
            w,
            h,
        }
    };
    layout_slot(
        slots,
        scratch,
        el,
        slot_id,
        r,
        env.viewport,
        env,
        any_geometry_changed,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{block, col, grid, row};
    use crate::slot_tree::ReconcileEnv;

    fn dump_slot_tree(slots: &SlotTree, id: SlotId, out: &mut String) {
        let s = slots.slot(id);
        let n = s.layout;
        use std::fmt::Write;
        let _ = write!(
            out,
            "[{:08x},{:08x},{:08x},{:08x}|{:08x},{:08x}|{:?}]",
            f32_bits(n.rect.x),
            f32_bits(n.rect.y),
            f32_bits(n.rect.w),
            f32_bits(n.rect.h),
            f32_bits(n.content_w),
            f32_bits(n.content_h),
            n.fits_chosen,
        );
        if s.is_fits {
            if let Some(ch) = n.fits_chosen
                && let Some(&cid) = s.children.get(ch)
            {
                dump_slot_tree(slots, cid, out);
            }
        } else {
            for &cid in &s.children {
                dump_slot_tree(slots, cid, out);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_layout(
        slots: &mut SlotTree,
        scratch: &mut LayoutScratch,
        root: &El,
        viewport: Size,
        default_font: Option<&Font>,
        theme: &Theme,
        scroll_offsets: &FastMap<Id, Vec2>,
        rects: &FastMap<Id, Rect>,
    ) -> ((Size, Size), String, bool) {
        let memos = MemoStore::default();
        let et = env_text_key(default_font, theme);
        slots.begin_frame_stats();
        let env = ReconcileEnv {
            memos: &memos,
            rects,
            scroll_offsets,
            hovered_scrollbar: None,
            active_scrollbar: None,
            default_font,
            theme,
            theme_gen: 0,
            env_text_key: et,
            cache_sized: false,
        };
        let rid = slots.reconcile(root, &env);
        let (sizes, geom_changed, _) = layout_slots(
            slots,
            scratch,
            root,
            rid,
            &memos,
            viewport,
            default_font,
            theme,
            scroll_offsets,
            rects,
        );
        let mut dump = String::new();
        dump_slot_tree(slots, rid, &mut dump);
        (sizes, dump, geom_changed)
    }

    #[test]
    fn internal_measure_and_grid_cols_guard_non_finite() {
        for bad in [0.0, -5.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                crate::dsl::measure_text_with_face(None, "abc", bad, &[]),
                Size::new(0.0, 0.0)
            );
            assert_eq!(
                eff_grid_cols(&grid(2, [block(10.0, 10.0)]).min_col(bad), 2, 100.0),
                2
            );
        }
        assert_eq!(
            eff_grid_cols(
                &grid(1, [block(10.0, 10.0), block(10.0, 10.0)])
                    .min_col(1e-30)
                    .w(200.0),
                1,
                200.0
            ),
            2
        );
        assert_eq!(
            eff_grid_cols(
                &grid(2, [block(10.0, 10.0), block(10.0, 10.0)]).min_col(40.0),
                2,
                f32::INFINITY
            ),
            2
        );
        let mut slots = SlotTree::default();
        let mut scratch = LayoutScratch::default();
        let root = block(10.0, 10.0).min_w(f32::NAN).max_w(f32::NEG_INFINITY);
        let theme = Theme::from_look(morf_theme::Look::StudioDark);
        let ((min_sz, pref_sz), _, _) = run_layout(
            &mut slots,
            &mut scratch,
            &root,
            Size::new(100.0, 100.0),
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        assert!(min_sz.w.is_finite() && pref_sz.w.is_finite());
    }

    /// Everything a layout reads, so one can be changed at a time.
    #[derive(Clone)]
    struct Inputs {
        root: El,
        viewport: Size,
        font: Option<Font>,
        theme: Theme,
        scroll: FastMap<Id, Vec2>,
        rects: FastMap<Id, Rect>,
    }

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n.max(1)
        }
        fn px(&mut self) -> f32 {
            (self.below(120) + 4) as f32
        }
    }

    fn rand_tree(r: &mut Rng, depth: u32, ids: &mut u32) -> El {
        let leaf = depth == 0 || r.below(3) == 0;
        let mut el = if leaf {
            match r.below(3) {
                0 => crate::dsl::text(["Gain", "Mix", "Low cut 120 Hz", "W"][r.below(4) as usize]),
                1 => crate::dsl::spacer(),
                _ => block(r.px(), r.px()),
            }
        } else {
            let kids: Vec<El> = (0..1 + r.below(4))
                .map(|_| rand_tree(r, depth - 1, ids))
                .collect();
            match r.below(5) {
                0 => crate::dsl::row(kids),
                1 => crate::dsl::col(kids),
                2 => crate::dsl::stack(kids),
                3 => grid(1 + r.below(3) as usize, kids),
                _ => crate::dsl::fits(kids),
            }
        };
        if r.below(2) == 0 {
            el.pad = [
                r.below(9) as f32,
                r.below(9) as f32,
                r.below(9) as f32,
                r.below(9) as f32,
            ];
            el.gap = r.below(9) as f32;
        }
        if r.below(3) == 0 {
            el.width = [Len::Fill, Len::Pct(50.0), Len::Px(r.px()), Len::Fit][r.below(4) as usize];
        }
        if r.below(4) == 0 {
            el.grow = r.below(3) as f32;
        }
        if r.below(5) == 0 {
            el.scroll = true;
            el.height = Len::Px(r.px());
        }
        *ids += 1;
        el.id = Some(Id::from(format!("n{ids}")));
        el
    }

    fn count_els(el: &El) -> u64 {
        1 + el.children.iter().map(count_els).sum::<u64>()
    }

    fn nth_el<'a>(el: &'a mut El, n: &mut u64) -> Option<&'a mut El> {
        if *n == 0 {
            return Some(el);
        }
        *n -= 1;
        for c in &mut el.children {
            if let Some(found) = nth_el(c, n) {
                return Some(found);
            }
        }
        None
    }

    /// Changes exactly one layout input of `x`; every arm makes a value differ from what it was.
    fn mutate_input(x: &mut Inputs, r: &mut Rng, which: u64) {
        let mut n = r.below(count_els(&x.root));
        let el = nth_el(&mut x.root, &mut n).expect("index below the count");
        let bump = |v: f32| v + 1.0;
        let bump_opt = |slot: &mut Option<f32>, def: f32| *slot = Some(slot.map_or(def, bump));
        match which {
            0 => {
                el.width = Len::Px(bump(match el.width {
                    Len::Px(v) => v,
                    _ => 7.0,
                }))
            }
            1 => {
                el.height = Len::Px(bump(match el.height {
                    Len::Px(v) => v,
                    _ => 7.0,
                }))
            }
            2 => el.pad[r.below(4) as usize] += 1.0,
            3 => el.gap += 1.0,
            4 => el.grow += 1.0,
            5 => el.shrink += 1.0,
            6 => bump_opt(&mut el.basis, 5.0),
            7 => bump_opt(&mut el.rare_mut().min_w, 5.0),
            8 => bump_opt(&mut el.rare_mut().max_w, 5.0),
            9 => bump_opt(&mut el.rare_mut().min_h, 5.0),
            10 => bump_opt(&mut el.rare_mut().max_h, 5.0),
            11 => {
                el.align = Some(if el.align == Some(Align::End) {
                    Align::Center
                } else {
                    Align::End
                })
            }
            12 => {
                el.align_self = Some(if el.align_self == Some(Align::End) {
                    Align::Center
                } else {
                    Align::End
                })
            }
            13 => {
                el.justify = Some(if el.justify == Some(Justify::End) {
                    Justify::SpaceBetween
                } else {
                    Justify::End
                })
            }
            14 => bump_opt(&mut el.rare_mut().text_size, 9.0),
            15 => {
                let r = el.rare_mut();
                r.text_align = if r.text_align == crate::dsl::TextAlign::End {
                    crate::dsl::TextAlign::Center
                } else {
                    crate::dsl::TextAlign::End
                };
            }
            16 => {
                let r = el.rare_mut();
                r.wrap_text = !r.wrap_text;
            }
            17 => {
                let r = el.rare_mut();
                r.max_lines = Some(r.max_lines.map_or(1, |n| n + 1));
            }
            18 => {
                let r = el.rare_mut();
                r.wrap = !r.wrap;
            }
            19 => bump_opt(&mut el.rare_mut().aspect, 1.5),
            20 => {
                let r = el.rare_mut();
                r.centered = !r.centered;
            }
            21 => el.rare_mut().nudge.0 += 1.0,
            22 => bump_opt(&mut el.rare_mut().min_col, 20.0),
            23 => el.rare_mut().grid_tracks.push(GridTrack::Fr(1.0)),
            24 => {
                let r = el.rare_mut();
                r.reserve = Some(format!("{}0", r.reserve.take().unwrap_or_default()));
            }
            25 => el.children.push(block(9.0, 9.0)),
            26 => {
                el.kind = match &el.kind {
                    ElKind::Text(t) => ElKind::Text(format!("{t}x").into()),
                    _ => ElKind::Text("y".into()),
                }
            }
            27 => {
                el.overlay = !el.overlay;
                el.rare_mut().overlay_pos = Some((3.0, 4.0));
            }
            28 => {
                let r = el.rare_mut();
                r.font = Some(Font::new(
                    "Synth",
                    r.font.as_ref().map_or(10.0, |f| f.size_px + 1.0),
                    400,
                ));
            }
            29 => el.rare_mut().axes.push((*b"wght", 500.0)),
            30 => {
                el.scroll = !el.scroll;
                el.height = Len::Px(30.0);
            }
            31 => {
                let p = el
                    .rare_mut()
                    .pin_to
                    .get_or_insert_with(|| morf_layout::Pin::to("n1"));
                p.gap += 1.0;
            }
            32 => x.viewport.w += 1.0,
            33 => x.viewport.h += 1.0,
            34 => {
                x.font = Some(Font::new(
                    "Synth",
                    x.font.as_ref().map_or(11.0, |f| f.size_px + 1.0),
                    400,
                ))
            }
            35 => x.theme.body_px += 1.0,
            36 => x.scroll.entry(Id::of("sc")).or_insert(Vec2::ZERO).y += 3.0,
            37 => x.scroll.entry(Id::of("sc")).or_insert(Vec2::ZERO).x += 3.0,
            38 => {
                let r = el.rare_mut();
                r.scroll_axis = if r.scroll_axis == crate::dsl::ScrollAxis::Both {
                    crate::dsl::ScrollAxis::Horizontal
                } else {
                    crate::dsl::ScrollAxis::Both
                };
            }
            _ => x.rects.get_mut(&Id::of("n1")).expect("anchor").x += 1.0,
        }
    }
    const INPUTS: u64 = 40;

    /// The retained SlotTree layout contract against a fresh layout oracle:
    /// an unchanged frame reuses 100% of its layout (`layout_computed_slots == 0`),
    /// a reused layout equals a fresh one bit-for-bit, and a change to any one of 40
    /// layout inputs re-lays out and matches a fresh SlotTree bit-for-bit.
    #[test]
    fn reused_layout_equals_a_fresh_layout_and_any_changed_input_lays_out_again() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        for seed in 0..INPUTS * 12 {
            let mut ids = 0;
            let body = rand_tree(&mut r, 4, &mut ids);
            let mut pinned = block(20.0, 10.0);
            pinned.overlay = true;
            pinned.rare_mut().pin_to = Some(morf_layout::Pin::to("n1"));
            let mut scroller = col((0..6).map(|_| block(30.0, 12.0)));
            (scroller.scroll, scroller.height, scroller.id) =
                (true, Len::Px(30.0), Some("sc".into()));
            let mut rects = FastMap::default();
            rects.insert(
                Id::from("n1"),
                Rect {
                    x: 10.0,
                    y: 10.0,
                    w: 30.0,
                    h: 20.0,
                },
            );
            let x = Inputs {
                root: crate::dsl::stack([body, pinned, scroller]),
                viewport: Size::new(300.0, 200.0),
                font: None,
                theme: Theme::from_look(morf_theme::Look::StudioDark),
                scroll: FastMap::default(),
                rects,
            };

            let mut kept_slots = SlotTree::default();
            let mut kept_scratch = LayoutScratch::default();
            let (sz0, dump0, _) = run_layout(
                &mut kept_slots,
                &mut kept_scratch,
                &x.root,
                x.viewport,
                x.font.as_ref(),
                &x.theme,
                &x.scroll,
                &x.rects,
            );
            assert!(
                kept_slots.stats().layout_computed_slots > 0,
                "seed {seed}: the first frame lays out"
            );

            let (sz_reused, dump_reused, geom_reused) = run_layout(
                &mut kept_slots,
                &mut kept_scratch,
                &x.root,
                x.viewport,
                x.font.as_ref(),
                &x.theme,
                &x.scroll,
                &x.rects,
            );
            assert_eq!(
                (sz_reused, dump_reused),
                (sz0, dump0),
                "seed {seed}: a reused layout differs"
            );
            assert_eq!(
                kept_slots.stats().layout_computed_slots,
                0,
                "seed {seed}: an unchanged frame reuses its layout"
            );
            assert!(
                !geom_reused,
                "seed {seed}: unchanged frame must not bump geom_changed"
            );

            let (which, mut y) = (seed % INPUTS, x.clone());
            mutate_input(&mut y, &mut r, which);
            let (got_sz, got_dump, _) = run_layout(
                &mut kept_slots,
                &mut kept_scratch,
                &y.root,
                y.viewport,
                y.font.as_ref(),
                &y.theme,
                &y.scroll,
                &y.rects,
            );
            assert!(
                kept_slots.stats().layout_computed_slots > 0,
                "seed {seed}: input {which} changed, but the layout was reused"
            );
            let mut fresh_slots = SlotTree::default();
            let mut fresh_scratch = LayoutScratch::default();
            let (fresh_sz, fresh_dump, _) = run_layout(
                &mut fresh_slots,
                &mut fresh_scratch,
                &y.root,
                y.viewport,
                y.font.as_ref(),
                &y.theme,
                &y.scroll,
                &y.rects,
            );
            assert_eq!(
                (got_sz, got_dump),
                (fresh_sz, fresh_dump),
                "seed {seed}: input {which} diverged from fresh layout"
            );
        }
    }

    /// Regression test: mutating a descendant's `pad`, `gap`, or `Grid` floor inside a fixed-Px
    /// container must invalidate the relayout boundary so the enclosing column recalculates its
    /// shrink/content_floor_h accurately (both when growing and shrinking back).
    #[test]
    fn relayout_boundary_propagates_when_child_pad_or_gap_changes_floor() {
        let theme = Theme::from_look(morf_theme::Look::StudioDark);
        let vp = Size::new(200.0, 100.0);

        let build_pad = |p: f32| {
            col([
                col([block(10.0, 10.0).pad(p)]).w(200.0).h(80.0),
                block(200.0, 80.0),
            ])
            .w(200.0)
            .h(100.0)
        };
        let mut inc_slots = SlotTree::default();
        let mut inc_scratch = LayoutScratch::default();
        for p in [0.0f32, 35.0, 0.0] {
            let root = build_pad(p);
            let (sz, dump, _) = run_layout(
                &mut inc_slots,
                &mut inc_scratch,
                &root,
                vp,
                None,
                &theme,
                &FastMap::default(),
                &FastMap::default(),
            );
            let mut fresh_slots = SlotTree::default();
            let mut fresh_scratch = LayoutScratch::default();
            let (fsz, fdump, _) = run_layout(
                &mut fresh_slots,
                &mut fresh_scratch,
                &root,
                vp,
                None,
                &theme,
                &FastMap::default(),
                &FastMap::default(),
            );
            assert_eq!(
                (sz, dump),
                (fsz, fdump),
                "pad={p} diverged from fresh layout"
            );
        }

        // Also test child `gap` inside a fixed-Px container and `Grid` column gap floor.
        let build_gap = |g: f32| {
            col([
                col([col([block(10.0, 10.0), block(10.0, 10.0)]).gap(g)])
                    .w(200.0)
                    .h(80.0),
                block(200.0, 80.0),
            ])
            .w(200.0)
            .h(100.0)
        };
        let mut gap_slots = SlotTree::default();
        let mut gap_scratch = LayoutScratch::default();
        for g in [0.0f32, 60.0, 0.0] {
            let root = build_gap(g);
            let (sz, dump, _) = run_layout(
                &mut gap_slots,
                &mut gap_scratch,
                &root,
                vp,
                None,
                &theme,
                &FastMap::default(),
                &FastMap::default(),
            );
            let mut fresh_slots = SlotTree::default();
            let mut fresh_scratch = LayoutScratch::default();
            let (fsz, fdump, _) = run_layout(
                &mut fresh_slots,
                &mut fresh_scratch,
                &root,
                vp,
                None,
                &theme,
                &FastMap::default(),
                &FastMap::default(),
            );
            assert_eq!(
                (sz, dump),
                (fsz, fdump),
                "gap={g} diverged from fresh layout"
            );
        }
    }

    #[test]
    fn incremental_slot_tree_reuses_95pct_on_1000_node_tree_with_0_ulp_parity() {
        let theme = Theme::from_look(morf_theme::Look::StudioDark);
        let vp = Size::new(1200.0, 800.0);
        let build = |mutated_panel: usize, mutated_item: usize, h_override: f32, readout: &str| {
            let panels = (0..50usize).map(|p| {
                let items = (0..20usize).map(move |i| {
                    if p == 0 && i == 0 {
                        crate::dsl::text(readout)
                            .w(80.0)
                            .h(16.0)
                            .id(format!("p{p}_i{i}"))
                    } else {
                        let h = if p == mutated_panel && i == mutated_item {
                            h_override
                        } else {
                            16.0
                        };
                        block(80.0, h).id(format!("p{p}_i{i}"))
                    }
                });
                col(items)
                    .gap(2.0)
                    .pad(4.0)
                    .w(100.0)
                    .h(200.0)
                    .scroll()
                    .id(format!("panel_{p}"))
            });
            row(panels).gap(4.0).w(1200.0).h(800.0)
        };

        let mut inc_slots = SlotTree::default();
        let mut inc_scratch = LayoutScratch::default();
        let root0 = build(0, 0, 16.0, "12.0 dB");
        let (sz0, dump0, geom0) = run_layout(
            &mut inc_slots,
            &mut inc_scratch,
            &root0,
            vp,
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        assert!(geom0, "initial layout must report geometry changed");
        let mut fresh_slots = SlotTree::default();
        let mut fresh_scratch = LayoutScratch::default();
        let (fsz0, fdump0, _) = run_layout(
            &mut fresh_slots,
            &mut fresh_scratch,
            &root0,
            vp,
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        assert_eq!(sz0, fsz0);
        assert_eq!(dump0, fdump0);

        // Mutate ONE item inside fixed-size scroll panel 25 (relayout boundary!).
        let root1 = build(25, 10, 42.0, "12.0 dB");
        let (sz1, dump1, _) = run_layout(
            &mut inc_slots,
            &mut inc_scratch,
            &root1,
            vp,
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        let stats = inc_slots.stats();
        assert!(
            stats.relayout_boundaries_hit >= 1,
            "panel 25 scroll container must act as relayout boundary, stats={stats:?}"
        );
        assert!(
            stats.layout_computed_slots <= 25,
            "expected <= 25 laid-out slots on 1051-node tree, got {}",
            stats.layout_computed_slots
        );

        let mut fresh1 = SlotTree::default();
        let mut fresh_s1 = LayoutScratch::default();
        let (fsz1, fdump1, _) = run_layout(
            &mut fresh1,
            &mut fresh_s1,
            &root1,
            vp,
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        assert_eq!(sz1, fsz1);
        assert_eq!(dump1, fdump1, "0-ULP parity failed on 1000-node tree");

        // Mutate ONLY equal-width text inside fixed-width readout -> geom_changed == false (no layout_gen bump!).
        let root2 = build(25, 10, 42.0, "12.4 dB");
        let (sz2, dump2, geom2) = run_layout(
            &mut inc_slots,
            &mut inc_scratch,
            &root2,
            vp,
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        let mut fresh2 = SlotTree::default();
        let mut fresh_s2 = LayoutScratch::default();
        let (fsz2, fdump2, _) = run_layout(
            &mut fresh2,
            &mut fresh_s2,
            &root2,
            vp,
            None,
            &theme,
            &FastMap::default(),
            &FastMap::default(),
        );
        assert_eq!(sz2, fsz2);
        assert_eq!(dump2, fdump2);
        assert!(
            !geom2,
            "equal-width text change must not mark geometry_changed / bump layout_gen"
        );
    }

    #[test]
    fn pin_at_point_and_rect_resolve_flip_and_clamp_in_slot_tree() {
        let mut ui = crate::Ui::default();
        let vp = Size::new(320.0, 200.0);

        // Near bottom-right cursor point: menu (100x60) flips above and left of (290, 180).
        ui.begin_frame(crate::Input::default(), vp, 0.016);
        let root = crate::dsl::stack([
            block(320.0, 200.0),
            block(100.0, 60.0)
                .id("ctx_menu")
                .pin(morf_layout::Pin::at(Vec2::new(290.0, 180.0))),
            block(80.0, 40.0)
                .id("rect_pop")
                .pin(morf_layout::Pin::at_rect(Rect::new(20.0, 30.0, 50.0, 20.0))),
        ]);
        let _ = ui.end_frame(root);

        assert_eq!(
            ui.rect("ctx_menu"),
            Some(Rect::new(190.0, 120.0, 100.0, 60.0))
        );
        // Below rect (y = 30 + 20 + 2 = 52), start-aligned (x = 20).
        assert_eq!(ui.rect("rect_pop"), Some(Rect::new(20.0, 52.0, 80.0, 40.0)));

        // Moving the cursor point updates the pinned layout rect on the next frame.
        ui.begin_frame(crate::Input::default(), vp, 0.016);
        let root2 = crate::dsl::stack([
            block(320.0, 200.0),
            block(100.0, 60.0)
                .id("ctx_menu")
                .pin(morf_layout::Pin::at(Vec2::new(40.0, 50.0))),
        ]);
        let _ = ui.end_frame(root2);
        assert_eq!(
            ui.rect("ctx_menu"),
            Some(Rect::new(40.0, 50.0, 100.0, 60.0))
        );
    }
}
