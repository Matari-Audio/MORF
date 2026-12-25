//! Cross-OS GPU & window-protocol validation harness (Layers 1–5).
//!
//! Verifies:
//! 1. Headless offscreen rendering + pixel-oracle parity under `MORF_REQUIRE_GPU=1`
//!    (and loud `FfiError::GpuRequired` refusal whenever CPU fallback is disallowed).
//! 2. Surface-lost / invalid-surface / detach-and-recreate resilience without killing the GPU device.
//! 3. Multi-instance presenter isolation across concurrent threads.
//! 4. Win32 `WS_CHILD` 2-second deadlock watchdog (`#[cfg(target_os = "windows")]`).
//! 5. macOS main-thread open & AppKit `NSView` Metal surface contract (`#[cfg(target_os = "macos")]`).

use std::thread;

use morf_gpu::compositor::LinearFramebuffer;
use morf_hal_native::ffi_executors::{FfiError, NativeSurface, PresentConfig};
use morf_hal_native::{
    AdapterFilter, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter, GpuPrimitive, GpuStyle,
    GpuSubmitError, PresentAges, gpu_required,
};

const ORACLE_MAX_CHANNEL_ERR: f32 = 4.0 / 1024.0;
const ROUNDED_QUAD_RADIUS_PX: u32 = 10;

fn srgb8(linear: f32) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let encoded = if c <= 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

fn has_compiled_native_gpu() -> bool {
    cfg!(any(
        all(
            target_os = "linux",
            any(feature = "vulkan", feature = "vulkan-ffi")
        ),
        all(
            target_os = "macos",
            any(feature = "metal", feature = "metal-ffi")
        ),
        all(
            target_os = "windows",
            any(feature = "d3d11", feature = "d3d11-ffi")
        ),
    ))
}

fn solid_quad(rect_px: [f32; 4], radius_px: u32) -> GpuPrimitive {
    GpuPrimitive {
        rect_px,
        kind_flags_radius: radius_px << 24,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }
}

fn plain_style(fill_linear: [f32; 4]) -> GpuStyle {
    GpuStyle {
        fill_linear,
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }
}

fn probe_hardware_or_skip() -> Option<GpuPresenter> {
    let presenter = GpuPresenter::probe();
    if presenter.capabilities().backend == GpuActiveBackend::ParallelCpu {
        assert!(
            !gpu_required(),
            "MORF_REQUIRE_GPU=1 set, but no hardware GPU adapter initialized (backend={:?})",
            presenter.capabilities().backend
        );
        // silent-skip-ok: no hardware GPU adapter on host; MORF_REQUIRE_GPU=1 makes this a hard failure.
        return None;
    }
    Some(presenter)
}

