//! Encoder, atlas upload, `dispatch_stream`, executor ABI, and live GPU dispatch suites.
//! Expectations are derived from the inputs (tile rects, stride, format), not pinned numbers.
#![allow(unsafe_code)] // FFI mock command tables only.

use morf_gpu::glyph::{Curve, GLYPH_CURVE_WIDTH, GlyphCurves, GlyphSlot};
use morf_gpu::{ColorRampAtlas, ColorStop, RAMP_WIDTH};
use morf_hal_native::GpuCommand;
use morf_hal_native::ffi_executors::*;
use morf_hal_native::*;
use morf_theme::LinearRgba;

const MS_VENDOR: u32 = 0x1414;
const WARP_DEVICE: u32 = 0x008C;

fn adapter(name: &str, ty: DeviceType, driver: &str, vram: u64) -> AdapterInfo {
    AdapterInfo {
        name: name.into(),
        vendor_id: 0x1002,
        device_id: 1,
        device_type: ty,
        driver_name: driver.into(),
        vram_bytes: vram,
    }
}

#[test]
fn rejects_cpu_software_adapters_and_selects_hardware() {
    let filter = AdapterFilter::default();
    let mut adapters = vec![
        adapter("llvmpipe (LLVM 19)", DeviceType::Cpu, "lavapipe", 0),
        AdapterInfo {
            vendor_id: MS_VENDOR,
            device_id: WARP_DEVICE,
            ..adapter(
                "Microsoft Basic Render Driver",
                DeviceType::Other,
                "WARP",
                512 << 20,
            )
        },
    ];
    assert!(matches!(
        filter.select_hardware(&adapters),
        HardwareSelection::FallbackToCpu {
            reason: FallbackReason::OnlySoftwareAdapters,
            ..
        }
    ));
    adapters.push(adapter(
        "AMD Radeon RX 6600",
        DeviceType::DiscreteGpu,
        "RADV",
        8 << 30,
    ));
    assert!(
        matches!(filter.select_hardware(&adapters), HardwareSelection::Hardware(a) if a.name.contains("RX 6600"))
    );
    let strict = AdapterFilter {
        min_vram_bytes: u64::MAX,
        ..filter
    };
    assert!(matches!(
        strict.select_hardware(&adapters),
        HardwareSelection::FallbackToCpu {
            reason: FallbackReason::InsufficientVram,
            ..
        }
    ));
}

#[test]
fn triple_ring_epoch_fencing_16_tile_scissors_and_zero_submit_on_none() {
    let (mut prim_ring, mut style_ring) = (
        TripleRingBuffer::<GpuPrimitive>::new(64).expect("ring"),
        TripleRingBuffer::<GpuStyle>::new(64).expect("ring"),
    );
    let h1 = prim_ring.begin_frame(1).expect("f1");
    let _ = (
        prim_ring
            .push_slice(&h1, &[GpuPrimitive::default(); 4])
            .expect("push"),
        prim_ring.begin_frame(2).expect("f2"),
        prim_ring.begin_frame(3).expect("f3"),
    );
    assert!(matches!(
        prim_ring.begin_frame(4),
        Err(HalError::RingSlotBusy { .. })
    ));
    prim_ring.signal_gpu_completed(1);
    let (h4, hs) = (
        prim_ring.begin_frame(4).expect("f4 after fence"),
        style_ring.begin_frame(4).expect("s4"),
    );
    let (ps, ss) = (
        prim_ring
            .push_slice(&h4, &[GpuPrimitive::default(); 2])
            .expect("push4"),
        style_ring
            .push_slice(&hs, &[GpuStyle::default(); 2])
            .expect("spush4"),
    );
    assert_eq!(
        (ps.len_bytes, ss.len_bytes),
        (2 * size_of::<GpuPrimitive>(), 2 * size_of::<GpuStyle>())
    );

    let mut enc = CommandEncoder::with_capacity(64);
    let empty = enc
        .encode_damaged_frame(4, [1280, 800], &FrameDamage::None, ps, ss, 2)
        .expect("enc");
    assert!(empty.is_empty());

    let tiles: [[u32; 4]; 16] = core::array::from_fn(|i| [(i as u32) * 32, 0, 32, 32]);
    let dmg = FrameDamage::from_tiles(&tiles).expect("16 tiles");
    let stream = enc
        .encode_damaged_frame(5, [1280, 800], &dmg, ps, ss, 2)
        .expect("enc16");
    let staging = vec![0u8; ps.offset_bytes.max(ss.offset_bytes) + ps.len_bytes.max(ss.len_bytes)];
    let mut verifier = DryRunFfiVerifier::new(8, staging.len());
    let stats = dispatch_stream(&mut verifier, &stream, &staging, &[], None, SurfaceId(0))
        .expect("dispatch 16 tiles");
    assert_eq!(stats.draw_calls, tiles.len());
    assert_eq!(verifier.report().draw_calls, tiles.len() as u32);
}

#[test]
fn encode_frame_clamps_tiles_skips_offscreen_and_orders_atlas_uploads_first() {
    let viewport = [100u32, 50];
    let tiles = [[90, 40, 50, 50], [200, 0, 8, 8], [0, 0, 10, 10]];
    let slice = RingSlice {
        slot_index: 0,
        epoch: 1,
        offset_bytes: 0,
        len_bytes: 64,
        element_count: 2,
    };
    let mut enc = CommandEncoder::default();
    let stream = enc
        .encode_frame(
            1,
            viewport,
            &FrameDamage::from_tiles(&tiles).expect("tiles"),
            &[slice],
            3,
            2,
            &[],
        )
        .expect("encode");
    let cmds = stream.commands();
    assert!(
        cmds[..3]
            .iter()
            .enumerate()
            .all(|(i, c)| *c == GpuCommand::UploadAtlasRect { index: i as u32 })
    );
    let scissors: Vec<[u32; 4]> = cmds
        .iter()
        .filter_map(|c| {
            if let GpuCommand::SetScissor(r) = c {
                Some(*r)
            } else {
                None
            }
        })
        .collect();
    let expected: Vec<[u32; 4]> = tiles
        .iter()
        .filter_map(|&[x, y, w, h]| {
            let (x1, y1) = ((x + w).min(viewport[0]), (y + h).min(viewport[1]));
            (x < viewport[0] && y < viewport[1]).then(|| [x, y, x1 - x, y1 - y])
        })
        .collect();
    assert_eq!(scissors, expected);
    let uploads_only = enc
        .encode_frame(2, viewport, &FrameDamage::None, &[slice], 1, 2, &[])
        .expect("uploads only");
    assert_eq!(
        uploads_only.commands(),
        &[GpuCommand::UploadAtlasRect { index: 0 }]
    );
    assert!(
        enc.encode_frame(3, viewport, &FrameDamage::None, &[slice], 0, 2, &[])
            .expect("idle")
            .is_empty()
    );
}

#[test]
fn dry_run_accepts_valid_frame_and_rejects_bad_ordering() {
    let payload = [1u8; 64];
    let slice = RingSlice {
        slot_index: 0,
        epoch: 1,
        offset_bytes: 0,
        len_bytes: payload.len(),
        element_count: 2,
    };
    let mut enc = CommandEncoder::with_capacity(16);
    let stream = enc
        .encode_frame(1, [1280, 720], &FrameDamage::Full, &[slice], 0, 42, &[])
        .expect("encode valid frame");
    let mut verifier = DryRunFfiVerifier::new(8, 256);
    let stats = dispatch_stream(
        &mut verifier,
        &stream,
        &payload,
        &[],
        Some([0.02, 0.02, 0.03, 1.0]),
        SurfaceId(1),
    )
    .expect("valid frame should pass");
    assert_eq!(
        (
            stats.draw_calls,
            verifier.report().draw_calls,
            verifier.report().uploaded_bytes,
            verifier.report().presented_surface,
        ),
        (1, 1, payload.len(), Some(SurfaceId(1)))
    );

    let mut bad = DryRunFfiVerifier::new(2, 64);
    bad.begin_render_pass(RenderPassDesc {
        width: 100,
        height: 100,
        clear_color: None,
    })
    .expect("begin pass");
    assert!(matches!(
        bad.set_scissor(ScissorRect {
            x: 50,
            y: 0,
            width: 60,
            height: 100,
        }),
        Err(FfiError::ScissorOutOfBounds { .. })
    ));

    let mut in_pass = DryRunFfiVerifier::new(2, 64);
    in_pass
        .begin_render_pass(RenderPassDesc {
            width: 100,
            height: 100,
            clear_color: None,
        })
        .expect("begin pass");
    assert_eq!(
        in_pass.present(SurfaceId(0)),
        Err(FfiError::PresentInsideRenderPass)
    );
}

fn tex(format: AtlasFormat, width: u32, height: u32) -> AtlasTextureDesc {
    AtlasTextureDesc {
        id: AtlasTextureId(7),
        format,
        width,
        height,
        storage: false,
    }
}
fn upload<'a>(
    t: &AtlasTextureDesc,
    rect: AtlasUploadRect,
    bytes_per_row: u32,
    bytes: &'a [u8],
) -> AtlasUploadDesc<'a> {
    AtlasUploadDesc {
        texture: t.id,
        format: t.format,
        rect,
        bytes_per_row,
        bytes,
    }
}

