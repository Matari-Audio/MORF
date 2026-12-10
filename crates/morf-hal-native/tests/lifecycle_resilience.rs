//! Bootstrap lifecycle, fence ring, and crash-sentinel resilience suites
//! (moved out of `src/` so tests do not consume the crate LOC budget).

use morf_hal_native::bootstrap::*;
use morf_hal_native::resilience::*;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

#[test]
fn lifecycle_swapchain_resize_fence_ring_and_shader_plan() {
    assert!(ShaderBuildPlan::morf_next().validate_ssbo_strides().is_ok());
    let mut gpu = NativeGpuLifecycle::new(BackendKind::Mock);
    gpu.initialize(SwapchainConfig::new_srgb(1280, 720, PresentMode::Fifo)).expect("init");
    assert_eq!(gpu.offscreen().expect("offscreen").byte_size(), 1280 * 720 * 8);

    let f1 = gpu.begin_frame().expect("f1");
    assert_eq!(gpu.present_frame(f1.slot_index, f1.epoch, true).expect("present"), LifecycleState::Suboptimal);
    assert_eq!(gpu.recreate_swapchain(1920, 1080).expect("resize"), 2);
    gpu.mark_out_of_date().expect("ood");
    assert!(gpu.begin_frame().is_err());
    assert_eq!(gpu.recreate_swapchain(1600, 900).expect("recover"), 3);
    gpu.destroy();
    assert_eq!(gpu.state(), LifecycleState::Destroyed);

    let mut ring = FenceRing::new();
    let s0 = ring.acquire_next().expect("s0");
    let _ = (ring.acquire_next().expect("s1"), ring.acquire_next().expect("s2"));
    assert!(matches!(ring.acquire_next(), Err(BootstrapError::FenceBusy { slot: 0, epoch: 1 })));
    ring.signal_slot(s0.slot_index, s0.epoch).expect("sig");
    assert_eq!(ring.signal_slot(s0.slot_index, s0.epoch), Err(BootstrapError::InvalidFenceSlot(s0.slot_index)));
    assert_eq!(ring.acquire_next().expect("s3").epoch, 4);
    assert!(SurfaceFormat::Bgra8Unorm.needs_software_srgb() && SurfaceFormat::Rgba8Unorm.needs_software_srgb() && !SurfaceFormat::Bgra8UnormSrgb.needs_software_srgb());
    let unorm_cfg = SwapchainConfig { format: SurfaceFormat::Bgra8Unorm, ..SwapchainConfig::new_srgb(800, 600, PresentMode::Fifo) };
    assert!(unorm_cfg.validate().is_ok() && SwapchainConfig { format: SurfaceFormat::Rgba16FloatLinear, ..unorm_cfg }.validate().is_err());
}

fn fp(version: &str) -> DriverFingerprint {
    DriverFingerprint { backend: "vulkan".into(), vendor_id: 0x10de, device_id: 0x2684, driver_version: version.into() }
}
struct StubPinner(bool);
impl ImagePinPort for StubPinner { fn pin_current_image(&self) -> bool { self.0 } }

