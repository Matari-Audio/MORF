//! Partial-damage GPU frames (tile scissors plus the encoder's damage cull) must draw exactly what a full
//! GPU frame of the same scene draws, while uploading only the commands the damage can show.
#![cfg(all(target_os = "linux", feature = "vulkan-ffi"))]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

use moose_morf::editor::GpuActiveBackend;
use moose_morf::{MorfEditor, ParentWindow, PresentConfig};
use morf::geometry::Point;
use morf::geometry::vector::{Cap, Draw, Paint, Path, StrokeStyle};
use morf::host::View;
use morf::prelude::{block, col, grid, row, stack};
use morf::raw::canvas_sized;
use morf::{Color, Ui};

#[derive(Default)]
struct Level {
    bits: AtomicU32,
    changed: AtomicBool,
}

struct Cards(Arc<Level>);
impl View for Cards {
    fn changed(&mut self) -> bool {
        self.0.changed.swap(false, Relaxed)
    }
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        let lvl = f32::from_bits(self.0.bits.load(Relaxed));
        grid(
            3,
            (0..6).map(|i| {
                let l = if i == 4 { lvl } else { 0.3 + 0.1 * i as f32 };
                let art = canvas_sized(|r| {
                    let mut arc = Path::new();
                    arc.arc(
                        Point {
                            x: r.x + 25.0,
                            y: r.y + 25.0,
                        },
                        18.0,
                        -2.35,
                        4.7,
                    );
                    let mut zig = Path::new();
                    zig.move_to(Point {
                        x: r.x + 2.0,
                        y: r.y + 70.0,
                    })
                    .line_to(Point {
                        x: r.x + 20.0,
                        y: r.y + 52.0,
                    })
                    .line_to(Point {
                        x: r.x + 45.0,
                        y: r.y + 68.0,
                    });
                    vec![
                        Draw::stroke(
                            arc,
                            Paint::Solid([0.3, 0.7, 1.0, 1.0]),
                            StrokeStyle {
                                width: 4.0,
                                cap: Cap::Round,
                                ..StrokeStyle::default()
                            },
                        ),
                        Draw::stroke(
                            zig,
                            Paint::Solid([0.9, 0.6, 0.2, 1.0]),
                            StrokeStyle {
                                width: 2.0,
                                ..StrokeStyle::default()
                            },
                        ),
                    ]
                })
                .size(50.0, 75.0);
                let meter = col([
                    block(6.0, 60.0 * (1.0 - l)),
                    block(6.0, 60.0 * l)
                        .fill(Color::oklch(0.8, 0.2, 145.0))
                        .radius(3.0),
                ]);
                stack([
                    block(80.0, 85.0)
                        .fill(Color::oklch(0.25, 0.02, 260.0))
                        .stroke(Color::oklch(0.6, 0.05, 260.0), 1.5)
                        .radius(8.0),
                    row([art, meter]).gap(4.0).pad(5.0),
                ])
            }),
        )
        .gap(8.0)
        .pad(10.0)
        .fill(Color::oklch(0.12, 0.01, 260.0))
    }
}

fn open(level: f32) -> (Box<MorfEditor<Cards>>, Arc<Level>) {
    let knob = Arc::new(Level::default());
    knob.bits.store(level.to_bits(), Relaxed);
    let mut ed = Box::new(
        MorfEditor::open(
            ParentWindow::Headless,
            290,
            210,
            1.5,
            "GpuDamage",
            Cards(knob.clone()),
        )
        .expect("open"),
    );
    ed.set_present_config(Some(PresentConfig::default()));
    (ed, knob)
}

#[test]
fn partial_damage_frames_match_a_full_gpu_frame_and_upload_less() {
    let (mut ed, knob) = open(0.2);
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: partial-damage GPU check skipped");
        return;
    }
    ed.tick(1.0 / 60.0).expect("first frame");
    let full = ed.last_gpu_receipt().expect("full frame receipt");
    let mut partial = None;
    for lvl in [0.9f32, 0.55] {
        knob.bits.store(lvl.to_bits(), Relaxed);
        knob.changed.store(true, Relaxed);
        ed.tick(1.0 / 60.0).expect("meter frame");
        partial = ed.last_gpu_receipt();
    }
    let partial = partial.expect("partial frame receipt");
    assert!(
        ed.gpu_encoder().is_complete()
            && partial.hardware_dispatched
            && partial.frame_index > full.frame_index
    );
    assert!(
        partial.uploaded_bytes < full.uploaded_bytes
            && partial.primitive_count < full.primitive_count,
        "a one-meter frame must encode and upload less than the full frame: {partial:?} vs {full:?}"
    );
    let got = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("incremental readback");

    let (mut reference, _) = open(0.55);
    reference.tick(1.0 / 60.0).expect("reference frame");
    let want = reference
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("reference readback");
    assert_eq!(got.len(), want.len());
    let w = ed.physical_size().0 as usize;
    let diff: Vec<_> = got
        .as_chunks::<4>()
        .0
        .iter()
        .zip(want.as_chunks::<4>().0)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .map(|(i, (a, b))| (i % w, i / w, [a[0], a[1], a[2]], [b[0], b[1], b[2]]))
        .collect();
    assert!(
        diff.is_empty(),
        "{} pixels differ from a full GPU frame, first: {:?}",
        diff.len(),
        &diff[..diff.len().min(5)]
    );
}

/// Resizes while earlier frames are still in flight (their target and present images are retired, not
/// drained) must still end on exactly the frame a fresh editor of the final size draws.
#[test]
fn resizes_with_frames_in_flight_end_on_the_fresh_frame() {
    let (mut ed, knob) = open(0.4);
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: in-flight resize check skipped");
        return;
    }
    ed.tick(1.0 / 60.0).expect("first frame");
    for (i, w) in [250u32, 290, 250, 290, 310, 270, 290]
        .into_iter()
        .enumerate()
    {
        ed.resize(w, 210, 1.5);
        knob.bits.store((0.2 + 0.075 * i as f32).to_bits(), Relaxed);
        knob.changed.store(true, Relaxed);
        ed.tick(1.0 / 60.0).expect("resized frame");
    }
    let got = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("readback");
    let (mut reference, _) = open(0.65);
    reference.tick(1.0 / 60.0).expect("reference frame");
    let want = reference
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("reference readback");
    assert_eq!(
        got.len(),
        want.len(),
        "final size differs from the fresh editor's"
    );
    let differ = got
        .as_chunks::<4>()
        .0
        .iter()
        .zip(want.as_chunks::<4>().0)
        .filter(|(a, b)| a != b)
        .count();
    assert_eq!(
        differ, 0,
        "{differ} pixels differ from a fresh editor of the final size"
    );
}

/// Content that stays put while the window resizes: a background and a stretched rounded, stroked strip that
/// only change size, fixed cards, and a meter that moves each frame.
struct Still(Arc<Level>);
impl View for Still {
    fn changed(&mut self) -> bool {
        self.0.changed.swap(false, Relaxed)
    }
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        let lvl = f32::from_bits(self.0.bits.load(Relaxed));
        let card = |i: usize| {
            stack([
                block(60.0, 70.0)
                    .fill(Color::oklch(0.25, 0.02, 260.0))
                    .stroke(Color::oklch(0.6, 0.05, 260.0), 1.5)
                    .radius(8.0),
                col([
                    block(6.0, 50.0 * (1.0 - if i == 1 { lvl } else { 0.4 })),
                    block(6.0, 50.0 * if i == 1 { lvl } else { 0.4 })
                        .fill(Color::oklch(0.8, 0.2, 145.0)),
                ])
                .pad(8.0),
            ])
        };
        col([
            row([block(20.0, 24.0)])
                .pad(4.0)
                .fill(Color::oklch(0.3, 0.03, 250.0))
                .stroke(Color::oklch(0.7, 0.08, 250.0), 1.5)
                .radius(10.0),
            row((0..6).map(card)).gap(8.0),
            row((6..12).map(card)).gap(8.0),
        ])
        .gap(10.0)
        .pad(10.0)
        .fill(Color::oklch(0.12, 0.01, 260.0))
    }
}