#[test]
fn atlas_upload_validation_rejects_malicious_rects_without_panicking() {
    let t = tex(AtlasFormat::Rgba8Unorm, 64, 32);
    let bpp = t.format.bytes_per_texel() as usize;
    let data = vec![0u8; 64 * 32 * bpp];
    let stride = 64 * bpp as u32;
    let r = |x, y, width, height| AtlasUploadRect {
        x,
        y,
        width,
        height,
    };
    let ok = upload(&t, r(8, 4, 16, 8), stride, &data);
    assert_eq!(ok.validate(&t), Ok(16 * bpp));
    assert_eq!(ok.rows(&t).expect("rows").count(), 8);
    for bad in [
        r(0, 0, 0, 4),
        r(0, 0, 4, 0),
        r(60, 0, 8, 1),
        r(0, 30, 1, 4),
        r(u32::MAX, 0, 2, 1),
        r(0, u32::MAX, 1, 2),
        r(1, 1, u32::MAX, u32::MAX),
    ] {
        assert!(
            matches!(
                upload(&t, bad, stride, &data).validate(&t),
                Err(FfiError::AtlasRectOutOfBounds { .. })
            ),
            "{bad:?}"
        );
    }
    assert_eq!(
        upload(&t, r(0, 0, 16, 2), 16 * bpp as u32 - 1, &data).validate(&t),
        Err(FfiError::AtlasStrideTooSmall {
            bytes_per_row: 16 * bpp as u32 - 1,
            row_bytes: 16 * bpp
        })
    );
    let short = &data[..(stride as usize) * 7 + 16 * bpp - 1];
    assert_eq!(
        upload(&t, r(0, 0, 16, 8), stride, short).validate(&t),
        Err(FfiError::AtlasDataTooShort {
            len: short.len(),
            required: short.len() + 1
        })
    );
    assert_eq!(
        upload(&t, r(0, 0, 16, 8), stride, &[]).rows(&t).err(),
        Some(FfiError::AtlasDataTooShort {
            len: 0,
            required: short.len() + 1
        })
    );
    let other = AtlasUploadDesc {
        format: AtlasFormat::R8Unorm,
        ..ok
    };
    assert_eq!(other.validate(&t), Err(FfiError::AtlasFormatMismatch(t.id)));
    assert_eq!(
        AtlasUploadDesc {
            texture: AtlasTextureId(99),
            ..ok
        }
        .validate(&t),
        Err(FfiError::UnknownAtlas(AtlasTextureId(99)))
    );
    let mut dry = DryRunFfiVerifier::new(1, 0);
    assert_eq!(dry.upload_atlas_rect(ok), Err(FfiError::UnknownAtlas(t.id)));
    dry.register_atlas(t);
    dry.upload_atlas_rect(ok).expect("registered upload");
    assert_eq!(
        (dry.report().atlas_uploads, dry.report().atlas_bytes),
        (1, ok.packed_len())
    );
}

#[test]
fn f32_to_f16_matches_ieee_binary16() {
    let cases = [
        (0.0f32, 0x0000u16),
        (-0.0, 0x8000),
        (1.0, 0x3c00),
        (-2.0, 0xc000),
        (0.5, 0x3800),
        (65504.0, 0x7bff),
        (65520.0, 0x7c00),
        (f32::INFINITY, 0x7c00),
        (f32::NEG_INFINITY, 0xfc00),
        (2f32.powi(-24), 0x0001),
        (2f32.powi(-14), 0x0400),
        (2f32.powi(-26), 0x0000),
        (1.0 + 2f32.powi(-11), 0x3c00),
        (1.0 + 3.0 * 2f32.powi(-11), 0x3c02),
    ];
    for (v, h) in cases {
        assert_eq!(f32_to_f16(v), h, "{v}");
    }
    assert_eq!(f32_to_f16(f32::NAN) & 0x7c00, 0x7c00);
    assert_ne!(f32_to_f16(f32::NAN) & 0x03ff, 0);
}

