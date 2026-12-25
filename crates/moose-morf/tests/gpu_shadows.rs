//! GPU-vs-CPU parity for analytical 2D `erf` drop and inset shadows across random per-corner radii,
//! spreads, offsets, blurs (including 0 = crisp), inset/outset, and multi-shadow `Elevation` stacks
//! at 1x and 2x scale. Oracle: CPU `LinearFramebuffer::composite_shadow` (`morf-gpu`).
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::dsl::{Elevation, ShadowList, ShadowSpec, Style};
use morf::gpu::PrimitiveKind;
use morf::gpu::compositor::LinearFramebuffer;
use morf::prelude::*;
use morf::raw::*;
use morf_hal_native::{FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter};

struct Rng(u64);
impl Rng {
    fn next_u32(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }
    fn f32(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (self.next_u32() as f32 / u32::MAX as f32) * (hi - lo)
    }
}

fn live_vulkan() -> Option<GpuPresenter> {
    let p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 adapter"
        );
        return None;
    }
    Some(p)
}

fn render_gpu(
    p: &mut GpuPresenter,
    scene: &ResolvedScene,
    s: f32,
    w: u32,
    h: u32,
) -> (GpuSceneEncoder, Vec<[f32; 4]>) {
    let mut enc = GpuSceneEncoder::new();
    enc.encode(scene, s, [w, h], None);
    assert!(
        enc.is_complete(),
        "shadow scene must encode completely on GPU"
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &[],
        viewport: [w, h],
        clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    let px = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    (enc, px)
}

fn render_cpu(scene: &ResolvedScene, s: f32, w: u32, h: u32) -> LinearFramebuffer {
    let mut fb = LinearFramebuffer::new(w, h);
    let mut clips: Vec<morf::geometry::Rect> = Vec::new();
    for cmd in &scene.commands {
        match cmd {
            PaintCmd::PushClip(r) => {
                let sr = morf::geometry::Rect {
                    x: r.x * s,
                    y: r.y * s,
                    w: r.w * s,
                    h: r.h * s,
                };
                clips.push(sr);
                fb.set_clip_rect(Some(sr));
            }
            PaintCmd::PopClip => {
                clips.pop();
                fb.set_clip_rect(clips.last().copied());
            }
            PaintCmd::Shadow {
                rect,
                radius,
                offset,
                blur,
                spread,
                color,
                inset,
            } => {
                fb.composite_shadow(
                    [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                    radius.map(|v| v * s),
                    [offset[0] * s, offset[1] * s],
                    *blur * s,
                    *spread * s,
                    color.to_linear_rgba(),
                    *inset,
                );
            }
            PaintCmd::Quad {
                rect,
                radius,
                squircle_n,
                fill: Some(paint),
                stroke,
            } => {
                let border = stroke
                    .as_ref()
                    .filter(|b| b.width > 0.0)
                    .map(|b| b.transform(s, s, 0.0, 0.0));
                fb.composite_sdf_quad_paint(
                    [rect.x * s, rect.y * s, rect.w * s, rect.h * s],
                    radius.map(|v| v * s),
                    *squircle_n,
                    &paint.transform(s, s, 0.0, 0.0),
                    border.as_ref(),
                );
            }
            _ => {}
        }
    }
    fb
}

#[test]
fn vulkan_shadows_match_cpu_over_random_params_at_1x_and_2x() {
    let Some(mut p) = live_vulkan() else { return };
    let bound = 3.0 / 1024.0;
    for &scale in &[1.0f32, 2.0f32] {
        let (w, h) = ((260.0 * scale) as u32, (220.0 * scale) as u32);
        let mut rng = Rng(0x5A17_D05E_1337_CAFE ^ ((scale as u64) << 40));
        for case in 0..24 {
            let inset = (case % 2) == 1;
            let rect = Rect {
                x: rng.f32(45.0, 75.0),
                y: rng.f32(40.0, 65.0),
                w: rng.f32(60.0, 120.0),
                h: rng.f32(45.0, 95.0),
            };
            let radius = [
                rng.f32(0.0, 42.0),
                rng.f32(0.0, 42.0),
                rng.f32(0.0, 42.0),
                rng.f32(0.0, 42.0),
            ];
            let offset = [rng.f32(-14.0, 14.0), rng.f32(-14.0, 14.0)];
            // Include blur=0 (crisp), small, medium, and wide blurs; negative, zero, positive, and collapsing spreads.
            let blur = match case % 6 {
                0 => 0.0,
                1 => 0.0,
                _ => rng.f32(1.0, 26.0),
            };
            let spread = match case {
                11 => 60.0,
                13 => -12.0,
                _ => rng.f32(-10.0, 14.0),
            };
            let color = Color::oklcha(
                rng.f32(0.0, 0.6),
                rng.f32(0.0, 0.12),
                rng.f32(0.0, 360.0),
                rng.f32(0.25, 0.95),
            );
            let cmd = PaintCmd::Shadow {
                rect,
                radius,
                offset,
                blur,
                spread,
                color,
                inset,
            };
            let mut commands = Vec::new();
            let clipped = case % 5 == 0;
            if clipped {
                commands.push(PaintCmd::PushClip(Rect {
                    x: 55.0,
                    y: 45.0,
                    w: 140.0,
                    h: 115.0,
                }));
            }
            commands.push(cmd);
            if clipped {
                commands.push(PaintCmd::PopClip);
            }
            let scene = ResolvedScene {
                groups: Vec::new(),
                keyed: Vec::new(),
                node_count: 1,
                commands,
            };
            let (enc, got) = render_gpu(&mut p, &scene, scale, w, h);
            assert!(
                enc.prims()
                    .iter()
                    .all(|q| q.kind() == Some(PrimitiveKind::Shadow))
            );
            let fb = render_cpu(&scene, scale, w, h);
            let (mut worst, mut at, mut painted) = (0.0f32, (0u32, 0u32), 0usize);
            for (i, (g, c)) in got.iter().zip(&fb.pixels).enumerate() {
                painted += usize::from(c[3] > 0.01);
                let e = (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max);
                if e > worst {
                    (worst, at) = (e, (i as u32 % w, i as u32 / w));
                }
            }
            assert!(
                painted > 0,
                "scale={scale} case={case} inset={inset}: oracle painted nothing"
            );
            assert!(
                worst <= bound,
                "scale={scale} case={case} inset={inset} r={radius:?} off={offset:?} blur={blur:.2} spread={spread:.2}: pixel {at:?} err={worst:.5} > {bound:.5}"
            );
        }
    }
}

#[test]
fn multi_shadow_elevation_and_inset_stack_match_cpu_at_1x_and_2x() {
    let Some(mut p) = live_vulkan() else { return };
    // Style::merge preserves inherited shadows when unset and clears when explicitly empty; <=2 stay inline.
    let base = Style::new().elevation(Elevation::Raised);
    let len_of = |s: &Style| {
        s.extra
            .as_ref()
            .and_then(|e| e.shadows.as_ref())
            .map(ShadowList::len)
    };
    assert!(
        base.extra
            .as_ref()
            .and_then(|e| e.shadows.as_ref())
            .is_some_and(ShadowList::is_inline)
    );
    assert_eq!(len_of(&base), Some(2));
    assert_eq!(len_of(&base.clone().merge(Style::new())), Some(2));
    assert_eq!(len_of(&base.merge(Style::new().shadows([]))), Some(0));

    let mut ui = Ui::new(Look::default());
    let el = col![
        block(110.0, 64.0)
            .fill(Color::oklch(0.65, 0.08, 240.0))
            .radii(4.0, 22.0, 10.0, 16.0)
            .elevation(Elevation::Floating)
            .inset_shadow(2.0, 3.0, 8.0, 2.0, Color::oklcha(0.0, 0.0, 0.0, 0.45))
            .inset_shadow(-1.0, -2.0, 4.0, 0.0, Color::oklcha(0.95, 0.0, 0.0, 0.25))
    ]
    .pad(40.0);
    let frame = ui
        .frame(el, Some(Size::new(220.0, 160.0)), Input::default(), 0.016)
        .expect("frame");
    let kinds: Vec<&str> = frame
        .scene
        .commands
        .iter()
        .filter_map(|c| match c {
            PaintCmd::Shadow { inset: false, .. } => Some("drop"),
            PaintCmd::Quad { .. } => Some("quad"),
            PaintCmd::Shadow { inset: true, .. } => Some("inset"),
            _ => None,
        })
        .collect();
    assert_eq!(
        kinds,
        ["drop", "drop", "quad", "inset", "inset"],
        "drop shadows under fill, inset shadows over fill"
    );
    assert_eq!(Elevation::Flat.shadows().len(), 0);
    assert_eq!(Elevation::Halo.shadows().len(), 2);
    assert_eq!(ShadowSpec::soft(8.0).offset, [0.0, 4.0]);

    for &scale in &[1.0f32, 2.0f32] {
        let (w, h) = ((220.0 * scale) as u32, (160.0 * scale) as u32);
        let (_, got) = render_gpu(&mut p, frame.scene, scale, w, h);
        let fb = render_cpu(frame.scene, scale, w, h);
        let worst = got
            .iter()
            .zip(&fb.pixels)
            .map(|(g, c)| (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max))
            .fold(0.0f32, f32::max);
        eprintln!("multi-shadow scale={scale}: worst |err| {worst:.5}");
        assert!(
            worst <= 3.0 / 1024.0,
            "multi-shadow scale={scale}: worst err {worst:.5}"
        );
    }
}

/// Pins the #636 fx-all GPU cost fix: drop-shadow quads stay within the +/-3*sigma integration support
/// (no 3.5*sigma + 1 bloat), outset shadows spend 1 style slot (inset 2), and both the separable
/// rectangular path (r=0) and the symmetric rounded path (fx tile) match the CPU oracle.
#[test]
fn drop_shadow_bounds_and_style_budget_stay_tight() {
    let Some(mut p) = live_vulkan() else { return };
    let (scale, blur, rect) = (
        2.0f32,
        14.0f32,
        Rect {
            x: 40.0,
            y: 40.0,
            w: 110.0,
            h: 72.0,
        },
    );
    let sigma = blur * scale * 0.5;
    let max_pad = (3.0 * sigma).ceil().max(1.0);
    let expected_w = rect.w * scale + 2.0 * max_pad;
    let expected_h = rect.h * scale + 2.0 * max_pad;

    for &(radius, label) in &[([0.0; 4], "separable-rect"), ([12.0; 4], "fx-tile")] {
        let scene = ResolvedScene {
            groups: Vec::new(),
            keyed: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Shadow {
                rect,
                radius,
                offset: [0.0, 6.0],
                blur,
                spread: 0.0,
                color: Color::oklcha(0.0, 0.0, 0.0, 0.55),
                inset: false,
            }],
        };
        let (w, h) = (400u32, 320u32);
        let (enc, got) = render_gpu(&mut p, &scene, scale, w, h);
        assert_eq!(enc.prims().len(), 1, "{label}: single shadow primitive");
        assert_eq!(
            enc.styles().len(),
            1,
            "{label}: outset shadow must use 1 style slot"
        );
        let q = enc.prims()[0].rect_px;
        assert!(
            q[2] <= expected_w && q[3] <= expected_h,
            "{label}: shadow quad {}x{} exceeds 3*sigma bound {expected_w}x{expected_h}",
            q[2],
            q[3]
        );
        let fb = render_cpu(&scene, scale, w, h);
        let worst = got
            .iter()
            .zip(&fb.pixels)
            .map(|(g, c)| (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max))
            .fold(0.0f32, f32::max);
        assert!(worst <= 3.0 / 1024.0, "{label}: GPU-vs-CPU err {worst:.5}");
    }
}
