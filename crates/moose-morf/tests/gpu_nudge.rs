//! `El::nudge` on real Vulkan hardware: a music glyph placed by its SMuFL origin on a one-em staff. A text run's
//! baseline sits one ascent below its rect's top, and a SMuFL face's ascent is two em (Bravura: 2012 of 1000
//! units), so a notehead on the staff needs a negative nudge. One notehead sits half outside the staff's clip.
//! Oracles: the CPU renderer drawing the same scene (alpha = coverage on a clear target, budget as `gpu_text`),
//! and the glyph's own bounding box from the font table, placed at the origin the nudge asked for.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::prelude::*;
use morf::{Pixmap, SoftwareRenderer};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    glyph_curve_uploads, ramp_atlas_uploads,
};

/// Bravura's vertical metrics and its `noteheadBlack` box (SMuFL: 0..1.18 by -0.5..0.5 staff spaces, 250 units each).
const UPM: i16 = 1000;
const ASCENT: i16 = 2012;
const HEAD: [i16; 4] = [0, -125, 295, 125];

/// A one-glyph TrueType face mapping U+E0A4 (`noteheadBlack`) to an octagon with exactly the box [`HEAD`].
fn music_ttf() -> Vec<u8> {
    let [x0, y0, x1, y1] = HEAD;
    let (cx, q) = ((x0 + x1) / 2, (x1 - x0) / 4);
    let pts: [(i16, i16); 8] = [
        (x0, 0),
        (x0 + q / 2, y0 + 40),
        (cx, y0),
        (x1 - q / 2, y0 + 40),
        (x1, 0),
        (x1 - q / 2, y1 - 40),
        (cx, y1),
        (x0 + q / 2, y1 - 40),
    ];
    let mut g = Vec::new();
    for v in [1i16, x0, y0, x1, y1] {
        g.extend_from_slice(&v.to_be_bytes());
    }
    g.extend_from_slice(&7u16.to_be_bytes());
    g.extend_from_slice(&0u16.to_be_bytes());
    g.extend([1u8; 8]);
    let (mut px, mut py) = (0i16, 0i16);
    for p in &pts {
        g.extend_from_slice(&(p.0 - px).to_be_bytes());
        px = p.0;
    }
    for p in &pts {
        g.extend_from_slice(&(p.1 - py).to_be_bytes());
        py = p.1;
    }
    while g.len() % 4 != 0 {
        g.push(0);
    }
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&UPM.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&ASCENT.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-ASCENT).to_be_bytes());
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
    for adv in [500u16, 295] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }
    let mut sub = Vec::new();
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [28u32, 0, 1, 0xE0A4, 0xE0A4, 1] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    let loca: Vec<u8> = [0u32, 0, g.len() as u32]
        .into_iter()
        .flat_map(u32::to_be_bytes)
        .collect();
    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", g),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ];
    let (mut out, mut off) = (Vec::new(), 12 + tables.len() * 16);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    for v in [tables.len() as u16, 64, 2, 48] {
        out.extend_from_slice(&v.to_be_bytes());
    }
    for (tag, data) in &mut tables {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(off as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        off += data.len();
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
    }
    out
}

/// A five-line staff one `em` tall (a staff space is `em / 4`), noteheads at `(x, line)` origins.
fn staff(font: &Font, em: f32, heads: &[(f32, f32)]) -> El {
    let (space, ascent, white) = (
        em / 4.0,
        em * f32::from(ASCENT) / f32::from(UPM),
        Color::oklch(1.0, 0.0, 0.0),
    );
    let lines = (0..5).map(|k| {
        block(Len::Pct(100.0), 1.0)
            .fill(white)
            .nudge(0.0, k as f32 * space - 0.5)
    });
    let notes = heads.iter().map(|&(x, y)| {
        text("\u{E0A4}")
            .font(font.clone())
            .text_size(em)
            .fill(white)
            .nudge(x, y - ascent)
    });
    stack(lines.chain(notes).collect::<Vec<_>>())
        .id("staff")
        .w(em * 6.0)
        .h(em)
        .clip()
        .nudge(em * 0.5, em * 1.5)
}

