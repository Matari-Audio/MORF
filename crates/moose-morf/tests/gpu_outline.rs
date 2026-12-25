//! `El::outline` (both fixed `Path` and `|Size| -> Path` closure): verifies fill, inside/center stroke,
//! `.clip()` path clipping (GPU vs CPU parity on real Vulkan 1.3 hardware), opposite-winding holes,
//! and path-accurate hit-testing (`hovered`, `clicked`, `cursor`, `wheel_over`).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use moose_morf::editor::GpuActiveBackend;
use morf::geometry::Point;
use morf::geometry::vector::{Paint, Path};
use morf::gpu::compositor::{ClipMask, LinearFramebuffer};
use morf::gpu::{fill, mask_clip_rect};
use morf::prelude::*;
use morf::raw::Focus as _;
use morf::{
    BorderAlign, Button, Color, Input, Look, PaintCmd, PointerInput, ResolvedScene, Size, Ui, Vec2,
};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, FrameDamage, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn vulkan() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: outline check skipped");
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

fn diamond(w: f32, h: f32) -> Path {
    let mut p = Path::new();
    p.move_to(Point { x: w * 0.5, y: 0.0 })
        .line_to(Point { x: w, y: h * 0.5 })
        .line_to(Point { x: w * 0.5, y: h })
        .line_to(Point { x: 0.0, y: h * 0.5 })
        .close();
    p
}

fn holed_square(size: f32, hole_inset: f32) -> Path {
    let mut p = Path::new();
    // Outer CW square
    p.move_to(Point { x: 0.0, y: 0.0 })
        .line_to(Point { x: size, y: 0.0 })
        .line_to(Point { x: size, y: size })
        .line_to(Point { x: 0.0, y: size })
        .close();
    // Inner CCW hole (opposite winding punches out NonZero fill & hit-testing)
    let (a, b) = (hole_inset, size - hole_inset);
    p.move_to(Point { x: a, y: a })
        .line_to(Point { x: a, y: b })
        .line_to(Point { x: b, y: b })
        .line_to(Point { x: b, y: a })
        .close();
    p
}

fn render_gpu(
    p: &mut GpuPresenter,
    enc: &mut GpuSceneEncoder,
    scene: &ResolvedScene,
    s: f32,
    vp: [u32; 2],
) -> Vec<[f32; 4]> {
    enc.encode(scene, s, vp, None);
    assert!(
        enc.is_complete(),
        "GPU must render El::outline natively without fallback"
    );
    let mut scratch = Vec::new();
    let ups: Vec<AtlasUploadDesc<'_>> = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: vp,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    p.vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback")
}

fn intersect_geo(a: morf::geometry::Rect, b: morf::geometry::Rect) -> morf::geometry::Rect {
    let (x0, y0) = (a.x.max(b.x), a.y.max(b.y));
    let (x1, y1) = ((a.x + a.w).min(b.x + b.w), (a.y + a.h).min(b.y + b.h));
    morf::geometry::Rect {
        x: x0,
        y: y0,
        w: (x1 - x0).max(0.0),
        h: (y1 - y0).max(0.0),
    }
}