/// A resize keeps the GPU target's pixels: within the target's size (only its edge moves), past it (the next
/// frame copies the old picture into a bigger target) and far below it (a smaller target, copied too), each frame
/// redraws less than the whole viewport and ends on exactly what a fresh editor of that size draws.
#[test]
fn resizes_keep_the_target_and_draw_only_what_changed() {
    let open_still = |w: u32, h: u32, lvl: f32| {
        let level = Arc::new(Level::default());
        level.bits.store(lvl.to_bits(), Relaxed);
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                w,
                h,
                1.5,
                "GpuResize",
                Still(level.clone()),
            )
            .expect("open"),
        );
        ed.set_present_config(Some(PresentConfig::default()));
        (ed, level)
    };
    let (mut ed, level) = open_still(420, 260, 0.2);
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        eprintln!("no Vulkan 1.3 hardware adapter: target-keeping resize check skipped");
        return;
    }
    ed.tick(1.0 / 60.0).expect("first frame");
    // 630x390 px fits a 768x512 target; 900 px wide outgrows it; 630 again fits the 1024-wide one; 300 px
    // wide covers under a quarter of it, so the target is made smaller.
    for (i, (w, h)) in [(420u32, 260u32), (600, 260), (420, 300), (200, 300)]
        .into_iter()
        .enumerate()
    {
        ed.resize(w, h, 1.5);
        let lvl = 0.3 + 0.15 * i as f32;
        level.bits.store(lvl.to_bits(), Relaxed);
        level.changed.store(true, Relaxed);
        ed.tick(1.0 / 60.0).expect("resized frame");
        let frame = ed.last_gpu_receipt().expect("resized frame receipt");
        let area = u64::from(frame.viewport[0]) * u64::from(frame.viewport[1]);
        assert!(
            frame.hardware_dispatched && frame.damage_px > 0 && frame.damage_px < area,
            "{w}x{h}: a resize redrew everything: {frame:?}"
        );
        let got = ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("readback");
        let (mut reference, _) = open_still(w, h, lvl);
        reference.tick(1.0 / 60.0).expect("reference frame");
        let want = reference
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("reference readback");
        assert_eq!(
            got.len(),
            want.len(),
            "{w}x{h}: size differs from the fresh editor's"
        );
        let pw = ed.physical_size().0.max(1) as usize;
        let diff: Vec<_> = got
            .as_chunks::<4>()
            .0
            .iter()
            .zip(want.as_chunks::<4>().0)
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(j, _)| (j % pw, j / pw))
            .collect();
        assert!(
            diff.is_empty(),
            "{w}x{h}: {} pixels differ from a fresh editor, first {:?}",
            diff.len(),
            &diff[..diff.len().min(5)]
        );
    }
}

/// Proves that an L-shaped grow resize (right + bottom exposed strips) culls unchanged interior cards via
/// per-tile cull rects instead of inflating to a full-screen bbox, keeps the 256px-pooled target/post images
/// in place under `PresentConfig::default()`, and matches a fresh reference editor bit-for-bit on grow & shrink.
#[test]
fn l_shaped_resize_culls_interior_primitives_and_matches_fresh_oracle() {
    let open_still = |w: u32, h: u32| {
        let level = Arc::new(Level::default());
        level.bits.store(0.4f32.to_bits(), Relaxed);
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                w,
                h,
                1.0,
                "GpuLResize",
                Still(level),
            )
            .expect("open"),
        );
        ed.set_present_config(Some(PresentConfig::default()));
        ed
    };
    let mut ed = open_still(420, 260);
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        return;
    }
    ed.tick(1.0 / 60.0).expect("first frame");
    let full_prims = ed
        .last_gpu_receipt()
        .expect("first receipt")
        .primitive_count;
    assert!(
        full_prims >= 20,
        "expected >= 20 full-scene prims, got {full_prims}"
    );

    // Grow both axes (L-shaped exposed edge: right [420..500] + bottom [260..320]) within 512x512 size class.
    for (w, h, check_cull) in [(500u32, 320u32, true), (420, 260, true), (500, 320, true)] {
        ed.resize(w, h, 1.0);
        ed.tick(1.0 / 60.0).expect("resized frame");
        let r = ed.last_gpu_receipt().expect("resized receipt");
        assert!(r.hardware_dispatched);
        if check_cull {
            assert!(
                r.primitive_count < full_prims / 2,
                "{w}x{h}: L-shaped resize failed to cull interior prims ({} vs full {full_prims})",
                r.primitive_count
            );
        }
        let got = ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("readback");
        let mut fresh = open_still(w, h);
        fresh.tick(1.0 / 60.0).expect("fresh frame");
        let want = fresh
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("fresh readback");
        assert_eq!(
            got, want,
            "{w}x{h}: pooled/multi-rect resize diverged from fresh editor"
        );
    }
}

