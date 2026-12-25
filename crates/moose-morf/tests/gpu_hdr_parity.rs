//! GPU-vs-CPU parity for `Color::emissive(gain)` / `LinearRgba::with_hdr(gain)`,
//! HDR C1 soft highlight roll-off (> 0.95), exposure scaling, and 3-level Dual-Kawase bloom.
//!
//! Independent oracle: Vulkan `post.frag` read back via `VulkanDevice::read_present_rgba8()`
//! vs CPU `LinearFramebuffer::to_hdr_srgb_rgba8()` / `SoftwareRenderer::set_hdr_present()`.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use moose_morf::GpuSceneEncoder;
use morf::geometry::Point;
use morf::geometry::vector::{ColorStop, Gradient, Paint};
use morf::gpu::HdrPresentConfig;
use morf::theme::Color;
use morf::{PaintCmd, Pixmap, Rect, ResolvedScene, SoftwareRenderer};
use morf_hal_native::ffi_executors::PresentConfig;
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    ramp_atlas_uploads,
};

fn presenter() -> Option<GpuPresenter> {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return None;
    }
    p.register_atlas(AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP))
        .expect("ramp");
    Some(p)
}

#[test]
fn color_emissive_and_cpu_hdr_present_bloom_match_vulkan() {
    // 1. Verify Color::emissive(gain) / LinearRgba::with_hdr(gain) API, mix, and round-trip.
    let base = Color::oklch(0.75, 0.16, 210.0);
    let glow = base.emissive(3.0);
    assert_eq!(base.hdr_gain(), 1.0);
    assert_eq!(glow.hdr_gain(), 3.0);
    let base_lin = base.to_linear_rgba();
    let glow_lin = glow.to_linear_rgba();
    assert!((glow_lin.r - base_lin.r * 3.0).abs() < 1e-5);
    assert!((glow_lin.g - base_lin.g * 3.0).abs() < 1e-5);
    assert!((glow_lin.b - base_lin.b * 3.0).abs() < 1e-5);
    assert_eq!(glow_lin.a, base_lin.a);
    assert_eq!(base_lin.with_hdr(3.0), glow_lin);
    let rt = Color::from_linear_rgba(glow_lin).to_linear_rgba();
    assert!(
        (rt.r - glow_lin.r).abs() < 1e-3
            && (rt.g - glow_lin.g).abs() < 1e-3
            && (rt.b - glow_lin.b).abs() < 1e-3
    );
    let mid = base.mix(glow, 0.5);
    assert!((mid.hdr_gain() - 2.0).abs() < 1e-5);
    assert_eq!(glow.with_alpha(0.5).hdr_gain(), 3.0);

    // 2. Scene with an emissive solid quad + emissive gradient quad on dark background.
    let Some(mut p) = presenter() else {
        return;
    };
    let (w, h) = (128u32, 128u32);
    let bg = [0.02, 0.02, 0.03, 1.0];
    let emissive_solid = Color::oklch(0.8, 0.18, 195.0)
        .emissive(3.5)
        .to_linear_rgba()
        .to_array();
    let emissive_grad = Gradient::linear(
        Point::new(72.0, 24.0),
        Point::new(108.0, 104.0),
        vec![
            ColorStop {
                offset: 0.0,
                rgba: Color::oklch(0.5, 0.1, 260.0).to_linear_rgba().to_array(),
            },
            ColorStop {
                offset: 1.0,
                rgba: Color::oklch(0.85, 0.16, 45.0)
                    .emissive(4.0)
                    .to_linear_rgba()
                    .to_array(),
            },
        ],
    );
    let scene = ResolvedScene {
        keyed: Vec::new(),
        groups: Vec::new(),
        node_count: 3,
        commands: vec![
            PaintCmd::Quad {
                rect: Rect {
                    x: 0.0,
                    y: 0.0,
                    w: 128.0,
                    h: 128.0,
                },
                radius: [0.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(bg)),
                stroke: None,
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 24.0,
                    y: 32.0,
                    w: 32.0,
                    h: 64.0,
                },
                radius: [6.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Solid(emissive_solid)),
                stroke: None,
            },
            PaintCmd::Quad {
                rect: Rect {
                    x: 72.0,
                    y: 24.0,
                    w: 36.0,
                    h: 80.0,
                },
                radius: [6.0; 4],
                squircle_n: 2.0,
                fill: Some(Paint::Gradient(emissive_grad)),
                stroke: None,
            },
        ],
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

    let cases = [
        (
            "hdr-rolloff",
            PresentConfig {
                bloom_intensity: 0.0,
                bloom_threshold: 1.0,
                exposure: 1.0,
                dither: false,
                direct: false,
            },
        ),
        (
            "hdr-exposure",
            PresentConfig {
                bloom_intensity: 0.0,
                bloom_threshold: 1.0,
                exposure: 1.4,
                dither: false,
                direct: false,
            },
        ),
        (
            "hdr-bloom",
            PresentConfig {
                bloom_intensity: 0.6,
                bloom_threshold: 1.0,
                exposure: 1.0,
                dither: false,
                direct: false,
            },
        ),
        (
            "hdr-bloom-dither",
            PresentConfig {
                bloom_intensity: 0.5,
                bloom_threshold: 1.0,
                exposure: 1.0,
                dither: true,
                direct: false,
            },
        ),
    ];

    for (name, gcfg) in cases {
        p.set_present_config(Some(gcfg));
        let receipt = p
            .submit_frame(&GpuFrame {
                damage: FrameDamage::Full,
                prims: enc.prims(),
                styles: enc.styles(),
                atlas_uploads: &ups,
                viewport: [w, h],
                clear_color: Some(enc.cover().unwrap_or(bg)),
                shaders: &[],
            })
            .expect("submit");
        assert!(
            receipt.hardware_dispatched,
            "{name}: not hardware dispatched"
        );
        assert!(
            !receipt.direct,
            "{name}: emissive scene must take HDR target path, not direct 8-bit bypass"
        );
        let gpu = p
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("read_present");

        let mut sw = SoftwareRenderer::new(w, h);
        sw.set_hdr_present(Some(HdrPresentConfig {
            bloom_intensity: gcfg.bloom_intensity,
            bloom_threshold: gcfg.bloom_threshold,
            exposure: gcfg.exposure,
            dither: gcfg.dither,
        }));
        let mut pix = Pixmap::new(w, h);
        sw.render_scene(&scene, &mut pix);
        let cpu = pix.data();

        assert_eq!(gpu.len(), cpu.len());
        let mut max_diff = 0u8;
        let mut bloom_halo_px = 0usize;
        for i in (0..gpu.len()).step_by(4) {
            let (px, py) = ((i / 4) as u32 % w, (i / 4) as u32 / w);
            for k in 0..4 {
                max_diff = max_diff.max(gpu[i + k].abs_diff(cpu[i + k]));
            }
            // Check halo pixels strictly outside the solid emissive quad (x in 14..22, y in 40..88).
            if (14..22).contains(&px) && (40..88).contains(&py) && cpu[i + 1] > 45 {
                bloom_halo_px += 1;
            }
        }
        assert!(
            max_diff <= 3,
            "{name}: CPU HDR present diverged from Vulkan post.frag (max_diff={max_diff}/255)"
        );
        if gcfg.bloom_intensity > 0.0 {
            assert!(
                bloom_halo_px > 50,
                "{name}: expected visible CPU bloom halo around emissive quad, got {bloom_halo_px} px"
            );
        }
    }
}
