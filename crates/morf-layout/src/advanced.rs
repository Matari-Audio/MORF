//! Advanced intrinsic layout primitives: `WrapRow`/`WrapCol` with height-for-width
//! re-measurement, `fits![...]`, `StickyPin`, `ContainerLen` (`cq`), `Turn` quarter-turn
//! axis swapping, `InsufficientSpace` floor reporting, and topological `PinGraph`.

use std::collections::{HashMap, VecDeque};
use std::fmt;

use morf_core::{Rect, Size};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Constraints {
    pub min: Size,
    pub max: Size,
}

impl Constraints {
    #[must_use]
    pub const fn loose(max: Size) -> Self { Self { min: Size::new(0.0, 0.0), max } }
    #[must_use]
    pub const fn tight_width(w: f32, max_h: f32) -> Self { Self { min: Size::new(w, 0.0), max: Size::new(w, max_h) } }
    #[must_use]
    pub const fn tight_height(max_w: f32, h: f32) -> Self { Self { min: Size::new(0.0, h), max: Size::new(max_w, h) } }
    #[must_use]
    pub fn clamp(self, s: Size) -> Size {
        Size::new(s.w.clamp(self.min.w, self.max.w.max(self.min.w)), s.h.clamp(self.min.h, self.max.h.max(self.min.h)))
    }
}

pub trait Measurable {
    fn measure(&self, offer: Constraints) -> Size;
    fn height_for_width(&self, width: f32) -> f32 { self.measure(Constraints::tight_width(width, f32::INFINITY)).h }
    fn width_for_height(&self, height: f32) -> f32 { self.measure(Constraints::tight_height(f32::INFINITY, height)).w }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FixedLeaf(pub Size);

impl Measurable for FixedLeaf {
    fn measure(&self, _offer: Constraints) -> Size { self.0 }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReflowLeaf {
    pub intrinsic: Size,
    pub area: f32,
}

impl ReflowLeaf {
    #[must_use]
    pub fn new(w: f32, h: f32) -> Self { Self { intrinsic: Size::new(w, h), area: w.max(0.0) * h.max(0.0) } }
}

impl Measurable for ReflowLeaf {
    fn measure(&self, offer: Constraints) -> Size {
        let w = self.intrinsic.w.min(offer.max.w).max(offer.min.w);
        if w < self.intrinsic.w && w > 1e-4 { Size::new(w, (self.area / w).max(self.intrinsic.h)) } else { self.intrinsic }
    }

