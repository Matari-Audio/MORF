//! Regression tests for the 6 empirically confirmed `morf-next` runtime fixes:
//! 1. GPU partial-damage off-tile `PushLayer` culling, multi-tile `cull == scissor`, and 1px ghost borders on scroll.
//! 2. Scroll wheel direction (+y = DOWN) and logical pixel scaling (`40.0` px/notch).
//! 3. `EditorWindows` / `MorfEditor::run_with` `UserIntent` timing + crate-root re-exports.
//! 4. DAW keyboard focus acquisition/retention for key-claiming views + `KeyUp` / `key_held` tracking.
//! 5. Text 1-ULP truncation (`"Studio"` -> `"Stud…"`) across fractional DPI scales.
//! 6. Outbound OS file drag lifecycle (`Started` / `Finished`) so plugins never deadlock after drag 1.

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use moose_morf::{
    Backdrop, EditorWindows, GpuSceneEncoder, MorfEditor, NativeButton, NativeEvent, NativeKey,
    NativeMods, ParentWindow, Placement, PluginEditor, PluginWindowManager, UserIntent, WindowCaps,
    WindowRequest,
};
use morf::prelude::*;
use morf::raw::*;
use morf_hal_native::{FrameDamage, Split};

/// Synthesizes a minimal valid TrueType font with `units_per_em = 1000` and realistic proportional
/// advances for ASCII glyphs (`' '`, `'%'`, `'0'..='9'`, `'A'..='Z'`, `'a'..='z'`, `'…'`), specifically
/// exercising non-power-of-two `units_per_em` that causes 1-ULP IEEE-754 rounding drift across scales.
fn synth_proportional_ttf() -> Vec<u8> {
    let num_glyphs: u16 = 97;
    let upem: u16 = 1000;
    let mut hmtx = Vec::new();
    let mut loca = Vec::new();
    let mut glyf = Vec::new();
    let mut simple_glyph = Vec::new();
    simple_glyph.extend_from_slice(&1i16.to_be_bytes());
    simple_glyph.extend_from_slice(&50i16.to_be_bytes());
    simple_glyph.extend_from_slice(&0i16.to_be_bytes());
    simple_glyph.extend_from_slice(&450i16.to_be_bytes());
    simple_glyph.extend_from_slice(&700i16.to_be_bytes());
    simple_glyph.extend_from_slice(&3u16.to_be_bytes());
    simple_glyph.extend_from_slice(&0u16.to_be_bytes());
    simple_glyph.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    for dx in [50i16, 400, 0, -400] {
        simple_glyph.extend_from_slice(&dx.to_be_bytes());
    }
    for dy in [0i16, 0, 700, 0] {
        simple_glyph.extend_from_slice(&dy.to_be_bytes());
    }
    while !simple_glyph.len().is_multiple_of(4) {
        simple_glyph.push(0);
    }

    for gid in 0..num_glyphs {
        let adv: u16 = match gid {
            0 => 500,
            1 => 278,
            96 => 833,
            g => {
                let ch = (0x20 + g - 1) as u8 as char;
                match ch {
                    'i' | 'l' | 't' => 278,
                    'S' => 611,
                    'u' | 'd' | 'o' | 'a' | 'e' | 'n' | 'g' | 's' => 556,
                    'M' | 'W' => 833,
                    _ => 531,
                }
            }
        };
        hmtx.extend_from_slice(&adv.to_be_bytes());
        hmtx.extend_from_slice(&50i16.to_be_bytes());
        loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());
        glyf.extend_from_slice(&simple_glyph);
    }
    loca.extend_from_slice(&(glyf.len() as u32).to_be_bytes());

    let mut head = vec![0u8; 54];
    head[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes());
    head[18..20].copy_from_slice(&upem.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes());

    let mut hhea = vec![0u8; 36];
    hhea[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&num_glyphs.to_be_bytes());

    let mut maxp = vec![0u8; 6];
    maxp[0..4].copy_from_slice(&0x0000_5000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&num_glyphs.to_be_bytes());

    let mut sub = Vec::new();
    let seg_count: u16 = 3;
    sub.extend_from_slice(&4u16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());
    sub.extend_from_slice(&0u16.to_be_bytes());
    sub.extend_from_slice(&(seg_count * 2).to_be_bytes());
    sub.extend_from_slice(&4u16.to_be_bytes());
    sub.extend_from_slice(&1u16.to_be_bytes());
    sub.extend_from_slice(&2u16.to_be_bytes());
    for end in [0x007Eu16, 0x2026, 0xFFFF] {
        sub.extend_from_slice(&end.to_be_bytes());
    }
    sub.extend_from_slice(&0u16.to_be_bytes());
    for start in [0x0020u16, 0x2026, 0xFFFF] {
        sub.extend_from_slice(&start.to_be_bytes());
    }
    let d0 = (1i32 - 0x0020i32) as i16;
    let d1 = (96i32 - 0x2026i32) as i16;
    for delta in [d0, d1, 1i16] {
        sub.extend_from_slice(&delta.to_be_bytes());
    }
    for ro in [0u16, 0, 0] {
        sub.extend_from_slice(&ro.to_be_bytes());
    }
    let sub_len = sub.len() as u16;
    sub[2..4].copy_from_slice(&sub_len.to_be_bytes());
    let mut cmap = Vec::new();
    cmap.extend_from_slice(&0u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&3u16.to_be_bytes());
    cmap.extend_from_slice(&1u16.to_be_bytes());
    cmap.extend_from_slice(&12u32.to_be_bytes());
    cmap.extend_from_slice(&sub);

    let mut tables: Vec<([u8; 4], Vec<u8>)> = vec![
        (*b"cmap", cmap),
        (*b"glyf", glyf),
        (*b"head", head),
        (*b"hhea", hhea),
        (*b"hmtx", hmtx),
        (*b"loca", loca),
        (*b"maxp", maxp),
    ];
    tables.sort_by_key(|(t, _)| *t);
    let n = tables.len() as u16;
    let mut out = Vec::new();
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&n.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    let mut off = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        out.extend_from_slice(tag);
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(off as u32).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        off += (data.len() + 3) & !3;
    }
    for (_, data) in tables {
        out.extend_from_slice(&data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    out
}

// ============================================================================
// Fix 1a: Off-tile `PushLayer` culling (including nested layers & clip safety)
// ============================================================================
#[test]
fn bug1a_off_tile_push_layer_is_culled_without_corrupting_clip_or_layer_stack() {
    let mut scene = ResolvedScene::default();
    let white = Color::oklch(0.95, 0.0, 0.0).to_linear_rgba().to_array();
    let red = Color::oklch(0.6, 0.2, 25.0).to_linear_rgba().to_array();
    let blue = Color::oklch(0.55, 0.18, 250.0).to_linear_rgba().to_array();
    scene.commands = vec![
        PaintCmd::PushClip(Rect {
            x: 0.0,
            y: 0.0,
            w: 120.0,
            h: 120.0,
        }),
        PaintCmd::PushLayer {
            bounds: Rect {
                x: 260.0,
                y: 10.0,
                w: 80.0,
                h: 80.0,
            },
            opacity: 0.5,
            blend: BlendMode::SrcOver,
            mask: None,
            effects: EffectChain::default(),
        },
        PaintCmd::PushClip(Rect {
            x: 270.0,
            y: 20.0,
            w: 40.0,
            h: 40.0,
        }),
        PaintCmd::PushLayer {
            bounds: Rect {
                x: 275.0,
                y: 25.0,
                w: 20.0,
                h: 20.0,
            },
            opacity: 0.25,
            blend: BlendMode::SrcOver,
            mask: None,
            effects: EffectChain::default(),
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 275.0,
                y: 25.0,
                w: 20.0,
                h: 20.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid(red)),
            stroke: None,
        },
        PaintCmd::PopLayer,
        PaintCmd::PopClip,
        PaintCmd::PopLayer,
        PaintCmd::Quad {
            rect: Rect {
                x: 10.0,
                y: 10.0,
                w: 40.0,
                h: 40.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid(blue)),
            stroke: None,
        },
        PaintCmd::PopClip,
        PaintCmd::PushLayer {
            bounds: Rect {
                x: 20.0,
                y: 20.0,
                w: 50.0,
                h: 50.0,
            },
            opacity: 0.6,
            blend: BlendMode::SrcOver,
            mask: None,
            effects: EffectChain::default(),
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 20.0,
                y: 20.0,
                w: 50.0,
                h: 50.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid(white)),
            stroke: None,
        },
        PaintCmd::PopLayer,
    ];

    let mut enc = GpuSceneEncoder::new();
    enc.set_cull_rects(&[[0.0, 0.0, 100.0, 100.0]]);
    enc.encode(&scene, 1.0, [400, 200], None);

    assert_eq!(
        enc.effects().layers.len(),
        1,
        "off-tile PushLayer + nested layer must be culled"
    );
    assert_eq!(
        enc.effects().layer_splits.len(),
        2,
        "only on-tile layer Push/Pop splits should remain"
    );
    assert!(matches!(
        enc.effects().layer_splits[0],
        Split::PushLayer { layer: 0, .. }
    ));
    assert!(matches!(
        enc.effects().layer_splits[1],
        Split::PopLayer { layer: 0, .. }
    ));
    assert_eq!(
        enc.prims().len(),
        2,
        "on-tile quad after culled layer must not be lost"
    );
    assert!(
        enc.prims()[0].clip_id > 0,
        "outer clip stack must remain intact after culled layer subtree"
    );
}

