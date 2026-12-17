//! Compact plugin-sized OKLCH component kit, layout contracts, and axiom audits.

use crate::{Key, Rect};

/// Perceptual OKLCH color token with alpha (`l` in 0..=1, `c` >= 0, `h` in 0..360).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Oklch {
    pub l: f32,
    pub c: f32,
    pub h: f32,
    pub a: f32,
}

impl Oklch {
    pub const fn new(l: f32, c: f32, h: f32, a: f32) -> Self {
        Self { l, c, h, a }
    }
    pub const fn opaque(l: f32, c: f32, h: f32) -> Self {
        Self { l, c, h, a: 1.0 }
    }
    #[inline]
    pub fn lightness_delta(self, other: Self) -> f32 {
        (self.l - other.l).abs()
    }
    #[inline]
    pub fn meets_apca_delta(self, bg: Self, min_delta: f32) -> bool {
        self.lightness_delta(bg) >= min_delta
    }
    /// Relative WCAG luminance (`0.0..=1.0`) converted from OKLCH via OKLab -> LMS -> linear sRGB.
    pub fn relative_luminance(self) -> f32 {
        let (sin_h, cos_h) = self.h.to_radians().sin_cos();
        let (a, b) = (self.c * cos_h, self.c * sin_h);
        let (l_, m_, s_) = (
            self.l + 0.39633778 * a + 0.21580376 * b,
            self.l - 0.10556135 * a - 0.06385417 * b,
            self.l - 0.08948418 * a - 1.2914855 * b,
        );
        let (l, m, s) = (l_ * l_ * l_, m_ * m_ * m_, s_ * s_ * s_);
        let r = (4.0767417 * l - 3.3077116 * m + 0.23096994 * s).clamp(0.0, 1.0);
        let g = (-1.268438 * l + 2.6097574 * m - 0.34131938 * s).clamp(0.0, 1.0);
        let bl = (-0.0041960863 * l - 0.7034186 * m + 1.7076147 * s).clamp(0.0, 1.0);
        (0.2126 * r + 0.7152 * g + 0.0722 * bl).clamp(0.0, 1.0)
    }
    /// WCAG 2.1 contrast ratio (`1.0..=21.0`) against `bg`.
    pub fn contrast_ratio(self, bg: Self) -> f32 {
        let (y1, y2) = (self.relative_luminance(), bg.relative_luminance());
        let (hi, lo) = if y1 >= y2 { (y1, y2) } else { (y2, y1) };
        (hi + 0.05) / (lo + 0.05)
    }
}

/// Material 3 Expressive shape scale tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeToken {
    None,
    ExtraSmall,
    Small,
    Medium,
    Large,
    LargeIncreased,
    ExtraLarge,
    ExtraLargeIncreased,
    ExtraExtraLarge,
    Full,
}

impl ShapeToken {
    /// Ordered fixed-radius M3 Expressive shape scale (0dp -> 48dp).
    pub const FIXED_SCALE: [Self; 9] = [
        Self::None,
        Self::ExtraSmall,
        Self::Small,
        Self::Medium,
        Self::Large,
        Self::LargeIncreased,
        Self::ExtraLarge,
        Self::ExtraLargeIncreased,
        Self::ExtraExtraLarge,
    ];
    /// Base corner radius in logical pixels (`None` for `Full`, which scales with bounds).
    pub const fn base_radius(self) -> Option<f32> {
        match self {
            Self::None => Some(0.0),
            Self::ExtraSmall => Some(4.0),
            Self::Small => Some(8.0),
            Self::Medium => Some(12.0),
            Self::Large => Some(16.0),
            Self::LargeIncreased => Some(20.0),
            Self::ExtraLarge => Some(28.0),
            Self::ExtraLargeIncreased => Some(32.0),
            Self::ExtraExtraLarge => Some(48.0),
            Self::Full => None,
        }
    }
    /// Resolve corner radius for `(w, h)`; `Full` resolves to `min(w, h) * 0.5`.
    pub fn resolve(self, w: f32, h: f32) -> f32 {
        let m = w.max(0.0).min(h.max(0.0)) * 0.5;
        self.base_radius().map_or(m, |r| r.min(m))
    }
    pub fn corners(self, w: f32, h: f32) -> ShapeCorners {
        ShapeCorners::uniform(self.resolve(w, h))
    }
}

