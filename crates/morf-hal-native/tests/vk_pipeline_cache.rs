//! Verifies on-disk `VkPipelineCache` persistence, warm reload, and `GpuPresenter::warm_shaders`
//! on real Vulkan hardware, reporting cold vs warm device-init + first-frame times.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use std::time::Instant;

use morf_gpu::{GpuPrimitive, GpuStyle, PrimitiveKind};
use morf_hal_native::ffi_executors::{PresentConfig, QUAD_FRAG_SPVASM, assemble_spirv};
use morf_hal_native::{FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter, GpuShader};

fn run_first_frame(shaders: &[GpuShader<'_>], warm_up: bool) -> Option<(f64, f64, usize, usize)> {
    let t_open = Instant::now();
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return None;
    }
    p.set_present_config(Some(PresentConfig::default()));
    if warm_up {
        p.warm_shaders(shaders).expect("warm_shaders");
    }
    let open_ms = t_open.elapsed().as_secs_f64() * 1e3;

    let loaded = p
        .vulkan_device_mut()
        .expect("vk")
        .pipeline_cache_loaded_bytes();
    let live = p.vulkan_device_mut().expect("vk").pipeline_cache_bytes();

    let prims = [GpuPrimitive {
        rect_px: [8.0, 8.0, 64.0, 64.0],
        kind_flags_radius: PrimitiveKind::Quad as u32,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let styles = [GpuStyle {
        fill_linear: [0.3, 0.6, 0.9, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let t_first = Instant::now();
    let r = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.05, 0.05, 0.08, 1.0]),
            shaders,
        })
        .expect("first frame");
    assert!(r.hardware_dispatched);
    let first_ms = t_first.elapsed().as_secs_f64() * 1e3;
    Some((open_ms, first_ms, loaded, live))
}

static CACHE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn vk_pipeline_cache_persists_and_warms_first_frame() {
    let _guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = std::env::temp_dir().join(format!("morf-pso-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    GpuPresenter::set_pipeline_cache_dir(Some(Some(dir.clone())));

    let custom_spv = assemble_spirv(QUAD_FRAG_SPVASM).expect("spv");
    let shaders = [GpuShader {
        id: 0x5eed_cafe_u64,
        spirv: custom_spv.as_slice(),
        msl: "",
        hlsl: "",
    }];

    // 1. Cold run: empty cache dir -> loads 0 bytes, compiles pipelines + warms custom shader, writes cache file.
    let Some((cold_open, cold_first, cold_loaded, cold_live)) = run_first_frame(&shaders, true)
    else {
        GpuPresenter::set_pipeline_cache_dir(None);
        let _ = std::fs::remove_dir_all(&dir);
        return;
    };
    assert_eq!(cold_loaded, 0, "cold run must load 0 cache bytes");
    assert!(
        cold_live > 0,
        "driver must populate non-empty VkPipelineCache data"
    );

    let files: Vec<_> = std::fs::read_dir(&dir)
        .expect("cache dir")
        .filter_map(Result::ok)
        .collect();
    assert_eq!(
        files.len(),
        1,
        "expected 1 persisted pipeline cache file, got {}",
        files.len()
    );
    let disk_bytes = files[0].metadata().expect("meta").len() as usize;
    assert!(
        disk_bytes > 0,
        "persisted pipeline cache file must be non-empty"
    );

    // 2. Warm run: fresh VulkanDevice loads the persisted cache from disk.
    let (warm_open, warm_first, warm_loaded, warm_live) =
        run_first_frame(&shaders, true).expect("warm run");
    assert_eq!(
        warm_loaded, disk_bytes,
        "warm run must load the exact persisted cache bytes"
    );
    assert!(warm_live > 0);
    eprintln!(
        "VK_CACHE cold: open={cold_open:.2}ms first={cold_first:.2}ms (total={:.2}ms) | warm: open={warm_open:.2}ms first={warm_first:.2}ms (total={:.2}ms) | cache={disk_bytes} bytes",
        cold_open + cold_first,
        warm_open + warm_first,
    );

    GpuPresenter::set_pipeline_cache_dir(None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn lazy_pipeline_compilation_defers_unused_variants() {
    let _guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    GpuPresenter::set_pipeline_cache_dir(Some(None));
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        GpuPresenter::set_pipeline_cache_dir(None);
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        return;
    }
    // Zero eager pipelines compiled during device creation.
    assert_eq!(
        p.vulkan_device_mut().expect("vk").compiled_pipeline_count(),
        0,
        "device init must not eagerly compile pipelines"
    );

    // 1. Direct LDR quad-only frame compiles ONLY 1 pipeline (LDR quad) — no stroke, HDR, post, glyph, or present pipelines.
    p.set_present_config(Some(PresentConfig::default()));
    let prims = [GpuPrimitive {
        rect_px: [8.0, 8.0, 64.0, 64.0],
        kind_flags_radius: PrimitiveKind::Quad as u32,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let styles = [GpuStyle {
        fill_linear: [0.25, 0.5, 0.9, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let r = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.05, 0.05, 0.08, 1.0]),
            shaders: &[],
        })
        .expect("ldr frame");
    assert!(r.hardware_dispatched);
    assert_eq!(
        p.vulkan_device_mut().expect("vk").compiled_pipeline_count(),
        1,
        "direct LDR quad frame should compile only 1 pipeline"
    );
    let px = p.read_present_rgba8().expect("readback ldr");
    let at = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 128 + x) * 4;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    let center = at(40, 40);
    let corner = at(2, 2);
    assert!(
        center[2] > 200 && center[0] < 160 && corner[2] < 100,
        "unexpected LDR quad readback: center={center:?} corner={corner:?}"
    );

    // 2. Non-direct HDR + bloom frame lazily compiles HDR quad, bloom post passes, and present pipeline on demand.
    p.set_present_config(Some(PresentConfig {
        direct: false,
        bloom_intensity: 0.4,
        ..PresentConfig::default()
    }));
    let hdr_styles = [GpuStyle {
        fill_linear: [0.3, 0.6, 1.8, 1.0],
        border_linear: [0.0; 4],
        specular_linear: [0.0; 4],
    }];
    let r2 = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &hdr_styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.05, 0.05, 0.08, 1.0]),
            shaders: &[],
        })
        .expect("hdr bloom frame");
    assert!(r2.hardware_dispatched);
    assert_eq!(
        p.vulkan_device_mut().expect("vk").compiled_pipeline_count(),
        5,
        "HDR+bloom frame should lazily add HDR quad + 2 bloom post + present pipelines"
    );
    let px2 = p.read_present_rgba8().expect("readback hdr");
    let c2 = [
        px2[(40 * 128 + 40) * 4],
        px2[(40 * 128 + 40) * 4 + 1],
        px2[(40 * 128 + 40) * 4 + 2],
    ];
    assert!(c2[2] > 220, "expected bright HDR blue center, got {c2:?}");

    GpuPresenter::set_pipeline_cache_dir(None);
}