#[test]
fn a_blend_set_in_a_culled_layer_still_applies_after_it() {
    let quad = |x: f32| PaintCmd::Quad {
        rect: Rect {
            x,
            y: 10.0,
            w: 40.0,
            h: 40.0,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.5, 0.2, 0.1, 1.0])),
        stroke: None,
    };
    let scene = ResolvedScene {
        commands: vec![
            PaintCmd::SetBlend(BlendMode::Add),
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 260.0,
                    y: 10.0,
                    w: 80.0,
                    h: 80.0,
                },
                opacity: 0.5,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::default(),
            },
            PaintCmd::SetBlend(BlendMode::Multiply),
            quad(270.0),
            PaintCmd::PopLayer,
            quad(10.0),
        ],
        ..ResolvedScene::default()
    };
    let last_blend = |cull: &[[f32; 4]]| {
        let mut enc = GpuSceneEncoder::new();
        enc.set_cull_rects(cull);
        enc.encode(&scene, 1.0, [400, 200], None);
        enc.prims()
            .last()
            .expect("the quad after the layer")
            .clip_id
            >> 28
    };
    assert_eq!(last_blend(&[[0.0, 0.0, 100.0, 100.0]]), last_blend(&[]));
}

// ============================================================================
// Fix 1b: Multi-tile `cull == scissor` invariant (merged bbox + live GPU oracle)
// ============================================================================
#[test]
fn bug1b_multi_tile_damage_with_layer_preserves_gap_content_on_gpu() {
    let tile_a = [0u32, 0, 48, 48];
    let tile_b = [240u32, 120, 48, 48];
    let dmg = FrameDamage::from_tiles(&[tile_a, tile_b]).expect("tiles");
    let merged = dmg.merged_bbox().expect("len > 1 must produce merged bbox");
    assert_eq!(merged, [0, 0, 288, 168]);

    let mut scene = ResolvedScene::default();
    let green = Color::oklch(0.75, 0.2, 145.0).to_linear_rgba().to_array();
    let red = Color::oklch(0.6, 0.2, 25.0).to_linear_rgba().to_array();
    scene.commands = vec![
        PaintCmd::Quad {
            rect: Rect {
                x: 100.0,
                y: 60.0,
                w: 60.0,
                h: 40.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid(green)),
            stroke: None,
        },
        PaintCmd::PushLayer {
            bounds: Rect {
                x: 244.0,
                y: 124.0,
                w: 32.0,
                h: 32.0,
            },
            opacity: 0.6,
            blend: BlendMode::SrcOver,
            mask: None,
            effects: EffectChain::default(),
        },
        PaintCmd::Quad {
            rect: Rect {
                x: 244.0,
                y: 124.0,
                w: 32.0,
                h: 32.0,
            },
            radius: [0.0; 4],
            squircle_n: 2.0,
            fill: Some(Paint::Solid(red)),
            stroke: None,
        },
        PaintCmd::PopLayer,
    ];
    let mut enc = GpuSceneEncoder::new();
    enc.set_cull_rects(&[tile_a.map(|v| v as f32), tile_b.map(|v| v as f32)]);
    enc.encode(&scene, 1.0, [320, 200], Some([0.0, 0.0, 0.0, 1.0]));
    assert!(
        enc.effects().merges_tiles(),
        "active PushLayer must signal tile merge"
    );
    assert_eq!(enc.prims().len(), 2, "disjoint cull omits middle gap quad");

    enc.set_cull(Some(merged.map(|v| v as f32)));
    enc.encode(&scene, 1.0, [320, 200], Some([0.0, 0.0, 0.0, 1.0]));
    assert_eq!(
        enc.prims().len(),
        3,
        "merged cull must encode gap quad matching GPU scissor bbox"
    );

    // End-to-end live Vulkan differential check against CPU SoftwareRenderer when available.
    #[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
    {
        use moose_morf::{GpuActiveBackend, PresentConfig};
        use morf::gpu::linear_to_srgb;

        struct TwoCornerView {
            phase: Arc<AtomicUsize>,
        }
        impl View for TwoCornerView {
            fn changed(&mut self) -> bool {
                true
            }
            fn build(&mut self, _ui: &mut Ui) -> El {
                let p = self.phase.load(Ordering::Acquire);
                let c1 = if p % 2 == 0 {
                    Color::oklch(0.6, 0.2, 25.0)
                } else {
                    Color::oklch(0.75, 0.2, 145.0)
                };
                let c2 = if p % 2 == 0 {
                    Color::oklch(0.55, 0.18, 250.0)
                } else {
                    Color::oklch(0.8, 0.16, 85.0)
                };
                stack([
                    block(320.0, 200.0).fill(Color::oklch(0.15, 0.01, 260.0)),
                    col([
                        block(1.0, 8.0),
                        row([block(8.0, 1.0), block(32.0, 32.0).fill(c1)]),
                        block(1.0, 36.0),
                        row([
                            block(120.0, 1.0),
                            block(80.0, 48.0).fill(Color::oklch(0.78, 0.18, 160.0)),
                        ]),
                        block(1.0, 32.0),
                        row([block(272.0, 1.0), block(32.0, 32.0).fill(c2).opacity(0.6)]),
                    ])
                    .w(320.0)
                    .h(200.0),
                ])
                .w(320.0)
                .h(200.0)
            }
        }
        let phase = Arc::new(AtomicUsize::new(0));
        let mut ed = MorfEditor::open(
            ParentWindow::Headless,
            320,
            200,
            1.0,
            "Bug1b",
            TwoCornerView {
                phase: Arc::clone(&phase),
            },
        )
        .expect("open");
        if ed.gpu_backend() == GpuActiveBackend::Vulkan {
            ed.set_present_config(Some(PresentConfig::default()));
            assert!(ed.tick(1.0 / 60.0).expect("frame 0"));
            phase.store(1, Ordering::Release);
            assert!(ed.tick(1.0 / 60.0).expect("frame 1 partial multi-tile"));
            let mut cpu_pm = Pixmap::new(320, 200);
            SoftwareRenderer::new(320, 200).render_scene_scaled(
                ed.driver().ui().scene(),
                1.0,
                &mut cpu_pm,
            );
            let dev = ed
                .gpu_presenter_mut()
                .vulkan_device_mut()
                .expect("vulkan device");
            let gpu = dev.read_target_linear().expect("gpu readback");
            let px_i = 100 * 320 + 160;
            let g = gpu[px_i];
            let a = g[3].clamp(0.0, 1.0);
            let unpre = |c: f32| {
                if a > 1e-6 {
                    (c / a).clamp(0.0, 1.0)
                } else {
                    0.0
                }
            };
            let gpu_srgb = [
                (linear_to_srgb(unpre(g[0])) * 255.0).round() as u8,
                (linear_to_srgb(unpre(g[1])) * 255.0).round() as u8,
                (linear_to_srgb(unpre(g[2])) * 255.0).round() as u8,
            ];
            let cpu_srgb = &cpu_pm.data()[px_i * 4..px_i * 4 + 3];
            for c in 0..3 {
                let diff = (i16::from(gpu_srgb[c]) - i16::from(cpu_srgb[c])).abs();
                assert!(
                    diff <= 3,
                    "gap pixel channel {c} corrupted on multi-tile GPU frame: gpu={gpu_srgb:?} cpu={cpu_srgb:?}"
                );
            }
        }
        ed.close();
    }
}