/// Regression for compute-target partial-damage repainting:
/// A `gpu_surface` drawn behind a moving overlay bar on the right produces non-empty partial
/// `dmg_rects` (bar tiles ONLY). When a `queue_image_dispatch` GPU compute op updates the
/// `gpu_surface` in VRAM without moving its ring origin (`[0, 0]`), the graphics pass MUST still
/// repaint the entire image — including every pixel to the LEFT of the bar — matching a fresh
/// full-frame render bit-for-bit.
#[test]
fn compute_target_image_repaints_left_of_moving_playhead_under_partial_damage() {
    use moose_morf::{
        ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeDispatch, ComputeOp,
        ComputePipelineDesc, ComputePipelineId, GpuComputeHandle,
    };
    use morf::geometry::{Image, ImageFilter, ImageFormat, ImageStyle, Rect};
    use morf::raw::canvas;

    const W: u32 = 320;
    const H: u32 = 160;
    const FILL_PIPE: ComputePipelineId = ComputePipelineId(1);
    const FILL_SPVASM: &str = r#"OpCapability Shader
%1 = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %2 "main" %gl_GlobalInvocationID
OpExecutionMode %2 LocalSize 16 16 1
OpDecorate %gl_GlobalInvocationID BuiltIn GlobalInvocationId
OpDecorate %_struct_4 Block
OpMemberDecorate %_struct_4 0 Offset 0
OpMemberDecorate %_struct_4 1 Offset 4
OpMemberDecorate %_struct_4 2 Offset 8
OpMemberDecorate %_struct_4 3 Offset 12
OpMemberDecorate %_struct_4 4 Offset 16
OpMemberDecorate %_struct_4 5 Offset 20
OpMemberDecorate %_struct_4 6 Offset 24
OpMemberDecorate %_struct_4 7 Offset 28
OpDecorate %5 NonReadable
OpDecorate %5 Binding 0
OpDecorate %5 DescriptorSet 0
OpDecorate %gl_WorkGroupSize BuiltIn WorkgroupSize
%void = OpTypeVoid
%8 = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3uint = OpTypeVector %uint 3
%_ptr_Input_v3uint = OpTypePointer Input %v3uint
%gl_GlobalInvocationID = OpVariable %_ptr_Input_v3uint Input
%uint_0 = OpConstant %uint 0
%_ptr_Input_uint = OpTypePointer Input %uint
%uint_1 = OpConstant %uint 1
%bool = OpTypeBool
%float = OpTypeFloat 32
%_struct_4 = OpTypeStruct %uint %uint %uint %uint %float %float %float %float
%_ptr_PushConstant__struct_4 = OpTypePointer PushConstant %_struct_4
%18 = OpVariable %_ptr_PushConstant__struct_4 PushConstant
%int = OpTypeInt 32 1
%int_2 = OpConstant %int 2
%_ptr_PushConstant_uint = OpTypePointer PushConstant %uint
%int_3 = OpConstant %int 3
%23 = OpTypeImage %float 2D 0 0 0 2 Rgba8
%_ptr_UniformConstant_23 = OpTypePointer UniformConstant %23
%5 = OpVariable %_ptr_UniformConstant_23 UniformConstant
%int_0 = OpConstant %int 0
%int_1 = OpConstant %int 1
%v2int = OpTypeVector %int 2
%int_4 = OpConstant %int 4
%_ptr_PushConstant_float = OpTypePointer PushConstant %float
%int_5 = OpConstant %int 5
%int_6 = OpConstant %int 6
%int_7 = OpConstant %int 7
%v4float = OpTypeVector %float 4
%uint_16 = OpConstant %uint 16
%gl_WorkGroupSize = OpConstantComposite %v3uint %uint_16 %uint_16 %uint_1
%2 = OpFunction %void None %8
%35 = OpLabel
OpSelectionMerge %36 None
OpSwitch %uint_0 %37
%37 = OpLabel
%38 = OpAccessChain %_ptr_Input_uint %gl_GlobalInvocationID %uint_0
%39 = OpLoad %uint %38
%40 = OpAccessChain %_ptr_Input_uint %gl_GlobalInvocationID %uint_1
%41 = OpLoad %uint %40
%42 = OpAccessChain %_ptr_PushConstant_uint %18 %int_2
%43 = OpLoad %uint %42
%44 = OpUGreaterThanEqual %bool %39 %43
%45 = OpLogicalNot %bool %44
OpSelectionMerge %46 None
OpBranchConditional %45 %47 %46
%47 = OpLabel
%48 = OpAccessChain %_ptr_PushConstant_uint %18 %int_3
%49 = OpLoad %uint %48
%50 = OpUGreaterThanEqual %bool %41 %49
OpBranch %46
%46 = OpLabel
%51 = OpPhi %bool %44 %37 %50 %47
OpSelectionMerge %52 None
OpBranchConditional %51 %53 %52
%53 = OpLabel
OpBranch %36
%52 = OpLabel
%54 = OpLoad %23 %5
%55 = OpAccessChain %_ptr_PushConstant_uint %18 %int_0
%56 = OpLoad %uint %55
%57 = OpIAdd %uint %56 %39
%58 = OpBitcast %int %57
%59 = OpAccessChain %_ptr_PushConstant_uint %18 %int_1
%60 = OpLoad %uint %59
%61 = OpIAdd %uint %60 %41
%62 = OpBitcast %int %61
%63 = OpCompositeConstruct %v2int %58 %62
%64 = OpAccessChain %_ptr_PushConstant_float %18 %int_4
%65 = OpLoad %float %64
%66 = OpAccessChain %_ptr_PushConstant_float %18 %int_5
%67 = OpLoad %float %66
%68 = OpAccessChain %_ptr_PushConstant_float %18 %int_6
%69 = OpLoad %float %68
%70 = OpAccessChain %_ptr_PushConstant_float %18 %int_7
%71 = OpLoad %float %70
%72 = OpCompositeConstruct %v4float %65 %67 %69 %71
OpImageWrite %54 %63 %72
OpBranch %36
%36 = OpLabel
OpReturn
OpFunctionEnd
"#;

    fn register_fill_pipeline(compute: &GpuComputeHandle) {
        let words = morf_hal_native::assemble_spirv(FILL_SPVASM).expect("assemble fill shader");
        compute.queue_compute_op(ComputeOp::RegisterPipeline(
            ComputePipelineDesc::from_spirv_words(
                FILL_PIPE,
                &words,
                "main",
                32,
                vec![ComputeBindingDesc {
                    binding: 0,
                    kind: ComputeBindingKind::StorageImage,
                }],
            ),
        ));
    }

    fn queue_fill(compute: &GpuComputeHandle, image: &Image, rgba: [f32; 4]) {
        compute.queue_image_dispatch(image.texels().id(), [W, H], move |slot| {
            let mut push = Vec::with_capacity(32);
            push.extend_from_slice(&slot.origin[0].to_le_bytes());
            push.extend_from_slice(&slot.origin[1].to_le_bytes());
            push.extend_from_slice(&slot.size[0].to_le_bytes());
            push.extend_from_slice(&slot.size[1].to_le_bytes());
            for c in rgba {
                push.extend_from_slice(&c.to_le_bytes());
            }
            Ok(ComputeDispatch {
                pipeline: FILL_PIPE,
                workgroups: [slot.size[0].div_ceil(16), slot.size[1].div_ceil(16), 1],
                push_constants: push,
                bindings: vec![ComputeBinding::StorageImage {
                    binding: 0,
                    atlas: slot.atlas,
                }],
            })
        });
    }

    struct ComputeSurfaceWithBar {
        image: Image,
        bar_x: f32,
        dirty: bool,
    }

    impl View for ComputeSurfaceWithBar {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let bx = self.bar_x;
            let mut bar_path = Path::new();
            bar_path
                .move_to(Point { x: bx, y: 0.0 })
                .line_to(Point { x: bx, y: H as f32 });
            let draws = vec![
                Draw::image_styled(
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: W as f32,
                        h: H as f32,
                    },
                    self.image.clone(),
                    ImageStyle::default().with_filter(ImageFilter::Linear),
                ),
                Draw::stroke(
                    bar_path,
                    Paint::Solid([1.0, 1.0, 1.0, 1.0]),
                    StrokeStyle {
                        width: 2.0,
                        ..StrokeStyle::default()
                    },
                ),
            ];
            canvas(draws).size(W as f32, H as f32)
        }
    }

    let open_scene = |bar_x: f32| -> (
        Box<MorfEditor<ComputeSurfaceWithBar>>,
        Image,
        GpuComputeHandle,
    ) {
        let image = Image::gpu_surface(W, H, ImageFormat::Rgba8);
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                W,
                H,
                1.0,
                "ComputeDamage",
                ComputeSurfaceWithBar {
                    image: image.clone(),
                    bar_x,
                    dirty: true,
                },
            )
            .expect("open"),
        );
        ed.set_present_config(Some(PresentConfig::default()));
        let compute = ed.compute_handle();
        (ed, image, compute)
    };

    let (mut ed, image, compute) = open_scene(240.0);
    if !ed.supports_compute() {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan compute"
        );
        return;
    }
    register_fill_pipeline(&compute);

    // Frame 1: fill compute surface with red + bar at x=240.
    queue_fill(&compute, &image, [0.9, 0.2, 0.1, 1.0]);
    ed.tick(1.0 / 60.0).expect("frame 1");

    // Frame 2: move bar 20 px right (240 -> 260, producing non-empty partial dmg_rects strictly on the right!)
    // while GPU compute overwrites the SAME gpu_surface with blue without moving ring origin!
    ed.driver_mut().view_mut().bar_x = 260.0;
    ed.driver_mut().view_mut().dirty = true;
    queue_fill(&compute, &image, [0.1, 0.4, 0.95, 1.0]);
    ed.tick(1.0 / 60.0).expect("frame 2");
    assert_eq!(compute.failure_count(), 0);
    let got = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("readback");

    // Reference: fresh full-frame render of the exact Frame 2 state (blue + bar at 260).
    let (mut fresh, fresh_img, fresh_compute) = open_scene(260.0);
    register_fill_pipeline(&fresh_compute);
    queue_fill(&fresh_compute, &fresh_img, [0.1, 0.4, 0.95, 1.0]);
    fresh.tick(1.0 / 60.0).expect("fresh frame");
    let want = fresh
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("fresh readback");

    let left_diffs: Vec<_> = (0..H as usize)
        .flat_map(|y| (0..180usize).map(move |x| (x, y)))
        .filter(|&(x, y)| {
            let i = (y * W as usize + x) * 4;
            got[i..i + 4] != want[i..i + 4]
        })
        .collect();
    assert!(
        left_diffs.is_empty(),
        "stale older compute image left of overlay bar! {} pixels differ in x=0..180, first={:?}",
        left_diffs.len(),
        &left_diffs[..left_diffs.len().min(5)]
    );
    assert_eq!(
        got, want,
        "full frame must match fresh reference bit-for-bit"
    );

    // Frame 3: also verify `Image::mark_gpu_dirty()` invalidates tile damage across the full
    // image rect even when overlay bar moves ONLY on the right (and even with NO compute op queued).
    image.mark_gpu_dirty();
    ed.driver_mut().view_mut().bar_x = 280.0;
    ed.driver_mut().view_mut().dirty = true;
    ed.tick(1.0 / 60.0).expect("frame 3");
    let receipt = ed.last_gpu_receipt().expect("frame 3 receipt");
    assert!(
        receipt.damage_px >= u64::from(W) * u64::from(H),
        "Image::mark_gpu_dirty() must dirty all tiles intersecting the image (got damage_px={})",
        receipt.damage_px
    );
}