#[test]
fn a_nudged_music_glyph_sits_on_its_smufl_origin_on_both_renderers() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: nudged glyph check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let font = Font::from_bytes("Music", &music_ttf()).expect("music ttf");
    let em = 40.0;
    // On the middle line, in a space, and on the top line where the clip cuts it in half.
    let heads = [
        (em * 0.5, em * 0.5),
        (em * 2.0, em * 0.375),
        (em * 3.5, 0.0),
    ];
    let (vw, vh) = (em * 7.0, em * 4.0);
    let mut ui = Ui::default();
    ui.frame(
        staff(&font, em, &heads),
        Some(Size::new(vw, vh)),
        Input::default(),
        0.016,
    )
    .expect("frame");
    let staff_rect = ui.rect("staff").expect("staff");
    let bound = 2.0 * 0.5 / 255.0 + 1.0 / 1024.0;
    let mut enc = GpuSceneEncoder::new();
    let (mut curve_scratch, mut ramp_scratch) = (Vec::new(), Vec::new());
    for scale in [1.0f32, 2.0] {
        let (w, h) = ((vw * scale) as u32, (vh * scale) as u32);
        let mut cpu = SoftwareRenderer::new(w, h);
        cpu.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 0.0));
        let mut pix = Pixmap::new(w, h);
        cpu.render_scene_scaled(ui.scene(), scale, &mut pix);
        let alpha = |x: u32, y: u32| f32::from(pix.pixel(x, y)[3]) / 255.0;

        // The glyph's own box, at its origin: ink inside, none a pixel outside (the staff lines aside).
        let [x0, y0, x1, y1] = HEAD.map(|v| f32::from(v) * em / f32::from(UPM));
        for &(hx, hy) in &heads[..2] {
            let (ox, oy) = (staff_rect.x + hx, staff_rect.y + hy);
            let (l, r, t, b) = (
                (ox + x0) * scale,
                (ox + x1) * scale,
                (oy - y1) * scale,
                (oy - y0) * scale,
            );
            assert!(
                alpha(((l + r) / 2.0) as u32, ((t + b) / 2.0) as u32) > 0.99,
                "{scale}x: ink at the head's centre"
            );
            // Rows at least 1.5 px from every staff line, so only the head can ink them.
            let off_line = |y: f32| {
                let f = ((y / scale - staff_rect.y) / (em / 4.0)).fract();
                f.min(1.0 - f) * em / 4.0 > 1.5
            };
            let side = t + (b - t) * 0.3;
            assert!(
                off_line(side),
                "test premise: the side probe row misses the lines"
            );
            for x in [l - 1.5, r + 1.5] {
                assert!(
                    alpha(x as u32, side as u32) < 0.01,
                    "{scale}x: no ink beside the head's box at ({x}, {side})"
                );
            }
            assert!(
                alpha((l + 1.5) as u32, (t + b) as u32 / 2) > 0.5
                    && alpha((r - 1.5) as u32, (t + b) as u32 / 2) > 0.5,
                "{scale}x: ink reaches the box's sides"
            );
            for y in [t - 1.5, b + 1.5] {
                if off_line(y) {
                    assert!(
                        alpha(((l + r) / 2.0) as u32, y as u32) < 0.01,
                        "{scale}x: no ink above/below the head's box at y {y}"
                    );
                }
            }
        }
        // The clipped head: ink inside the staff, none above its top edge.
        let (cx, top) = (
            (staff_rect.x + heads[2].0 + x1 / 2.0) * scale,
            staff_rect.y * scale,
        );
        assert!(
            alpha(cx as u32, (top + 2.0) as u32) > 0.99,
            "{scale}x: the top head shows inside the staff"
        );
        assert!(
            alpha(cx as u32, (top - 2.0) as u32) < 0.01,
            "{scale}x: and is clipped above it"
        );

        enc.encode(ui.scene(), scale, [w, h], Some([0.0; 4]));
        assert!(
            enc.is_complete(),
            "{scale}x: the staff stays on the GPU ({:?})",
            enc.fallback()
        );
        let mut ups: Vec<_> = glyph_curve_uploads(
            enc.glyph_curves_mut(),
            AtlasTextureId::GLYPH_CURVES,
            &mut curve_scratch,
        )
        .into_iter()
        .collect();
        ups.extend(ramp_atlas_uploads(
            enc.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut ramp_scratch,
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
        let got: Vec<f32> = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback")
            .iter()
            .map(|t| t[3])
            .collect();
        let (mut worst, mut at, mut inked) = (0.0f32, (0, 0), 0usize);
        for (i, (g, c)) in got.iter().zip(pix.data().as_chunks::<4>().0).enumerate() {
            let c = f32::from(c[3]) / 255.0;
            inked += usize::from(c > 0.0);
            let e = (g - c).abs();
            if e > worst {
                (worst, at) = (e, (i as u32 % w, i as u32 / w));
            }
        }
        eprintln!(
            "nudged staff @{scale}x: {inked} px inked, worst |err| {worst:.5} at {at:?} (bound {bound:.5})"
        );
        assert!(
            inked > 0 && worst <= bound,
            "{scale}x: GPU off the CPU at {at:?} by {worst} (bound {bound})"
        );
    }
}
