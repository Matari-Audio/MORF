//! K10–K13 on real Vulkan hardware: music glyphs at SMuFL origins, a wide view, and series inks, each
//! drawn by the native GPU renderer and by the CPU renderer from the same scene, each by its own route
//! (glyph outlines on the GPU, the CPU raster; no CPU picture is uploaded). On a clear target the alpha
//! is the coverage on both sides. Budget per pixel: half a u8 step for each glyph over it (as `gpu_text`),
//! the CPU's u8 output rounding, and half-float storage. Colours are checked where a shape covers the
//! pixel: both renderers show the ink's own colour.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

mod common;

use common::{music_tokens, staff};
use moose_morf::GpuSceneEncoder;
use morf::prelude::{Color, El, Input, Size, Ui};
use morf::raw::{Pixmap, SoftwareRenderer};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    glyph_curve_uploads, ramp_atlas_uploads,
};
use morf_kit::{Ink, SERIES, Shape, Tokens, Tone, art};

fn vulkan() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: art check skipped");
        return None;
    }
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

/// `el` (an art of `size`) at 1x and 2x on both renderers; per scale, the CPU picture and the GPU target.
fn both(
    p: &mut GpuPresenter,
    size: (f32, f32),
    el: &dyn Fn() -> El,
    glyphs: bool,
) -> Vec<(f32, u32, Pixmap, Vec<[f32; 4]>)> {
    let mut ui = Ui::default();
    ui.frame(
        el(),
        Some(Size::new(size.0, size.1)),
        Input::default(),
        0.016,
    )
    .expect("frame");
    let mut enc = GpuSceneEncoder::new();
    let (mut curves, mut ramps) = (Vec::new(), Vec::new());
    [1.0f32, 2.0]
        .into_iter()
        .map(|scale| {
            let (w, h) = (
                (size.0 * scale).round() as u32,
                (size.1 * scale).round() as u32,
            );
            let mut cpu = SoftwareRenderer::new(w, h);
            cpu.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 0.0));
            let mut pix = Pixmap::new(w, h);
            cpu.render_scene_scaled(ui.scene(), scale, &mut pix);
            enc.encode(ui.scene(), scale, [w, h], Some([0.0; 4]));
            assert!(
                enc.is_complete(),
                "{scale}x: the art stays on the GPU ({:?})",
                enc.fallback()
            );
            let has_glyph = enc
                .prims()
                .iter()
                .any(|q| q.kind() == Some(morf::gpu::PrimitiveKind::Glyph));
            assert_eq!(
                has_glyph, glyphs,
                "{scale}x: glyphs go through the text path"
            );
            let mut ups: Vec<_> = glyph_curve_uploads(
                enc.glyph_curves_mut(),
                AtlasTextureId::GLYPH_CURVES,
                &mut curves,
            )
            .into_iter()
            .collect();
            ups.extend(ramp_atlas_uploads(
                enc.ramp_atlas_mut(),
                AtlasTextureId::COLOR_RAMP,
                &mut ramps,
            ));
            let frame = GpuFrame {
                damage: FrameDamage::Full,
                prims: enc.prims(),
                styles: enc.styles(),
                atlas_uploads: &ups,
                viewport: [w, h],
                clear_color: Some([0.0; 4]),
                shaders: &[],
            };
            assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
            let got = p
                .vulkan_device_mut()
                .expect("vk")
                .read_target_linear()
                .expect("readback");
            (scale, w, pix, got)
        })
        .collect()
}

/// Coverage agreement everywhere, and the ink's own colour on both sides wherever a shape covers a pixel.
fn agree(
    name: &str,
    frames: &[(f32, u32, Pixmap, Vec<[f32; 4]>)],
    glyphs_over: u32,
    inks: &[Color],
) {
    let bound = glyphs_over.max(1) as f32 * 0.5 / 255.0 + 0.5 / 255.0 + 1.0 / 1024.0;
    for (scale, w, pix, got) in frames {
        let (mut worst, mut at, mut inked, mut solid) = (0.0f32, (0, 0), 0usize, 0usize);
        for (i, (g, c)) in got.iter().zip(pix.data().as_chunks::<4>().0).enumerate() {
            let a = f32::from(c[3]) / 255.0;
            inked += usize::from(a > 0.0);
            let e = (g[3] - a).abs();
            if e > worst {
                (worst, at) = (e, (i as u32 % w, i as u32 / w));
            }
            if c[3] == 255 && g[3] > 0.999 {
                solid += 1;
                let gpu = [g[0], g[1], g[2]].map(morf::theme::oklch::linear_to_srgb_u8);
                let cpu = [c[0], c[1], c[2]];
                assert!(
                    gpu.iter().zip(cpu).all(|(x, y)| x.abs_diff(y) <= 1),
                    "{name} {scale}x: covered pixel {:?} GPU {gpu:?} vs CPU {cpu:?}",
                    (i as u32 % w, i as u32 / w)
                );
                // Inside a shape (the pixel and its four neighbours alike), the colour is one of the inks.
                let px = pix.data().as_chunks::<4>().0;
                let interior = [
                    i.wrapping_sub(1),
                    i + 1,
                    i.wrapping_sub(*w as usize),
                    i + *w as usize,
                ]
                .iter()
                .all(|&j| px.get(j) == Some(c));
                if interior {
                    assert!(
                        inks.iter().any(|k| {
                            let s = k.to_srgb_rgba8();
                            s[..3].iter().zip(cpu).all(|(x, y)| x.abs_diff(y) <= 1)
                        }),
                        "{name} {scale}x: shape interior {cpu:?} is one of the inks"
                    );
                }
            }
        }
        eprintln!(
            "{name} @{scale}x: {inked} px inked, {solid} solid, worst coverage |err| {worst:.5} at {at:?} (bound {bound:.5})"
        );
        assert!(inked > 0 && solid > 0, "{name} {scale}x: the oracle drew");
        assert!(
            worst <= bound,
            "{name} {scale}x: GPU coverage off the CPU at {at:?} by {worst} (bound {bound})"
        );
    }
}

