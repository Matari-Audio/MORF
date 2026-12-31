use morf::raw::Focus as _;
use std::sync::Arc;

use morf::font::FontFace;
use morf::prelude::*;
use morf::raw::*;
use morf::symbols;
use morf::{PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer};

fn synth_ttf() -> Vec<u8> {
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&2u16.to_be_bytes());
    maxp[4..6].copy_from_slice(&2u16.to_be_bytes());
    for adv in [500u16, 600] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&20i16.to_be_bytes());
    }
    let (mut sub, mut cmap, mut g1) = (Vec::new(), Vec::new(), Vec::new());
    for v in [12u16, 0] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [28u32, 0, 1, 65, 122, 1] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    for v in [0u16, 1, 3, 10] {
        cmap.extend_from_slice(&v.to_be_bytes());
    }
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);
    for v in [1i16, 100, 0, 500, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    for v in [2u16, 0] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    g1.extend_from_slice(&[1, 1, 1]);
    for v in [100i16, 400, -200, 0, 0, 800] {
        g1.extend_from_slice(&v.to_be_bytes());
    }
    while g1.len() % 4 != 0 {
        g1.push(0);
    }
    let loca: Vec<u8> = [0u32, 0, g1.len() as u32]
        .into_iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();
    let mut tables = vec![
        (*b"cmap", cmap),
        (*b"glyf", g1),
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

#[test]
fn damage_rects_tight_on_single_meter_change() {
    let (mut r, mut pix) = (SoftwareRenderer::new(400, 200), Pixmap::new(400, 200));
    let bg = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 400.0,
            h: 200.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.1, 0.1, 0.1, 1.0])),
        stroke: None,
    };
    let label = PaintCmd::Text {
        rect: Rect {
            x: 20.0,
            y: 20.0,
            w: 120.0,
            h: 20.0,
        },
        text: "GAIN".into(),
        size_px: 14.0,
        color: Color::oklch(1.0, 0.0, 0.0),
        font: None,
        weight: 400,
        axes: vec![],
        features: vec![],
        align: TextAlign::Center,
        max_lines: None,
        wrap: false,
    };
    let meter = |w: f32| PaintCmd::Quad {
        rect: Rect {
            x: 300.0,
            y: 40.0,
            w,
            h: 16.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.0, 0.9, 0.3, 1.0])),
        stroke: None,
    };
    r.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![bg.clone(), label.clone(), meter(40.0)],
            node_count: 3,
            keyed: Vec::new(),
        },
        &mut pix,
    );
    assert_eq!(
        r.last_damage_rects(),
        &[Rect {
            x: 0.0,
            y: 0.0,
            w: 400.0,
            h: 200.0
        }]
    );
    r.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![bg, label, meter(80.0)],
            node_count: 3,
            keyed: Vec::new(),
        },
        &mut pix,
    );
    let dmg = r.last_damage_rects();
    assert_eq!(dmg.len(), 1);
    assert!(
        dmg[0].x >= 295.0 && dmg[0].w <= 90.0 && dmg[0].h <= 24.0,
        "expected tight meter damage, got {dmg:?}"
    );
    assert!(pix.pixel(370, 48)[1] > 100);
}

#[test]
fn secret_bullet_renders_centered_disc_and_clipped_long_text_is_fast() {
    let (mut r, mut pix) = (SoftwareRenderer::new(120, 40), Pixmap::new(120, 40));
    r.set_clear_color(Color::oklch(0.0, 0.0, 0.0));
    let cmd = PaintCmd::Text {
        rect: Rect {
            x: 10.0,
            y: 8.0,
            w: 100.0,
            h: 24.0,
        },
        text: "•••".into(),
        size_px: 16.0,
        color: Color::oklch(1.0, 0.0, 0.0),
        font: None,
        weight: 400,
        axes: vec![],
        features: vec![],
        align: TextAlign::Start,
        max_lines: None,
        wrap: false,
    };
    r.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![cmd],
            node_count: 1,
            keyed: Vec::new(),
        },
        &mut pix,
    );
    let pr = &pix;
    let lit = (10..20)
        .flat_map(|x| (8..24).map(move |y| pr.pixel(x, y)[0]))
        .filter(|&v| v > 200)
        .count();
    assert!(
        lit >= 16,
        "expected readable centered disc for U+2022, got {lit} lit pixels"
    );
    let (mut r2, mut pix2) = (SoftwareRenderer::new(240, 48), Pixmap::new(240, 48));
    r2.set_clear_color(Color::oklch(0.0, 0.0, 0.0));
    let clip_cmd = PaintCmd::PushClip(Rect {
        x: 20.0,
        y: 8.0,
        w: 120.0,
        h: 28.0,
    });
    let txt_cmd = PaintCmd::Text {
        rect: Rect {
            x: 20.0,
            y: 12.0,
            w: 20000.0,
            h: 20.0,
        },
        text: "abcdefghij".repeat(200).into(),
        size_px: 14.0,
        color: Color::oklch(1.0, 0.0, 0.0),
        font: None,
        weight: 400,
        axes: vec![],
        features: vec![],
        align: TextAlign::Start,
        max_lines: None,
        wrap: false,
    };
    r2.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![clip_cmd, txt_cmd, PaintCmd::PopClip],
            node_count: 3,
            keyed: Vec::new(),
        },
        &mut pix2,
    );
    assert_eq!(
        pix2.pixel(200, 18),
        pix2.pixel(0, 0),
        "2000-char text must be clipped outside clip rect"
    );
}

#[test]
fn wave16_glyph_cache_many_meters_and_static_prefix_cache() {
    let font = Arc::new(FontFace::from_bytes(&synth_ttf()).expect("synth font"));
    let (mut r, mut pix) = (SoftwareRenderer::new(800, 400), Pixmap::new(800, 400));
    let bg = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 800.0,
            h: 400.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.05, 0.05, 0.06, 1.0])),
        stroke: None,
    };
    let make_scene = |step: f32, txt: &str| {
        let mut cmds = vec![
            bg.clone(),
            PaintCmd::Text {
                rect: Rect {
                    x: 10.25,
                    y: 10.0,
                    w: 80.0,
                    h: 20.0,
                },
                text: txt.into(),
                size_px: 16.0,
                color: Color::oklch(1.0, 0.0, 0.0),
                font: Some(Arc::clone(&font)),
                weight: 400,
                axes: vec![],
                features: vec![],
                align: TextAlign::Start,
                max_lines: None,
                wrap: false,
            },
        ];
        for i in 0..10 {
            cmds.push(PaintCmd::Quad {
                rect: Rect {
                    x: 20.0 + i as f32 * 70.0,
                    y: 340.0,
                    w: 12.0,
                    h: 8.0 + step,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.0, 0.8, 0.2, 1.0])),
                stroke: None,
            });
        }
        ResolvedScene {
            groups: Vec::new(),
            keyed: Vec::new(),
            node_count: cmds.len(),
            commands: cmds,
        }
    };
    r.render_scene(&make_scene(4.0, "AAA"), &mut pix);
    assert!(
        !r.glyph_cache().is_empty(),
        "FontFace text must populate the glyph cache"
    );
    r.render_scene(&make_scene(12.0, "AAB"), &mut pix);
    let dmg_area: f32 = r.last_damage_rects().iter().map(|d| d.w * d.h).sum();
    assert!(
        dmg_area < 800.0 * 400.0 * 0.4,
        "10 simultaneous meters + live readout should stay partial, area={dmg_area}"
    );
    assert_eq!(
        r.static_prefix_len(),
        1,
        "static prefix cache should retain bg"
    );
    let (mut full, mut full_pix) = (SoftwareRenderer::new(800, 400), Pixmap::new(800, 400));
    full.render_scene(&make_scene(12.0, "AAB"), &mut full_pix);
    assert_eq!(
        pix.data(),
        full_pix.data(),
        "partial tile + static prefix must match full redraw bit-for-bit"
    );
}

