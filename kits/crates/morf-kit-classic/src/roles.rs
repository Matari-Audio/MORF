//! Classic role colours. MORF 1 resolves `Ink`, `Dim` and `Lift(n)` against the colour
//! underneath and lets `Level(n)` run past 4; morf-next resolves roles from one flat table. So a
//! Classic editor's tree is walked once per build and every role becomes the colour MORF 1 would
//! paint, before morf-next lays it out.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use morf::Color;
use morf::dsl::{CanvasContent, SizedCanvas};
use morf::prelude::{Align, El, ElKind, Fill, Justify, Len, Radius};

use crate::theme::{Palette, Theme};

thread_local! {
    static CURRENT: RefCell<Theme> = const { RefCell::new(Theme::DEFAULT) };
    static GROUND: RefCell<Arc<AtomicU64>> = RefCell::new(Arc::new(AtomicU64::new(0)));
    static CURRENT_UNDER: Cell<u64> = const { Cell::new(0) };
}

/// Returns the current frame's atomic ground-color slot (updated by [`resolve`]).
pub(crate) fn ground_slot() -> Arc<AtomicU64> {
    GROUND.with_borrow(Arc::clone)
}

/// Returns the exact ancestor surface color bound to the currently executing canvas, if any.
pub fn current_under() -> Option<Color> {
    unpack_color(CURRENT_UNDER.with(Cell::get))
}

pub(crate) fn pack_color(c: Color) -> u64 {
    let l = c.to_linear_rgba();
    let b = |v: f32| (encode(v) * 255.0).round().clamp(0.0, 255.0) as u64;
    1 | (b(l.r) << 8) | (b(l.g) << 16) | (b(l.b) << 24) | (b(l.a) << 32)
}

pub(crate) fn unpack_color(bits: u64) -> Option<Color> {
    if bits == 0 {
        return None;
    }
    let ch = |shift: u32| decode(((bits >> shift) & 0xff) as f32 / 255.0);
    Some(Color::from_linear_rgba(morf::theme::LinearRgba::new(
        ch(8),
        ch(16),
        ch(24),
        ((bits >> 32) & 0xff) as f32 / 255.0,
    )))
}

/// The theme the editor on this thread is building with.
pub fn current() -> Theme {
    CURRENT.with_borrow(Clone::clone)
}

/// Makes `theme` current for this thread's builds.
pub fn set_current(theme: &Theme) {
    CURRENT.with_borrow_mut(|t| t.clone_from(theme));
}