/// Asymmetrical four-corner radii `[top_left, top_right, bottom_right, bottom_left]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeCorners(pub [f32; 4]);

impl ShapeCorners {
    pub const fn uniform(r: f32) -> Self {
        Self([r, r, r, r])
    }
    pub const fn new(tl: f32, tr: f32, br: f32, bl: f32) -> Self {
        Self([tl, tr, br, bl])
    }
    pub fn from_tokens(t: [ShapeToken; 4], w: f32, h: f32) -> Self {
        Self([
            t[0].resolve(w, h),
            t[1].resolve(w, h),
            t[2].resolve(w, h),
            t[3].resolve(w, h),
        ])
    }
    pub fn clamped(self, w: f32, h: f32) -> Self {
        let (m, [a, b, c, d]) = (w.max(0.0).min(h.max(0.0)) * 0.5, self.0);
        Self([
            a.clamp(0.0, m),
            b.clamp(0.0, m),
            c.clamp(0.0, m),
            d.clamp(0.0, m),
        ])
    }
}

/// Interaction-driven shape morphing between two corner configurations (e.g. square <-> pill).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeMorph {
    pub from: ShapeToken,
    pub to: ShapeToken,
}

impl ShapeMorph {
    pub const fn new(from: ShapeToken, to: ShapeToken) -> Self {
        Self { from, to }
    }
    /// Interpolate between `from` and `to` corner radii with `t` clamped to `0.0..=1.0`.
    pub fn lerp(from: ShapeCorners, to: ShapeCorners, t: f32) -> ShapeCorners {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let ([a0, a1, a2, a3], [b0, b1, b2, b3]) = (from.0, to.0);
        ShapeCorners([
            a0 + (b0 - a0) * t,
            a1 + (b1 - a1) * t,
            a2 + (b2 - a2) * t,
            a3 + (b3 - a3) * t,
        ])
    }
    pub fn sample(self, w: f32, h: f32, t: f32) -> ShapeCorners {
        Self::lerp(self.from.corners(w, h), self.to.corners(w, h), t)
    }
}

/// Material 3 state-layer opacity tokens for interactive feedback & disabled states.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StateLayer {
    pub hover: f32,
    pub focus: f32,
    pub pressed: f32,
    pub dragged: f32,
    pub disabled_container: f32,
    pub disabled_content: f32,
}

impl StateLayer {
    pub const fn m3() -> Self {
        Self {
            hover: 0.08,
            focus: 0.10,
            pressed: 0.10,
            dragged: 0.16,
            disabled_container: 0.12,
            disabled_content: 0.38,
        }
    }
    /// Composite a state-layer `tint` over `surface` at `opacity` (clamped `0..=1`).
    pub fn blend(surface: Oklch, tint: Oklch, opacity: f32) -> Oklch {
        let t = if opacity.is_finite() {
            opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        Oklch::new(
            surface.l + (tint.l - surface.l) * t,
            surface.c + (tint.c - surface.c) * t,
            if t > 0.0 && tint.c > surface.c {
                tint.h
            } else {
                surface.h
            },
            surface.a,
        )
    }
}

impl Default for StateLayer {
    fn default() -> Self {
        Self::m3()
    }
}

/// Second-order spring physics parameters (`stiffness > 0`, `damping_ratio > 0`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpringSpec {
    pub stiffness: f32,
    pub damping_ratio: f32,
}

impl SpringSpec {
    pub const fn new(stiffness: f32, damping_ratio: f32) -> Self {
        Self {
            stiffness,
            damping_ratio,
        }
    }
    pub const fn allows_overshoot(self) -> bool {
        self.damping_ratio < 1.0
    }
    pub const fn is_critically_damped(self) -> bool {
        self.damping_ratio >= 1.0
    }
}

/// Material 3 Expressive spring motion tokens (Spatial allows bounce; Effects never overshoot).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionToken {
    FastSpatial,
    DefaultSpatial,
    SlowSpatial,
    FastEffects,
    DefaultEffects,
    SlowEffects,
}

