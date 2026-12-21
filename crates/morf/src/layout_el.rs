#![forbid(unsafe_code)]
//! Direct 2-pass Flex / Grid / Stack / Fits / Wrap / Scroll layout engine over `El`.

use morf_core::{Rect, Size};
use morf_interact::Vec2;
use morf_text::wrap_lines;
use morf_theme::Theme;

use crate::dsl::{
    Align, CanvasKey, El, ElKind, ElRare, FastMap, Font, GridTrack, Id, Justify, Len, f32_bits,
    measure_text_with_face,
};
use crate::runtime::MemoStore;

#[derive(Clone, Copy)]
struct LayoutEnv<'a> {
    memos: &'a MemoStore,
    viewport: Size,
    rects: &'a FastMap<Id, Rect>,
    default_font: Option<&'a Font>,
    theme: &'a Theme,
    scroll_offsets: &'a FastMap<Id, Vec2>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct LayoutNode {
    pub rect: Rect,
    pub first_child: u32,
    pub child_count: u32,
    pub fits_chosen: Option<usize>,
    pub content_w: f32,
    pub content_h: f32,
}

impl LayoutNode {
    const EMPTY: Self = Self {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 0.0,
            h: 0.0,
        },
        first_child: 0,
        child_count: 0,
        fits_chosen: None,
        content_w: 0.0,
        content_h: 0.0,
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MeasureMemoKey {
    ptr: usize,
    aw: u32,
    ah: u32,
    cw: u32,
    ch: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SubMeasureKey {
    sub_key: u64,
    aw: u32,
    ah: u32,
    cw: u32,
    ch: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SubLayoutKey {
    sub_key: u64,
    rect: [u32; 4],
    cw: u32,
    ch: u32,
}

#[derive(Clone, Copy)]
struct SubMeta {
    key: u64,
    has_overlay: bool,
}

#[derive(Clone, Copy)]
struct SubtreeSpan {
    src_root: u32,
    desc_start: u32,
    desc_len: u32,
}

#[derive(Default)]
pub(crate) struct LayoutCache {
    pub nodes: Vec<LayoutNode>,
    prev_nodes: Vec<LayoutNode>,
    measure_memo: FastMap<MeasureMemoKey, Size>,
    sub_meta: FastMap<usize, SubMeta>,
    prev_floor: FastMap<u64, Size>,
    curr_floor: FastMap<u64, Size>,
    prev_measure: FastMap<SubMeasureKey, Size>,
    curr_measure: FastMap<SubMeasureKey, Size>,
    prev_subtrees: FastMap<SubLayoutKey, SubtreeSpan>,
    curr_subtrees: FastMap<SubLayoutKey, SubtreeSpan>,
    env_text_key: u64,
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
    /// The [`LayoutKey`] of the last layout and its `(min, preferred)` sizes: a frame whose key is equal reuses
    /// `nodes` as they are.
    last: Option<(u64, (Size, Size))>,
    /// Whether the last [`layout_root`] reused the previous layout whole.
    pub reused: bool,
    /// Whether any `LayoutNode` geometry (`rect`, `content_h`, `fits_chosen`, or structure) changed vs the previous layout.
    pub geometry_changed: bool,
    /// Number of `LayoutNode`s copied from `prev_nodes` via subtree reuse during the last [`layout_root`].
    pub subtree_reused_nodes: usize,
}

impl LayoutCache {
    #[inline]
    pub(crate) fn invalidate(&mut self) {
        self.last = None;
        self.curr_subtrees.clear();
        self.prev_subtrees.clear();
        self.prev_nodes.clear();
        self.geometry_changed = true;
    }
}

#[inline]
fn layout_node_eq(a: &LayoutNode, b: &LayoutNode) -> bool {
    a.first_child == b.first_child
        && a.child_count == b.child_count
        && a.fits_chosen == b.fits_chosen
        && f32_bits(a.content_w) == f32_bits(b.content_w)
        && f32_bits(a.content_h) == f32_bits(b.content_h)
        && f32_bits(a.rect.x) == f32_bits(b.rect.x)
        && f32_bits(a.rect.y) == f32_bits(b.rect.y)
        && f32_bits(a.rect.w) == f32_bits(b.rect.w)
        && f32_bits(a.rect.h) == f32_bits(b.rect.h)
}

/// Computes an exhaustive structural hash of the laid-out [`LayoutNode`] subtree rooted at `idx`.
/// Used for scoped per-memo layout invalidation so unrelated sibling moves do not invalidate memos
/// whose own laid-out subtree geometry did not change.
pub(crate) fn hash_layout_subtree(nodes: &[LayoutNode], idx: usize) -> u64 {
    fn walk(nodes: &[LayoutNode], idx: usize, mut k: CanvasKey) -> CanvasKey {
        let Some(&LayoutNode {
            rect,
            first_child,
            child_count,
            fits_chosen,
            content_w,
            content_h,
        }) = nodes.get(idx)
        else {
            return k.u64(0);
        };
        k = k
            .u64(1)
            .u64(u64::from(f32_bits(rect.x)) | (u64::from(f32_bits(rect.y)) << 32))
            .u64(u64::from(f32_bits(rect.w)) | (u64::from(f32_bits(rect.h)) << 32))
            .u64(u64::from(f32_bits(content_w)) | (u64::from(f32_bits(content_h)) << 32))
            .u64(u64::from(child_count))
            .u64(fits_chosen.map_or(0, |c| (c as u64).wrapping_add(1)));
        let first = first_child as usize;
        let count = child_count as usize;
        for c in first..first.saturating_add(count).min(nodes.len()) {
            k = walk(nodes, c, k);
        }
        k
    }
    walk(nodes, idx, CanvasKey::raw(0)).finish()
}

/// Computes `el`'s own layout key prefix (excluding children) and whether `el` itself introduces an overlay.
/// Passing `env = None` computes the exact standalone key for static subtrees without allocating throwaway state.
fn el_own_layout_key(el: &El, env: Option<LayoutEnv<'_>>) -> (CanvasKey, bool) {
    // Every field is named: a new one does not compile until it is hashed or marked as not read by layout.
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
    let mut k = CanvasKey::raw(0);
    k = match kind {
        ElKind::Col => k.u64(1),
        ElKind::Row => k.u64(2),
        ElKind::Stack => k.u64(3),
        ElKind::Grid(n) => k.u64(4).u64(*n as u64),
        ElKind::Fits => k.u64(5),
        ElKind::Block => k.u64(6),
        ElKind::Spacer => k.u64(7),
        ElKind::Text(t) => k.u64(8).str(t),
        ElKind::Icon(c) => k.u64(9).u64(u64::from(*c)),
        ElKind::Image(i) => k
            .u64(10)
            .u64(u64::from(i.width()) << 32 | u64::from(i.height())),
        ElKind::Canvas(_) => k.u64(11),
        ElKind::Memo(_, _) => unreachable!(),
    };
    for v in [*gap, pad[0], pad[1], pad[2], pad[3], *grow, *shrink] {
        k = k.f32_norm(v);
    }
    k = k
        .len(*width)
        .len(*height)
        .opt_f32_norm(*basis)
        .u64(align.map_or(0, |a| a as u64 + 1))
        .u64(align_self.map_or(0, |a| a as u64 + 1))
        .u64(justify.map_or(0, |j| j as u64 + 1))
        .u64(u64::from(*scroll) | u64::from(*overlay) << 1);
    let mut has_overlay = *overlay;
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
            weld_k: _,
            cursor: _,
            centered,
            font,
            axes,
            overlay_pos,
            pin_to,
            min_col,
            grid_tracks,
            reserve,
            reserve_all,
            line_gap,
            rotation: _,
            no_scrollbar: _,
            layout_spring: _,
            anchor,
            union_weld: _,
            concave_radius: _,
            nudge,
            outline: _,
        } = r;
        k = k.u64(1);
        for v in [
            *min_w, *min_h, *max_w, *max_h, *text_size, *aspect, *min_col,
        ] {
            k = k.opt_f32_norm(v);
        }
        k = k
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
            k = k.u64(u64::from(u32::from_le_bytes(*tag))).f32_norm(*v);
        }
        k = match overlay_pos {
            Some((x, y)) => k.u64(1).f32_norm(*x).f32_norm(*y),
            None => k.u64(0),
        };
        if let Some(morf_layout::Pin {
            anchor,
            edge,
            align,
            gap,
            match_width,
        }) = pin_to
        {
            has_overlay = true;
            k = k
                .str(anchor)
                .u64(*edge as u64 | (*align as u64) << 8 | u64::from(*match_width) << 16)
                .f32_norm(*gap);
            k = match env.and_then(|e| e.rects.get(&Id::of(anchor))) {
                Some(r) => k.f32_norm(r.x).f32_norm(r.y).f32_norm(r.w).f32_norm(r.h),
                None => k.u64(0),
            };
        }
        k = k.u64(grid_tracks.len() as u64);
        for t in grid_tracks {
            k = match t {
                GridTrack::Px(v) => k.u64(1).f32_norm(*v),
                GridTrack::Fr(v) => k.u64(2).f32_norm(*v),
                GridTrack::Auto => k.u64(3),
            };
        }
        k = reserve.as_deref().map_or(k.u64(0), |s| k.u64(1).str(s));
        k = k.opt_f32_norm(*line_gap).u64(reserve_all.len() as u64);
        for s in reserve_all {
            k = k.str(s);
        }
        k = k.u64(anchor.map_or(0, |(ax, ay)| 1 | ((ax as u64) << 4) | ((ay as u64) << 8)));
    } else {
        k = k.u64(0);
    }
    if *scroll && let Some(id) = id {
        let off = env.and_then(|e| e.scroll_offsets.get(id).copied());
        k = k
            .str(id)
            .opt_f32_norm(off.map(|v| v.x))
            .opt_f32_norm(off.map(|v| v.y));
    }
    (k, has_overlay)
}

