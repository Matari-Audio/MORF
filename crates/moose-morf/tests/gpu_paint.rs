//! Path paint on real Vulkan hardware: linear, radial and conic gradients fill the encoder's path tiles with the
//! colour `Gradient::sample` gives at each pixel centre. The oracle samples the stops directly; the GPU reads the
//! encoder's 256-texel ramp row, so the budget is the colour change across one texel plus half-float storage.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::vector::{ColorStop, Draw, Gradient, Paint, Path};
use morf::geometry::{Point, Rect};
use morf::{PaintCmd, ResolvedScene};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

#[test]
fn vulkan_path_gradients_match_the_cpu_gradient_sample() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: path gradient check skipped");
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let (w, h) = (96u32, 72u32);
    // Whole-pixel edges: every pixel inside is wholly covered, so it shows the paint itself.
    let area = Rect {
        x: 6.0,
        y: 5.0,
        w: 84.0,
        h: 62.0,
    };
    let stops = vec![
        ColorStop {
            offset: 0.0,
            rgba: [0.95, 0.9, 0.3, 1.0],
        },
        ColorStop {
            offset: 0.45,
            rgba: [0.9, 0.15, 0.5, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.1, 0.4, 0.95, 1.0],
        },
    ];
    // The ramp's resolution: the largest colour step between adjacent texels (a linear ramp over 255 px samples t = k / 255).
    let axis = Gradient::Linear {
        start: Point::new(0.0, 0.0),
        end: Point::new(255.0, 0.0),
        stops: stops.clone().into(),
    };
    let texel = (0..255)
        .map(|k| {
            let (a, b) = (
                axis.sample(Point::new(k as f32, 0.0)),
                axis.sample(Point::new(k as f32 + 1.0, 0.0)),
            );
            (0..4).map(|i| (a[i] - b[i]).abs()).fold(0.0f32, f32::max)
        })
        .fold(0.0f32, f32::max);
    // Half-float storage, once in the ramp and once in the target.
    let bound = texel + 2.0 / 1024.0;
    let grads = [
        (
            "linear",
            Gradient::Linear {
                start: Point::new(10.0, 60.0),
                end: Point::new(85.0, 12.0),
                stops: stops.clone().into(),
            },
        ),
        (
            "radial",
            Gradient::Radial {
                center: Point::new(40.0, 30.0),
                radius: 38.0,
                stops: stops.clone().into(),
            },
        ),
        (
            "conic",
            Gradient::Conic {
                center: Point::new(50.0, 38.0),
                start_angle: 0.7,
                stops: stops.into(),
            },
        ),
    ];
    for (name, g) in grads {
        let mut path = Path::new();
        path.rect(area);
        let scene = ResolvedScene {
            keyed: Vec::new(),
            node_count: 1,
            commands: vec![PaintCmd::Draw(Draw::fill(path, Paint::Gradient(g.clone())))],
            groups: Vec::new(),
        };
        let mut enc = GpuSceneEncoder::new();
        enc.encode(&scene, 1.0, [w, h], None);
        assert!(enc.is_complete());
        let mut scratch = Vec::new();
        let ups = ramp_atlas_uploads(
            enc.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut scratch,
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [w, h],
            clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
            shaders: &[],
        };
        assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
        let got: Vec<[f32; 4]> = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback");
        let (mut worst, mut at) = (0.0f32, (0, 0));
        for y in area.y as u32..(area.y + area.h) as u32 {
            for x in area.x as u32..(area.x + area.w) as u32 {
                let want = g.sample(Point::new(x as f32 + 0.5, y as f32 + 0.5));
                let e = (0..4)
                    .map(|i| (got[(y * w + x) as usize][i] - want[i]).abs())
                    .fold(0.0f32, f32::max);
                if e > worst {
                    (worst, at) = (e, (x, y));
                }
            }
        }
        eprintln!("{name}: worst |err| {worst:.5} at {at:?} (bound {bound:.5})");
        assert!(
            worst <= bound,
            "{name}: pixel {at:?} is off the sampled gradient by {worst} (bound {bound})"
        );
    }
}
#[test]
fn vulkan_and_cpu_hit_only_paths_leave_pixels_unchanged() {
    use morf::SoftwareRenderer;
    let (w, h) = (64u32, 48u32);
    let bg_rgba = [0.22_f32, 0.35, 0.58, 1.0];
    let mut bg = Path::new();
    bg.rect(Rect {
        x: 0.0,
        y: 0.0,
        w: w as f32,
        h: h as f32,
    });
    let mut hit_rect = Path::new();
    hit_rect.rect(Rect {
        x: 10.0,
        y: 8.0,
        w: 40.0,
        h: 30.0,
    });

    let base_scene = ResolvedScene {
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![PaintCmd::Draw(Draw::fill(
            bg.clone(),
            Paint::Solid(bg_rgba),
        ))],
        groups: Vec::new(),
    };
    let with_hit_scene = ResolvedScene {
        keyed: Vec::new(),
        node_count: 1,
        commands: vec![
            PaintCmd::Draw(Draw::fill(bg, Paint::Solid(bg_rgba))),
            PaintCmd::Draw(Draw::Hit {
                path: hit_rect,
                tag: "interactive-zone".into(),
            }),
        ],
        groups: Vec::new(),
    };

    // CPU renderer oracle: hit-only path must change zero pixels.
    let mut cpu_base = SoftwareRenderer::new(w, h);
    let mut cpu_hit = SoftwareRenderer::new(w, h);
    let mut pm_base = morf::Pixmap::new(w, h);
    let mut pm_hit = morf::Pixmap::new(w, h);
    cpu_base.render_scene(&base_scene, &mut pm_base);
    cpu_hit.render_scene(&with_hit_scene, &mut pm_hit);
    assert_eq!(
        pm_base.data(),
        pm_hit.data(),
        "CPU renderer must paint nothing for Draw::Hit"
    );

    // Vulkan GPU renderer: hit-only path must also change zero pixels.
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(std::env::var_os("MORF_REQUIRE_GPU").is_none());
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let mut render_vk = |scene: &ResolvedScene| -> Vec<[f32; 4]> {
        let mut enc = GpuSceneEncoder::new();
        enc.encode(scene, 1.0, [w, h], None);
        assert!(enc.is_complete());
        let mut scratch = Vec::new();
        let ups = ramp_atlas_uploads(
            enc.ramp_atlas_mut(),
            AtlasTextureId::COLOR_RAMP,
            &mut scratch,
        );
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: enc.prims(),
            styles: enc.styles(),
            atlas_uploads: &ups,
            viewport: [w, h],
            clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
            shaders: &[],
        };
        assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
        p.vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback")
    };
    let vk_base = render_vk(&base_scene);
    let vk_hit = render_vk(&with_hit_scene);
    assert_eq!(
        vk_base, vk_hit,
        "Vulkan GPU renderer must paint nothing for Draw::Hit"
    );
}