#[test]
fn oversized_glyph_backdrop_blur_and_scale_edge_cases() {
    let font = Arc::new(FontFace::from_bytes(&synth_ttf()).expect("synth font"));
    let (mut r, mut pix) = (SoftwareRenderer::new(400, 400), Pixmap::new(400, 400));
    r.set_clear_color(Color::oklch(0.0, 0.0, 0.0));
    let big = PaintCmd::Text {
        rect: Rect {
            x: 10.0,
            y: 10.0,
            w: 380.0,
            h: 380.0,
        },
        text: "A".into(),
        size_px: 360.0,
        color: Color::oklch(1.0, 0.0, 0.0),
        font: Some(Arc::clone(&font)),
        weight: 400,
        axes: vec![],
        features: vec![],
        align: TextAlign::Start,
        max_lines: None,
        wrap: false,
    };
    r.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![big],
            node_count: 1,
            keyed: Vec::new(),
        },
        &mut pix,
    );
    let lit = pix
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0] > 128)
        .count();
    assert!(
        lit > 1000,
        "an oversized glyph must render pixels, got {lit}"
    );

    let (mut r2, mut pix2) = (SoftwareRenderer::new(300, 200), Pixmap::new(300, 200));
    let bg = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 300.0,
            h: 200.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.1, 0.1, 0.1, 1.0])),
        stroke: None,
    };
    let blur = PaintCmd::BackdropBlur {
        rect: Rect {
            x: 40.0,
            y: 40.0,
            w: 80.0,
            h: 80.0,
        },
        radius: [4.0; 4],
        blur_px: 8.0,
        tint: Color::oklch(0.5, 0.0, 0.0),
    };
    let dot = |w: f32| PaintCmd::Quad {
        rect: Rect {
            x: 50.0,
            y: 50.0,
            w,
            h: 16.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.0, 0.9, 0.2, 1.0])),
        stroke: None,
    };
    r2.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![bg.clone(), dot(16.0), blur.clone()],
            node_count: 3,
            keyed: Vec::new(),
        },
        &mut pix2,
    );
    let scene_b = ResolvedScene {
        groups: Vec::new(),
        commands: vec![bg.clone(), dot(28.0), blur],
        node_count: 3,
        keyed: Vec::new(),
    };
    r2.render_scene(&scene_b, &mut pix2);
    let dmg = r2.last_damage_rects();
    assert_eq!(
        dmg.len(),
        1,
        "expected single localized blur damage rect, got {dmg:?}"
    );
    assert!(
        dmg[0].x <= 40.0
            && dmg[0].y <= 40.0
            && dmg[0].x + dmg[0].w >= 120.0
            && dmg[0].y + dmg[0].h >= 120.0,
        "blur damage rect must cover the entire backdrop blur region: {dmg:?}"
    );
    assert!(
        dmg[0].w * dmg[0].h < 300.0 * 200.0,
        "localized backdrop blur edit should not bail out to full frame: {dmg:?}"
    );
    let (mut r2_fresh, mut pix2_fresh) = (SoftwareRenderer::new(300, 200), Pixmap::new(300, 200));
    r2_fresh.render_scene(&scene_b, &mut pix2_fresh);
    assert_eq!(
        pix2.data(),
        pix2_fresh.data(),
        "localized backdrop blur render must match fresh render bit-for-bit"
    );

    let (mut r3, mut pix3) = (SoftwareRenderer::new(200, 100), Pixmap::new(200, 100));
    r3.render_scene_scaled(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![bg.clone(), dot(16.0)],
            node_count: 2,
            keyed: Vec::new(),
        },
        1.0,
        &mut pix3,
    );
    r3.render_scene_scaled(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![bg, dot(24.0)],
            node_count: 2,
            keyed: Vec::new(),
        },
        1.0 + 5e-7,
        &mut pix3,
    );
    assert_eq!(
        r3.last_damage_rects(),
        &[Rect {
            x: 0.0,
            y: 0.0,
            w: 200.0,
            h: 100.0
        }]
    );
}

#[test]
fn symbol_table_and_lookup_work() {
    assert!(symbols::ALL.len() >= 120);
    assert_eq!(symbols::by_name("volume_up"), Some(symbols::VOLUME_UP));
    assert_eq!(symbols::by_name("GRAPHIC-EQ"), Some(symbols::GRAPHIC_EQ));
    assert_eq!(symbols::codepoint(0xE050), Some(symbols::VOLUME_UP));
    assert_eq!(symbols::codepoint(0xD800), None);
}

#[test]
fn layout_shrink_edge_guards_and_flex_wrap_equivalence() {
    use morf::dsl::{GridTrack, grid};

    // A growing field beside a fixed button takes exactly the rest of the row.
    let mut ui = Ui::new(Look::StudioDark);
    ui.begin_frame(Input::default(), Size::new(120.0, 40.0), 0.016);
    let ti = block(Len::Fit, 28.0).basis(0.0).grow(1.0).id("ti");
    let btn = block(28.0, 28.0).focusable().id("btn");
    let _ = ui.end_frame(row([ti, btn]).w(120.0).gap(4.0));
    assert!(
        (ui.rect("btn").unwrap().w - 28.0).abs() < 0.01
            && (ui.rect("ti").unwrap().w - 88.0).abs() < 0.01
    );

    // Non-finite grid tracks, baseline text, and infinite grow + reserve
    let mut ui2 = Ui::new(Look::StudioDark);
    let _ = ui2.frame(
        grid(
            2,
            [
                block(Len::Fit, 10.0).id("g0"),
                block(Len::Fit, 10.0).id("g1"),
            ],
        )
        .grid_tracks([GridTrack::Fr(f32::INFINITY), GridTrack::Fr(1.0)])
        .w(200.0),
        Some(Size::new(200.0, 40.0)),
        Input::default(),
        0.016,
    );
    for id in ["g0", "g1"] {
        let r = ui2.rect(id).unwrap();
        assert!(r.w.is_finite() && r.x.is_finite());
    }

    let _ = ui2.frame(
        row([
            text("a")
                .id("b0")
                .text_size(f32::NAN)
                .pad((0.0, f32::INFINITY)),
            text("b").id("b1"),
        ])
        .baseline()
        .w(200.0),
        Some(Size::new(200.0, 40.0)),
        Input::default(),
        0.016,
    );
    for id in ["b0", "b1"] {
        assert!(ui2.rect(id).unwrap().y.is_finite());
    }

    ui2.begin_frame(Input::default(), Size::new(400.0, 40.0), 0.016);
    let r_inf = block(Len::Fit, 28.0).grow(f32::INFINITY).id("inf");
    let r_res = text("a")
        .grow(1.0)
        .reserve("0000000000000000000000000")
        .id("res");
    let _ = ui2.end_frame(row([r_inf, r_res]).w(400.0));
    let reserved = ui2.rect("res").unwrap().w;
    assert!(
        ui2.rect("inf").unwrap().w.is_finite() && reserved > 0.0,
        "infinite grow stays finite and the reserve holds its width"
    );

    // Flex wrap, min/pct, pad/gap, and text wrap
    let tree = col([
        row([
            block(Len::Pct(25.0), 30.0).id("c0"),
            block(Len::Fill, 30.0).min_w(120.0).id("c1"),
            block(60.0, 30.0).fixed().id("c2"),
        ])
        .w(Len::Fill)
        .gap(10.0)
        .pad((8.0, 4.0)),
        row([
            block(80.0, 20.0).id("w0"),
            block(80.0, 20.0).id("w1"),
            block(80.0, 20.0).id("w2"),
        ])
        .w(180.0)
        .gap(10.0)
        .wrap(),
        text("alpha beta gamma delta epsilon zeta")
            .wrap_text()
            .w(80.0)
            .id("tw"),
    ])
    .w(400.0)
    .h(300.0)
    .pad(10.0)
    .gap(12.0);
    let _ = ui2.frame(tree, Some(Size::new(400.0, 300.0)), Input::default(), 0.016);
    let (c0, c1, c2) = (
        ui2.rect("c0").unwrap(),
        ui2.rect("c1").unwrap(),
        ui2.rect("c2").unwrap(),
    );
    assert!(
        (c0.w - 91.0).abs() < 0.05
            && (c2.w - 60.0).abs() < 0.05
            && (c1.w - 193.0).abs() < 0.05
            && (c1.x - (c0.x + c0.w + 10.0)).abs() < 0.05
    );
    let (w0, w1, w2) = (
        ui2.rect("w0").unwrap(),
        ui2.rect("w1").unwrap(),
        ui2.rect("w2").unwrap(),
    );
    assert!((w0.y - w1.y).abs() < 0.01 && w2.y > w0.y + 20.0);
    let tw = ui2.rect("tw").unwrap();
    assert!(tw.w <= 80.01 && tw.h >= 24.0);
}

