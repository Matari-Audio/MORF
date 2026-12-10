//! Independent oracles for `ImageSlots` epoch-guarded LRU eviction, oversized image tiling,
//! and single-pass hopeless-fallback bail in `GpuSceneEncoder`.

use moose_morf::images::IMAGE_TEXTURE_SIDE;
use moose_morf::{Fallback, GpuSceneEncoder};
use morf::gpu::PrimitiveKind;
use morf::{Image, ImageFilter, ImageStyle, PaintCmd, Rect, ResolvedScene};

fn solid_rgba(w: u32, h: u32, seed: u8) -> Image {
    let mut data = vec![0u8; (w as usize) * (h as usize) * 4];
    for (i, px) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px[0] = seed.wrapping_add((i & 0xff) as u8);
        px[1] = seed.wrapping_mul(3).wrapping_add(((i >> 8) & 0xff) as u8);
        px[2] = 0x80;
        px[3] = 0xff;
    }
    Image::from_rgba(w, h, data).expect("rgba image")
}

fn scene_of(commands: Vec<PaintCmd>) -> ResolvedScene {
    ResolvedScene {
        groups: Vec::new(),
        keyed: Vec::new(),
        node_count: commands.len(),
        commands,
    }
}

#[test]
fn lru_eviction_handles_image_churn_beyond_atlas_capacity_with_zero_resets() {
    let mut enc = GpuSceneEncoder::new();
    let vp = [1200, 800];
    // 25 frames × 4 distinct 512×512 images = 100 distinct images (26.2M texels > 16.78M texels of 4096×4096 atlas).
    // Without LRU eviction this triggers full atlas resets + 2× encode passes; with LRU eviction resets == 0!
    let tile_side = (IMAGE_TEXTURE_SIDE / 8).max(256);
    for f in 0..25u32 {
        let mut cmds = Vec::with_capacity(4);
        for k in 0..4u32 {
            let img = solid_rgba(tile_side, tile_side, (f * 4 + k) as u8);
            cmds.push(PaintCmd::Image {
                rect: Rect {
                    x: (k * 260) as f32,
                    y: 10.0,
                    w: 256.0,
                    h: 256.0,
                },
                image: img,
                style: ImageStyle::default(),
            });
        }
        enc.encode(&scene_of(cmds), 1.0, vp, None);
        assert!(
            enc.is_complete(),
            "frame {f}: expected complete GPU encode, got {:?}",
            enc.fallback()
        );
        assert!(
            !enc.atlas_reset(),
            "frame {f}: LRU eviction must avoid full atlas resets"
        );
        assert_eq!(
            enc.images().reset_count(),
            0,
            "frame {f}: expected 0 atlas resets"
        );

        // Verify no two image primitives emitted in the same frame share overlapping atlas texel rects.
        let mut slots = Vec::new();
        for p in enc.prims() {
            if p.kind() == Some(PrimitiveKind::Image) {
                let b = enc.styles()[p.style_id as usize].border_linear;
                slots.push([b[0] as u32, b[1] as u32, b[2] as u32, b[3] as u32]);
            }
        }
        assert_eq!(slots.len(), 4, "frame {f}: all 4 images emitted");
        for i in 0..slots.len() {
            for j in i + 1..slots.len() {
                let (a, b) = (slots[i], slots[j]);
                let overlap = a[0] < b[0] + b[2]
                    && a[0] + a[2] > b[0]
                    && a[1] < b[1] + b[3]
                    && a[1] + a[3] > b[1];
                assert!(
                    !overlap,
                    "frame {f}: same-frame slots {a:?} and {b:?} overlapped in atlas"
                );
            }
        }
        enc.images_mut().sent();
    }
    assert!(
        enc.images().evictions() >= 30,
        "expected >= 30 LRU evictions, got {}",
        enc.images().evictions()
    );
    assert_eq!(
        enc.encode_passes(),
        25,
        "expected exactly 1 encode pass per frame"
    );
}

#[test]
fn oversized_images_tile_cleanly_on_gpu_and_hopeless_nine_slice_bails_in_one_pass() {
    let mut enc = GpuSceneEncoder::new();
    let vp = [800, 600];

    // Tall filmstrip (64 × 3072 > IMAGE_TEXTURE_SIDE) + wide banner (2600 × 96 > IMAGE_TEXTURE_SIDE).
    let tall = solid_rgba(64, IMAGE_TEXTURE_SIDE + 1024, 17);
    let wide = solid_rgba(IMAGE_TEXTURE_SIDE + 552, 96, 42);
    let cmds = vec![
        PaintCmd::Image {
            rect: Rect {
                x: 10.0,
                y: 10.0,
                w: 64.0,
                h: 500.0,
            },
            image: tall,
            style: ImageStyle {
                filter: ImageFilter::Linear,
                ..ImageStyle::default()
            },
        },
        PaintCmd::Image {
            rect: Rect {
                x: 90.0,
                y: 20.0,
                w: 680.0,
                h: 96.0,
            },
            image: wide,
            style: ImageStyle {
                filter: ImageFilter::Linear,
                radii: [10.0; 4],
                ..ImageStyle::default()
            },
        },
    ];
    enc.encode(&scene_of(cmds), 1.0, vp, None);
    assert!(
        enc.is_complete(),
        "oversized regular images must tile onto GPU, got {:?}",
        enc.fallback()
    );
    assert_eq!(
        enc.encode_passes(),
        1,
        "oversized tiling must succeed in a single encode pass"
    );
    let img_prims = enc
        .prims()
        .iter()
        .filter(|p| p.kind() == Some(PrimitiveKind::Image))
        .count();
    assert!(
        img_prims >= 4,
        "expected tiled sub-primitives for both oversized images, got {img_prims}"
    );
    enc.images_mut().sent();

    // Oversized nine-slice cannot be tiled -> must bail to Fallback::Images in ONE pass (never 2× retry).
    let passes_before = enc.encode_passes();
    let ns_img = solid_rgba(IMAGE_TEXTURE_SIDE + 64, 32, 9);
    let ns_cmd = vec![PaintCmd::Image {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            w: 300.0,
            h: 32.0,
        },
        image: ns_img,
        style: ImageStyle {
            nine_slice: Some([4.0; 4]),
            ..ImageStyle::default()
        },
    }];
    enc.encode(&scene_of(ns_cmd), 1.0, vp, None);
    assert_eq!(enc.fallback(), Some(Fallback::Images));
    assert_eq!(
        enc.encode_passes(),
        passes_before + 1,
        "hopeless unfit image must bail in 1 encode pass"
    );
}
