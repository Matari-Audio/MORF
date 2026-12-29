//! Headless `Bench` and direct shader-oracle tests for `LIQUID_GLASS_EFFECT` / `liquid_glass` /
//! `liquid_glass_with_ui` and `TACTILE_SURFACE` / `machined_surface` covering:
//! - isolated refraction, 3-tap RGB dispersion, and Fresnel rim (never conflated with tint),
//! - standalone `liquid_glass_effects` / `liquid_glass_effect` API contracts (`blur` & `MotionPolicy`),
//! - viewport-edge-clipped & tiny panels with exact bounds,
//! - sub-1× and HiDPI scales (`0.5×`, `1×`, `2×`, `3×`) strictly inside declared reach,
//! - transparent-edge premultiplied alpha invariant (`0 <= r, g, b <= a <= 1`),
//! - dark & light themes, emissive accent bounce geometry invariance, and 0-Hz idle.
#![allow(clippy::unwrap_used)]

use std::cell::Cell;

use morf::effect::Effect;
use morf::prelude::*;
use morf::theme::ThemeSpec;
use morf::{ShaderInput, ShaderParams};
use morf_kit::testing::{Bench, pixel};
use morf_kit::{Tokens, Tone};
use morf_kit_data::{
    LIQUID_GLASS_EFFECT, LIQUID_GLASS_REACH, LiquidGlassOpts, TACTILE_SURFACE, TactileFinish,
    TactileSurfaceOpts, liquid_glass, liquid_glass_effect, liquid_glass_effects,
    liquid_glass_params, liquid_glass_with_ui, machined_surface,
};

fn light_tokens() -> Tokens {
    let spec = ThemeSpec::new(
        Color::oklch(0.92, 0.012, 250.0),
        Color::oklch(0.54, 0.18, 252.0),
    );
    let t = Tokens::from_spec(&spec);
    assert!(
        t.color_tokens().light,
        "light ThemeSpec must derive a light theme"
    );
    t
}

fn patterned_backdrop(t: &Tokens) -> El {
    row([
        block(Len::Fill, Len::Fill).fill(t.tone(Tone::Well)),
        block(Len::Fill, Len::Fill).fill(t.tone(Tone::Accent)),
        block(Len::Fill, Len::Fill).fill(t.tone(Tone::Raised)),
        block(Len::Fill, Len::Fill).fill(t.tone(Tone::Secondary)),
        block(Len::Fill, Len::Fill).fill(t.tone(Tone::Well)),
    ])
    .w(Len::Fill)
    .h(Len::Fill)
}

fn channel_diff(a: [u8; 4], b: [u8; 4]) -> u32 {
    a[0].abs_diff(b[0]) as u32 + a[1].abs_diff(b[1]) as u32 + a[2].abs_diff(b[2]) as u32
}