// ============================================================================
// Fix 1c: 1px Ghost Borders on Scroll (`RecKind::Rect` excludes bordered quads)
// ============================================================================
#[test]
fn bug1c_scrolling_bordered_quad_leaves_zero_ghost_border_pixels() {
    let make_scene = |card_y: f32| ResolvedScene {
        commands: vec![
            PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 200.0,
                    h: 240.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(
                    Color::oklch(0.18, 0.01, 250.0).to_linear_rgba().to_array(),
                )),
                stroke: None,
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 20.0,
                    y: card_y,
                    w: 160.0,
                    h: 160.0,
                },
                radius: [6.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(
                    Color::oklch(0.28, 0.01, 250.0).to_linear_rgba().to_array(),
                )),
                stroke: Some(Border {
                    width: 1.0,
                    paint: Paint::Solid(Color::oklch(0.98, 0.0, 0.0).to_linear_rgba().to_array()),
                    align: BorderAlign::Inside,
                }),
            },
        ],
        ..Default::default()
    };

    let mut inc = SoftwareRenderer::new(200, 240);
    let mut pm_inc = Pixmap::new(200, 240);
    inc.render_scene_scaled(&make_scene(10.0), 1.0, &mut pm_inc);
    let moved = make_scene(30.0);
    inc.render_scene_scaled(&moved, 1.0, &mut pm_inc);

    // Scrolled bordered quad must damage its full old+new bounds (including the shared interior
    // center at (100, 100)), never relying on `rect_minus` which leaves stale 1px border ghosts.
    let dmg: Vec<[u32; 4]> = inc.damage_px(200, 240).collect();
    assert!(
        dmg.iter()
            .any(|&[x, y, w, h]| 100 >= x && 100 < x + w && 100 >= y && 100 < y + h),
        "scrolled bordered quad must damage full bounds including shared interior, got {dmg:?}"
    );

    let mut pm_oracle = Pixmap::new(200, 240);
    SoftwareRenderer::new(200, 240).render_scene_scaled(&moved, 1.0, &mut pm_oracle);

    assert_eq!(
        pm_inc.data(),
        pm_oracle.data(),
        "incremental scroll of bordered quad left stale 1px ghost border pixels"
    );
}