impl MotionToken {
    pub const ALL: [Self; 6] = [
        Self::FastSpatial,
        Self::DefaultSpatial,
        Self::SlowSpatial,
        Self::FastEffects,
        Self::DefaultEffects,
        Self::SlowEffects,
    ];
    pub const fn spring(self) -> SpringSpec {
        match self {
            Self::FastSpatial => SpringSpec::new(800.0, 0.6),
            Self::DefaultSpatial => SpringSpec::new(380.0, 0.8),
            Self::SlowSpatial => SpringSpec::new(200.0, 0.8),
            Self::FastEffects => SpringSpec::new(3800.0, 1.0),
            Self::DefaultEffects => SpringSpec::new(1600.0, 1.0),
            Self::SlowEffects => SpringSpec::new(800.0, 1.0),
        }
    }
    pub const fn is_spatial(self) -> bool {
        matches!(
            self,
            Self::FastSpatial | Self::DefaultSpatial | Self::SlowSpatial
        )
    }
    pub const fn is_effects(self) -> bool {
        !self.is_spatial()
    }
}

/// Compact plugin-sized OKLCH design tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct KitTokens {
    pub surface: Oklch,
    pub surface_raised: Oklch,
    pub border: Oklch,
    pub focus_ring: Oklch,
    pub accent: Oklch,
    pub text: Oklch,
    pub text_muted: Oklch,
    pub danger: Oklch,
    pub radius_sm: f32,
    pub pad_sm: f32,
    pub row_h: f32,
    pub icon_slot: f32,
    pub state_layer: StateLayer,
}

impl KitTokens {
    pub const fn studio_dark() -> Self {
        Self {
            surface: Oklch::opaque(0.18, 0.010, 250.0),
            surface_raised: Oklch::opaque(0.23, 0.012, 250.0),
            border: Oklch::opaque(0.32, 0.015, 250.0),
            focus_ring: Oklch::opaque(0.75, 0.160, 225.0),
            accent: Oklch::opaque(0.70, 0.180, 225.0),
            text: Oklch::opaque(0.93, 0.010, 250.0),
            text_muted: Oklch::opaque(0.68, 0.015, 250.0),
            danger: Oklch::opaque(0.64, 0.210, 25.0),
            radius_sm: 4.0,
            pad_sm: 6.0,
            row_h: 26.0,
            icon_slot: 24.0,
            state_layer: StateLayer::m3(),
        }
    }
}

impl Default for KitTokens {
    fn default() -> Self {
        Self::studio_dark()
    }
}

/// Truncate `text` to at most `max_chars` characters, appending `'…'` when shortened.
pub fn truncate_ellipsis_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    if text.chars().count() <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

/// Truncate `text` with `'…'` using `measure_fn` so rendered width never exceeds `max_w`.
pub fn truncate_ellipsis(
    text: &str,
    max_w: f32,
    mut measure_fn: impl FnMut(&str) -> f32,
) -> String {
    if !max_w.is_finite() || max_w <= 0.0 {
        return String::new();
    }
    if measure_fn(text) <= max_w {
        return text.to_owned();
    }
    if measure_fn("…") > max_w {
        return String::new();
    }
    let boundaries: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let (mut lo, mut hi, mut best) = (0usize, boundaries.len(), 0usize);
    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let end = boundaries.get(mid).copied().unwrap_or(text.len());
        let mut cand = String::with_capacity(end + 3);
        cand.push_str(&text[..end]);
        cand.push('…');
        if measure_fn(&cand) <= max_w {
            best = end;
            lo = mid + 1;
        } else if mid == 0 {
            break;
        } else {
            hi = mid - 1;
        }
    }
    let mut out = String::with_capacity(best + 3);
    out.push_str(&text[..best]);
    out.push('…');
    out
}

/// Expand `visible` hit target symmetrically to at least `min_hit × min_hit`.
pub fn expand_hit_at_least(visible: Rect, min_hit: f32) -> Rect {
    let m = min_hit.max(0.0);
    let (w, h) = (visible.w.max(m), visible.h.max(m));
    Rect::new(
        visible.x - (w - visible.w) * 0.5,
        visible.y - (h - visible.h) * 0.5,
        w,
        h,
    )
}

/// Clamp `hit` rectangle so it never extends outside `slot`.
pub fn clamp_hit_to_slot(hit: Rect, slot: Rect) -> Rect {
    let (x0, y0) = (hit.x.max(slot.x), hit.y.max(slot.y));
    let (x1, y1) = (
        (hit.x + hit.w).min(slot.x + slot.w),
        (hit.y + hit.h).min(slot.y + slot.h),
    );
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

#[inline]
pub fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.w > 0.0
        && a.h > 0.0
        && b.w > 0.0
        && b.h > 0.0
        && a.x < b.x + b.w
        && a.x + a.w > b.x
        && a.y < b.y + b.h
        && a.y + a.h > b.y
}

