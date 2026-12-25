//! The one token pipeline: [`ThemeSpec`] -> [`derive()`] -> [`ColorTokens`].
//!
//! A theme names a ground, a primary accent and a contrast; every plane, ink, accent and status
//! colour follows from those. The solvers run against all five planes, so an illegible theme cannot
//! be built: a ground too close to mid grey, black or white slides until the law holds.

use std::cell::RefCell;

use crate::contrast::{
    AA_TEXT, NON_TEXT, QUANTUM, fit, ink_on, readable, wash_away, worst_contrast,
};
use crate::oklch::Color;
use crate::plane::{AccentScope, Plane, PlaneContext};

/// Lightness of one unit of elevation at contrast `1.0`.
pub const STEP: f32 = 0.0322;
/// The least OKLCH lightness between two adjacent planes in any derivable theme.
pub const MIN_PLANE_STEP: f32 = 0.028;
/// How far a full hover washes a surface toward its ink.
pub const HOVER_WASH: f32 = 0.05;
/// How much further a full press washes it.
pub const PRESS_WASH: f32 = 0.10;

/// Elevation of each [`Plane`] from the ground, in [`STEP`]s toward the ink.
const ELEVATION: [f32; 5] = [-1.2, 0.0, 1.25, 2.5, 3.75];
/// Elevation of the resting fill between a panel and a raised plane.
const FIELD_ELEVATION: f32 = 1.875;
/// Chroma a neutral gains per unit of elevation, as a share of the ground's.
const CHROMA_PER_STEP: f32 = 0.1;
/// A ground lighter than this is a light theme.
const LIGHT_GROUND: f32 = 0.6;
/// The darkest a well may be: below it 8-bit output cannot separate a well from its page.
const WELL_FLOOR: f32 = 0.06;
/// The contrast the ink aims for on its worst plane, and the floor the ground must allow.
const INK_TARGET: f32 = 12.0;
const INK_FLOOR: f32 = 7.0;
/// The share of the reachable contrast the ink may use, so a mid-dark ground gets an off-white and
/// not pure white.
const INK_REACH: f32 = 0.92;
/// The contrast secondary text aims for on its worst plane, above the [`AA_TEXT`] floor.
const DIM_TARGET: f32 = 5.5;
const INK_CHROMA_MAX: f32 = 0.03;
const HAIRLINE_ALPHA: f32 = 0.14;
const SECONDARY_TURN: f32 = 75.0;
const TERTIARY_TURN: f32 = 150.0;

/// Status anchors. The hue carries the meaning, so no theme turns it; only lightness and chroma move.
const MODULATION: Color = Color::oklch(0.80, 0.13, 295.0);
const POSITIVE: Color = Color::oklch(0.76, 0.15, 155.0);
const WARN: Color = Color::oklch(0.82, 0.14, 85.0);
const DANGER: Color = Color::oklch(0.66, 0.19, 22.0);
const INFO: Color = Color::oklch(0.74, 0.11, 235.0);

/// A theme before derivation. This is the only thing a theme author writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeSpec {
    /// The window ground; every neutral takes its hue and a share of its chroma.
    pub seed: Color,
    /// Scales the plane steps within [`Self::CONTRAST`].
    pub contrast: f32,
    pub primary: Color,
    /// `None` turns the primary's hue.
    pub secondary: Option<Color>,
    /// `None` turns the primary's hue further.
    pub tertiary: Option<Color>,
}

impl ThemeSpec {
    /// The legal range of [`Self::contrast`].
    pub const CONTRAST: (f32, f32) = (0.75, 1.45);

    #[must_use]
    pub const fn new(seed: Color, primary: Color) -> Self {
        Self {
            seed,
            contrast: 1.0,
            primary,
            secondary: None,
            tertiary: None,
        }
    }

    /// The spec whose derived page and panel sit at `page` and `panel`, for a palette that only
    /// exists as finished colours.
    #[must_use]
    pub fn from_ground(page: Color, panel: Color, primary: Color) -> Self {
        let units = ELEVATION[Plane::Panel as usize] - ELEVATION[Plane::Page as usize];
        Self {
            contrast: (panel.0.l - page.0.l).abs() / (units * STEP),
            ..Self::new(page, primary)
        }
    }