/// Layer 1/4/5: Headless offscreen render + linear & sRGB pixel oracle under `MORF_REQUIRE_GPU=1`.
#[test]
fn headless_offscreen_render_and_pixel_oracle_under_require_gpu() {
    if !has_compiled_native_gpu() {
        let mut cpu = GpuPresenter::probe_with_filter(&AdapterFilter {
            min_vram_bytes: u64::MAX,
            ..AdapterFilter::default()
        });
        assert_eq!(cpu.capabilities().backend, GpuActiveBackend::ParallelCpu);
        cpu.set_require_gpu(true);
        let prims = [solid_quad([16.0, 12.0, 80.0, 60.0], ROUNDED_QUAD_RADIUS_PX)];
        let styles = [plain_style([0.25, 0.55, 0.85, 1.0])];
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 96],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        let err = cpu
            .submit_frame(&frame)
            .expect_err("require_gpu must refuse CPU fallback");
        assert!(
            matches!(err, GpuSubmitError::Ffi(FfiError::GpuRequired(_))),
            "unexpected error: {err:?}"
        );
        return;
    }

    let Some(mut presenter) = probe_hardware_or_skip() else {
        return;
    };
    presenter.set_require_gpu(true);
    presenter.set_present_config(Some(PresentConfig {
        direct: false,
        dither: false,
        bloom_intensity: 0.0,
        ..PresentConfig::default()
    }));

    let (w, h) = (128u32, 96u32);
    let rect = [16.0, 12.0, 80.0, 60.0];
    let fill = [0.25, 0.55, 0.85, 1.0];
    let prims = [solid_quad(rect, ROUNDED_QUAD_RADIUS_PX)];
    let styles = [plain_style(fill)];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &[],
        viewport: [w, h],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };

    let receipt = presenter
        .submit_frame(&frame)
        .expect("native GPU offscreen submit");
    assert!(
        receipt.hardware_dispatched,
        "frame must dispatch to native GPU"
    );
    assert_eq!(receipt.frame_index, 1);

    let got_linear = presenter
        .read_target_linear([w, h])
        .expect("linear target readback");
    assert_eq!(got_linear.len(), (w * h) as usize);

    let mut oracle = LinearFramebuffer::new(w, h);
    oracle.composite_sdf_quad(rect, ROUNDED_QUAD_RADIUS_PX as f32, fill, [0.0; 4], 0.0);
    let (worst_err, worst_idx) = got_linear
        .iter()
        .zip(&oracle.pixels)
        .enumerate()
        .map(|(i, (g, c))| {
            (
                (0..4).map(|k| (g[k] - c[k]).abs()).fold(0.0f32, f32::max),
                i,
            )
        })
        .fold((0.0f32, 0usize), |a, b| if b.0 > a.0 { b } else { a });
    assert!(
        worst_err <= ORACLE_MAX_CHANNEL_ERR,
        "GPU vs CPU linear oracle mismatch at ({}, {}): gpu={:?} cpu={:?} worst={worst_err} > {ORACLE_MAX_CHANNEL_ERR}",
        worst_idx as u32 % w,
        worst_idx as u32 / w,
        got_linear[worst_idx],
        oracle.pixels[worst_idx]
    );

    let got_rgba8 = presenter
        .read_present_rgba8()
        .expect("RGBA8 present readback");
    assert_eq!(got_rgba8.len(), (w * h * 4) as usize);
    let center = ((42 * w + 56) * 4) as usize;
    let corner = ((2 * w + 2) * 4) as usize;
    let want_center = [srgb8(fill[0]), srgb8(fill[1]), srgb8(fill[2])];
    for c in 0..3 {
        assert!(
            got_rgba8[center + c].abs_diff(want_center[c]) <= 2,
            "center pixel ch {c}: got {} want {}",
            got_rgba8[center + c],
            want_center[c]
        );
        assert!(
            got_rgba8[corner + c] <= 2,
            "background corner ch {c} should be black, got {}",
            got_rgba8[corner + c]
        );
    }
}