#[test]
fn glyph_curve_rows_upload_as_packed_rgba32f_once() {
    let mut curves = GlyphCurves::default();
    let line = |a: [f32; 2], b: [f32; 2]| Curve {
        p0: a,
        p1: [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5],
        p2: b,
        line: true,
    };
    let tri = [
        line([0.0, 0.0], [700.0, 0.0]),
        line([700.0, 0.0], [350.0, 900.0]),
        line([350.0, 900.0], [0.0, 0.0]),
    ];
    // Enough glyphs to spill into a second row.
    let mut k = 0u16;
    while curves.len() <= GLYPH_CURVE_WIDTH as usize {
        assert!(matches!(
            curves.insert((1, 0, k), &tri, 1000),
            Ok(GlyphSlot::At(_))
        ));
        k += 1;
    }
    let desc = AtlasTextureDesc::glyph_curves(AtlasTextureId::GLYPH_CURVES);
    let mut scratch = Vec::new();
    let texels = curves.texels().to_vec();
    let up = glyph_curve_uploads(&mut curves, desc.id, &mut scratch).expect("dirty rows");
    assert_eq!(
        (up.texture, up.format, up.rect.x, up.rect.y, up.rect.width),
        (desc.id, AtlasFormat::Rgba32Float, 0, 0, desc.width)
    );
    assert_eq!(
        up.rect.height as usize,
        texels.len().div_ceil(desc.width as usize)
    );
    let got: Vec<[f32; 4]> = up
        .rows(&desc)
        .expect("valid")
        .flat_map(|row| {
            row.as_chunks::<16>()
                .0
                .iter()
                .map(|t| {
                    core::array::from_fn(|i| {
                        f32::from_le_bytes([t[i * 4], t[i * 4 + 1], t[i * 4 + 2], t[i * 4 + 3]])
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect();
    assert_eq!(
        &got[..texels.len()],
        texels.as_slice(),
        "every written texel is sent as is"
    );
    assert!(
        got[texels.len()..].iter().all(|t| *t == [0.0; 4]),
        "the last row is padded with zero texels"
    );
    assert!(
        glyph_curve_uploads(&mut curves, desc.id, &mut scratch).is_none(),
        "rows are sent once"
    );
    // A glyph added later sends only the rows it touched.
    let last_row = (curves.len() / desc.width as usize) as u32;
    curves.insert((2, 0, 0), &tri, 1000).expect("room");
    assert_eq!(
        glyph_curve_uploads(&mut curves, desc.id, &mut scratch).map(|u| u.rect.y),
        Some(last_row)
    );
}

#[test]
fn ramp_atlas_batches_consecutive_dirty_rows_as_rgba16f() {
    let mut ramps = ColorRampAtlas::new();
    let stop = |t, v| ColorStop::new(t, LinearRgba::new(v, 1.0 - v, 0.25, 1.0));
    let rows: Vec<u32> = (0..3)
        .map(|i| ramps.bake_ramp(&[stop(0.0, i as f32 * 0.1), stop(1.0, 1.0)]))
        .collect();
    let mut expected_rows = rows.clone();
    expected_rows.sort_unstable();
    let src: Vec<Vec<[f32; 4]>> = expected_rows
        .iter()
        .map(|&r| ramps.row_pixels(r).expect("row").to_vec())
        .collect();
    let desc = AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP);
    let mut scratch = Vec::new();
    let uploads = ramp_atlas_uploads(&mut ramps, desc.id, &mut scratch);
    assert_eq!(uploads.len(), 1, "consecutive rows batch into one upload");
    let up = uploads[0];
    assert_eq!(
        (up.rect.y, up.rect.height, up.rect.width),
        (expected_rows[0], rows.len() as u32, RAMP_WIDTH as u32)
    );
    assert_eq!(up.validate(&desc), Ok(RAMP_WIDTH * 8));
    for (row, texels) in up.rows(&desc).expect("rows").zip(&src) {
        let want: Vec<u8> = texels
            .iter()
            .flatten()
            .flat_map(|&c| f32_to_f16(c).to_le_bytes())
            .collect();
        assert_eq!(row, want.as_slice());
    }
    assert!(ramp_atlas_uploads(&mut ramps, desc.id, &mut scratch).is_empty());
}

#[test]
fn dispatch_stream_bridges_encoder_streams_and_rejects_bad_indices() {
    let t = tex(AtlasFormat::R8Unorm, 32, 32);
    let pixels = vec![9u8; 32 * 32];
    let ups = [
        upload(
            &t,
            AtlasUploadRect {
                x: 0,
                y: 0,
                width: 4,
                height: 4,
            },
            32,
            &pixels,
        ),
        upload(
            &t,
            AtlasUploadRect {
                x: 8,
                y: 8,
                width: 2,
                height: 3,
            },
            32,
            &pixels,
        ),
    ];
    let staging = vec![0u8; 512];
    let slice = RingSlice {
        slot_index: 0,
        epoch: 1,
        offset_bytes: 128,
        len_bytes: 96,
        element_count: 3,
    };
    let tiles = [[0, 0, 16, 16], [16, 16, 16, 16]];
    let mut enc = CommandEncoder::default();
    let stream = enc
        .encode_frame(
            1,
            [32, 32],
            &FrameDamage::from_tiles(&tiles).expect("tiles"),
            &[slice],
            ups.len() as u32,
            3,
            &[],
        )
        .expect("encode");
    let mut dry = DryRunFfiVerifier::new(1, staging.len()).with_atlases(&[t]);
    let stats = dispatch_stream(
        &mut dry,
        &stream,
        &staging,
        &ups,
        Some([0.0, 0.0, 0.0, 1.0]),
        SurfaceId(4),
    )
    .expect("dispatch");
    assert_eq!(
        (stats.draw_calls, stats.atlas_uploads, stats.uploaded_bytes),
        (tiles.len(), ups.len(), slice.len_bytes)
    );
    assert_eq!(
        stats.atlas_bytes,
        ups.iter().map(AtlasUploadDesc::packed_len).sum::<usize>()
    );
    assert_eq!(
        (dry.report().presented_surface, stats.commands),
        (Some(SurfaceId(4)), stream.len())
    );

    dry.reset(staging.len());
    assert_eq!(
        dispatch_stream(&mut dry, &stream, &staging, &ups[..1], None, SurfaceId(0)).err(),
        Some(FfiError::UnknownAtlasUpload(1))
    );
    dry.reset(staging.len());
    assert!(matches!(
        dispatch_stream(&mut dry, &stream, &staging[..200], &ups, None, SurfaceId(0)),
        Err(FfiError::UploadOutOfBounds { .. })
    ));
}

/// Runs a SPIRV-Tools / glslang binary; `None` when it is not installed.
fn tool(cmd: &str, args: &[&std::ffi::OsStr]) -> Option<std::process::Output> {
    std::process::Command::new(cmd).args(args).output().ok()
}

#[test]
fn spirv_modules_assemble_validate_and_match_spirv_as() {
    let dir = std::env::temp_dir().join(format!("morf_spv_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    for (name, text) in SPIRV_SHADERS {
        let spv = assemble_spirv(text).expect(name);
        assert!(
            spv.len() > 5
                && spv[0] == 0x0723_0203
                && spv[1] == 0x0001_0300
                && spv[3] > 1
                && spv[4] == 0,
            "{name}: header"
        );
        let mut idx = 5usize;
        while idx < spv.len() {
            let wc = (spv[idx] >> 16) as usize;
            assert!(wc >= 1, "{name}: zero word count");
            idx += wc;
        }
        assert_eq!(
            idx,
            spv.len(),
            "{name}: instruction stream must tile the module exactly"
        );
        let (bin, asm, ours) = (
            dir.join(format!("{name}.spv")),
            dir.join(format!("{name}.spvasm")),
            dir.join(format!("{name}.ref.spv")),
        );
        std::fs::write(
            &bin,
            spv.iter()
                .flat_map(|w| w.to_le_bytes())
                .collect::<Vec<u8>>(),
        )
        .expect("write spv");
        std::fs::write(&asm, text).expect("write asm");
        // Full validation and an independent assembler oracle when SPIRV-Tools is installed (skipped otherwise).
        let Some(val) = tool(
            "spirv-val",
            &[
                "--target-env".as_ref(),
                "vulkan1.3".as_ref(),
                bin.as_os_str(),
            ],
        ) else {
            eprintln!("spirv-val missing: {name} not validated");
            continue;
        };
        assert!(
            val.status.success(),
            "spirv-val {name}: {}",
            String::from_utf8_lossy(&val.stderr)
        );
        let assembled = tool(
            "spirv-as",
            &[
                "--target-env".as_ref(),
                "vulkan1.1".as_ref(),
                asm.as_os_str(),
                "-o".as_ref(),
                ours.as_os_str(),
            ],
        )
        .expect("spirv-as next to spirv-val");
        assert!(
            assembled.status.success(),
            "spirv-as {name}: {}",
            String::from_utf8_lossy(&assembled.stderr)
        );
        let reference: Vec<u32> = std::fs::read(&ours)
            .expect("spirv-as output")
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&b| u32::from_le_bytes(b))
            .collect();
        // Word 2 is the generator id; every other word (version, bound, instructions) must be identical.
        assert_eq!(
            (reference[1], reference[3]),
            (spv[1], spv[3]),
            "{name}: version / id bound"
        );
        assert_eq!(
            reference[5..],
            spv[5..],
            "{name}: instruction words differ from spirv-as"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    assert!(
        assemble_spirv("%1 = OpNotAnOpcode %2").is_err()
            && assemble_spirv("OpDecorate %x NotAnEnum").is_err()
    );
    assert!(
        QUAD_MSL_SRC.contains("vs_main")
            && QUAD_MSL_SRC.contains("fs_main")
            && QUAD_HLSL_SRC.contains("VSMain")
            && QUAD_HLSL_SRC.contains("PSMain")
    );
}

/// The checked-in `.spvasm` must be what `shaders/build.sh` produces from the GLSL (skipped without glslang).
#[test]
fn checked_in_spirv_assembly_is_fresh() {
    let shaders = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("shaders");
    if tool("glslangValidator", &["--version".as_ref()]).is_none()
        || tool("spirv-opt", &["--version".as_ref()]).is_none()
    {
        // silent-skip-ok: shader freshness needs glslang + spirv-tools on PATH; CI hosts without them still compile the checked-in SPIR-V.
        eprintln!("glslang/spirv-opt missing: freshness skipped");
        return;
    }
    let dir = std::env::temp_dir().join(format!("morf_fresh_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("tmp dir");
    for (entry, _) in SPIRV_SHADERS {
        std::fs::copy(shaders.join(entry), dir.join(entry)).expect("copy glsl");
    }
    let core_shaders =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../morf-hal-core/shaders");
    std::fs::copy(shaders.join("build.sh"), dir.join("build.sh")).expect("copy build.sh");
    let out = std::process::Command::new("sh")
        .arg(dir.join("build.sh"))
        .env("MORF_SHADER_INCLUDE_DIR", &core_shaders)
        .output()
        .expect("sh");
    assert!(
        out.status.success(),
        "build.sh: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    for (name, text) in SPIRV_SHADERS {
        assert_eq!(
            std::fs::read_to_string(dir.join(format!("{name}.spvasm"))).expect("regenerated"),
            text,
            "{name}.spvasm is stale: run shaders/build.sh"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn presenter_cpu_fallback_is_deterministic_and_validates_every_frame() {
    let mut p = GpuPresenter::probe_with_filter(&AdapterFilter {
        min_vram_bytes: u64::MAX,
        ..AdapterFilter::default()
    });
    assert_eq!(p.capabilities().backend, GpuActiveBackend::ParallelCpu);
    let (prims, styles) = ([GpuPrimitive::default(); 3], [GpuStyle::default(); 2]);
    if morf_hal_native::gpu_required() {
        let refused = p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [1280, 720],
            clear_color: None,
            shaders: &[],
        });
        assert!(
            matches!(refused, Err(GpuSubmitError::Ffi(FfiError::GpuRequired(_)))),
            "MORF_REQUIRE_GPU=1 must refuse CPU fallback: {refused:?}"
        );
        let out = std::process::Command::new(std::env::current_exe().expect("test exe"))
            .env("MORF_REQUIRE_GPU", "0")
            .args([
                "--exact",
                "presenter_cpu_fallback_is_deterministic_and_validates_every_frame",
            ])
            .output()
            .expect("spawn CPU fallback subprocess");
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            out.status.success() && stdout.contains("1 passed"),
            "CPU fallback subprocess failed:\nstdout:\n{stdout}\nstderr:\n{stderr}"
        );
        return;
    }
    let r = p.submit_quads(&prims, &styles, 1280, 720);
    assert_eq!(
        (
            r.frame_index,
            r.primitive_count,
            r.uploaded_bytes,
            r.draw_calls,
            r.hardware_dispatched
        ),
        (1, 3, size_of_val(&prims) + size_of_val(&styles), 1, false)
    );
    let t = AtlasTextureDesc {
        id: AtlasTextureId(0),
        format: AtlasFormat::R8Unorm,
        width: 16,
        height: 16,
        storage: false,
    };
    p.register_atlas(t).expect("register");
    let px = [1u8; 256];
    let ups = [upload(
        &t,
        AtlasUploadRect {
            x: 2,
            y: 2,
            width: 4,
            height: 4,
        },
        16,
        &px,
    )];
    let idle = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::None,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [64, 64],
            clear_color: None,
            shaders: &[],
        })
        .expect("idle");
    assert_eq!((idle.command_count, idle.draw_calls), (0, 0));
    let only_uploads = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::None,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &ups,
            viewport: [64, 64],
            clear_color: None,
            shaders: &[],
        })
        .expect("uploads");
    assert_eq!(
        (
            only_uploads.atlas_uploads,
            only_uploads.atlas_bytes,
            only_uploads.draw_calls
        ),
        (1, ups[0].packed_len(), 0)
    );
    let bad = [upload(
        &t,
        AtlasUploadRect {
            x: 14,
            y: 0,
            width: 4,
            height: 1,
        },
        16,
        &px,
    )];
    assert!(matches!(
        p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &bad,
            viewport: [64, 64],
            clear_color: None,
            shaders: &[]
        }),
        Err(GpuSubmitError::Ffi(FfiError::AtlasRectOutOfBounds { .. }))
    ));
    for _ in 0..8 {
        p.submit_quads(&prims, &styles, 32, 32);
    }
    assert_eq!(
        p.frame_count(),
        12,
        "failed frames still advance the fenced ring without wedging it"
    );
    let big = vec![GpuPrimitive::default(); 4096];
    assert_eq!(
        p.submit_quads(&big, &styles, 32, 32).uploaded_bytes,
        size_of_val(big.as_slice()) + size_of_val(&styles),
        "ring grows past its initial slot"
    );
    assert!(matches!(
        p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [0, 4],
            clear_color: None,
            shaders: &[]
        }),
        Err(GpuSubmitError::Ffi(FfiError::InvalidDimensions { .. }))
    ));
}

#[test]
fn presenter_probes_cleanly_and_dispatches_on_detected_backend() {
    let mut p = GpuPresenter::probe();
    let caps = p.capabilities();
    assert!(!caps.device_name.is_empty());
    let (prims, styles) = ([GpuPrimitive::default(); 3], [GpuStyle::default(); 2]);
    if caps.backend == GpuActiveBackend::ParallelCpu && morf_hal_native::gpu_required() {
        let refused = p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 72],
            clear_color: None,
            shaders: &[],
        });
        assert!(
            matches!(refused, Err(GpuSubmitError::Ffi(FfiError::GpuRequired(_)))),
            "MORF_REQUIRE_GPU=1 must refuse CPU fallback when no native GPU feature/device is active: {refused:?}"
        );
        return;
    }
    let r = p.submit_quads(&prims, &styles, 128, 72);
    assert_eq!(
        (r.backend, r.frame_index, r.draw_calls),
        (caps.backend, 1, 1)
    );
    assert_eq!(
        r.hardware_dispatched,
        caps.backend != GpuActiveBackend::ParallelCpu
    );
}

