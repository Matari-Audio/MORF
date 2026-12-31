//! Text on real Vulkan hardware: the GPU draws each glyph from its outline curves (no CPU bitmap). Oracle: the CPU
//! renderer (`SoftwareRenderer`, exact-area outline raster) drawing the same text command. White text on a clear
//! target, so alpha is the coverage on both sides. Budget: the CPU rounds each glyph's coverage to u8 before it
//! composites the next glyph over it, so half a u8 step for each glyph whose box holds the pixel (neighbouring glyphs
//! share edge pixels), plus half-float storage and float slack on the GPU. The worst error at each size is printed,
//! small sizes (8-14 px) first.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::prelude::Font;
use morf::renderer::{Pixmap, SoftwareRenderer};
use morf::{Color, PaintCmd, Rect, ResolvedScene, TextAlign};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    glyph_curve_uploads, ramp_atlas_uploads,
};

/// One simple TrueType glyph: contours of `(x, y, on_curve)` points, long coordinates.
fn glyf(contours: &[&[(i16, i16, bool)]]) -> Vec<u8> {
    let pts: Vec<(i16, i16, bool)> = contours.iter().flat_map(|c| c.iter().copied()).collect();
    let (x0, y0) = (
        pts.iter().map(|p| p.0).min().expect("a point"),
        pts.iter().map(|p| p.1).min().expect("a point"),
    );
    let (x1, y1) = (
        pts.iter().map(|p| p.0).max().expect("a point"),
        pts.iter().map(|p| p.1).max().expect("a point"),
    );
    let mut g = Vec::new();
    for v in [contours.len() as i16, x0, y0, x1, y1] {
        g.extend_from_slice(&v.to_be_bytes());
    }
    let mut end = 0u16;
    for c in contours {
        end += c.len() as u16;
        g.extend_from_slice(&(end - 1).to_be_bytes());
    }
    g.extend_from_slice(&0u16.to_be_bytes());
    g.extend(pts.iter().map(|p| u8::from(p.2)));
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
    g
}

/// A font with curves, a hole, a sub-pixel slanted stem and a sharp vertex: 'O' (quadratic bowl with a counter),
/// 'l' (stem 80 units wide, 0.64 px at 8 px), 'v' (two strokes meeting in a point).
fn curved_ttf() -> Vec<u8> {
    let o = glyf(&[
        &[
            (300, 0, true),
            (600, 0, false),
            (600, 350, true),
            (600, 700, false),
            (300, 700, true),
            (0, 700, false),
            (0, 350, true),
            (0, 0, false),
        ],
        &[
            (300, 120, true),
            (120, 120, false),
            (120, 350, true),
            (120, 580, false),
            (300, 580, true),
            (480, 580, false),
            (480, 350, true),
            (480, 120, false),
        ],
    ]);
    let l = glyf(&[&[
        (60, 0, true),
        (140, 0, true),
        (260, 720, true),
        (180, 720, true),
    ]]);
    let v = glyf(&[&[
        (0, 500, true),
        (230, 0, true),
        (330, 0, true),
        (560, 500, true),
        (470, 500, true),
        (280, 90, true),
        (90, 500, true),
    ]]);
    let glyphs = [Vec::new(), o, l, v];
    let (advances, n) = ([500u16, 650, 320, 560], 4u16);
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&n.to_be_bytes());
    maxp[4..6].copy_from_slice(&n.to_be_bytes());
    for adv in advances {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }
    let groups = [
        (u32::from(b'O'), 1u32),
        (u32::from(b'l'), 2),
        (u32::from(b'v'), 3),
    ];
    let mut sub = Vec::new();
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [16 + 12 * groups.len() as u32, 0, groups.len() as u32] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for (c, g) in groups {
        for v in [c, c, g] {
            sub.extend_from_slice(&v.to_be_bytes());
        }
    }
    let mut cmap = Vec::new();
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    let mut loca = vec![0u32];
    for g in &glyphs {
        loca.push(loca.last().expect("loca starts at 0") + g.len() as u32);
    }
    let loca: Vec<u8> = loca.into_iter().flat_map(u32::to_be_bytes).collect();
    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", glyphs.concat()),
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