/// Layer 1–5: Surface-lost, invalid dimensions, detach/recreate & offscreen recovery resilience.
#[test]
fn surface_lost_detach_and_recreate_resilience() {
    // 1. Swapchain present-age recovery model: surface resize / recreate resets all swapchain images to full redraw.
    let mut ages = PresentAges::default();
    let sizes = [
        [640u32, 480],
        [800, 600],
        [1024, 640],
        [320, 240],
        [1280, 720],
    ];
    for extent in sizes {
        ages.reset(3, extent);
        assert_eq!(ages.len(), 3);
        for img in 0..3 {
            assert_eq!(
                ages.present(img, Some([10, 10, 20, 20])),
                [0, 0, extent[0], extent[1]],
                "freshly recreated swapchain image {img} at {extent:?} must redraw full extent"
            );
        }
        // Image 2 was just presented, so a partial frame into image 2 redraws only the new damage rect.
        assert_eq!(ages.present(2, Some([16, 24, 48, 32])), [16, 24, 48, 32]);
        // Image 0 missed images 1..2 ([10..30, 10..30]) plus the new damage ([16..64, 24..56]), so it unions both.
        assert_eq!(ages.present(0, Some([16, 24, 48, 32])), [10, 10, 54, 46]);
        ages.invalidate();
        assert_eq!(
            ages.present(1, Some([16, 24, 48, 32])),
            [0, 0, extent[0], extent[1]]
        );
    }

    // 2. Presenter invalid surface attach rejection & idempotent detach contract.
    let mut dummy_presenter = GpuPresenter::probe_with_filter(&AdapterFilter {
        min_vram_bytes: u64::MAX,
        ..AdapterFilter::default()
    });
    let zero_attach = dummy_presenter.attach_surface(
        NativeSurface::Xlib {
            display: 0,
            window: 0,
        },
        0,
        100,
    );
    assert_eq!(
        zero_attach,
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 100
        })
    );
    let zero_h = dummy_presenter.attach_surface(
        NativeSurface::Win32 {
            hinstance: 0,
            hwnd: 0,
        },
        100,
        0,
    );
    assert_eq!(
        zero_h,
        Err(FfiError::InvalidDimensions {
            width: 100,
            height: 0
        })
    );
    dummy_presenter.detach_surface();
    dummy_presenter.detach_surface();

    // 3. Live GPU resilience: failed attach + double detach + resize must preserve GPU device & pixels.
    if !has_compiled_native_gpu() {
        return;
    }
    let Some(mut presenter) = probe_hardware_or_skip() else {
        return;
    };
    let initial_backend = presenter.capabilities().backend;
    presenter.set_require_gpu(true);
    presenter.set_present_config(Some(PresentConfig {
        direct: false,
        dither: false,
        bloom_intensity: 0.0,
        ..PresentConfig::default()
    }));

    let prim_a = [solid_quad([8.0, 8.0, 80.0, 48.0], 0)];
    let style_a = [plain_style([0.85, 0.15, 0.15, 1.0])];
    let r1 = presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prim_a,
            styles: &style_a,
            atlas_uploads: &[],
            viewport: [96, 64],
            clear_color: Some([0.02, 0.02, 0.02, 1.0]),
            shaders: &[],
        })
        .expect("pre-detach frame");
    assert!(r1.hardware_dispatched);

    // Invalid surface dimensions and redundant detaches must never poison or drop the GPU device.
    assert_eq!(
        presenter.attach_surface(NativeSurface::Metal { ns_view: 0 }, 0, 64),
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 64
        })
    );
    presenter.detach_surface();
    presenter.detach_surface();
    assert_eq!(
        presenter.capabilities().backend,
        initial_backend,
        "surface error/detach must not drop hardware GPU backend"
    );

    let prim_b = [solid_quad([16.0, 16.0, 128.0, 80.0], 0)];
    let style_b = [plain_style([0.1, 0.8, 0.2, 1.0])];
    let r2 = presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prim_b,
            styles: &style_b,
            atlas_uploads: &[],
            viewport: [160, 112],
            clear_color: Some([0.02, 0.02, 0.02, 1.0]),
            shaders: &[],
        })
        .expect("post-detach resized frame");
    assert!(r2.hardware_dispatched);
    presenter.finish().expect("finish after recovery");

    let px = presenter
        .read_present_rgba8()
        .expect("readback after detach+resize");
    assert_eq!(px.len(), 160 * 112 * 4);
    let mid = ((56 * 160 + 80) * 4) as usize;
    assert!(
        px[mid + 1] > 200 && px[mid] < 120 && px[mid + 2] < 150,
        "expected recovered green quad pixel, got {:?}",
        &px[mid..mid + 4]
    );
}

#[test]
fn strokes_in_offset_layers_preserve_device_coordinates() {
    use morf_hal_native::{BlendMode, GpuFrameEffects, GpuLayer, Split};

    if !has_compiled_native_gpu() {
        return;
    }
    let Some(mut presenter) = probe_hardware_or_skip() else {
        return;
    };
    let layer = GpuLayer {
        rect: [40, 30, 16, 16],
        opacity: 1.0,
        blend: BlendMode::SrcOver,
        tail_matrix_vec4: None,
        mask_vec4: None,
        effects_start: 0,
        effects_len: 0,
        clip: None,
    };
    let fx = GpuFrameEffects {
        layers: &[layer],
        layer_splits: &[
            Split::PushLayer { prim: 0, layer: 0 },
            Split::PopLayer { prim: 1, layer: 0 },
        ],
        effect_shaders: &[],
        effect_ops: &[],
        backdrops: &[],
    };
    // One vertical segment inside a 5 × 7 coverage window in root coordinates.
    let styles = [
        plain_style([1.0; 4]),
        GpuStyle {
            fill_linear: [4.0, 2.0, 2.0, 1.0],
            border_linear: [44.5, 33.5, 44.5, 37.5],
            specular_linear: [0.0; 4],
        },
    ];
    for union in [true, false] {
        let stroke = GpuPrimitive::stroke([42.0, 32.0, 5.0, 7.0], 3, 1, false, union, 1, 0, 0, 0);
        let receipt = presenter
            .submit_frame_effects(
                &GpuFrame {
                    damage: FrameDamage::Full,
                    prims: &[stroke],
                    styles: &styles,
                    atlas_uploads: &[],
                    viewport: [80, 64],
                    clear_color: Some([0.0; 4]),
                    shaders: &[],
                },
                &fx,
            )
            .expect("offset stroke");
        assert!(receipt.hardware_dispatched);
        presenter.finish().expect("finish");
        let pixels = presenter.read_target_linear([80, 64]).expect("readback");
        assert!(
            pixels[35 * 80 + 44][3] > 0.9,
            "missing stroke, union={union}"
        );
        assert_eq!(pixels[5 * 80 + 4][3], 0.0, "stroke leaked to root");
        assert_eq!(pixels[35 * 80 + 51][3], 0.0, "coverage exceeded bounds");
    }
}