#[test]
fn opaque_occlusion_culling_matches_unoccluded_render_bit_for_bit() {
    let bg_red = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 80.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.9, 0.1, 0.1, 1.0])),
        stroke: None,
    };
    let hidden_green = PaintCmd::Quad {
        rect: Rect {
            x: 10.0,
            y: 10.0,
            w: 40.0,
            h: 40.0,
        },
        radius: [4.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.1, 0.9, 0.1, 1.0])),
        stroke: None,
    };
    let cover_blue = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 80.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.1, 0.2, 0.85, 1.0])),
        stroke: None,
    };
    let top_dot = PaintCmd::Quad {
        rect: Rect {
            x: 50.0,
            y: 30.0,
            w: 20.0,
            h: 20.0,
        },
        radius: [4.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.95, 0.95, 0.2, 1.0])),
        stroke: None,
    };

    let (mut r_occ, mut pix_occ) = (SoftwareRenderer::new(120, 80), Pixmap::new(120, 80));
    r_occ.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![bg_red, hidden_green, cover_blue.clone(), top_dot.clone()],
            node_count: 4,
            keyed: Vec::new(),
        },
        &mut pix_occ,
    );

    let (mut r_ref, mut pix_ref) = (SoftwareRenderer::new(120, 80), Pixmap::new(120, 80));
    r_ref.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![cover_blue, top_dot],
            node_count: 2,
            keyed: Vec::new(),
        },
        &mut pix_ref,
    );
    assert_eq!(
        pix_occ.data(),
        pix_ref.data(),
        "occluded scene must match minimal cover scene bit-for-bit"
    );

    // Fractional edge quad must NOT falsely claim full cover (outer edge pixel must blend with clear_color)
    let frac_quad = PaintCmd::Quad {
        rect: Rect {
            x: 0.25,
            y: 0.0,
            w: 120.0,
            h: 80.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([1.0, 1.0, 1.0, 1.0])),
        stroke: None,
    };
    let (mut r_frac, mut pix_frac) = (SoftwareRenderer::new(120, 80), Pixmap::new(120, 80));
    r_frac.set_clear_color(Color::oklch(0.0, 0.0, 0.0));
    r_frac.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![frac_quad],
            node_count: 1,
            keyed: Vec::new(),
        },
        &mut pix_frac,
    );
    assert!(
        pix_frac.pixel(0, 40)[0] < 245,
        "fractional x=0.25 edge must preserve AA blend with clear color"
    );
}

/// Option discriminants feed the scene hash: `None` and `Some(_)` must never collide (moved from the unit tests).
#[test]
fn scene_hash_separates_option_discriminants() {
    let hash = |cmd: PaintCmd| {
        let (mut r, mut px) = (SoftwareRenderer::new(32, 32), Pixmap::new(32, 32));
        r.render_scene(
            &ResolvedScene {
                groups: Vec::new(),
                commands: vec![cmd],
                node_count: 1,
                keyed: Vec::new(),
            },
            &mut px,
        );
        r.last_scene_hash()
    };
    let txt = |ml: Option<usize>| PaintCmd::Text {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 30.0,
            h: 20.0,
        },
        text: "X".into(),
        size_px: 12.0,
        color: Color::oklch(1.0, 0.0, 0.0),
        font: None,
        weight: 400,
        axes: vec![],
        features: vec![],
        align: TextAlign::Start,
        max_lines: ml,
        wrap: false,
    };
    assert_ne!(hash(txt(None)), hash(txt(Some(usize::MAX))));
    let quad = |stroke| PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: None,
        stroke,
    };
    assert_ne!(
        hash(quad(None)),
        hash(quad(Some(morf::Border::solid([0.0; 4], 0.0))))
    );
    assert_ne!(
        hash(quad(Some(
            morf::Border::solid([1.0; 4], 2.0).align(morf::BorderAlign::Inside)
        ))),
        hash(quad(Some(
            morf::Border::solid([1.0; 4], 2.0).align(morf::BorderAlign::Outside)
        )))
    );
}

/// `prepare_scaled` (the damage-only pass of GPU frames) reports damage covering every pixel the scene change
/// alters, and a CPU render after it repaints in full. Oracle: a fresh renderer painting the final scene.
#[test]
fn prepare_reports_covering_damage_and_next_render_is_full() {
    let (w, h) = (384u32, 256u32);
    let quad = |x: f32, l: f32| PaintCmd::Quad {
        rect: Rect {
            x,
            y: 8.0,
            w: 24.0,
            h: 20.0,
        },
        radius: [4.0; 4],
        squircle_n: 2.0,
        fill: Some(morf::geometry::vector::Paint::Solid(
            Color::oklch(l, 0.1, 30.0).to_linear_rgba().to_array(),
        )),
        stroke: None,
    };
    let bg = PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: w as f32,
            h: h as f32,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(morf::geometry::vector::Paint::Solid([
            0.05, 0.05, 0.06, 1.0,
        ])),
        stroke: None,
    };
    let scene = |cmds: Vec<PaintCmd>| ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: cmds.len(),
        commands: cmds,
    };
    let (a, b, c) = (
        scene(vec![bg.clone(), quad(8.0, 0.8), quad(60.0, 0.5)]),
        scene(vec![bg.clone(), quad(8.0, 0.8), quad(64.0, 0.6)]),
        scene(vec![bg, quad(30.0, 0.3), quad(64.0, 0.6)]),
    );
    let paint = |s: &ResolvedScene| {
        let (mut r, mut px) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
        r.render_scene(s, &mut px);
        px
    };
    let (pa, pb) = (paint(&a), paint(&b));
    let (mut r, mut px) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
    r.render_scene(&a, &mut px);
    r.prepare_scaled(&b, 1.0, w, h);
    assert_eq!(px, pa, "prepare must not touch pixels");
    let dmg = r.last_damage_rects().to_vec();
    let full = dmg.len() == 1 && dmg[0].w >= w as f32 && dmg[0].h >= h as f32;
    assert!(!full, "a moved quad is partial damage, got {dmg:?}");
    for y in 0..h {
        for x in 0..w {
            if pa.pixel(x, y) != pb.pixel(x, y) {
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                assert!(
                    dmg.iter()
                        .any(|d| cx >= d.x && cx <= d.x + d.w && cy >= d.y && cy <= d.y + d.h),
                    "changed pixel ({x}, {y}) outside damage {dmg:?}"
                );
            }
        }
    }
    r.prepare_scaled(&b, 1.0, w, h);
    assert!(
        r.last_damage_rects().is_empty(),
        "an unchanged scene has no damage"
    );
    r.render_scene(&c, &mut px);
    assert_eq!(
        px,
        paint(&c),
        "the render after a prepare must repaint everything, not just the c-vs-b damage"
    );
}