#[inline]
pub fn rect_contains_rect(outer: Rect, inner: Rect) -> bool {
    const EPS: f32 = 1e-4;
    inner.x >= outer.x - EPS
        && inner.y >= outer.y - EPS
        && inner.x + inner.w <= outer.x + outer.w + EPS
        && inner.y + inner.h <= outer.y + outer.h + EPS
}

/// Field layout with fixed leading/trailing `icon_slot` (`24×24`) and `grow(1)` text with `min_w = 0`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FieldSlotLayout {
    pub leading_rect: Option<Rect>,
    pub text_rect: Rect,
    pub text_min_w: f32,
    pub text_grow: f32,
    pub trailing_rect: Option<Rect>,
}

impl FieldSlotLayout {
    pub fn compute(
        slot: Rect,
        has_leading: bool,
        has_trailing: bool,
        icon_slot: f32,
        gap: f32,
        pad_x: f32,
    ) -> Self {
        let (icon_w, gap, pad_x) = (icon_slot.max(0.0), gap.max(0.0), pad_x.max(0.0));
        let (inner_x, inner_w) = (
            (slot.x + pad_x).min(slot.x + slot.w),
            (slot.w - 2.0 * pad_x).max(0.0),
        );
        let (slot_h, icon_h) = (slot.h.max(0.0), icon_w.min(slot.h.max(0.0)));
        let icon_y = slot.y + (slot_h - icon_h) * 0.5;
        let leading_rect =
            has_leading.then(|| Rect::new(inner_x, icon_y, icon_w.min(inner_w), icon_h));
        let used_left = leading_rect.map_or(0.0, |r| r.w + gap).min(inner_w);
        let avail_right = (inner_w - used_left).max(0.0);
        let trailing_rect = has_trailing.then(|| {
            let w = icon_w.min(avail_right);
            Rect::new(inner_x + inner_w - w, icon_y, w, icon_h)
        });
        let used_right = trailing_rect.map_or(0.0, |r| r.w + gap).min(avail_right);
        Self {
            leading_rect,
            text_rect: Rect::new(
                inner_x + used_left,
                slot.y,
                (inner_w - used_left - used_right).max(0.0),
                slot_h,
            ),
            text_min_w: 0.0,
            text_grow: 1.0,
            trailing_rect,
        }
    }
    pub fn from_tokens(
        slot: Rect,
        has_leading: bool,
        has_trailing: bool,
        tokens: &KitTokens,
    ) -> Self {
        Self::compute(
            slot,
            has_leading,
            has_trailing,
            tokens.icon_slot,
            4.0,
            tokens.pad_sm,
        )
    }
}

/// Specification for an item in a `ResponsiveRow`.
#[derive(Debug, Clone, PartialEq)]
pub struct RowItemSpec {
    pub id: String,
    pub min_w: f32,
    pub pref_w: f32,
    pub optional: bool,
    pub truncatable: bool,
}

impl RowItemSpec {
    pub fn new(
        id: impl Into<String>,
        min_w: f32,
        pref_w: f32,
        optional: bool,
        truncatable: bool,
    ) -> Self {
        let min_w = min_w.max(0.0);
        Self {
            id: id.into(),
            min_w,
            pref_w: pref_w.max(min_w),
            optional,
            truncatable,
        }
    }
}

/// Resolved placement for a `ResponsiveRow` item.
#[derive(Debug, Clone, PartialEq)]
pub struct RowItemLayout {
    pub id: String,
    pub x: f32,
    pub w: f32,
    pub visible: bool,
    pub truncated: bool,
}

/// Horizontal row that hides optional items and truncates/shrinks before overlapping.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponsiveRow {
    pub gap: f32,
    pub items: Vec<RowItemSpec>,
}

impl ResponsiveRow {
    pub fn new(gap: f32, items: Vec<RowItemSpec>) -> Self {
        Self {
            gap: gap.max(0.0),
            items,
        }
    }
    pub fn layout(&self, avail_w: f32) -> Vec<RowItemLayout> {
        degrade_row_with_gap(&self.items, self.gap, avail_w)
    }
}

/// Degrade `items` within `avail_w` (4px default gap) without overlap.
pub fn degrade_row(items: &[RowItemSpec], avail_w: f32) -> Vec<RowItemLayout> {
    degrade_row_with_gap(items, 4.0, avail_w)
}

