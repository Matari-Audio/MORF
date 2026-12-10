//! Linux-runnable parity, COM/MSVC ABI layout, DXC shader permutation, and executor tests for `morf-hal-d3d12`.

#![cfg(feature = "d3d12-ffi")]
#![allow(unsafe_code)]

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;

use morf_hal_core::StrokeDraw;
use morf_hal_core::atlas::{AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect};
use morf_hal_core::ffi::{FfiError, FfiExecutor, PipelineId, PresentAges, RenderPassDesc, ScissorRect, SurfaceId};
use morf_hal_d3d12::*;

fn dxc_path() -> PathBuf {
    if let Some(p) = std::env::var_os("DXC").filter(|v| !v.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() { return pb; }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            for name in ["dxc", "dxc.exe"] {
                let cand = dir.join(name);
                if cand.is_file() { return cand; }
            }
        }
    }
    PathBuf::from("dxc")
}

#[test]
fn msvc_x64_com_struct_and_vtable_abi_layouts_are_exact() {
    // Every size, alignment, and field offset below is verified against Windows SDK d3d12.h & dxgi1_4.h
    // compiled with `clang --target=x86_64-pc-windows-msvc -Xclang -fdump-record-layouts`.
    assert_eq!((size_of::<D3D12_RECT>(), align_of::<D3D12_RECT>()), (16, 4));
    assert_eq!((size_of::<D3D12_VIEWPORT>(), align_of::<D3D12_VIEWPORT>()), (24, 4));
    assert_eq!((size_of::<D3D12_CPU_DESCRIPTOR_HANDLE>(), align_of::<D3D12_CPU_DESCRIPTOR_HANDLE>()), (8, 8));
    assert_eq!((size_of::<D3D12_GPU_DESCRIPTOR_HANDLE>(), align_of::<D3D12_GPU_DESCRIPTOR_HANDLE>()), (8, 8));
    assert_eq!((size_of::<D3D12_SUBRESOURCE_FOOTPRINT>(), align_of::<D3D12_SUBRESOURCE_FOOTPRINT>()), (20, 4));
    assert_eq!((size_of::<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>(), align_of::<D3D12_PLACED_SUBRESOURCE_FOOTPRINT>()), (32, 8));
    assert_eq!((size_of::<D3D12_TEXTURE_COPY_LOCATION>(), align_of::<D3D12_TEXTURE_COPY_LOCATION>()), (48, 8));
    assert_eq!((offset_of!(D3D12_TEXTURE_COPY_LOCATION, Type), offset_of!(D3D12_TEXTURE_COPY_LOCATION, PlacedFootprint)), (8, 16));
    assert_eq!((size_of::<D3D12_BOX>(), align_of::<D3D12_BOX>()), (24, 4));
    assert_eq!((size_of::<D3D12_RESOURCE_TRANSITION_BARRIER>(), align_of::<D3D12_RESOURCE_TRANSITION_BARRIER>()), (24, 8));
    assert_eq!((size_of::<D3D12_RESOURCE_BARRIER>(), align_of::<D3D12_RESOURCE_BARRIER>()), (32, 8));
    assert_eq!((offset_of!(D3D12_RESOURCE_BARRIER, Flags), offset_of!(D3D12_RESOURCE_BARRIER, Transition)), (4, 8));
    assert_eq!((size_of::<D3D_SHADER_MACRO>(), align_of::<D3D_SHADER_MACRO>()), (16, 8));
    assert_eq!(offset_of!(D3D_SHADER_MACRO, Definition), 8);

    assert_eq!((size_of::<DXGI_ADAPTER_DESC1>(), align_of::<DXGI_ADAPTER_DESC1>()), (312, 8));
    assert_eq!(offset_of!(DXGI_ADAPTER_DESC1, VendorId), 256);
    assert_eq!(offset_of!(DXGI_ADAPTER_DESC1, DedicatedVideoMemory), 272);
    assert_eq!(offset_of!(DXGI_ADAPTER_DESC1, AdapterLuidLow), 296);
    assert_eq!(offset_of!(DXGI_ADAPTER_DESC1, Flags), 304);

    assert_eq!((size_of::<D3D12_COMMAND_QUEUE_DESC>(), align_of::<D3D12_COMMAND_QUEUE_DESC>()), (16, 4));
    assert_eq!((size_of::<D3D12_DESCRIPTOR_HEAP_DESC>(), align_of::<D3D12_DESCRIPTOR_HEAP_DESC>()), (16, 4));
    assert_eq!((size_of::<D3D12_HEAP_PROPERTIES>(), align_of::<D3D12_HEAP_PROPERTIES>()), (20, 4));
    assert_eq!((size_of::<D3D12_RESOURCE_DESC>(), align_of::<D3D12_RESOURCE_DESC>()), (56, 8));
    assert_eq!(
        [
            offset_of!(D3D12_RESOURCE_DESC, Alignment),
            offset_of!(D3D12_RESOURCE_DESC, Width),
            offset_of!(D3D12_RESOURCE_DESC, Height),
            offset_of!(D3D12_RESOURCE_DESC, DepthOrArraySize),
            offset_of!(D3D12_RESOURCE_DESC, MipLevels),
            offset_of!(D3D12_RESOURCE_DESC, Format),
            offset_of!(D3D12_RESOURCE_DESC, SampleCount),
            offset_of!(D3D12_RESOURCE_DESC, Layout),
            offset_of!(D3D12_RESOURCE_DESC, Flags),
        ],
        [8, 16, 24, 28, 30, 32, 36, 44, 48],
    );
    assert_eq!((size_of::<D3D12_CLEAR_VALUE>(), align_of::<D3D12_CLEAR_VALUE>()), (20, 4));
    assert_eq!((size_of::<D3D12_RANGE>(), align_of::<D3D12_RANGE>()), (16, 8));
    assert_eq!((size_of::<D3D12_DESCRIPTOR_RANGE>(), align_of::<D3D12_DESCRIPTOR_RANGE>()), (20, 4));
    assert_eq!((size_of::<D3D12_ROOT_CONSTANTS>(), align_of::<D3D12_ROOT_CONSTANTS>()), (12, 4));
    // Regression check: previously used non-repr(C) Rust tuple `(u32, *const DescRange)` which reorders pointer to offset 0.
    assert_eq!((size_of::<D3D12_ROOT_DESCRIPTOR_TABLE>(), align_of::<D3D12_ROOT_DESCRIPTOR_TABLE>()), (16, 8));
    assert_eq!((offset_of!(D3D12_ROOT_DESCRIPTOR_TABLE, NumDescriptorRanges), offset_of!(D3D12_ROOT_DESCRIPTOR_TABLE, pDescriptorRanges)), (0, 8));
    assert_eq!((size_of::<D3D12_STATIC_SAMPLER_DESC>(), align_of::<D3D12_STATIC_SAMPLER_DESC>()), (52, 4));
    assert_eq!((size_of::<D3D12_ROOT_SIGNATURE_DESC>(), align_of::<D3D12_ROOT_SIGNATURE_DESC>()), (40, 8));
    assert_eq!((offset_of!(D3D12_ROOT_SIGNATURE_DESC, pParameters), offset_of!(D3D12_ROOT_SIGNATURE_DESC, NumStaticSamplers), offset_of!(D3D12_ROOT_SIGNATURE_DESC, pStaticSamplers), offset_of!(D3D12_ROOT_SIGNATURE_DESC, Flags)), (8, 16, 24, 32));

    assert_eq!((size_of::<D3D12_SHADER_BYTECODE>(), align_of::<D3D12_SHADER_BYTECODE>()), (16, 8));
    // Regression check: previously used non-repr(C) tuple `(*const c_void, u32, *const u32, u32, u32)`.
    assert_eq!((size_of::<D3D12_STREAM_OUTPUT_DESC>(), align_of::<D3D12_STREAM_OUTPUT_DESC>()), (32, 8));
    assert_eq!((offset_of!(D3D12_STREAM_OUTPUT_DESC, NumEntries), offset_of!(D3D12_STREAM_OUTPUT_DESC, pBufferStrides), offset_of!(D3D12_STREAM_OUTPUT_DESC, NumStrides), offset_of!(D3D12_STREAM_OUTPUT_DESC, RasterizedStream)), (8, 16, 24, 28));
    assert_eq!((size_of::<D3D12_RENDER_TARGET_BLEND_DESC>(), align_of::<D3D12_RENDER_TARGET_BLEND_DESC>()), (40, 4));
    assert_eq!((size_of::<D3D12_BLEND_DESC>(), align_of::<D3D12_BLEND_DESC>()), (328, 4));
    assert_eq!((size_of::<D3D12_RASTERIZER_DESC>(), align_of::<D3D12_RASTERIZER_DESC>()), (44, 4));
    assert_eq!((size_of::<D3D12_DEPTH_STENCILOP_DESC>(), align_of::<D3D12_DEPTH_STENCILOP_DESC>()), (16, 4));
    assert_eq!((size_of::<D3D12_DEPTH_STENCIL_DESC>(), align_of::<D3D12_DEPTH_STENCIL_DESC>()), (52, 4));
    assert_eq!((offset_of!(D3D12_DEPTH_STENCIL_DESC, StencilReadMask), offset_of!(D3D12_DEPTH_STENCIL_DESC, StencilWriteMask), offset_of!(D3D12_DEPTH_STENCIL_DESC, FrontFace), offset_of!(D3D12_DEPTH_STENCIL_DESC, BackFace)), (16, 17, 20, 36));
    assert_eq!((size_of::<D3D12_INPUT_LAYOUT_DESC>(), align_of::<D3D12_INPUT_LAYOUT_DESC>()), (16, 8));
    assert_eq!((size_of::<D3D12_CACHED_PIPELINE_STATE>(), align_of::<D3D12_CACHED_PIPELINE_STATE>()), (16, 8));
    assert_eq!((size_of::<D3D12_GRAPHICS_PIPELINE_STATE_DESC>(), align_of::<D3D12_GRAPHICS_PIPELINE_STATE_DESC>()), (656, 8));
    assert_eq!(
        [
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, VS),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, PS),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, StreamOutput),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, BlendState),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, SampleMask),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, RasterizerState),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, DepthStencilState),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, InputLayout),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, IBStripCutValue),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, PrimitiveTopologyType),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, NumRenderTargets),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, RTVFormats),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, DSVFormat),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, SampleCount),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, NodeMask),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, CachedPSO),
            offset_of!(D3D12_GRAPHICS_PIPELINE_STATE_DESC, Flags),
        ],
        [8, 24, 88, 120, 448, 452, 496, 552, 568, 572, 576, 580, 612, 616, 624, 632, 648],
    );
    assert_eq!((size_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>(), align_of::<D3D12_SHADER_RESOURCE_VIEW_DESC>()), (40, 8));
    assert_eq!(offset_of!(D3D12_SHADER_RESOURCE_VIEW_DESC, Data), 16);
    // Regression check: previously 16 bytes (align 4) instead of official 24 bytes (align 8).
    assert_eq!((size_of::<D3D12_RENDER_TARGET_VIEW_DESC>(), align_of::<D3D12_RENDER_TARGET_VIEW_DESC>()), (24, 8));
    assert_eq!(offset_of!(D3D12_RENDER_TARGET_VIEW_DESC, Data), 8);
    assert_eq!((size_of::<DXGI_SWAP_CHAIN_DESC1>(), align_of::<DXGI_SWAP_CHAIN_DESC1>()), (48, 4));
}