/// A ring image after pushes draws exactly what a fresh image holding the scrolled texels draws: columns shift
/// left with the newest at the right, rows shift up with the newest at the bottom. Damage follows each push.
#[test]
fn image_ring_pushes_draw_as_the_scrolled_image() {
    use morf::{Image, ImageFormat, Rect};
    let (w, h) = (5usize, 3usize);
    let base: Vec<u8> = (0..w * h).map(|i| (i * 53 % 251) as u8).collect();
    let draw = |img: &Image, r: &mut SoftwareRenderer| {
        let mut px = Pixmap::new(60, 36);
        r.render_scene_scaled(
            &ResolvedScene {
                groups: Vec::new(),
                keyed: Vec::new(),
                node_count: 1,
                commands: vec![PaintCmd::Image {
                    rect: Rect {
                        x: 2.0,
                        y: 3.0,
                        w: 50.0,
                        h: 30.0,
                    },
                    image: img.clone(),
                    style: morf::ImageStyle::default(),
                }],
            },
            1.0,
            &mut px,
        );
        px
    };
    let ring = Image::blank(w as u32, h as u32, ImageFormat::R8);
    ring.write([0, 0, w as u32, h as u32], &base);
    let mut live = SoftwareRenderer::new(60, 36);
    let mut prev = draw(&ring, &mut live);
    let mut want = base.clone();
    for k in 0..7u8 {
        let col: Vec<u8> = (0..h as u8).map(|y| 200 - k * 9 - y).collect();
        ring.push_column(&col);
        for y in 0..h {
            want[y * w..(y + 1) * w].rotate_left(1);
            want[y * w + w - 1] = col[y];
        }
        let fresh = Image::blank(w as u32, h as u32, ImageFormat::R8);
        fresh.write([0, 0, w as u32, h as u32], &want);
        let got = draw(&ring, &mut live);
        assert_eq!(
            got,
            draw(&fresh, &mut SoftwareRenderer::new(60, 36)),
            "push {k}"
        );
        assert_ne!(got, prev, "push {k} repaints");
        assert!(
            !live.last_damage_rects().is_empty(),
            "push {k} damages the image"
        );
        prev = got;
    }
    let row: Vec<u8> = (0..w as u8).map(|x| 17 + x * 31).collect();
    ring.push_row(&row);
    want.rotate_left(w);
    want[(h - 1) * w..].copy_from_slice(&row);
    let fresh = Image::blank(w as u32, h as u32, ImageFormat::R8);
    fresh.write([0, 0, w as u32, h as u32], &want);
    assert_eq!(
        draw(&ring, &mut live),
        draw(&fresh, &mut SoftwareRenderer::new(60, 36)),
        "push_row"
    );
    // Both origins now off zero: a column still lands top-first in display order.
    let col = [9u8, 99, 199];
    ring.push_column(&col);
    for y in 0..h {
        want[y * w..(y + 1) * w].rotate_left(1);
        want[y * w + w - 1] = col[y];
    }
    fresh.write([0, 0, w as u32, h as u32], &want);
    assert_eq!(
        draw(&ring, &mut live),
        draw(&fresh, &mut SoftwareRenderer::new(60, 36)),
        "push_column after push_row"
    );
}

/// Hosts present only `damage_px`: every px that changed between two frames must lie inside it, including at
/// fractional quad edges (oracle: the pixmaps themselves).
#[test]
fn damage_px_covers_every_changed_pixel_at_fractional_edges() {
    let (w, h) = (160u32, 90u32);
    let (mut r, mut pix) = (SoftwareRenderer::new(w, h), Pixmap::new(w, h));
    let quad = |x: f32, y: f32, qw: f32| PaintCmd::Quad {
        rect: Rect {
            x,
            y,
            w: qw,
            h: 7.5,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.9, 0.5, 0.1, 1.0])),
        stroke: None,
    };
    let frames = [
        quad(10.5, 3.25, 2.0),
        quad(31.25, 40.75, 5.5),
        quad(57.75, 12.5, 0.75),
        quad(150.6, 80.6, 9.0),
    ];
    r.render_scene(
        &ResolvedScene {
            groups: Vec::new(),
            commands: vec![frames[0].clone()],
            node_count: 1,
            keyed: Vec::new(),
        },
        &mut pix,
    );
    for q in &frames[1..] {
        let before = pix.clone();
        r.render_scene(
            &ResolvedScene {
                groups: Vec::new(),
                commands: vec![q.clone()],
                node_count: 1,
                keyed: Vec::new(),
            },
            &mut pix,
        );
        let rects: Vec<[u32; 4]> = r.damage_px(w, h).collect();
        let mut changed = 0;
        for (y, x) in (0..h).flat_map(|y| (0..w).map(move |x| (y, x))) {
            if before.pixel(x, y) == pix.pixel(x, y) {
                continue;
            }
            changed += 1;
            assert!(
                rects
                    .iter()
                    .any(|&[rx, ry, rw, rh]| x >= rx && x < rx + rw && y >= ry && y < ry + rh),
                "px ({x}, {y}) changed outside {rects:?}"
            );
        }
        assert!(changed > 0, "the frame changed pixels");
        assert!(
            rects
                .iter()
                .all(|&[rx, ry, rw, rh]| rw > 0 && rh > 0 && rx + rw <= w && ry + rh <= h),
            "rects stay in the pixmap: {rects:?}"
        );
    }
}

/// A resize keeps the damage diff: a window background and a stretched rounded, stroked panel that only
/// change size damage their moved edges and corners, never the whole frame. Oracle: full renders of both
/// frames; every px that differs, or that the resize exposed, lies in the damage.
#[test]
fn resize_damages_only_what_the_resized_quads_change() {
    let solid = |c: [f32; 4]| Some(Paint::Solid(c));
    let scene = |w: f32, h: f32, bg: bool| ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 4,
        commands: [
            bg.then_some(PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w,
                    h,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: solid([0.05, 0.06, 0.08, 1.0]),
                stroke: None,
            }),
            Some(PaintCmd::Quad {
                rect: Rect {
                    x: 10.5,
                    y: 10.25,
                    w: w - 20.75,
                    h: 90.0,
                },
                radius: [12.0; 4],
                squircle_n: 2.0,
                fill: solid([0.2, 0.25, 0.3, 1.0]),
                stroke: Some(morf::geometry::Border::solid(
                    Color::oklch(0.7, 0.1, 200.0).to_linear_rgba().to_array(),
                    1.5,
                )),
            }),
            Some(PaintCmd::Quad {
                rect: Rect {
                    x: 20.0,
                    y: 110.0,
                    w: 40.0,
                    h: 30.0,
                },
                radius: [4.0; 4],
                squircle_n: 2.0,
                fill: solid([0.8, 0.4, 0.1, 1.0]),
                stroke: None,
            }),
            Some(PaintCmd::Quad {
                rect: Rect {
                    x: 300.5,
                    y: h - 30.25,
                    w: 40.0,
                    h: 20.0,
                },
                radius: [3.0; 4],
                squircle_n: 2.0,
                fill: solid([0.1, 0.7, 0.3, 1.0]),
                stroke: None,
            }),
        ]
        .into_iter()
        .flatten()
        .collect(),
    };
    let sizes = [
        [(640u32, 400u32), (800, 480)],
        [(800, 480), (600, 440)],
        [(600, 440), (600, 520)],
    ];
    for ([(w0, h0), (w1, h1)], bg) in sizes.into_iter().flat_map(|s| [(s, true), (s, false)]) {
        let full = |w: u32, h: u32| {
            let mut p = Pixmap::new(w, h);
            SoftwareRenderer::new(w, h).render_scene(&scene(w as f32, h as f32, bg), &mut p);
            p
        };
        let mut r = SoftwareRenderer::new(w0, h0);
        r.prepare_scaled(&scene(w0 as f32, h0 as f32, bg), 1.0, w0, h0);
        r.resize(w1, h1);
        r.prepare_scaled(&scene(w1 as f32, h1 as f32, bg), 1.0, w1, h1);
        let rects: Vec<[u32; 4]> = r.damage_px(w1, h1).collect();
        let inside = |x: u32, y: u32| {
            rects
                .iter()
                .any(|&[rx, ry, rw, rh]| x >= rx && x < rx + rw && y >= ry && y < ry + rh)
        };
        let (old, new) = (full(w0, h0), full(w1, h1));
        for (y, x) in (0..h1).flat_map(|y| (0..w1).map(move |x| (y, x))) {
            let changed = x >= w0 || y >= h0 || old.pixel(x, y) != new.pixel(x, y);
            assert!(
                !changed || inside(x, y),
                "{w0}x{h0} -> {w1}x{h1} (background {bg}): px ({x}, {y}) changed outside {rects:?}"
            );
        }
        let area: u64 = rects
            .iter()
            .map(|r| u64::from(r[2]) * u64::from(r[3]))
            .sum();
        assert!(
            area < u64::from(w1) * u64::from(h1),
            "{w0}x{h0} -> {w1}x{h1}: the whole frame was damaged: {rects:?}"
        );
        assert!(
            !inside(40, 125),
            "{w0}x{h0} -> {w1}x{h1}: the card that stayed put was damaged: {rects:?}"
        );
    }
}