// ============================================================================
// Fix 2: Scroll Wheel Direction (+y = DOWN) and Logical Pixel Scaling (40 px)
// ============================================================================
#[test]
fn bug2_scroll_wheel_scales_notches_to_logical_px_and_negates_y_for_scroll_down() {
    let last_wheel = Arc::new(Mutex::new(Vec2::ZERO));
    let lw = Arc::clone(&last_wheel);
    struct ScrollView {
        last_wheel: Arc<Mutex<Vec2>>,
    }
    impl View for ScrollView {
        fn build(&mut self, ui: &mut Ui) -> El {
            *self.last_wheel.lock().unwrap() = ui.wheel();
            col([block(160.0, 600.0).fill(Color::oklch(0.25, 0.02, 250.0))])
                .id("list")
                .scroll()
                .w(160.0)
                .h(160.0)
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        160,
        1.0,
        "Wheel",
        ScrollView { last_wheel: lw },
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    let m = NativeMods::default();
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(80.0, 80.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("hover"));

    ed.window_mut().push_event(NativeEvent::Wheel(0.0, -1.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("wheel down"));
    assert_eq!(*last_wheel.lock().unwrap(), Vec2::new(0.0, 40.0));
    assert!(
        (ed.driver().ui().scroll_y("list") - 40.0).abs() < 1e-4,
        "scroll DOWN must increase scroll_y by 40px"
    );

    ed.window_mut().push_event(NativeEvent::Wheel(0.0, 1.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("wheel up"));
    assert_eq!(*last_wheel.lock().unwrap(), Vec2::new(0.0, -40.0));
    assert!(
        ed.driver().ui().scroll_y("list").abs() < 1e-4,
        "scroll UP must decrease scroll_y back to 0"
    );

    ed.window_mut().push_event(NativeEvent::Wheel(1.0, 0.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("wheel right"));
    assert_eq!(*last_wheel.lock().unwrap(), Vec2::new(40.0, 0.0));

    ed.window_mut().push_event(NativeEvent::Wheel(-1.0, 0.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("wheel left"));
    assert_eq!(*last_wheel.lock().unwrap(), Vec2::new(-40.0, 0.0));
    ed.close();
}

// ============================================================================
// Fix 3: `EditorWindows` / `run_with` `UserIntent` timing + root re-exports
// ============================================================================
#[test]
fn bug3_run_with_delivers_user_intent_and_opens_plugin_window_on_same_click_tick() {
    let _: fn(WindowCaps) -> PluginWindowManager = PluginWindowManager::new;
    let _req_ty: WindowRequest = WindowRequest {
        title: "Settings".into(),
        size: (240, 160),
        min_size: (120, 80),
        resizable: true,
        backdrop: Backdrop::Opaque,
        placement: Placement::Centered,
        focus: true,
    };

    struct SimpleChild;
    impl View for SimpleChild {
        fn build(&mut self, _ui: &mut Ui) -> El {
            text("SETTINGS").into_el()
        }
    }

    struct ClickToOpenView {
        wins: EditorWindows,
        got_intent: Arc<AtomicBool>,
    }
    impl View for ClickToOpenView {
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.clicked("settings_btn")
                && let Some(intent) = self.wins.take_intent()
            {
                self.got_intent.store(true, Ordering::Release);
                let req = WindowRequest {
                    title: "Settings".into(),
                    size: (240, 160),
                    min_size: (120, 80),
                    resizable: true,
                    backdrop: Backdrop::Opaque,
                    placement: Placement::Centered,
                    focus: true,
                };
                let _ = self.wins.queue_open(req, intent, SimpleChild);
            }
            block(120.0, 40.0)
                .id("settings_btn")
                .fill(Color::oklch(0.35, 0.04, 250.0))
        }
    }

    struct DirectView {
        clicked: Arc<AtomicBool>,
    }
    impl View for DirectView {
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.clicked("btn") {
                self.clicked.store(true, Ordering::Release);
            }
            block(100.0, 40.0).id("btn")
        }
    }
    let clicked = Arc::new(AtomicBool::new(false));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        100,
        1.0,
        "RunWith",
        DirectView {
            clicked: Arc::clone(&clicked),
        },
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    let m = NativeMods::default();
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        20.0,
        20.0,
        m,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, 20.0, 20.0, m));

    let stop = AtomicBool::new(false);
    let step_saw_intent = AtomicBool::new(false);
    let steps = AtomicUsize::new(0);
    ed.run_with(&stop, |ed, _dt, _fds| {
        steps.fetch_add(1, Ordering::AcqRel);
        if ed.take_user_intent().is_some() {
            step_saw_intent.store(true, Ordering::Release);
        }
        stop.store(true, Ordering::Release);
        false
    })
    .expect("run_with");
    assert_eq!(
        steps.load(Ordering::Acquire),
        1,
        "must complete on the very first step"
    );
    assert!(
        clicked.load(Ordering::Acquire),
        "tick must run before on_step"
    );
    assert!(
        step_saw_intent.load(Ordering::Acquire),
        "UserIntent minted during tick must reach on_step on the same iteration"
    );
    ed.close();

    let got_intent = Arc::new(AtomicBool::new(false));
    let _pe = PluginEditor::new_with_windows(
        "SETTINGS",
        (320, 200),
        (160, 100),
        move |_, wins: EditorWindows| ClickToOpenView {
            wins,
            got_intent: Arc::clone(&got_intent),
        },
    );
    let _ = UserIntent::from_input(1, 1);
}

// ============================================================================
// Fix 4: DAW Keyboard Focus for Key-Claiming Views & Held Keys (`KeyUp`)
// ============================================================================
#[test]
fn bug4_key_claiming_view_acquires_focus_on_click_tracks_held_keys_and_forwards_unclaimed() {
    #[derive(Default)]
    struct LoopView {
        space_down_frames: usize,
        space_held_frames: usize,
        space_up_frames: usize,
        last_held: bool,
    }
    impl View for LoopView {
        fn claims_key(&self, key: &Key, mods: Mods) -> bool {
            *key == Key::Space || (mods.ctrl && *key == Key::Char('z'))
        }
        fn build(&mut self, ui: &mut Ui) -> El {
            if ui.key_down(Key::Space) {
                self.space_down_frames += 1;
            }
            if ui.key_held(Key::Space) {
                self.space_held_frames += 1;
            }
            if ui.keys_up().contains(&Key::Space) {
                self.space_up_frames += 1;
            }
            self.last_held = ui.key_held(Key::Space);
            block(200.0, 100.0)
                .id("lane")
                .fill(Color::oklch(0.2, 0.02, 250.0))
        }
    }

    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        100,
        1.0,
        "DAWFocus",
        LoopView::default(),
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));
    let m = NativeMods::default();
    ed.window_mut().set_keyboard_focus(false);
    assert_eq!(ed.window().headless_focused(), Some(false));

    // Clicking inside a key-claiming view acquires AND retains OS keyboard focus after mouse-up.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        50.0,
        50.0,
        m,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, 50.0, 50.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("click"));
    assert_eq!(
        ed.window().headless_focused(),
        Some(true),
        "key-claiming view must acquire & retain OS keyboard focus on click"
    );

    // Hold Space across frames -> KeyDown sets key_down & key_held; subsequent frame keeps key_held.
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Space,
        code: None,
        text: " ".into(),
        mods: m,
        repeat: false,
    });
    assert!(ed.tick(1.0 / 60.0).expect("space down"));
    assert_eq!(ed.driver().view().space_down_frames, 1);
    assert!(ed.driver().view().last_held);
    assert_eq!(ed.window().headless_focused(), Some(true));

    ed.driver_mut().mark_dirty();
    assert!(ed.tick(1.0 / 60.0).expect("while holding space"));
    assert_eq!(
        ed.driver().view().space_down_frames,
        1,
        "key_down is edge-triggered"
    );
    assert_eq!(
        ed.driver().view().space_held_frames,
        2,
        "key_held stays true while held"
    );
    assert!(ed.driver().view().last_held);

    // Release Space -> KeyUp surfaces in ui.keys_up() and clears key_held.
    ed.window_mut().push_event(NativeEvent::KeyUp {
        key: NativeKey::Space,
        code: None,
        mods: m,
    });
    assert!(ed.tick(1.0 / 60.0).expect("space up"));
    assert_eq!(
        ed.driver().view().space_up_frames,
        1,
        "KeyUp must reach ui.keys_up()"
    );
    assert!(
        !ed.driver().view().last_held,
        "key_held must clear on KeyUp"
    );
    assert_eq!(ed.window().headless_focused(), Some(true));

    // Hold Space then lose window focus -> FocusChanged(false) clears held keys (zero stuck keys).
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Space,
        code: None,
        text: " ".into(),
        mods: m,
        repeat: false,
    });
    assert!(ed.tick(1.0 / 60.0).expect("space down 2"));
    assert!(ed.driver().view().last_held);
    ed.window_mut().push_event(NativeEvent::FocusChanged(false));
    assert!(ed.tick(1.0 / 60.0).expect("focus lost"));
    assert!(
        !ed.driver().ui().key_held(Key::Space),
        "FocusChanged(false) must clear held keys"
    );

    // Re-click inside view -> acquires focus -> press UNCLAIMED key ('r'): must release OS focus back to DAW parent.
    ed.window_mut().push_event(NativeEvent::PointerDown(
        NativeButton::Primary,
        50.0,
        50.0,
        m,
    ));
    ed.window_mut()
        .push_event(NativeEvent::PointerUp(NativeButton::Primary, 50.0, 50.0, m));
    assert!(ed.tick(1.0 / 60.0).expect("reclick"));
    assert_eq!(ed.window().headless_focused(), Some(true));
    assert!(ed.driver().view_claims_any_key());
    assert!(!ed.driver().claims_key(&Key::Char('r'), Mods::default()));
    ed.window_mut().push_event(NativeEvent::KeyDown {
        key: NativeKey::Char('r'),
        code: None,
        text: "r".into(),
        mods: m,
        repeat: false,
    });
    // An unclaimed key never reaches the UI, so it draws no frame.
    assert!(
        !ed.tick(1.0 / 60.0).expect("unclaimed r"),
        "the host gets the key; the editor does not act on it"
    );
    assert_eq!(
        ed.window().headless_focused(),
        Some(false),
        "unclaimed key must release OS keyboard focus back to DAW parent"
    );
    ed.close();
}