/// Regression for floating/docked window close when toggling `backdrop_blur` (or `opacity` layer)
/// ON and OFF under partial tile damage: switching between direct LDR and RGBA16F targets must
/// promote/retry cleanly as `FrameDamage::Full` with zero `submit_failed`, zero `not_dispatched`,
/// and bit-exact pixel parity against a fresh full-frame reference on both transitions.
#[test]
fn backdrop_blur_toggle_under_partial_damage_never_falls_back() {
    struct BlurToggle {
        blur_on: bool,
        layer_on: bool,
        pulse: f32,
        dirty: bool,
    }
    impl View for BlurToggle {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let bar_h = 30.0 + 40.0 * self.pulse;
            let bg = col([row([
                block(90.0, 90.0)
                    .fill(Color::oklch(0.32, 0.08, 220.0))
                    .radius(8.0),
                block(90.0, 90.0)
                    .fill(Color::oklch(0.42, 0.12, 40.0))
                    .radius(8.0),
                block(20.0, bar_h)
                    .fill(Color::oklch(0.75, 0.16, 145.0))
                    .radius(4.0),
            ])
            .gap(12.0)])
            .pad(16.0)
            .full()
            .fill(Color::oklch(0.14, 0.01, 260.0));
            let mut layers = vec![bg];
            if self.blur_on {
                layers.push(
                    block(110.0, 140.0)
                        .fill(Color::oklcha(0.20, 0.02, 260.0, 0.72))
                        .backdrop_blur(12.0)
                        .radius(8.0),
                );
            } else if self.layer_on {
                layers.push(
                    block(110.0, 140.0)
                        .fill(Color::oklch(0.22, 0.02, 260.0))
                        .opacity(0.65)
                        .radius(8.0),
                );
            }
            stack(layers).full()
        }
    }

    let open_view = |blur_on: bool, layer_on: bool, pulse: f32| {
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                320,
                180,
                1.0,
                "GpuBlurToggle",
                BlurToggle {
                    blur_on,
                    layer_on,
                    pulse,
                    dirty: true,
                },
            )
            .expect("open"),
        );
        ed.set_present_config(Some(PresentConfig::default()));
        ed
    };

    let mut ed = open_view(false, false, 0.2);
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        return;
    }

    // Frame 1: opaque direct LDR baseline (no effects).
    ed.tick(1.0 / 60.0).expect("baseline frame");
    assert_eq!(ed.fallback_counts().submit_failed, 0);
    assert_eq!(ed.fallback_counts().not_dispatched, 0);

    // Partial damage with backdrop_blur toggled ON (LDR -> RGBA16F transition).
    ed.driver_mut().view_mut().blur_on = true;
    ed.driver_mut().view_mut().pulse = 0.5;
    ed.driver_mut().view_mut().dirty = true;
    ed.tick(1.0 / 60.0).expect("blur ON frame");
    assert_eq!(
        ed.fallback_counts().submit_failed,
        0,
        "blur ON must not fail submit"
    );
    assert_eq!(
        ed.fallback_counts().not_dispatched,
        0,
        "blur ON must dispatch on GPU"
    );
    let got_on = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("readback ON");
    let mut ref_on = open_view(true, false, 0.5);
    ref_on.tick(1.0 / 60.0).expect("ref ON");
    let want_on = ref_on
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("ref readback ON");
    assert_eq!(
        got_on, want_on,
        "blur ON frame diverged from fresh reference"
    );

    // Partial damage with backdrop_blur toggled OFF, followed by enough partial-damage ticks
    // (> HDR_HOLD = 30) to cross Vulkan's HDR hold window and switch back RGBA16F -> direct LDR.
    ed.driver_mut().view_mut().blur_on = false;
    for step in 0..35u32 {
        ed.driver_mut().view_mut().pulse = 0.2 + 0.02 * (step as f32);
        ed.driver_mut().view_mut().dirty = true;
        let enc_before = ed.gpu_scene_encode_count();
        ed.tick(1.0 / 60.0).expect("blur OFF partial frame");
        assert!(
            ed.gpu_scene_encode_count() - enc_before <= 1,
            "step {step}: blur OFF + HDR_HOLD transition must execute <= 1 scene encode"
        );
        assert_eq!(
            ed.fallback_counts().submit_failed,
            0,
            "step {step}: blur OFF must not fail submit"
        );
        assert_eq!(
            ed.fallback_counts().not_dispatched,
            0,
            "step {step}: blur OFF must dispatch on GPU"
        );
    }
    assert!(
        ed.gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .direct(),
        "expected Vulkan to return to direct LDR target after HDR_HOLD frames without effects"
    );
    let final_pulse = 0.2 + 0.02 * 34.0;
    let got_off = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("readback OFF");
    let mut ref_off = open_view(false, false, final_pulse);
    ref_off.tick(1.0 / 60.0).expect("ref OFF");
    let want_off = ref_off
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("ref readback OFF");
    assert_eq!(
        got_off, want_off,
        "blur OFF frame diverged from fresh reference"
    );

    // Toggle PushLayer (.opacity) ON -> OFF -> back to LDR as well.
    ed.driver_mut().view_mut().layer_on = true;
    ed.driver_mut().view_mut().pulse = 0.4;
    ed.driver_mut().view_mut().dirty = true;
    ed.tick(1.0 / 60.0).expect("layer ON frame");
    ed.driver_mut().view_mut().layer_on = false;
    for step in 0..35u32 {
        ed.driver_mut().view_mut().pulse = 0.25 + 0.015 * (step as f32);
        ed.driver_mut().view_mut().dirty = true;
        let enc_before = ed.gpu_scene_encode_count();
        ed.tick(1.0 / 60.0).expect("layer OFF partial frame");
        assert!(
            ed.gpu_scene_encode_count() - enc_before <= 1,
            "step {step}: PushLayer OFF + HDR_HOLD transition must execute <= 1 scene encode"
        );
    }
    assert!(
        ed.gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .direct(),
        "expected Vulkan to return to direct LDR target after PushLayer OFF + HDR_HOLD"
    );
    let fb = ed.fallback_counts();
    assert_eq!(fb.submit_failed, 0, "fallbacks={fb:?}");
    assert_eq!(fb.not_dispatched, 0, "fallbacks={fb:?}");
    assert!(fb.encode.iter().all(|&n| n == 0), "fallbacks={fb:?}");
}