#[test]
fn a_warmed_device_compiles_nothing_for_built_in_drawing() {
    let _guard = CACHE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    GpuPresenter::set_pipeline_cache_dir(Some(None));
    let mut p = GpuPresenter::probe();
    let Some(warm) = p.core_warmer() else {
        GpuPresenter::set_pipeline_cache_dir(None);
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    };
    std::thread::spawn(warm)
        .join()
        .expect("worker")
        .expect("warm");
    assert!(p.core_warmer().is_none(), "a warm device has no work left");

    let count = |p: &mut GpuPresenter| p.vulkan_device_mut().expect("vk").compiled_pipeline_count();
    let frame = |p: &mut GpuPresenter, blue: f32| {
        let r = p
            .submit_frame(&GpuFrame {
                damage: FrameDamage::Full,
                prims: &[GpuPrimitive {
                    rect_px: [8.0, 8.0, 64.0, 64.0],
                    kind_flags_radius: PrimitiveKind::Quad as u32,
                    style_id: 0,
                    clip_id: 0,
                    payload: 0.0,
                }],
                styles: &[GpuStyle {
                    fill_linear: [0.3, 0.6, blue, 1.0],
                    border_linear: [0.0; 4],
                    specular_linear: [0.0; 4],
                }],
                atlas_uploads: &[],
                viewport: [128, 128],
                clear_color: Some([0.05, 0.05, 0.08, 1.0]),
                shaders: &[],
            })
            .expect("frame");
        assert!(r.hardware_dispatched);
    };
    p.set_present_config(Some(PresentConfig {
        direct: false,
        bloom_intensity: 0.4,
        ..PresentConfig::default()
    }));
    let warmed = count(&mut p);
    frame(&mut p, 1.8);
    // Without a window the output is RGBA, so its present pipeline is the only one missing.
    assert!(count(&mut p) <= warmed + 1, "{warmed} -> {}", count(&mut p));
    GpuPresenter::set_pipeline_cache_dir(None);
}