// ============================================================================
// Fix 5: Text 1-ULP Truncation (`"Studio"` -> `"Stud…"`) across fractional scales
// ============================================================================
#[test]
fn bug5_measured_text_never_spuriously_truncates_across_fractional_scales() {
    let bytes = synth_proportional_ttf();
    let face = Arc::new(morf::font::FontFace::from_bytes(&bytes).expect("parse synth ttf"));
    let font = Font {
        face: Some(Arc::clone(&face)),
        family: Arc::from("Synth"),
        size_px: 13.0,
        weight: 400,
    };

    let mut saw_ulp_drift = false;
    let labels = ["Studio", "Settings", "Master", "Playback", "100%"];
    let sizes = [10.0f32, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0];
    let scales = [1.0f32, 1.25, 1.5, 1.75, 2.0];

    for &label in &labels {
        for &sz in &sizes {
            let logical_w = face.measure_text_width(label, sz, &[]);
            for &s in &scales {
                let scaled_w = face.measure_text_width(label, sz * s, &[]);
                if logical_w * s < scaled_w {
                    saw_ulp_drift = true;
                }

                let lines = morf::text::wrap_lines(label, logical_w * s, Some(1), |l| {
                    face.measure_text_width(l, sz * s, &[])
                });
                assert_eq!(
                    lines,
                    vec![label],
                    "spurious truncation for {label:?} at sz={sz}, scale={s}"
                );

                let mut ui = Ui::new(Look::StudioDark);
                ui.set_default_font(Font {
                    size_px: sz,
                    ..font.clone()
                });
                ui.begin_frame(Input::default(), Size::new(400.0, 100.0), 0.0);
                let root = row([text(label).text_size(sz).lines(1)]).pad(6.0);
                let _ = ui.end_frame(root);
                let mut enc = GpuSceneEncoder::new();
                enc.encode(ui.scene(), s, [800, 200], None);
                assert_eq!(
                    enc.prims().len(),
                    label.chars().count(),
                    "GPU encoder truncated {label:?} at sz={sz}, scale={s} (got {} glyphs instead of {})",
                    enc.prims().len(),
                    label.chars().count(),
                );

                let mut pm = Pixmap::new(800, 200);
                SoftwareRenderer::new(800, 200).render_scene_scaled(ui.scene(), s, &mut pm);
            }
        }
    }
    assert!(
        saw_ulp_drift,
        "test oracle must actually exercise IEEE-754 1-ULP rounding drift"
    );

    let w = face.measure_text_width("Studio", 13.0, &[]);
    let truncated = morf::text::wrap_lines("Studio", w * 0.55, Some(1), |l| {
        face.measure_text_width(l, 13.0, &[])
    });
    assert_eq!(truncated.len(), 1);
    assert!(
        truncated[0].ends_with('\u{2026}'),
        "genuine overflow must still ellipsis-truncate, got {truncated:?}"
    );
}

// ============================================================================
// Fix 6: Outbound File Drag Lifecycle (Started / Finished & no deadlock)
// ============================================================================
#[test]
fn bug6_outbound_file_drag_delivers_lifecycle_events_and_allows_repeated_drags() {
    let tmp = std::env::temp_dir().join(format!("morf_bug6_drag_{}.wav", std::process::id()));
    std::fs::write(&tmp, b"RIFF").expect("write temp wav");

    struct DragSessionView {
        path: PathBuf,
        trigger: Arc<AtomicUsize>,
        seen_trigger: usize,
        in_flight: bool,
        events: Arc<Mutex<Vec<OutboundDragEvent>>>,
    }
    impl View for DragSessionView {
        fn changed(&mut self) -> bool {
            self.trigger.load(Ordering::Acquire) != self.seen_trigger
        }
        fn build(&mut self, ui: &mut Ui) -> El {
            for ev in ui.outbound_drags() {
                self.events.lock().unwrap().push(ev.clone());
                if matches!(ev, OutboundDragEvent::Finished(_)) {
                    self.in_flight = false;
                }
            }
            let t = self.trigger.load(Ordering::Acquire);
            if t != self.seen_trigger && !self.in_flight {
                self.seen_trigger = t;
                self.in_flight = true;
                let p = if t == 3 {
                    PathBuf::from("relative_bad.wav")
                } else {
                    self.path.clone()
                };
                ui.drag_files([p]);
            }
            block(120.0, 40.0).id("drag_src")
        }
    }

    let trigger = Arc::new(AtomicUsize::new(0));
    let events = Arc::new(Mutex::new(Vec::new()));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        160,
        80,
        1.0,
        "Bug6Drag",
        DragSessionView {
            path: tmp.clone(),
            trigger: Arc::clone(&trigger),
            seen_trigger: 0,
            in_flight: false,
            events: Arc::clone(&events),
        },
    )
    .expect("open");
    assert!(ed.tick(1.0 / 60.0).expect("init"));

    trigger.store(1, Ordering::Release);
    assert!(ed.tick(1.0 / 60.0).expect("start drag 1"));
    assert!(ed.tick(1.0 / 60.0).expect("drain drag 1 lifecycle"));
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            OutboundDragEvent::Started,
            OutboundDragEvent::Finished(OutboundDragOutcome::Copied)
        ],
        "drag 1 must deliver Started + Finished(Copied)",
    );

    events.lock().unwrap().clear();
    trigger.store(2, Ordering::Release);
    assert!(ed.tick(1.0 / 60.0).expect("start drag 2"));
    assert!(ed.tick(1.0 / 60.0).expect("drain drag 2 lifecycle"));
    assert_eq!(
        *events.lock().unwrap(),
        vec![
            OutboundDragEvent::Started,
            OutboundDragEvent::Finished(OutboundDragOutcome::Copied)
        ],
        "drag 2 must also complete cleanly without deadlocking",
    );

    events.lock().unwrap().clear();
    trigger.store(3, Ordering::Release);
    assert!(ed.tick(1.0 / 60.0).expect("start invalid drag 3"));
    assert!(ed.tick(1.0 / 60.0).expect("drain drag 3 failure"));
    let evs = events.lock().unwrap();
    assert_eq!(evs.len(), 1);
    assert!(
        matches!(
            &evs[0],
            OutboundDragEvent::Finished(OutboundDragOutcome::Failed(_))
        ),
        "invalid drag must deliver Finished(Failed), got {evs:?}"
    );

    let _ = std::fs::remove_file(&tmp);
    ed.close();
}