/// Degrade `items` within `avail_w` and explicit `gap` without overlap.
pub fn degrade_row_with_gap(items: &[RowItemSpec], gap: f32, avail_w: f32) -> Vec<RowItemLayout> {
    let (gap, avail_w, n) = (gap.max(0.0), avail_w.max(0.0), items.len());
    if n == 0 {
        return Vec::new();
    }
    let mut visible = vec![true; n];
    let needed_min = |vis: &[bool]| -> f32 {
        let count = vis.iter().filter(|&&v| v).count();
        items
            .iter()
            .zip(vis)
            .filter(|(_, v)| **v)
            .map(|(it, _)| it.min_w)
            .sum::<f32>()
            + gap * count.saturating_sub(1) as f32
    };
    while needed_min(&visible) > avail_w {
        if let Some(idx) = (0..n).rev().find(|&i| visible[i] && items[i].optional) {
            visible[idx] = false;
        } else {
            break;
        }
    }
    let vis_count = visible.iter().filter(|&&v| v).count();
    let budget = (avail_w - gap * vis_count.saturating_sub(1) as f32).max(0.0);
    let sum_min: f32 = items
        .iter()
        .zip(&visible)
        .filter(|(_, v)| **v)
        .map(|(it, _)| it.min_w)
        .sum();
    let mut widths = vec![0.0f32; n];
    if sum_min <= budget {
        let mut extra = budget - sum_min;
        for i in 0..n {
            if !visible[i] {
                continue;
            }
            let give = (items[i].pref_w - items[i].min_w).max(0.0).min(extra);
            widths[i] = items[i].min_w + give;
            extra -= give;
        }
    } else {
        let non_trunc_min: f32 = items
            .iter()
            .zip(&visible)
            .filter(|(it, v)| **v && !it.truncatable)
            .map(|(it, _)| it.min_w)
            .sum();
        let trunc_min: f32 = items
            .iter()
            .zip(&visible)
            .filter(|(it, v)| **v && it.truncatable)
            .map(|(it, _)| it.min_w)
            .sum();
        if non_trunc_min <= budget && trunc_min > 0.0 {
            let tb = (budget - non_trunc_min).max(0.0);
            for i in 0..n {
                if visible[i] {
                    widths[i] = if items[i].truncatable {
                        tb * (items[i].min_w / trunc_min)
                    } else {
                        items[i].min_w
                    };
                }
            }
        } else if sum_min > 0.0 {
            let ratio = budget / sum_min;
            for i in 0..n {
                if visible[i] {
                    widths[i] = items[i].min_w * ratio;
                }
            }
        }
    }
    let (mut x, mut out) = (0.0f32, Vec::with_capacity(n));
    for i in 0..n {
        if !visible[i] {
            out.push(RowItemLayout {
                id: items[i].id.clone(),
                x: 0.0,
                w: 0.0,
                visible: false,
                truncated: false,
            });
        } else {
            let (item_x, w) = (
                x.min(avail_w),
                widths[i].min((avail_w - x.min(avail_w)).max(0.0)),
            );
            out.push(RowItemLayout {
                id: items[i].id.clone(),
                x: item_x,
                w,
                visible: true,
                truncated: w + 1e-3 < items[i].pref_w,
            });
            x = (item_x + w + gap).min(avail_w);
        }
    }
    out
}

/// Gesture lifecycle events emitted by continuous controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditEvent {
    Begin,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContinuousKind {
    Fader,
    Slider,
    Knob,
}

/// Contract-compliant Fader / Slider / Knob interaction model.
#[derive(Debug, Clone)]
pub struct ContinuousContract {
    pub kind: ContinuousKind,
    pub norm: f32,
    pub default_norm: f32,
    pub dragging: bool,
    pub active_on_handle: bool,
    pub tooltip: Option<String>,
    pub events: Vec<EditEvent>,
}