#[test]
fn single_damage_plan_max_one_encode_across_partial_compute_resize_expose_and_reveal() {
    use moose_morf::{
        ComputeBinding, ComputeBindingDesc, ComputeBindingKind, ComputeDispatch, ComputeOp,
        ComputePipelineDesc, ComputePipelineId, GpuComputeHandle,
    };
    use morf::geometry::{Image, ImageFilter, ImageFormat, ImageStyle, Rect};
    use morf::raw::canvas;
    use std::time::{Duration, Instant};

    const W: u32 = 192;
    const H: u32 = 128;
    const FILL_PIPE: ComputePipelineId = ComputePipelineId(902);
    const FILL_SPVASM: &str = r#"OpCapability Shader
%1 = OpExtInstImport "GLSL.std.450"
OpMemoryModel Logical GLSL450
OpEntryPoint GLCompute %2 "main" %gl_GlobalInvocationID
OpExecutionMode %2 LocalSize 16 16 1
OpDecorate %gl_GlobalInvocationID BuiltIn GlobalInvocationId
OpDecorate %_struct_4 Block
OpMemberDecorate %_struct_4 0 Offset 0
OpMemberDecorate %_struct_4 1 Offset 4
OpMemberDecorate %_struct_4 2 Offset 8
OpMemberDecorate %_struct_4 3 Offset 12
OpMemberDecorate %_struct_4 4 Offset 16
OpMemberDecorate %_struct_4 5 Offset 20
OpMemberDecorate %_struct_4 6 Offset 24
OpMemberDecorate %_struct_4 7 Offset 28
OpDecorate %5 NonReadable
OpDecorate %5 Binding 0
OpDecorate %5 DescriptorSet 0
OpDecorate %gl_WorkGroupSize BuiltIn WorkgroupSize
%void = OpTypeVoid
%8 = OpTypeFunction %void
%uint = OpTypeInt 32 0
%v3uint = OpTypeVector %uint 3
%_ptr_Input_v3uint = OpTypePointer Input %v3uint
%gl_GlobalInvocationID = OpVariable %_ptr_Input_v3uint Input
%uint_0 = OpConstant %uint 0
%_ptr_Input_uint = OpTypePointer Input %uint
%uint_1 = OpConstant %uint 1
%bool = OpTypeBool
%float = OpTypeFloat 32
%_struct_4 = OpTypeStruct %uint %uint %uint %uint %float %float %float %float
%_ptr_PushConstant__struct_4 = OpTypePointer PushConstant %_struct_4
%18 = OpVariable %_ptr_PushConstant__struct_4 PushConstant
%int = OpTypeInt 32 1
%int_2 = OpConstant %int 2
%_ptr_PushConstant_uint = OpTypePointer PushConstant %uint
%int_3 = OpConstant %int 3
%23 = OpTypeImage %float 2D 0 0 0 2 Rgba8
%_ptr_UniformConstant_23 = OpTypePointer UniformConstant %23
%5 = OpVariable %_ptr_UniformConstant_23 UniformConstant
%int_0 = OpConstant %int 0
%int_1 = OpConstant %int 1
%v2int = OpTypeVector %int 2
%int_4 = OpConstant %int 4
%_ptr_PushConstant_float = OpTypePointer PushConstant %float
%int_5 = OpConstant %int 5
%int_6 = OpConstant %int 6
%int_7 = OpConstant %int 7
%v4float = OpTypeVector %float 4
%uint_16 = OpConstant %uint 16
%gl_WorkGroupSize = OpConstantComposite %v3uint %uint_16 %uint_16 %uint_1
%2 = OpFunction %void None %8
%35 = OpLabel
OpSelectionMerge %36 None
OpSwitch %uint_0 %37
%37 = OpLabel
%38 = OpAccessChain %_ptr_Input_uint %gl_GlobalInvocationID %uint_0
%39 = OpLoad %uint %38
%40 = OpAccessChain %_ptr_Input_uint %gl_GlobalInvocationID %uint_1
%41 = OpLoad %uint %40
%42 = OpAccessChain %_ptr_PushConstant_uint %18 %int_2
%43 = OpLoad %uint %42
%44 = OpUGreaterThanEqual %bool %39 %43
%45 = OpLogicalNot %bool %44
OpSelectionMerge %46 None
OpBranchConditional %45 %47 %46
%47 = OpLabel
%48 = OpAccessChain %_ptr_PushConstant_uint %18 %int_3
%49 = OpLoad %uint %48
%50 = OpUGreaterThanEqual %bool %41 %49
OpBranch %46
%46 = OpLabel
%51 = OpPhi %bool %44 %37 %50 %47
OpSelectionMerge %52 None
OpBranchConditional %51 %53 %52
%53 = OpLabel
OpBranch %36
%52 = OpLabel
%54 = OpLoad %23 %5
%55 = OpAccessChain %_ptr_PushConstant_uint %18 %int_0
%56 = OpLoad %uint %55
%57 = OpIAdd %uint %56 %39
%58 = OpBitcast %int %57
%59 = OpAccessChain %_ptr_PushConstant_uint %18 %int_1
%60 = OpLoad %uint %59
%61 = OpIAdd %uint %60 %41
%62 = OpBitcast %int %61
%63 = OpCompositeConstruct %v2int %58 %62
%64 = OpAccessChain %_ptr_PushConstant_float %18 %int_4
%65 = OpLoad %float %64
%66 = OpAccessChain %_ptr_PushConstant_float %18 %int_5
%67 = OpLoad %float %66
%68 = OpAccessChain %_ptr_PushConstant_float %18 %int_6
%69 = OpLoad %float %68
%70 = OpAccessChain %_ptr_PushConstant_float %18 %int_7
%71 = OpLoad %float %70
%72 = OpCompositeConstruct %v4float %65 %67 %69 %71
OpImageWrite %54 %63 %72
OpBranch %36
%36 = OpLabel
OpReturn
OpFunctionEnd
"#;

    struct MixedView {
        image: Image,
        pulse: f32,
        blur_on: bool,
        dirty: bool,
    }
    impl View for MixedView {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let mut layers = vec![col([row([
                block(48.0, 48.0).fill(Color::oklch(0.3 + self.pulse * 0.3, 0.14, 210.0)),
                canvas(vec![Draw::image_styled(
                    Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 64.0,
                        h: 48.0,
                    },
                    self.image.clone(),
                    ImageStyle::default().with_filter(ImageFilter::Linear),
                )])
                .size(64.0, 48.0),
                block(48.0, 48.0).fill(Color::oklch(0.6 - self.pulse * 0.2, 0.14, 30.0)),
            ])
            .gap(8.0)
            .pad(8.0)])];
            if self.blur_on {
                layers.push(
                    block(170.0, 32.0)
                        .fill(Color::oklcha(0.25, 0.04, 250.0, 0.5))
                        .backdrop_blur(4.0),
                );
            }
            stack(layers)
                .w(W as f32)
                .h(H as f32)
                .fill(Color::oklch(0.12, 0.01, 260.0))
        }
    }

    let image = Image::gpu_surface(64, 48, ImageFormat::Rgba8);
    let mut ed = Box::new(
        MorfEditor::open(
            ParentWindow::Headless,
            W,
            H,
            1.0,
            "SingleDamagePlanVk",
            MixedView {
                image: image.clone(),
                pulse: 0.1,
                blur_on: false,
                dirty: true,
            },
        )
        .expect("open"),
    );
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but backend is {:?}",
            ed.gpu_backend()
        );
        return;
    }
    ed.set_present_config(Some(PresentConfig::default()));
    let compute: GpuComputeHandle = ed.compute_handle();
    let words = morf_hal_native::assemble_spirv(FILL_SPVASM).expect("assemble fill");
    compute.queue_compute_op(ComputeOp::RegisterPipeline(
        ComputePipelineDesc::from_spirv_words(
            FILL_PIPE,
            &words,
            "main",
            32,
            vec![ComputeBindingDesc {
                binding: 0,
                kind: ComputeBindingKind::StorageImage,
            }],
        ),
    ));

    let queue_subrect = |compute: &GpuComputeHandle, img: &Image, rgba: [f32; 4]| {
        compute.queue_image_dispatch_dirty(
            img.texels().id(),
            [64, 48],
            Some([8, 8, 24, 16]),
            move |slot| {
                let mut push = Vec::with_capacity(32);
                push.extend_from_slice(&slot.origin[0].to_le_bytes());
                push.extend_from_slice(&slot.origin[1].to_le_bytes());
                push.extend_from_slice(&slot.size[0].to_le_bytes());
                push.extend_from_slice(&slot.size[1].to_le_bytes());
                for c in rgba {
                    push.extend_from_slice(&c.to_le_bytes());
                }
                Ok(ComputeDispatch {
                    pipeline: FILL_PIPE,
                    workgroups: [slot.size[0].div_ceil(16), slot.size[1].div_ceil(16), 1],
                    push_constants: push,
                    bindings: vec![ComputeBinding::StorageImage {
                        binding: 0,
                        atlas: slot.atlas,
                    }],
                })
            },
        );
    };

    let check_tick = |ed: &mut MorfEditor<MixedView>, label: &str| {
        let before = ed.gpu_scene_encode_count();
        assert!(ed.tick(1.0 / 60.0).expect(label), "{label}: expected draw");
        let delta = ed.gpu_scene_encode_count() - before;
        assert!(
            delta <= 1,
            "{label}: expected <= 1 scene encode per frame, got {delta}"
        );
    };

    // 1. Initial full frame with compute slot allocation.
    queue_subrect(&compute, &image, [0.2, 0.8, 0.4, 1.0]);
    check_tick(&mut ed, "initial frame + compute");

    // 2. Partial UI update only.
    ed.driver_mut().view_mut().pulse = 0.5;
    ed.driver_mut().view_mut().dirty = true;
    check_tick(&mut ed, "partial UI update");

    // 3. Compute dirty subrect update with partial UI update.
    queue_subrect(&compute, &image, [0.9, 0.3, 0.2, 1.0]);
    ed.driver_mut().view_mut().pulse = 0.8;
    ed.driver_mut().view_mut().dirty = true;
    check_tick(&mut ed, "compute dirty subrect + partial UI");

    // 4. BackdropBlur ON -> multi-tile partial over blur -> BackdropBlur OFF.
    ed.driver_mut().view_mut().blur_on = true;
    ed.driver_mut().view_mut().dirty = true;
    check_tick(&mut ed, "backdrop blur ON");

    ed.driver_mut().view_mut().pulse = 0.2;
    ed.driver_mut().view_mut().dirty = true;
    check_tick(&mut ed, "multi-tile partial over backdrop blur");

    ed.driver_mut().view_mut().blur_on = false;
    ed.driver_mut().view_mut().dirty = true;
    check_tick(&mut ed, "backdrop blur OFF");

    // 5. Resize.
    ed.resize(W + 32, H + 16, 1.0);
    check_tick(&mut ed, "resize");

    // 6. Hide -> reveal -> redraw.
    ed.set_visible(false);
    ed.set_visible(true);
    ed.driver_mut().mark_dirty();
    check_tick(&mut ed, "reveal redraw");

    // 7. Strict 0-Hz idle preserved after settle.
    assert!(
        !ed.wants_frame(),
        "settled Vulkan editor must not want frames"
    );
    assert!(
        !ed.redraw_owed(),
        "settled Vulkan editor must not owe redraws"
    );
    assert!(
        ed.autonomous_wake_delay(Instant::now(), Duration::from_millis(16))
            .is_none(),
        "settled Vulkan editor must sleep at 0 Hz"
    );
    let settled_encodes = ed.gpu_scene_encode_count();
    for _ in 0..4 {
        assert!(!ed.tick(1.0 / 60.0).expect("idle tick"));
    }
    assert_eq!(ed.gpu_scene_encode_count(), settled_encodes);

    let fb = ed.fallback_counts();
    assert_eq!(fb.submit_failed, 0, "fallbacks={fb:?}");
    assert_eq!(fb.not_dispatched, 0, "fallbacks={fb:?}");
    assert!(fb.encode.iter().all(|&n| n == 0), "fallbacks={fb:?}");
}