    /// This spec with every out-of-range or non-finite input replaced by the nearest legal one.
    fn sanitized(self) -> Self {
        let colour = |c: Color, fallback: f32| {
            let or = |v: f32, d: f32| if v.is_finite() { v } else { d };
            Color::oklch(
                or(c.0.l, fallback).clamp(0.0, 1.0),
                or(c.0.c, 0.0).min(0.4),
                or(c.0.h, 0.0).rem_euclid(360.0),
            )
        };
        let (lo, hi) = Self::CONTRAST;
        Self {
            seed: colour(self.seed, 0.2),
            contrast: if self.contrast.is_finite() {
                self.contrast.clamp(lo, hi)
            } else {
                1.0
            },
            primary: colour(self.primary, 0.7),
            secondary: self.secondary.map(|c| colour(c, 0.7)),
            tertiary: self.tertiary.map(|c| colour(c, 0.7)),
        }
    }
}

/// One accent scope's colours.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Accent {
    /// Strokes, indicators and fills: at least 3:1 on every plane.
    pub fill: Color,
    /// Accent-coloured text: at least 4.5:1 on every plane.
    pub text: Color,
    /// Text on [`Self::fill`]: at least 4.5:1.
    pub on: Color,
}

/// Every colour a theme paints with, derived by [`derive()`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColorTokens {
    /// Whether the ground is light, so the ladder climbs toward a dark ink.
    pub light: bool,
    planes: [Color; 5],
    /// A resting fill between [`Plane::Panel`] and [`Plane::Raised`].
    pub field: Color,
    pub ink: Color,
    /// Labels and captions: still at least 4.5:1 on every plane.
    pub dim: Color,
    /// Dividers and data grids: decorative, never the only boundary of a control.
    pub hairline: Color,
    /// A neutral boundary at 3:1 on every plane, for outlines and high-contrast mode.
    pub edge: Color,
    accents: [Accent; AccentScope::ALL.len()],
}

impl ColorTokens {
    #[inline]
    #[must_use]
    pub const fn plane(&self, plane: Plane) -> Color {
        self.planes[plane as usize]
    }

    #[inline]
    #[must_use]
    pub const fn planes(&self) -> &[Color; 5] {
        &self.planes
    }

    #[inline]
    #[must_use]
    pub const fn accent(&self, scope: AccentScope) -> &Accent {
        &self.accents[scope as usize]
    }

    /// These colours for a person who asked the system for more contrast: secondary text is as strong
    /// as the main text, and every line is a real boundary.
    #[must_use]
    pub const fn high_contrast(mut self) -> Self {
        self.edge = self.dim;
        self.hairline = self.edge;
        self.dim = self.ink;
        self
    }

    /// `ctx`'s plane washed by `amount` toward the ink.
    #[must_use]
    pub fn washed_plane(&self, ctx: PlaneContext, amount: f32) -> Color {
        self.plane(ctx.plane).mix(self.ink, amount)
    }

    /// `ctx`'s accent fill washed by `amount` away from its label. A wash that would drop the fill
    /// under 3:1 on any surface plane is not applied.
    #[must_use]
    pub fn washed_accent(&self, ctx: PlaneContext, amount: f32) -> Color {
        let accent = self.accent(ctx.scope());
        let washed = wash_away(accent.fill, accent.on, amount);
        if worst_contrast(washed, &self.planes) >= NON_TEXT + QUANTUM / 2.0 {
            washed
        } else {
            accent.fill
        }
    }
}

/// The wash amount for eased `hover` and `press` factors.
#[inline]
#[must_use]
pub fn wash(hover: f32, press: f32) -> f32 {
    let unit = |v: f32| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    };
    unit(hover) * HOVER_WASH + unit(press) * PRESS_WASH
}

const DERIVE_CACHE_CAP: usize = 8;

/// Bit-exact cache key for [`ThemeSpec`], keeping `-0.0`, `+0.0`, `NaN`, and 1-ULP shifts distinct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeriveKey {
    seed: [u32; 5],
    contrast: u32,
    primary: [u32; 5],
    secondary: Option<[u32; 5]>,
    tertiary: Option<[u32; 5]>,
}