#[test]
fn sentinel_probe_promotion_driver_update_and_file_store() {
    let (mut s, d) = (CrashSentinel::new(MemSentinelStore::new()), fp("550.54.14"));
    assert_eq!((s.probe(&d, || Ok::<_, &str>(42)), s.store().read(&d.key())), (Ok(42), MarkerState::Clean));

    let mut store = MemSentinelStore::new();
    store.write(&d.key(), MarkerState::InFlight).expect("write");
    let mut s2 = CrashSentinel::new(store);
    assert!(s2.is_tripped(&d));
    assert_eq!(s2.probe(&d, || Ok::<_, ()>(1)), Err(ProbeError::AlreadyTripped));

    let d_new = fp("555.42.02");
    assert!(!s2.is_tripped(&d_new));
    assert_eq!(s2.probe(&d_new, || Ok::<_, ()>("ready")), Ok("ready"));

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let dir = std::env::temp_dir().join(format!("morf_resilience_{}_{nanos}", std::process::id()));
    let mut fstore = FileSentinelStore::new(&dir);
    fstore.write(&d.key(), MarkerState::InFlight).expect("file inflight");
    let mut fs_sentinel = CrashSentinel::new(fstore);
    assert!(fs_sentinel.is_tripped(&d) && dir.join(format!("{}.tripped", d.key())).exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn presentation_policy_and_image_pin_port() {
    use FallbackReason::*;
    assert_eq!(PresentationPolicy::select(true, true, true, "vulkan"), PresentationPath::SoftwareCpuFallback(UserForcedSoftware));
    assert_eq!(PresentationPolicy::select(false, false, true, "vulkan"), PresentationPath::SoftwareCpuFallback(SentinelTripped));
    assert_eq!(PresentationPolicy::select(false, false, false, "vulkan"), PresentationPath::SoftwareCpuFallback(NoHardwareAdapter));
    assert_eq!(PresentationPolicy::select(false, true, false, ""), PresentationPath::SoftwareCpuFallback(LegacyDriverTier1));
    assert_eq!(PresentationPolicy::select(false, true, false, "metal"), PresentationPath::Hardware("metal"));
    assert_eq!((evaluate_thread_detach(&StubPinner(true)), evaluate_thread_detach(&StubPinner(false))), (DetachDecision::SafeToDetach, DetachDecision::MustJoinSynchronously));
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn size_classed_post_output_reuses_image_and_matches_oracle() {
    use morf_gpu::{GpuPrimitive, GpuStyle};
    use morf_hal_native::ffi_executors::PresentConfig;
    use morf_hal_native::{FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter};
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(std::env::var_os("MORF_REQUIRE_GPU").is_none(), "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter");
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }
    let srgb8 = |c: f32| -> u8 { let c = c.clamp(0.0, 1.0); ((if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 }) * 255.0).round() as u8 };
    let plain = PresentConfig { bloom_intensity: 0.0, dither: false, ..PresentConfig::default() };
    p.set_present_config(Some(plain));
    let (bg, fg) = ([0.04f32, 0.06, 0.09, 1.0], [0.8f32, 0.25, 0.1, 1.0]);
    let (bg8, fg8) = ([srgb8(bg[0]), srgb8(bg[1]), srgb8(bg[2])], [srgb8(fg[0]), srgb8(fg[1]), srgb8(fg[2])]);
    let draw = |p: &mut GpuPresenter, vp: [u32; 2], fill: [f32; 4]| -> Vec<u8> {
        let [w, h] = vp;
        let q = GpuPrimitive { rect_px: [(w - 24) as f32, (h - 16) as f32, 20.0, 12.0], ..GpuPrimitive::default() };
        let st = GpuStyle { fill_linear: fill, ..GpuStyle::default() };
        let frame = GpuFrame { damage: FrameDamage::Full, prims: &[q], styles: &[st], atlas_uploads: &[], viewport: vp, clear_color: Some(bg), shaders: &[] };
        assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
        p.vulkan_device_mut().expect("vk").read_present_rgba8().expect("readback")
    };
    let check_plain = |vp: [u32; 2], px: &[u8]| {
        let [w, h] = vp;
        assert_eq!(px.len(), (w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= w - 24 && x < w - 4 && y >= h - 16 && y < h - 4;
                let want = if inside { fg8 } else { bg8 };
                let o = ((y * w + x) * 4) as usize;
                for c in 0..3 { assert!(px[o + c].abs_diff(want[c]) <= 1, "vp {vp:?} ({x},{y}) ch {c}: got {} want {}", px[o + c], want[c]); }
            }
        }
    };

    // Resizes inside one 256 px size class reuse the offscreen output image and keep post-set generation.
    let px0 = draw(&mut p, [300, 200], fg);
    check_plain([300, 200], &px0);
    let dev = p.vulkan_device_mut().expect("vk");
    let (r0, g0) = (dev.post_output_recreates(), dev.post_generation());
    assert_eq!((r0, dev.post_output_cap()), (1, [512, 256]));
    for vp in [[380, 240], [490, 250], [320, 190]] {
        let px = draw(&mut p, vp, fg);
        check_plain(vp, &px);
        let dev = p.vulkan_device_mut().expect("vk");
        assert_eq!(dev.post_output_recreates(), 1, "post.output recreated within 256 px class at {vp:?}");
        assert_eq!(dev.post_generation(), g0, "post.generation bumped without bloom change at {vp:?}");
        assert_eq!(dev.post_output_cap(), [512, 256]);
    }

    // Crossing the 256 px boundary grows the cap; shrinking below 1/4 area shrinks it.
    let px_big = draw(&mut p, [520, 260], fg);
    check_plain([520, 260], &px_big);
    let dev = p.vulkan_device_mut().expect("vk");
    assert_eq!((dev.post_output_recreates(), dev.post_output_cap()), (2, [768, 512]));

    let px_small = draw(&mut p, [200, 100], fg);
    check_plain([200, 100], &px_small);
    let dev = p.vulkan_device_mut().expect("vk");
    assert_eq!((dev.post_output_recreates(), dev.post_output_cap()), (3, [256, 256]));

    // With bloom enabled the output is allocated at the exact extent (bloom levels sample it 1:1), so each resize
    // recreates the output and the bloom views and bumps post.generation for the post sets.
    let bloom = PresentConfig { bloom_intensity: 0.6, bloom_threshold: 1.0, dither: false, ..plain };
    p.set_present_config(Some(bloom));
    let _ = draw(&mut p, [210, 110], [2.5, 0.5, 0.2, 1.0]);
    let dev = p.vulkan_device_mut().expect("vk");
    let (r_bloom0, g_bloom0) = (dev.post_output_recreates(), dev.post_generation());
    assert_eq!(dev.post_output_cap(), [210, 110], "bloom output must be allocated at the exact extent");
    let px_bloom = draw(&mut p, [240, 120], [2.5, 0.5, 0.2, 1.0]);
    let dev = p.vulkan_device_mut().expect("vk");
    assert_eq!(dev.post_output_cap(), [240, 120], "bloom resize must reallocate the output at the new exact extent");
    assert!(dev.post_output_recreates() > r_bloom0, "bloom resize must recreate post.output");
    assert!(dev.post_generation() > g_bloom0, "bloom resize must bump post.generation for new bloom views");

    let mut oracle = GpuPresenter::probe();
    oracle.set_present_config(Some(bloom));
    let px_oracle = draw(&mut oracle, [240, 120], [2.5, 0.5, 0.2, 1.0]);
    assert_eq!(px_bloom, px_oracle, "resized bloom output must match fresh single-frame oracle");
}