/// Real GPU: clear + scissored quad draws + dirty-rect atlas uploads, verified by pixel readback.
/// Runs on any Vulkan 1.3 hardware adapter; reports and returns early when none is present.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_hardware_renders_damage_tiles_and_uploads_atlases() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: live dispatch skipped");
        return;
    }
    eprintln!(
        "live Vulkan dispatch on: {}",
        p.vulkan_device_mut()
            .map(|d| d.adapter().name.clone())
            .unwrap_or_default()
    );
    let (glyph, ramp) = (
        tex(AtlasFormat::R8Unorm, 64, 64),
        AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP),
    );
    p.register_atlas(glyph).expect("R8 data texture");
    p.register_atlas(ramp).expect("ramp");
    let px = vec![200u8; 64 * 64];
    let mut ramps = ColorRampAtlas::new();
    ramps.bake_ramp(&[
        ColorStop::new(0.0, LinearRgba::new(1.0, 0.0, 0.0, 1.0)),
        ColorStop::new(1.0, LinearRgba::new(0.0, 0.0, 1.0, 1.0)),
    ]);
    let mut scratch = Vec::new();
    let mut ups = ramp_atlas_uploads(&mut ramps, ramp.id, &mut scratch);
    ups.push(upload(
        &glyph,
        AtlasUploadRect {
            x: 3,
            y: 5,
            width: 17,
            height: 9,
        },
        64,
        &px,
    ));

    let viewport = [64u32, 48];
    let (clear, quad) = ([0.0f32, 0.0, 1.0, 1.0], [1.0f32, 1.0, 0.0, 1.0]);
    let tiles = [[0u32, 0, 16, 16], [32, 16, 8, 8]];
    // One opaque full-viewport quad: every scissored tile must read back exactly its fill.
    let prims = [GpuPrimitive {
        rect_px: [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
        ..GpuPrimitive::default()
    }];
    let styles = [GpuStyle {
        fill_linear: quad,
        ..GpuStyle::default()
    }];
    let frame = GpuFrame {
        damage: FrameDamage::from_tiles(&tiles).expect("tiles"),
        prims: &prims,
        styles: &styles,
        atlas_uploads: &ups,
        viewport,
        clear_color: Some(clear),
        shaders: &[],
    };
    let t0 = std::time::Instant::now();
    let r = p.submit_frame(&frame).expect("hardware frame");
    let gpu_ns = p.finish().expect("finish");
    let wall_ns = t0.elapsed().as_nanos() as u64;
    assert!(r.hardware_dispatched && r.draw_calls == tiles.len() && r.atlas_uploads == ups.len());
    // The timestamps bracket work inside a submit the calls waited on: the span is positive and no longer than
    // their wall time (a misread timestampPeriod scales it out of that bound).
    let gpu_ns = gpu_ns.expect("a graphics queue with timestamps");
    assert!(
        gpu_ns > 0 && gpu_ns <= wall_ns,
        "GPU span {gpu_ns} ns outside (0, {wall_ns}] ns"
    );

    let half = |c: [f32; 4]| c.map(f32_to_f16);
    let inside = |tiles: &[[u32; 4]], x: u32, y: u32| {
        tiles
            .iter()
            .any(|&[tx, ty, tw, th]| x >= tx && x < tx + tw && y >= ty && y < ty + th)
    };
    let check = |p: &mut GpuPresenter, painted: &[[u32; 4]]| {
        let texels = p
            .vulkan_device_mut()
            .expect("device")
            .read_target_linear()
            .expect("readback");
        assert_eq!(texels.len(), (viewport[0] * viewport[1]) as usize);
        for (i, t) in texels.iter().enumerate() {
            let (x, y) = (i as u32 % viewport[0], i as u32 / viewport[0]);
            let want = if inside(painted, x, y) {
                half(quad)
            } else {
                half(clear)
            }
            .map(f16_to_f32);
            assert_eq!(*t, want, "pixel ({x}, {y})");
        }
    };
    check(&mut p, &tiles);

    // Partial damage without clear must LOAD the previous contents and only add the new tile.
    let extra = [[48u32, 40, 16, 8]];
    let frame2 = GpuFrame {
        damage: FrameDamage::from_tiles(&extra).expect("tile"),
        atlas_uploads: &[],
        clear_color: None,
        ..frame
    };
    assert_eq!(p.submit_frame(&frame2).expect("frame 2").draw_calls, 1);
    check(&mut p, &[tiles[0], tiles[1], extra[0]]);
    let idle = p
        .submit_frame(&GpuFrame {
            damage: FrameDamage::None,
            ..frame2
        })
        .expect("idle");
    assert!(!idle.hardware_dispatched && idle.command_count == 0 && idle.gpu_ns.is_none());

    // Malicious upload is rejected before any GPU copy; the device stays usable.
    let bad = [upload(
        &glyph,
        AtlasUploadRect {
            x: 60,
            y: 0,
            width: 8,
            height: 1,
        },
        64,
        &px,
    )];
    assert!(matches!(
        p.submit_frame(&GpuFrame {
            atlas_uploads: &bad,
            ..frame2
        }),
        Err(GpuSubmitError::Ffi(FfiError::AtlasRectOutOfBounds { .. }))
    ));
    assert_eq!(p.capabilities().backend, GpuActiveBackend::Vulkan);
    assert!(
        p.submit_frame(&frame)
            .expect("recovers")
            .hardware_dispatched
    );
}

/// Real GPU: `quad.frag` `ValueToneMap` (flags bit 2 = 4u, both `!ext` and `ext=true`) produces exact
/// hard-cutoff `Floor` invariance (including high brightness where `base < cutoff`) and matches CPU `Texels::linear_mapped`.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_quad_value_tonemap_matches_cpu_and_preserves_floor_cutoff() {
    use morf_geometry::image::{Image, ImageFormat, RAW_DB_MIN, RAW_DB_SPAN, ValueToneMap};
    use morf_geometry::vector::ColorStop as GeoStop;
    use morf_gpu::PrimitiveKind;

    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        return;
    }
    let img_atlas = AtlasTextureDesc::images(AtlasTextureId::IMAGES, 128);
    let ramp_atlas = AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP);
    p.register_atlas(img_atlas).expect("images");
    p.register_atlas(ramp_atlas).expect("ramp");

    // 64x4 Value16 ramp covering the full [-144, +24] dBFS raw range, stored little-endian in `Image`
    // and packed as `(hi, lo, 0, 255)` into the RGBA8 IMAGES atlas.
    let (w, h) = (64u32, 4u32);
    let geo_stops = [
        GeoStop {
            offset: 0.0,
            rgba: [0.02, 0.01, 0.08, 1.0],
        },
        GeoStop {
            offset: 0.5,
            rgba: [0.85, 0.15, 0.25, 1.0],
        },
        GeoStop {
            offset: 1.0,
            rgba: [1.0, 0.95, 0.4, 1.0],
        },
    ];
    let gpu_stops: Vec<ColorStop> = geo_stops
        .iter()
        .map(|s| {
            ColorStop::new(
                s.offset,
                LinearRgba::new(s.rgba[0], s.rgba[1], s.rgba[2], s.rgba[3]),
            )
        })
        .collect();
    let mut ramps = ColorRampAtlas::new();
    let row = ramps.bake_ramp(&gpu_stops) as f32;
    let mut ramp_scratch = Vec::new();
    let mut ups = ramp_atlas_uploads(&mut ramps, ramp_atlas.id, &mut ramp_scratch);

    let img = Image::blank(w, h, ImageFormat::R16).with_ramp(geo_stops);
    let mut r16_le = Vec::with_capacity((w * h * 2) as usize);
    let mut packed_rgba = Vec::with_capacity((w * h * 4) as usize);
    for _y in 0..h {
        for x in 0..w {
            let db = RAW_DB_MIN + (x as f32 / (w - 1) as f32) * RAW_DB_SPAN;
            let norm = ((db - RAW_DB_MIN) / RAW_DB_SPAN).clamp(0.0, 1.0);
            let q = (norm * 65535.0).round() as u16;
            let [lo, hi] = q.to_le_bytes();
            r16_le.extend_from_slice(&[lo, hi]);
            packed_rgba.extend_from_slice(&[hi, lo, 0, 255]);
        }
    }
    img.write([0, 0, w, h], &r16_le);
    ups.push(upload(
        &img_atlas,
        AtlasUploadRect {
            x: 0,
            y: 0,
            width: w,
            height: h,
        },
        w * 4,
        &packed_rgba,
    ));

    // High brightness boost: ceiling=-72, span=84 => base_db=-156 < RAW_DB_MIN (-144) => base < 0.
    // Floor=-90 dB hard cutoff must STILL produce exact ramp(0.0) for every texel < -90 dB!
    let tm = ValueToneMap::for_raw_db(-90.0, -72.0, 84.0, 1.35);
    assert!(tm.base < 0.0 && tm.cutoff > 0.0);

    let viewport = [64u32, 16];
    // Top half [0..64, 0..4]: plain box (`!ext && has_tm`, flags = 4u), payload = extra style index 0.
    // Bottom half [0..64, 8..12]: extended box (`ext && has_tm`, flags = 6u), payload = extra style index 2 (tm at e3 + 6u).
    let rect_plain = [0.0, 0.0, w as f32, h as f32];
    let rect_ext = [0.0, 8.0, w as f32, h as f32];
    let styles = [
        // style 0: tone-map for plain box
        GpuStyle {
            fill_linear: [tm.cutoff, tm.base, tm.inv_span, tm.gamma],
            ..GpuStyle::default()
        },
        // style 1: primary style for plain box
        GpuStyle {
            fill_linear: [1.0; 4],
            border_linear: [0.0, 0.0, w as f32, h as f32],
            specular_linear: [0.0, 0.0, 1.0, row],
        },
        // style 2..=3: ext box styles (img_r, cr, rads; s_src, s_dst, flags)
        GpuStyle {
            fill_linear: rect_ext,
            border_linear: rect_ext,
            specular_linear: [0.0; 4],
        },
        GpuStyle {
            fill_linear: [0.0; 4],
            border_linear: [0.0; 4],
            specular_linear: [0.0; 4],
        },
        // style 4: tone-map for ext box (at e3 + 6u)
        GpuStyle {
            fill_linear: [tm.cutoff, tm.base, tm.inv_span, tm.gamma],
            ..GpuStyle::default()
        },
        // style 5: primary style for ext box
        GpuStyle {
            fill_linear: [1.0; 4],
            border_linear: [0.0, 0.0, w as f32, h as f32],
            specular_linear: [0.0, 0.0, 1.0, row],
        },
    ];
    let prims = [
        GpuPrimitive {
            rect_px: rect_plain,
            kind_flags_radius: (PrimitiveKind::Image as u32) | (4u32 << 8),
            style_id: 1,
            clip_id: 0,
            payload: f32::from_bits(0),
        },
        GpuPrimitive {
            rect_px: rect_ext,
            kind_flags_radius: (PrimitiveKind::Image as u32) | (6u32 << 8),
            style_id: 5,
            clip_id: 0,
            payload: f32::from_bits(2),
        },
    ];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &ups,
        viewport,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(
        p.submit_frame(&frame)
            .expect("tonemap frame")
            .hardware_dispatched
    );
    let got = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");

    let t = img.texels();
    let ramp_zero = geo_stops[0].rgba;
    // Bound: 1 ramp texel step + half-float rounding.
    let bound = 0.015f32;
    let mut below_floor_checked = 0usize;
    let mut above_floor_checked = 0usize;
    for y_off in [0u32, 8u32] {
        for x in 0..w {
            let gpu_px = got[((y_off + 1) * viewport[0] + x) as usize];
            let cpu_px = t.linear_mapped(x, 1, img.ramp(), Some(tm));
            let err = (0..4)
                .map(|k| (gpu_px[k] - cpu_px[k]).abs())
                .fold(0.0f32, f32::max);
            assert!(
                err <= bound,
                "y_off={y_off} x={x}: gpu={gpu_px:?} cpu={cpu_px:?} err={err}"
            );
            let v = f32::from(u16::from_le_bytes([
                r16_le[(x * 2) as usize],
                r16_le[(x * 2 + 1) as usize],
            ])) / 65535.0;
            if v < tm.cutoff - 1e-4 {
                below_floor_checked += 1;
                let zerr = (0..4)
                    .map(|k| (gpu_px[k] - ramp_zero[k]).abs())
                    .fold(0.0f32, f32::max);
                assert!(
                    zerr <= 0.002,
                    "hard floor cutoff failed at x={x}: gpu={gpu_px:?} want={ramp_zero:?}"
                );
            } else if v > tm.cutoff + 0.05 {
                above_floor_checked += 1;
            }
        }
    }
    assert!(
        below_floor_checked >= 20 && above_floor_checked >= 20,
        "must exercise both sides of floor cutoff"
    );
}