impl DeriveKey {
    #[inline]
    fn from_spec(spec: &ThemeSpec) -> Self {
        let color = |c: Color| {
            [
                c.0.l.to_bits(),
                c.0.c.to_bits(),
                c.0.h.to_bits(),
                c.0.a.to_bits(),
                c.hdr_gain().to_bits(),
            ]
        };
        Self {
            seed: color(spec.seed),
            contrast: spec.contrast.to_bits(),
            primary: color(spec.primary),
            secondary: spec.secondary.map(color),
            tertiary: spec.tertiary.map(color),
        }
    }
}

/// Fixed-size LRU cache with no heap allocation or drop glue (safe across dynamic library unload).
struct DeriveCache {
    entries: [Option<(DeriveKey, ColorTokens)>; DERIVE_CACHE_CAP],
    order: [u8; DERIVE_CACHE_CAP],
}

impl DeriveCache {
    const fn new() -> Self {
        Self {
            entries: [None; DERIVE_CACHE_CAP],
            order: [0, 1, 2, 3, 4, 5, 6, 7],
        }
    }

    fn get(&mut self, key: &DeriveKey) -> Option<ColorTokens> {
        for pos in 0..DERIVE_CACHE_CAP {
            let slot = usize::from(self.order[pos]);
            let Some((cached_key, tokens)) = &self.entries[slot] else {
                break;
            };
            if cached_key == key {
                if pos > 0 {
                    self.order[..=pos].rotate_right(1);
                }
                return Some(*tokens);
            }
        }
        None
    }

    fn insert(&mut self, key: DeriveKey, tokens: &ColorTokens) {
        self.order.rotate_right(1);
        let slot = usize::from(self.order[0]);
        self.entries[slot] = Some((key, *tokens));
    }
}

const _: () = assert!(!std::mem::needs_drop::<RefCell<DeriveCache>>());

thread_local! {
    static DERIVE_CACHE: RefCell<DeriveCache> = const { RefCell::new(DeriveCache::new()) };
}

/// Derives every colour from `spec`. Pure and total: any input gives a theme that meets the law.
#[must_use]
pub fn derive(spec: &ThemeSpec) -> ColorTokens {
    let key = DeriveKey::from_spec(spec);
    if let Some(tokens) = DERIVE_CACHE.with_borrow_mut(|cache| cache.get(&key)) {
        return tokens;
    }
    let tokens = derive_uncached(spec);
    DERIVE_CACHE.with_borrow_mut(|cache| cache.insert(key, &tokens));
    tokens
}