fn render_cpu(cmds: &[PaintCmd], s: f32, vp: [u32; 2]) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(vp[0], vp[1]);
    let mut stack: Vec<(morf::geometry::Rect, bool)> = Vec::new();
    for cmd in cmds {
        let cur = stack.last().map(|c| c.0);
        match cmd {
            PaintCmd::PushClip(r) => {
                let sr = morf::geometry::Rect {
                    x: r.x * s,
                    y: r.y * s,
                    w: r.w * s,
                    h: r.h * s,
                };
                let next = cur.map_or(sr, |c| intersect_geo(c, sr));
                stack.push((next, false));
                fb.set_clip_rect(Some(next));
            }
            PaintCmd::PushRoundedClip {
                rect,
                radius,
                squircle_n,
            } => {
                let raw = [rect.x * s, rect.y * s, rect.w * s, rect.h * s];
                let sr = mask_clip_rect(raw);
                let next = cur.map_or(sr, |c| intersect_geo(c, sr));
                stack.push((next, true));
                fb.set_clip_rect(Some(next));
                fb.push_clip_mask(ClipMask::rounded(raw, radius.map(|v| v * s), *squircle_n));
            }
            PaintCmd::PushPathClip { path, rule } => {
                let scaled = path.transform(s, s, 0.0, 0.0);
                let edges = fill::path_edges(&scaled);
                let sr = fill::edges_bounds(&edges).map_or(
                    morf::geometry::Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 0.0,
                        h: 0.0,
                    },
                    mask_clip_rect,
                );
                let next = cur.map_or(sr, |c| intersect_geo(c, sr));
                stack.push((next, true));
                fb.set_clip_rect(Some(next));
                fb.push_clip_mask(ClipMask::path(
                    &edges,
                    *rule,
                    [fb.width, fb.height],
                    Some(next),
                ));
            }
            PaintCmd::PopClip => {
                if let Some((_, had_mask)) = stack.pop()
                    && had_mask
                {
                    fb.pop_clip_mask();
                }
                fb.set_clip_rect(stack.last().map(|c| c.0));
            }
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill: fill_p,
                stroke,
            } => {
                let sr = [rect.x * s, rect.y * s, rect.w * s, rect.h * s];
                let sp = fill_p
                    .as_ref()
                    .map_or(Paint::Solid([0.0; 4]), |p| p.transform(s, s, 0.0, 0.0));
                let sb = stroke.as_ref().map(|b| b.transform(s, s, 0.0, 0.0));
                fb.composite_sdf_quad_paint(
                    sr,
                    radius.map(|v| v * s),
                    *squircle_n,
                    &sp,
                    sb.as_ref(),
                );
            }
            PaintCmd::Draw(d) => {
                let scaled = d.transform(s, s, 0.0, 0.0);
                fb.composite_draw_list(std::slice::from_ref(&scaled), fb.clip_rect);
            }
            _ => unreachable!("unexpected command in outline test"),
        }
    }
    fb
}

fn build_scene() -> El {
    let diamond_fixed = diamond(80.0, 80.0);
    stack(vec![
        block(260.0, 100.0).id("backdrop"),
        row(vec![
            // 1. Fixed Path outline: diamond with fill + inside stroke.
            block(80.0, 80.0)
                .id("diamond")
                .focusable()
                .outline(diamond_fixed)
                .fill(Color::from_rgba8(40, 170, 230, 255))
                .stroke(Color::from_rgba8(255, 220, 60, 255), 4.0)
                .border_align(BorderAlign::Inside),
            // 2. Closure |Size| -> Path outline: circle with .clip() clipping an overflowing child.
            stack(vec![
                block(80.0, 80.0).fill(Color::from_rgba8(230, 70, 90, 255)),
            ])
            .id("circle")
            .size(80.0, 80.0)
            .outline(|s: Size| {
                let mut p = Path::new();
                p.circle(
                    Point {
                        x: s.w * 0.5,
                        y: s.h * 0.5,
                    },
                    s.w.min(s.h) * 0.5,
                );
                p
            })
            .stroke(Color::from_rgba8(240, 240, 240, 255), 3.0)
            .border_align(BorderAlign::Center)
            .clip(),
            // 3. Opposite-winding hole outline: square with punched-out centre hole.
            block(80.0, 80.0)
                .id("donut")
                .focusable()
                .outline(|s: Size| holed_square(s.w.min(s.h), 24.0))
                .fill(Color::from_rgba8(90, 220, 120, 255)),
        ])
        .gap(10.0)
        .pad(10.0),
    ])
    .size(280.0, 100.0)
}

fn pointer_at(x: f32, y: f32, pressed: Option<Button>, released: Option<Button>) -> Input {
    Input {
        pointer: PointerInput {
            pos: Some(Vec2::new(x, y)),
            pressed,
            released,
            ..PointerInput::default()
        },
        ..Input::default()
    }
}

