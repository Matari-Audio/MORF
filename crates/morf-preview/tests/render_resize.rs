//! What a resized `GpuRenderer` actually rasterises, on a real device.
//!
//! `#[ignore]` because it needs a GPU: CI has none, and a test that silently
//! passes on a software fallback would be worse than one that is skipped.
//!
//! ```text
//! cargo test -p morf-preview --test render_resize -- --ignored --nocapture
//! ```
//!
//! The claim under test is the one `host::Gpu::resize` is built on: a
//! renderer built small and resized paints the whole of the bigger target,
//! not just the corner its first offscreen frame covered.

use morf::prelude::*;
use morf::vello::effects::{Budget, GpuRenderer};
use morf::vello::kurbo::Affine;

const SMALL: u32 = 100;
const WIDE: u32 = 400;
const TALL: u32 = 300;

#[test]
#[ignore = "needs a GPU"]
fn a_resized_renderer_paints_its_whole_target() {
    let instance = morf_hal::Instance::new(
        morf_hal::InstanceDescriptor::new_without_display_handle_from_env(),
    );
    let adapter =
        pollster::block_on(instance.request_adapter(&morf_hal::RequestAdapterOptions::default()))
            .expect("adapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&morf_hal::DeviceDescriptor::default()))
            .expect("device");
    let format = morf_hal::TextureFormat::Rgba8Unorm;
    let mut renderer = pollster::block_on(GpuRenderer::new(
        &device,
        &queue,
        format,
        [SMALL, SMALL],
        Budget::default(),
    ))
    .expect("renderer");
    // What `Gpu::resize` does.
    renderer.resize([WIDE, TALL]).expect("resize");

    let root = block(f64::from(WIDE), f64::from(TALL)).fill(Fill::Color(Color::srgb(1., 1., 1.)));
    let spec = SceneSpec::new(root).offered(Size::new(f64::from(WIDE), f64::from(TALL)));
    let scene = resolve(&spec).expect("scene");
    let texture = device.create_texture(&morf_hal::TextureDescriptor {
        label: Some("resize target"),
        size: morf_hal::Extent3d {
            width: WIDE,
            height: TALL,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: morf_hal::TextureDimension::D2,
        format,
        usage: morf_hal::TextureUsages::RENDER_ATTACHMENT | morf_hal::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&morf_hal::TextureViewDescriptor::default());
    renderer
        .render(&scene, Affine::IDENTITY, &view)
        .expect("render");

    // One row is enough, but the copy still has to honour the 256-byte stride.
    let row = (WIDE * 4).next_multiple_of(256);
    let readback = device.create_buffer(&morf_hal::BufferDescriptor {
        label: Some("readback"),
        size: u64::from(row) * u64::from(TALL),
        usage: morf_hal::BufferUsages::COPY_DST | morf_hal::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&morf_hal::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        morf_hal::TexelCopyBufferInfo {
            buffer: &readback,
            layout: morf_hal::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    queue.submit([encoder.finish()]);
    readback
        .slice(..)
        .map_async(morf_hal::MapMode::Read, |r| r.expect("map"));
    device
        .poll(morf_hal::PollType::wait_indefinitely())
        .expect("poll");
    let mapped = readback.slice(..).get_mapped_range().expect("mapped");
    // Inside the wide target, far outside the small one.
    let at = ((TALL - 8) * row + (WIDE - 8) * 4) as usize;
    assert_eq!(
        mapped[at..at + 4],
        [255, 255, 255, 255],
        "a resized renderer must paint its whole target"
    );
}