/// Real GPU: translucent surface (`clear_color = [0, 0, 0, 0]`) using `FrameDamage::Tiles` clears each dirty
/// tile via `vkCmdClearAttachments` without ghosting old pixels, while preserving clean pixels outside dirty tiles.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_translucent_partial_tile_damage_clears_without_ghosting() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        return;
    }
    let viewport = [64u32, 48];
    let red = [1.0f32, 0.0, 0.0, 1.0];
    let green = [0.0f32, 1.0, 0.0, 1.0];
    let blue_half = [0.0f32, 0.0, 1.0, 0.5]; // premul = [0, 0, 0.5, 0.5]

    // Frame 1 (Full, transparent clear): three opaque quads across the viewport.
    let styles1 = [
        GpuStyle {
            fill_linear: red,
            ..GpuStyle::default()
        },
        GpuStyle {
            fill_linear: green,
            ..GpuStyle::default()
        },
    ];
    let prims1 = [
        GpuPrimitive {
            rect_px: [0.0, 0.0, 16.0, 16.0],
            style_id: 0,
            ..GpuPrimitive::default()
        }, // tile A: will be erased
        GpuPrimitive {
            rect_px: [24.0, 16.0, 16.0, 16.0],
            style_id: 0,
            ..GpuPrimitive::default()
        }, // tile B: will become semi-transparent blue
        GpuPrimitive {
            rect_px: [48.0, 32.0, 16.0, 16.0],
            style_id: 1,
            ..GpuPrimitive::default()
        }, // clean region: untouched
    ];
    let f1 = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims1,
        styles: &styles1,
        atlas_uploads: &[],
        viewport,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(
        p.submit_frame(&f1)
            .expect("translucent full")
            .hardware_dispatched
    );

    // Frame 2 (Tiles, clear_color = None): tile A has NO prims (must clear back to [0,0,0,0]),
    // tile B draws semi-transparent blue (must be [0, 0, 0.5, 0.5] with ZERO red bleed from frame 1!),
    // clean region [48..64, 32..48] is outside dirty tiles and must remain green [0, 1, 0, 1].
    let dirty = [[0u32, 0, 16, 16], [24, 16, 16, 16]];
    let styles2 = [GpuStyle {
        fill_linear: blue_half,
        ..GpuStyle::default()
    }];
    let prims2 = [GpuPrimitive {
        rect_px: [24.0, 16.0, 16.0, 16.0],
        style_id: 0,
        ..GpuPrimitive::default()
    }];
    let f2 = GpuFrame {
        damage: FrameDamage::from_tiles(&dirty).expect("dirty"),
        prims: &prims2,
        styles: &styles2,
        atlas_uploads: &[],
        viewport,
        clear_color: None,
        shaders: &[],
    };
    assert!(
        p.submit_frame(&f2)
            .expect("translucent tiles")
            .hardware_dispatched
    );

    let px = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("readback");
    let at = |x: u32, y: u32| px[(y * viewport[0] + x) as usize];
    assert_eq!(
        at(8, 8),
        [0.0, 0.0, 0.0, 0.0],
        "erased dirty tile A must clear to transparent without ghosting"
    );
    let b = at(32, 24);
    assert!(
        b[0] < 0.002 && b[1] < 0.002 && (b[2] - 0.5).abs() < 0.005 && (b[3] - 0.5).abs() < 0.005,
        "dirty tile B must have zero red bleed from previous frame: {b:?}"
    );
    assert_eq!(
        at(56, 40),
        green,
        "clean pixel outside dirty tiles must remain intact"
    );
    assert_eq!(
        at(40, 4),
        [0.0, 0.0, 0.0, 0.0],
        "clean transparent pixel must remain transparent"
    );
}

/// Frames run in flight: `submit_frame` returns once the frame is queued, so a frame whose GPU work is long
/// returns in less wall time than its own GPU span (a per-frame fence wait makes the call outlast the span).
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_frames_return_before_the_gpu_finishes() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: in-flight check skipped");
        return;
    }
    // Many translucent rounded full-viewport quads: GPU fill cost grows with their count, CPU cost barely does.
    // Software rasterizers (e.g. lavapipe under GPU-AV) already take hundreds of ms at 512x512 x 64 quads,
    // whereas hardware GPUs need 2048x2048 x 400 quads to clearly exceed CPU submit overhead.
    let is_software = p
        .vulkan_device_mut()
        .is_some_and(|d| d.adapter().device_type == DeviceType::Cpu);
    let (viewport, count) = if is_software {
        ([512u32, 512], 64usize)
    } else {
        ([2048u32, 2048], 400usize)
    };
    let prims = vec![
        GpuPrimitive {
            rect_px: [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
            kind_flags_radius: (64 * 256) << 16,
            ..GpuPrimitive::default()
        };
        count
    ];
    let styles = [GpuStyle {
        fill_linear: [0.01, 0.02, 0.03, 0.01],
        ..GpuStyle::default()
    }];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &[],
        viewport,
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    p.submit_frame(&frame)
        .expect("warm-up frame (creates the target)");
    p.finish().expect("drain");
    let t0 = std::time::Instant::now();
    assert!(p.submit_frame(&frame).expect("frame").hardware_dispatched);
    let wall_ns = t0.elapsed().as_nanos() as u64;
    let gpu_ns = p
        .finish()
        .expect("finish")
        .expect("a graphics queue with timestamps");
    eprintln!("submit returned after {wall_ns} ns; the frame ran {gpu_ns} ns on the GPU");
    assert!(
        wall_ns < gpu_ns,
        "submit_frame took {wall_ns} ns, as long as the GPU work ({gpu_ns} ns): it waited"
    );
}