impl ContinuousContract {
    pub fn new(kind: ContinuousKind, norm: f32, default_norm: f32) -> Self {
        Self {
            kind,
            norm: norm.clamp(0.0, 1.0),
            default_norm: default_norm.clamp(0.0, 1.0),
            dragging: false,
            active_on_handle: false,
            tooltip: None,
            events: Vec::new(),
        }
    }
    /// Press anywhere on track or handle; double-click resets to `default_norm`.
    pub fn press_at(&mut self, pointer_norm: f32, on_handle: bool, double_click: bool) {
        if double_click {
            self.norm = self.default_norm;
            self.tooltip = Some(self.format_tooltip("%"));
            return;
        }
        if !self.dragging {
            self.dragging = true;
            self.events.push(EditEvent::Begin);
        }
        self.active_on_handle = on_handle;
        if matches!(self.kind, ContinuousKind::Fader | ContinuousKind::Slider) && !on_handle {
            self.norm = pointer_norm.clamp(0.0, 1.0);
        }
        self.tooltip = Some(self.format_tooltip("%"));
    }
    pub fn drag(&mut self, delta_norm: f32, shift: bool) {
        if !self.dragging {
            return;
        }
        self.norm = (self.norm + delta_norm * if shift { 0.1 } else { 1.0 }).clamp(0.0, 1.0);
        self.tooltip = Some(self.format_tooltip("%"));
    }
    pub fn wheel(&mut self, steps: f32, shift: bool) {
        self.norm = (self.norm + steps * if shift { 0.01 } else { 0.05 }).clamp(0.0, 1.0);
        self.tooltip = Some(self.format_tooltip("%"));
    }
    pub fn release(&mut self) {
        if self.dragging {
            self.dragging = false;
            self.active_on_handle = false;
            self.events.push(EditEvent::End);
        }
    }
    pub fn format_tooltip(&self, unit: &str) -> String {
        format!("{:.0}{unit}", self.norm * 100.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscreteKind {
    Toggle,
    Segmented,
    Button,
}

/// Contract-compliant Toggle / Segmented / Button interaction model.
#[derive(Debug, Clone)]
pub struct DiscreteContract {
    pub kind: DiscreteKind,
    pub visible: Rect,
    pub slot: Rect,
    pub min_hit: f32,
    pub hovered: bool,
    pub active: bool,
    pub focused: bool,
    pub disabled: bool,
    pub selected: bool,
    pub active_index: usize,
    pub option_count: usize,
    pub activations: usize,
}

impl DiscreteContract {
    pub fn new(
        kind: DiscreteKind,
        visible: Rect,
        slot: Rect,
        min_hit: f32,
        option_count: usize,
    ) -> Self {
        Self {
            kind,
            visible,
            slot,
            min_hit,
            hovered: false,
            active: false,
            focused: false,
            disabled: false,
            selected: false,
            active_index: 0,
            option_count: option_count.max(1),
            activations: 0,
        }
    }
    pub fn hit_rect(&self) -> Rect {
        clamp_hit_to_slot(expand_hit_at_least(self.visible, self.min_hit), self.slot)
    }
    pub fn pointer_down(&mut self) {
        if !self.disabled {
            self.active = true;
            self.focused = true;
        }
    }
    pub fn pointer_up(&mut self, inside_hit: bool) -> bool {
        let was_active = self.active;
        self.active = false;
        if !self.disabled && was_active && inside_hit {
            self.activate();
            true
        } else {
            false
        }
    }
    pub fn key_activate(&mut self, key: Key) -> bool {
        if self.disabled || !self.focused {
            return false;
        }
        match (self.kind, key) {
            (_, Key::Enter | Key::Char(' ')) => {
                self.activate();
                true
            }
            (DiscreteKind::Segmented, Key::Right | Key::Down) => {
                self.active_index = (self.active_index + 1) % self.option_count;
                self.activations += 1;
                true
            }
            (DiscreteKind::Segmented, Key::Left | Key::Up) => {
                self.active_index = (self.active_index + self.option_count - 1) % self.option_count;
                self.activations += 1;
                true
            }
            _ => false,
        }
    }
    fn activate(&mut self) {
        self.activations += 1;
        if self.kind == DiscreteKind::Toggle {
            self.selected = !self.selected;
        }
    }
}

/// Structured audit report verifying widget layout & interaction axioms.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WidgetAuditReport {
    pub passed: bool,
    pub violations: Vec<String>,
}

impl WidgetAuditReport {
    pub fn ok() -> Self {
        Self {
            passed: true,
            violations: Vec::new(),
        }
    }
    pub fn fail(&mut self, msg: impl Into<String>) {
        self.passed = false;
        self.violations.push(msg.into());
    }
    pub fn merge(&mut self, other: Self) {
        if !other.passed {
            self.passed = false;
            self.violations.extend(other.violations);
        }
    }
}

pub fn audit_field_slot(slot: Rect, layout: &FieldSlotLayout) -> WidgetAuditReport {
    let mut rep = WidgetAuditReport::ok();
    if layout.text_min_w != 0.0 || layout.text_grow != 1.0 {
        rep.fail("text area must have min_w == 0.0 and grow == 1.0");
    }
    if !rect_contains_rect(slot, layout.text_rect) {
        rep.fail("text_rect overflows slot");
    }
    if let Some(l) = layout.leading_rect {
        if !rect_contains_rect(slot, l) {
            rep.fail("leading_rect overflows slot");
        }
        if rects_overlap(l, layout.text_rect) {
            rep.fail("leading_rect overlaps text_rect");
        }
        if let Some(t) = layout.trailing_rect
            && rects_overlap(l, t)
        {
            rep.fail("leading_rect overlaps trailing_rect");
        }
    }
    if let Some(t) = layout.trailing_rect {
        if !rect_contains_rect(slot, t) {
            rep.fail("trailing_rect overflows slot");
        }
        if rects_overlap(t, layout.text_rect) {
            rep.fail("trailing_rect overlaps text_rect");
        }
    }
    rep
}

pub fn audit_responsive_row(layouts: &[RowItemLayout], avail_w: f32) -> WidgetAuditReport {
    let (mut rep, mut prev_end) = (WidgetAuditReport::ok(), 0.0f32);
    for item in layouts.iter().filter(|l| l.visible) {
        if item.x < prev_end - 1e-4 {
            rep.fail(format!("row item '{}' overlaps previous item", item.id));
        }
        if item.x + item.w > avail_w + 1e-4 {
            rep.fail(format!("row item '{}' exceeds avail_w", item.id));
        }
        prev_end = item.x + item.w;
    }
    rep
}

pub fn audit_hit_bounds(visible: Rect, hit: Rect, slot: Rect) -> WidgetAuditReport {
    let mut rep = WidgetAuditReport::ok();
    if !rect_contains_rect(slot, hit) {
        rep.fail("hit rect extends outside slot");
    }
    if rect_contains_rect(slot, visible) && !rect_contains_rect(hit, visible) {
        rep.fail("hit rect smaller than visible bounds");
    }
    rep
}

pub fn audit_continuous_drag(events: &[EditEvent]) -> WidgetAuditReport {
    let mut rep = WidgetAuditReport::ok();
    let (begins, ends) = (
        events.iter().filter(|&&e| e == EditEvent::Begin).count(),
        events.iter().filter(|&&e| e == EditEvent::End).count(),
    );
    if begins != 1
        || ends != 1
        || events.first() != Some(&EditEvent::Begin)
        || events.last() != Some(&EditEvent::End)
    {
        rep.fail(format!(
            "expected single [Begin, End] gesture pair, got {events:?}"
        ));
    }
    rep
}

/// Audit `KitTokens` foreground/surface pairs against WCAG AA contrast and APCA-safe OKLCH ΔL axioms.
pub fn audit_kit_contrast(tokens: &KitTokens) -> WidgetAuditReport {
    let mut rep = WidgetAuditReport::ok();
    let checks = [
        ("text/surface", tokens.text, tokens.surface, 7.0, 0.60),
        (
            "text/surface_raised",
            tokens.text,
            tokens.surface_raised,
            7.0,
            0.60,
        ),
        (
            "text_muted/surface",
            tokens.text_muted,
            tokens.surface,
            4.5,
            0.45,
        ),
        (
            "text_muted/surface_raised",
            tokens.text_muted,
            tokens.surface_raised,
            4.5,
            0.45,
        ),
        ("accent/surface", tokens.accent, tokens.surface, 4.5, 0.45),
        (
            "focus_ring/surface",
            tokens.focus_ring,
            tokens.surface,
            4.5,
            0.45,
        ),
        ("danger/surface", tokens.danger, tokens.surface, 4.5, 0.40),
    ];
    for (label, fg, bg, min_cr, min_dl) in checks {
        let (cr, dl) = (fg.contrast_ratio(bg), fg.lightness_delta(bg));
        if cr < min_cr {
            rep.fail(format!("{label}: contrast_ratio {cr:.2} < {min_cr:.2}"));
        }
        if !fg.meets_apca_delta(bg, min_dl) {
            rep.fail(format!("{label}: lightness_delta {dl:.2} < {min_dl:.2}"));
        }
    }
    rep
}
