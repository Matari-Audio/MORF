//! Focused oracle test for per-slot Vulkan atlas staging slices: verifies that back-to-back
//! atlas-uploading frames stay pipelined across `FRAMES_IN_FLIGHT` slots without draining all
//! slots, and that every slot sees its exact uploaded atlas contents even after subsequent slots
//! immediately overwrite their own staging slices and the same destination atlas row.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use morf_gpu::{ColorRampAtlas, ColorStop};
use morf_hal_native::ffi_executors::PresentConfig;
use morf_hal_native::ffi_executors::vulkan::{ATLAS_STAGING_BYTES, FRAMES_IN_FLIGHT};
use morf_hal_native::{
    AtlasTextureDesc, AtlasTextureId, FrameDamage, GpuActiveBackend, GpuFrame, GpuPresenter,
    GpuPrimitive, GpuStyle, ramp_atlas_uploads,
};
use morf_theme::LinearRgba;

#[test]
fn per_slot_atlas_staging_preserves_contents_across_pipelined_overwrites() {
    let mut p = GpuPresenter::probe();
    if p.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }
    p.set_present_config(Some(PresentConfig::default()));
    let ramp = AtlasTextureDesc::color_ramp(AtlasTextureId::COLOR_RAMP);
    p.register_atlas(ramp).expect("register COLOR_RAMP");

    // 6 unmistakable solid colors, one per back-to-back frame (> 2x FRAMES_IN_FLIGHT).
    // Every frame overwrites COLOR_RAMP row 0 with its own color and draws into its own disjoint
    // viewport tile (using partial damage after frame 0 so earlier tiles stay preserved on the
    // render target for final verification).
    const COLORS: [[f32; 4]; 6] = [
        [0.95, 0.08, 0.08, 1.0],
        [0.08, 0.90, 0.12, 1.0],
        [0.10, 0.15, 0.95, 1.0],
        [0.92, 0.88, 0.08, 1.0],
        [0.08, 0.88, 0.92, 1.0],
        [0.90, 0.10, 0.88, 1.0],
    ];
    let tile_w = 64u32;
    let tile_h = 64u32;
    let viewport = [tile_w * COLORS.len() as u32, tile_h];
    let style = [GpuStyle::default()];
    let mut max_in_flight = 0usize;

    for (i, &rgba) in COLORS.iter().enumerate() {
        let mut ramps = ColorRampAtlas::new();
        let row = ramps.bake_ramp(&[
            ColorStop::new(0.0, LinearRgba::new(rgba[0], rgba[1], rgba[2], rgba[3])),
            ColorStop::new(1.0, LinearRgba::new(rgba[0], rgba[1], rgba[2], rgba[3])),
        ]);
        assert_eq!(row, 0, "fresh atlas always overwrites row 0");
        let mut scratch = Vec::new();
        let ups = ramp_atlas_uploads(&mut ramps, ramp.id, &mut scratch);
        assert!(!ups.is_empty());

        let x0 = i as u32 * tile_w;
        // Stack several overlapping quads per tile so earlier slots are still executing on the GPU
        // while subsequent slots write their own staging slice and submit.
        let prim = GpuPrimitive {
            rect_px: [x0 as f32, 0.0, tile_w as f32, tile_h as f32],
            style_id: 0,
            payload: (1 + row * 4) as f32,
            ..GpuPrimitive::default()
        };
        let prims = [prim; 32];
        let damage = if i == 0 {
            FrameDamage::Full
        } else {
            FrameDamage::from_tiles(&[[x0, 0, tile_w, tile_h]]).expect("tile damage")
        };
        let r = p
            .submit_frame(&GpuFrame {
                damage,
                prims: &prims,
                styles: &style,
                atlas_uploads: &ups,
                viewport,
                clear_color: (i == 0).then_some([0.0, 0.0, 0.0, 1.0]),
                shaders: &[],
            })
            .expect("pipelined atlas frame");
        assert!(r.hardware_dispatched);
        let in_flight = p.vulkan_device_mut().expect("vk").in_flight_slots();
        max_in_flight = max_in_flight.max(in_flight);
    }

    // 1. Disjointness invariant: every slot has its own non-overlapping ATLAS_STAGING_BYTES slice.
    {
        let dev = p.vulkan_device_mut().expect("vk");
        let mut prev_end = 0usize;
        for slot in 0..FRAMES_IN_FLIGHT {
            let (start, end) = dev.atlas_staging_slice(slot);
            assert_eq!(
                end - start,
                ATLAS_STAGING_BYTES,
                "slot {slot} slice must hold ATLAS_STAGING_BYTES"
            );
            assert!(
                start >= prev_end,
                "slot {slot} slice [{start}, {end}) overlaps previous end {prev_end}"
            );
            prev_end = end;
        }
    }

    // 2. Pipelining invariant: atlas-uploading frames must NOT drain all slots via finish().
    assert!(
        max_in_flight >= FRAMES_IN_FLIGHT,
        "expected up to {FRAMES_IN_FLIGHT} simultaneous in-flight slots with atlas uploads, observed max {max_in_flight}"
    );

    // 3. Pixel oracle: every tile rendered across all 6 pipelined frames must match its own uploaded color.
    let linear = p
        .vulkan_device_mut()
        .expect("vk")
        .read_target_linear()
        .expect("read_target_linear");
    let w = viewport[0] as usize;
    for (i, &want) in COLORS.iter().enumerate() {
        let cx = i * tile_w as usize + (tile_w as usize / 2);
        let cy = tile_h as usize / 2;
        let got = linear[cy * w + cx];
        let max_err = got
            .iter()
            .zip(&want)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0f32, f32::max);
        assert!(
            max_err < 0.02,
            "tile {i} corrupted by pipelined atlas overwrite: want={want:?} got={got:?} max_err={max_err:.4}"
        );
    }
}