#[test]
fn strokes_in_nested_offset_layers_preserve_device_coordinates() {
    use morf_hal_native::{BlendMode, GpuFrameEffects, GpuLayer, Split};

    if !has_compiled_native_gpu() {
        return;
    }
    let Some(mut presenter) = probe_hardware_or_skip() else {
        return;
    };
    let layers = [
        GpuLayer {
            rect: [20, 12, 40, 40],
            opacity: 1.0,
            blend: BlendMode::SrcOver,
            tail_matrix_vec4: None,
            mask_vec4: None,
            effects_start: 0,
            effects_len: 0,
            clip: None,
        },
        GpuLayer {
            rect: [40, 30, 16, 16],
            opacity: 1.0,
            blend: BlendMode::SrcOver,
            tail_matrix_vec4: None,
            mask_vec4: None,
            effects_start: 0,
            effects_len: 0,
            clip: None,
        },
    ];
    let fx = GpuFrameEffects {
        layers: &layers,
        layer_splits: &[
            Split::PushLayer { prim: 0, layer: 0 },
            Split::PushLayer { prim: 0, layer: 1 },
            Split::PopLayer { prim: 1, layer: 1 },
            Split::PopLayer { prim: 1, layer: 0 },
        ],
        effect_shaders: &[],
        effect_ops: &[],
        backdrops: &[],
    };
    let styles = [
        plain_style([1.0; 4]),
        GpuStyle {
            fill_linear: [4.0, 2.0, 2.0, 1.0],
            border_linear: [44.5, 33.5, 44.5, 37.5],
            specular_linear: [0.0; 4],
        },
    ];
    for union in [true, false] {
        let stroke = GpuPrimitive::stroke([42.0, 32.0, 5.0, 7.0], 3, 1, false, union, 1, 0, 0, 0);
        let receipt = presenter
            .submit_frame_effects(
                &GpuFrame {
                    damage: FrameDamage::Full,
                    prims: &[stroke],
                    styles: &styles,
                    atlas_uploads: &[],
                    viewport: [80, 64],
                    clear_color: Some([0.0; 4]),
                    shaders: &[],
                },
                &fx,
            )
            .expect("nested offset stroke");
        assert!(receipt.hardware_dispatched);
        presenter.finish().expect("finish");
        let pixels = presenter.read_target_linear([80, 64]).expect("readback");
        assert!(
            pixels[35 * 80 + 44][3] > 0.9,
            "missing nested stroke, union={union}"
        );
        assert_eq!(
            pixels[23 * 80 + 24][3],
            0.0,
            "nested stroke leaked to outer layer"
        );
        assert_eq!(pixels[5 * 80 + 4][3], 0.0, "nested stroke leaked to root");
        assert_eq!(
            pixels[35 * 80 + 51][3],
            0.0,
            "nested coverage exceeded bounds"
        );
    }
}