#[test]
fn msvc_x64_root_parameter_union_layout_is_exact() {
    assert_eq!((size_of::<D3D12_ROOT_PARAMETER_UNION>(), align_of::<D3D12_ROOT_PARAMETER_UNION>()), (16, 8));
    assert_eq!((size_of::<D3D12_ROOT_PARAMETER>(), align_of::<D3D12_ROOT_PARAMETER>()), (32, 8));
    assert_eq!((offset_of!(D3D12_ROOT_PARAMETER, u), offset_of!(D3D12_ROOT_PARAMETER, ShaderVisibility)), (8, 24));
}

#[test]
fn msvc_x64_command_list_vtable_slots_are_exact() {
    // Verify every ID3D12GraphicsCommandList COM vtable slot offset (slots 0..=48).
    let p = size_of::<usize>();
    assert_eq!(
        [
            offset_of!(ID3D12GraphicsCommandListVtbl, Close),
            offset_of!(ID3D12GraphicsCommandListVtbl, Reset),
            offset_of!(ID3D12GraphicsCommandListVtbl, DrawInstanced),
            offset_of!(ID3D12GraphicsCommandListVtbl, CopyBufferRegion),
            offset_of!(ID3D12GraphicsCommandListVtbl, CopyTextureRegion),
            offset_of!(ID3D12GraphicsCommandListVtbl, IASetPrimitiveTopology),
            offset_of!(ID3D12GraphicsCommandListVtbl, RSSetViewports),
            offset_of!(ID3D12GraphicsCommandListVtbl, RSSetScissorRects),
            offset_of!(ID3D12GraphicsCommandListVtbl, SetPipelineState),
            offset_of!(ID3D12GraphicsCommandListVtbl, ResourceBarrier),
            offset_of!(ID3D12GraphicsCommandListVtbl, SetDescriptorHeaps),
            offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRootSignature),
            offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRootDescriptorTable),
            offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRoot32BitConstant),
            offset_of!(ID3D12GraphicsCommandListVtbl, SetGraphicsRoot32BitConstants),
            offset_of!(ID3D12GraphicsCommandListVtbl, OMSetRenderTargets),
            offset_of!(ID3D12GraphicsCommandListVtbl, ClearRenderTargetView),
        ],
        [9, 10, 12, 15, 16, 20, 21, 22, 25, 26, 28, 30, 32, 34, 36, 46, 48].map(|slot| slot * p),
    );
}