/// Bloom follows the colours primitives paint with. A clip rect is stored in the style buffer too, and its
/// coordinates (hundreds of px) are not light: a frame of plain colours under a clip must not bloom.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_bloom_ignores_clip_rects_in_the_style_buffer() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: bloom check skipped");
        return;
    }
    let config = PresentConfig {
        bloom_intensity: 0.5,
        ..PresentConfig::default()
    };
    p.set_present_config(Some(config));
    let viewport = [320u32, 240];
    let plain = [0.8f32, 0.5, 0.2, 1.0];
    assert!(
        plain[..3].iter().all(|&c| c <= config.bloom_threshold),
        "the test colour must stay under the bloom threshold"
    );
    // Style 1 is a clip rect (clip_id = 2) far past the threshold in every coordinate.
    let clip = [
        10.0f32,
        20.0,
        viewport[0] as f32 - 30.0,
        viewport[1] as f32 - 40.0,
    ];
    assert!(clip.iter().all(|&v| v > config.bloom_threshold));
    let styles = [
        GpuStyle {
            fill_linear: plain,
            ..GpuStyle::default()
        },
        GpuStyle {
            fill_linear: clip,
            ..GpuStyle::default()
        },
    ];
    let prims = [GpuPrimitive {
        rect_px: [0.0, 0.0, viewport[0] as f32, viewport[1] as f32],
        clip_id: 2,
        ..GpuPrimitive::default()
    }];
    assert!(
        p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport,
            clear_color: Some([0.0; 4]),
            shaders: &[]
        })
        .expect("frame")
        .hardware_dispatched
    );
    assert!(
        !p.vulkan_device_mut().expect("vk").bloom_allocated(),
        "a clip rect's coordinates were read as HDR light"
    );
    // An HDR colour the frame paints does bloom.
    let hdr = [
        GpuStyle {
            fill_linear: [4.0, 2.0, 1.0, 1.0],
            ..GpuStyle::default()
        },
        styles[1],
    ];
    assert!(
        p.submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &hdr,
            atlas_uploads: &[],
            viewport,
            clear_color: Some([0.0; 4]),
            shaders: &[]
        })
        .expect("hdr frame")
        .hardware_dispatched
    );
    assert!(
        p.vulkan_device_mut().expect("vk").bloom_allocated(),
        "an HDR fill must bloom"
    );
}

/// Primitives and styles are serialized once, straight into the device's mapped ring: the executor copies
/// nothing after that, including on the frame that grows the ring past its first slot size.
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_frames_are_serialized_once_into_the_mapped_ring() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: ring check skipped");
        return;
    }
    // Style 0 paints the filler, style 1 a marker quad that moves every frame: the GPU must read this frame's bytes.
    let marker = [0.9f32, 0.1, 0.3, 1.0];
    let styles = [
        GpuStyle {
            fill_linear: [0.2, 0.4, 0.6, 1.0],
            ..GpuStyle::default()
        },
        GpuStyle {
            fill_linear: marker,
            ..GpuStyle::default()
        },
    ];
    let (side, viewport) = (8.0f32, [64u32, 64]);
    let filler = GpuPrimitive {
        rect_px: [0.0, 40.0, 6.0, 6.0],
        ..GpuPrimitive::default()
    };
    let first = p.submit_quads(&[filler], &styles, viewport[0], viewport[1]);
    // Larger than the first ring slot, so these frames reallocate the ring and the mapped buffer.
    let big = 2 * first.uploaded_bytes.max(64 * 1024) / size_of::<GpuPrimitive>();
    for (i, n) in [4, big, big, 4, big].into_iter().enumerate() {
        let mut prims = vec![filler; n];
        let at = [side * i as f32, side];
        prims.push(GpuPrimitive {
            rect_px: [at[0], at[1], side, side],
            style_id: 1,
            ..GpuPrimitive::default()
        });
        let r = p.submit_quads(&prims, &styles, viewport[0], viewport[1]);
        assert!(r.hardware_dispatched, "{r:?}");
        assert_eq!(
            r.uploaded_bytes,
            size_of_val(prims.as_slice()) + size_of_val(&styles),
            "the GPU reads every serialized byte"
        );
        assert_eq!(
            r.copied_bytes, 0,
            "frame {i}: {} bytes were copied again after serialization",
            r.copied_bytes
        );
        p.finish().expect("drain");
        let px = p
            .vulkan_device_mut()
            .expect("vk")
            .read_target_linear()
            .expect("readback");
        let got = px
            [(at[1] + side * 0.5) as usize * viewport[0] as usize + (at[0] + side * 0.5) as usize]
            .to_vec();
        // Half-float storage: within one f16 step of the marker colour at its magnitude.
        assert!(
            got.iter()
                .zip(marker)
                .all(|(g, m)| (g - m).abs() <= m.max(1.0) / 1024.0),
            "frame {i}: marker centre is {got:?}, want {marker:?}"
        );
    }
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
fn f16_to_f32(h: u16) -> f32 {
    let (exp, mant) = (i32::from((h >> 10) & 0x1f), f32::from(h & 0x3ff));
    let mag = if exp == 0 {
        mant * 2f32.powi(-24)
    } else {
        (1.0 + mant / 1024.0) * 2f32.powi(exp - 15)
    };
    if h & 0x8000 != 0 { -mag } else { mag }
}

/// Real GPU vs CPU oracle: the SDF quad SPIR-V on the selected Vulkan adapter must match
/// `LinearFramebuffer` (premultiplied linear light, `src_over`) on every pixel of a layered frame.
/// (Glyph outlines have their own oracle against the font rasterizer in `moose-morf/tests/gpu_text.rs`.)
#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
#[test]
fn vulkan_sdf_shaders_match_cpu_linear_framebuffer() {
    use morf_gpu::LinearFramebuffer;
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: GPU oracle skipped");
        return;
    }
    let (w, h) = (96u32, 64u32);

    let quad = |rect: [f32; 4], radius: f32, border: f32, style: u32| GpuPrimitive {
        rect_px: rect,
        kind_flags_radius: (((radius * 256.0) as u32) << 16) | (((border * 16.0) as u32) << 8),
        style_id: style,
        ..GpuPrimitive::default()
    };
    let style = |fill: [f32; 4], border: [f32; 4]| GpuStyle {
        fill_linear: fill,
        border_linear: border,
        specular_linear: [0.0; 4],
    };
    let (bg, rounded, (radius, border_w), translucent) = (
        [0.0, 0.0, w as f32, h as f32],
        [6.5, 5.0, 40.0, 30.0],
        (8.0, 2.0),
        [30.0, 20.0, 36.0, 28.0],
    );
    let styles = [
        style([0.05, 0.1, 0.2, 1.0], [0.0; 4]),
        style([0.9, 0.45, 0.1, 1.0], [0.05, 0.6, 0.95, 1.0]),
        style([0.2, 0.9, 0.35, 0.5], [0.0; 4]),
    ];
    let prims = [
        quad(bg, 0.0, 0.0, 0),
        quad(rounded, radius, border_w, 1),
        quad(translucent, 0.0, 0.0, 2),
    ];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &[],
        viewport: [w, h],
        clear_color: Some([0.0; 4]),
        shaders: &[],
    };
    assert!(
        p.submit_frame(&frame)
            .expect("gpu frame")
            .hardware_dispatched
    );
    let gpu: Vec<[f32; 4]> = p
        .vulkan_device_mut()
        .expect("device")
        .read_target_linear()
        .expect("readback");

    let mut cpu = LinearFramebuffer::new(w, h);
    for (prim, st) in prims.iter().zip(&styles) {
        let (r, bw) = (
            (prim.kind_flags_radius >> 16) as f32 / 256.0,
            ((prim.kind_flags_radius >> 8) & 0xff) as f32 / 16.0,
        );
        cpu.composite_sdf_quad(prim.rect_px, r, st.fill_linear, st.border_linear, bw);
    }

    // Every pixel is compared; the named classes prove each feature is actually exercised.
    let at = |x: f32, y: f32| (y as u32 * w + x as u32) as usize;
    let classes = [
        ("interior", at(20.0, 12.0)),
        ("corner AA fringe", at(rounded[0] + 2.0, rounded[1] + 2.0)),
        ("border", at(rounded[0] + 20.0, rounded[1] + 0.6)),
        (
            "alpha overlap",
            at(translucent[0] + 4.0, translucent[1] + 4.0),
        ),
    ];
    for (name, i) in classes {
        eprintln!("{name:>16}: gpu {:?} cpu {:?}", gpu[i], cpu.pixels[i]);
    }
    let (fringe, bg_px, border_px) = (
        cpu.pixels[classes[1].1],
        cpu.pixels[at(1.0, 1.0)],
        cpu.pixels[classes[2].1],
    );
    assert!(
        fringe != bg_px && fringe != border_px,
        "corner pixel must be a partial-coverage blend of border over background"
    );
    let (max_err, worst) = gpu
        .iter()
        .zip(&cpu.pixels)
        .enumerate()
        .map(|(i, (g, c))| {
            (
                g.iter()
                    .zip(c)
                    .map(|(a, b)| (a - b).abs())
                    .fold(0.0f32, f32::max),
                i,
            )
        })
        .fold((0.0f32, 0), |a, b| if b.0 > a.0 { b } else { a });
    eprintln!(
        "GPU vs CPU max |err| = {max_err:.5} at ({}, {}) over {} px",
        worst as u32 % w,
        worst as u32 / w,
        gpu.len()
    );
    assert!(
        max_err <= 0.02,
        "pixel ({}, {}): gpu {:?} cpu {:?}",
        worst as u32 % w,
        worst as u32 / w,
        gpu[worst],
        cpu.pixels[worst]
    );
}

#[cfg(all(target_os = "linux", feature = "vulkan-ffi"))]
mod vulkan_mock {
    use super::*;
    use core::ffi::c_void;
    use morf_hal_native::ffi_executors::vulkan::{self, ash, vk};
    use std::sync::Mutex;
    use vk::Handle;