/// Nested `Grid`s with `Px`, `Auto`, and `Fr` tracks reuse `LayoutCache` scratch across resizes and must match
/// both an independent analytic track-sizing oracle and a fresh `Ui` on every viewport size.
#[test]
fn nested_grid_scratch_reuse_matches_fresh_and_analytic_oracles() {
    use morf::{GridTrack, Id, Input, Size, Ui, prelude::*};
    // Outer 4-col grid: pad 8, gap 6, tracks [Px(48), Auto, Fr(1), Fr(2)].
    // Col 0 holds inner 2-col grids (Auto, Fr(1)), col 1 holds fixed-width blocks (Auto max = 56), cols 2/3 split remainder 1:2.
    let build = |tick: usize| -> El {
        let cell = |i: usize| -> El {
            let col_idx = i % 4;
            if col_idx == 0 {
                let h1 = 16.0 + ((i + tick) % 3) as f32 * 5.0;
                grid(
                    2,
                    [
                        block(18.0, 12.0)
                            .id(format!("in_{i}_0"))
                            .fill(Color::oklch(0.5, 0.1, 200.0)),
                        El::empty()
                            .h(h1)
                            .id(format!("in_{i}_1"))
                            .fill(Color::oklch(0.6, 0.1, 120.0)),
                        block(18.0, 10.0)
                            .id(format!("in_{i}_2"))
                            .fill(Color::oklch(0.4, 0.1, 40.0)),
                    ],
                )
                .grid_tracks([GridTrack::Auto, GridTrack::Fr(1.0)])
                .gap(2.0)
                .pad(2.0)
                .id(format!("sub_{i}"))
            } else if col_idx == 1 {
                let w = if i == 5 { 56.0 } else { 36.0 };
                block(w, 18.0 + (i / 4) as f32 * 4.0)
                    .id(format!("leaf_{i}"))
                    .fill(Color::oklch(0.3, 0.05, 260.0))
            } else {
                block(20.0, 14.0 + ((i + tick) % 4) as f32 * 3.0)
                    .id(format!("leaf_{i}"))
                    .fill(Color::oklch(0.35, 0.05, 260.0))
            }
        };
        grid(4, (0..12).map(cell))
            .grid_tracks([
                GridTrack::Px(48.0),
                GridTrack::Auto,
                GridTrack::Fr(1.0),
                GridTrack::Fr(2.0),
            ])
            .gap(6.0)
            .pad(8.0)
            .fill(Color::oklch(0.15, 0.01, 260.0))
    };
    let ids: Vec<Id> = (0..12)
        .flat_map(|i| {
            if i % 4 == 0 {
                vec![
                    Id::of(&format!("sub_{i}")),
                    Id::of(&format!("in_{i}_0")),
                    Id::of(&format!("in_{i}_1")),
                    Id::of(&format!("in_{i}_2")),
                ]
            } else {
                vec![Id::of(&format!("leaf_{i}"))]
            }
        })
        .collect();

    let mut reused = Ui::default();
    for (step, &(w, h)) in [
        (320.0, 240.0),
        (500.0, 300.0),
        (260.0, 420.0),
        (640.0, 280.0),
        (410.0, 220.0),
        (500.0, 300.0),
    ]
    .iter()
    .enumerate()
    {
        let vp = Size::new(w, h);
        reused
            .frame(build(step), Some(vp), Input::default(), 1.0 / 60.0)
            .expect("reused");
        let mut fresh = Ui::default();
        fresh
            .frame(build(step), Some(vp), Input::default(), 1.0 / 60.0)
            .expect("fresh");
        for &id in &ids {
            assert_eq!(
                reused.rect(id),
                fresh.rect(id),
                "step {step} ({w}x{h}) rect mismatch for {id:?}"
            );
        }
        // Independent analytic oracle for outer column x coordinates and widths:
        let inner_w = w - 16.0;
        let rem = (inner_w - 48.0 - 56.0 - 18.0).max(0.0);
        let cw = [48.0, 56.0, rem / 3.0, rem * (2.0 / 3.0)];
        let cx = [
            8.0,
            8.0 + cw[0] + 6.0,
            8.0 + cw[0] + 6.0 + cw[1] + 6.0,
            8.0 + cw[0] + 6.0 + cw[1] + 6.0 + cw[2] + 6.0,
        ];
        for row in 0..3 {
            let r0 = reused
                .rect(Id::of(&format!("sub_{}", row * 4)))
                .expect("sub");
            assert!(
                (r0.x - cx[0]).abs() < 1e-3 && (r0.w - cw[0]).abs() < 1e-3,
                "row {row} col 0: {r0:?}"
            );
            // Inner 2-col grid inside 48 px cell (pad 2 -> inner 44, gap 2, Auto 18 -> Fr(1) = 24):
            let in1 = reused
                .rect(Id::of(&format!("in_{}_1", row * 4)))
                .expect("in1");
            assert!(
                (in1.x - (cx[0] + 2.0 + 18.0 + 2.0)).abs() < 1e-3 && (in1.w - 24.0).abs() < 1e-3,
                "row {row} inner col 1: {in1:?}"
            );
            for (c, &expected_x) in cx.iter().enumerate().skip(1) {
                let r = reused
                    .rect(Id::of(&format!("leaf_{}", row * 4 + c)))
                    .expect("leaf");
                assert!(
                    (r.x - expected_x).abs() < 1e-3,
                    "row {row} col {c}: {r:?} vs x={expected_x}"
                );
                assert!(
                    (r.y - r0.y).abs() < 1e-3,
                    "row {row} col {c} y mismatch: {r:?} vs {}",
                    r0.y
                );
            }
        }
    }
}