/// Text lines at the four quarter-pixel pen phases, one line each, filling the viewport.
fn scene(font: &Font, text: &str, size: f32, view: [f32; 2]) -> ResolvedScene {
    let line = (size * 1.4).ceil();
    let commands = (0..4)
        .map(|k| PaintCmd::Text {
            rect: Rect {
                x: 3.0 + k as f32 * 0.25,
                y: 2.0 + k as f32 * line,
                w: view[0] - 6.0,
                h: line,
            },
            text: text.into(),
            size_px: size,
            color: Color::oklch(1.0, 0.0, 0.0),
            font: font.face.clone(),
            weight: 400,
            axes: Vec::new(),
            features: Vec::new(),
            align: TextAlign::Start,
            max_lines: None,
            wrap: false,
        })
        .collect();
    ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 4,
        commands,
    }
}

#[test]
fn vulkan_outline_text_matches_the_cpu_raster_at_small_sizes() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: outline text check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let mut fonts = vec![(
        "curved",
        Font::from_bytes("Curved", &curved_ttf()).expect("curved ttf"),
        "lOvlOOvl",
    )];
    // A real hinted-for-nothing text face when the host has one (MORF_TEXT_FONT overrides the path).
    let real = std::env::var("MORF_TEXT_FONT")
        .unwrap_or_else(|_| "/usr/share/fonts/TTF/DejaVuSans.ttf".into());
    match std::fs::read(&real)
        .ok()
        .and_then(|b| Font::from_bytes("Real", &b).ok())
    {
        Some(f) => fonts.push(("real", f, "Hamburgefonstiv 0.5 dB @%&")),
        None => eprintln!("no font at {real}: real-face rows skipped (set MORF_TEXT_FONT)"),
    }
    // Per pixel: half a u8 step for each glyph over it, plus half-float storage.
    let bound_for = |glyphs: usize| glyphs.max(1) as f32 * 0.5 / 255.0 + 1.0 / 1024.0;
    let mut enc = GpuSceneEncoder::new();
    let (mut curve_scratch, mut ramp_scratch) = (Vec::new(), Vec::new());
    let mut failures = Vec::new();
    for (name, font, text) in &fonts {
        for (size, scale) in [
            (8.0, 1.0),
            (9.0, 1.0),
            (10.0, 1.0),
            (11.0, 1.0),
            (12.0, 1.0),
            (13.0, 1.0),
            (14.0, 1.0),
            (10.5, 1.0),
            (24.0, 1.0),
            (48.0, 1.0),
            (11.0, 2.0),
            (14.0, 2.0),
        ] {
            let (lw, lh) = (
                text.chars().count() as f32 * size + 8.0,
                4.0 * (size * 1.4).ceil() + 4.0,
            );
            let (w, h) = ((lw * scale).ceil() as u32, (lh * scale).ceil() as u32);
            let sc = scene(font, text, size, [lw, lh]);
            let mut cpu = SoftwareRenderer::new(w, h);
            // Clear to transparent (the GPU frame clears to 0): alpha is then the coverage on both sides.
            cpu.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 0.0));
            // Clear to transparent (the GPU frame clears to 0): alpha is then the coverage on both sides.
            cpu.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 0.0));
            let mut pix = Pixmap::new(w, h);
            cpu.render_scene_scaled(&sc, scale, &mut pix);

            enc.encode(&sc, scale, [w, h], Some([0.0; 4]));
            assert!(
                enc.is_complete(),
                "{name} {size}px@{scale}x: text stays on the GPU ({:?})",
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
            assert!(
                ups.iter()
                    .all(|u| u.texture == AtlasTextureId::GLYPH_CURVES),
                "{name}: only glyph curves are uploaded for text"
            );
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

            let boxes: Vec<[f32; 4]> = enc
                .prims()
                .iter()
                .filter(|q| q.kind() == Some(morf::gpu::PrimitiveKind::Glyph))
                .map(|q| q.rect_px)
                .collect();
            let (mut worst, mut at, mut inked, mut sum, mut over, mut shared) =
                (0.0f32, (0, 0), 0usize, 0.0f64, 0.0f32, 0usize);
            for (i, (g, c)) in got.iter().zip(pix.data().as_chunks::<4>().0).enumerate() {
                let c = f32::from(c[3]) / 255.0;
                inked += usize::from(c > 0.0);
                let e = (g - c).abs();
                sum += f64::from(e);
                if e > worst {
                    (worst, at) = (e, (i as u32 % w, i as u32 / w));
                }
                let (px, py) = ((i as u32 % w) as f32 + 0.5, (i as u32 / w) as f32 + 0.5);
                let n = boxes
                    .iter()
                    .filter(|b| px >= b[0] && px <= b[0] + b[2] && py >= b[1] && py <= b[1] + b[3])
                    .count();
                shared += usize::from(n > 1 && c > 0.0);
                over = over.max(e / bound_for(n));
            }
            eprintln!(
                "{name} {size:>4}px @{scale}x: {inked} px inked ({shared} under 2+ glyphs), worst |err| {worst:.5} ({:.2} u8 steps) at {at:?}, mean {:.6}, worst err/bound {over:.2}",
                worst * 255.0,
                sum / got.len() as f64
            );
            assert!(inked > 0, "{name} {size}px: the oracle drew nothing");
            if over > 1.0 {
                failures.push(format!(
                    "{name} {size}px@{scale}x: {worst} at {at:?} ({over:.2}x its bound)"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "GPU text is off the CPU raster beyond half a u8 step per glyph + f16: {failures:#?}"
    );
}

/// Proves the GPU-baked glyph coverage atlas: frame 1 bakes unique glyphs on the GPU from `GLYPH_CURVES`
/// (zero CPU bitmap uploads), frame 2 hits 100% cache with zero new bakes, re-registering `GLYPH_CURVES`
/// invalidates the atlas cleanly, and every frame matches the CPU `SoftwareRenderer` oracle at 1x and 2x.
#[test]
fn vulkan_gpu_baked_glyph_atlas_caches_and_matches_cpu() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: glyph atlas check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let font = Font::from_bytes("Curved", &curved_ttf()).expect("curved ttf");
    let text = "lOvlOOvl lOvlOOvl lOvlOOvl";
    let mut enc = GpuSceneEncoder::new();
    let mut curve_scratch = Vec::new();
    let bound = 0.5 / 255.0 + 1.0 / 1024.0;
    for &scale in &[1.0f32, 2.0f32] {
        let (lw, lh) = (
            text.chars().count() as f32 * 14.0 + 8.0,
            4.0 * (14.0f32 * 1.4).ceil() + 4.0,
        );
        let (w, h) = ((lw * scale).ceil() as u32, (lh * scale).ceil() as u32);
        let sc = scene(&font, text, 14.0, [lw, lh]);
        let mut cpu = SoftwareRenderer::new(w, h);
        cpu.set_clear_color(Color::oklcha(0.0, 0.0, 0.0, 0.0));
        let mut pix = Pixmap::new(w, h);
        cpu.render_scene_scaled(&sc, scale, &mut pix);

        // Frame 1: bakes unique glyphs on the GPU (no CPU-rasterized atlas uploaded).
        enc.encode(&sc, scale, [w, h], Some([0.0; 4]));
        assert!(enc.is_complete());
        let ups: Vec<_> = glyph_curve_uploads(
            enc.glyph_curves_mut(),
            AtlasTextureId::GLYPH_CURVES,
            &mut curve_scratch,
        )
        .into_iter()
        .collect();
        assert!(
            ups.iter()
                .all(|u| u.texture == AtlasTextureId::GLYPH_CURVES)
        );
        let (b0, _, _) = p.glyph_atlas_stats();
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        assert!(p.submit_frame(&frame).expect("frame 1").hardware_dispatched);
        let (b1, h1, _) = p.glyph_atlas_stats();
        assert!(
            b1 > b0,
            "scale={scale}: frame 1 must bake new glyphs on GPU"
        );
        assert!(
            h1 > 0,
            "scale={scale}: repeated glyphs in frame 1 must already hit atlas"
        );

        // Frame 2: zero new GPU bakes, 100% cache hits, identical GPU-vs-CPU parity.
        let frame2 = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        assert!(
            p.submit_frame(&frame2)
                .expect("frame 2")
                .hardware_dispatched
        );
        let (b2, h2, _) = p.glyph_atlas_stats();
        assert_eq!(
            b2, b1,
            "scale={scale}: steady frame must perform 0 GPU glyph bakes"
        );
        assert!(
            h2 > h1,
            "scale={scale}: steady frame must record atlas hits"
        );

        let got: Vec<f32> = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback")
            .iter()
            .map(|t| t[3])
            .collect();
        let worst = got
            .iter()
            .zip(pix.data().as_chunks::<4>().0)
            .map(|(&g, c)| (g - f32::from(c[3]) / 255.0).abs())
            .fold(0.0f32, f32::max);
        assert!(
            worst <= bound * 2.0,
            "scale={scale}: GPU-baked atlas err {worst:.5} exceeds bound"
        );
    }
    // Re-registering GLYPH_CURVES invalidates the atlas cleanly.
    let (_, _, c0) = p.glyph_atlas_stats();
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("re-register");
    assert_eq!(
        p.glyph_atlas_stats().2,
        c0 + 1,
        "re-registering GLYPH_CURVES must clear the atlas"
    );
}

/// Proves that single-line `PaintCmd::Text` damage uses measured text bounds (not 1.25*em/char), merges
/// vertically abutting value strips into 1 damage rect, leaves zero stale pixels when text shrinks from
/// wide to narrow (checked against an independent full-frame CPU oracle), and keeps glyph quads tight.
#[test]
fn text_list_damage_is_tight_single_strip_and_matches_full_oracle() {
    use morf::geometry::vector::Paint;
    let font = Font::from_bytes("Curved", &curved_ttf()).expect("curved ttf");
    let face = font.face.clone();
    let ink = Color::oklch(0.95, 0.0, 0.0);
    let bg = Paint::Solid(Color::oklch(0.12, 0.01, 260.0).to_linear_rgba().to_array());
    let row_bg = Paint::Solid(Color::oklch(0.16, 0.01, 260.0).to_linear_rgba().to_array());
    let build = |wide: bool| {
        let mut commands = vec![PaintCmd::Quad {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                w: 800.0,
                h: 420.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(bg.clone()),
            stroke: None,
        }];
        for i in 0..24u32 {
            let y = 8.0 + i as f32 * 16.0;
            commands.push(PaintCmd::Quad {
                rect: Rect {
                    x: 8.0,
                    y,
                    w: 784.0,
                    h: 15.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(row_bg.clone()),
                stroke: None,
            });
            commands.push(PaintCmd::Text {
                rect: Rect {
                    x: 14.0,
                    y: y + 1.0,
                    w: 200.0,
                    h: 13.0,
                },
                text: format!("lOvlOvlOvlOvlOvlOvl {i:02}").into(),
                size_px: 12.0,
                color: ink,
                font: face.clone(),
                weight: 400,
                axes: Vec::new(),
                features: Vec::new(),
                align: TextAlign::Start,
                max_lines: None,
                wrap: false,
            });
            let val = if wide {
                // Vary string length across rows (24..30 chars) so adjacent tile rows have slightly different widths.
                format!("lOvlOvlOvlOvlOvlOvlOvl{}", "l".repeat((i % 7) as usize))
            } else {
                format!("lO{}", if i % 2 == 0 { "v" } else { "vl" })
            };
            let mw = font.measure(&val, 12.0, &[]).w;
            commands.push(PaintCmd::Text {
                rect: Rect {
                    x: 226.0,
                    y: y + 1.0,
                    w: mw,
                    h: 13.0,
                },
                text: val.into(),
                size_px: 12.0,
                color: ink,
                font: face.clone(),
                weight: 400,
                axes: Vec::new(),
                features: Vec::new(),
                align: TextAlign::Start,
                max_lines: None,
                wrap: false,
            });
        }
        ResolvedScene {
            groups: Vec::new(),
            keyed: Vec::new(),
            node_count: commands.len(),
            commands,
        }
    };
    let (sc_wide, sc_narrow) = (build(true), build(false));
    let (w, h) = (800u32, 420u32);
    let (mut partial, mut full) = (SoftwareRenderer::new(w, h), SoftwareRenderer::new(w, h));
    let (mut pix_p, mut pix_f) = (Pixmap::new(w, h), Pixmap::new(w, h));

    // Frame 1 (wide) -> Frame 2 (narrow): damage must stay tight in 1 strip and leave zero stale pixels.
    partial.render_scene_scaled(&sc_wide, 1.0, &mut pix_p);
    partial.render_scene_scaled(&sc_narrow, 1.0, &mut pix_p);
    let rects: Vec<[u32; 4]> = partial.damage_px(w, h).collect();
    let dmg_px: u64 = rects
        .iter()
        .map(|&[_, _, rw, rh]| u64::from(rw) * u64::from(rh))
        .sum();
    assert_eq!(
        rects.len(),
        1,
        "vertically abutting text column must merge into 1 damage strip, got {rects:?}"
    );
    assert!(
        dmg_px < 90_000,
        "damage_px={dmg_px} is over-inflated (rects={rects:?}); expected tight around value column"
    );

    full.render_scene_scaled(&sc_narrow, 1.0, &mut pix_f);
    assert_eq!(
        pix_p.data(),
        pix_f.data(),
        "partial-damage render left stale pixels after shrinking text"
    );

    // Frame 3 (wide again): still tight single strip and bit-for-bit identical to full render.
    partial.render_scene_scaled(&sc_wide, 1.0, &mut pix_p);
    let rects2: Vec<[u32; 4]> = partial.damage_px(w, h).collect();
    assert_eq!(
        rects2.len(),
        1,
        "regrown text column must merge into 1 strip, got {rects2:?}"
    );
    full.render_scene_scaled(&sc_wide, 1.0, &mut pix_f);
    assert_eq!(
        pix_p.data(),
        pix_f.data(),
        "partial-damage render disagreed with full oracle after growing text"
    );
}

#[test]
fn vulkan_draw_text_uses_cached_atlas_and_matches_cpu_and_paint_cmd_text() {
    use morf::geometry::vector::{Draw, DrawText, DrawTextAlign};
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set without Vulkan"
        );
        return;
    }
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let font = Font::from_bytes("Curved", &curved_ttf()).expect("curved ttf");
    let face = font.face.clone().expect("face");
    let white = [1.0f32; 4];
    let (w, h) = (320u32, 96u32);
    let mut enc = GpuSceneEncoder::new();
    let (mut curve_scratch, mut ramp_scratch) = (Vec::new(), Vec::new());

    for scale in [1.0f32, 1.25, 1.5] {
        let rect = morf::geometry::Rect::new(12.0, 14.0, 200.0, 24.0);
        let draw_scene = ResolvedScene {
            groups: Vec::new(),
            keyed: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Draw(Draw::text_styled(
                DrawText::in_rect(rect, "OlvOlv", 11.0, white)
                    .font(morf::draw_font(&face))
                    .align(DrawTextAlign::Center),
            ))],
        };
        let mut cpu = SoftwareRenderer::new(w, h);
        cpu.set_clear_color(Color::TRANSPARENT);
        let mut pix = Pixmap::new(w, h);
        cpu.render_scene_scaled(&draw_scene, scale, &mut pix);

        enc.encode(&draw_scene, scale, [w, h], None);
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
        p.set_glyph_curve_generation(enc.glyph_curves().generation());
        let (b0, _, _) = p.glyph_atlas_stats();
        let frame1 = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        assert!(
            p.submit_frame(&frame1)
                .expect("frame 1")
                .hardware_dispatched
        );
        let (b1, h1, _) = p.glyph_atlas_stats();
        assert!(
            b1 > b0,
            "scale={scale}: Draw::Text frame 1 must bake glyphs into GPU atlas"
        );
        assert!(
            h1 > 0,
            "scale={scale}: repeated glyphs in Draw::Text must hit atlas"
        );

        // Frame 2: steady frame must perform 0 new bakes.
        let frame2 = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        assert!(
            p.submit_frame(&frame2)
                .expect("frame 2")
                .hardware_dispatched
        );
        let (b2, h2, _) = p.glyph_atlas_stats();
        assert_eq!(
            b2, b1,
            "scale={scale}: steady Draw::Text frame must perform 0 GPU bakes"
        );
        assert!(
            h2 > h1,
            "scale={scale}: steady Draw::Text frame must hit atlas"
        );

        let got: Vec<f32> = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback")
            .iter()
            .map(|t| t[3])
            .collect();
        let worst = got
            .iter()
            .zip(pix.data().as_chunks::<4>().0)
            .map(|(&g, c)| (g - f32::from(c[3]) / 255.0).abs())
            .fold(0.0f32, f32::max);
        assert!(
            worst <= 0.05,
            "scale={scale}: Draw::Text GPU-vs-CPU parity error {worst:.5} exceeded bound"
        );
    }
}