#[test]
fn liquid_glass_isolated_refraction_dispersion_and_fresnel_rim() {
    let t = Tokens::studio();
    let colors = t.color_tokens();
    let (w, h) = (300.0, 200.0);

    // Achromatic sharp vertical step (black left half, white right half): every backdrop pixel
    // has R == G == B so any chroma split proves 3-tap RGB dispersion in isolation.
    let bw_backdrop = || {
        row([
            block(Len::Fill, Len::Fill).fill(Color::from_rgba8(12, 12, 12, 255)),
            block(Len::Fill, Len::Fill).fill(Color::from_rgba8(244, 244, 244, 255)),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    };

    // 1. Isolated refraction ONLY: compare two identical shadow-bearing `liquid_glass` popovers
    // (`refraction = 7.0` vs `refraction = 0.0`, identical tint/dispersion/rim/shadow) over a
    // horizontal black/white seam running right through the top bevel (perpendicular to the top
    // bevel's vertical displacement).
    let horiz_bw_backdrop = || {
        col([
            block(Len::Fill, 48.0).fill(Color::from_rgba8(12, 12, 12, 255)),
            block(Len::Fill, Len::Fill).fill(Color::from_rgba8(244, 244, 244, 255)),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    };
    let render_refract = |refract_px: f32| {
        let mut bench = Bench::new((w, h));
        bench.ui.set_color_tokens(&colors);
        bench.frame(Input::default(), &mut |_| {
            let card = liquid_glass(
                &t,
                LiquidGlassOpts::new()
                    .tint_alpha(0.0)
                    .dispersion(0.0)
                    .rim_strength(0.0)
                    .refraction(refract_px)
                    .bevel(14.0),
                [block(140.0, 100.0).fill(Color::from_rgba8(0, 0, 0, 0))],
            )
            .id("refract_only");
            stack([
                horiz_bw_backdrop(),
                col([card]).center().w(Len::Fill).h(Len::Fill),
            ])
            .w(Len::Fill)
            .h(Len::Fill)
        });
        assert!(!bench.ui.is_animating());
        let rect = bench.rect("refract_only");
        (bench.render(1.0), rect)
    };
    let (noref_px, r) = render_refract(0.0);
    let (ref_px, _) = render_refract(7.0);
    let mut bevel_shifted = 0usize;
    let cx = (r.x + r.w * 0.5) as u32;
    for y in (r.y as u32 + 1)..(r.y as u32 + 14) {
        for x in (cx - 24)..(cx + 24) {
            if channel_diff(ref_px.pixel(x, y), noref_px.pixel(x, y)) > 20 {
                bevel_shifted += 1;
            }
        }
    }
    assert!(
        bevel_shifted > 40,
        "isolated refraction (refract=7 vs refract=0, identical shadow/tint/rim) must shift the perpendicular horizontal seam inside the top bevel, got {bevel_shifted}"
    );

    // 2. Isolated 3-tap RGB dispersion ONLY (tint=0, refraction=0, rim=0, dispersion=3.0) over
    // achromatic black/white seam: non-zero RGB channel spread proves chromatic dispersion.
    let mut disp_bench = Bench::new((w, h));
    disp_bench.ui.set_color_tokens(&colors);
    disp_bench.frame(Input::default(), &mut |_| {
        // Place the glass panel so its left bevel straddles the x = w/2 vertical seam.
        let card = liquid_glass(
            &t,
            LiquidGlassOpts::new()
                .tint_alpha(0.0)
                .refraction(0.0)
                .rim_strength(0.0)
                .dispersion(3.0)
                .bevel(14.0),
            [block(120.0, 100.0).fill(Color::from_rgba8(0, 0, 0, 0))],
        )
        .id("disp_only");
        stack([
            bw_backdrop(),
            row([block(w * 0.5 - 4.0, 1.0), card])
                .align(Align::Center)
                .w(Len::Fill)
                .h(Len::Fill),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(!disp_bench.ui.is_animating());
    let disp_px = disp_bench.render(1.0);
    let dr = disp_bench.rect("disp_only");
    let mut max_chroma = 0u8;
    for y in (dr.y as u32 + 14)..(dr.y as u32 + dr.h as u32 - 14) {
        for x in (dr.x as u32 + 1)..(dr.x as u32 + 16) {
            let p = disp_px.pixel(x, y);
            let spread = p[0].max(p[1]).max(p[2]) - p[0].min(p[1]).min(p[2]);
            max_chroma = max_chroma.max(spread);
        }
    }
    assert!(
        max_chroma > 30,
        "isolated 3-tap RGB dispersion over achromatic seam must split RGB channels, got max_chroma={max_chroma}"
    );

    // 3. Isolated Fresnel specular rim ONLY (tint=0, refraction=0, dispersion=0, rim=1.0) over
    // a uniform flat backdrop so refraction/dispersion are exact no-ops.
    let flat_bg = Color::from_rgba8(32, 34, 38, 255);
    let mut rim_bench = Bench::new((w, h));
    rim_bench.ui.set_color_tokens(&colors);
    rim_bench.frame(Input::default(), &mut |_| {
        let card = liquid_glass(
            &t,
            LiquidGlassOpts::new()
                .tint_alpha(0.0)
                .refraction(0.0)
                .dispersion(0.0)
                .rim_strength(1.0)
                .bevel(10.0),
            [block(140.0, 90.0).fill(Color::from_rgba8(0, 0, 0, 0))],
        )
        .id("rim_only");
        stack([
            block(Len::Fill, Len::Fill).fill(flat_bg),
            col([card]).center().w(Len::Fill).h(Len::Fill),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(!rim_bench.ui.is_animating());
    let rim_px = rim_bench.render(1.0);
    let rr = rim_bench.rect("rim_only");
    let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
    let top_rim = luma(pixel(&rim_px, rr.x + rr.w * 0.5, rr.y + 1.0));
    let interior = luma(pixel(&rim_px, rr.x + rr.w * 0.5, rr.y + rr.h * 0.5));
    let bot_rim = luma(pixel(&rim_px, rr.x + rr.w * 0.5, rr.y + rr.h - 1.5));
    assert!(
        top_rim > interior + 40 && top_rim > bot_rim + 20,
        "isolated Fresnel rim must highlight top-left edge over interior/bottom: top={top_rim}, interior={interior}, bot={bot_rim}"
    );
}

#[test]
fn liquid_glass_standalone_apis_honor_blur_and_motion_policy() {
    let t = Tokens::studio();

    // `liquid_glass_effects` honors blur + MotionPolicy cleanly.
    let full_no_blur = liquid_glass_effects(&t, LiquidGlassOpts::new().blur(0.0)).unwrap();
    assert_eq!(full_no_blur.effects.len(), 1);
    assert!(matches!(full_no_blur.effects[0], Effect::Custom { .. }));

    let full_with_blur = liquid_glass_effects(&t, LiquidGlassOpts::new().blur(6.0)).unwrap();
    assert_eq!(full_with_blur.effects.len(), 2);
    assert!(
        matches!(full_with_blur.effects[0], Effect::Blur { radius } if (radius - 6.0).abs() < 1e-4)
    );
    assert!(matches!(full_with_blur.effects[1], Effect::Custom { .. }));

    let reduced = liquid_glass_effects(
        &t,
        LiquidGlassOpts::new()
            .blur(8.0)
            .motion(MotionPolicy::Reduced),
    )
    .unwrap();
    assert_eq!(reduced.effects.len(), 1);
    assert!(matches!(reduced.effects[0], Effect::Blur { radius } if (radius - 4.0).abs() < 1e-4));

    // Sub-threshold positive blur under `MotionPolicy::Reduced` must stay continuous (`blur * 0.5`)
    // rather than snapping to `t.space.m`.
    let reduced_sub = liquid_glass_effects(
        &t,
        LiquidGlassOpts::new()
            .blur(0.2)
            .motion(MotionPolicy::Reduced),
    )
    .unwrap();
    assert_eq!(reduced_sub.effects.len(), 1);
    assert!(
        matches!(reduced_sub.effects[0], Effect::Blur { radius } if (radius - 0.1).abs() < 1e-4 && radius < t.space.m),
        "MotionPolicy::Reduced with blur=0.2 must not jump to t.space.m: {:?}",
        reduced_sub.effects[0]
    );

    assert!(
        liquid_glass_effects(&t, LiquidGlassOpts::new().motion(MotionPolicy::Off)).is_none(),
        "MotionPolicy::Off must return None (zero backdrop pass)"
    );

    // Standalone single-pass `liquid_glass_effect` honors MotionPolicy and never inflates
    // `blur_sigma` padding for an unattached blur pass.
    assert!(
        liquid_glass_effect(&t, LiquidGlassOpts::new().motion(MotionPolicy::Reduced)).is_none()
    );
    assert!(liquid_glass_effect(&t, LiquidGlassOpts::new().motion(MotionPolicy::Off)).is_none());

    let single = liquid_glass_effect(&t, LiquidGlassOpts::new().blur(12.0)).unwrap();
    match &single {
        Effect::Custom { params, .. } => {
            // `geom.z` (index 2) is `blur_sigma_px` -> must be 0.0 for standalone single-pass effect.
            assert_eq!(
                params[2], 0.0,
                "standalone liquid_glass_effect must not inflate blur padding without a blur pass"
            );
        }
        other => panic!("expected Effect::Custom, got {other:?}"),
    }

    // Exercise standalone `liquid_glass_effects` directly in a Bench render.
    let mut bench = Bench::new((240.0, 140.0));
    bench.ui.set_color_tokens(&t.color_tokens());
    bench.frame(Input::default(), &mut |_| {
        stack([
            patterned_backdrop(&t),
            col([block(120.0, 72.0)
                .radius(12.0)
                .backdrop_effects(full_with_blur.clone())
                .id("standalone_chain")])
            .center()
            .w(Len::Fill)
            .h(Len::Fill),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(!bench.ui.is_animating());
    let px = bench.render(1.0);
    let r = bench.rect("standalone_chain");
    assert_eq!(pixel(&px, r.x + r.w * 0.5, r.y + r.h * 0.5)[3], 255);
}

#[test]
fn liquid_glass_high_blur_at_2x_and_sub_threshold_blur_padding_match_compositor() {
    let t = Tokens::studio();
    let colors = t.color_tokens();
    let flat_bg = Color::from_rgba8(28, 30, 35, 255);
    let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);

    // 1. High blur (`blur = 24.0` at `2x` scale -> `ceil(48*3) + ceil(12*2) = 168` device px
    // padding, well above 96 px): Fresnel top rim must still land on the actual widget top edge
    // (would shift 72 device px / 36 logical px off-widget under a 96-px cap).
    let mut hi_bench = Bench::new((520.0, 440.0));
    hi_bench.ui.set_color_tokens(&colors);
    hi_bench.frame(Input::default(), &mut |_| {
        let card = liquid_glass(
            &t,
            LiquidGlassOpts::new()
                .blur(24.0)
                .tint_alpha(0.0)
                .refraction(0.0)
                .dispersion(0.0)
                .rim_strength(1.0)
                .bevel(8.0),
            [block(140.0, 90.0).fill(Color::from_rgba8(0, 0, 0, 0))],
        )
        .id("high_blur_2x");
        stack([
            block(Len::Fill, Len::Fill).fill(flat_bg),
            col([card]).center().w(Len::Fill).h(Len::Fill),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(!hi_bench.ui.is_animating());
    let hi_px = hi_bench.render(2.0);
    let hr = hi_bench.rect("high_blur_2x");
    let top_luma = luma(hi_px.pixel(
        ((hr.x + hr.w * 0.5) * 2.0) as u32,
        ((hr.y + 1.0) * 2.0) as u32,
    ));
    let mid_luma = luma(hi_px.pixel(
        ((hr.x + hr.w * 0.5) * 2.0) as u32,
        ((hr.y + hr.h * 0.5) * 2.0) as u32,
    ));
    assert!(
        top_luma > mid_luma + 35,
        "blur=24 at 2x (168 px padding) must align top rim to widget top edge: top={top_luma}, mid={mid_luma}"
    );

    // 2. Sub-threshold blur (`blur = 0.2` at `2x` scale): no blur pass attached, `params.geom.z == 0.0`,
    // and rendered pixels are bit-for-bit identical to `blur = 0.0` (zero phantom padding).
    let sub_chain = liquid_glass_effects(&t, LiquidGlassOpts::new().blur(0.2)).unwrap();
    assert_eq!(sub_chain.effects.len(), 1);
    match &sub_chain.effects[0] {
        Effect::Custom { params, .. } => assert_eq!(
            params[2], 0.0,
            "sub-threshold blur=0.2 must pass 0.0 blur_sigma into shader uniform"
        ),
        other => panic!("expected Effect::Custom, got {other:?}"),
    }

    let render_at_2x = |blur: f32| {
        let mut b = Bench::new((240.0, 160.0));
        b.ui.set_color_tokens(&colors);
        b.frame(Input::default(), &mut |_| {
            let card = liquid_glass(
                &t,
                LiquidGlassOpts::new()
                    .blur(blur)
                    .tint_alpha(0.0)
                    .refraction(4.0)
                    .dispersion(1.5)
                    .rim_strength(1.0)
                    .bevel(8.0),
                [block(100.0, 60.0).fill(Color::from_rgba8(0, 0, 0, 0))],
            );
            stack([
                patterned_backdrop(&t),
                col([card]).center().w(Len::Fill).h(Len::Fill),
            ])
            .w(Len::Fill)
            .h(Len::Fill)
        });
        b.render(2.0)
    };
    let px_zero = render_at_2x(0.0);
    let px_sub = render_at_2x(0.2);
    for y in 0..px_zero.height() {
        for x in 0..px_zero.width() {
            assert_eq!(
                px_sub.pixel(x, y),
                px_zero.pixel(x, y),
                "sub-threshold blur=0.2 at 2x must match blur=0.0 bit-for-bit at ({x}, {y})"
            );
        }
    }
}

#[test]
fn liquid_glass_handles_edge_clipped_and_tiny_panels_accurately() {
    let t = Tokens::studio();
    let colors = t.color_tokens();
    let flat_bg = Color::from_rgba8(28, 30, 35, 255);
    let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);

    // 1. Flush top-left viewport-edge-clipped panel using `liquid_glass_with_ui`:
    // Frame 0 establishes layout rect; Frame 1 supplies exact widget + viewport bounds.
    let mut edge_bench = Bench::new((240.0, 160.0));
    edge_bench.ui.set_color_tokens(&colors);
    let opts = LiquidGlassOpts::new()
        .tint_alpha(0.0)
        .refraction(0.0)
        .dispersion(0.0)
        .rim_strength(1.0)
        .bevel(8.0);
    for _ in 0..2 {
        edge_bench.frame(Input::default(), &mut |ui| {
            let corner_card = liquid_glass_with_ui(
                ui,
                "top_left_glass",
                &t,
                opts,
                [block(80.0, 48.0).fill(Color::from_rgba8(0, 0, 0, 0))],
            );
            stack([
                block(Len::Fill, Len::Fill).fill(flat_bg),
                col([corner_card]).w(Len::Fill).h(Len::Fill),
            ])
            .w(Len::Fill)
            .h(Len::Fill)
        });
    }
    assert!(!edge_bench.ui.is_animating());
    let px = edge_bench.render(1.0);
    let r = edge_bench.rect("top_left_glass");
    assert!(
        r.x <= 0.5 && r.y <= 0.5,
        "card must sit flush at top-left edge: {r:?}"
    );
    let top_edge = luma(pixel(&px, r.x + r.w * 0.5, r.y + 1.0));
    let center = luma(pixel(&px, r.x + r.w * 0.5, r.y + r.h * 0.5));
    assert!(
        top_edge > center + 35,
        "viewport-edge-clipped top-left rim must align to actual widget top edge: top={top_edge}, center={center}"
    );

    // 2. Tiny 18x18 panel (smaller than 2 * reach): no quarter-size inset distortion and crisp rim.
    let mut tiny_bench = Bench::new((160.0, 120.0));
    tiny_bench.ui.set_color_tokens(&colors);
    tiny_bench.frame(Input::default(), &mut |_| {
        let tiny = block(18.0, 18.0)
            .radius(5.0)
            .backdrop_effects(
                liquid_glass_effects(
                    &t,
                    LiquidGlassOpts::new()
                        .radius(5.0)
                        .tint_alpha(0.0)
                        .refraction(0.0)
                        .dispersion(0.0)
                        .rim_strength(1.0)
                        .bevel(5.0),
                )
                .unwrap(),
            )
            .id("tiny_glass");
        stack([
            block(Len::Fill, Len::Fill).fill(flat_bg),
            col([tiny]).center().w(Len::Fill).h(Len::Fill),
        ])
        .w(Len::Fill)
        .h(Len::Fill)
    });
    assert!(!tiny_bench.ui.is_animating());
    let tiny_px = tiny_bench.render(1.0);
    let tr = tiny_bench.rect("tiny_glass");
    let tiny_top = luma(pixel(&tiny_px, tr.x + tr.w * 0.5, tr.y + 1.0));
    let tiny_mid = luma(pixel(&tiny_px, tr.x + tr.w * 0.5, tr.y + tr.h * 0.5));
    assert!(
        tiny_top > tiny_mid + 20,
        "tiny 18x18 glass panel must keep accurate top rim without inset distortion: top={tiny_top}, mid={tiny_mid}"
    );
}

#[test]
fn liquid_glass_and_tactile_scale_safely_at_sub1x_through_3x_within_declared_reach() {
    let t = Tokens::studio();
    let colors = t.color_tokens();

    // Direct CPU-shader reach oracle at 0.5x, 1x, 2x, 3x: EVERY `sample(uv)` call must stay
    // strictly inside `LIQUID_GLASS_REACH * scale` device pixels from `in.uv`.
    let opts = LiquidGlassOpts::new()
        .refraction(10.0)
        .dispersion(3.0)
        .bevel(10.0);
    let params = liquid_glass_params(&t, opts);
    let mut packed = Vec::new();
    params.pack(&mut packed);

    for scale in [0.5_f32, 1.0, 2.0, 3.0] {
        let declared_reach_px = LIQUID_GLASS_REACH * scale;
        let (bw, bh) = ((120.0 * scale).round(), (80.0 * scale).round());
        let max_seen_px = Cell::new(0.0_f32);
        for iy in 0..8 {
            for ix in 0..8 {
                let lx = (ix as f32 + 0.5) * (bw / 8.0);
                let ly = (iy as f32 + 0.5) * (bh / 8.0);
                let u0 = lx / bw;
                let v0 = ly / bh;
                let input = ShaderInput {
                    local: [lx, ly],
                    size: [bw, bh],
                    uv: [u0, v0],
                    scale,
                    ..ShaderInput::default()
                };
                let sampler = |uv: [f32; 2]| {
                    let dx = (uv[0] - u0) * bw;
                    let dy = (uv[1] - v0) * bh;
                    let dist = dx.hypot(dy);
                    max_seen_px.set(max_seen_px.get().max(dist));
                    [0.3, 0.4, 0.5, 1.0]
                };
                let _ = (LIQUID_GLASS_EFFECT.desc.cpu)(&input, &packed, &sampler);
            }
        }
        assert!(
            max_seen_px.get() <= declared_reach_px + 1e-3,
            "scale={scale}: sample offset {:.3} px exceeded declared reach {:.3} px",
            max_seen_px.get(),
            declared_reach_px
        );

        // Full Bench render at every scale for both liquid_glass and machined_surface.
        let mut bench = Bench::new((240.0, 150.0));
        bench.ui.set_color_tokens(&colors);
        bench.frame(Input::default(), &mut |_| {
            let panel = machined_surface(
                &t,
                TactileSurfaceOpts::new()
                    .grain(0.5)
                    .light(0.5)
                    .accent_strength(0.5),
                [liquid_glass(
                    &t,
                    LiquidGlassOpts::new().bevel(8.0).refraction(5.0),
                    [block(80.0, 44.0).fill(Color::from_rgba8(0, 0, 0, 0))],
                )],
            );
            stack([
                patterned_backdrop(&t),
                col([panel]).center().w(Len::Fill).h(Len::Fill),
            ])
            .plane(PlaneRole::Page)
            .w(Len::Fill)
            .h(Len::Fill)
        });
        assert!(
            !bench.ui.is_animating(),
            "scale={scale}: must remain 0-Hz idle"
        );
        let px = bench.render(scale);
        assert!(px.width() > 0 && px.height() > 0);
    }
}

#[test]
fn liquid_glass_preserves_premultiplied_alpha_invariant_across_transparent_edges() {
    let t = Tokens::studio();
    for tint_alpha in [0.0_f32, 0.25] {
        let params = liquid_glass_params(
            &t,
            LiquidGlassOpts::new()
                .refraction(8.0)
                .dispersion(3.0)
                .rim_strength(1.2)
                .tint_alpha(tint_alpha),
        );
        let mut packed = Vec::new();
        params.pack(&mut packed);

        let (bw, bh) = (96.0_f32, 64.0_f32);
        // Place the alpha edge along the left bevel (x = 16 px inside the 96x64 patch) so the
        // 3-tap RGB dispersion taps actively straddle the transparent/opaque boundary (`a=1` on
        // one tap and `a=0` on another, including the adversarial `tap_r.a == 1 && tap_g.a == 0`).
        let tap_alphas = Cell::new([0.0_f32; 3]);
        let tap_idx = Cell::new(0usize);
        let sampler = |uv: [f32; 2]| {
            let col = if uv[0] * bw >= 16.0 {
                [0.95, 0.2, 0.1, 1.0]
            } else {
                [0.0, 0.0, 0.0, 0.0]
            };
            let i = tap_idx.get();
            if i < 3 {
                let mut arr = tap_alphas.get();
                arr[i] = col[3];
                tap_alphas.set(arr);
                tap_idx.set(i + 1);
            }
            col
        };

        let mut saw_partial_or_zero = false;
        let mut saw_opaque = false;
        let mut saw_straddling_taps = false;
        for y in 0..64 {
            for x in 0..96 {
                tap_alphas.set([0.0; 3]);
                tap_idx.set(0);
                let lx = x as f32 + 0.5;
                let ly = y as f32 + 0.5;
                let input = ShaderInput {
                    local: [lx, ly],
                    size: [bw, bh],
                    uv: [lx / bw, ly / bh],
                    scale: 1.0,
                    ..ShaderInput::default()
                };
                let out = (LIQUID_GLASS_EFFECT.desc.cpu)(&input, &packed, &sampler);
                assert_eq!(tap_idx.get(), 3, "expected exactly 3 RGB dispersion taps");
                let [ar, ag, ab] = tap_alphas.get();
                if ar.max(ag).max(ab) > 0.99 && ar.min(ag).min(ab) < 0.01 {
                    saw_straddling_taps = true;
                }
                assert!(
                    out.iter().all(|v| v.is_finite()),
                    "non-finite output at ({x}, {y}): {out:?}"
                );
                let a = out[3];
                assert!(
                    (0.0..=1.0).contains(&a),
                    "alpha out of [0, 1] at ({x}, {y}): {out:?}"
                );
                for (ch, &c) in out.iter().enumerate().take(3) {
                    assert!(
                        c >= -1e-6 && c <= a + 1e-5,
                        "premultiplied invariant violated (tint_alpha={tint_alpha}) at ({x}, {y}): ch{ch}={c} > a={a}"
                    );
                }
                if a < 0.99 {
                    saw_partial_or_zero = true;
                }
                if x > 50 && (a - 1.0).abs() < 1e-5 {
                    saw_opaque = true;
                }
            }
        }
        assert!(
            saw_straddling_taps,
            "transparent-edge test (tint_alpha={tint_alpha}) must exercise 3-tap RGB dispersion straddling the alpha boundary"
        );
        assert!(saw_opaque, "opaque region must keep alpha == 1.0");
        if tint_alpha == 0.0 {
            assert!(
                saw_partial_or_zero,
                "transparent region with tint_alpha=0 must exercise alpha < 1.0"
            );
        }
    }
}

#[test]
fn liquid_glass_renders_across_sizes_and_dark_light_themes_at_zero_hz_idle() {
    assert!(
        !LIQUID_GLASS_EFFECT.desc.reads_time,
        "LIQUID_GLASS_EFFECT must not read time so static glass stays 0-Hz idle"
    );
    assert_eq!(LIQUID_GLASS_EFFECT.desc.reach, 12.0);

    let themes = [
        ("studio_dark", Tokens::studio()),
        ("light_spec", light_tokens()),
    ];
    let sizes = [(320.0, 200.0), (640.0, 380.0)];

    for (theme_name, t) in &themes {
        let colors = t.color_tokens();
        for &(w, h) in &sizes {
            let mut base_bench = Bench::new((w, h));
            base_bench.ui.set_color_tokens(&colors);
            base_bench.frame(Input::default(), &mut |_| {
                stack([patterned_backdrop(t)])
                    .plane(PlaneRole::Page)
                    .w(Len::Fill)
                    .h(Len::Fill)
            });
            let base_px = base_bench.render(1.0);

            let opts = LiquidGlassOpts::new()
                .bevel(10.0)
                .refraction(6.0)
                .dispersion(2.0)
                .rim_strength(0.95);
            let mut glass_bench = Bench::new((w, h));
            glass_bench.ui.set_color_tokens(&colors);
            glass_bench.frame(Input::default(), &mut |_| {
                let card = liquid_glass(
                    t,
                    opts,
                    [block(w * 0.48, h * 0.44).fill(Color::from_rgba8(0, 0, 0, 0))],
                )
                .id("glass_card");
                stack([
                    patterned_backdrop(t),
                    col([card]).center().w(Len::Fill).h(Len::Fill),
                ])
                .plane(PlaneRole::Page)
                .w(Len::Fill)
                .h(Len::Fill)
            });

            assert!(
                !glass_bench.ui.is_animating(),
                "{theme_name} {w}x{h}: static liquid glass must be 0-Hz idle"
            );

            let glass_px = glass_bench.render(1.0);
            let rect = glass_bench.rect("glass_card");
            assert!(rect.w > 40.0 && rect.h > 40.0);

            let mut changed = 0usize;
            let mut max_rim_diff = 0u32;
            let x0 = (rect.x + 2.0).max(0.0) as u32;
            let y0 = (rect.y + 2.0).max(0.0) as u32;
            let x1 = (rect.x + rect.w - 2.0).min(w - 1.0) as u32;
            let y1 = (rect.y + rect.h - 2.0).min(h - 1.0) as u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let g = glass_px.pixel(x, y);
                    let b = base_px.pixel(x, y);
                    assert_eq!(g[3], 255, "{theme_name} {w}x{h}: window stays opaque");
                    let d = channel_diff(g, b);
                    if d > 6 {
                        changed += 1;
                    }
                    if y < y0 + 4 || x < x0 + 4 {
                        max_rim_diff = max_rim_diff.max(d);
                    }
                }
            }
            let total = ((x1 - x0) * (y1 - y0)) as usize;
            assert!(
                changed > total / 3,
                "{theme_name} {w}x{h}: liquid glass must visibly refract/tint backdrop ({changed}/{total})"
            );
            assert!(
                max_rim_diff > 18,
                "{theme_name} {w}x{h}: top-left Fresnel rim must produce measurable edge highlight, got {max_rim_diff}"
            );
        }
    }
}

#[test]
fn tactile_machined_surface_renders_across_themes_sizes_with_accent_bounce_and_zero_hz_idle() {
    assert!(
        !TACTILE_SURFACE.desc.reads_time,
        "TACTILE_SURFACE must not read time (0-Hz idle)"
    );
    assert!(
        !TACTILE_SURFACE.desc.reads_pointer,
        "TACTILE_SURFACE must not subscribe to live pointer moves (0-Hz idle)"
    );

    let themes = [
        ("studio_dark", Tokens::studio()),
        ("light_spec", light_tokens()),
    ];
    let sizes = [(320.0, 200.0), (640.0, 360.0)];

    for (theme_name, t) in &themes {
        let colors = t.color_tokens();
        for &(w, h) in &sizes {
            let base_opts = TactileSurfaceOpts::new()
                .finish(TactileFinish::BrushedHorizontal)
                .grain(0.55)
                .light(0.55)
                .bevel(4.0)
                .accent_pos([0.35, 0.45])
                .accent_strength(0.0);

            let lit_opts = base_opts
                .accent_color(t.tone(Tone::Accent))
                .accent_strength(0.85);

            let render_case = |opts: TactileSurfaceOpts| {
                let mut bench = Bench::new((w, h));
                bench.ui.set_color_tokens(&colors);
                bench.frame(Input::default(), &mut |_| {
                    let panel = machined_surface(
                        t,
                        opts,
                        [block(w * 0.55, h * 0.52)
                            .fill(Color::from_rgba8(0, 0, 0, 0))
                            .id("inner_slot")],
                    )
                    .id("machined_panel");
                    col([panel])
                        .center()
                        .plane(PlaneRole::Page)
                        .w(Len::Fill)
                        .h(Len::Fill)
                });
                assert!(
                    !bench.ui.is_animating(),
                    "{theme_name} {w}x{h}: static tactile surface must stay 0-Hz idle"
                );
                let px = bench.render(1.0);
                let panel_rect = bench.rect("machined_panel");
                let child_rect = bench.rect("inner_slot");
                (px, panel_rect, child_rect)
            };

            let (px_base, rect_base, child_base) = render_case(base_opts);
            let (px_lit, rect_lit, child_lit) = render_case(lit_opts);

            // Layout geometry invariance: accent_strength must NEVER mutate layout rects.
            assert_eq!(
                rect_base, rect_lit,
                "{theme_name} {w}x{h}: accent bounce must not mutate surface layout rect"
            );
            assert_eq!(
                child_base, child_lit,
                "{theme_name} {w}x{h}: accent bounce must not mutate child layout rect"
            );

            // Overhead lighting + bevel check: top edge strip is brighter than bottom contact shadow.
            let luma = |p: [u8; 4]| u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2]);
            let cx = rect_base.x + rect_base.w * 0.5;
            let top_luma = luma(pixel(&px_base, cx, rect_base.y + 1.5));
            let bot_luma = luma(pixel(&px_base, cx, rect_base.y + rect_base.h - 2.0));
            assert!(
                top_luma > bot_luma,
                "{theme_name} {w}x{h}: top bevel catchlight ({top_luma}) must exceed bottom contact shadow ({bot_luma})"
            );

            // Measurable emissive accent bounce near `accent_pos = [0.35, 0.45]`, decaying away from it.
            let near_x = rect_base.x + rect_base.w * 0.35;
            let near_y = rect_base.y + rect_base.h * 0.45;
            let far_x = rect_base.x + rect_base.w * 0.90;
            let far_y = rect_base.y + rect_base.h * 0.88;
            let near_diff = channel_diff(
                pixel(&px_lit, near_x, near_y),
                pixel(&px_base, near_x, near_y),
            );
            let far_diff =
                channel_diff(pixel(&px_lit, far_x, far_y), pixel(&px_base, far_x, far_y));
            assert!(
                near_diff > 14,
                "{theme_name} {w}x{h}: accent_strength=0.85 must produce measurable bounce at accent_pos, got {near_diff}"
            );
            assert!(
                near_diff > far_diff,
                "{theme_name} {w}x{h}: accent bounce must be localized near accent_pos ({near_diff} vs far {far_diff})"
            );
        }
    }
}