    fn height_for_width(&self, width: f32) -> f32 {
        if width > 1e-4 && width < self.intrinsic.w { (self.area / width).max(self.intrinsic.h) } else { self.intrinsic.h }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WrapLayout {
    pub size: Size,
    pub frames: Vec<Rect>,
    pub line_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct WrapRow {
    pub main_gap: f32,
    pub cross_gap: f32,
}

impl WrapRow {
    #[must_use]
    pub const fn new(main_gap: f32, cross_gap: f32) -> Self { Self { main_gap, cross_gap } }

    #[must_use]
    pub fn layout(&self, items: &[&dyn Measurable], offer: Constraints) -> WrapLayout {
        let max_w = offer.max.w.max(0.0);
        let loose = Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY));
        let mut frames = Vec::with_capacity(items.len());
        let (mut cx, mut cy, mut line_h, mut used_w) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
        let mut line_count = usize::from(!items.is_empty());

        for item in items {
            let nat = item.measure(loose);
            if cx > 0.0 && cx + self.main_gap + nat.w > max_w {
                used_w = used_w.max(cx);
                cy += line_h + self.cross_gap;
                cx = 0.0;
                line_h = 0.0;
                line_count += 1;
            }
            let x = if cx > 0.0 { cx + self.main_gap } else { 0.0 };
            let rem = (max_w - x).max(0.0);
            let (w, h) = if nat.w > rem && rem.is_finite() { (rem, item.height_for_width(rem)) } else { (nat.w, nat.h) };
            frames.push(Rect::new(x, cy, w, h));
            cx = x + w;
            line_h = line_h.max(h);
        }

        used_w = used_w.max(cx);
        let used_h = if items.is_empty() { 0.0 } else { cy + line_h };
        WrapLayout { size: offer.clamp(Size::new(used_w, used_h)), frames, line_count }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InsufficientSpace {
    pub needs: (f32, f32),
    pub offered: (f32, f32),
}

impl InsufficientSpace {
    pub fn check(needs: Size, offered: Size) -> Result<(), Self> {
        if offered.w + 1e-3 >= needs.w && offered.h + 1e-3 >= needs.h { Ok(()) } else { Err(Self::new(needs, offered)) }
    }

    pub const fn new(needs: Size, offered: Size) -> Self { Self { needs: (needs.w, needs.h), offered: (offered.w, offered.h) } }

    #[must_use]
    pub fn host_scale_factor(self) -> f32 {
        let sx = if self.needs.0 > 1e-6 { (self.offered.0.max(0.0) / self.needs.0).min(1.0) } else { 1.0 };
        let sy = if self.needs.1 > 1e-6 { (self.offered.1.max(0.0) / self.needs.1).min(1.0) } else { 1.0 };
        sx.min(sy).clamp(0.0, 1.0)
    }
}

impl fmt::Display for InsufficientSpace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "insufficient space: needs ({:.1}x{:.1}), offered ({:.1}x{:.1}), scale={:.3}",
            self.needs.0, self.needs.1, self.offered.0, self.offered.1, self.host_scale_factor()
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitsSelection {
    pub index: usize,
    pub size: Size,
    pub fits: bool,
    pub shortage: Option<InsufficientSpace>,
}

#[derive(Debug, Clone)]
pub struct FitsCandidate<T: Measurable> {
    candidates: Vec<T>,
}

impl<T: Measurable> FitsCandidate<T> {
    #[must_use]
    pub fn new(candidates: Vec<T>) -> Self { Self { candidates } }

    #[must_use]
    pub fn select(&self, offer: Constraints) -> Option<FitsSelection> {
        let loose = Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY));
        let mut last = None;
        for (index, cand) in self.candidates.iter().enumerate() {
            let size = cand.measure(loose);
            if size.w <= offer.max.w + 1e-4 && size.h <= offer.max.h + 1e-4 {
                return Some(FitsSelection { index, size, fits: true, shortage: None });
            }
            last = Some((index, size));
        }
        last.map(|(index, size)| FitsSelection {
            index,
            size,
            fits: false,
            shortage: Some(InsufficientSpace::new(size, offer.max)),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StickyPin {
    pub header: Rect,
    pub section: Rect,
    pub inset: f32,
}

impl StickyPin {
    #[must_use]
    pub const fn new(header: Rect, section: Rect, inset: f32) -> Self { Self { header, section, inset } }

    #[must_use]
    pub fn resolve_vertical(self, viewport: Rect) -> Rect {
        let min_y = self.section.y;
        let max_y = (self.section.y + self.section.h - self.header.h).max(min_y);
        Rect::new(self.header.x, (viewport.y + self.inset).clamp(min_y, max_y), self.header.w, self.header.h)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ContainerLen {
    WidthPct(f32),
    HeightPct(f32),
}

#[must_use]
pub const fn cq(pct: f32) -> ContainerLen { ContainerLen::WidthPct(pct) }

impl ContainerLen {
    #[must_use]
    pub fn resolve_ancestors(self, ancestors: &[Option<Size>]) -> Option<f32> {
        let c = ancestors.iter().rev().find_map(|s| *s)?;
        Some(match self {
            Self::WidthPct(p) => c.w * (p * 0.01),
            Self::HeightPct(p) => c.h * (p * 0.01),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Turn {
    #[default]
    None,
    Cw,
    Ccw,
}

impl Turn {
    #[must_use]
    pub const fn transform_size(self, s: Size) -> Size {
        match self {
            Self::None => s,
            Self::Cw | Self::Ccw => Size::new(s.h, s.w),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PinId(pub usize);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinEdge { Top, Bottom, Left, Right }

impl PinEdge {
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
            Self::Top => Self::Bottom,
            Self::Bottom => Self::Top,
            Self::Left => Self::Right,
            Self::Right => Self::Left,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PinTarget { BaseRect(Rect), Node(PinId) }

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinSpec {
    pub id: PinId,
    pub target: PinTarget,
    pub size: Size,
    pub edge: PinEdge,
    pub gap: f32,
    pub flip_on_overflow: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedPin {
    pub id: PinId,
    pub rect: Rect,
    pub flipped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinGraphError {
    DuplicateId(PinId),
    UnknownTarget(PinId),
    CycleDetected,
}

/// Topological dependency-ordered pin resolver (fixes nested-float single-pass lag).
#[derive(Debug, Default, Clone)]
pub struct PinGraph {
    nodes: Vec<PinSpec>,
}

impl PinGraph {
    pub fn push(&mut self, spec: PinSpec) { self.nodes.push(spec); }

    pub fn resolve(&self, vp: Rect) -> Result<HashMap<PinId, ResolvedPin>, PinGraphError> {
        let mut by_id: HashMap<PinId, &PinSpec> = HashMap::with_capacity(self.nodes.len());
        for s in &self.nodes {
            if by_id.insert(s.id, s).is_some() { return Err(PinGraphError::DuplicateId(s.id)); }
        }
        let mut indeg: HashMap<PinId, usize> = self.nodes.iter().map(|s| (s.id, 0)).collect();
        let mut children: HashMap<PinId, Vec<PinId>> = HashMap::new();
        for s in &self.nodes {
            if let PinTarget::Node(parent) = s.target {
                if !by_id.contains_key(&parent) { return Err(PinGraphError::UnknownTarget(parent)); }
                *indeg.get_mut(&s.id).expect("id") += 1;
                children.entry(parent).or_default().push(s.id);
            }
        }
        let mut queue: VecDeque<PinId> = self.nodes.iter().filter(|s| indeg[&s.id] == 0).map(|s| s.id).collect();
        let mut out: HashMap<PinId, ResolvedPin> = HashMap::with_capacity(self.nodes.len());

        while let Some(id) = queue.pop_front() {
            let s = by_id[&id];
            let anchor = match s.target { PinTarget::BaseRect(r) => r, PinTarget::Node(p) => out[&p].rect };
            let place = |edge: PinEdge| match edge {
                PinEdge::Top => Rect::new(anchor.x, anchor.y - s.gap - s.size.h, s.size.w, s.size.h),
                PinEdge::Bottom => Rect::new(anchor.x, anchor.y + anchor.h + s.gap, s.size.w, s.size.h),
                PinEdge::Left => Rect::new(anchor.x - s.gap - s.size.w, anchor.y, s.size.w, s.size.h),
                PinEdge::Right => Rect::new(anchor.x + anchor.w + s.gap, anchor.y, s.size.w, s.size.h),
            };
            let primary = place(s.edge);
            let overflows = primary.x < vp.x || primary.y < vp.y || primary.x + primary.w > vp.x + vp.w || primary.y + primary.h > vp.y + vp.h;
            let (rect, flipped) = if s.flip_on_overflow && overflows { (place(s.edge.opposite()), true) } else { (primary, false) };
            out.insert(id, ResolvedPin { id, rect, flipped });
            if let Some(deps) = children.get(&id) {
                for &child in deps {
                    let d = indeg.get_mut(&child).expect("child");
                    *d -= 1;
                    if *d == 0 { queue.push_back(child); }
                }
            }
        }
        if out.len() != self.nodes.len() { return Err(PinGraphError::CycleDetected); }
        Ok(out)
    }
}

/// Cross-axis alignment of a pinned popover against its anchor trigger.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum PinAlign { #[default] Start, Center, End }

/// Anchoring specification for a popover/menu overlay (`Pin::to(id).below().align_end()`).
#[derive(Debug, Clone, PartialEq)]
pub struct Pin {
    pub anchor: String,
    pub edge: PinEdge,
    pub align: PinAlign,
    pub gap: f32,
    pub match_width: bool,
}

impl Pin {
    #[must_use] pub fn to(anchor: impl Into<String>) -> Self { Self { anchor: anchor.into(), edge: PinEdge::Bottom, align: PinAlign::Start, gap: 2.0, match_width: false } }
    #[must_use] pub const fn edge(mut self, edge: PinEdge) -> Self { self.edge = edge; self }
    #[must_use] pub const fn below(self) -> Self { self.edge(PinEdge::Bottom) }
    #[must_use] pub const fn above(self) -> Self { self.edge(PinEdge::Top) }
    #[must_use] pub const fn left(self) -> Self { self.edge(PinEdge::Left) }
    #[must_use] pub const fn right(self) -> Self { self.edge(PinEdge::Right) }
    #[must_use] pub const fn align(mut self, align: PinAlign) -> Self { self.align = align; self }
    #[must_use] pub const fn align_start(self) -> Self { self.align(PinAlign::Start) }
    #[must_use] pub const fn align_center(self) -> Self { self.align(PinAlign::Center) }
    #[must_use] pub const fn align_end(self) -> Self { self.align(PinAlign::End) }
    #[must_use] pub const fn gap(mut self, px: f32) -> Self { self.gap = px; self }
    #[must_use] pub const fn match_width(mut self) -> Self { self.match_width = true; self }
}

/// Resolves a pinned popover rect against `anchor` inside `viewport`, flipping across
/// primary and alignment edges when it would overflow, then clamping to stay on screen.
#[must_use]
pub fn resolve_pin_rect(anchor: Rect, size: Size, viewport: Size, edge: PinEdge, align: PinAlign, gap: f32) -> Rect {
    let (w, h, gap) = (size.w.max(0.0), size.h.max(0.0), if gap.is_finite() { gap.max(0.0) } else { 0.0 });
    let align_axis = |a0: f32, a_len: f32, p_len: f32, vp_len: f32| match align {
        PinAlign::Start => if a0 + p_len > vp_len && a0 + a_len - p_len >= 0.0 { a0 + a_len - p_len } else { a0 },
        PinAlign::End => if a0 + a_len - p_len < 0.0 && a0 + p_len <= vp_len { a0 } else { a0 + a_len - p_len },
        PinAlign::Center => a0 + (a_len - p_len) * 0.5,
    };
    let (ox, oy) = match edge {
        PinEdge::Bottom => {
            let below = anchor.y + anchor.h + gap;
            let y = if below + h > viewport.h && anchor.y - h - gap >= 0.0 { anchor.y - h - gap } else { below };
            (align_axis(anchor.x, anchor.w, w, viewport.w), y)
        }
        PinEdge::Top => {
            let above = anchor.y - h - gap;
            let y = if above < 0.0 && anchor.y + anchor.h + gap + h <= viewport.h { anchor.y + anchor.h + gap } else { above };
            (align_axis(anchor.x, anchor.w, w, viewport.w), y)
        }
        PinEdge::Right => {
            let right = anchor.x + anchor.w + gap;
            let x = if right + w > viewport.w && anchor.x - w - gap >= 0.0 { anchor.x - w - gap } else { right };
            (x, align_axis(anchor.y, anchor.h, h, viewport.h))
        }
        PinEdge::Left => {
            let left = anchor.x - w - gap;
            let x = if left < 0.0 && anchor.x + anchor.w + gap + w <= viewport.w { anchor.x + anchor.w + gap } else { left };
            (x, align_axis(anchor.y, anchor.h, h, viewport.h))
        }
    };
    Rect::new(ox.clamp(0.0, (viewport.w - w).max(0.0)), oy.clamp(0.0, (viewport.h - h).max(0.0)), w, h)
}