fn derive_uncached(spec: &ThemeSpec) -> ColorTokens {
    let spec = spec.sanitized();
    let seed = spec.seed.0;
    let light = seed.l > LIGHT_GROUND;
    let toward_ink = if light { -1.0 } else { 1.0 };
    let step = STEP * spec.contrast;
    let neutral = |ground: f32, elevation: f32| {
        fit(Color::oklch(
            (ground + toward_ink * elevation * step).clamp(0.0, 1.0),
            seed.c * (1.0 + CHROMA_PER_STEP * elevation),
            seed.h,
        ))
    };
    let ladder = |ground: f32| ELEVATION.map(|e| neutral(ground, e));

    // The end of the band away from the ink still leaves the well room to be a visible step.
    let well_room = -ELEVATION[Plane::Well as usize] * step;
    let far = if light {
        1.0 - well_room
    } else {
        WELL_FLOOR + well_room
    };
    let pole = Color::oklch(if light { 0.0 } else { 1.0 }, 0.0, seed.h);
    let reads = |ground: f32| worst_contrast(pole, &ladder(ground)) >= INK_FLOOR + QUANTUM;
    let asked = if light {
        seed.l.min(far)
    } else {
        seed.l.max(far)
    };
    let ground = if reads(asked) {
        asked
    } else {
        let (mut near, mut ok) = (asked, far);
        for _ in 0..24 {
            let mid = f32::midpoint(near, ok);
            if reads(mid) {
                ok = mid;
            } else {
                near = mid;
            }
        }
        ok
    };

    let planes = ladder(ground);
    let tone = |ratio: f32| {
        let from = Color::oklch(ground, seed.c.min(INK_CHROMA_MAX), seed.h);
        readable(from, &planes, ratio + QUANTUM)
    };
    let ink = tone(INK_TARGET.min(worst_contrast(pole, &planes) * INK_REACH));
    let accent = |c: Color| {
        let fill = readable(c, &planes, NON_TEXT + QUANTUM);
        Accent {
            fill,
            text: readable(c, &planes, AA_TEXT + QUANTUM),
            on: ink_on(fill),
        }
    };
    let turned = |degrees: f32| {
        let p = spec.primary.0;
        Color::oklch(p.l, p.c, (p.h + degrees).rem_euclid(360.0))
    };
    ColorTokens {
        light,
        planes,
        field: neutral(ground, FIELD_ELEVATION),
        ink,
        dim: tone(DIM_TARGET),
        hairline: ink.with_alpha(HAIRLINE_ALPHA),
        edge: tone(NON_TEXT),
        accents: [
            accent(spec.primary),
            accent(spec.secondary.unwrap_or_else(|| turned(SECONDARY_TURN))),
            accent(spec.tertiary.unwrap_or_else(|| turned(TERTIARY_TURN))),
            accent(ink),
            accent(MODULATION),
            accent(POSITIVE),
            accent(WARN),
            accent(DANGER),
            accent(INFO),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plane::PlaneRole;

    /// WCAG contrast from the 8-bit sRGB values a display receives: independent of the float solver.
    fn shown_contrast(a: Color, b: Color) -> f64 {
        let y = |c: Color| {
            let [r, g, b, _] = c.to_srgb_rgba8();
            let lin = |v: u8| {
                let c = f64::from(v) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
        };
        let (a, b) = (y(a), y(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// OKLCH lightness of a colour as displayed.
    fn shown_l(c: Color) -> f32 {
        let [r, g, b, _] = c.to_srgb_rgba8();
        Color::from_rgb8(r, g, b).0.l
    }

    /// Dark, light, mid-grey, pure, high-chroma and achromatic grounds against accents of every
    /// kind, over the whole contrast range and beyond it.
    fn sweep(mut check: impl FnMut(&ThemeSpec, &ColorTokens)) {
        let mut themes = 0;
        for l in 0..=20 {
            for chroma in [0.0, 0.012, 0.08, 0.35] {
                for hue in (0..360).step_by(60) {
                    if chroma == 0.0 && hue > 0 {
                        continue;
                    }
                    let seed = Color::oklch(l as f32 / 20.0, chroma, hue as f32);
                    for (pl, pc, ph) in [
                        (0.68, 0.14, 235.0),
                        (0.05, 0.30, 265.0),
                        (0.97, 0.22, 110.0),
                        (0.50, 0.00, 0.0),
                    ] {
                        for contrast in [0.0, 1.0, 9.0] {
                            let spec = ThemeSpec {
                                contrast,
                                ..ThemeSpec::new(seed, Color::oklch(pl, pc, ph))
                            };
                            check(&spec, &derive(&spec));
                            themes += 1;
                        }
                    }
                }
            }
        }
        assert!(themes > 4000, "the sweep covers {themes} themes");
    }

    #[test]
    fn every_text_pair_meets_aa_and_every_accent_pair_meets_non_text() {
        let (mut text, mut accent) = (f64::INFINITY, f64::INFINITY);
        sweep(|spec, t| {
            let grounds = t.planes().iter().chain([&t.field]);
            for &bg in grounds {
                let mut read = |name: &str, fg: Color| {
                    let ratio = shown_contrast(fg, bg);
                    assert!(ratio >= 4.5, "{name} {ratio:.3} on {bg:?} in {spec:?}");
                    text = text.min(ratio);
                };
                read("ink", t.ink);
                read("dim", t.dim);
                for scope in AccentScope::ALL {
                    read("accent text", t.accent(scope).text);
                }
                let mut seen = |name: &str, fg: Color| {
                    let ratio = shown_contrast(fg, bg);
                    assert!(ratio >= 3.0, "{name} {ratio:.3} on {bg:?} in {spec:?}");
                    accent = accent.min(ratio);
                };
                seen("edge", t.edge);
                for scope in AccentScope::ALL {
                    seen("accent", t.accent(scope).fill);
                }
            }
        });
        eprintln!("worst text {text:.3}:1, worst accent {accent:.3}:1");
    }

    #[test]
    fn hover_and_press_keep_labels_and_fills_legible() {
        sweep(|spec, t| {
            for plane in Plane::ALL {
                for amount in [wash(1.0, 0.0), wash(1.0, 1.0)] {
                    let ctx = PlaneContext {
                        plane,
                        accent: None,
                    };
                    let ink = shown_contrast(t.ink, t.washed_plane(ctx, amount));
                    assert!(ink >= 4.5, "ink {ink:.3} on washed {plane:?} in {spec:?}");
                    for scope in AccentScope::ALL {
                        for role in [PlaneRole::Inherit, PlaneRole::Card] {
                            let ctx = ctx.enter(role, Some(scope));
                            let fill = t.washed_accent(ctx, amount);
                            let label = shown_contrast(t.accent(scope).on, fill);
                            let shape = shown_contrast(fill, t.plane(plane));
                            assert!(
                                label >= 4.5,
                                "{scope:?} {role:?} label {label:.3} in {spec:?}"
                            );
                            assert!(
                                shape >= 3.0,
                                "{scope:?} {role:?} fill {shape:.3} on {plane:?} in {spec:?}"
                            );
                        }
                    }
                }
            }
        });
    }

    #[test]
    fn adjacent_and_nested_planes_always_differ_by_the_minimum_step() {
        let mut least = f32::INFINITY;
        sweep(|spec, t| {
            let toward_ink = if t.light { -1.0 } else { 1.0 };
            for pair in Plane::ALL.windows(2) {
                let (a, b) = (t.plane(pair[0]), t.plane(pair[1]));
                let gap = (b.0.l - a.0.l) * toward_ink;
                assert!(gap >= MIN_PLANE_STEP, "{pair:?} {gap:.4} in {spec:?}");
                least = least.min(gap);
                // Displayed at 8 bits a step may lose up to one level at each end.
                let shown = (shown_l(b) - shown_l(a)) * toward_ink;
                assert!(shown >= MIN_PLANE_STEP / 2.0, "{pair:?} shows {shown:.4}");
            }
            for parent in Plane::ALL {
                for role in [PlaneRole::Card, PlaneRole::Well] {
                    let (a, b) = (t.plane(parent), t.plane(parent.enter(role)));
                    let gap = (a.0.l - b.0.l).abs();
                    assert!(gap >= MIN_PLANE_STEP, "{role:?} in {parent:?}: {gap:.4}");
                }
            }
        });
        eprintln!("least adjacent plane step {least:.4} L");
    }

    #[test]
    fn status_hues_never_turn_with_the_theme() {
        let anchors = [
            (AccentScope::Modulation, MODULATION),
            (AccentScope::Positive, POSITIVE),
            (AccentScope::Warn, WARN),
            (AccentScope::Danger, DANGER),
            (AccentScope::Info, INFO),
        ];
        sweep(|spec, t| {
            for (scope, anchor) in anchors {
                let a = t.accent(scope);
                assert_eq!(a.fill.0.h, anchor.0.h, "{scope:?} fill in {spec:?}");
                assert_eq!(a.text.0.h, anchor.0.h, "{scope:?} text in {spec:?}");
            }
        });
    }

    #[test]
    fn hostile_specs_still_derive_a_legal_theme() {
        let bad = Color::oklch(f32::NAN, f32::NAN, f32::INFINITY);
        let spec = ThemeSpec {
            contrast: f32::NAN,
            secondary: Some(bad),
            ..ThemeSpec::new(bad, bad)
        };
        let t = derive(&spec);
        assert!(worst_contrast(t.dim, t.planes()) >= AA_TEXT);
        assert!(worst_contrast(t.accent(AccentScope::Secondary).fill, t.planes()) >= NON_TEXT);
    }

    #[test]
    fn a_derived_ground_round_trips() {
        sweep(|spec, t| {
            let (page, panel) = (t.plane(Plane::Page), t.plane(Plane::Panel));
            let primary = t.accent(AccentScope::Primary).fill;
            let again = derive(&ThemeSpec::from_ground(page, panel, primary));
            for plane in Plane::ALL {
                let drift = (again.plane(plane).0.l - t.plane(plane).0.l).abs();
                assert!(
                    drift < MIN_PLANE_STEP / 4.0,
                    "{plane:?} drifts {drift} in {spec:?}"
                );
            }
        });
    }

    fn color_bit_eq(a: Color, b: Color) -> bool {
        a.0.l.to_bits() == b.0.l.to_bits()
            && a.0.c.to_bits() == b.0.c.to_bits()
            && a.0.h.to_bits() == b.0.h.to_bits()
            && a.0.a.to_bits() == b.0.a.to_bits()
            && a.hdr_gain().to_bits() == b.hdr_gain().to_bits()
    }

    fn tokens_bit_eq(a: &ColorTokens, b: &ColorTokens) -> bool {
        a.light == b.light
            && a.planes()
                .iter()
                .zip(b.planes().iter())
                .all(|(&x, &y)| color_bit_eq(x, y))
            && color_bit_eq(a.field, b.field)
            && color_bit_eq(a.ink, b.ink)
            && color_bit_eq(a.dim, b.dim)
            && color_bit_eq(a.hairline, b.hairline)
            && color_bit_eq(a.edge, b.edge)
            && AccentScope::ALL.iter().all(|&scope| {
                let (xa, xb) = (a.accent(scope), b.accent(scope));
                color_bit_eq(xa.fill, xb.fill)
                    && color_bit_eq(xa.text, xb.text)
                    && color_bit_eq(xa.on, xb.on)
            })
    }

    #[test]
    fn cached_derive_is_bit_identical_to_uncached() {
        let specs = [
            ThemeSpec::new(
                Color::oklch(0.18, 0.01, 240.0),
                Color::oklch(0.68, 0.14, 235.0),
            ),
            ThemeSpec::new(
                Color::oklch(0.94, 0.01, 90.0),
                Color::oklch(0.52, 0.16, 25.0),
            ),
            ThemeSpec {
                contrast: 1.25,
                secondary: Some(Color::oklch(0.72, 0.15, 145.0)),
                tertiary: Some(Color::oklch(0.64, 0.18, 310.0)),
                ..ThemeSpec::new(
                    Color::oklch(0.22, 0.02, 260.0),
                    Color::oklch(0.70, 0.16, 40.0),
                )
            },
            ThemeSpec {
                contrast: 0.85,
                secondary: Some(Color::oklch(0.45, 0.14, 200.0)),
                ..ThemeSpec::new(
                    Color::oklch(0.88, 0.02, 30.0),
                    Color::oklch(0.48, 0.17, 340.0),
                )
            },
        ];
        for spec in &specs {
            let expected = derive_uncached(spec);
            let miss = derive(spec);
            let hit = derive(spec);
            assert!(
                tokens_bit_eq(&miss, &expected),
                "miss mismatch for {spec:?}"
            );
            assert!(tokens_bit_eq(&hit, &expected), "hit mismatch for {spec:?}");
        }
        // Re-query all specs after filling multiple slots to verify multi-entry cache hits.
        for spec in &specs {
            let expected = derive_uncached(spec);
            let cached = derive(spec);
            assert!(
                tokens_bit_eq(&cached, &expected),
                "re-query mismatch for {spec:?}"
            );
        }
    }

    #[test]
    fn cache_evicts_cleanly_past_capacity_without_stale_hits() {
        let specs: Vec<ThemeSpec> = (0..16)
            .map(|i| {
                let light = i % 2 == 1;
                let seed_l = if light {
                    0.82 + (i as f32) * 0.008
                } else {
                    0.14 + (i as f32) * 0.012
                };
                ThemeSpec {
                    contrast: 0.80 + (i as f32) * 0.04,
                    secondary: (i % 3 == 0)
                        .then(|| Color::oklch(0.66, 0.13, (i as f32 * 37.0) % 360.0)),
                    ..ThemeSpec::new(
                        Color::oklch(seed_l, 0.015, (i as f32) * 22.5),
                        Color::oklch(0.65, 0.15, (i as f32 * 53.0) % 360.0),
                    )
                }
            })
            .collect();
        let expected: Vec<ColorTokens> = specs.iter().map(derive_uncached).collect();

        // Populate 16 distinct entries (> 8 capacity), forcing evictions.
        for (spec, want) in specs.iter().zip(&expected) {
            let got = derive(spec);
            assert!(
                tokens_bit_eq(&got, want),
                "initial pass mismatch for {spec:?}"
            );
        }
        // Verify the 8 most-recently-used entries are resident and the oldest 8 were evicted.
        DERIVE_CACHE.with_borrow_mut(|cache| {
            for spec in &specs[8..] {
                assert!(
                    cache.get(&DeriveKey::from_spec(spec)).is_some(),
                    "expected recent entry to remain cached: {spec:?}"
                );
            }
            for spec in &specs[..8] {
                assert!(
                    cache.get(&DeriveKey::from_spec(spec)).is_none(),
                    "expected evicted entry to be absent: {spec:?}"
                );
            }
        });
        // Re-derive every spec in reverse order; evicted keys must recompute accurately.
        for (spec, want) in specs.iter().zip(&expected).rev() {
            let got = derive(spec);
            assert!(
                tokens_bit_eq(&got, want),
                "reverse pass mismatch for {spec:?}"
            );
        }
    }

    #[test]
    fn cache_distinguishes_signed_zero_ulps_and_nans() {
        // -0.0 vs +0.0 hue produces distinct sign bits in uncached derivation and must not alias.
        let pos_zero = ThemeSpec::new(
            Color::oklch(0.20, 0.0, 0.0),
            Color::oklch(0.68, 0.14, 235.0),
        );
        let neg_zero = ThemeSpec::new(
            Color::oklch(0.20, 0.0, -0.0),
            Color::oklch(0.68, 0.14, 235.0),
        );
        assert_ne!(
            DeriveKey::from_spec(&pos_zero),
            DeriveKey::from_spec(&neg_zero)
        );
        let want_pos = derive_uncached(&pos_zero);
        let want_neg = derive_uncached(&neg_zero);
        assert!(
            !tokens_bit_eq(&want_pos, &want_neg),
            "expected -0.0 and +0.0 hue to differ in output sign bit"
        );
        assert!(tokens_bit_eq(&derive(&pos_zero), &want_pos));
        assert!(tokens_bit_eq(&derive(&neg_zero), &want_neg));
        assert!(tokens_bit_eq(&derive(&pos_zero), &want_pos));

        // 1-ULP shifts on seed lightness, contrast, and primary hue must not collide.
        let base = ThemeSpec::new(
            Color::oklch(0.20, 0.015, 220.0),
            Color::oklch(0.68, 0.14, 235.0),
        );
        let next_ulp = |v: f32| f32::from_bits(v.to_bits() + 1);
        let shifted_specs = [
            ThemeSpec {
                seed: Color::oklch(next_ulp(0.20), 0.015, 220.0),
                ..base
            },
            ThemeSpec {
                contrast: next_ulp(1.0),
                ..base
            },
            ThemeSpec {
                primary: Color::oklch(0.68, 0.14, next_ulp(235.0)),
                ..base
            },
        ];
        let want_base = derive_uncached(&base);
        assert!(tokens_bit_eq(&derive(&base), &want_base));
        for shifted in &shifted_specs {
            let want_shifted = derive_uncached(shifted);
            assert!(
                !tokens_bit_eq(&want_base, &want_shifted),
                "expected 1-ULP shift to change output for {shifted:?}"
            );
            assert!(tokens_bit_eq(&derive(shifted), &want_shifted));
            assert!(tokens_bit_eq(&derive(&base), &want_base));
        }

        // Distinct NaN payloads must stay well-defined and match uncached output.
        let nan_a = f32::from_bits(0x7fc0_0001);
        let nan_b = f32::from_bits(0x7fc0_0002);
        let spec_nan_a = ThemeSpec {
            contrast: nan_a,
            ..ThemeSpec::new(
                Color::oklch(nan_a, 0.01, 200.0),
                Color::oklch(0.68, 0.14, 235.0),
            )
        };
        let spec_nan_b = ThemeSpec {
            contrast: nan_b,
            ..ThemeSpec::new(
                Color::oklch(nan_b, 0.01, 200.0),
                Color::oklch(0.68, 0.14, 235.0),
            )
        };
        assert_ne!(
            DeriveKey::from_spec(&spec_nan_a),
            DeriveKey::from_spec(&spec_nan_b)
        );
        assert!(tokens_bit_eq(
            &derive(&spec_nan_a),
            &derive_uncached(&spec_nan_a)
        ));
        assert!(tokens_bit_eq(
            &derive(&spec_nan_a),
            &derive_uncached(&spec_nan_a)
        ));
        assert!(tokens_bit_eq(
            &derive(&spec_nan_b),
            &derive_uncached(&spec_nan_b)
        ));
    }
}
