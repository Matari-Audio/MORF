//! Crash-sentinel resilience and Vulkan post-output size-class suites
//! (moved out of `src/` so tests do not consume the crate LOC budget).

use morf_hal_native::resilience::*;
use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

fn fp(version: &str) -> DriverFingerprint {
    DriverFingerprint {
        backend: "vulkan".into(),
        vendor_id: 0x10de,
        device_id: 0x2684,
        driver_version: version.into(),
    }
}
struct StubPinner(bool);
impl ImagePinPort for StubPinner {
    fn pin_current_image(&self) -> bool {
        self.0
    }
}

#[test]
fn sentinel_probe_promotion_driver_update_and_file_store() {
    let (mut s, d) = (CrashSentinel::new(MemSentinelStore::new()), fp("550.54.14"));
    assert_eq!(
        (s.probe(&d, || Ok::<_, &str>(42)), s.store().read(&d.key())),
        (Ok(42), MarkerState::Clean)
    );

    // Two-strike crash sentinel: first abandoned `.inflight` records strike 1 and clears;
    // second abandoned `.inflight` promotes to `.tripped`.
    let mut store = MemSentinelStore::new();
    store
        .write(&d.key(), MarkerState::InFlight)
        .expect("write strike 1");
    let mut s2 = CrashSentinel::new(store);
    assert!(!s2.is_tripped(&d));
    assert_eq!(s2.store().read_strikes(&d.key()), 1);
    s2.store_mut()
        .write(&d.key(), MarkerState::InFlight)
        .expect("write strike 2");
    assert!(s2.is_tripped(&d));
    assert_eq!(
        s2.probe(&d, || Ok::<_, ()>(1)),
        Err(ProbeError::AlreadyTripped)
    );

    let d_new = fp("555.42.02");
    assert!(!s2.is_tripped(&d_new));
    assert_eq!(s2.probe(&d_new, || Ok::<_, ()>("ready")), Ok("ready"));

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("morf_resilience_{}_{nanos}", std::process::id()));
    {
        let mut fstore1 = FileSentinelStore::new(&dir);
        fstore1
            .write(&d.key(), MarkerState::InFlight)
            .expect("file inflight 1");
    }
    let mut fs_sentinel = CrashSentinel::new(FileSentinelStore::new(&dir));
    assert!(!fs_sentinel.is_tripped(&d) && !dir.join(format!("{}.tripped", d.key())).exists());
    {
        let mut fstore2 = FileSentinelStore::new(&dir);
        fstore2
            .write(&d.key(), MarkerState::InFlight)
            .expect("file inflight 2");
    }
    assert!(fs_sentinel.is_tripped(&d) && dir.join(format!("{}.tripped", d.key())).exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn presentation_policy_and_image_pin_port() {
    use PresentationFallbackReason::*;
    assert_eq!(
        PresentationPolicy::select(true, true, true, "vulkan"),
        PresentationPath::SoftwareCpuFallback(UserForcedSoftware)
    );
    assert_eq!(
        PresentationPolicy::select(false, false, true, "vulkan"),
        PresentationPath::SoftwareCpuFallback(SentinelTripped)
    );
    assert_eq!(
        PresentationPolicy::select(false, false, false, "vulkan"),
        PresentationPath::SoftwareCpuFallback(NoHardwareAdapter)
    );
    assert_eq!(
        PresentationPolicy::select(false, true, false, ""),
        PresentationPath::SoftwareCpuFallback(LegacyDriverTier1)
    );
    assert_eq!(
        PresentationPolicy::select(false, true, false, "metal"),
        PresentationPath::Hardware("metal")
    );
    assert_eq!(
        (
            evaluate_thread_detach(&StubPinner(true)),
            evaluate_thread_detach(&StubPinner(false))
        ),
        (
            DetachDecision::SafeToDetach,
            DetachDecision::MustJoinSynchronously
        )
    );
}

#[test]
fn presentation_policy_recovery_actions_bounded_retry_and_cpu_fallback_contract() {
    // Distinct recoverable classes map to dedicated actions; DeviceLost gets bounded RebuildDevice
    // recovery before retiring once the retry budget is exhausted.
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::SwapchainOutOfDate, 0, 3),
        GpuRecoveryAction::RebuildSwapchain
    );
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::SurfaceLost, 0, 3),
        GpuRecoveryAction::RecreateSurface
    );
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::OutOfMemory, 0, 3),
        GpuRecoveryAction::ShrinkCachesAndRetry
    );
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::TransientBackend, 0, 3),
        GpuRecoveryAction::RetryAfterBackoff
    );
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::DeviceLost, 0, 3),
        GpuRecoveryAction::RebuildDevice
    );
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::DeviceLost, 3, 3),
        GpuRecoveryAction::RetireToCpuFallback
    );
    // Exhausted retry budget retires recoverable errors cleanly.
    assert_eq!(
        PresentationPolicy::recovery_action(GpuErrorClass::OutOfMemory, 3, 3),
        GpuRecoveryAction::RetireToCpuFallback
    );

    // Bounded retry respects elapsed cooldown time AND DriverFingerprint change.
    let v1 = fp("550.54.14");
    let v2 = fp("560.35.03");
    let mut gate = GpuRetryGate::new(v1.clone(), 2, 500, 4_000);
    assert_eq!(
        gate.record_failure(GpuErrorClass::OutOfMemory, v1.clone()),
        GpuRecoveryAction::ShrinkCachesAndRetry
    );
    assert!(!gate.is_retired());
    assert_eq!(gate.cooldown_ms(), 500);
    assert_eq!(
        gate.evaluate_retry(250, &v1),
        HardwareRetryDecision::StayCpu
    );
    assert_eq!(
        gate.evaluate_retry(500, &v1),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true
        }
    );

    // Second recoverable failure reaches max_attempts (2) -> immediately retires AND sets retired=true
    // so Wayland surfaces detach cleanly instead of leaving evaluate_retry stuck in StayCpu with a live swapchain.
    assert_eq!(
        gate.record_failure(GpuErrorClass::SurfaceLost, v1.clone()),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert!(
        gate.is_retired(),
        "max_attempts-th failure must set retired = true immediately"
    );
    assert_eq!(
        gate.evaluate_retry(10_000, &v1),
        HardwareRetryDecision::StayCpu
    );
    // DriverFingerprint change unlocks a fresh hardware retry with full target reconstruction!
    assert_eq!(
        gate.evaluate_retry(0, &v2),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true
        }
    );

    // D3D11 HRESULT error propagation (`FfiError::D3d11`) routes through `classify_d3d11_hresult`.
    use morf_hal_native::FfiError;
    assert_eq!(
        FfiError::D3d11 {
            call: "CreateTexture2D",
            hresult: 0x8007_000Eu32 as i32
        }
        .classify(),
        GpuErrorClass::OutOfMemory
    );
    assert_eq!(
        FfiError::D3d11 {
            call: "Present1",
            hresult: 0x887A_0005u32 as i32
        }
        .classify(),
        GpuErrorClass::DeviceLost
    );
    assert_eq!(
        FfiError::D3d11 {
            call: "Present1",
            hresult: 0x887A_0006u32 as i32
        }
        .classify(),
        GpuErrorClass::DeviceLost
    );
    assert_eq!(
        FfiError::D3d11 {
            call: "Present1",
            hresult: 0x887A_0007u32 as i32
        }
        .classify(),
        GpuErrorClass::DeviceLost
    );
    assert_eq!(
        FfiError::D3d11 {
            call: "Present1",
            hresult: 0x887A_0020u32 as i32
        }
        .classify(),
        GpuErrorClass::DeviceLost
    );
    assert_eq!(
        FfiError::D3d11 {
            call: "ResizeBuffers",
            hresult: 0x887A_0022u32 as i32
        }
        .classify(),
        GpuErrorClass::SwapchainOutOfDate
    );

    // DeviceLost attempts bounded RebuildDevice recovery with cooldown backoff on the same driver
    // before retiring permanently; a new driver fingerprint unlocks retry immediately.
    let mut lost_gate = GpuRetryGate::new(v1.clone(), 3, 500, 4_000);
    assert_eq!(
        lost_gate.record_failure(GpuErrorClass::DeviceLost, v1.clone()),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(!lost_gate.is_retired());
    assert_eq!(
        lost_gate.evaluate_retry(200, &v1),
        HardwareRetryDecision::StayCpu
    );
    assert_eq!(
        lost_gate.evaluate_retry(500, &v1),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true
        }
    );
    assert_eq!(
        lost_gate.record_failure(GpuErrorClass::DeviceLost, v1.clone()),
        GpuRecoveryAction::RebuildDevice
    );
    assert!(!lost_gate.is_retired());
    assert_eq!(
        lost_gate.record_failure(GpuErrorClass::DeviceLost, v1.clone()),
        GpuRecoveryAction::RetireToCpuFallback
    );
    assert!(lost_gate.is_retired());
    assert_eq!(
        lost_gate.evaluate_retry(60_000, &v1),
        HardwareRetryDecision::StayCpu
    );
    assert_eq!(
        lost_gate.evaluate_retry(0, &v2),
        HardwareRetryDecision::RetryHardware {
            force_full_target_rebuild: true
        }
    );

    // Explicit premultiplied-alpha / sRGB / tight row-pitch invariants for CPU fallback buffers.
    let ok = CpuFallbackPixelContract::rgba8_premul_srgb(320, 200);
    assert!(ok.premultiplied_alpha && ok.srgb_color_space && ok.row_pitch_bytes == 320 * 4);
    assert_eq!(ok.validate_buffer(320 * 200 * 4), Ok(()));
    assert!(ok.validate_buffer(320 * 200 * 4 - 4).is_err());
    let mut non_premul = ok;
    non_premul.premultiplied_alpha = false;
    assert!(non_premul.validate_buffer(320 * 200 * 4).is_err());
    let mut non_srgb = ok;
    non_srgb.srgb_color_space = false;
    assert!(non_srgb.validate_buffer(320 * 200 * 4).is_err());
    let mut bad_pitch = ok;
    bad_pitch.row_pitch_bytes = 320 * 3;
    assert!(bad_pitch.validate_buffer(320 * 200 * 3).is_err());
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn size_classed_post_output_reuses_image_and_matches_oracle() {
    use morf_gpu::{GpuPrimitive, GpuStyle};
    use morf_hal_native::ffi_executors::PresentConfig;
    use morf_hal_native::{FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter};
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }
    let srgb8 = |c: f32| -> u8 {
        let c = c.clamp(0.0, 1.0);
        ((if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1.0 / 2.4) - 0.055
        }) * 255.0)
            .round() as u8
    };
    let plain = PresentConfig {
        bloom_intensity: 0.0,
        dither: false,
        ..PresentConfig::default()
    };
    p.set_present_config(Some(plain));
    let (bg, fg) = ([0.04f32, 0.06, 0.09, 1.0], [0.8f32, 0.25, 0.1, 1.0]);
    let (bg8, fg8) = (
        [srgb8(bg[0]), srgb8(bg[1]), srgb8(bg[2])],
        [srgb8(fg[0]), srgb8(fg[1]), srgb8(fg[2])],
    );
    let draw = |p: &mut GpuPresenter, vp: [u32; 2], fill: [f32; 4]| -> Vec<u8> {
        let [w, h] = vp;
        let q = GpuPrimitive {
            rect_px: [(w - 24) as f32, (h - 16) as f32, 20.0, 12.0],
            ..GpuPrimitive::default()
        };
        let st = GpuStyle {
            fill_linear: fill,
            ..GpuStyle::default()
        };
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &[q],
            styles: &[st],
            atlas_uploads: &[],
            viewport: vp,
            clear_color: Some(bg),
            shaders: &[],
        };
        assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
        p.vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("readback")
    };
    let check_plain = |vp: [u32; 2], px: &[u8]| {
        let [w, h] = vp;
        assert_eq!(px.len(), (w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                let inside = x >= w - 24 && x < w - 4 && y >= h - 16 && y < h - 4;
                let want = if inside { fg8 } else { bg8 };
                let o = ((y * w + x) * 4) as usize;
                for c in 0..3 {
                    assert!(
                        px[o + c].abs_diff(want[c]) <= 1,
                        "vp {vp:?} ({x},{y}) ch {c}: got {} want {}",
                        px[o + c],
                        want[c]
                    );
                }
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
        assert_eq!(
            dev.post_output_recreates(),
            1,
            "post.output recreated within 256 px class at {vp:?}"
        );
        assert_eq!(
            dev.post_generation(),
            g0,
            "post.generation bumped without bloom change at {vp:?}"
        );
        assert_eq!(dev.post_output_cap(), [512, 256]);
    }

    // Crossing the 256 px boundary grows the cap; shrinking below 1/4 area shrinks it.
    let px_big = draw(&mut p, [520, 260], fg);
    check_plain([520, 260], &px_big);
    let dev = p.vulkan_device_mut().expect("vk");
    assert_eq!(
        (dev.post_output_recreates(), dev.post_output_cap()),
        (2, [768, 512])
    );

    let px_small = draw(&mut p, [200, 100], fg);
    check_plain([200, 100], &px_small);
    let dev = p.vulkan_device_mut().expect("vk");
    assert_eq!(
        (dev.post_output_recreates(), dev.post_output_cap()),
        (3, [256, 256])
    );

    // With bloom enabled the output is allocated at the exact extent (bloom levels sample it 1:1), so each resize
    // recreates the output and the bloom views and bumps post.generation for the post sets.
    let bloom = PresentConfig {
        bloom_intensity: 0.6,
        bloom_threshold: 1.0,
        dither: false,
        ..plain
    };
    p.set_present_config(Some(bloom));
    let _ = draw(&mut p, [210, 110], [2.5, 0.5, 0.2, 1.0]);
    let dev = p.vulkan_device_mut().expect("vk");
    let (r_bloom0, g_bloom0) = (dev.post_output_recreates(), dev.post_generation());
    assert_eq!(
        dev.post_output_cap(),
        [210, 110],
        "bloom output must be allocated at the exact extent"
    );
    let px_bloom = draw(&mut p, [240, 120], [2.5, 0.5, 0.2, 1.0]);
    let dev = p.vulkan_device_mut().expect("vk");
    assert_eq!(
        dev.post_output_cap(),
        [240, 120],
        "bloom resize must reallocate the output at the new exact extent"
    );
    assert!(
        dev.post_output_recreates() > r_bloom0,
        "bloom resize must recreate post.output"
    );
    assert!(
        dev.post_generation() > g_bloom0,
        "bloom resize must bump post.generation for new bloom views"
    );

    let mut oracle = GpuPresenter::probe();
    oracle.set_present_config(Some(bloom));
    let px_oracle = draw(&mut oracle, [240, 120], [2.5, 0.5, 0.2, 1.0]);
    assert_eq!(
        px_bloom, px_oracle,
        "resized bloom output must match fresh single-frame oracle"
    );
}