#[test]
fn offscreen_and_visible_shaders_preserve_partial_damage_and_pixel_parity() {
    use morf::{ShaderDesc, ShaderFill, ShaderInput};

    const W: u32 = 192;
    const H: u32 = 128;
    const FRAG_SPVASM: &str = "\
OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main \"main\" %out_color
OpExecutionMode %main OriginUpperLeft
OpDecorate %out_color Location 0
%void = OpTypeVoid
%fn = OpTypeFunction %void
%f32 = OpTypeFloat 32
%v4 = OpTypeVector %f32 4
%ptr_out = OpTypePointer Output %v4
%out_color = OpVariable %ptr_out Output
%c_r = OpConstant %f32 0.75
%c_g = OpConstant %f32 0.30
%c_b = OpConstant %f32 0.55
%c_a = OpConstant %f32 1.0
%color = OpConstantComposite %v4 %c_r %c_g %c_b %c_a
%main = OpFunction %void None %fn
%entry = OpLabel
OpStore %out_color %color
OpReturn
OpFunctionEnd
";
    fn cpu_fill(_: &ShaderInput<'_>, _: &[f32]) -> [f32; 4] {
        [0.75, 0.30, 0.55, 1.0]
    }
    let spv: &'static [u32] = Box::leak(
        morf_hal_native::assemble_spirv(FRAG_SPVASM)
            .expect("assemble fragment SPIR-V")
            .into_boxed_slice(),
    );
    let fill: &'static ShaderFill<()> = Box::leak(Box::new(ShaderFill::new(ShaderDesc {
        name: "gpu_damage_test_shader",
        id: 0x0000_0000_DA4A_5EAD,
        spirv: spv,
        msl: "",
        hlsl: "",
        cpu: cpu_fill,
        params: &[],
        reads_time: false,
        reads_pointer: false,
        extended: false,
        source_path: None,
    })));

    struct ShaderBesidePulse {
        fill: &'static ShaderFill<()>,
        shader_gap: f32,
        pulse: f32,
        dirty: bool,
    }
    impl View for ShaderBesidePulse {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            row([
                block(40.0, 40.0).fill(Color::oklch(0.3 + self.pulse * 0.3, 0.14, 210.0)),
                block(self.shader_gap, 1.0),
                block(48.0, 48.0).shader(self.fill, ()),
            ])
            .pad(8.0)
            .w(W as f32)
            .h(H as f32)
            .fill(Color::oklch(0.12, 0.01, 260.0))
        }
    }

    let open = |shader_gap: f32, pulse: f32| -> Option<Box<MorfEditor<ShaderBesidePulse>>> {
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                W,
                H,
                1.0,
                "ShaderPartialDamage",
                ShaderBesidePulse {
                    fill,
                    shader_gap,
                    pulse,
                    dirty: true,
                },
            )
            .expect("open"),
        );
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but backend is {:?}",
                ed.gpu_backend()
            );
            return None;
        }
        ed.set_present_config(Some(PresentConfig::default()));
        Some(ed)
    };

    // Part A (B1): Offscreen shader (x > W) beside an onscreen pulsing block must stay partial after frame 1.
    // anti-slop:allow-silent-return GPU integration test skips only when MORF_REQUIRE_GPU is unset and no Vulkan adapter exists.
    let Some(mut offscreen_ed) = open(W as f32 + 32.0, 0.1) else {
        return;
    };
    assert!(offscreen_ed.tick(1.0 / 60.0).expect("offscreen frame 1"));
    for step in 1..=3u32 {
        offscreen_ed.driver_mut().view_mut().pulse = 0.2 + 0.15 * (step as f32);
        offscreen_ed.driver_mut().view_mut().dirty = true;
        let enc_before = offscreen_ed.gpu_scene_encode_count();
        assert!(offscreen_ed.tick(1.0 / 60.0).expect("offscreen partial"));
        assert!(
            offscreen_ed.gpu_scene_encode_count() - enc_before <= 1,
            "step {step}: offscreen shader partial update must execute <= 1 scene encode"
        );
        let receipt = offscreen_ed.last_gpu_receipt().expect("receipt");
        assert!(
            receipt.damage_px < u64::from(W * H),
            "step {step}: offscreen shader must NOT pin partial frames to full damage (got {} vs {})",
            receipt.damage_px,
            W * H
        );
    }

    // Part B (B1): Visible shader beside an onscreen pulsing block stays partial and matches a
    // fresh full-frame reference bit-for-bit.
    let mut visible_ed = open(64.0, 0.1).expect("vulkan visible");
    assert!(visible_ed.tick(1.0 / 60.0).expect("visible frame 1"));
    visible_ed.driver_mut().view_mut().pulse = 0.75;
    visible_ed.driver_mut().view_mut().dirty = true;
    let enc_before = visible_ed.gpu_scene_encode_count();
    assert!(visible_ed.tick(1.0 / 60.0).expect("visible partial"));
    assert!(
        visible_ed.gpu_scene_encode_count() - enc_before <= 1,
        "visible shader partial update must execute <= 1 scene encode"
    );
    let vis_receipt = visible_ed.last_gpu_receipt().expect("visible receipt");
    assert!(
        vis_receipt.damage_px < u64::from(W * H),
        "visible shader beside disjoint pulsing block must keep partial damage (got {} vs {})",
        vis_receipt.damage_px,
        W * H
    );
    let got = visible_ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("read visible partial");
    let mut ref_ed = open(64.0, 0.75).expect("vulkan ref");
    assert!(ref_ed.tick(1.0 / 60.0).expect("ref full"));
    let want = ref_ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("read visible ref");
    assert_eq!(
        got, want,
        "partial update beside visible shader diverged from fresh full-frame reference"
    );
}