/// Computes `el`'s standalone subtree key with zero throwaway allocations (`!dyn_l` memos only).
fn standalone_subtree_key_el(el: &El) -> u64 {
    let (mut k, _) = el_own_layout_key(el, None);
    k = k.u64(el.children.len() as u64);
    for c in &el.children {
        k = k.u64(standalone_subtree_key_el(c));
    }
    k.finish()
}

/// Computes `el`'s standalone subtree hash and records `SubMeta` for every container / resolved memo root.
fn subtree_key_el(el: &El, env: LayoutEnv<'_>, sub_meta: &mut FastMap<usize, SubMeta>) -> SubMeta {
    if let ElKind::Memo(uid, id) = el.kind {
        if let Some((cached, dynamic, inner)) = env.memos.layout_info(uid, id) {
            if !dynamic {
                let meta = SubMeta {
                    key: cached,
                    has_overlay: false,
                };
                if !inner.children.is_empty() {
                    sub_meta.insert(std::ptr::from_ref(inner) as usize, meta);
                }
                return meta;
            }
            return subtree_key_el(inner, env, sub_meta);
        }
        return SubMeta {
            key: CanvasKey::raw(0).u64(12).finish(),
            has_overlay: false,
        };
    }
    let (mut k, mut has_overlay) = el_own_layout_key(el, Some(env));
    k = k.u64(el.children.len() as u64);
    for c in &el.children {
        let cm = subtree_key_el(c, env, sub_meta);
        has_overlay |= cm.has_overlay;
        k = k.u64(cm.key);
    }
    let meta = SubMeta {
        key: k.finish(),
        has_overlay,
    };
    if !el.children.is_empty() {
        sub_meta.insert(std::ptr::from_ref(el) as usize, meta);
    }
    meta
}