#[test]
fn negative_origin_clipped_union_stroke_stays_in_bounds() {
    if !has_compiled_native_gpu() {
        return;
    }
    let Some(mut presenter) = probe_hardware_or_skip() else {
        return;
    };
    // Stroke bounding box starts at (-4, -3) with size (12, 11), so clamped window is [0, 0, 8, 8].
    // U-shape with left leg at x=2.5, bottom at y=6.5, right leg at x=6.5.
    // Under the old floor(prim.rect.xy) shift, root x=6.5 wrote to scratch x=10.5 (clipped out!).
    let styles = [
        plain_style([1.0; 4]),
        GpuStyle {
            fill_linear: [4.0, 2.0, 4.0, 3.0],
            border_linear: [2.5, 1.5, 2.5, 6.5],
            specular_linear: [6.5, 6.5, 6.5, 1.5],
        },
    ];
    let stroke = GpuPrimitive::stroke([-4.0, -3.0, 12.0, 11.0], 3, 3, false, true, 1, 0, 0, 0);
    let receipt = presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &[stroke],
            styles: &styles,
            atlas_uploads: &[],
            viewport: [80, 64],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        })
        .expect("negative-origin clipped union stroke");
    assert!(receipt.hardware_dispatched);
    presenter.finish().expect("finish");
    let pixels = presenter.read_target_linear([80, 64]).expect("readback");
    assert!(
        pixels[3 * 80 + 2][3] > 0.9,
        "missing left segment of negative-origin union stroke: {:?}",
        pixels[3 * 80 + 2]
    );
    assert!(
        pixels[3 * 80 + 6][3] > 0.9,
        "missing right segment of negative-origin union stroke (floor(rect.xy) OOB!): {:?}",
        pixels[3 * 80 + 6]
    );
    assert_eq!(
        pixels[20 * 80 + 20][3],
        0.0,
        "stroke leaked outside clipped window"
    );
}

#[test]
fn dry_run_verifier_validates_union_stroke_against_root_bounds() {
    use morf_hal_native::StrokeDraw;
    use morf_hal_native::ffi_executors::{
        DryRunFfiVerifier, FfiExecutor, RenderPassDesc, ScissorRect,
    };

    let mut exec = DryRunFfiVerifier::new(1, 1024);
    exec.begin_render_pass(RenderPassDesc {
        width: 80,
        height: 64,
        clear_color: Some([0.0; 4]),
    })
    .expect("begin");
    exec.set_scissor(ScissorRect {
        x: 0,
        y: 0,
        width: 80,
        height: 64,
    })
    .expect("scissor");
    exec.push_layer(0).expect("push");
    assert!(
        exec.draw_stroke(StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 1,
            union: true,
            batch: false,
            window: [42, 32, 47, 39],
        })
        .is_ok()
    );
    assert_eq!(
        exec.draw_stroke(StrokeDraw {
            prim: 0,
            end_prim: 1,
            target: 0,
            segs: 1,
            union: true,
            batch: false,
            window: [78, 32, 81, 39],
        }),
        Err(FfiError::InvalidDimensions {
            width: 3,
            height: 7
        })
    );
    exec.pop_layer(0).expect("pop");
    exec.end_render_pass().expect("end");
    exec.finish().expect("finish");
}

