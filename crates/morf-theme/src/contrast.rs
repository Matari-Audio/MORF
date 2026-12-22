//! WCAG 2.x contrast and the solvers that move a colour until it meets a target.

use crate::oklch::Color;

/// WCAG AA body text.
pub const AA_TEXT: f32 = 4.5;
/// WCAG 1.4.11 non-text contrast.
pub const NON_TEXT: f32 = 3.0;
/// Held in hand so 8-bit display rounding cannot take a solved colour under its target.
pub const QUANTUM: f32 = 0.1;

/// Bisection steps for a search over `0..=1`: well under one 8-bit level.
const SEARCH: usize = 20;

/// WCAG relative luminance of `color` as displayed, ignoring alpha.
#[must_use]
pub fn luminance(color: Color) -> f32 {
    let c = color.to_linear_rgba();
    let ch = |v: f32| v.clamp(0.0, 1.0);
    0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
}

/// WCAG contrast ratio (`1.0..=21.0`) of `fg` composited over `bg` in linear sRGB.
#[must_use]
pub fn contrast_ratio(fg: Color, bg: Color) -> f32 {
    let (under, a) = (luminance(bg), fg.to_linear_rgba().a);
    let over = luminance(fg) * a + under * (1.0 - a);
    (over.max(under) + 0.05) / (over.min(under) + 0.05)
}

/// The least contrast `color` has against any of `grounds`.
#[must_use]
pub fn worst_contrast(color: Color, grounds: &[Color]) -> f32 {
    grounds
        .iter()
        .map(|&g| contrast_ratio(color, g))
        .fold(f32::INFINITY, f32::min)
}

/// `color` with its chroma pulled into the sRGB gamut; lightness and hue stay exact.
#[must_use]
pub fn fit(color: Color) -> Color {
    let shown = Color::from_linear_rgba(color.to_linear_rgba()).0;
    Color::oklcha(color.0.l, color.0.c.min(shown.c), color.0.h, color.0.a)
}

/// The `t` nearest `0` for which `ok(t)` holds, given that `ok(1)` holds. Every probe that passes
/// becomes the answer, so the result passes even where contrast is not monotone.
fn nearest(ok: impl Fn(f32) -> bool) -> f32 {
    if ok(0.0) {
        return 0.0;
    }
    let (mut near, mut far) = (0.0_f32, 1.0_f32);
    for _ in 0..SEARCH {
        let mid = f32::midpoint(near, far);
        if ok(mid) {
            far = mid;
        } else {
            near = mid;
        }
    }
    far
}

/// `color` moved in lightness toward black or white, only as far as it must to meet `ratio` on every
/// one of `grounds`. The pole itself when even that falls short.
#[must_use]
pub fn readable(color: Color, grounds: &[Color], ratio: f32) -> Color {
    let base = fit(color.with_alpha(1.0));
    if worst_contrast(base, grounds) >= ratio {
        return base;
    }
    let at = |pole: f32, t: f32| {
        fit(Color::oklch(
            base.0.l + (pole - base.0.l) * t,
            color.0.c,
            base.0.h,
        ))
    };
    let reach = |pole: f32| worst_contrast(at(pole, 1.0), grounds);
    let pole = if reach(1.0) >= reach(0.0) { 1.0 } else { 0.0 };
    at(
        pole,
        nearest(|t| worst_contrast(at(pole, t), grounds) >= ratio),
    )
}

/// The ink for text and icons on a filled `bg`: a tinted charcoal or near-white, or pure black or
/// white when the tinted one misses AA. One of the pure poles always reaches at least 4.58:1.
#[must_use]
pub fn ink_on(bg: Color) -> Color {
    let grounds = [bg.with_alpha(1.0)];
    let (hue, chroma) = (bg.0.h, bg.0.c.min(0.012));
    let best = |a: Color, b: Color| {
        if worst_contrast(a, &grounds) >= worst_contrast(b, &grounds) {
            a
        } else {
            b
        }
    };
    let tinted = best(
        Color::oklch(0.19, chroma, hue),
        Color::oklch(0.985, chroma * 0.5, hue),
    );
    if worst_contrast(tinted, &grounds) >= AA_TEXT + QUANTUM {
        tinted
    } else {
        best(Color::oklch(0.0, 0.0, hue), Color::oklch(1.0, 0.0, hue))
    }
}

/// An accent `fill` washed by `amount` away from its ink `on`, so feedback never costs the label
/// contrast.
#[must_use]
pub fn wash_away(fill: Color, on: Color, amount: f32) -> Color {
    let pole = if luminance(on) < luminance(fill) {
        1.0
    } else {
        0.0
    };
    fill.mix(Color::oklch(pole, 0.0, fill.0.h), amount)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn solvers_hold_their_target_on_every_grey_and_saturated_ground() {
        for l in 0..=40 {
            for (c, h) in [(0.0, 0.0), (0.12, 30.0), (0.3, 145.0), (0.3, 265.0)] {
                let bg = Color::oklch(l as f32 / 40.0, c, h);
                let on = ink_on(bg);
                assert!(contrast_ratio(on, bg) >= AA_TEXT, "ink on {bg:?}");
                let solved = readable(Color::oklch(0.5, 0.2, 90.0), &[bg], AA_TEXT);
                assert!(contrast_ratio(solved, bg) >= AA_TEXT, "solved on {bg:?}");
                let washed = wash_away(bg, on, 0.15);
                assert!(
                    contrast_ratio(on, washed) >= contrast_ratio(on, bg) - 0.02,
                    "a wash cost the label contrast on {bg:?}"
                );
            }
        }
    }
}