/// sRGB-encoded channel, as MORF 1 blended.
pub(crate) fn encode(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}
pub(crate) fn decode(x: f32) -> f32 {
    if x <= 0.040_45 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

/// Maps a translucent MORF 1 color (`top`, blended in sRGB) to an equivalent linear-blended alpha
/// over `under` so linear compositing reproduces MORF 1's visual opacity while remaining translucent
/// over gridlines or sibling draws underneath.
pub fn srgb_alpha_for_linear(top: Color, under: Color) -> Color {
    let a = top.0.a.clamp(0.0, 1.0);
    if a <= 0.0 || a >= 1.0 {
        return top;
    }
    let target = over(top, under).to_linear_rgba();
    let s = top.to_linear_rgba();
    let u = under.to_linear_rgba();
    let (mut num, mut den) = (0.0f32, 0.0f32);
    for (tc, sc, uc) in [
        (target.r, s.r, u.r),
        (target.g, s.g, u.g),
        (target.b, s.b, u.b),
    ] {
        let d = sc - uc;
        num += (tc - uc) * d;
        den += d * d;
    }
    let mut a_lin = if den > 1e-6 {
        (num / den).clamp(1e-4, 1.0)
    } else {
        a.powf(2.2).clamp(1e-4, 1.0)
    };
    for (tc, uc) in [(target.r, u.r), (target.g, u.g), (target.b, u.b)] {
        if tc > uc && (1.0 - uc) > 1e-6 {
            a_lin = a_lin.max((tc - uc) / (1.0 - uc));
        } else if tc < uc && uc > 1e-6 {
            a_lin = a_lin.max((uc - tc) / uc);
        }
    }
    a_lin = a_lin.clamp(1e-4, 1.0);
    let solve = |tc: f32, uc: f32| (uc + (tc - uc) / a_lin).clamp(0.0, 1.0);
    Color::from_linear_rgba(morf::theme::LinearRgba::new(
        solve(target.r, u.r),
        solve(target.g, u.g),
        solve(target.b, u.b),
        a_lin,
    ))
}

/// `top` over an opaque `under`, blended in sRGB as MORF 1 did (morf-next blends in linear light,
/// which would lighten a dark translucent fill and darken a light one).
pub fn over(top: Color, under: Color) -> Color {
    let a = top.0.a.clamp(0.0, 1.0);
    if a >= 1.0 {
        return top;
    }
    let (t, u) = (top.to_linear_rgba(), under.to_linear_rgba());
    let mix = |t: f32, u: f32| decode(encode(u) + (encode(t) - encode(u)) * a);
    Color::from_linear_rgba(morf::theme::LinearRgba::new(
        mix(t.r, u.r),
        mix(t.g, u.g),
        mix(t.b, u.b),
        1.0,
    ))
}

fn color_of(fill: &Fill, p: &Palette, under: Color) -> Option<Color> {
    match fill {
        Fill::Role(r) => Some(p.color(*r, under)),
        Fill::Color(c) => Some(*c),
        Fill::Paint(_) => None,
    }
}

/// MORF 1's default cross placement, `Stretch`, fills a container and centres content.
fn is_content(el: &El) -> bool {
    matches!(
        el.kind,
        ElKind::Text(_) | ElKind::Icon(_) | ElKind::Image(_)
    ) || (matches!(el.kind, ElKind::Block) && el.children.is_empty())
}

/// `el` as MORF 1 painted and placed it:
/// - every role fill and stroke becomes the colour MORF 1 paints over `under`, text without a
///   fill takes the ink that reads on what it sits on, and translucent fills over a known colour
///   flatten with MORF 1's sRGB blend;
/// - a filled box without a radius takes the theme's box corner;
/// - content in a row or column without an explicit alignment is centred across it;
/// - a column centred across a row (or a row across a column) is capped to the room it is
///   given, as MORF 1 caps content; morf-next would let it overflow, so it is stretched across
///   with its own content centred instead, which places it the same when it fits.
pub fn resolve(el: El, theme: &Theme, under: Color) -> El {
    let resolved = walk(
        el,
        &theme.palette,
        theme.corners.box_ as f32,
        under,
        false,
        false,
    );
    // Record the effective root surface colour (first filled root/child) for translucent canvases.
    let eff = effective_ground(&resolved).unwrap_or(under);
    ground_slot().store(pack_color(eff), Ordering::Relaxed);
    resolved
}

fn effective_ground(el: &El) -> Option<Color> {
    if let Some(Fill::Color(c)) = el.style.fill {
        let l = c.to_linear_rgba();
        // Skip ClassicView's black outer corner wrapper when its single child carries the real ground.
        if l.r == 0.0
            && l.g == 0.0
            && l.b == 0.0
            && el.children.len() == 1
            && let Some(child_bg) = effective_ground(&el.children[0])
        {
            return Some(child_bg);
        }
        return Some(c);
    }
    el.children.first().and_then(effective_ground)
}

fn walk(
    mut el: El,
    p: &Palette,
    corner: f32,
    under: Color,
    in_stack: bool,
    under_paint: bool,
) -> El {
    let mut inner = under;
    let mut child_under_paint = under_paint;
    let keep_alpha = in_stack || under_paint || el.overlay;
    if let Some(fill) = el.style.fill.take() {
        match color_of(&fill, p, under) {
            Some(c) if c.0.a <= 0.0 => {
                // Fully transparent sentinel (MORF 1 `Fill::None`): leave unfilled so it never
                // flattens into an opaque `under` box over siblings underneath.
                el.style.fill = None;
            }
            Some(c) => {
                if matches!(el.kind, ElKind::Text(_) | ElKind::Icon(_)) {
                    let col = if c.0.a < 1.0 && !keep_alpha {
                        over(c, under)
                    } else {
                        c
                    };
                    el.style.fill = Some(Fill::Color(col));
                } else if c.0.a < 1.0 && keep_alpha {
                    inner = over(c, under);
                    el.style.fill = Some(Fill::Color(c));
                } else {
                    let flat = over(c, under);
                    inner = flat;
                    child_under_paint = false;
                    el.style.fill = Some(Fill::Color(flat));
                }
            }
            None => {
                child_under_paint = true;
                el.style.fill = Some(fill);
            }
        }
    } else if matches!(el.kind, ElKind::Text(_) | ElKind::Icon(_)) {
        el.style.fill = Some(Fill::Color(p.on(under)));
    }
    if let Some(stroke) = el.style.take_stroke() {
        match color_of(&stroke, p, inner) {
            Some(c) if c.0.a <= 0.0 => {}
            Some(c) => {
                let col = if c.0.a < 1.0 && !keep_alpha {
                    over(c, inner)
                } else {
                    c
                };
                el.style.set_stroke(Fill::Color(col));
            }
            None => el.style.set_stroke(stroke),
        }
    }
    if let Some(extra) = el.style.extra.as_deref_mut() {
        if let Some(ramp) = extra.border_ramp.as_mut() {
            if let Some(c) = color_of(&ramp.from.0, p, inner) {
                ramp.from.0 = Fill::Color(c);
            }
            if let Some(c) = color_of(&ramp.to.0, p, inner) {
                ramp.to.0 = Fill::Color(c);
            }
        }
        if let Some(shadows) = extra.shadows.as_mut() {
            for sh in shadows.as_mut_slice() {
                let backdrop = if sh.inset { inner } else { under };
                if let Some(c) = color_of(&sh.color, p, backdrop)
                    && c.0.a > 0.0
                    && c.0.a < 1.0
                {
                    sh.color = Fill::Color(srgb_alpha_for_linear(c, backdrop));
                }
            }
        }
    }
    if el.style.fill.is_some()
        && el.style.radius.is_none()
        && !matches!(el.kind, ElKind::Text(_) | ElKind::Icon(_) | ElKind::Spacer)
    {
        el.style.radius = Some(Radius::Px(corner));
    }
    if let ElKind::Canvas(CanvasContent::Sized(SizedCanvas(cb))) = &mut el.kind {
        let orig = Arc::clone(cb);
        let packed = pack_color(inner);
        *cb = Arc::new(move |r| {
            let prev = CURRENT_UNDER.with(|cell| cell.replace(packed));
            let out = orig(r);
            CURRENT_UNDER.with(|cell| cell.set(prev));
            out
        });
    }
    let centre = el.align.is_none() && matches!(el.kind, ElKind::Row | ElKind::Col);
    let flex = match el.kind {
        ElKind::Col => Some(true),
        ElKind::Row => Some(false),
        _ => None,
    };
    let children_in_stack = matches!(el.kind, ElKind::Stack);
    el.children = std::mem::take(&mut el.children)
        .into_iter()
        .map(|mut c| {
            let fixed_cross = match flex {
                Some(true) => matches!(c.width, Len::Px(_)),
                Some(false) => matches!(c.height, Len::Px(_)),
                None => false,
            };
            if centre && c.align_self.is_none() && (is_content(&c) || fixed_cross) {
                c.align_self = Some(Align::Center);
            }
            let crosswise = match (flex, &c.kind) {
                (Some(false), ElKind::Col) => c.height == Len::Fit,
                (Some(true), ElKind::Row) => c.width == Len::Fit,
                _ => false,
            };
            if crosswise
                && el.align == Some(Align::Center)
                && c.align_self.is_none()
                && matches!(c.justify, None | Some(Justify::Center))
            {
                c.align_self = Some(Align::Stretch);
                c.justify = Some(Justify::Center);
            }
            walk(c, p, corner, inner, children_in_stack, child_under_paint)
        })
        .collect();
    el
}