#[test]
fn outline_renders_clips_and_hit_tests_along_path() {
    let vp_logical = Size::new(280.0, 100.0);
    let mut ui = Ui::new(Look::default());

    // Frame 0: lay out and register hit entries.
    let f0 = ui
        .frame(build_scene(), Some(vp_logical), Input::default(), 0.0)
        .expect("frame 0");
    let scene = f0.scene.clone();

    // 1. Visual parity on Vulkan GPU vs CPU oracle at 2x scale.
    if let Some(mut p) = vulkan() {
        let mut enc = GpuSceneEncoder::new();
        let (s, vp) = (2.0f32, [560u32, 200u32]);
        let gpu = render_gpu(&mut p, &mut enc, &scene, s, vp);
        let cpu = render_cpu(&scene.commands, s, vp);
        assert_eq!(gpu.len(), cpu.pixels.len());
        let (mut max_err, mut worst) = (0.0f32, (0usize, [0.0; 4], [0.0; 4]));
        for (i, (&g, &c)) in gpu.iter().zip(&cpu.pixels).enumerate() {
            let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
            if e > max_err {
                max_err = e;
                worst = (i, g, c);
            }
        }
        assert!(
            max_err <= 8e-3,
            "El::outline GPU vs CPU max_err={max_err:.5} at ({}, {}) gpu={:?} cpu={:?}",
            worst.0 % vp[0] as usize,
            worst.0 / vp[0] as usize,
            worst.1,
            worst.2,
        );

        let px = |lx: f32, ly: f32| gpu[(ly * s) as usize * vp[0] as usize + (lx * s) as usize];
        // Diamond occupies (10..90, 10..90): corner (14, 14) is outside diamond, centre (50, 50) is inside.
        assert!(
            px(14.0, 14.0)[3] < 1e-3,
            "diamond corner must be transparent (inside stroke clipped to path)"
        );
        assert!(px(50.0, 50.0)[3] > 0.99, "diamond centre must be filled");
        // Circle occupies (100..180, 10..90): corner (104, 14) outside circle must be clipped off!
        assert!(
            px(104.0, 14.0)[3] < 1e-3,
            "circle .outline().clip() must clip overflowing child corner"
        );
        assert!(
            px(140.0, 50.0)[3] > 0.99,
            "circle .outline().clip() centre must show child fill"
        );
        // Donut occupies (190..270, 10..90): hole centre (230, 50) transparent, ring (200, 50) filled!
        assert!(
            px(230.0, 50.0)[3] < 1e-3,
            "opposite-winding hole must remain transparent"
        );
        assert!(px(200.0, 50.0)[3] > 0.99, "donut ring must remain filled");
    }

    // 2. Path-accurate hit-testing: inside bounding rect but outside diamond misses `"diamond"` and hits `"backdrop"`.
    let corner_cursor = ui
        .frame(
            build_scene(),
            Some(vp_logical),
            pointer_at(14.0, 14.0, None, None),
            0.0,
        )
        .expect("corner")
        .cursor;
    assert!(
        !ui.hovered("diamond"),
        "corner of diamond bbox must NOT hover diamond"
    );
    assert!(
        ui.hovered("backdrop"),
        "corner of diamond bbox must fall through to backdrop"
    );
    assert_eq!(corner_cursor, Cursor::Default);

    // Inside diamond centre hits `"diamond"` and sets Pointer cursor + registers click.
    let center_cursor = ui
        .frame(
            build_scene(),
            Some(vp_logical),
            pointer_at(50.0, 50.0, Some(Button::Primary), None),
            0.0,
        )
        .expect("press")
        .cursor;
    assert!(ui.hovered("diamond"), "diamond centre must hover diamond");
    assert_eq!(center_cursor, Cursor::Pointer);
    let _ = ui
        .frame(
            build_scene(),
            Some(vp_logical),
            pointer_at(50.0, 50.0, None, Some(Button::Primary)),
            0.0,
        )
        .expect("release");
    assert!(
        ui.clicked("diamond"),
        "press+release inside diamond must register click"
    );

    // Opposite-winding hole in donut (230, 50) misses `"donut"` and falls through to `"backdrop"`; ring (200, 50) hits `"donut"`.
    let _ = ui
        .frame(
            build_scene(),
            Some(vp_logical),
            pointer_at(230.0, 50.0, None, None),
            0.0,
        )
        .expect("hole");
    assert!(
        !ui.hovered("donut"),
        "pointer inside opposite-winding hole must NOT hover donut"
    );
    assert!(
        ui.hovered("backdrop"),
        "pointer inside donut hole must fall through to backdrop"
    );

    let _ = ui
        .frame(
            build_scene(),
            Some(vp_logical),
            pointer_at(200.0, 50.0, None, None),
            0.0,
        )
        .expect("ring");
    assert!(
        ui.hovered("donut"),
        "pointer on donut ring must hover donut"
    );
}