#[test]
fn compat_layout_reserve_all_line_gap_fit_stack_rotation_and_spring() {
    // 1. reserve_all reserves at least the widest sample string.
    let mut ui = Ui::default();
    let t_narrow = text("1")
        .id("narrow")
        .reserve_all(vec!["-88.8 dB".into(), "100%".into()]);
    let t_wide = text("-88.8 dB").id("wide");
    ui.frame(
        row([t_narrow, t_wide]),
        Some(Size::new(300.0, 60.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    let rn = ui.rect(Id::of("narrow")).expect("narrow");
    let rw = ui.rect(Id::of("wide")).expect("wide");
    assert!(
        rn.w + 0.5 >= rw.w,
        "reserve_all width {} must be >= widest sample {}",
        rn.w,
        rw.w
    );

    // 2. line_gap controls vertical row spacing independently of horizontal gap in wrapped Row and Grid.
    let wrapped = row([
        block(60.0, 10.0).id("w0"),
        block(60.0, 10.0).id("w1"),
        block(60.0, 10.0).id("w2"),
    ])
    .w(130.0)
    .gap(4.0)
    .line_gap(18.0)
    .wrap();
    ui.frame(
        wrapped,
        Some(Size::new(200.0, 100.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    let rw0 = ui.rect(Id::of("w0")).expect("w0");
    let rw2 = ui.rect(Id::of("w2")).expect("w2");
    assert!(
        (rw2.y - (rw0.y + rw0.h + 18.0)).abs() < 0.5,
        "wrapped line_gap mismatch: w0={rw0:?} w2={rw2:?}"
    );

    // 3. Fit-width Stack with a .full() background child sizes to its intrinsic sibling, not viewport width.
    let rail = stack([block(0.0, 0.0).full(), block(26.0, 80.0)]).id("rail");
    ui.frame(
        row([rail]),
        Some(Size::new(500.0, 100.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    let rr = ui.rect(Id::of("rail")).expect("rail");
    assert!(
        (rr.w - 26.0).abs() < 0.5,
        "Fit Stack with full() child must size to 26px sibling, got {}",
        rr.w
    );

    // 4. rotation emits rotated geometry whose pixels land at the rotated footprint.
    let mut ui_rot = Ui::default();
    let bar = block(40.0, 8.0)
        .fill(Color::from_rgba8(240, 40, 80, 255))
        .rotation(std::f32::consts::FRAC_PI_2);
    let scene_root = stack([bar.center()])
        .w(60.0)
        .h(60.0)
        .fill(Color::from_rgba8(10, 10, 10, 255))
        .radius(0.0);
    ui_rot
        .frame(
            scene_root,
            Some(Size::new(60.0, 60.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("frame");
    let mut r = SoftwareRenderer::new(60, 60);
    let mut pm = Pixmap::new(60, 60);
    r.render_scene(ui_rot.scene(), &mut pm);
    let px = |x: u32, y: u32| pm.pixel(x, y)[0];
    // After 90 deg rotation, a 40x8 horizontal bar centered at (30, 30) becomes 8x40 vertical:
    // (30, 14) is red (inside vertical bar), while (14, 30) is dark background (outside).
    assert!(
        px(30, 14) > 200,
        "rotated bar should cover (30,14), got {}",
        px(30, 14)
    );
    assert!(
        px(14, 30) < 30,
        "rotated bar should NOT cover unrotated (14,30), got {}",
        px(14, 30)
    );

    // 5. animate_layout_spring interpolates a jump across frames and converges.
    let mut ui_sp = Ui::default();
    let build = |pad_l: f32| {
        row([block(20.0, 20.0)
            .id("mover")
            .animate_layout_spring(0.18, 0.95)])
        .pad(Padding([0.0, 0.0, 0.0, pad_l]))
    };
    ui_sp
        .frame(
            build(0.0),
            Some(Size::new(300.0, 60.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("f0");
    assert!((ui_sp.rect(Id::of("mover")).unwrap().x - 0.0).abs() < 0.5);
    ui_sp
        .frame(
            build(100.0),
            Some(Size::new(300.0, 60.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("f1");
    let mid_x = ui_sp.rect(Id::of("mover")).unwrap().x;
    assert!(
        mid_x > 0.5 && mid_x < 99.0,
        "spring should produce intermediate x, got {mid_x}"
    );
    for _ in 0..90 {
        ui_sp
            .frame(
                build(100.0),
                Some(Size::new(300.0, 60.0)),
                Input::default(),
                1.0 / 60.0,
            )
            .expect("settle");
    }
    let final_x = ui_sp.rect(Id::of("mover")).unwrap().x;
    assert!(
        (final_x - 100.0).abs() < 0.5,
        "spring should converge to 100, got {final_x}"
    );
}

fn build_overshoot_ttf() -> Vec<u8> {
    fn glyf(contours: &[&[(i16, i16, bool)]]) -> Vec<u8> {
        let pts: Vec<(i16, i16, bool)> = contours.iter().flat_map(|c| c.iter().copied()).collect();
        let (x0, y0) = (
            pts.iter().map(|p| p.0).min().unwrap_or(0),
            pts.iter().map(|p| p.1).min().unwrap_or(0),
        );
        let (x1, y1) = (
            pts.iter().map(|p| p.0).max().unwrap_or(0),
            pts.iter().map(|p| p.1).max().unwrap_or(0),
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
    // 'H': cap-height 700; 'A': overshooting accent reaching y = 1080 > ascent (984).
    let h = glyf(&[&[
        (80, 0, true),
        (190, 0, true),
        (190, 300, true),
        (450, 300, true),
        (450, 0, true),
        (560, 0, true),
        (560, 700, true),
        (450, 700, true),
        (450, 400, true),
        (190, 400, true),
        (190, 700, true),
        (80, 700, true),
    ]]);
    let accent = glyf(&[
        &[
            (100, 0, true),
            (500, 0, true),
            (500, 700, true),
            (100, 700, true),
        ],
        &[
            (200, 960, true),
            (400, 960, true),
            (400, 1080, true),
            (200, 1080, true),
        ],
    ]);
    let glyphs = [Vec::new(), h, accent];
    let (advances, n) = ([500u16, 640, 640], 3u16);
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[38..40].copy_from_slice(&(-274i16).to_be_bytes());
    head[42..44].copy_from_slice(&1081i16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&984i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-292i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&n.to_be_bytes());
    maxp[4..6].copy_from_slice(&n.to_be_bytes());
    for adv in advances {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&0i16.to_be_bytes());
    }
    let groups = [(u32::from(b'H'), 1u32), (u32::from(b'A'), 2u32)];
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
        loca.push(loca.last().copied().unwrap_or(0) + g.len() as u32);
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

#[test]
fn draw_text_matches_paint_cmd_text_and_invalidates_damage_bounds() {
    let font = Font::from_bytes("Overshoot", &build_overshoot_ttf()).expect("parse ttf");
    let face = font.face.clone().expect("face");
    let ink = Color::oklch(0.95, 0.0, 0.0);
    let ink_lin = ink.to_linear_rgba().to_array();
    let rect = Rect {
        x: 16.0,
        y: 20.0,
        w: 140.0,
        h: 24.0,
    };

    // 1. Box-anchored Draw::Text must match PaintCmd::Text bit-for-bit on CPU at fractional DPI (1.25x).
    let scene_cmd = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Text {
            rect,
            text: "HAHA".into(),
            size_px: 11.0,
            color: ink,
            font: Some(face.clone()),
            weight: 400,
            axes: Vec::new(),
            features: Vec::new(),
            align: TextAlign::Center,
            max_lines: None,
            wrap: false,
        }],
    };
    let scene_draw = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Draw(Draw::text_styled(
            morf::DrawText::in_rect(
                morf_geometry::Rect::new(rect.x, rect.y, rect.w, rect.h),
                "HAHA",
                11.0,
                ink_lin,
            )
            .font(morf::draw_font(&face))
            .align(morf::DrawTextAlign::Center),
        ))],
    };
    let (w, h) = (240u32, 80u32);
    let (mut r1, mut r2) = (SoftwareRenderer::new(w, h), SoftwareRenderer::new(w, h));
    let (mut p1, mut p2) = (Pixmap::new(w, h), Pixmap::new(w, h));
    r1.render_scene_scaled(&scene_cmd, 1.25, &mut p1);
    r2.render_scene_scaled(&scene_draw, 1.25, &mut p2);
    assert_eq!(
        p1.data(),
        p2.data(),
        "Draw::Text must render bit-for-bit identically to PaintCmd::Text"
    );
    assert!(
        p1.data().as_chunks::<4>().0.iter().any(|px| px[3] > 200),
        "Draw::Text must render visible crisp glyphs"
    );

    // 2. Partial damage invalidation when Draw::Text changes text (zero stale pixels vs full oracle).
    let scene_draw_short = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Draw(Draw::text_styled(
            morf::DrawText::in_rect(
                morf_geometry::Rect::new(rect.x, rect.y, rect.w, rect.h),
                "H",
                11.0,
                ink_lin,
            )
            .font(morf::draw_font(&face))
            .align(morf::DrawTextAlign::Start),
        ))],
    };
    let mut r_full = SoftwareRenderer::new(w, h);
    let mut p_full = Pixmap::new(w, h);
    r2.render_scene_scaled(&scene_draw_short, 1.25, &mut p2);
    r_full.render_scene_scaled(&scene_draw_short, 1.25, &mut p_full);
    assert_eq!(
        p2.data(),
        p_full.data(),
        "partial-damage Draw::Text update must leave zero stale pixels"
    );

    // 3. Head yMax overshoot above typographic ascent must still be covered by partial-damage bounds
    //    (leaving zero stale pixels when erased) WITHOUT inflating typographic line height.
    let measured = font.measure("A", 14.0, &[]);
    let expected_typographic_h = ((984.0f32 - (-292.0)) * (14.0 / 1000.0)).max(14.0);
    assert!(
        (measured.h - expected_typographic_h).abs() < 1e-4,
        "measure() must stay typographic ({expected_typographic_h}), not head.yMax inflated ({})",
        measured.h
    );
    let tight_rect = Rect {
        x: 12.0,
        y: 12.0,
        w: 60.0,
        h: measured.h,
    };
    let overshoot_scene = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Text {
            rect: tight_rect,
            text: "A".into(),
            size_px: 14.0,
            color: ink,
            font: Some(face.clone()),
            weight: 400,
            axes: Vec::new(),
            features: Vec::new(),
            align: TextAlign::Start,
            max_lines: Some(1),
            wrap: false,
        }],
    };
    let cleared_scene = ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: 0,
        commands: Vec::new(),
    };
    let (mut r_part, mut r_full) = (
        SoftwareRenderer::new(120, 60),
        SoftwareRenderer::new(120, 60),
    );
    let (mut p_part, mut p_full) = (Pixmap::new(120, 60), Pixmap::new(120, 60));
    r_part.render_scene_scaled(&overshoot_scene, 1.25, &mut p_part);
    r_part.render_scene_scaled(&cleared_scene, 1.25, &mut p_part);
    r_full.render_scene_scaled(&cleared_scene, 1.25, &mut p_full);
    assert_eq!(
        p_part.data(),
        p_full.data(),
        "partial-damage erase must clear head.yMax top overshoot above rect.y"
    );

    // 4. Zero-alloc DrawText::ink_bounds_scaled matches Draw::transform().bounds(), and
    //    Draw::rotate_around translates attached clip alongside rect.
    let spec = morf::DrawText::in_rect(
        morf_geometry::Rect::new(20.0, 16.0, 80.0, 20.0),
        "HA",
        14.0,
        [1.0; 4],
    )
    .font(morf::draw_font(&face))
    .clip(morf_geometry::Rect::new(18.0, 10.0, 90.0, 32.0));
    let expected_scaled = Draw::Text(Box::new(spec.clone()))
        .transform(1.25, 1.25, 0.0, 0.0)
        .bounds();
    assert_eq!(spec.ink_bounds_scaled(1.25), expected_scaled);
    let Draw::Text(rot) =
        Draw::Text(Box::new(spec.clone())).rotate_around(0.0, 0.0, std::f32::consts::FRAC_PI_2)
    else {
        unreachable!();
    };
    let dx = rot.rect.x - spec.rect.x;
    let dy = rot.rect.y - spec.rect.y;
    let orig_clip = spec.clip.expect("orig clip");
    let rot_clip = rot.clip.expect("rotated clip");
    assert!((rot_clip.x - (orig_clip.x + dx)).abs() < 1e-4);
    assert!((rot_clip.y - (orig_clip.y + dy)).abs() < 1e-4);

    // 5. Tiny 4px faceless Draw::Text bounds must clamp to 6px (matching 5x7 rasterizer) with zero stale pixels on erase.
    let tiny_fb = morf::DrawText::new(
        morf_geometry::Point::new(10.0, 10.0),
        "01234567890123456789",
        4.0,
        [1.0; 4],
    );
    let fb_b = tiny_fb.ink_bounds().expect("faceless bounds");
    assert!(
        fb_b.x + fb_b.w >= 10.0 + 20.0 * 6.0 * 0.56,
        "4px faceless DrawText bounds ({fb_b:?}) must cover 6px rasterized width"
    );
}

#[test]
fn single_row_grid_stretches_growing_pane_and_clamps_tall_scrollable_pane() {
    use morf::{GridTrack, Input, Size, Ui, prelude::*};

    // 1. Short content inside a tall 1-row grid stretches to fill the grid height (no empty void).
    let mut ui = Ui::default();
    let short = col([grid(
        2,
        [
            col([block(100.0, 28.0)]).w(100.0).fixed().id("rail"),
            col([block(80.0, 60.0)]).min_h(0.0).grow(1.0).id("pane"),
        ],
    )
    .grid_tracks([GridTrack::Px(100.0), GridTrack::Fr(1.0)])
    .align(Align::Stretch)
    .min_h(0.0)
    .grow(1.0)])
    .full();
    ui.frame(
        short,
        Some(Size::new(500.0, 420.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("short frame");
    let pane = ui.rect("pane").expect("pane rect");
    assert!(
        (pane.h - 420.0).abs() < 0.5,
        "1-row grid growing pane must stretch to full inner_h (420), got {pane:?}"
    );

    // 2. Tall scrollable content inside a 1-row grid clamps to inner_h so footer stays visible.
    let mut ui2 = Ui::default();
    let tall = col([grid(
        2,
        [
            col([block(100.0, 28.0)]).w(100.0).fixed(),
            col([
                col((0..30).map(|_| block(80.0, 30.0)))
                    .scroll()
                    .id("body")
                    .min_h(0.0)
                    .grow(1.0),
                block(80.0, 24.0).id("footer"),
            ])
            .min_h(0.0)
            .grow(1.0)
            .id("pane_tall"),
        ],
    )
    .grid_tracks([GridTrack::Px(100.0), GridTrack::Fr(1.0)])
    .align(Align::Stretch)
    .min_h(0.0)
    .grow(1.0)])
    .full();
    ui2.frame(
        tall,
        Some(Size::new(500.0, 320.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("tall frame");
    let pane_tall = ui2.rect("pane_tall").expect("pane_tall rect");
    let footer = ui2.rect("footer").expect("footer rect");
    assert!(
        (pane_tall.h - 320.0).abs() < 0.5,
        "tall 1-row grid pane must clamp to inner_h (320), got {pane_tall:?}"
    );
    assert!(
        footer.y + footer.h <= 320.5,
        "footer inside clamped 1-row grid pane must stay visible: {footer:?}"
    );

    // 3. Explicit min_h > inner_h or fixed Len::Px > inner_h must NOT be clamped below its floor.
    for (label, tall_child) in [
        ("min_h", col([block(80.0, 20.0)]).min_h(300.0).id("floor")),
        ("fixed_px", block(80.0, 300.0).id("floor")),
    ] {
        let mut ui3 = Ui::default();
        let el = col([grid(
            2,
            [
                col([block(100.0, 28.0)]).w(100.0).fixed().id("sib"),
                tall_child,
            ],
        )
        .grid_tracks([GridTrack::Px(100.0), GridTrack::Fr(1.0)])
        .align(Align::Stretch)
        .min_h(0.0)
        .grow(1.0)])
        .full();
        ui3.frame(
            el,
            Some(Size::new(500.0, 200.0)),
            Input::default(),
            1.0 / 60.0,
        )
        .expect("floor frame");
        let floor = ui3.rect("floor").expect("floor rect");
        let sib = ui3.rect("sib").expect("sib rect");
        assert!(
            (floor.h - 300.0).abs() < 0.5,
            "{label}: 1-row grid child must respect its 300px height floor, got {floor:?}"
        );
        assert!(
            (sib.h - 300.0).abs() < 0.5,
            "{label}: stretched sibling must match un-clamped row height 300, got {sib:?}"
        );
    }
}

#[test]
fn wrapped_text_with_tight_font_metrics_honors_placement_line_height_floor() {
    let mut face = FontFace::from_bytes(&synth_ttf()).expect("synth font");
    // Tighten metrics below the 1.15x placement floor (ratio = 1.077, matching tight custom fonts).
    face.ascent = 1750;
    face.descent = -620;
    face.line_gap = 0;
    face.units_per_em = 2200;

    let size_px = 12.0;
    let placed = morf_font::placement::LineMetrics::for_face(Some(&face), size_px);
    let mut font = morf::Font::new("TightTest", size_px, 400);
    font.face = Some(Arc::new(face));

    let measured = font.measure("M", size_px, &[]);
    assert!(
        (measured.h - placed.line_h).abs() < 1e-4,
        "Font::measure ({}) must match LineMetrics::for_face ({})",
        measured.h,
        placed.line_h
    );
    assert!(
        measured.h >= size_px * 1.15 - 1e-4,
        "tight-metric font must enforce 1.15x line height floor, got {}",
        measured.h
    );

    // Lay out a heading directly above a multi-line wrapped paragraph in a column: the rendered
    // block top_y must never creep above rect.y into the heading above it.
    let mut ui = Ui::default();
    ui.set_default_font(font);
    let body_text = (0..12)
        .map(|i| format!("• Release note bullet {i} describing a layout change."))
        .collect::<Vec<_>>()
        .join("\n");
    let tree = col([
        text("1.0.6 (2026-12-28)").text_size(12.0).id("heading"),
        text(&body_text).text_size(12.0).wrap_text().id("body"),
    ])
    .gap(4.0)
    .w(240.0);
    ui.frame(
        tree,
        Some(Size::new(240.0, 600.0)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("tight-metric wrapped frame");
    let heading = ui.rect("heading").expect("heading rect");
    let body = ui.rect("body").expect("body rect");
    assert!(
        body.y >= heading.y + heading.h + 3.5,
        "body rect {body:?} must sit below heading {heading:?}"
    );
    let n_lines = (body.h / placed.line_h).round() as usize;
    assert!(
        n_lines >= 12,
        "expected >= 12 wrapped lines, got {n_lines} (body.h={}, line_h={})",
        body.h,
        placed.line_h
    );
    let top_y = morf_font::placement::text_block_top_y(body.y, body.h, n_lines, &placed);
    assert!(
        top_y >= body.y - 0.5,
        "rendered text top_y ({top_y}) must not bleed above body.y ({}) into heading ({})",
        body.y,
        heading.y + heading.h
    );
}

#[test]
fn opentype_features_invalidate_measure_layout_and_renderer_caches() {
    let push_u16s = |dst: &mut Vec<u8>, vals: &[u16]| {
        for &v in vals {
            dst.extend_from_slice(&v.to_be_bytes());
        }
    };
    let (mut head, mut hhea, mut maxp, mut hmtx) =
        (vec![0u8; 54], vec![0u8; 36], vec![0u8; 6], Vec::new());
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&3u16.to_be_bytes());
    maxp[4..6].copy_from_slice(&3u16.to_be_bytes());
    for adv in [500u16, 700, 320] {
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&20i16.to_be_bytes());
    }
    let (mut sub, mut cmap) = (Vec::new(), Vec::new());
    push_u16s(&mut sub, &[12, 0]);
    for v in [28u32, 0, 1, 65, 122, 1] {
        sub.extend_from_slice(&v.to_be_bytes());
    }
    push_u16s(&mut cmap, &[0, 1, 3, 10]);
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);

    let make_tri = |x0: i16, x1: i16| -> Vec<u8> {
        let mut g = Vec::new();
        for v in [1i16, x0, 0, x1, 800] {
            g.extend_from_slice(&v.to_be_bytes());
        }
        push_u16s(&mut g, &[2, 0]);
        g.extend_from_slice(&[1, 1, 1]);
        for v in [x0, x1 - x0, -(x1 - x0) / 2, 0, 0, 800] {
            g.extend_from_slice(&v.to_be_bytes());
        }
        while g.len() % 4 != 0 {
            g.push(0);
        }
        g
    };
    let g1 = make_tri(40, 660);
    let g2 = make_tri(20, 280);
    let mut glyf = Vec::new();
    glyf.extend_from_slice(&g1);
    glyf.extend_from_slice(&g2);
    let loca: Vec<u8> = [0u32, 0, g1.len() as u32, (g1.len() + g2.len()) as u32]
        .into_iter()
        .flat_map(|v| v.to_be_bytes())
        .collect();

    // GSUB: ss03 -> SingleSubst Format 2 replacing glyph 1 -> glyph 2
    let mut sl = Vec::new();
    push_u16s(&mut sl, &[1]);
    sl.extend_from_slice(b"DFLT");
    push_u16s(&mut sl, &[8, 4, 0, 0, 0xFFFF, 1, 0]);
    let mut fl = Vec::new();
    push_u16s(&mut fl, &[1]);
    fl.extend_from_slice(b"ss03");
    push_u16s(&mut fl, &[8, 0, 1, 0]);
    let mut ll = Vec::new();
    push_u16s(&mut ll, &[1, 4, 1, 0, 1, 8, 2, 8, 1, 2, 1, 1, 1]);
    let sl_off = 10u16;
    let fl_off = sl_off + sl.len() as u16;
    let ll_off = fl_off + fl.len() as u16;
    let mut gsub = Vec::new();
    push_u16s(&mut gsub, &[1, 0, sl_off, fl_off, ll_off]);
    gsub.extend_from_slice(&sl);
    gsub.extend_from_slice(&fl);
    gsub.extend_from_slice(&ll);

    let mut tables = vec![
        (*b"GSUB", gsub),
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ];
    let (mut bytes, mut off) = (Vec::new(), 12 + tables.len() * 16);
    bytes.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    push_u16s(&mut bytes, &[tables.len() as u16, 128, 3, 0]);
    for (tag, data) in &mut tables {
        while data.len() % 4 != 0 {
            data.push(0);
        }
        bytes.extend_from_slice(tag);
        bytes.extend_from_slice(&0u32.to_be_bytes());
        bytes.extend_from_slice(&(off as u32).to_be_bytes());
        bytes.extend_from_slice(&(data.len() as u32).to_be_bytes());
        off += data.len();
    }
    for (_, data) in tables {
        bytes.extend_from_slice(&data);
    }

    let font = Font::from_bytes("synth-gsub", &bytes).expect("synth GSUB font");
    let mut ui = Ui::default();
    ui.set_default_font(font);
    let mut renderer = SoftwareRenderer::new(120, 40);
    let mut pm = Pixmap::new(120, 40);

    {
        let frame_plain = ui
            .frame(
                row([text("AA").text_size(24.0).id("lbl")]),
                Some(Size::new(120.0, 40.0)),
                Input::default(),
                1.0 / 60.0,
            )
            .expect("plain frame");
        renderer.render_scene(frame_plain.scene, &mut pm);
    }
    let w_plain = ui.rect("lbl").expect("plain rect").w;
    let before = pm.clone();

    {
        let frame_feat = ui
            .frame(
                row([text("AA")
                    .text_size(24.0)
                    .features(&[("ss03", true)])
                    .id("lbl")]),
                Some(Size::new(120.0, 40.0)),
                Input::default(),
                1.0 / 60.0,
            )
            .expect("ss03 frame");
        renderer.render_scene(frame_feat.scene, &mut pm);
    }
    let w_feat = ui.rect("lbl").expect("feat rect").w;

    assert!(
        w_feat < w_plain - 5.0,
        "enabling ss03 must shrink layout width (plain={w_plain}, ss03={w_feat})"
    );
    assert!(
        !renderer.last_damage_rects().is_empty(),
        "enabling ss03 must dirty damage tracking"
    );
    assert_ne!(
        before.data(),
        pm.data(),
        "enabling ss03 must invalidate cached shaped glyphs and change rendered pixels"
    );
}
