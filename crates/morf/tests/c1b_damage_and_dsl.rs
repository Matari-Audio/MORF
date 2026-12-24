//! Verification suite for PR-C1b:
//! - Bounded <= 16 disjoint TileGrid damage extraction with 0 under-damage vs full render
//! - > 55% coalesced dirty area fallback to full repaint
//! - Shadow / blur halo damage expansion parity
//! - Consolidated DSL header copy / override / bypass / memo cache parity

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use morf::prelude::*;
use morf::raw::*;
use morf::{PaintCmd, Pixmap, ResolvedScene, SoftwareRenderer};

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
}

fn scene_64_disjoint(w: f32, h: f32, phase: f32, cell_w: f32, cell_h: f32) -> ResolvedScene {
    let mut cmds = Vec::with_capacity(65);
    cmds.push(PaintCmd::Quad {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        },
        radius: [0.0; 4],
        squircle_n: 2.0,
        fill: Some(Paint::Solid([0.04, 0.05, 0.06, 1.0])),
        stroke: None,
    });
    for row in 0..8 {
        for col in 0..8 {
            let idx = (row * 8 + col) as f32;
            cmds.push(PaintCmd::Quad {
                rect: Rect {
                    x: 16.0 + col as f32 * 130.0,
                    y: 16.0 + row as f32 * 130.0,
                    w: cell_w,
                    h: cell_h,
                },
                radius: [2.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([
                    0.2 + 0.6 * ((phase + idx * 0.17).sin() * 0.5 + 0.5),
                    0.45,
                    0.85,
                    1.0,
                ])),
                stroke: None,
            });
        }
    }
    let node_count = cmds.len();
    ResolvedScene {
        commands: cmds,
        node_count,
        keyed: Vec::new(),
        groups: Vec::new(),
    }
}

#[test]
fn sixty_four_disjoint_rects_extract_bounded_disjoint_damage_with_zero_under_damage() {
    let (w, h) = (1200u32, 1100u32);
    let s0 = scene_64_disjoint(w as f32, h as f32, 0.1, 16.0, 16.0);
    let s1 = scene_64_disjoint(w as f32, h as f32, 1.9, 16.0, 16.0);

    let mut partial_ren = SoftwareRenderer::new(w, h);
    let mut partial_px = Pixmap::new(w, h);
    partial_ren.render_scene_scaled(&s0, 1.0, &mut partial_px);
    partial_ren.render_scene_scaled(&s1, 1.0, &mut partial_px);

    let dmg = partial_ren.last_damage_rects();
    assert!(
        !dmg.is_empty() && dmg.len() <= 16,
        "expected 1..=16 rects, got {}",
        dmg.len()
    );
    for i in 0..dmg.len() {
        for j in (i + 1)..dmg.len() {
            assert!(
                !rects_overlap(dmg[i], dmg[j]),
                "damage rects {i} and {j} must be pairwise disjoint: {:?} vs {:?}",
                dmg[i],
                dmg[j]
            );
        }
    }
    let dmg_area: f32 = dmg.iter().map(|r| r.w * r.h).sum();
    assert!(
        dmg_area <= (w as f32) * (h as f32) * 0.55,
        "coalesced 64 small rects should stay <= 55% of viewport, got {dmg_area}"
    );

    let mut full_ren = SoftwareRenderer::new(w, h);
    let mut full_px = Pixmap::new(w, h);
    full_ren.render_scene_scaled(&s1, 1.0, &mut full_px);
    assert_eq!(
        partial_px.data(),
        full_px.data(),
        "partial render of 64 disjoint rects must match fresh full render bit-for-bit (0 under-damage)"
    );
}

#[test]
fn coalesced_damage_above_fifty_five_percent_triggers_full_repaint() {
    // 64 disjoint 74x74 rects spread across 1100x1100 -> >16 spans, coalesced bbox exceeds 55%.
    let (w, h) = (1100u32, 1100u32);
    let s0 = scene_64_disjoint(w as f32, h as f32, 0.2, 74.0, 74.0);
    let s1 = scene_64_disjoint(w as f32, h as f32, 2.3, 74.0, 74.0);

    let mut ren = SoftwareRenderer::new(w, h);
    ren.prepare_scaled(&s0, 1.0, w, h);
    ren.prepare_scaled(&s1, 1.0, w, h);
    assert_eq!(
        ren.last_damage_rects(),
        &[Rect {
            x: 0.0,
            y: 0.0,
            w: w as f32,
            h: h as f32,
        }],
        "coalesced dirty area > 55% must escalate to full viewport repaint"
    );
}