/// Layer 1–5: Multi-instance isolation across concurrent OS threads (distinct viewports & colors).
#[test]
fn multi_instance_isolation_and_concurrent_presenters() {
    struct InstanceSpec {
        viewport: [u32; 2],
        fill: [f32; 4],
        dominant_channel: usize,
    }

    let specs = [
        InstanceSpec {
            viewport: [64, 64],
            fill: [0.9, 0.05, 0.05, 1.0],
            dominant_channel: 0,
        },
        InstanceSpec {
            viewport: [96, 80],
            fill: [0.05, 0.9, 0.05, 1.0],
            dominant_channel: 1,
        },
        InstanceSpec {
            viewport: [112, 72],
            fill: [0.05, 0.05, 0.9, 1.0],
            dominant_channel: 2,
        },
    ];

    let compiled_gpu = has_compiled_native_gpu();
    let handles: Vec<_> = specs
        .into_iter()
        .enumerate()
        .map(|(idx, spec)| {
            thread::Builder::new()
                .name(format!("morf-hal-instance-{idx}"))
                .spawn(move || {
                    let [w, h] = spec.viewport;
                    let prims = [solid_quad([4.0, 4.0, (w - 8) as f32, (h - 8) as f32], 0)];
                    let styles = [plain_style(spec.fill)];

                    if !compiled_gpu {
                        let mut p = GpuPresenter::probe();
                        assert_eq!(p.capabilities().backend, GpuActiveBackend::ParallelCpu);
                        if gpu_required() {
                            let res = p.submit_frame(&GpuFrame {
                                damage: FrameDamage::Full,
                                prims: &prims,
                                styles: &styles,
                                atlas_uploads: &[],
                                viewport: spec.viewport,
                                clear_color: Some([0.0; 4]),
                                shaders: &[],
                            });
                            assert!(matches!(
                                res,
                                Err(GpuSubmitError::Ffi(FfiError::GpuRequired(_)))
                            ));
                        } else {
                            for step in 1..=3u64 {
                                let r = p
                                    .submit_frame(&GpuFrame {
                                        damage: FrameDamage::Full,
                                        prims: &prims,
                                        styles: &styles,
                                        atlas_uploads: &[],
                                        viewport: spec.viewport,
                                        clear_color: Some([0.0; 4]),
                                        shaders: &[],
                                    })
                                    .expect("concurrent CPU presenter frame");
                                assert_eq!(r.frame_index, step);
                            }
                        }
                        return;
                    }

                    let Some(mut p) = probe_hardware_or_skip() else {
                        return;
                    };
                    p.set_require_gpu(true);
                    p.set_present_config(Some(PresentConfig {
                        direct: false,
                        dither: false,
                        bloom_intensity: 0.0,
                        ..PresentConfig::default()
                    }));

                    for step in 1..=3u64 {
                        let receipt = p
                            .submit_frame(&GpuFrame {
                                damage: FrameDamage::Full,
                                prims: &prims,
                                styles: &styles,
                                atlas_uploads: &[],
                                viewport: spec.viewport,
                                clear_color: Some([0.0; 4]),
                                shaders: &[],
                            })
                            .expect("concurrent native GPU frame");
                        assert!(receipt.hardware_dispatched);
                        assert_eq!(receipt.frame_index, step);
                    }
                    p.finish().expect("concurrent GPU finish");

                    let px = p.read_present_rgba8().expect("concurrent RGBA8 readback");
                    assert_eq!(px.len(), (w * h * 4) as usize);
                    let mid = (((h / 2) * w + (w / 2)) * 4) as usize;
                    let sample = [px[mid], px[mid + 1], px[mid + 2]];
                    for ch in 0..3 {
                        if ch == spec.dominant_channel {
                            assert!(
                                sample[ch] > 210,
                                "instance {idx} expected dominant ch {ch} > 210, got {sample:?}"
                            );
                        } else {
                            assert!(
                                sample[ch] < 90,
                                "instance {idx} cross-talk on ch {ch}: got {sample:?}"
                            );
                        }
                    }
                })
                .expect("spawn concurrent instance thread")
        })
        .collect();

    for handle in handles {
        handle.join().expect("concurrent instance thread panicked");
    }
}