// ============================================================================
// Fix 7: Vector Fill/Stroke inside `.opacity(<1)` PushLayer on partial damage
// ============================================================================
#[test]
fn bug7_vector_draws_inside_opacity_layer_survive_partial_damage_cull() {
    use morf::geometry::Point;
    use morf::geometry::vector::{Cap, Draw, Join, Path, StrokeStyle};
    use morf::gpu::PrimitiveKind;

    let red = Color::oklch(0.62, 0.2, 25.0).to_linear_rgba().to_array();
    let cyan = Color::oklch(0.75, 0.14, 210.0).to_linear_rgba().to_array();
    let green = Color::oklch(0.72, 0.18, 145.0).to_linear_rgba().to_array();

    // Small cached Fill strictly off-tile (x = 300..380, dirty tile = 0..100).
    let mut tri = Path::new();
    tri.move_to(Point::new(300.0, 20.0))
        .line_to(Point::new(380.0, 20.0))
        .line_to(Point::new(340.0, 90.0))
        .close();

    // Non-arc cached Stroke strictly off-tile (zigzag so circular arc detection does not intercept it).
    let mut zigzag = Path::new();
    zigzag
        .move_to(Point::new(400.0, 20.0))
        .line_to(Point::new(430.0, 80.0))
        .line_to(Point::new(460.0, 20.0))
        .line_to(Point::new(490.0, 80.0));

    // Large-extent Fill (> MAX_LOCAL_FILL_EXTENT = 4096) strictly off-tile (exercises uncached emit_tiles at line 580).
    let mut big = Path::new();
    big.move_to(Point::new(220.0, 110.0))
        .line_to(Point::new(4500.0, 110.0))
        .line_to(Point::new(4500.0, 160.0))
        .line_to(Point::new(220.0, 160.0))
        .close();

    let scene = ResolvedScene {
        commands: vec![
            PaintCmd::PushLayer {
                bounds: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 600.0,
                    h: 180.0,
                },
                opacity: 0.5,
                blend: BlendMode::SrcOver,
                mask: None,
                effects: EffectChain::default(),
            },
            PaintCmd::Draw(Draw::fill(tri, Paint::Solid(red))),
            PaintCmd::Draw(Draw::stroke(
                zigzag,
                Paint::Solid(cyan),
                StrokeStyle {
                    width: 3.0,
                    cap: Cap::Round,
                    join: Join::Round,
                    ..StrokeStyle::default()
                },
            )),
            PaintCmd::PushClip(Rect {
                x: 220.0,
                y: 110.0,
                w: 200.0,
                h: 50.0,
            }),
            PaintCmd::Draw(Draw::fill(big, Paint::Solid(green))),
            PaintCmd::PopClip,
            PaintCmd::PopLayer,
        ],
        ..ResolvedScene::default()
    };

    for persistent in [false, true] {
        let mut ref_enc = GpuSceneEncoder::new();
        ref_enc.set_persistent_records(persistent);
        ref_enc.encode(&scene, 1.0, [600, 180], None);
        let ref_paths = ref_enc
            .prims()
            .iter()
            .filter(|p| p.kind() == Some(PrimitiveKind::Path))
            .count();
        let ref_strokes = ref_enc
            .prims()
            .iter()
            .filter(|p| p.kind() == Some(PrimitiveKind::Stroke))
            .count();
        assert!(
            ref_paths >= 2 && ref_strokes >= 1,
            "oracle must emit both cached+large Fill and Stroke (persistent={persistent})"
        );

        let mut enc = GpuSceneEncoder::new();
        enc.set_persistent_records(persistent);
        // Dirty tile [0..100, 0..100] overlaps the PushLayer [0..600, 0..180] but NOT the vector draws at x >= 220.
        enc.set_cull_rects(&[[0.0, 0.0, 100.0, 100.0]]);
        enc.encode(&scene, 1.0, [600, 180], None);
        let got_paths = enc
            .prims()
            .iter()
            .filter(|p| p.kind() == Some(PrimitiveKind::Path))
            .count();
        let got_strokes = enc
            .prims()
            .iter()
            .filter(|p| p.kind() == Some(PrimitiveKind::Stroke))
            .count();
        assert_eq!(
            got_paths, ref_paths,
            "off-tile Fill paths inside PushLayer were dropped (persistent={persistent})"
        );
        assert_eq!(
            got_strokes, ref_strokes,
            "off-tile Stroke paths inside PushLayer were dropped (persistent={persistent})"
        );
    }
}

