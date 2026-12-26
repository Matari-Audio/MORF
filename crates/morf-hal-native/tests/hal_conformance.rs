//! Cross-OS GPU HAL conformance test suite.
//!
//! Exercises the real [`GpuPresenter`] and shared HAL invariants across Linux (Vulkan),
//! Windows (D3D11/WARP), and macOS (Metal):
//! 1. Software-adapter classification parity (`AdapterFilter` + `GpuPresenter::is_software_rasterizer`).
//! 2. Upfront 2D texture extent validation (`InvalidDimensions` on `0x0` and `max + 1`).
//! 3. Live presenter `GpuLimits`, empty-frame dispatch parity, and `PresentOutcome` reporting.

use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasTextureId};
use morf_hal_core::ffi::{FfiError, GpuFrame, PresentOutcome};
use morf_hal_core::{AdapterFilter, AdapterInfo, DeviceType, FrameDamage};
use morf_hal_native::{GpuActiveBackend, GpuPresenter};

#[test]
fn conformance_software_adapter_classification_parity() {
    let cases = [
        ("llvmpipe (LLVM 19.1.0, 256 bits)", 0x10005, 0x0000, true),
        ("Lavapipe Vulkan Software", 0x10005, 0x0000, true),
        ("SwiftShader Device (Subzero)", 0x1AE0, 0xC0DE, true),
        ("softpipe", 0x0000, 0x0000, true),
        ("Microsoft Basic Render Driver", 0x1414, 0x008C, true),
        ("AMD Radeon RX 6600", 0x1002, 0x73FF, false),
        ("Apple M3 Max", 0x106B, 0x0000, false),
        ("Intel(R) Iris(R) Xe Graphics", 0x8086, 0x9A49, false),
    ];

    for (name, vendor_id, device_id, expected_sw) in cases {
        let info = AdapterInfo {
            name: name.to_string(),
            driver_name: String::new(),
            vendor_id,
            device_id,
            device_type: if expected_sw {
                DeviceType::Cpu
            } else {
                DeviceType::DiscreteGpu
            },
            vram_bytes: 4 << 30,
        };
        assert_eq!(
            AdapterFilter::is_software_adapter(&info),
            expected_sw,
            "AdapterFilter::is_software_adapter mismatch for {name:?}"
        );
        assert_eq!(
            AdapterFilter::is_software_adapter_identity(name, "", vendor_id, device_id),
            expected_sw,
            "is_software_adapter_identity mismatch for {name:?}"
        );
    }

    // PCI ID (0x1414, 0x008C) detects Microsoft WARP even when driver name is customized.
    assert!(AdapterFilter::is_software_adapter_identity(
        "Localized Basic Adapter",
        "",
        0x1414,
        0x008C,
    ));
}

#[test]
fn conformance_presenter_rejects_zero_and_oversized_atlases_upfront() {
    // Forced CPU fallback presenter enforces default 2D texture limits without panicking.
    let force_cpu = AdapterFilter {
        min_vram_bytes: u64::MAX,
        ..AdapterFilter::default()
    };
    let mut cpu_presenter = GpuPresenter::probe_with_filter(&force_cpu);
    assert_eq!(
        cpu_presenter.capabilities().backend,
        GpuActiveBackend::ParallelCpu
    );
    assert!(cpu_presenter.is_software_rasterizer());

    let over = cpu_presenter.max_texture_dim_2d().saturating_add(1);
    assert_eq!(
        cpu_presenter.register_atlas(AtlasTextureDesc {
            id: AtlasTextureId(100),
            width: 0,
            height: 16,
            format: AtlasFormat::Rgba8Unorm,
            storage: false,
        }),
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 16,
        })
    );
    assert_eq!(
        cpu_presenter.register_atlas(AtlasTextureDesc {
            id: AtlasTextureId(101),
            width: over,
            height: 16,
            format: AtlasFormat::Rgba8Unorm,
            storage: false,
        }),
        Err(FfiError::InvalidDimensions {
            width: over,
            height: 16,
        })
    );
}

#[test]
fn conformance_live_presenter_limits_empty_frame_and_present_outcome() {
    let mut presenter = GpuPresenter::probe();
    let max_dim = presenter.max_texture_dim_2d();
    assert!(
        max_dim >= 4096,
        "expected max_texture_dim_2d >= 4096, got {max_dim}"
    );

    // Upfront dimension guard on live presenter returns InvalidDimensions (never OOM/panic).
    assert_eq!(
        presenter.register_atlas(AtlasTextureDesc {
            id: AtlasTextureId(120),
            width: 0,
            height: 0,
            format: AtlasFormat::Rgba8Unorm,
            storage: false,
        }),
        Err(FfiError::InvalidDimensions {
            width: 0,
            height: 0,
        })
    );
    let over = max_dim.saturating_add(1);
    assert_eq!(
        presenter.register_atlas(AtlasTextureDesc {
            id: AtlasTextureId(121),
            width: over,
            height: 16,
            format: AtlasFormat::Rgba8Unorm,
            storage: false,
        }),
        Err(FfiError::InvalidDimensions {
            width: over,
            height: 16,
        })
    );

    // An empty FrameDamage::None submission with zero uploads/compute reports
    // `hardware_dispatched == false` uniformly across Vulkan, Metal, and D3D11.
    let idle = presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::None,
            prims: &[],
            styles: &[],
            atlas_uploads: &[],
            viewport: [64, 64],
            clear_color: None,
            shaders: &[],
        })
        .expect("idle submit");
    assert!(!idle.hardware_dispatched);
    assert_eq!(idle.command_count, 0);
    assert_eq!(idle.present_outcome, PresentOutcome::Shown);
    assert_eq!(presenter.last_present_outcome(), PresentOutcome::Shown);

    // Non-empty offscreen frame reports PresentOutcome::Shown when a native backend is active.
    if presenter.capabilities().backend != GpuActiveBackend::ParallelCpu {
        let receipt = presenter
            .submit_frame(&GpuFrame {
                damage: FrameDamage::Full,
                prims: &[],
                styles: &[],
                atlas_uploads: &[],
                viewport: [64, 64],
                clear_color: Some([0.1, 0.2, 0.3, 1.0]),
                shaders: &[],
            })
            .expect("clear frame");
        assert!(receipt.hardware_dispatched);
        assert_eq!(receipt.present_outcome, PresentOutcome::Shown);
        assert_eq!(presenter.last_present_outcome(), PresentOutcome::Shown);
    }
}