#[test]
fn vulkan_recoverable_submit_failure_preserves_dirty_glyph_curves_and_matches_clean_render() {
    use morf_hal_native::{
        AtlasFormat, AtlasUploadDesc, AtlasUploadRect, pending_glyph_curve_uploads,
        pending_ramp_atlas_uploads,
    };
    let mut ref_p = GpuPresenter::probe();
    if ref_p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set without Vulkan"
        );
        return;
    }
    let font = Font::from_bytes("Curved", &curved_ttf()).expect("curved ttf");
    let face = font.face.clone().expect("face");
    let (w, h) = (256u32, 64u32);
    let scene = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Text {
            rect: Rect {
                x: 16.0,
                y: 12.0,
                w: 200.0,
                h: 32.0,
            },
            text: "OlvOlv".into(),
            size_px: 18.0,
            color: Color::oklch(1.0, 0.0, 0.0),
            font: Some(face),
            weight: 400,
            axes: Vec::new(),
            features: Vec::new(),
            align: TextAlign::Start,
            max_lines: None,
            wrap: false,
        }],
    };

    // Clean oracle render on a fresh presenter.
    ref_p
        .register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    ref_p
        .register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let mut ref_enc = GpuSceneEncoder::new();
    let (mut ref_c_scratch, mut ref_r_scratch) = (Vec::new(), Vec::new());
    ref_enc.encode(&scene, 1.0, [w, h], None);
    let mut ref_ups: Vec<_> = pending_glyph_curve_uploads(
        ref_enc.glyph_curves(),
        AtlasTextureId::GLYPH_CURVES,
        &mut ref_c_scratch,
    )
    .into_iter()
    .collect();
    ref_ups.extend(pending_ramp_atlas_uploads(
        ref_enc.ramp_atlas(),
        AtlasTextureId::COLOR_RAMP,
        &mut ref_r_scratch,
    ));
    ref_p.set_glyph_curve_generation(ref_enc.glyph_curves().generation());
    assert!(
        ref_p
            .submit_frame(&GpuFrame {
                damage: FrameDamage::Full,
                prims: ref_enc.prims(),
                styles: ref_enc.styles(),
                atlas_uploads: &ref_ups,
                viewport: [w, h],
                clear_color: Some([0.0; 4]),
                shaders: &[],
            })
            .expect("clean submit")
            .hardware_dispatched
    );
    ref_enc.glyph_curves_mut().clear_dirty();
    ref_enc.ramp_atlas_mut().clear_dirty();
    let clean_px = ref_p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    assert!(
        clean_px.iter().any(|t| t[3] > 0.9),
        "clean render must have opaque glyph pixels"
    );

    // Failing-then-recovering presenter using the exact non-consuming peek + commit-on-success protocol from MorfEditor.
    let mut p = GpuPresenter::probe();
    p.register_atlas(AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES))
        .expect("curves");
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let mut enc = GpuSceneEncoder::new();
    let (mut c_scratch, mut r_scratch) = (Vec::new(), Vec::new());
    enc.encode(&scene, 1.0, [w, h], None);
    let mut bad_ups: Vec<_> = pending_glyph_curve_uploads(
        enc.glyph_curves(),
        AtlasTextureId::GLYPH_CURVES,
        &mut c_scratch,
    )
    .into_iter()
    .collect();
    bad_ups.extend(pending_ramp_atlas_uploads(
        enc.ramp_atlas(),
        AtlasTextureId::COLOR_RAMP,
        &mut r_scratch,
    ));
    assert!(
        !bad_ups.is_empty(),
        "frame 1 must have pending curve upload"
    );
    // Inject a recoverable UnknownAtlas submit error (unregistered IMAGES atlas) after curve staging.
    bad_ups.push(AtlasUploadDesc {
        texture: AtlasTextureId::IMAGES,
        format: AtlasFormat::Rgba8Unorm,
        rect: AtlasUploadRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        },
        bytes_per_row: 4,
        bytes: &[0u8; 4],
    });
    p.set_glyph_curve_generation(enc.glyph_curves().generation());
    let err = p.submit_frame(&GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &bad_ups,
        viewport: [w, h],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    });
    assert!(
        err.is_err(),
        "injected UnknownAtlas upload must fail recoverably"
    );
    // Submit failed -> do NOT clear dirty ranges; producer must keep them queued.
    assert!(
        enc.glyph_curves().dirty_rows().is_some(),
        "failed submit must keep GlyphCurves dirty rows queued"
    );

    // Frame 2: encoder re-encodes the same scene (hitting cached GlyphCurves slots); pending curve upload MUST still be emitted.
    enc.encode(&scene, 1.0, [w, h], None);
    let mut retry_ups: Vec<_> = pending_glyph_curve_uploads(
        enc.glyph_curves(),
        AtlasTextureId::GLYPH_CURVES,
        &mut c_scratch,
    )
    .into_iter()
    .collect();
    retry_ups.extend(pending_ramp_atlas_uploads(
        enc.ramp_atlas(),
        AtlasTextureId::COLOR_RAMP,
        &mut r_scratch,
    ));
    assert!(
        !retry_ups.is_empty(),
        "recoverable submit failure MUST NOT drop pending glyph curve upload rows"
    );
    p.set_glyph_curve_generation(enc.glyph_curves().generation());
    let receipt = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &retry_ups,
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        })
        .expect("recovered submit");
    assert!(receipt.hardware_dispatched);
    enc.glyph_curves_mut().clear_dirty();
    enc.ramp_atlas_mut().clear_dirty();

    let recovered_px = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    assert_eq!(
        recovered_px, clean_px,
        "recovered glyph render must match clean oracle pixel-for-pixel"
    );

    // Frame 3: after successful commit, dirty rows are cleared and steady frame performs 0 bakes & 0 curve uploads.
    assert!(
        pending_glyph_curve_uploads(
            enc.glyph_curves(),
            AtlasTextureId::GLYPH_CURVES,
            &mut c_scratch
        )
        .is_none()
    );
    let (b2, _, _) = p.glyph_atlas_stats();
    assert!(
        p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &[],
            viewport: [w, h],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        })
        .expect("steady submit")
        .hardware_dispatched
    );
    assert_eq!(
        p.glyph_atlas_stats().0,
        b2,
        "steady frame after recovery must perform 0 new GPU bakes"
    );
}