/// Scans a freshly built memo subtree: `(standalone_layout_key, dynamic_layout, has_scroll_key)`.
/// `dynamic_layout` is true when layout reads external state (`scroll_offsets`, overlays, pin `rects`, or a nested `Memo`).
pub(crate) fn memo_meta(el: &El) -> (u64, bool, bool) {
    fn flags(el: &El, dyn_l: &mut bool, sk: &mut bool) {
        if matches!(el.kind, ElKind::Memo(_, _)) {
            (*dyn_l, *sk) = (true, true);
            return;
        }
        if el.overlay {
            *dyn_l = true;
        }
        if el.scroll && el.id.is_some() {
            *dyn_l = true;
            if el.rare.as_deref().and_then(|r| r.scroll_key).is_some() {
                *sk = true;
            }
        }
        if matches!(el.width, Len::Container(_))
            || matches!(el.height, Len::Container(_))
            || el.rare.as_deref().is_some_and(|r| r.pin_to.is_some())
        {
            *dyn_l = true;
        }
        for c in &el.children {
            flags(c, dyn_l, sk);
        }
    }
    let (mut dyn_l, mut sk) = (false, false);
    flags(el, &mut dyn_l, &mut sk);
    let key = if dyn_l {
        0
    } else {
        standalone_subtree_key_el(el)
    };
    (key, dyn_l, sk)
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
    let (sz, face, axes) = (
        text_size_for(el, default_font, theme),
        face_for(el, default_font),
        el_axes(el),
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
        let single = measure_text_with_face(face, "M", sz, eff_axes);
        let lines = wrap_lines(s, max_w, max_lines, |line| {
            measure_text_with_face(face, line, sz, eff_axes).w
        });
        let w = lines
            .iter()
            .map(|l| measure_text_with_face(face, l, sz, eff_axes).w)
            .fold(0.0f32, f32::max);
        Size::new(w.min(max_w), single.h * lines.len().max(1) as f32)
    } else {
        measure_text_with_face(face, s, sz, eff_axes)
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

fn grid_col_widths(
    cache: &mut LayoutCache,
    el: &El,
    env: LayoutEnv<'_>,
    cols: usize,
    inner: Size,
    gap: f32,
    c_avail: Size,
) -> usize {
    let (inner_w, avail_h) = (inner.w, inner.h);
    let base = cache.grid_cws.len();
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
        cache.grid_cws.resize(base + cols, cw);
        return base;
    }
    cache.grid_cws.resize(base + cols, 0.0);
    let (mut used, mut fr_sum) = (gap * cols.saturating_sub(1) as f32, 0.0f32);
    for (c, tr) in tracks.iter().take(cols).enumerate() {
        match *tr {
            GridTrack::Px(v) => {
                let w = sanitize(v);
                cache.grid_cws[base + c] = w;
                used += w;
            }
            GridTrack::Auto => {
                let mut mw = 0.0f32;
                for (i, ch) in el
                    .children
                    .iter()
                    .map(|ch| env.memos.resolve(ch))
                    .filter(|ch| !ch.overlay)
                    .enumerate()
                {
                    if i % cols == c {
                        mw = mw.max(
                            measure_el(cache, ch, env, Size::new(f32::INFINITY, avail_h), c_avail)
                                .w,
                        );
                    }
                }
                cache.grid_cws[base + c] = mw;
                used += mw;
            }
            GridTrack::Fr(f) => fr_sum += sanitize(f),
        }
    }
    let rem = (inner_w - used).max(0.0);
    if fr_sum > 0.0 {
        for (c, tr) in tracks.iter().take(cols).enumerate() {
            if let GridTrack::Fr(f) = *tr {
                cache.grid_cws[base + c] = rem * (sanitize(f) / fr_sum);
            }
        }
    }
    base
}

fn measure_el(
    cache: &mut LayoutCache,
    el: &El,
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
    let ptr = std::ptr::from_ref(el) as usize;
    let (aw, ah, cw, ch) = (
        f32_bits(avail.w),
        f32_bits(avail.h),
        f32_bits(c_avail.w),
        f32_bits(c_avail.h),
    );
    let sub_key = cache.sub_meta.get(&ptr).map(|m| m.key);
    if let Some(sk) = sub_key {
        let smk = SubMeasureKey {
            sub_key: sk,
            aw,
            ah,
            cw,
            ch,
        };
        if let Some(&hit) = cache.curr_measure.get(&smk) {
            return hit;
        }
        if let Some(&hit) = cache.prev_measure.get(&smk) {
            cache.curr_measure.insert(smk, hit);
            return hit;
        }
    } else {
        let key = MeasureMemoKey {
            ptr,
            aw,
            ah,
            cw,
            ch,
        };
        if let Some(&hit) = cache.measure_memo.get(&key) {
            return hit;
        }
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
            measure_text_with_face(
                face_for(el, env.default_font),
                ch.encode_utf8(&mut buf),
                text_size_for(el, env.default_font, env.theme),
                el_axes(el),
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
            el.children
                .iter()
                .map(|c| env.memos.resolve(c))
                .filter(|c| !c.overlay)
                .fold(Size::new(0.0, 0.0), |acc, c| {
                    let cs = measure_el(cache, c, env, ca, next_c);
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
                    Size::new(acc.w.max(cw), acc.h.max(ch))
                })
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
            el.children
                .iter()
                .map(|c| env.memos.resolve(c))
                .filter(|c| !c.overlay)
                .fold(Size::new(0.0, 0.0), |acc, c| {
                    let cs = measure_el(cache, c, env, ca, next_c);
                    Size::new(acc.w.max(cs.w), acc.h.max(cs.h))
                })
        }
        ElKind::Row if el_wrap(el) && inner_avail.w.is_finite() => {
            let row_gap = el
                .rare
                .as_deref()
                .and_then(|r| r.line_gap)
                .map_or(gap, sanitize);
            let (mut lw, mut lh, mut mw, mut th, mut cnt) =
                (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0usize);
            for c in el
                .children
                .iter()
                .map(|c| env.memos.resolve(c))
                .filter(|c| !c.overlay)
            {
                let cs = measure_el(cache, c, env, inner_avail, next_c);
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
            for c in el
                .children
                .iter()
                .map(|c| env.memos.resolve(c))
                .filter(|c| !c.overlay)
            {
                let cs = measure_el(cache, c, env, ca, next_c);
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
            let cws_base = grid_col_widths(cache, el, env, cols, inner_avail, gap, next_c);
            let (mut total_h, mut max_cw, mut rh, mut n) = (0.0f32, 0.0f32, 0.0f32, 0usize);
            for ch in el
                .children
                .iter()
                .map(|c| env.memos.resolve(c))
                .filter(|c| !c.overlay)
            {
                let c = n % cols;
                if c == 0 && n > 0 {
                    total_h += rh;
                    rh = 0.0;
                }
                let cs = measure_el(
                    cache,
                    ch,
                    env,
                    Size::new(cache.grid_cws[cws_base + c], cell_h),
                    next_c,
                );
                rh = rh.max(cs.h);
                max_cw = max_cw.max(cs.w);
                n += 1;
            }
            cache.grid_cws.truncate(cws_base);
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
        ElKind::Fits => pick_fits_child(cache, el, env, inner_avail, next_c)
            .map_or(Size::new(0.0, 0.0), |i| {
                measure_el(cache, &el.children[i], env, inner_avail, next_c)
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
    if let Some(sk) = sub_key {
        cache.curr_measure.insert(
            SubMeasureKey {
                sub_key: sk,
                aw,
                ah,
                cw,
                ch,
            },
            out,
        );
    } else {
        cache.measure_memo.insert(
            MeasureMemoKey {
                ptr,
                aw,
                ah,
                cw,
                ch,
            },
            out,
        );
    }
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

fn compute_floor_cached(cache: &mut LayoutCache, el: &El, memos: &MemoStore) -> Size {
    let el = memos.resolve(el);
    let sub_key = cache
        .sub_meta
        .get(&(std::ptr::from_ref(el) as usize))
        .map(|m| m.key);
    if let Some(sk) = sub_key {
        if let Some(&hit) = cache.curr_floor.get(&sk) {
            return hit;
        }
        if let Some(&hit) = cache.prev_floor.get(&sk) {
            cache.curr_floor.insert(sk, hit);
            return hit;
        }
    }
    let (pad, gap) = (el.pad.map(sanitize), sanitize(el.gap));
    let (scroll_x, scroll_y) = el.resolved_scroll_axes();
    let raw_content = match &el.kind {
        ElKind::Row | ElKind::Col => {
            let (mut sw, mut sh, mut mw, mut mh, mut n) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0usize);
            for c in &el.children {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let f = compute_floor_cached(cache, c, memos);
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
            for c in &el.children {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let f = compute_floor_cached(cache, c, memos);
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
            for c in &el.children {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let f = compute_floor_cached(cache, c, memos);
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
            for c in &el.children {
                let c = memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let f = compute_floor_cached(cache, c, memos);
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
    if let Some(sk) = sub_key {
        cache.curr_floor.insert(sk, out);
    }
    out
}

fn pick_fits_child(
    cache: &mut LayoutCache,
    el: &El,
    env: LayoutEnv<'_>,
    avail: Size,
    c_avail: Size,
) -> Option<usize> {
    if el.children.is_empty() {
        return None;
    }
    for (i, c) in el.children.iter().enumerate() {
        let s = measure_el(cache, c, env, Size::new(f32::INFINITY, avail.h), c_avail);
        if s.w <= avail.w + 0.5 && s.h <= avail.h + 0.5 {
            return Some(i);
        }
    }
    Some(el.children.len() - 1)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn layout_root(
    cache: &mut LayoutCache,
    root: &El,
    memos: &MemoStore,
    viewport: Size,
    default_font: Option<&Font>,
    theme: &Theme,
    scroll_offsets: &FastMap<Id, Vec2>,
    rects: &FastMap<Id, Rect>,
) -> (Size, Size) {
    let (vw, vh) = (sanitize(viewport.w), sanitize(viewport.h));
    let env = LayoutEnv {
        memos,
        viewport: Size::new(vw, vh),
        rects,
        default_font,
        theme,
        scroll_offsets,
    };
    let env_text_key = CanvasKey::raw(0)
        .font(default_font)
        .f32_norm(theme.body_px)
        .finish();
    cache.sub_meta.clear();
    let root_meta = subtree_key_el(root, env, &mut cache.sub_meta);
    let key = CanvasKey::raw(0)
        .f32_norm(vw)
        .f32_norm(vh)
        .u64(env_text_key)
        .u64(root_meta.key)
        .finish();
    cache.reused = cache.last.is_some_and(|(k, _)| k == key);
    if cache.reused
        && let Some((_, sizes)) = cache.last
    {
        cache.geometry_changed = false;
        cache.subtree_reused_nodes = cache.nodes.len();
        return sizes;
    }
    std::mem::swap(&mut cache.nodes, &mut cache.prev_nodes);
    std::mem::swap(&mut cache.curr_floor, &mut cache.prev_floor);
    std::mem::swap(&mut cache.curr_measure, &mut cache.prev_measure);
    std::mem::swap(&mut cache.curr_subtrees, &mut cache.prev_subtrees);
    if cache.env_text_key != env_text_key {
        cache.prev_measure.clear();
        cache.prev_subtrees.clear();
        cache.env_text_key = env_text_key;
    }
    cache.nodes.clear();
    cache.measure_memo.clear();
    cache.grid_cws.clear();
    cache.curr_floor.clear();
    cache.curr_measure.clear();
    cache.curr_subtrees.clear();
    cache.subtree_reused_nodes = 0;
    let root = memos.resolve(root);
    let min_sz = compute_floor_cached(cache, root, memos);
    let pref_sz = measure_el(
        cache,
        root,
        env,
        Size::new(f32::INFINITY, f32::INFINITY),
        env.viewport,
    );
    let (w, h) = (
        clamp_w(root, resolve_len(root.width, vw, vw, vw)),
        clamp_h(root, resolve_len(root.height, vh, vh, vh)),
    );
    cache.nodes.push(LayoutNode::EMPTY);
    layout_el(
        cache,
        root,
        0,
        Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        },
        env.viewport,
        env,
    );
    cache.geometry_changed = cache.nodes.len() != cache.prev_nodes.len()
        || !cache
            .nodes
            .iter()
            .zip(&cache.prev_nodes)
            .all(|(a, b)| layout_node_eq(a, b));
    cache.last = Some((key, (min_sz, pref_sz)));
    (min_sz, pref_sz)
}

fn layout_children(
    cache: &mut LayoutCache,
    el: &El,
    first: usize,
    next_c: Size,
    env: LayoutEnv<'_>,
) {
    for (i, c) in el.children.iter().enumerate() {
        let c = env.memos.resolve(c);
        if c.overlay {
            layout_positioned_overlay(cache, c, first + i, env);
        } else {
            let r = cache.nodes[first + i].rect;
            layout_el(cache, c, first + i, r, next_c, env);
        }
    }
}

fn layout_el(
    cache: &mut LayoutCache,
    el: &El,
    node_idx: usize,
    rect: Rect,
    c_avail: Size,
    env: LayoutEnv<'_>,
) {
    let el = env.memos.resolve(el);
    let cache_key = if !el.children.is_empty()
        && let Some(&meta) = cache.sub_meta.get(&(std::ptr::from_ref(el) as usize))
        && !meta.has_overlay
    {
        let sk = SubLayoutKey {
            sub_key: meta.key,
            rect: [
                f32_bits(rect.x),
                f32_bits(rect.y),
                f32_bits(rect.w),
                f32_bits(rect.h),
            ],
            cw: f32_bits(c_avail.w),
            ch: f32_bits(c_avail.h),
        };
        if let Some(&span) = cache.prev_subtrees.get(&sk) {
            let mut root_node = cache.prev_nodes[span.src_root as usize];
            let dst_first = cache.nodes.len() as u32;
            if span.desc_len > 0 {
                let delta = i64::from(dst_first) - i64::from(span.desc_start);
                if root_node.child_count > 0 {
                    root_node.first_child = (i64::from(root_node.first_child) + delta) as u32;
                }
                cache.nodes[node_idx] = root_node;
                let s0 = span.desc_start as usize;
                let s1 = s0 + span.desc_len as usize;
                cache.nodes.reserve(span.desc_len as usize);
                for i in s0..s1 {
                    let mut n = cache.prev_nodes[i];
                    if n.child_count > 0 {
                        n.first_child = (i64::from(n.first_child) + delta) as u32;
                    }
                    cache.nodes.push(n);
                }
            } else {
                cache.nodes[node_idx] = root_node;
            }
            cache.curr_subtrees.insert(
                sk,
                SubtreeSpan {
                    src_root: node_idx as u32,
                    desc_start: dst_first,
                    desc_len: span.desc_len,
                },
            );
            cache.subtree_reused_nodes += 1 + span.desc_len as usize;
            return;
        }
        Some((sk, cache.nodes.len()))
    } else {
        None
    };
    layout_el_uncached(cache, el, node_idx, rect, c_avail, env);
    if let Some((sk, desc_start)) = cache_key {
        let desc_len = (cache.nodes.len() - desc_start) as u32;
        cache.curr_subtrees.insert(
            sk,
            SubtreeSpan {
                src_root: node_idx as u32,
                desc_start: desc_start as u32,
                desc_len,
            },
        );
    }
}

fn layout_el_uncached(
    cache: &mut LayoutCache,
    el: &El,
    node_idx: usize,
    rect: Rect,
    c_avail: Size,
    env: LayoutEnv<'_>,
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
        let first = cache.nodes.len();
        cache
            .nodes
            .resize(first + el.children.len(), LayoutNode::EMPTY);
        cache.wrap_items.clear();
        cache.wrap_lines.clear();
        let (mut line_start, mut cur_w) = (0usize, 0.0f32);
        for (idx, c) in el.children.iter().enumerate() {
            let c = env.memos.resolve(c);
            if c.overlay {
                continue;
            }
            let m = measure_el(cache, c, env, inner_avail, next_c);
            let cw = clamp_w(c, c.basis.map_or(m.w, sanitize));
            if cache.wrap_items.len() > line_start && cur_w + gap + cw > inner_w + 0.5 {
                cache.wrap_lines.push((line_start, cache.wrap_items.len()));
                (line_start, cur_w) = (cache.wrap_items.len(), 0.0);
            }
            cur_w += if cache.wrap_items.len() == line_start {
                cw
            } else {
                gap + cw
            };
            cache.wrap_items.push((idx, Size::new(cw, m.h)));
        }
        if cache.wrap_items.len() > line_start {
            cache.wrap_lines.push((line_start, cache.wrap_items.len()));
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
        for li in 0..cache.wrap_lines.len() {
            let (s, e) = cache.wrap_lines[li];
            let count = e - s;
            let line_h = cache.wrap_items[s..e]
                .iter()
                .fold(0.0f32, |m, it| m.max(it.1.h));
            let used_w: f32 = cache.wrap_items[s..e].iter().map(|it| it.1.w).sum::<f32>()
                + gap * count.saturating_sub(1) as f32;
            let extra_w = (inner_w - used_w).max(0.0);
            let total_grow: f32 = cache.wrap_items[s..e]
                .iter()
                .map(|&(idx, _)| sanitize(env.memos.resolve(&el.children[idx]).grow))
                .sum();
            let mut x = inner_x;
            for k in s..e {
                let (idx, sz) = cache.wrap_items[k];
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
                cache.nodes[first + idx].rect = Rect {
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
                for &(idx, _) in &cache.wrap_items {
                    cache.nodes[first + idx].rect.x -= sx;
                    cache.nodes[first + idx].rect.y -= sy;
                }
            }
        }
        cache.nodes[node_idx] = LayoutNode {
            rect,
            first_child: if el.children.is_empty() {
                0
            } else {
                first as u32
            },
            child_count: el.children.len() as u32,
            fits_chosen: None,
            content_w: if scroll_x { content_w } else { inner_w },
            content_h,
        };
        layout_children(cache, el, first, next_c, env);
        return;
    }

    let is_row = matches!(el.kind, ElKind::Row);
    if is_row || matches!(el.kind, ElKind::Col) {
        let first = cache.nodes.len();
        cache
            .nodes
            .resize(first + el.children.len(), LayoutNode::EMPTY);
        cache.flow_indices.clear();
        for (i, c) in el.children.iter().enumerate() {
            if !env.memos.resolve(c).overlay {
                cache.flow_indices.push(i);
            }
        }
        let (scroll_x, scroll_y) = el.resolved_scroll_axes();
        let (n, is_scroll_main, is_scroll_cross) = (
            cache.flow_indices.len(),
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

        cache.measured.clear();
        cache.bases.clear();
        cache.grows.clear();
        cache.shrinks.clear();
        for fi in 0..n {
            let c = env.memos.resolve(&el.children[cache.flow_indices[fi]]);
            let m = measure_el(cache, c, env, child_avail, next_c);
            cache.measured.push(m);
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
            cache.bases.push(base);
            cache.grows.push(if is_scroll_main {
                0.0
            } else if g > 0.0 {
                g
            } else if main_len == Len::Fill {
                1.0
            } else {
                0.0
            });
            cache.shrinks.push(if is_scroll_main {
                0.0
            } else {
                sanitize(c.shrink) * base
            });
        }

        let free = main_avail - (cache.bases.iter().sum::<f32>() + total_gaps);
        if !is_scroll_main && free.abs() > 1e-4 {
            let growing = free > 0.0;
            let floors_h: Option<Vec<f32>> = (!growing && !is_row).then(|| {
                (0..n)
                    .map(|i| {
                        content_floor_h(
                            &el.children[cache.flow_indices[i]],
                            env.default_font,
                            env.theme,
                            env.memos,
                        )
                        .min(cache.bases[i])
                    })
                    .collect()
            });
            cache.frozen.clear();
            cache.frozen.extend(
                (if growing {
                    &cache.grows
                } else {
                    &cache.shrinks
                })
                .iter()
                .map(|&w| w <= 0.0),
            );
            loop {
                let diff = main_avail - (cache.bases.iter().sum::<f32>() + total_gaps);
                let weights = if growing {
                    &cache.grows
                } else {
                    &cache.shrinks
                };
                let total_w: f32 = (0..n)
                    .filter(|&i| !cache.frozen[i])
                    .map(|i| weights[i])
                    .sum();
                if (growing && diff <= 1e-4) || (!growing && diff >= -1e-4) || total_w <= 0.0 {
                    break;
                }
                let mut any_clamped = false;
                for i in 0..n {
                    if cache.frozen[i] {
                        continue;
                    }
                    let c = env.memos.resolve(&el.children[cache.flow_indices[i]]);
                    let w = if growing {
                        cache.grows[i]
                    } else {
                        cache.shrinks[i]
                    };
                    let target = cache.bases[i] + diff * (w / total_w);
                    let floor = floors_h.as_ref().map_or(0.0, |f| f[i]);
                    let clamped = if is_row {
                        clamp_w(c, target.max(0.0))
                    } else {
                        clamp_h(c, target.max(floor))
                    };
                    if (clamped - target).abs() > 1e-4 {
                        (cache.bases[i], cache.frozen[i], any_clamped) = (clamped, true, true);
                    }
                }
                if !any_clamped {
                    for i in 0..n {
                        if !cache.frozen[i] {
                            let w = if growing {
                                cache.grows[i]
                            } else {
                                cache.shrinks[i]
                            };
                            cache.bases[i] = (cache.bases[i] + diff * (w / total_w))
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
                let c = env.memos.resolve(&el.children[cache.flow_indices[i]]);
                if c.height == Len::Fit
                    && (el_wrap_text(c)
                        || el_wrap(c)
                        || matches!(
                            c.kind,
                            ElKind::Fits | ElKind::Grid(_) | ElKind::Col | ElKind::Row
                        ))
                {
                    let b = cache.bases[i];
                    cache.measured[i] =
                        measure_el(cache, c, env, Size::new(b, row_cross_avail), next_c);
                }
            }
        }

        let final_used: f32 = cache.bases.iter().sum::<f32>() + total_gaps;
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
        cache.cross_sizes.clear();
        let mut max_ascent = 0.0f32;
        let mut max_cross = 0.0f32;
        for i in 0..n {
            let (c, c_main) = (
                env.memos.resolve(&el.children[cache.flow_indices[i]]),
                cache.bases[i],
            );
            let (cross_len, m_cross) = if is_row {
                (c.height, cache.measured[i].h)
            } else {
                (c.width, cache.measured[i].w)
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
            cache.cross_sizes.push((c_cross, eff_align));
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
            let idx = cache.flow_indices[i];
            let (c, c_main, (c_cross, eff_align)) = (
                env.memos.resolve(&el.children[idx]),
                cache.bases[i],
                cache.cross_sizes[i],
            );
            let cross_off = if is_row && eff_align == Align::Baseline {
                (max_ascent - el_ascent(c, c_cross, env.default_font, env.theme))
                    .clamp(0.0, (cross_avail - c_cross).max(0.0))
            } else {
                align_off(cross_avail, c_cross, eff_align)
            };
            cache.nodes[first + idx].rect = if is_row {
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
        cache.nodes[node_idx] = LayoutNode {
            rect,
            first_child: if el.children.is_empty() {
                0
            } else {
                first as u32
            },
            child_count: el.children.len() as u32,
            fits_chosen: None,
            content_w,
            content_h,
        };
        layout_children(cache, el, first, next_c, env);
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
            let first = cache.nodes.len();
            cache
                .nodes
                .resize(first + el.children.len(), LayoutNode::EMPTY);
            let (mut content_w, mut content_h) = (0.0f32, 0.0f32);
            for (i, c) in el.children.iter().enumerate() {
                let c = env.memos.resolve(c);
                if c.overlay {
                    continue;
                }
                let m = measure_el(cache, c, env, child_avail, next_c);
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
                cache.nodes[first + i].rect = Rect {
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
                            cache.nodes[first + i].rect.x -= sx;
                            cache.nodes[first + i].rect.y -= sy;
                        }
                    }
                }
            }
            cache.nodes[node_idx] = LayoutNode {
                rect,
                first_child: if el.children.is_empty() {
                    0
                } else {
                    first as u32
                },
                child_count: el.children.len() as u32,
                fits_chosen: None,
                content_w: out_cw,
                content_h: out_ch,
            };
            layout_children(cache, el, first, next_c, env);
        }
        ElKind::Grid(cols) => {
            let (scroll_x, scroll_y) = el.resolved_scroll_axes();
            let cell_h = if scroll_y { f32::INFINITY } else { inner_h };
            let cols = eff_grid_cols(el, *cols, inner_w);
            let first = cache.nodes.len();
            cache
                .nodes
                .resize(first + el.children.len(), LayoutNode::EMPTY);
            let cws_base = grid_col_widths(
                cache,
                el,
                env,
                cols,
                Size::new(inner_w, inner_h),
                gap,
                next_c,
            );
            cache.flow_indices.clear();
            for (i, c) in el.children.iter().enumerate() {
                if !env.memos.resolve(c).overlay {
                    cache.flow_indices.push(i);
                }
            }
            let (n, rows) = (
                cache.flow_indices.len(),
                cache.flow_indices.len().div_ceil(cols),
            );
            cache.grid_row_h.clear();
            cache.grid_row_h.resize(rows, 0.0);
            cache.measured.clear();
            for pos in 0..n {
                let cw = cache.grid_cws[cws_base + pos % cols];
                let m = measure_el(
                    cache,
                    &el.children[cache.flow_indices[pos]],
                    env,
                    Size::new(cw, cell_h),
                    next_c,
                );
                cache.measured.push(m);
                let rh = &mut cache.grid_row_h[pos / cols];
                *rh = rh.max(m.h);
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
            let content_w = cache.grid_cws[cws_base..cws_base + cols]
                .iter()
                .sum::<f32>()
                + gap * cols.saturating_sub(1) as f32;
            let content_h =
                cache.grid_row_h.iter().sum::<f32>() + row_gap * rows.saturating_sub(1) as f32;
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
                let idx = cache.flow_indices[pos];
                let (c, r, col_idx, m) = (
                    env.memos.resolve(&el.children[idx]),
                    pos / cols,
                    pos % cols,
                    cache.measured[pos],
                );
                if pos > 0 {
                    if col_idx == 0 {
                        x = inner_x;
                        y += cache.grid_row_h[r - 1] + row_gap;
                    } else {
                        x += cache.grid_cws[cws_base + col_idx - 1] + gap;
                    }
                }
                let (col_w, row_h) = (cache.grid_cws[cws_base + col_idx], cache.grid_row_h[r]);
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
                cache.nodes[first + idx].rect = Rect {
                    x: x + justify_off(col_w, cw, eff_j) - sx,
                    y: y + align_off(row_h, ch, eff_a) - sy,
                    w: cw,
                    h: ch,
                };
            }
            cache.grid_cws.truncate(cws_base);
            cache.nodes[node_idx] = LayoutNode {
                rect,
                first_child: if el.children.is_empty() {
                    0
                } else {
                    first as u32
                },
                child_count: el.children.len() as u32,
                fits_chosen: None,
                content_w: if scroll_x { content_w } else { inner_w },
                content_h,
            };
            layout_children(cache, el, first, next_c, env);
        }
        ElKind::Fits => {
            let chosen = pick_fits_child(cache, el, env, inner_avail, next_c);
            if let Some(idx) = chosen {
                let first = cache.nodes.len();
                cache.nodes.push(LayoutNode::EMPTY);
                cache.nodes[node_idx] = LayoutNode {
                    rect,
                    first_child: first as u32,
                    child_count: 1,
                    fits_chosen: chosen,
                    content_w: inner_w,
                    content_h: inner_h,
                };
                let c = env.memos.resolve(&el.children[idx]);
                let m = measure_el(cache, c, env, inner_avail, next_c);
                let crect = Rect {
                    x: inner_x,
                    y: inner_y,
                    w: clamp_w(c, resolve_len(c.width, inner_w, next_c.w, m.w)),
                    h: clamp_h(c, resolve_len(c.height, inner_h, next_c.h, m.h)),
                };
                layout_el(cache, c, first, crect, next_c, env);
            } else {
                cache.nodes[node_idx] = LayoutNode {
                    rect,
                    first_child: 0,
                    child_count: 0,
                    fits_chosen: None,
                    content_w: inner_w,
                    content_h: inner_h,
                };
            }
        }
        _ => {
            cache.nodes[node_idx] = LayoutNode {
                rect,
                first_child: 0,
                child_count: 0,
                fits_chosen: None,
                content_w: inner_w,
                content_h: inner_h,
            };
        }
    }
}

fn layout_positioned_overlay(
    cache: &mut LayoutCache,
    el: &El,
    node_idx: usize,
    env: LayoutEnv<'_>,
) {
    let el = env.memos.resolve(el);
    let m = measure_el(cache, el, env, env.viewport, env.viewport);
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
        && let Some(&anchor) = env.rects.get(&Id::of(&pin.anchor))
    {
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
    layout_el(cache, el, node_idx, r, env.viewport, env);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::{block, grid};

    #[test]
    fn internal_measure_and_grid_cols_guard_non_finite() {
        for bad in [0.0, -5.0, f32::NAN, f32::INFINITY] {
            assert_eq!(
                measure_text_with_face(None, "abc", bad, &[]),
                Size::new(0.0, 0.0)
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

    fn tree(r: &mut Rng, depth: u32, ids: &mut u32) -> El {
        let leaf = depth == 0 || r.below(3) == 0;
        let mut el = if leaf {
            match r.below(3) {
                0 => crate::dsl::text(["Gain", "Mix", "Low cut 120 Hz", "W"][r.below(4) as usize]),
                1 => crate::dsl::spacer(),
                _ => block(r.px(), r.px()),
            }
        } else {
            let kids: Vec<El> = (0..1 + r.below(4))
                .map(|_| tree(r, depth - 1, ids))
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

    fn count(el: &El) -> u64 {
        1 + el.children.iter().map(count).sum::<u64>()
    }
    /// The element at pre-order index `n`.
    fn nth<'a>(el: &'a mut El, n: &mut u64) -> Option<&'a mut El> {
        if *n == 0 {
            return Some(el);
        }
        *n -= 1;
        for c in &mut el.children {
            if let Some(found) = nth(c, n) {
                return Some(found);
            }
        }
        None
    }

    /// Changes exactly one layout input of `x`; every arm makes a value differ from what it was.
    fn mutate(x: &mut Inputs, r: &mut Rng, which: u64) {
        let mut n = r.below(count(&x.root));
        let el = nth(&mut x.root, &mut n).expect("index below the count");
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

    /// The layout key's contract, against a fresh layout as the oracle: an unchanged frame reuses its layout, a
    /// reused layout equals a fresh one, and a change to any one input lays out again and equals a fresh layout.
    #[test]
    fn reused_layout_equals_a_fresh_layout_and_any_changed_input_lays_out_again() {
        let mut r = Rng(0x9e37_79b9_7f4a_7c15);
        for seed in 0..INPUTS * 12 {
            let mut ids = 0;
            let body = tree(&mut r, 4, &mut ids);
            // A pinned overlay (anchor rects are an input) and a scrolled column (scroll offsets are one).
            let mut pinned = block(20.0, 10.0);
            pinned.overlay = true;
            pinned.rare_mut().pin_to = Some(morf_layout::Pin::to("n1"));
            let mut scroller = crate::dsl::col((0..6).map(|_| block(30.0, 12.0)));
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
            let mut kept = LayoutCache::default();
            let first = layout(&mut kept, &x);
            assert!(!kept.reused, "seed {seed}: the first frame lays out");
            assert_eq!(
                layout(&mut kept, &x.clone()),
                first,
                "seed {seed}: a reused layout differs"
            );
            assert!(
                kept.reused,
                "seed {seed}: an unchanged frame reuses its layout"
            );
            let (which, mut y) = (seed % INPUTS, x.clone());
            mutate(&mut y, &mut r, which);
            let got = layout(&mut kept, &y);
            assert!(
                !kept.reused,
                "seed {seed}: input {which} changed, but the layout was reused"
            );
            assert_eq!(
                got,
                layout(&mut LayoutCache::default(), &y),
                "seed {seed}: input {which}"
            );
        }
    }

    fn layout(cache: &mut LayoutCache, x: &Inputs) -> ((Size, Size), String) {
        let memos = MemoStore::default();
        let sizes = layout_root(
            cache,
            &x.root,
            &memos,
            x.viewport,
            x.font.as_ref(),
            &x.theme,
            &x.scroll,
            &x.rects,
        );
        (sizes, format!("{:?}", cache.nodes))
    }

    #[test]
    fn incremental_subtree_cache_reuses_95pct_on_1000_node_tree_with_0_ulp_parity() {
        let theme = Theme::from_look(morf_theme::Look::StudioDark);
        let (memos, scroll, rects) = (MemoStore::default(), FastMap::default(), FastMap::default());
        let vp = Size::new(1200.0, 800.0);
        let build = |meter_h: f32, label: &str| {
            // 21 unchanged panels × 49 nodes each = 1,029+ nodes, plus a fixed-size meter box & fixed-width label.
            let panels: Vec<El> = (0..21)
                .map(|p| {
                    let rows: Vec<El> = (0..12)
                        .map(|r| {
                            crate::dsl::row([
                                block(24.0, 12.0),
                                crate::dsl::text(format!("P{p:02}R{r:02}")),
                                block(30.0, 12.0),
                            ])
                            .gap(2.0)
                        })
                        .collect();
                    crate::dsl::col(rows).gap(2.0).pad(4.0)
                })
                .collect();
            let meter_box = crate::dsl::col([block(20.0, meter_h)]).size(24.0, 100.0);
            let readout = crate::dsl::row([crate::dsl::text(label)]).size(80.0, 20.0);
            crate::dsl::row([crate::dsl::grid(4, panels), meter_box, readout])
                .gap(6.0)
                .pad(6.0)
                .size(1200.0, 800.0)
        };

        let mut inc = LayoutCache::default();
        let tree0 = build(20.0, "12.0 dB");
        let sz0 = layout_root(&mut inc, &tree0, &memos, vp, None, &theme, &scroll, &rects);
        assert!(
            inc.nodes.len() >= 1000,
            "expected >= 1000 nodes, got {}",
            inc.nodes.len()
        );
        assert!(inc.geometry_changed);

        // Mutate ONLY meter_h inside fixed-size meter_box: >= 95% of nodes must copy from prev_nodes & match fresh oracle bit-for-bit.
        let tree1 = build(65.0, "12.0 dB");
        let sz1 = layout_root(&mut inc, &tree1, &memos, vp, None, &theme, &scroll, &rects);
        let mut fresh1 = LayoutCache::default();
        let fsz1 = layout_root(
            &mut fresh1,
            &tree1,
            &memos,
            vp,
            None,
            &theme,
            &scroll,
            &rects,
        );
        assert_eq!(sz1, fsz1);
        assert_eq!(
            format!("{:?}", inc.nodes),
            format!("{:?}", fresh1.nodes),
            "incremental layout must match fresh oracle bit-for-bit"
        );
        let ratio = inc.subtree_reused_nodes as f32 / inc.nodes.len() as f32;
        assert!(
            ratio >= 0.95,
            "expected >= 95% subtree reuse on 1000-node tree, got {:.1}% ({}/{})",
            ratio * 100.0,
            inc.subtree_reused_nodes,
            inc.nodes.len()
        );

        // Mutate ONLY same-width text inside fixed-width readout (identical rects everywhere) -> geometry_changed == false (no layout_gen bump!).
        let tree2 = build(65.0, "12.4 dB");
        let sz2 = layout_root(&mut inc, &tree2, &memos, vp, None, &theme, &scroll, &rects);
        let mut fresh2 = LayoutCache::default();
        let fsz2 = layout_root(
            &mut fresh2,
            &tree2,
            &memos,
            vp,
            None,
            &theme,
            &scroll,
            &rects,
        );
        assert_eq!((sz0.0, sz2), (sz0.0, fsz2));
        assert_eq!(format!("{:?}", inc.nodes), format!("{:?}", fresh2.nodes));
        assert!(
            !inc.geometry_changed,
            "equal-width text change must not mark geometry_changed / bump layout_gen"
        );
    }
}