#[test]
fn shadow_and_backdrop_blur_halos_expand_damage_with_pixel_parity() {
    let (w, h) = (320u32, 240u32);
    let make_scene = |shadow_alpha: f32, quad_col: [f32; 4]| {
        let cmds = vec![
            PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: w as f32,
                    h: h as f32,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid([0.08, 0.09, 0.11, 1.0])),
                stroke: None,
            },
            PaintCmd::Shadow {
                rect: Rect {
                    x: 100.0,
                    y: 70.0,
                    w: 60.0,
                    h: 60.0,
                },
                radius: [8.0; 4],
                offset: [4.0, 6.0],
                blur: 14.0,
                spread: 2.0,
                color: Color::from_rgba8(10, 200, 140, (shadow_alpha * 255.0) as u8),
                inset: false,
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 100.0,
                    y: 70.0,
                    w: 60.0,
                    h: 60.0,
                },
                radius: [8.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(quad_col)),
                stroke: None,
            },
            PaintCmd::BackdropBlur {
                rect: Rect {
                    x: 130.0,
                    y: 90.0,
                    w: 80.0,
                    h: 50.0,
                },
                radius: [6.0; 4],
                blur_px: 8.0,
                tint: Color::from_rgba8(20, 30, 50, 90),
            },
        ];
        let node_count = cmds.len();
        ResolvedScene {
            commands: cmds,
            node_count,
            keyed: Vec::new(),
            groups: Vec::new(),
        }
    };

    let s0 = make_scene(0.4, [0.9, 0.2, 0.2, 1.0]);
    let s1 = make_scene(0.9, [0.2, 0.4, 0.9, 1.0]);

    let mut partial_ren = SoftwareRenderer::new(w, h);
    let mut partial_px = Pixmap::new(w, h);
    partial_ren.render_scene_scaled(&s0, 1.0, &mut partial_px);
    partial_ren.render_scene_scaled(&s1, 1.0, &mut partial_px);

    let mut full_ren = SoftwareRenderer::new(w, h);
    let mut full_px = Pixmap::new(w, h);
    full_ren.render_scene_scaled(&s1, 1.0, &mut full_px);

    assert_eq!(
        partial_px.data(),
        full_px.data(),
        "shadow + backdrop blur halo partial repaint must match fresh full render bit-for-bit"
    );
}

#[test]
fn dsl_header_overrides_memo_cache_bypass_and_base_restore_match_twin() {
    let builds = Arc::new(AtomicUsize::new(0));
    let (mut memo_ui, mut twin_ui) = (Ui::default(), Ui::default());
    let (mut memo_ren, mut twin_ren) = (
        SoftwareRenderer::new(240, 160),
        SoftwareRenderer::new(240, 160),
    );
    let (mut mp, mut tp) = (Pixmap::new(240, 160), Pixmap::new(240, 160));

    // Exercises common hashed overrides, rare hashed overrides, cache-bypass overrides (style.extra & ElRare),
    // and removal of overrides (restoring original memo base header).
    for step in 0..8usize {
        let make = |ui: &mut Ui, use_memo: bool| {
            let inner = |_ui: &mut Ui| {
                if use_memo {
                    builds.fetch_add(1, Relaxed);
                }
                row([text("Gain").fill(Color::oklch(0.9, 0.01, 250.0))])
                    .pad(4.0)
                    .fill(Color::oklch(0.22, 0.02, 250.0))
                    .radius(4.0)
                    .min_w(40.0)
                    .id("base_chip")
            };
            let base = if use_memo {
                ui.memo(77, 1, inner)
            } else {
                inner(ui)
            };
            let styled = match step {
                // Step 0 & 1: identical common overrides -> memo must stay cached and skip rebuild.
                0 | 1 => base
                    .pad(8.0)
                    .fill(Color::oklch(0.32, 0.08, 190.0))
                    .radius(8.0)
                    .min_w(80.0)
                    .cursor(Cursor::Pointer)
                    .nudge(2.0, -1.0)
                    .tip("gain control")
                    .a11y(A11y::new("Gain", "slider")),
                // Step 2: mutate a common hashed override (different override_key).
                2 => base
                    .pad(10.0)
                    .fill(Color::oklch(0.42, 0.12, 140.0))
                    .radius(10.0)
                    .min_w(96.0)
                    .disabled()
                    .tip("gain muted")
                    .a11y(A11y::new("Gain", "slider")),
                // Step 3: style.extra override -> bypasses override_key cleanly and merges by ref.
                3 => base
                    .stroke(Color::oklch(0.8, 0.15, 60.0), 2.0)
                    .opacity(0.85),
                // Step 4: complex ElRare bypass override (text_size, text_align, axes, line_gap).
                4 => base
                    .text_size(16.0)
                    .text_align(TextAlign::Center)
                    .axes(&[("wght", 600.0)])
                    .line_gap(2.0),
                // Step 5: change complex ElRare bypass value (must re-apply even without hash key).
                5 => base
                    .text_size(18.0)
                    .text_align(TextAlign::End)
                    .axes(&[("wght", 700.0)])
                    .line_gap(4.0),
                // Step 6: remove all outer overrides -> must restore exact original base header!
                6 => base,
                // Step 7: re-apply a common override after full base restore.
                _ => base.pad(6.0).radius(6.0).centered(),
            };
            col([styled])
                .pad(12.0)
                .w(240.0)
                .h(160.0)
                .fill(Color::oklch(0.12, 0.01, 260.0))
        };

        let m_tree = make(&mut memo_ui, true);
        let t_tree = make(&mut twin_ui, false);
        let _ = memo_ui.frame(
            m_tree,
            Some(Size::new(240.0, 160.0)),
            morf::Input::default(),
            1.0 / 60.0,
        );
        let _ = twin_ui.frame(
            t_tree,
            Some(Size::new(240.0, 160.0)),
            morf::Input::default(),
            1.0 / 60.0,
        );

        memo_ren.render_scene_scaled(memo_ui.scene(), 1.0, &mut mp);
        twin_ren.render_scene_scaled(twin_ui.scene(), 1.0, &mut tp);

        assert_eq!(
            mp.data(),
            tp.data(),
            "step {step}: memoized element with outer header overrides must match unmemoized twin bit-for-bit"
        );
        assert_eq!(
            memo_ren.last_damage_rects(),
            twin_ren.last_damage_rects(),
            "step {step}: damage rects must match unmemoized twin"
        );
    }
    assert_eq!(
        builds.load(Relaxed),
        1,
        "memo inner closure must only build once across all 8 outer-override mutations"
    );
}