    static LOG: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    type Copy = (u64, [i32; 2], [u32; 2]);
    static COPIES: Mutex<Vec<Copy>> = Mutex::new(Vec::new());
    fn log(s: &'static str) {
        LOG.lock().expect("log").push(s);
    }
    unsafe extern "system" fn bind(
        _: vk::CommandBuffer,
        _: vk::PipelineBindPoint,
        _: vk::Pipeline,
    ) {
        log("bind");
    }
    unsafe extern "system" fn viewport(
        _: vk::CommandBuffer,
        _: u32,
        _: u32,
        _: *const vk::Viewport,
    ) {
        log("viewport");
    }
    unsafe extern "system" fn scissor(_: vk::CommandBuffer, _: u32, _: u32, _: *const vk::Rect2D) {
        log("scissor");
    }
    unsafe extern "system" fn draw(_: vk::CommandBuffer, _: u32, _: u32, _: u32, _: u32) {
        log("draw");
    }
    unsafe extern "system" fn sets(
        _: vk::CommandBuffer,
        _: vk::PipelineBindPoint,
        _: vk::PipelineLayout,
        _: u32,
        n: u32,
        _: *const vk::DescriptorSet,
        _: u32,
        _: *const u32,
    ) {
        assert_eq!(n, 1);
        log("sets");
    }
    static PUSHED: Mutex<Vec<[f32; 4]>> = Mutex::new(Vec::new());
    unsafe extern "system" fn push(
        _: vk::CommandBuffer,
        _: vk::PipelineLayout,
        _: vk::ShaderStageFlags,
        offset: u32,
        size: u32,
        data: *const c_void,
    ) {
        assert_eq!((offset, size as usize), (0, size_of::<[f32; 4]>()));
        // SAFETY: the executor passes `size` readable bytes.
        PUSHED
            .lock()
            .expect("push")
            .push(unsafe { data.cast::<[f32; 4]>().read_unaligned() });
        log("push");
    }
    unsafe extern "system" fn begin(_: vk::CommandBuffer, _: *const vk::RenderingInfo<'_>) {
        log("begin");
    }
    unsafe extern "system" fn end(_: vk::CommandBuffer) {
        log("end");
    }
    unsafe extern "system" fn clear_att(
        _: vk::CommandBuffer,
        _: u32,
        _: *const vk::ClearAttachment,
        _: u32,
        _: *const vk::ClearRect,
    ) {
        log("clear_att");
    }
    unsafe extern "system" fn barrier(
        _: vk::CommandBuffer,
        _: vk::PipelineStageFlags,
        _: vk::PipelineStageFlags,
        _: vk::DependencyFlags,
        _: u32,
        _: *const vk::MemoryBarrier<'_>,
        _: u32,
        _: *const vk::BufferMemoryBarrier<'_>,
        _: u32,
        _: *const vk::ImageMemoryBarrier<'_>,
    ) {
        log("barrier");
    }
    unsafe extern "system" fn copy_buf(
        _: vk::CommandBuffer,
        _: vk::Buffer,
        _: vk::Buffer,
        _: u32,
        _: *const vk::BufferCopy,
    ) {
        log("copy_buf");
    }
    unsafe extern "system" fn copy(
        _: vk::CommandBuffer,
        _: vk::Buffer,
        _: vk::Image,
        _: vk::ImageLayout,
        _: u32,
        r: *const vk::BufferImageCopy,
    ) {
        // SAFETY: the executor passes one live stack region.
        let r = unsafe { *r };
        COPIES.lock().expect("copies").push((
            r.buffer_offset,
            [r.image_offset.x, r.image_offset.y],
            [r.image_extent.width, r.image_extent.height],
        ));
        log("copy");
    }

    #[test]
    fn vulkan_abi_sizes_and_executor_stages_packed_atlas_rows() {
        use core::mem::size_of;
        assert_eq!(
            (
                size_of::<vk::Rect2D>(),
                size_of::<vk::Viewport>(),
                size_of::<vk::ImageMemoryBarrier<'_>>(),
                size_of::<vk::BufferImageCopy>()
            ),
            (16, 24, 72, 56)
        );
        assert_eq!(
            (
                size_of::<vk::RenderingAttachmentInfo<'_>>(),
                size_of::<vk::RenderingInfo<'_>>(),
                size_of::<vk::GraphicsPipelineCreateInfo<'_>>(),
                size_of::<vk::ImageCreateInfo<'_>>()
            ),
            (72, 72, 144, 88)
        );
        assert_eq!(
            (
                size_of::<vk::PhysicalDeviceMemoryProperties>(),
                size_of::<vk::SubmitInfo<'_>>(),
                size_of::<vk::BufferCreateInfo<'_>>(),
                size_of::<vk::QueryPoolCreateInfo<'_>>()
            ),
            (520, 72, 56, 32)
        );
        // SAFETY: dynamically loads `libvulkan.so.1` via `libloading` and drops cleanly.
        assert!(matches!(
            unsafe { ash::Entry::load() },
            Ok(_) | Err(ash::LoadingError::LibraryLoadFailure(_))
        ));

        assert_eq!(
            (size_of::<vk::ClearAttachment>(), size_of::<vk::ClearRect>()),
            (24, 24)
        );
        // SAFETY: mock function pointers match the Vulkan C ABI and ignore the null command buffer.
        let mock_device = unsafe {
            ash::Device::load_with(
                |name| match name.to_bytes() {
                    b"vkCmdBindPipeline" => bind as *const c_void,
                    b"vkCmdSetViewport" => viewport as *const c_void,
                    b"vkCmdSetScissor" => scissor as *const c_void,
                    b"vkCmdDraw" => draw as *const c_void,
                    b"vkCmdBeginRendering" => begin as *const c_void,
                    b"vkCmdEndRendering" => end as *const c_void,
                    b"vkCmdClearAttachments" => clear_att as *const c_void,
                    b"vkCmdPipelineBarrier" => barrier as *const c_void,
                    b"vkCmdCopyBuffer" => copy_buf as *const c_void,
                    b"vkCmdCopyBufferToImage" => copy as *const c_void,
                    b"vkCmdBindDescriptorSets" => sets as *const c_void,
                    b"vkCmdPushConstants" => push as *const c_void,
                    _ => core::ptr::null(),
                },
                vk::Device::null(),
            )
        };
        let mut staging = vec![0u8; 4096];
        let st = vulkan::VulkanStaging {
            buffer: vk::Buffer::from_raw(1),
            ptr: staging.as_mut_ptr(),
            ring_capacity: 256,
            atlas_offset: 256,
            capacity: staging.len(),
        };
        let t = AtlasTextureDesc {
            id: AtlasTextureId(2),
            format: AtlasFormat::Rgba8Unorm,
            width: 32,
            height: 32,
            storage: false,
        };
        let atlases = [(
            t,
            vulkan::VulkanImage {
                image: vk::Image::from_raw(5),
                memory: vk::DeviceMemory::from_raw(6),
                view: vk::ImageView::from_raw(7),
            },
        )];
        let src: Vec<u8> = (0..32 * 32 * 4).map(|i| (i % 251) as u8).collect();
        let rect = AtlasUploadRect {
            x: 3,
            y: 4,
            width: 5,
            height: 6,
        };
        let up = upload(&t, rect, 32 * 4, &src[(4 * 32 + 3) * 4..]);
        let (pipes, bindings) = (
            [vk::Pipeline::from_raw(0x10)],
            vulkan::VulkanBindings {
                layout: vk::PipelineLayout::from_raw(0x20),
                set: vk::DescriptorSet::from_raw(0x30),
            },
        );
        // SAFETY: mock command table ignores the null command buffer; `staging` outlives the executor.
        let mut exec = unsafe {
            vulkan::VulkanFfiExecutor::new(
                vk::CommandBuffer::null(),
                &mock_device,
                &pipes,
                bindings,
                st,
                &atlases,
                vulkan::VulkanTarget {
                    image: vk::Image::from_raw(8),
                    view: vk::ImageView::from_raw(9),
                    extent: [64, 64],
                },
            )
        };
        exec.upload_slice(0, &[7; 16]).expect("ring upload");
        assert!(
            matches!(
                exec.upload_slice(250, &[0; 16]),
                Err(FfiError::UploadOutOfBounds { .. })
            ),
            "ring region is bounded by ring_capacity"
        );
        exec.upload_atlas_rect(up).expect("atlas upload");
        let big = upload(
            &t,
            AtlasUploadRect {
                x: 0,
                y: 0,
                width: 32,
                height: 32,
            },
            32 * 4,
            &src,
        );
        assert!(
            matches!(
                exec.upload_atlas_rect(big),
                Err(FfiError::AtlasStagingFull { .. })
            ),
            "staging overflow must be caught before any copy"
        );
        assert!(matches!(
            exec.set_scissor(ScissorRect {
                x: 0,
                y: 0,
                width: 4,
                height: 4
            }),
            Err(FfiError::ScissorOutOfBounds { .. })
        ));
        exec.begin_render_pass(RenderPassDesc {
            width: 64,
            height: 64,
            clear_color: Some([0.0; 4]),
        })
        .expect("begin");
        assert_eq!(
            exec.upload_atlas_rect(up),
            Err(FfiError::UploadInsideRenderPass)
        );
        assert_eq!(
            exec.draw_instanced(DrawCall {
                vertex_count: 6,
                instance_count: 1,
                first_vertex: 0,
                first_instance: 0
            }),
            Err(FfiError::NoPipelineBound)
        );
        exec.bind_pipeline(PipelineId(0)).expect("bind");
        assert!(
            exec.set_scissor(ScissorRect {
                x: 60,
                y: 0,
                width: 8,
                height: 1
            })
            .is_err()
        );
        exec.set_scissor(ScissorRect {
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        })
        .expect("scissor");
        exec.draw_instanced(DrawCall {
            vertex_count: 6,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        })
        .expect("draw");
        exec.end_render_pass().expect("end");
        exec.finish().expect("finish");

        let row_bytes = (rect.width * 4) as usize;
        let (offset, origin, extent) = COPIES.lock().expect("copies")[0];
        assert_eq!(
            (origin, extent),
            ([rect.x as i32, rect.y as i32], [rect.width, rect.height])
        );
        assert!(offset as usize >= st.atlas_offset && offset % 16 == 0);
        for r in 0..rect.height as usize {
            let s = ((rect.y as usize + r) * 32 + rect.x as usize) * 4;
            assert_eq!(
                &staging[offset as usize + r * row_bytes..][..row_bytes],
                &src[s..s + row_bytes],
                "row {r} packed tightly"
            );
        }
        assert_eq!(&staging[..16], &[7; 16]);
        assert_eq!(
            LOG.lock().expect("log").as_slice(),
            [
                "barrier", "copy", "barrier", "barrier", "begin", "viewport", "bind", "sets",
                "push", "scissor", "draw", "end"
            ]
        );
        assert_eq!(
            PUSHED.lock().expect("push").as_slice(),
            [[64.0, 64.0, 0.0, 0.0]],
            "push = pass extent"
        );
    }
}