#[test]
fn vulkan_and_cpu_box_gradients_and_concave_weld_match_oracle() {
    use morf::SoftwareRenderer;
    use morf::prelude::*;
    use morf::raw::*;
    let (w, h) = (140u32, 96u32);
    let stops = [
        ColorStop {
            offset: 0.0,
            rgba: [0.92, 0.18, 0.36, 1.0],
        },
        ColorStop {
            offset: 1.0,
            rgba: [0.12, 0.45, 0.88, 1.0],
        },
    ];
    let fill_paint = Paint::Gradient(Gradient::box_linear(180.0, stops));
    let mut ui = Ui::default();
    let body = block(100.0, 80.0);
    let tab = block(30.0, 32.0).align_self(Align::Start);
    let welded = row([body, tab])
        .gap(0.0)
        .align(Align::Stretch)
        .union_weld()
        .radius(4.0)
        .concave_radius(10.0)
        .fill(Fill::Paint(Box::new(fill_paint)))
        .clip();
    let root = stack([welded])
        .w(w as f32)
        .h(h as f32)
        .fill(Color::from_rgba8(16, 16, 20, 255))
        .radius(0.0);
    ui.frame(
        root,
        Some(Size::new(w as f32, h as f32)),
        Input::default(),
        1.0 / 60.0,
    )
    .expect("frame");
    let scene = ui.scene().clone();

    // CPU render check: concave shoulder (101, 33) is filled, deep cutout (120, 64) is background,
    // and vertical BoxLinear gradient shifts from red-dominant near top to blue-dominant near bottom.
    let mut cpu = SoftwareRenderer::new(w, h);
    let mut pm = morf::Pixmap::new(w, h);
    cpu.render_scene(&scene, &mut pm);
    let px = |x: u32, y: u32| -> [u8; 4] { pm.pixel(x, y) };
    let top = px(50, 8);
    let bot = px(50, 72);
    let shoulder = px(101, 33);
    let cutout = px(120, 64);
    let resolved_g = Gradient::box_linear(180.0, stops).resolve_in_rect(0.0, 0.0, 130.0, 80.0);
    let to_srgb8 = |v: f32| -> u8 {
        let s = if v <= 0.003_130_8 {
            12.92 * v
        } else {
            1.055 * v.clamp(0.0, 1.0).powf(1.0 / 2.4) - 0.055
        };
        (s.clamp(0.0, 1.0) * 255.0).round() as u8
    };
    let want_top = resolved_g.sample(Point::new(50.5, 8.5)).map(to_srgb8);
    let want_bot = resolved_g.sample(Point::new(50.5, 72.5)).map(to_srgb8);
    for ch in 0..3 {
        assert!(
            (i16::from(top[ch]) - i16::from(want_top[ch])).abs() <= 3,
            "CPU top ch {ch}: got {top:?} vs oracle {want_top:?}"
        );
        assert!(
            (i16::from(bot[ch]) - i16::from(want_bot[ch])).abs() <= 3,
            "CPU bot ch {ch}: got {bot:?} vs oracle {want_bot:?}"
        );
    }
    assert!(
        shoulder[0] > 60 || shoulder[2] > 60,
        "CPU concave fillet shoulder (101,33) must be filled by gradient, got {shoulder:?}"
    );
    assert!(
        (i16::from(cutout[0]) - 16).abs() <= 2 && (i16::from(cutout[2]) - 20).abs() <= 2,
        "CPU cutout (120,64) must remain background, got {cutout:?}"
    );

    // Vulkan GPU render check for the exact same resolved scene.
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(std::env::var_os("MORF_REQUIRE_GPU").is_none());
        return;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    let mut enc = GpuSceneEncoder::new();
    enc.encode(&scene, 1.0, [w, h], None);
    assert!(enc.is_complete());
    let mut scratch = Vec::new();
    let ups = ramp_atlas_uploads(
        enc.ramp_atlas_mut(),
        AtlasTextureId::COLOR_RAMP,
        &mut scratch,
    );
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: enc.prims(),
        styles: enc.styles(),
        atlas_uploads: &ups,
        viewport: [w, h],
        clear_color: Some(enc.cover().unwrap_or([0.0; 4])),
        shaders: &[],
    };
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    let got: Vec<[f32; 4]> = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    let vk_px = |x: u32, y: u32| got[(y * w + x) as usize];
    let g_top = vk_px(50, 8);
    let g_bot = vk_px(50, 72);
    let g_shoulder = vk_px(101, 33);
    let g_cutout = vk_px(120, 64);
    let want_g_top = resolved_g.sample(Point::new(50.5, 8.5));
    let want_g_bot = resolved_g.sample(Point::new(50.5, 72.5));
    for ch in 0..3 {
        assert!(
            (g_top[ch] - want_g_top[ch]).abs() <= 0.02,
            "GPU top ch {ch}: got {g_top:?} vs oracle {want_g_top:?}"
        );
        assert!(
            (g_bot[ch] - want_g_bot[ch]).abs() <= 0.02,
            "GPU bot ch {ch}: got {g_bot:?} vs oracle {want_g_bot:?}"
        );
    }
    assert!(
        g_shoulder[0] > 0.1 || g_shoulder[2] > 0.1,
        "GPU concave fillet shoulder (101,33) must be filled, got {g_shoulder:?}"
    );
    assert!(
        g_cutout[0] < 0.03 && g_cutout[2] < 0.03,
        "GPU cutout (120,64) must remain background, got {g_cutout:?}"
    );
}