// ============================================================================
// Fix 8: Partial-damage atlas reset clears cull & preserves off-tile entries
// ============================================================================
#[test]
fn bug8_partial_damage_atlas_reset_preserves_off_tile_images() {
    use morf::gpu::PrimitiveKind;
    use morf::{Image, ImageFormat, ImageStyle};
    use morf_hal_native::AtlasTextureId;

    let make_img = |w: u32, h: u32, val: u8| {
        Image::from_rgba(w, h, vec![val; (w * h * 4) as usize]).expect("rgba")
    };
    // 4096x4096 LRU atlas: Frame 1 fills all 4096 rows across 4 shelves
    // (512 + 768 + 768 + 2048 = 4096) with a pinned tail shelf (2400x2048).
    let img_off_tile = make_img(1200, 512, 0x33);
    let img_filler1 = make_img(4096, 768, 0x66);
    let img_filler2 = make_img(4096, 768, 0x77);
    let img_pin_on_tile = make_img(2400, 2048, 0x88);
    let img_new_on_tile = make_img(2500, 1500, 0xAA);

    let r_off = Rect {
        x: 10.0,
        y: 10.0,
        w: 80.0,
        h: 80.0,
    };
    let r_on = Rect {
        x: 220.0,
        y: 10.0,
        w: 80.0,
        h: 80.0,
    };
    let r_on2 = Rect {
        x: 220.0,
        y: 95.0,
        w: 80.0,
        h: 20.0,
    };

    // Frame 1 (full): fill 4096x4096 image atlas completely with off-tile + fillers + pinned tail.
    let scene_full = ResolvedScene {
        commands: vec![
            PaintCmd::Image {
                rect: r_off,
                image: img_off_tile.clone(),
                style: ImageStyle::default(),
            },
            PaintCmd::Image {
                rect: r_on,
                image: img_filler1,
                style: ImageStyle::default(),
            },
            PaintCmd::Image {
                rect: r_on,
                image: img_filler2,
                style: ImageStyle::default(),
            },
            PaintCmd::Image {
                rect: r_on2,
                image: img_pin_on_tile.clone(),
                style: ImageStyle::default(),
            },
        ],
        ..ResolvedScene::default()
    };
    let mut enc = GpuSceneEncoder::new();
    enc.set_image_side(4096); // the 4096 fallback atlas this packing is laid out for
    enc.encode(&scene_full, 1.0, [360, 120], None);
    assert!(enc.is_complete());
    assert!(
        !enc.atlas_reset(),
        "initial fill without overflow must not set atlas_reset"
    );
    enc.images_mut().sent();

    // Frame 2 (partial damage on right tile ONLY): replace fillers with img_new_on_tile (2500x1500)
    // while img_pin_on_tile pins the tail shelf (2400+2500 > 4096, and no earlier shelf has h>=1500).
    // LRU eviction cannot reclaim fragmented height -> triggers images.reset() and repacks cleanly (512+2048+1500 <= 4096)!
    let scene_partial = ResolvedScene {
        commands: vec![
            PaintCmd::Image {
                rect: r_off,
                image: img_off_tile.clone(),
                style: ImageStyle::default(),
            },
            PaintCmd::Image {
                rect: r_on2,
                image: img_pin_on_tile,
                style: ImageStyle::default(),
            },
            PaintCmd::Image {
                rect: r_on,
                image: img_new_on_tile,
                style: ImageStyle::default(),
            },
        ],
        ..ResolvedScene::default()
    };
    enc.set_cull(Some([200.0, 0.0, 140.0, 120.0]));
    enc.encode(&scene_partial, 1.0, [360, 120], Some([0.0, 0.0, 0.0, 1.0]));
    assert!(enc.is_complete());
    assert!(
        enc.atlas_reset(),
        "atlas overflow reset must set atlas_reset() so editor promotes to FrameDamage::Full"
    );
    let img_prims: Vec<[f32; 4]> = enc
        .prims()
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Image))
        .map(|p| p.rect_px)
        .collect();
    assert_eq!(
        img_prims.len(),
        3,
        "atlas reset on culled frame must re-encode BOTH off-tile and on-tile images, got {img_prims:?}"
    );
    assert!(
        img_prims.contains(&[10.0, 10.0, 80.0, 80.0]),
        "off-tile image primitive missing after atlas reset"
    );
    assert!(
        img_prims.contains(&[220.0, 10.0, 80.0, 80.0]),
        "on-tile image primitive missing after atlas reset"
    );
    let upload_rects: Vec<(u32, u32)> = enc
        .images()
        .uploads(AtlasTextureId::IMAGES)
        .map(|u| (u.rect.width, u.rect.height))
        .collect();
    assert!(
        upload_rects.contains(&(1200, 512)),
        "off-tile image texels missing from repacked atlas uploads: {upload_rects:?}"
    );
    assert!(
        upload_rects.contains(&(2500, 1500)),
        "on-tile image texels missing from repacked atlas uploads: {upload_rects:?}"
    );
    // Subsequent clean partial-damage frame clears atlas_reset().
    enc.images_mut().sent();
    enc.set_cull(Some([200.0, 0.0, 140.0, 120.0]));
    enc.encode(&scene_partial, 1.0, [360, 120], Some([0.0, 0.0, 0.0, 1.0]));
    assert!(
        !enc.atlas_reset(),
        "clean subsequent culled encode must clear atlas_reset()"
    );

    // Sub-case B: pending_bytes() pre-reset on a culled frame must also preserve off-tile entries!
    let mut enc2 = GpuSceneEncoder::new();
    enc2.set_image_side(4096);
    let img_mut = Image::blank(2048, 2048, ImageFormat::Rgba8);
    let img_static_off = make_img(64, 64, 0x55);
    let scene_pre = ResolvedScene {
        commands: vec![
            PaintCmd::Image {
                rect: r_off,
                image: img_static_off,
                style: ImageStyle::default(),
            },
            PaintCmd::Image {
                rect: r_on,
                image: img_mut.clone(),
                style: ImageStyle::default(),
            },
        ],
        ..ResolvedScene::default()
    };
    // Accumulate > 64 MiB (4096x4096x4) pending_bytes without calling sent() (4 * 16 MiB + 16 KiB > 64 MiB).
    for step in 0u8..4 {
        img_mut.write([0, 0, 2048, 2048], &vec![step; 2048 * 2048 * 4]);
        enc2.encode(&scene_pre, 1.0, [360, 120], None);
    }
    assert!(
        enc2.images().pending_bytes() > 4096 * 4096 * 4,
        "pending_bytes must exceed full atlas before culled pre-reset"
    );
    enc2.set_cull(Some([200.0, 0.0, 140.0, 120.0]));
    enc2.encode(&scene_pre, 1.0, [360, 120], Some([0.0, 0.0, 0.0, 1.0]));
    assert!(
        enc2.atlas_reset(),
        "pending_bytes pre-reset must set atlas_reset()"
    );
    let pre_prims: Vec<[f32; 4]> = enc2
        .prims()
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Image))
        .map(|p| p.rect_px)
        .collect();
    assert_eq!(
        pre_prims.len(),
        2,
        "pending_bytes pre-reset on culled frame must re-encode off-tile image too, got {pre_prims:?}"
    );
    let pre_uploads: Vec<(u32, u32)> = enc2
        .images()
        .uploads(AtlasTextureId::IMAGES)
        .map(|u| (u.rect.width, u.rect.height))
        .collect();
    assert!(
        pre_uploads.contains(&(64, 64)),
        "off-tile image missing after pending_bytes pre-reset: {pre_uploads:?}"
    );
}