#[test]
fn columns_and_graph_fill_hdr_transition_under_partial_damage_uses_single_encode() {
    use morf::geometry::Rect;
    use morf::raw::canvas;

    const W: u32 = 192;
    const H: u32 = 128;

    #[derive(Clone, Copy)]
    enum Mode {
        Columns,
        GraphFill,
    }
    struct DataDrawView {
        mode: Mode,
        peak_color: [f32; 4],
        dirty: bool,
    }
    impl View for DataDrawView {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            let draw = match self.mode {
                Mode::Columns => Draw::Columns {
                    rect: Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 64.0,
                        h: 48.0,
                    },
                    spans: vec![[8.0, 40.0, 16.0, 32.0]; 16],
                    peak: self.peak_color,
                    rms: [0.2, 0.2, 0.2, 1.0],
                },
                Mode::GraphFill => Draw::GraphFill {
                    rect: Rect {
                        x: 0.0,
                        y: 0.0,
                        w: 64.0,
                        h: 48.0,
                    },
                    values: vec![12.0, 18.0, 10.0, 20.0, 14.0, 22.0, 12.0, 16.0],
                    baseline: 40.0,
                    fill_pos: self.peak_color,
                    fill_neg: [0.1, 0.1, 0.2, 1.0],
                },
            };
            row([
                canvas(vec![draw]).size(64.0, 48.0),
                block(64.0, 48.0).fill(Color::oklch(0.2, 0.02, 240.0)),
            ])
            .gap(8.0)
            .pad(8.0)
            .w(W as f32)
            .h(H as f32)
            .fill(Color::oklch(0.1, 0.01, 260.0))
        }
    }

    let cfg = PresentConfig {
        bloom_intensity: 0.35,
        bloom_threshold: 0.8,
        direct: true,
        ..PresentConfig::default()
    };
    for (label, mode) in [("Columns", Mode::Columns), ("GraphFill", Mode::GraphFill)] {
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                W,
                H,
                1.0,
                "DataDrawHdrTransition",
                DataDrawView {
                    mode,
                    peak_color: [0.3, 0.3, 0.3, 1.0],
                    dirty: true,
                },
            )
            .expect("open"),
        );
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but backend is {:?}",
                ed.gpu_backend()
            );
            return;
        }
        ed.set_present_config(Some(cfg));
        assert!(ed.tick(1.0 / 60.0).expect("initial LDR frame"));
        assert!(
            ed.gpu_presenter_mut()
                .vulkan_device_mut()
                .expect("vk")
                .direct(),
            "{label}: sub-threshold initial frame must stay direct LDR"
        );

        // Partial update crosses bloom_threshold into HDR -> must promote upfront in 1 encode.
        let hdr_color = [1.5, 0.25, 0.25, 1.0];
        ed.driver_mut().view_mut().peak_color = hdr_color;
        ed.driver_mut().view_mut().dirty = true;
        let enc_before = ed.gpu_scene_encode_count();
        assert!(ed.tick(1.0 / 60.0).expect("HDR transition frame"));
        assert_eq!(
            ed.gpu_scene_encode_count() - enc_before,
            1,
            "{label}: partial LDR->HDR transition must plan Full upfront in exactly 1 scene encode"
        );
        assert!(
            !ed.gpu_presenter_mut()
                .vulkan_device_mut()
                .expect("vk")
                .direct(),
            "{label}: HDR peak must switch Vulkan target to RGBA16F"
        );
        let got = ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("read transitioned");

        let mut ref_ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                W,
                H,
                1.0,
                "DataDrawHdrRef",
                DataDrawView {
                    mode,
                    peak_color: hdr_color,
                    dirty: true,
                },
            )
            .expect("open ref"),
        );
        ref_ed.set_present_config(Some(cfg));
        assert!(ref_ed.tick(1.0 / 60.0).expect("ref HDR frame"));
        let want = ref_ed
            .gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("read ref");
        assert_eq!(
            got, want,
            "{label}: HDR transition output diverged from fresh reference"
        );
    }
}

#[test]
fn custom_bloom_threshold_switches_target_upfront_in_single_encode() {
    const W: u32 = 192;
    const H: u32 = 128;

    struct PeakBlockView {
        linear_r: f32,
        dirty: bool,
    }
    impl View for PeakBlockView {
        fn changed(&mut self) -> bool {
            std::mem::take(&mut self.dirty)
        }
        fn build(&mut self, _ui: &mut Ui) -> morf::El {
            row([
                block(48.0, 48.0).fill(Color::from_linear_rgba(morf::theme::LinearRgba {
                    r: self.linear_r,
                    g: 0.15,
                    b: 0.15,
                    a: 1.0,
                })),
                block(80.0, 48.0).fill(Color::from_linear_rgba(morf::theme::LinearRgba {
                    r: 0.12,
                    g: 0.14,
                    b: 0.18,
                    a: 1.0,
                })),
            ])
            .gap(8.0)
            .pad(8.0)
            .w(W as f32)
            .h(H as f32)
            .fill(Color::from_linear_rgba(morf::theme::LinearRgba {
                r: 0.05,
                g: 0.05,
                b: 0.07,
                a: 1.0,
            }))
        }
    }

    // Custom sub-1.0 bloom threshold (0.75): linear 0.85 exceeds threshold even though <= 1.0.
    let cfg = PresentConfig {
        bloom_intensity: 0.4,
        bloom_threshold: 0.75,
        direct: true,
        ..PresentConfig::default()
    };
    let open = |linear_r: f32| -> Option<Box<MorfEditor<PeakBlockView>>> {
        let mut ed = Box::new(
            MorfEditor::open(
                ParentWindow::Headless,
                W,
                H,
                1.0,
                "CustomBloomThreshold",
                PeakBlockView {
                    linear_r,
                    dirty: true,
                },
            )
            .expect("open"),
        );
        if ed.gpu_backend() != GpuActiveBackend::Vulkan {
            assert!(
                std::env::var_os("MORF_REQUIRE_GPU").is_none(),
                "MORF_REQUIRE_GPU set but backend is {:?}",
                ed.gpu_backend()
            );
            return None;
        }
        ed.set_present_config(Some(cfg));
        Some(ed)
    };

    // anti-slop:allow-silent-return GPU integration test skips only when MORF_REQUIRE_GPU is unset and no Vulkan adapter exists.
    let Some(mut ed) = open(0.40) else {
        return;
    };
    assert!(ed.tick(1.0 / 60.0).expect("initial 0.40 frame"));
    assert!(
        ed.gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .direct(),
        "0.40 peak below 0.75 bloom_threshold must use direct LDR target"
    );

    // Partial update still below custom 0.75 threshold stays partial + direct LDR in 1 encode.
    ed.driver_mut().view_mut().linear_r = 0.55;
    ed.driver_mut().view_mut().dirty = true;
    let enc_before = ed.gpu_scene_encode_count();
    assert!(ed.tick(1.0 / 60.0).expect("sub-threshold 0.55 partial"));
    assert_eq!(ed.gpu_scene_encode_count() - enc_before, 1);
    assert!(
        ed.gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .direct(),
        "0.55 peak below 0.75 bloom_threshold must remain direct LDR"
    );
    assert!(
        ed.last_gpu_receipt().expect("receipt").damage_px < u64::from(W * H),
        "sub-threshold partial frame must not escalate to full damage"
    );

    // Partial update to 0.85 (> 0.75 custom threshold, < 1.0) must be detected upfront via
    // `GpuPresenter::switches_target` in exactly 1 scene encode (no HAL NeedsFullFrame retry).
    ed.driver_mut().view_mut().linear_r = 0.85;
    ed.driver_mut().view_mut().dirty = true;
    let enc_before = ed.gpu_scene_encode_count();
    assert!(
        ed.tick(1.0 / 60.0)
            .expect("above-threshold 0.85 transition")
    );
    assert_eq!(
        ed.gpu_scene_encode_count() - enc_before,
        1,
        "crossing custom 0.75 bloom_threshold at 0.85 must plan Full upfront in 1 scene encode"
    );
    assert!(
        !ed.gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .direct(),
        "0.85 peak above 0.75 bloom_threshold must switch to RGBA16F HDR target"
    );
    let got = ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("read 0.85");
    let mut ref_ed = open(0.85).expect("vk ref");
    assert!(ref_ed.tick(1.0 / 60.0).expect("ref 0.85"));
    let want = ref_ed
        .gpu_presenter_mut()
        .vulkan_device_mut()
        .expect("vk")
        .read_present_rgba8()
        .expect("read ref 0.85");
    assert_eq!(
        got, want,
        "custom bloom threshold transition diverged from fresh reference"
    );
}