#[cfg(feature = "metal-ffi")]
#[test]
fn metal_abi_sizes() {
    use ffi_executors::metal::*;
    assert_eq!(
        (size_of::<MTLScissorRect>(), size_of::<MTLRegion>()),
        (4 * size_of::<usize>(), 6 * size_of::<usize>())
    );
}

#[cfg(feature = "vulkan-ffi")]
#[test]
fn vulkan_compute_rgba16f_storage_write_and_read_preserves_hdr_and_fractional_values() {
    use morf_hal_native::ffi_executors::assemble_spirv;
    use morf_hal_native::{
        AtlasFormat, AtlasTextureDesc, AtlasTextureId, ComputeAccess, ComputeBinding,
        ComputeBindingDesc, ComputeBindingKind, ComputeBufferDesc, ComputeBufferId,
        ComputeDispatch, ComputeOp, ComputePipelineDesc, ComputePipelineId, FfiError,
        GpuActiveBackend, GpuPresenter,
    };

    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan || !p.supports_compute() {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but Vulkan compute adapter is unavailable"
        );
        // silent-skip-ok: no Vulkan compute adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }

    // Unsupported storage format (`R8Unorm`) must fail honestly at register_atlas.
    let bad_storage = p.register_atlas(AtlasTextureDesc {
        id: AtlasTextureId(0x401),
        format: AtlasFormat::R8Unorm,
        width: 8,
        height: 8,
        storage: true,
    });
    assert!(
        matches!(bad_storage, Err(FfiError::AtlasFormatMismatch(_))),
        "R8Unorm storage atlas must be rejected, got {bad_storage:?}"
    );

    let (w, h) = (8u32, 8u32);
    let atlas_id = AtlasTextureId::COMPUTE_TARGET;
    p.register_atlas(AtlasTextureDesc::storage_rgba16f(atlas_id, w, h))
        .expect("register Rgba16Float storage atlas");

    // Compute shader 1: write HDR + sub-8bit-quantization values `(1.5, 0.002, 4.25, 1.0)`
    // into every texel of the `Rgba16Float` storage image at binding 0.
    let write_spv = assemble_spirv(
        r#"
OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main" %gid
OpExecutionMode %main LocalSize 8 8 1
OpDecorate %gid BuiltIn GlobalInvocationId
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%u32 = OpTypeInt 32 0
%i32 = OpTypeInt 32 1
%f32 = OpTypeFloat 32
%v3u = OpTypeVector %u32 3
%v2u = OpTypeVector %u32 2
%v2i = OpTypeVector %i32 2
%v4f = OpTypeVector %f32 4
%ptr_in_v3u = OpTypePointer Input %v3u
%gid = OpVariable %ptr_in_v3u Input
%img_t = OpTypeImage %f32 2D 0 0 0 2 Rgba16f
%ptr_img = OpTypePointer UniformConstant %img_t
%img = OpVariable %ptr_img UniformConstant
%c_r = OpConstant %f32 1.5
%c_g = OpConstant %f32 0.002
%c_b = OpConstant %f32 4.25
%c_a = OpConstant %f32 1.0
%val = OpConstantComposite %v4f %c_r %c_g %c_b %c_a
%main = OpFunction %void None %fn
%entry = OpLabel
%id = OpLoad %v3u %gid
%xy_u = OpVectorShuffle %v2u %id %id 0 1
%xy = OpBitcast %v2i %xy_u
%tex = OpLoad %img_t %img
OpImageWrite %tex %xy %val
OpReturn
OpFunctionEnd
"#,
    )
    .expect("assemble Rgba16f write compute shader");

    // Compute shader 2: read texel `(3, 2)` from the `Rgba16Float` storage image at binding 0
    // via `OpImageRead` and store the 4 f32 lanes into SSBO binding 1.
    let read_spv = assemble_spirv(
        r#"
OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %main "main"
OpExecutionMode %main LocalSize 1 1 1
OpDecorate %arr ArrayStride 4
OpDecorate %ssbo Block
OpMemberDecorate %ssbo 0 Offset 0
OpDecorate %img DescriptorSet 0
OpDecorate %img Binding 0
OpDecorate %buf DescriptorSet 0
OpDecorate %buf Binding 1
%void = OpTypeVoid
%fn = OpTypeFunction %void
%i32 = OpTypeInt 32 1
%f32 = OpTypeFloat 32
%v2i = OpTypeVector %i32 2
%v4f = OpTypeVector %f32 4
%img_t = OpTypeImage %f32 2D 0 0 0 2 Rgba16f
%ptr_img = OpTypePointer UniformConstant %img_t
%img = OpVariable %ptr_img UniformConstant
%arr = OpTypeRuntimeArray %f32
%ssbo = OpTypeStruct %arr
%ptr_ssbo = OpTypePointer StorageBuffer %ssbo
%ptr_f32 = OpTypePointer StorageBuffer %f32
%buf = OpVariable %ptr_ssbo StorageBuffer
%i0 = OpConstant %i32 0
%i1 = OpConstant %i32 1
%i2 = OpConstant %i32 2
%i3 = OpConstant %i32 3
%coord = OpConstantComposite %v2i %i3 %i2
%main = OpFunction %void None %fn
%entry = OpLabel
%tex = OpLoad %img_t %img
%px = OpImageRead %v4f %tex %coord
%r = OpCompositeExtract %f32 %px 0
%g = OpCompositeExtract %f32 %px 1
%b = OpCompositeExtract %f32 %px 2
%a = OpCompositeExtract %f32 %px 3
%p0 = OpAccessChain %ptr_f32 %buf %i0 %i0
OpStore %p0 %r
%p1 = OpAccessChain %ptr_f32 %buf %i0 %i1
OpStore %p1 %g
%p2 = OpAccessChain %ptr_f32 %buf %i0 %i2
OpStore %p2 %b
%p3 = OpAccessChain %ptr_f32 %buf %i0 %i3
OpStore %p3 %a
OpReturn
OpFunctionEnd
"#,
    )
    .expect("assemble Rgba16f read compute shader");

    let write_pipe = ComputePipelineId(710);
    let read_pipe = ComputePipelineId(711);
    let out_buf = ComputeBufferId(712);

    p.register_compute_pipeline(ComputePipelineDesc::from_spirv_words(
        write_pipe,
        &write_spv,
        "main",
        0,
        vec![ComputeBindingDesc {
            binding: 0,
            kind: ComputeBindingKind::StorageImage,
        }],
    ))
    .expect("register write pipeline");
    p.register_compute_pipeline(ComputePipelineDesc::from_spirv_words(
        read_pipe,
        &read_spv,
        "main",
        0,
        vec![
            ComputeBindingDesc {
                binding: 0,
                kind: ComputeBindingKind::StorageImage,
            },
            ComputeBindingDesc {
                binding: 1,
                kind: ComputeBindingKind::StorageBuffer,
            },
        ],
    ))
    .expect("register read pipeline");
    p.create_compute_buffer(ComputeBufferDesc {
        id: out_buf,
        size: 16,
    })
    .expect("create readback ssbo");

    p.execute_compute_ops(vec![
        ComputeOp::Dispatch(ComputeDispatch {
            pipeline: write_pipe,
            workgroups: [1, 1, 1],
            push_constants: Vec::new(),
            bindings: vec![ComputeBinding::StorageImage {
                binding: 0,
                atlas: atlas_id,
            }],
        }),
        ComputeOp::Dispatch(ComputeDispatch {
            pipeline: read_pipe,
            workgroups: [1, 1, 1],
            push_constants: Vec::new(),
            bindings: vec![
                ComputeBinding::StorageImage {
                    binding: 0,
                    atlas: atlas_id,
                },
                ComputeBinding::StorageBuffer {
                    binding: 1,
                    buffer: out_buf,
                    offset: 0,
                    size: 16,
                    access: ComputeAccess::Write,
                },
            ],
        }),
    ])
    .expect("execute Rgba16Float write + read compute batch");

    let want = [1.5f32, 0.002, 4.25, 1.0];

    // 1. Verify GPU-side compute `OpImageRead` saw exact HDR + fractional values across barrier.
    let ssbo_bytes = p
        .read_compute_buffer(out_buf, 0, 16)
        .expect("read_compute_buffer");
    let gpu_read: Vec<f32> = ssbo_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&c| f32::from_le_bytes(c))
        .collect();
    assert_eq!(gpu_read.len(), 4);
    for (c, (&got, &exp)) in gpu_read.iter().zip(&want).enumerate() {
        assert!(
            (got - exp).abs() < 1e-3,
            "GPU-side Rgba16Float read channel {c} mismatch: got {got}, want {exp}"
        );
    }

    // 2. Verify host readback of the Rgba16Float storage atlas preserves every pixel's HDR & tiny values.
    let pixels = p.read_atlas_rgba16f(atlas_id).expect("read_atlas_rgba16f");
    assert_eq!(pixels.len(), (w * h) as usize);
    for (idx, px) in pixels.iter().enumerate() {
        for c in 0..4 {
            assert!(
                (px[c] - want[c]).abs() < 1e-3,
                "pixel {idx} channel {c} mismatch: got {}, want {}",
                px[c],
                want[c]
            );
        }
    }

    let _ = p.destroy_compute_buffer(out_buf);
    let _ = p.destroy_compute_pipeline(write_pipe);
    let _ = p.destroy_compute_pipeline(read_pipe);
}