#[test]
fn dxc_validates_all_shaders_and_specialization_permutations() {
    let dxc = dxc_path();
    assert!(dxc.is_file(), "DXC compiler missing at {}", dxc.display());
    assert!(QUAD_HLSL_SRC.contains("Texture2D<float4> glyph_atlas : register(t7);"));
    assert!(QUAD_HLSL_SRC.contains("#if HAS_CLIP"));
    assert!(STROKE_HLSL_SRC.contains("#if HAS_CLIP"));
    assert!(STROKE_HLSL_SRC.contains("#if STROKE_GRAD"));

    let dir = std::env::temp_dir().join(format!("morf-d3d12-dxc-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("mkdir");
    let quad = dir.join("quad.hlsl");
    let stroke = dir.join("stroke.hlsl");
    let post = dir.join("post.hlsl");
    std::fs::write(&quad, QUAD_HLSL_SRC).expect("write quad");
    std::fs::write(&stroke, STROKE_HLSL_SRC).expect("write stroke");
    std::fs::write(&post, POST_HLSL_SRC).expect("write post");

    let cases: [(&PathBuf, &str, &str, &[&str]); 10] = [
        (&quad, "VSMain", "vs_6_0", &[]),
        (&quad, "PSMain", "ps_6_0", &["-DHAS_CLIP=0"]),
        (&quad, "PSMain", "ps_6_0", &["-DHAS_CLIP=1"]),
        (&stroke, "StrokeVS", "vs_6_0", &[]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=0", "-DSTROKE_GRAD=0"]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=0", "-DSTROKE_GRAD=1"]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=1", "-DSTROKE_GRAD=0"]),
        (&stroke, "StrokePS", "ps_6_0", &["-DHAS_CLIP=1", "-DSTROKE_GRAD=1"]),
        (&post, "PostVS", "vs_6_0", &[]),
        (&post, "PostPS", "ps_6_0", &[]),
    ];

    for (path, entry, profile, defines) in cases {
        let out_dxil = dir.join(format!("{entry}-{}.dxil", defines.join("_").replace('-', "")));
        let mut cmd = Command::new(&dxc);
        cmd.args(["-T", profile, "-E", entry, "-WX"]);
        for d in defines { cmd.arg(d); }
        cmd.arg(path).arg("-Fo").arg(&out_dxil);
        let output = cmd.output().expect("spawn dxc");
        assert!(
            output.status.success(),
            "DXC failed on {} {entry} ({profile} {defines:?}):\nstdout:\n{}\nstderr:\n{}",
            path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        let dxil_len = std::fs::metadata(&out_dxil).expect("dxil metadata").len();
        assert!(dxil_len > 64, "DXC emitted empty DXIL for {entry} {defines:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn three_slot_staging_layout_is_disjoint_and_aligned() {
    assert_eq!(FRAMES_IN_FLIGHT, 3);
    for req in [0usize, 1, 64 * 1024, 65_537, 1_500_000] {
        let (ring_cap, total) = staging_layout(req).expect("staging layout");
        assert!(ring_cap >= req.max(64 * 1024));
        assert_eq!(ring_cap % PLACEMENT_ALIGN, 0);
        assert_eq!(total, ring_cap + ATLAS_STAGING_BYTES * FRAMES_IN_FLIGHT);
        let r0 = atlas_staging_range(ring_cap, 0);
        let r1 = atlas_staging_range(ring_cap, 1);
        let r2 = atlas_staging_range(ring_cap, 2);
        assert_eq!(r0.0, ring_cap);
        assert_eq!(r0.1, r1.0);
        assert_eq!(r1.1, r2.0);
        assert_eq!(r2.1, total);
        assert_eq!(r0.0 % PLACEMENT_ALIGN, 0);
        assert_eq!(r1.0 % PLACEMENT_ALIGN, 0);
        assert_eq!(r2.0 % PLACEMENT_ALIGN, 0);
        assert_eq!(atlas_staging_range(ring_cap, 3), r0);
        assert_eq!(atlas_staging_range(ring_cap, 5), r2);
    }
    assert!(staging_layout(usize::MAX).is_none());
}

#[test]
fn l_shape_damage_clamping_and_present_uv_scale() {
    let tiles = [
        [0, 0, 800, 120],
        [0, 120, 180, 600],
        [900, 10, 50, 50],
        [100, 100, 0, 40],
        [750, 550, 100, 100],
    ];
    let mut out = [[0u32; 4]; 16];
    let n = clamp_damage_tiles(&tiles, [800, 600], &mut out);
    assert_eq!(n, 3);
    assert_eq!(out[0], [0, 0, 800, 120]);
    assert_eq!(out[1], [0, 120, 180, 480]);
    assert_eq!(out[2], [750, 550, 50, 50]);

    // Non-256 viewport (800x600) backed by 256px-pooled target (1024x768) must map pixel (800, 600) to (800/1024, 600/768).
    let uv = present_uv_scale([800, 600], [1024, 768], [800, 600]);
    assert!((uv[0] * 800.0 - 800.0 / 1024.0).abs() < 1e-6);
    assert!((uv[1] * 600.0 - 600.0 / 768.0).abs() < 1e-6);

    // Exact match (bloom target == viewport) maps pixel (800, 600) to (1.0, 1.0).
    let uv_exact = present_uv_scale([800, 600], [800, 600], [800, 600]);
    assert!((uv_exact[0] * 800.0 - 1.0).abs() < 1e-6);
    assert!((uv_exact[1] * 600.0 - 1.0).abs() < 1e-6);
}

#[test]
fn swapchain_backbuffer_ages_present_flags_and_device_lost() {
    let mut ages = PresentAges::default();
    ages.reset(3, [800, 600]);
    // Frame 0 on backbuffer 0 is stale -> full viewport.
    assert_eq!(ages.present(0, Some([10, 20, 30, 40])), [0, 0, 800, 600]);
    // Frame 1 on backbuffer 1 is still stale -> full viewport.
    assert_eq!(ages.present(1, Some([50, 60, 20, 20])), [0, 0, 800, 600]);
    // Frame 2 on backbuffer 2 is still stale -> full viewport.
    assert_eq!(ages.present(2, Some([100, 100, 10, 10])), [0, 0, 800, 600]);
    // Frame 3 back on backbuffer 0 merges damage from frames 1, 2, 3!
    assert_eq!(ages.present(0, Some([120, 120, 10, 10])), [50, 60, 80, 70]);

    ages.invalidate();
    assert_eq!(ages.present(1, Some([10, 10, 5, 5])), [0, 0, 800, 600]);

    assert_eq!(swapchain_present_flags(true, false), (0, DXGI_PRESENT_ALLOW_TEARING));
    assert_eq!(swapchain_present_flags(false, false), (0, 0));
    assert_eq!(swapchain_present_flags(true, true), (1, 0));
    assert_eq!(swapchain_present_flags(false, true), (1, 0));

    assert!(is_device_lost_hr(DXGI_ERROR_DEVICE_REMOVED));
    assert!(is_device_lost_hr(DXGI_ERROR_DEVICE_RESET));
    assert!(is_device_lost_hr(DXGI_ERROR_DEVICE_HUNG));
    assert!(is_device_lost_hr(DXGI_ERROR_DRIVER_INTERNAL_ERROR));
    assert!(!is_device_lost_hr(0));
    assert!(!is_device_lost_hr(-1));
}

#[test]
fn pipeline_cache_roundtrip_corruption_rejection_and_spec_flags() {
    let fp = builtin_shader_fingerprint();
    assert_ne!(fp, 0);
    assert_eq!(fp, builtin_shader_fingerprint());

    let dir = std::env::temp_dir().join(format!("morf-d3d12-cache-test-{}", std::process::id()));
    set_pipeline_cache_dir(Some(None));
    assert!(pipeline_cache_path(0x10de_2684_0001, fp).is_none());

    set_pipeline_cache_dir(Some(Some(dir.clone())));
    let path = pipeline_cache_path(0x10de_2684_0001, fp).expect("cache path");
    assert!(path.starts_with(&dir));
    assert!(path.to_string_lossy().ends_with(".bin"));

    let entries = vec![
        (1u8, 0x1111_2222_3333_4444u64, vec![0x44, 0x58, 0x42, 0x43, 1, 2, 3]),
        (2u8, 0x9999_8888_7777_6666u64, vec![0xaa, 0xbb, 0xcc, 0xdd]),
    ];
    let mut encoded = encode_pipeline_cache(&entries);
    assert_eq!(decode_pipeline_cache(&encoded), Some(entries.clone()));

    // Atomic write & overwrite.
    write_cache_atomic(&path, &encoded).expect("write 1");
    write_cache_atomic(&path, &encoded).expect("write 2 overwrite");
    let on_disk = std::fs::read(&path).expect("read back");
    assert_eq!(decode_pipeline_cache(&on_disk), Some(entries));

    // Bit-flip corruption must be rejected by FNV-1a checksum.
    let last = encoded.len() - 1;
    encoded[last] ^= 0x01;
    assert!(decode_pipeline_cache(&encoded).is_none());
    assert!(decode_pipeline_cache(&encoded[..10]).is_none());

    set_pipeline_cache_dir(None);
    let _ = std::fs::remove_dir_all(&dir);

    // Specialization flags bit layout matches Vulkan/Metal.
    assert_eq!(quad_spec_flags(false, false), 0);
    assert_eq!(quad_spec_flags(true, false), 1);
    assert_eq!(quad_spec_flags(false, true), 2);
    assert_eq!(quad_spec_flags(true, true), 3);
    assert_eq!(stroke_spec_flags(false, false, false), 0);
    assert_eq!(stroke_spec_flags(true, true, true), 7);
    assert_eq!(stroke_spec_flags(false, true, false), 2);
    assert_eq!(stroke_spec_flags(false, false, true), 4);
}

#[test]
fn executor_glyph_bake_uses_hazard_free_transitions_and_dummy_srv() {
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    LOG.lock().expect("log").clear();

    type Cl = *mut ID3D12GraphicsCommandList;
    unsafe extern "system" fn close(_: Cl) -> HRESULT { LOG.lock().expect("log").push("close".into()); 0 }
    unsafe extern "system" fn reset(_: Cl, _: *mut c_void, _: *mut c_void) -> HRESULT { 0 }
    unsafe extern "system" fn draw(_: Cl, v: u32, inst: u32, _: u32, _: u32) {
        LOG.lock().expect("log").push(format!("draw {v}x{inst}"));
    }
    unsafe extern "system" fn copy_buf(_: Cl, _: *mut c_void, _: u64, _: *mut c_void, _: u64, _: u64) {}
    unsafe extern "system" fn copy_tex(_: Cl, _: *const D3D12_TEXTURE_COPY_LOCATION, x: u32, y: u32, _: u32, src: *const D3D12_TEXTURE_COPY_LOCATION, _: *const D3D12_BOX) {
        let f = unsafe { (*src).PlacedFootprint };
        LOG.lock().expect("log").push(format!("copy {x},{y} off={} pitch={}", f.Offset, f.Footprint.RowPitch));
    }
    unsafe extern "system" fn topo(_: Cl, _: u32) {}
    unsafe extern "system" fn vp(_: Cl, _: u32, _: *const D3D12_VIEWPORT) {}
    unsafe extern "system" fn sc(_: Cl, _: u32, _: *const D3D12_RECT) {}
    unsafe extern "system" fn pso(_: Cl, p: *mut c_void) { LOG.lock().expect("log").push(format!("pso={:#x}", p as usize)); }
    unsafe extern "system" fn barrier(_: Cl, _: u32, b: *const D3D12_RESOURCE_BARRIER) {
        let t = unsafe { (*b).Transition };
        LOG.lock().expect("log").push(format!("barrier({:#x}) {:#x}->{:#x}", t.pResource as usize, t.StateBefore, t.StateAfter));
    }
    unsafe extern "system" fn heaps(_: Cl, _: u32, _: *const *mut c_void) {}
    unsafe extern "system" fn rs(_: Cl, _: *mut c_void) {}
    unsafe extern "system" fn dt(_: Cl, _: u32, h: D3D12_GPU_DESCRIPTOR_HANDLE) {
        LOG.lock().expect("log").push(format!("srv={:#x}", h.ptr));
    }
    unsafe extern "system" fn c1(_: Cl, _: u32, _: u32, _: u32) {}
    unsafe extern "system" fn cn(_: Cl, _: u32, _: u32, p: *const c_void, _: u32) {
        let vals = unsafe { core::slice::from_raw_parts(p.cast::<u32>(), 6) };
        let z = f32::from_bits(vals[2]);
        LOG.lock().expect("log").push(format!("push z={z:.1} first={}", vals[4]));
    }
    unsafe extern "system" fn om(_: Cl, _: u32, h: *const D3D12_CPU_DESCRIPTOR_HANDLE, _: i32, _: *const D3D12_CPU_DESCRIPTOR_HANDLE) {
        let ptr = unsafe { (*h).ptr };
        LOG.lock().expect("log").push(format!("rtv={ptr:#x}"));
    }
    unsafe extern "system" fn clear(_: Cl, h: D3D12_CPU_DESCRIPTOR_HANDLE, _: *const [f32; 4], _: u32, _: *const D3D12_RECT) {
        LOG.lock().expect("log").push(format!("clear={:#x}", h.ptr));
    }

    let vtbl = ID3D12GraphicsCommandListVtbl {
        _base: [core::ptr::null(); 9], Close: close, Reset: reset, _clear_state: core::ptr::null(),
        DrawInstanced: draw, _draw_dispatch: [core::ptr::null(); 2], CopyBufferRegion: copy_buf, CopyTextureRegion: copy_tex,
        _copy_tiles_resolve: [core::ptr::null(); 3], IASetPrimitiveTopology: topo, RSSetViewports: vp, RSSetScissorRects: sc,
        _om_blend_stencil: [core::ptr::null(); 2], SetPipelineState: pso, ResourceBarrier: barrier, _exec_bundle: core::ptr::null(),
        SetDescriptorHeaps: heaps, _set_comp_rs: core::ptr::null(), SetGraphicsRootSignature: rs, _set_comp_dt: core::ptr::null(),
        SetGraphicsRootDescriptorTable: dt, _set_comp_c1: core::ptr::null(), SetGraphicsRoot32BitConstant: c1,
        _set_comp_cn: core::ptr::null(), SetGraphicsRoot32BitConstants: cn, _root_views_ia_so: [core::ptr::null(); 9],
        OMSetRenderTargets: om, _clear_dsv: core::ptr::null(), ClearRenderTargetView: clear,
    };

    let mut staging = vec![0u8; 4096];
    let st = D3d12Staging { resource: 0x1000 as *mut c_void, ptr: staging.as_mut_ptr(), ring_capacity: 512, atlas_offset: 600, capacity: staging.len() };
    let t = AtlasTextureDesc { id: AtlasTextureId(1), format: AtlasFormat::R8Unorm, width: 32, height: 32, storage: false };
    let atlases = [(0x2000 as *mut c_void, t)];
    let pipes = [0x3000 as *mut c_void];
    let mut cl = ID3D12GraphicsCommandList { lp_vtbl: &vtbl };

    // SAFETY: mock vtable and stack buffers outlive `exec`.
    let mut exec = unsafe { D3d12FfiExecutor::new(&mut cl, &pipes, st, &atlases) };
    // SAFETY: sentinel pointers only logged by the mock vtable.
    unsafe {
        exec.set_context(D3d12Context {
            target_res: 0x4000 as *mut c_void,
            target_rtv: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x4001 },
            target_format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            target_extent: [320, 240],
            srv_heap: 0x5000 as *mut c_void,
            quad_rs: 0x5001 as *mut c_void,
            quad_srv: D3D12_GPU_DESCRIPTOR_HANDLE { ptr: 0x6000 },
            stroke_cov_srv: D3D12_GPU_DESCRIPTOR_HANDLE { ptr: 0x6200 },
            blur_res: core::ptr::null_mut(),
            blur_rtv: D3D12_CPU_DESCRIPTOR_HANDLE::default(),
            stroke_direct: core::ptr::null_mut(),
            stroke_cov: core::ptr::null_mut(),
            ldr: false,
        });
        exec.set_glyph_bake(D3d12GlyphBake {
            atlas_res: 0x7000 as *mut c_void,
            atlas_rtv: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x7001 },
            bake_pipe: 0x7002 as *mut c_void,
            bake_srv: D3D12_GPU_DESCRIPTOR_HANDLE { ptr: 0x6100 },
            first: 12,
            count: 5,
            clear: true,
        });
    }

    let px = vec![0x7fu8; 16];
    exec.upload_atlas_rect(AtlasUploadDesc {
        texture: t.id, format: t.format, rect: AtlasUploadRect { x: 2, y: 3, width: 4, height: 4 },
        bytes: &px, bytes_per_row: 4,
    }).expect("atlas upload");

    exec.begin_render_pass(RenderPassDesc { width: 320, height: 240, clear_color: Some([0.0; 4]) }).expect("begin");
    assert!(exec.begin_render_pass(RenderPassDesc { width: 320, height: 240, clear_color: None }).is_err());
    assert!(exec.set_scissor(ScissorRect { x: i32::MAX as u32, y: 0, width: 1, height: 1 }).is_err());
    exec.bind_pipeline(PipelineId(0)).expect("bind");
    exec.end_render_pass().expect("end");
    exec.present(SurfaceId(0)).expect("present");
    exec.finish().expect("finish");

    let log = LOG.lock().expect("log").clone();
    // Verify hazard-free glyph bake sequence: PSR->RT, bind bake_srv (0x6100 != quad_srv 0x6000), pc.z=-1, draw 6x5, RT->PSR, then main target RTV + quad_srv (0x6000).
    assert!(log.contains(&format!("barrier(0x7000) {STATE_PIXEL_SHADER_RESOURCE:#x}->{STATE_RENDER_TARGET:#x}")));
    assert!(log.contains(&"rtv=0x7001".to_string()));
    assert!(log.contains(&"clear=0x7001".to_string()));
    assert!(log.contains(&"srv=0x6100".to_string()));
    assert!(log.contains(&"push z=-1.0 first=12".to_string()));
    assert!(log.contains(&"pso=0x7002".to_string()));
    assert!(log.contains(&"draw 6x5".to_string()));
    assert!(log.contains(&format!("barrier(0x7000) {STATE_RENDER_TARGET:#x}->{STATE_PIXEL_SHADER_RESOURCE:#x}")));
    assert!(log.contains(&"rtv=0x4001".to_string()));
    assert!(log.contains(&"srv=0x6000".to_string()));
}

#[test]
fn frame_spec_defaults_conservatively_to_clip_and_stroke_grad() {
    // Unspecialized callers (`None`, when `set_frame_spec` was not called) MUST default to 6
    // (`HAS_CLIP = true, STROKE_GRAD = true`) so clipping & stroke gradients are never compiled out.
    assert_eq!(DEFAULT_FRAME_SPEC, 6);
    assert_eq!(resolve_frame_spec(None), (true, true));
    assert_eq!(resolve_frame_spec(Some(0)), (false, false));
    assert_eq!(resolve_frame_spec(Some(2)), (true, false));
    assert_eq!(resolve_frame_spec(Some(4)), (false, true));
    assert_eq!(resolve_frame_spec(Some(6)), (true, true));

    // Verify stroke_spec_flags matches resolved default specialization bits.
    let (has_clip, has_stroke_grad) = resolve_frame_spec(None);
    assert_eq!(stroke_spec_flags(false, has_clip, has_stroke_grad), 6);
    assert_eq!(stroke_spec_flags(true, has_clip, has_stroke_grad), 7);
    assert_eq!(quad_spec_flags(false, has_clip), 2);
    assert_eq!(quad_spec_flags(true, has_clip), 3);

    // Union-stroke window extent never underflows on inverted/degenerate windows.
    assert_eq!(stroke_window_extent([10, 20, 50, 90]), [40, 70]);
    assert_eq!(stroke_window_extent([50, 90, 50, 90]), [0, 0]);
    assert_eq!(stroke_window_extent([100, 80, 20, 10]), [0, 0]);
}

#[test]
fn executor_union_stroke_avoids_srv_rtv_hazard_and_rejects_inverted_window() {
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    LOG.lock().expect("log").clear();

    type Cl = *mut ID3D12GraphicsCommandList;
    unsafe extern "system" fn close(_: Cl) -> HRESULT { 0 }
    unsafe extern "system" fn reset(_: Cl, _: *mut c_void, _: *mut c_void) -> HRESULT { 0 }
    unsafe extern "system" fn draw(_: Cl, v: u32, inst: u32, _: u32, _: u32) {
        LOG.lock().expect("log").push(format!("draw {v}x{inst}"));
    }
    unsafe extern "system" fn copy_buf(_: Cl, _: *mut c_void, _: u64, _: *mut c_void, _: u64, _: u64) {}
    unsafe extern "system" fn copy_tex(_: Cl, _: *const D3D12_TEXTURE_COPY_LOCATION, _: u32, _: u32, _: u32, _: *const D3D12_TEXTURE_COPY_LOCATION, _: *const D3D12_BOX) {}
    unsafe extern "system" fn topo(_: Cl, _: u32) {}
    unsafe extern "system" fn vp(_: Cl, _: u32, _: *const D3D12_VIEWPORT) {}
    unsafe extern "system" fn sc(_: Cl, _: u32, _: *const D3D12_RECT) {}
    unsafe extern "system" fn pso(_: Cl, p: *mut c_void) { LOG.lock().expect("log").push(format!("pso={:#x}", p as usize)); }
    unsafe extern "system" fn barrier(_: Cl, _: u32, b: *const D3D12_RESOURCE_BARRIER) {
        let t = unsafe { (*b).Transition };
        LOG.lock().expect("log").push(format!("barrier({:#x}) {:#x}->{:#x}", t.pResource as usize, t.StateBefore, t.StateAfter));
    }
    unsafe extern "system" fn heaps(_: Cl, _: u32, _: *const *mut c_void) {}
    unsafe extern "system" fn rs(_: Cl, _: *mut c_void) {}
    unsafe extern "system" fn dt(_: Cl, _: u32, h: D3D12_GPU_DESCRIPTOR_HANDLE) {
        LOG.lock().expect("log").push(format!("srv={:#x}", h.ptr));
    }
    unsafe extern "system" fn c1(_: Cl, _: u32, _: u32, _: u32) {}
    unsafe extern "system" fn cn(_: Cl, _: u32, _: u32, _: *const c_void, _: u32) {}
    unsafe extern "system" fn om(_: Cl, _: u32, h: *const D3D12_CPU_DESCRIPTOR_HANDLE, _: i32, _: *const D3D12_CPU_DESCRIPTOR_HANDLE) {
        let ptr = unsafe { (*h).ptr };
        LOG.lock().expect("log").push(format!("rtv={ptr:#x}"));
    }
    unsafe extern "system" fn clear(_: Cl, h: D3D12_CPU_DESCRIPTOR_HANDLE, _: *const [f32; 4], _: u32, _: *const D3D12_RECT) {
        LOG.lock().expect("log").push(format!("clear={:#x}", h.ptr));
    }

    let vtbl = ID3D12GraphicsCommandListVtbl {
        _base: [core::ptr::null(); 9], Close: close, Reset: reset, _clear_state: core::ptr::null(),
        DrawInstanced: draw, _draw_dispatch: [core::ptr::null(); 2], CopyBufferRegion: copy_buf, CopyTextureRegion: copy_tex,
        _copy_tiles_resolve: [core::ptr::null(); 3], IASetPrimitiveTopology: topo, RSSetViewports: vp, RSSetScissorRects: sc,
        _om_blend_stencil: [core::ptr::null(); 2], SetPipelineState: pso, ResourceBarrier: barrier, _exec_bundle: core::ptr::null(),
        SetDescriptorHeaps: heaps, _set_comp_rs: core::ptr::null(), SetGraphicsRootSignature: rs, _set_comp_dt: core::ptr::null(),
        SetGraphicsRootDescriptorTable: dt, _set_comp_c1: core::ptr::null(), SetGraphicsRoot32BitConstant: c1,
        _set_comp_cn: core::ptr::null(), SetGraphicsRoot32BitConstants: cn, _root_views_ia_so: [core::ptr::null(); 9],
        OMSetRenderTargets: om, _clear_dsv: core::ptr::null(), ClearRenderTargetView: clear,
    };

    let mut staging = vec![0u8; 4096];
    let st = D3d12Staging { resource: 0x1000 as *mut c_void, ptr: staging.as_mut_ptr(), ring_capacity: 512, atlas_offset: 600, capacity: staging.len() };
    let pipes = [0x3000 as *mut c_void];
    let mut cl = ID3D12GraphicsCommandList { lp_vtbl: &vtbl };

    // SAFETY: mock vtable and stack buffers outlive `exec`.
    let mut exec = unsafe { D3d12FfiExecutor::new(&mut cl, &pipes, st, &[]) };
    // SAFETY: sentinel pointers only logged by the mock vtable.
    unsafe {
        exec.set_context(D3d12Context {
            target_res: 0x4000 as *mut c_void,
            target_rtv: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x4001 },
            target_format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            target_extent: [320, 240],
            srv_heap: 0x5000 as *mut c_void,
            quad_rs: 0x5001 as *mut c_void,
            quad_srv: D3D12_GPU_DESCRIPTOR_HANDLE { ptr: 0x6000 },
            stroke_cov_srv: D3D12_GPU_DESCRIPTOR_HANDLE { ptr: 0x6200 },
            blur_res: 0x8000 as *mut c_void,
            blur_rtv: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: 0x8001 },
            stroke_direct: 0x9001 as *mut c_void,
            stroke_cov: 0x9002 as *mut c_void,
            ldr: false,
        });
    }

    exec.begin_render_pass(RenderPassDesc { width: 320, height: 240, clear_color: None }).expect("begin");
    exec.bind_pipeline(PipelineId(0)).expect("bind");

    // Inverted window must return `InvalidDimensions` without underflow.
    let err = exec.draw_stroke(StrokeDraw {
        prim: 0, end_prim: 1, target: 0, segs: 4, batch: false, union: true, window: [100, 80, 40, 20],
    });
    assert_eq!(err, Err(FfiError::InvalidDimensions { width: 0, height: 0 }));

    // Valid union stroke: `blur_res` (0x8000) must transition PSR->RT, bind hazard-free `stroke_cov_srv` (0x6200 != 0x6000),
    // draw coverage, transition RT->PSR, then rebind `target_rtv` (0x4001) + `quad_srv` (0x6000) to composite.
    LOG.lock().expect("log").clear();
    exec.draw_stroke(StrokeDraw {
        prim: 3, end_prim: 4, target: 3, segs: 7, batch: false, union: true, window: [10, 20, 110, 120],
    }).expect("union stroke");
    exec.end_render_pass().expect("end");

    let log = LOG.lock().expect("log").clone();
    assert_eq!(
        log,
        vec![
            format!("barrier(0x8000) {STATE_PIXEL_SHADER_RESOURCE:#x}->{STATE_RENDER_TARGET:#x}"),
            "rtv=0x8001".to_string(),
            "clear=0x8001".to_string(),
            "srv=0x6200".to_string(),
            "pso=0x9002".to_string(),
            "draw 6x7".to_string(),
            format!("barrier(0x8000) {STATE_RENDER_TARGET:#x}->{STATE_PIXEL_SHADER_RESOURCE:#x}"),
            "rtv=0x4001".to_string(),
            "srv=0x6000".to_string(),
            "pso=0x9001".to_string(),
            "draw 6x1".to_string(),
        ]
    );
}