/// One frame of a face that exercises every scope a change can sit in.
#[derive(Clone)]
struct Face {
    dials: Vec<(usize, f32)>,
    key: usize,
    dimmed: f32,
    glowing: f32,
    help: &'static str,
}

struct FaceView(Arc<std::sync::Mutex<(Face, bool)>>);
impl View for FaceView {
    fn changed(&mut self) -> bool {
        std::mem::take(&mut self.0.lock().expect("face lock").1)
    }
    fn build(&mut self, _ui: &mut Ui) -> morf::El {
        let face = self.0.lock().expect("face lock").0.clone();
        let fill = |r: morf::Rect, c: [f32; 4]| {
            let p = |x, y| Point { x, y };
            let mut path = Path::polyline(&[
                p(r.x, r.y),
                p(r.x + r.w, r.y),
                p(r.x + r.w, r.y + r.h),
                p(r.x, r.y + r.h),
            ]);
            path.close();
            Draw::fill(path, Paint::Solid(c))
        };
        let mut parts: Vec<morf::El> = face
            .dials
            .iter()
            .map(|&(at, v)| {
                block(30.0, 30.0 * v)
                    .fill(Color::oklch(0.6, 0.12, at as f32 * 30.0))
                    .radius(4.0)
                    .nudge(10.0 + 36.0 * at as f32, 10.0)
            })
            .collect();
        let key = face.key;
        parts.push(
            morf::raw::canvas_keyed(
                morf::raw::CanvasKey::new(7).u64(key as u64).finish(),
                move |r| {
                    (0..40)
                        .map(|k| {
                            let x = r.x + 7.0 * k as f32;
                            let c = if k == key { 1.0 } else { 0.3 };
                            let bar = morf::Rect {
                                x,
                                y: r.y,
                                w: 6.0,
                                h: r.h,
                            };
                            fill(bar, [c, 0.4, 0.3, 1.0])
                        })
                        .collect()
                },
            )
            .w(280.0)
            .h(50.0)
            .nudge(10.0, 250.0),
        );
        let meter = |v: f32| {
            stack([
                block(120.0, 80.0).fill(Color::oklch(0.3, 0.03, 200.0)),
                block(8.0, 60.0 * v)
                    .fill(Color::oklch(0.8, 0.15, 150.0))
                    .nudge(30.0, 10.0),
            ])
        };
        parts.push(meter(face.dimmed).opacity(0.5).nudge(10.0, 60.0));
        parts.push(
            meter(face.glowing)
                .effect(morf::Effect::Blur { radius: 2.0 })
                .nudge(170.0, 60.0),
        );
        parts.push(
            morf::prelude::text(face.help)
                .wrap_text()
                .w(130.0)
                .nudge(330.0, 60.0),
        );
        stack(parts)
            .w(480.0)
            .h(320.0)
            .fill(Color::oklch(0.15, 0.01, 260.0))
    }
}

/// Every edit of the face, applied one after another, leaves the GPU target equal to a fresh full frame and
/// redraws a small part of it.
#[test]
fn surgical_edits_match_a_fresh_gpu_frame_and_redraw_a_small_part() {
    type Edit = fn(&mut Face);
    let edits: [(&str, Edit); 6] = [
        ("replace a control", |f| {
            f.dials.remove(1);
            f.dials.push((10, 0.9));
        }),
        ("raise a control", |f| {
            let d = f.dials.remove(0);
            f.dials.push(d);
            f.dials[2].1 = 0.35;
        }),
        ("canvas key", |f| f.key = 29),
        ("meter in opacity", |f| f.dimmed = 0.9),
        ("meter in blur", |f| f.glowing = 0.9),
        ("wrapped text", |f| f.help = "Short now"),
    ];
    let first = Face {
        dials: (0..8).map(|i| (i, 0.3 + 0.07 * i as f32)).collect(),
        key: 4,
        dimmed: 0.2,
        glowing: 0.2,
        help: "A help text that wraps over a few lines",
    };
    let open = |face: Face| {
        let shared = Arc::new(std::sync::Mutex::new((face, true)));
        let view = FaceView(Arc::clone(&shared));
        let mut ed = Box::new(
            MorfEditor::open(ParentWindow::Headless, 480, 320, 1.5, "GpuSurgical", view)
                .expect("open"),
        );
        ed.set_present_config(Some(PresentConfig::default()));
        (ed, shared)
    };
    let read = |ed: &mut MorfEditor<FaceView>| {
        ed.gpu_presenter_mut()
            .vulkan_device_mut()
            .expect("vk")
            .read_present_rgba8()
            .expect("readback")
    };
    let (mut ed, shared) = open(first.clone());
    if ed.gpu_backend() != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan 1.3 hardware adapter"
        );
        // silent-skip-ok: no Vulkan 1.3 adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        return;
    }
    ed.tick(1.0 / 60.0).expect("first frame");
    let (w, h) = ed.physical_size();
    let mut face = first;
    for (name, edit) in edits {
        edit(&mut face);
        *shared.lock().expect("face lock") = (face.clone(), true);
        ed.tick(1.0 / 60.0).expect(name);
        let receipt = ed.last_gpu_receipt().expect("receipt");
        let (mut fresh, _) = open(face.clone());
        fresh.tick(1.0 / 60.0).expect("fresh frame");
        let (got, want) = (read(&mut ed), read(&mut fresh));
        let worst = got.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max();
        let share = receipt.damage_px as f64 / f64::from(w * h);
        println!(
            "{name:<20} {:>5.1}% of the target, off by {worst:?}",
            100.0 * share
        );
        assert!(
            worst.is_some_and(|d| d <= 1),
            "{name}: partial GPU frame differs from a fresh one by {worst:?}"
        );
        if std::env::var_os("MORF_DAMAGE_MEASURE").is_none() {
            assert!(share < 0.1, "{name}: redrew {:.1}%", 100.0 * share);
        }
    }
}