/// Layer 4: Win32 `WS_CHILD` 2-second deadlock watchdog (host-thread + cross-thread `WS_EX_NOPARENTNOTIFY`).
#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod win32_watchdog {
    use core::ffi::c_void;
    use core::ptr::{null, null_mut};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use morf_hal_native::ffi_executors::NativeSurface;
    use morf_hal_native::{GpuActiveBackend, GpuPresenter, gpu_required};

    type Hwnd = *mut c_void;
    type Hinstance = *mut c_void;
    type Handle = *mut c_void;

    const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
    const WS_CHILD: u32 = 0x4000_0000;
    const WS_VISIBLE: u32 = 0x1000_0000;
    const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
    const WS_CLIPCHILDREN: u32 = 0x0200_0000;
    const WS_EX_NOPARENTNOTIFY: u32 = 0x0000_0004;
    const SWP_NOZORDER: u32 = 0x0004;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const PM_REMOVE: u32 = 0x0001;
    const QS_ALLINPUT: u32 = 0x04FF;
    const WAIT_OBJECT_0: u32 = 0x0000_0000;
    const WATCHDOG_TIMEOUT: Duration = Duration::from_secs(2);

    #[repr(C)]
    #[derive(Default)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: Hwnd,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt: Point,
        lprivate: u32,
    }

    impl Msg {
        fn zeroed() -> Self {
            Self {
                hwnd: null_mut(),
                message: 0,
                wparam: 0,
                lparam: 0,
                time: 0,
                pt: Point::default(),
                lprivate: 0,
            }
        }
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateWindowExW(
            ex_style: u32,
            class_name: *const u16,
            window_name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Hwnd,
            menu: *mut c_void,
            instance: Hinstance,
            param: *mut c_void,
        ) -> Hwnd;
        fn DestroyWindow(hwnd: Hwnd) -> i32;
        fn SetWindowPos(
            hwnd: Hwnd,
            insert_after: Hwnd,
            x: i32,
            y: i32,
            cx: i32,
            cy: i32,
            flags: u32,
        ) -> i32;
        fn PeekMessageW(
            msg: *mut Msg,
            hwnd: Hwnd,
            filter_min: u32,
            filter_max: u32,
            remove: u32,
        ) -> i32;
        fn TranslateMessage(msg: *const Msg) -> i32;
        fn DispatchMessageW(msg: *const Msg) -> isize;
        fn MsgWaitForMultipleObjects(
            count: u32,
            handles: *const Handle,
            wait_all: i32,
            millis: u32,
            wake_mask: u32,
        ) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> Hinstance;
        fn CreateEventW(
            attrs: *mut c_void,
            manual_reset: i32,
            initial_state: i32,
            name: *const u16,
        ) -> Handle;
        fn SetEvent(handle: Handle) -> i32;
        fn CloseHandle(handle: Handle) -> i32;
    }

    struct HwndGuard(Hwnd);
    impl Drop for HwndGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was created by `CreateWindowExW` on this thread and is destroyed once.
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
    }

    struct EventGuard(Handle);
    impl Drop for EventGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` came from `CreateEventW` and is closed once.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct SignalOnDrop(Handle);
    impl Drop for SignalOnDrop {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` stays alive until the parent joins the worker thread.
                unsafe {
                    let _ = SetEvent(self.0);
                }
            }
        }
    }

    struct WatchdogGuard {
        done: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl WatchdogGuard {
        fn arm() -> Self {
            let done = Arc::new(AtomicBool::new(false));
            let watchdog_done = Arc::clone(&done);
            let handle = thread::Builder::new()
                .name("win32-ws-child-watchdog".into())
                .spawn(move || {
                    let start = Instant::now();
                    while start.elapsed() < WATCHDOG_TIMEOUT {
                        if watchdog_done.load(Ordering::Acquire) {
                            return;
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                    if !watchdog_done.load(Ordering::Acquire) {
                        eprintln!("FATAL: Win32 WS_CHILD 2s deadlock watchdog tripped");
                        std::process::abort();
                    }
                })
                .expect("spawn Win32 deadlock watchdog");
            Self {
                done,
                handle: Some(handle),
            }
        }
    }

    impl Drop for WatchdogGuard {
        fn drop(&mut self) {
            self.done.store(true, Ordering::Release);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn utf16_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(core::iter::once(0)).collect()
    }

    #[test]
    fn win32_ws_child_2s_deadlock_watchdog() {
        // Probe the GPU presenter before arming the 2s abort watchdog so cold Windows CI
        // WARP / Debug Layer / shader init never consumes the WS_CHILD deadlock budget.
        let mut presenter = GpuPresenter::probe();
        if super::has_compiled_native_gpu()
            && presenter.capabilities().backend == GpuActiveBackend::ParallelCpu
        {
            assert!(
                !gpu_required(),
                "MORF_REQUIRE_GPU=1 set on Windows, but no native D3D/WARP GPU adapter initialized"
            );
        }

        let _watchdog = WatchdogGuard::arm();

        let class_static = utf16_nul("STATIC");
        let parent_title = utf16_nul("MORF Win32 Watchdog Parent");
        let child_title = utf16_nul("MORF Win32 Watchdog Child");

        // SAFETY: `GetModuleHandleW(NULL)` returns the current executable's HINSTANCE.
        let hinstance = unsafe { GetModuleHandleW(null()) };
        assert!(!hinstance.is_null(), "GetModuleHandleW returned null");

        // SAFETY: Creates an invisible top-level host parent HWND using the built-in STATIC class.
        let parent_hwnd = unsafe {
            CreateWindowExW(
                0,
                class_static.as_ptr(),
                parent_title.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                320,
                240,
                null_mut(),
                null_mut(),
                hinstance,
                null_mut(),
            )
        };
        assert!(!parent_hwnd.is_null(), "parent CreateWindowExW failed");
        let _parent_guard = HwndGuard(parent_hwnd);

        // 1. Same-thread host-owned WS_CHILD create, resize, optional surface attach, and destroy.
        let child_style = WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
        // SAFETY: `parent_hwnd` is live on this thread; `WS_EX_NOPARENTNOTIFY` prevents synchronous parent notify.
        let host_child = unsafe {
            CreateWindowExW(
                WS_EX_NOPARENTNOTIFY,
                class_static.as_ptr(),
                child_title.as_ptr(),
                child_style,
                0,
                0,
                160,
                120,
                parent_hwnd,
                null_mut(),
                hinstance,
                null_mut(),
            )
        };
        assert!(
            !host_child.is_null(),
            "host-thread WS_CHILD CreateWindowExW failed"
        );
        let mut host_child_guard = HwndGuard(host_child);
        // SAFETY: `host_child` is live; resize inside parent bounds without activating.
        let moved = unsafe {
            SetWindowPos(
                host_child,
                null_mut(),
                0,
                0,
                200,
                150,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
        };
        assert_ne!(moved, 0, "SetWindowPos on WS_CHILD failed");

        if presenter.capabilities().backend != GpuActiveBackend::ParallelCpu {
            let surface = NativeSurface::Win32 {
                hinstance: hinstance as usize,
                hwnd: host_child as usize,
            };
            presenter
                .attach_surface(surface, 200, 150)
                .expect("attach Win32 WS_CHILD surface");
            presenter.detach_surface();
        }
        host_child_guard.0 = null_mut();
        // SAFETY: `host_child` is owned by this thread and detached from any swapchain.
        assert_ne!(
            unsafe { DestroyWindow(host_child) },
            0,
            "DestroyWindow on host_child failed"
        );

        // 2. Cross-thread WS_CHILD create/destroy with WS_EX_NOPARENTNOTIFY + non-blocking parent message pump.
        // SAFETY: manual-reset unsignalled Win32 event.
        let ev = unsafe { CreateEventW(null_mut(), 1, 0, null()) };
        assert!(!ev.is_null(), "CreateEventW failed");
        let _ev_guard = EventGuard(ev);

        let parent_addr = parent_hwnd as usize;
        let inst_addr = hinstance as usize;
        let ev_addr = ev as usize;
        let worker = thread::Builder::new()
            .name("win32-ws-child-worker".into())
            .spawn(move || {
                let _signal = SignalOnDrop(ev_addr as Handle);
                let cls = utf16_nul("STATIC");
                let ttl = utf16_nul("MORF Worker Child");
                // SAFETY: `parent_addr` remains alive until the parent observes `ev_addr` and joins this worker.
                let hwnd = unsafe {
                    CreateWindowExW(
                        WS_EX_NOPARENTNOTIFY,
                        cls.as_ptr(),
                        ttl.as_ptr(),
                        WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                        0,
                        0,
                        128,
                        96,
                        parent_addr as Hwnd,
                        null_mut(),
                        inst_addr as Hinstance,
                        null_mut(),
                    )
                };
                assert!(!hwnd.is_null(), "worker WS_CHILD CreateWindowExW failed");
                // SAFETY: `hwnd` was created on this worker thread.
                assert_ne!(
                    unsafe { DestroyWindow(hwnd) },
                    0,
                    "worker DestroyWindow failed"
                );
            })
            .expect("spawn Win32 child worker");

        let deadline = Instant::now() + WATCHDOG_TIMEOUT;
        let mut signalled = false;
        while Instant::now() < deadline {
            let rem_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(50) as u32;
            let handles = [ev];
            // SAFETY: `ev` is a valid event handle on this thread; wakes on signal or queued Win32 messages.
            let wait =
                unsafe { MsgWaitForMultipleObjects(1, handles.as_ptr(), 0, rem_ms, QS_ALLINPUT) };
            let mut msg = Msg::zeroed();
            // SAFETY: pumps any cross-thread messages sent to `parent_hwnd` so SendMessage never deadlocks.
            for _ in 0..256 {
                if unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } == 0 {
                    break;
                }
                unsafe {
                    let _ = TranslateMessage(&msg);
                    let _ = DispatchMessageW(&msg);
                }
            }
            if wait == WAIT_OBJECT_0 {
                signalled = true;
                break;
            }
        }
        assert!(
            signalled,
            "cross-thread WS_CHILD worker did not finish within 2s watchdog"
        );
        worker.join().expect("Win32 child worker panicked");
    }
}

// Layer 5 macOS main-thread open & AppKit `NSView` Metal surface contract lives in
// `tests/macos_main_thread.rs` (`harness = false`) so it executes on `pthread_main_np() != 0`.