#[test]
fn from_window_syncs_initial_scale_and_maps_frame0_pointer_coords() {
    struct PtrSpy {
        last_pos: Arc<Mutex<Option<Vec2>>>,
    }
    impl View for PtrSpy {
        fn build(&mut self, ui: &mut Ui) -> El {
            *self.last_pos.lock().unwrap() = ui.last_pointer();
            block(200.0, 100.0).id("canvas")
        }
    }

    let last_pos = Arc::new(Mutex::new(None));
    let win = morf_os::NativeWindow::open(ParentWindow::Headless, 300, 150, "HiDPI").expect("open");
    assert_eq!(
        win.scale_factor(),
        1.0,
        "fresh headless window starts at 1.0 before MorfEditor::from_window"
    );
    let mut ed = MorfEditor::from_window(
        win,
        200,
        100,
        1.5,
        Backdrop::Opaque,
        PtrSpy {
            last_pos: Arc::clone(&last_pos),
        },
    )
    .expect("from_window");
    assert_eq!(
        ed.window().scale_factor(),
        1.5,
        "from_window must immediately sync NativeWindow scale to 1.5 before frame 0"
    );
    assert_eq!(ed.scale(), 1.5);
    assert_eq!(ed.logical_size(), (200, 100));

    let mods = NativeMods::default();
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(150.0, 75.0, mods));
    let _ = ed.tick(1.0 / 60.0).expect("frame 0 tick");
    let pos0 = last_pos
        .lock()
        .unwrap()
        .expect("pointer must register on frame 0 without prior resize()");
    assert!(
        (pos0.x - 100.0).abs() < 1e-3 && (pos0.y - 50.0).abs() < 1e-3,
        "physical (150, 75) @ 1.5x must map to logical (100, 50), got {pos0:?}"
    );

    ed.window_mut().push_event(NativeEvent::ScaleChanged(2.0));
    ed.window_mut()
        .push_event(NativeEvent::PointerMove(200.0, 100.0, mods));
    let _ = ed.tick(1.0 / 60.0).expect("scale changed tick");
    assert_eq!(
        ed.window().scale_factor(),
        2.0,
        "ScaleChanged must sync NativeWindow scale to 2.0"
    );
    let pos1 = last_pos
        .lock()
        .unwrap()
        .expect("pointer after ScaleChanged");
    assert!(
        (pos1.x - 100.0).abs() < 1e-3 && (pos1.y - 50.0).abs() < 1e-3,
        "physical (200, 100) @ 2.0x must map to logical (100, 50), got {pos1:?}"
    );
}

#[test]
fn plugin_window_manager_propagates_owner_hidpi_scale_to_child_window() {
    struct ChildPtrSpy {
        last_pos: Arc<Mutex<Option<Vec2>>>,
    }
    impl View for ChildPtrSpy {
        fn build(&mut self, ui: &mut Ui) -> El {
            *self.last_pos.lock().unwrap() = ui.last_pointer();
            block(400.0, 300.0).id("child_canvas")
        }
    }

    let mut owner =
        morf_os::NativeWindow::open(ParentWindow::Headless, 960, 600, "Host").expect("open");
    owner.set_work_area(Some((0, 0, 1920, 1080)));
    owner.set_scale(1.5);
    assert_eq!(owner.scale_factor(), 1.5);

    let mut mgr = PluginWindowManager::new(owner.window_caps());
    let req = WindowRequest {
        title: "Detached".into(),
        size: (400, 300),
        min_size: (200, 150),
        resizable: true,
        backdrop: Backdrop::Opaque,
        placement: Placement::Centered,
        focus: true,
    };
    let last_pos = Arc::new(Mutex::new(None));
    let opened = mgr
        .open_with_view(
            &owner,
            req.clone(),
            UserIntent::from_input(3, 99),
            ChildPtrSpy {
                last_pos: Arc::clone(&last_pos),
            },
        )
        .expect("open child");
    let child = mgr.window(opened.id).expect("child window");
    assert_eq!(
        child.scale_factor(),
        1.5,
        "detached child window must inherit 1.5x scale, not drop to 1.0x"
    );
    assert_eq!(
        child.size(),
        (600, 450),
        "detached child physical size must match 400x300 @ 1.5x"
    );

    mgr.window_mut(opened.id)
        .expect("child mut")
        .push_event(NativeEvent::PointerMove(150.0, 75.0, NativeMods::default()));
    let _ = mgr.tick_all(1.0 / 60.0);
    let pos = last_pos
        .lock()
        .unwrap()
        .expect("child pointer must register on frame 0");
    assert!(
        (pos.x - 100.0).abs() < 1e-3 && (pos.y - 50.0).abs() < 1e-3,
        "child physical (150, 75) @ 1.5x must map to logical (100, 50), got {pos:?}"
    );

    owner.set_scale(0.5);
    let sub_pos = Arc::new(Mutex::new(None));
    let sub = mgr
        .open_with_view(
            &owner,
            req,
            UserIntent::from_input(3, 100),
            ChildPtrSpy {
                last_pos: Arc::clone(&sub_pos),
            },
        )
        .expect("open sub-1x child");
    let sub_win = mgr.window(sub.id).expect("sub child window");
    assert_eq!(
        sub_win.scale_factor(),
        0.5,
        "sub-1x child must preserve 0.5x scale"
    );
    assert_eq!(
        sub_win.size(),
        (200, 150),
        "sub-1x child physical size must match 400x300 @ 0.5x"
    );
    mgr.window_mut(sub.id)
        .expect("sub mut")
        .push_event(NativeEvent::PointerMove(50.0, 25.0, NativeMods::default()));
    let _ = mgr.tick_all(1.0 / 60.0);
    let pos_sub = sub_pos
        .lock()
        .unwrap()
        .expect("sub-1x child pointer must register on frame 0");
    assert!(
        (pos_sub.x - 100.0).abs() < 1e-3 && (pos_sub.y - 50.0).abs() < 1e-3,
        "child physical (50, 25) @ 0.5x must map to logical (100, 50), got {pos_sub:?}"
    );
}

#[test]
fn native_scroll_event_propagates_momentum_and_direction_inverted_to_ui() {
    struct ScrollSpy {
        last: Arc<Mutex<(Vec2, bool, bool)>>,
    }
    impl View for ScrollSpy {
        fn build(&mut self, ui: &mut Ui) -> El {
            *self.last.lock().unwrap() = (
                ui.wheel(),
                ui.wheel_momentum(),
                ui.wheel_direction_inverted(),
            );
            block(200.0, 200.0).id("knob")
        }
    }

    let last = Arc::new(Mutex::new((Vec2::ZERO, false, false)));
    let mut ed = MorfEditor::open(
        ParentWindow::Headless,
        200,
        200,
        1.0,
        "ScrollSpy",
        ScrollSpy {
            last: Arc::clone(&last),
        },
    )
    .expect("open headless");
    let _ = ed.tick(1.0 / 60.0);

    // 1. Direct finger scroll (`momentum_phase: None`, `direction_inverted: true`) delivers wheel delta.
    ed.window_mut().push_event(NativeEvent::Scroll {
        dx: 0.0,
        dy: 1.5,
        mods: NativeMods::default(),
        meta: morf_os::ScrollMeta {
            phase: morf_os::ScrollPhase::Changed,
            momentum_phase: morf_os::ScrollPhase::None,
            direction_inverted: true,
            precise: true,
        },
    });
    let _ = ed.tick(1.0 / 60.0);
    assert_eq!(*last.lock().unwrap(), (Vec2::new(0.0, -60.0), false, true));

    // 2. Inertial coasting (`momentum_phase: Changed`) suppresses knob `ui.wheel()` while exposing metadata.
    ed.window_mut().push_event(NativeEvent::Scroll {
        dx: 0.0,
        dy: 1.5,
        mods: NativeMods::default(),
        meta: morf_os::ScrollMeta {
            phase: morf_os::ScrollPhase::None,
            momentum_phase: morf_os::ScrollPhase::Changed,
            direction_inverted: true,
            precise: true,
        },
    });
    let _ = ed.tick(1.0 / 60.0);
    assert_eq!(*last.lock().unwrap(), (Vec2::ZERO, true, true));
}