/// K10 + K11: noteheads of the `Music` face at their SMuFL origins over a staff, one cut by the art's top edge.
#[test]
fn music_glyphs_on_a_staff_match_on_both_renderers() {
    let Some(mut p) = vulkan() else { return };
    let t = music_tokens();
    let space = t.size.knob / 4.0;
    let view = (16.0, 7.0);
    let ink = Ink::Tone(Tone::Accent);
    let heads = [(2.0, 4.0), (5.0, 3.0), (8.0, 9.0), (11.0, -4.0)];
    // Snapped, with a stroke two device px wide, so the staff lines cover whole pixels on both renderers
    // and every partly covered pixel is a glyph edge.
    let shapes: Vec<Shape> = staff(view.0, 1.5, &heads, ink)
        .into_iter()
        .map(|s| match s {
            Shape::Line {
                pts,
                closed,
                ink,
                alpha,
                ..
            } => Shape::Line {
                pts,
                width: 2.0 / space,
                closed,
                ink,
                alpha,
            },
            other => other,
        })
        .collect();
    let el = || {
        art(
            &t,
            shapes.clone(),
            view,
            (view.0 * space, view.1 * space),
            true,
        )
    };
    let frames = both(&mut p, (view.0 * space, view.1 * space), &el, true);
    agree("staff", &frames, 1, &[t.ink(ink), t.tone(Tone::Ink)]);
}

/// K12: a view twelve times as wide as tall fills a wide box evenly from its corner.
#[test]
fn a_wide_view_matches_on_both_renderers() {
    let Some(mut p) = vulkan() else { return };
    let t = Tokens::default();
    let u = t.size.control;
    let view = (12.0, 1.0);
    // A band along the whole view and a square in its far corner, on whole view units so a snapped
    // edge lands on a pixel edge: if the view did not fit the box evenly from its corner they would miss.
    let shapes = vec![
        Shape::Fill {
            contours: vec![vec![(0.0, 0.0), (12.0, 0.0), (12.0, 0.5), (0.0, 0.5)]],
            ink: Tone::Danger.into(),
            alpha: 1.0,
        },
        Shape::Fill {
            contours: vec![vec![(11.0, 0.5), (12.0, 0.5), (12.0, 1.0), (11.0, 1.0)]],
            ink: Tone::Success.into(),
            alpha: 1.0,
        },
    ];
    let el = || art(&t, shapes.clone(), view, (12.0 * u, 1.5 * u), true);
    let frames = both(&mut p, (12.0 * u, 1.5 * u), &el, false);
    agree(
        "wide",
        &frames,
        1,
        &[t.tone(Tone::Danger), t.tone(Tone::Success)],
    );
    // The far-corner square sits at the box's right edge, a unit (= the control size) square.
    for (scale, w, pix, _) in &frames {
        let at = |x: f32, y: f32| pix.pixel((x * scale) as u32, (y * scale) as u32);
        let success = t.tone(Tone::Success).to_srgb_rgba8();
        let is = |c: [u8; 4]| c.iter().zip(success).all(|(a, b)| a.abs_diff(b) <= 1);
        assert!(
            is(at(12.0 * u - 1.0, 0.75 * u)),
            "{scale}x: the square reaches the right edge of {w} px"
        );
        assert!(
            is(at(11.0 * u + 1.0, u - 1.0)),
            "{scale}x: and spans one unit"
        );
        assert_eq!(
            at(11.0 * u - 1.0, 0.75 * u)[3],
            0,
            "{scale}x: nothing left of it"
        );
        assert_eq!(at(1.0, u + 1.0)[3], 0, "{scale}x: nothing below the view");
    }
}

/// K13: every series ink and a velocity ramp, as filled bars.
#[test]
fn series_and_ramp_inks_match_on_both_renderers() {
    let Some(mut p) = vulkan() else { return };
    let t = Tokens::default();
    let u = t.size.control;
    let mut inks: Vec<Ink> = (0..SERIES).map(Ink::Series).collect();
    inks.extend((0..4).map(|k| Ink::Between(Tone::Dim, Tone::Accent, k as f32 / 3.0)));
    let shapes: Vec<Shape> = inks
        .iter()
        .enumerate()
        .map(|(i, &ink)| {
            let x = i as f32;
            Shape::Fill {
                contours: vec![vec![(x, 0.0), (x + 0.8, 0.0), (x + 0.8, 1.0), (x, 1.0)]],
                ink,
                alpha: 1.0,
            }
        })
        .collect();
    let n = inks.len() as f32;
    let el = || art(&t, shapes.clone(), (n, 1.0), (n * u, u), true);
    let frames = both(&mut p, (n * u, u), &el, false);
    let colours: Vec<Color> = inks.iter().map(|&k| t.ink(k)).collect();
    agree("inks", &frames, 1, &colours);
}
