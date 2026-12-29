#![cfg(all(target_os = "linux", feature = "vulkan-ffi", feature = "scene3d"))]
//! Real Vulkan 1.1 end-to-end `scene3d` GPU tests:
//! - 4× MSAA offscreen render target + `D32Float` Reverse-Z depth (`clear_depth = Some(0.0)`,
//!   `CompareOp::GreaterEqual`).
//! - Fixed cross-API binding contract (`@group(0) @binding(0)` frame UBO, `@group(2) @binding(0)`
//!   draw constants UBO, vertex stream slot 0).
//! - Vulkan 1.1 negative-height viewport Y-up NDC parity.
//! - External `scene3d` atlas ID isolation: resolved 1× targets live in the external atlas ID range
//!   (`>= AtlasTextureId::SCENE3D_BASE`) and attempting to bind reserved core UI slots (`IMAGES`,
//!   `GLYPH_CURVES`, `COLOR_RAMP`, `SHADER_DATA`) returns an honest `FfiError` without clobbering
//!   live UI textures.
//! - Target lifecycle (`target_color_atlas_id` returns `Some(id)` while alive and `None` after destroy).

use morf_hal_native::{
    AtlasFormat, AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, AtlasUploadRect, CompareOp,
    CullMode, FrameDamage, FrontFace, GpuActiveBackend, GpuFrame, GpuFrameEffects, GpuPresenter,
    GpuPrimitive, GpuStyle, IndexFormat, MeshBufferDesc, MeshBufferId, MeshBufferUsage,
    MsaaSamples, PrimitiveKind, Scene3dBufferUpload, Scene3dColorFormat, Scene3dDraw, Scene3dPass,
    Scene3dPipelineDesc, Scene3dPipelineId, Scene3dTargetDesc, Scene3dTargetId, Split,
    VertexAttribute, VertexBufferLayout, VertexFormat, assemble_spirv,
};

fn srgb_to_linear_u8(v: f32) -> f32 {
    let s = (v.clamp(0.0, 1.0) * 255.0).round() / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Pre-baked SPIR-V 1.3 shader module (`vs_main` + `fs_main`) for Scene3D smoke tests.
const UNLIT_TRIANGLE_SPV: &[u8] = include_bytes!("unlit_triangle.spv");

/// Minimal SPIR-V 1.3 vertex shader:
/// - `@location(0)` `vec4` clip-space position
/// - `@location(1)` `vec4` vertex color
/// - `@group(0) @binding(0)` frame uniform (`vec4 tint`)
/// - `@group(2) @binding(0)` draw constants (`vec4 gain`)
///
/// Outputs `gl_Position = in_pos`, `@location(0) out_col = in_col * tint * gain`.
const SCENE3D_TEST_VS_SPVASM: &str = r#"
OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Vertex %main "vs_main" %in_pos %in_col %per_vertex_out %out_col
OpDecorate %in_pos Location 0
OpDecorate %in_col Location 1
OpDecorate %per_vertex_struct Block
OpMemberDecorate %per_vertex_struct 0 BuiltIn Position
OpDecorate %out_col Location 0
OpDecorate %ubo_struct Block
OpMemberDecorate %ubo_struct 0 Offset 0
OpDecorate %frame_ubo DescriptorSet 0
OpDecorate %frame_ubo Binding 0
OpDecorate %draw_ubo DescriptorSet 2
OpDecorate %draw_ubo Binding 0
%void = OpTypeVoid
%fn_ty = OpTypeFunction %void
%float = OpTypeFloat 32
%int = OpTypeInt 32 1
%v4float = OpTypeVector %float 4
%ptr_in_v4 = OpTypePointer Input %v4float
%ptr_out_v4 = OpTypePointer Output %v4float
%per_vertex_struct = OpTypeStruct %v4float
%ptr_out_pv = OpTypePointer Output %per_vertex_struct
%ubo_struct = OpTypeStruct %v4float
%ptr_ubo_struct = OpTypePointer 2 %ubo_struct
%ptr_ubo_v4 = OpTypePointer 2 %v4float
%int_0 = OpConstant %int 0
%in_pos = OpVariable %ptr_in_v4 Input
%in_col = OpVariable %ptr_in_v4 Input
%per_vertex_out = OpVariable %ptr_out_pv Output
%out_col = OpVariable %ptr_out_v4 Output
%frame_ubo = OpVariable %ptr_ubo_struct 2
%draw_ubo = OpVariable %ptr_ubo_struct 2
%main = OpFunction %void None %fn_ty
%entry = OpLabel
%pos = OpLoad %v4float %in_pos
%col = OpLoad %v4float %in_col
%frame_ptr = OpAccessChain %ptr_ubo_v4 %frame_ubo %int_0
%frame_tint = OpLoad %v4float %frame_ptr
%draw_ptr = OpAccessChain %ptr_ubo_v4 %draw_ubo %int_0
%draw_gain = OpLoad %v4float %draw_ptr
%c0 = OpFMul %v4float %col %frame_tint
%c1 = OpFMul %v4float %c0 %draw_gain
%pos_ptr = OpAccessChain %ptr_out_v4 %per_vertex_out %int_0
OpStore %pos_ptr %pos
OpStore %out_col %c1
OpReturn
OpFunctionEnd
"#;

/// Minimal SPIR-V 1.3 fragment shader forwarding `@location(0)` vertex color to `@location(0)` output.
const SCENE3D_TEST_FS_SPVASM: &str = r#"
OpCapability Shader
OpMemoryModel Logical GLSL450
OpEntryPoint Fragment %main "fs_main" %in_col %out_col
OpExecutionMode %main OriginUpperLeft
OpDecorate %in_col Location 0
OpDecorate %out_col Location 0
%void = OpTypeVoid
%fn_ty = OpTypeFunction %void
%float = OpTypeFloat 32
%v4float = OpTypeVector %float 4
%ptr_in_v4 = OpTypePointer Input %v4float
%ptr_out_v4 = OpTypePointer Output %v4float
%in_col = OpVariable %ptr_in_v4 Input
%out_col = OpVariable %ptr_out_v4 Output
%main = OpFunction %void None %fn_ty
%entry = OpLabel
%col = OpLoad %v4float %in_col
OpStore %out_col %col
OpReturn
OpFunctionEnd
"#;

fn floats_to_le_bytes(floats: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(floats.len() * 4);
    for &f in floats {
        out.extend_from_slice(&f.to_le_bytes());
    }
    out
}

#[test]
fn scene3d_vulkan_msaa4_reverse_z_zero_copy_2d_composite() {
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend != GpuActiveBackend::Vulkan {
        // silent-skip-ok: no Vulkan adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan hardware adapter"
        );
        return;
    }

    let cap = presenter.scene3d_capability();
    assert!(cap.supported, "Vulkan backend must report scene3d support");
    assert!(
        cap.supports_d32f_depth,
        "Vulkan must support D32Float depth"
    );
    assert_eq!(
        cap.max_msaa_samples,
        MsaaSamples::X4,
        "Vulkan GPU must support 4x MSAA for scene3d"
    );
    assert!(cap.max_target_dim >= 64);

    let (w, h) = (64u32, 64u32);
    let target_id = Scene3dTargetId(1);
    let atlas_id = AtlasTextureId::SCENE3D_BASE;
    let resolved_id = presenter
        .create_scene3d_target(Scene3dTargetDesc {
            id: target_id,
            width: w,
            height: h,
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X4,
            depth: true,
            color_atlas_id: atlas_id,
        })
        .expect("create_scene3d_target");
    assert_eq!(resolved_id, atlas_id);
    assert_eq!(presenter.target_color_atlas_id(target_id), Some(atlas_id));

    // Register 3D pipeline with Reverse-Z (`GreaterEqual`, `depth_write: true`) and CCW back-face culling.
    let vs_words = assemble_spirv(SCENE3D_TEST_VS_SPVASM).expect("assemble scene3d VS");
    let fs_words = assemble_spirv(SCENE3D_TEST_FS_SPVASM).expect("assemble scene3d FS");
    let pipe_id = Scene3dPipelineId(1);
    let pipe_desc = Scene3dPipelineDesc::new(pipe_id, "vs_main", "fs_main")
        .with_spirv_words(&vs_words, &fs_words)
        .with_vertex_layouts(vec![VertexBufferLayout {
            slot: 0,
            stride: 32,
            step_instance: false,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float32x4,
                },
                VertexAttribute {
                    location: 1,
                    offset: 16,
                    format: VertexFormat::Float32x4,
                },
            ],
        }])
        .with_color_format(Scene3dColorFormat::Rgba8Unorm)
        .with_samples(MsaaSamples::X4)
        .with_depth(Some(CompareOp::GreaterEqual), true)
        .with_cull(CullMode::Back, FrontFace::Ccw)
        .with_blend_alpha(false);
    presenter
        .register_scene3d_pipeline(pipe_desc)
        .expect("register_scene3d_pipeline");

    // Two overlapping CCW triangles in Y-up NDC placed strictly in the UPPER half (y in [+0.1, +0.9]):
    // - Vertices 0..3: nearer triangle at z = 0.8 (Reverse-Z closer!), raw color (0.0, 1.0, 0.5, 1.0).
    // - Vertices 3..6: farther triangle at z = 0.2 (Reverse-Z farther -> MUST fail GreaterEqual!), red (1.0, 0.0, 0.0, 1.0).
    // With Vulkan 1.1 negative-height viewport, y_ndc > 0 MUST map to top-half framebuffer pixels (y_px < 32),
    // and CCW winding in Y-up NDC MUST survive `CullMode::Back + FrontFace::Ccw`!
    #[rustfmt::skip]
    let vertices: [f32; 6 * 8] = [
        // Near triangle (z = 0.8), CCW in Y-up NDC, upper half of screen:
        -0.8,  0.1, 0.8, 1.0,   0.0, 1.0, 0.5, 1.0,
         0.8,  0.1, 0.8, 1.0,   0.0, 1.0, 0.5, 1.0,
         0.0,  0.9, 0.8, 1.0,   0.0, 1.0, 0.5, 1.0,
        // Far triangle (z = 0.2), covers the same upper region; must be occluded by Reverse-Z depth:
        -0.9,  0.05, 0.2, 1.0,  1.0, 0.0, 0.0, 1.0,
         0.9,  0.05, 0.2, 1.0,  1.0, 0.0, 0.0, 1.0,
         0.0,  0.95, 0.2, 1.0,  1.0, 0.0, 0.0, 1.0,
    ];
    let vb_bytes = floats_to_le_bytes(&vertices);
    let vb_id = MeshBufferId(1);
    presenter
        .create_mesh_buffer(MeshBufferDesc {
            id: vb_id,
            usage: MeshBufferUsage::Vertex,
            byte_len: vb_bytes.len() as u64,
        })
        .expect("create vertex buffer");
    presenter
        .upload_mesh_buffer(Scene3dBufferUpload {
            buffer: vb_id,
            offset: 0,
            bytes: &vb_bytes,
        })
        .expect("upload vertex buffer");

    // Frame UBO tint (`@group(0) @binding(0)`): scales green by 0.8 and blue by 0.5 -> (0.0, 0.8, 0.25, 1.0).
    let ubo_bytes = floats_to_le_bytes(&[1.0, 0.8, 0.5, 1.0]);
    let ubo_id = MeshBufferId(2);
    presenter
        .create_mesh_buffer(MeshBufferDesc {
            id: ubo_id,
            usage: MeshBufferUsage::Uniform,
            byte_len: ubo_bytes.len() as u64,
        })
        .expect("create frame UBO");
    presenter
        .upload_mesh_buffer(Scene3dBufferUpload {
            buffer: ubo_id,
            offset: 0,
            bytes: &ubo_bytes,
        })
        .expect("upload frame UBO");

    // Draw constants (`@group(2) @binding(0)`): gain = (1.0, 1.0, 0.8, 1.0) -> final near color (0.0, 0.8, 0.2, 1.0).
    let draw_const_near = floats_to_le_bytes(&[1.0, 1.0, 0.8, 1.0]);
    let draw_const_far = floats_to_le_bytes(&[1.0, 1.0, 1.0, 1.0]);

    let draws = [
        Scene3dDraw {
            pipeline: pipe_id,
            vertex_buffers: &[(0, vb_id)],
            index_buffer: None,
            frame_uniform: Some(ubo_id),
            material_uniform: None,
            draw_constants: &draw_const_near,
            storage_buffers: &[],
            textures: &[],
            vertex_or_index_count: 3,
            instance_count: 1,
            first_vertex_or_index: 0,
            vertex_offset: 0,
        },
        Scene3dDraw {
            pipeline: pipe_id,
            vertex_buffers: &[(0, vb_id)],
            index_buffer: None,
            frame_uniform: Some(ubo_id),
            material_uniform: None,
            draw_constants: &draw_const_far,
            storage_buffers: &[],
            textures: &[],
            vertex_or_index_count: 3,
            instance_count: 1,
            first_vertex_or_index: 3,
            vertex_offset: 0,
        },
    ];

    let clear_bg = [0.0f32, 0.0, 0.5, 1.0];
    let pass = Scene3dPass {
        target: target_id,
        clear_color: Some(clear_bg),
        clear_depth: Some(0.0), // Reverse-Z far plane clear
        viewport: None,
        draws: &draws,
    };
    let receipt3d = presenter
        .execute_scene3d_pass(&pass)
        .expect("execute_scene3d_pass");
    assert_eq!(receipt3d.draw_calls, 2);
    assert_eq!(receipt3d.triangles_submitted, 2);
    assert_eq!(receipt3d.resolved_atlas_id, atlas_id);

    // Zero-copy 3D-in-2D composite: sample the isolated external `scene3d` atlas directly in the
    // 2D pass via `Split::ImageAtlas` with NO CPU readback and NO collision with `IMAGES`.
    let styles = [GpuStyle {
        fill_linear: [1.0, 1.0, 1.0, 1.0],
        border_linear: [0.0, 0.0, w as f32, h as f32],
        specular_linear: [0.0, 0.0, 0.0, 0.0], // io.z = 0.0 -> direct RGBA image sampling
    }];
    let prims = [GpuPrimitive {
        rect_px: [0.0, 0.0, w as f32, h as f32],
        kind_flags_radius: PrimitiveKind::Image as u32,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let frame = GpuFrame {
        damage: FrameDamage::Full,
        prims: &prims,
        styles: &styles,
        atlas_uploads: &[],
        viewport: [w, h],
        clear_color: Some([0.0, 0.0, 0.0, 1.0]),
        shaders: &[],
    };
    let splits = [Split::ImageAtlas {
        prim: 0,
        atlas: atlas_id,
    }];
    let fx = GpuFrameEffects {
        layer_splits: &splits,
        ..GpuFrameEffects::EMPTY
    };
    let receipt2d = presenter
        .submit_frame_full(&frame, &[], &fx)
        .expect("submit 2D composite frame sampling external scene3d atlas");
    assert!(receipt2d.hardware_dispatched);

    // Read back the 2D RGBA16F linear target and verify interior triangle + background pixels.
    let pixels = presenter
        .read_target_linear([w, h])
        .expect("read_target_linear");
    assert_eq!(pixels.len(), (w * h) as usize);

    // Upper-half interior pixel (x=32, y=20 -> y_ndc = +0.375, well inside the near triangle):
    // Expect near triangle color (0.0, 0.8, 0.2, 1.0) converted sRGB->linear by `quad.frag`!
    // If Reverse-Z failed, this pixel would be RED (1.0, 0.0, 0.0); if Y-flip failed, it would be BLUE background!
    let tri_px = pixels[(20 * w + 32) as usize];
    let want_tri = [
        srgb_to_linear_u8(0.0),
        srgb_to_linear_u8(0.8),
        srgb_to_linear_u8(0.2),
        1.0,
    ];
    for c in 0..4 {
        assert!(
            (tri_px[c] - want_tri[c]).abs() < 0.02,
            "triangle interior channel {c} mismatch: got {tri_px:?}, want {want_tri:?}"
        );
    }

    // Lower-half background pixel (x=32, y=50 -> y_ndc = -0.5625, outside both triangles):
    // Expect clear color (0.0, 0.0, 0.5, 1.0) converted sRGB->linear!
    let bg_px = pixels[(50 * w + 32) as usize];
    let want_bg = [
        srgb_to_linear_u8(clear_bg[0]),
        srgb_to_linear_u8(clear_bg[1]),
        srgb_to_linear_u8(clear_bg[2]),
        1.0,
    ];
    for c in 0..4 {
        assert!(
            (bg_px[c] - want_bg[c]).abs() < 0.02,
            "background channel {c} mismatch: got {bg_px:?}, want {want_bg:?}"
        );
    }

    // Verify clean teardown and `target_color_atlas_id` lifecycle.
    presenter.destroy_scene3d_target(target_id);
    assert_eq!(presenter.target_color_atlas_id(target_id), None);
    presenter.destroy_scene3d_pipeline(pipe_id);
    presenter.destroy_mesh_buffer(vb_id);
    presenter.destroy_mesh_buffer(ubo_id);
}

#[test]
fn vulkan_scene3d_runs_naga_baked_unlit_triangle_spirv() {
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend != GpuActiveBackend::Vulkan {
        // silent-skip-ok: no Vulkan adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan hardware adapter"
        );
        return;
    }

    let (w, h) = (64u32, 64u32);
    let target_id = Scene3dTargetId(10);
    let atlas_id = AtlasTextureId(AtlasTextureId::SCENE3D_BASE.0 + 1);
    let resolved_id = presenter
        .create_scene3d_target(Scene3dTargetDesc {
            id: target_id,
            width: w,
            height: h,
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X4,
            depth: true,
            color_atlas_id: atlas_id,
        })
        .expect("create_scene3d_target");
    assert_eq!(resolved_id, atlas_id);

    let pipe_id = Scene3dPipelineId(10);
    let pipe_desc = Scene3dPipelineDesc::new(pipe_id, "vs_main", "fs_main")
        .with_spirv_bytes(UNLIT_TRIANGLE_SPV, UNLIT_TRIANGLE_SPV)
        .with_vertex_layouts(vec![VertexBufferLayout {
            slot: 0,
            stride: 28,
            step_instance: false,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float32x3,
                },
                VertexAttribute {
                    location: 1,
                    offset: 12,
                    format: VertexFormat::Float32x4,
                },
            ],
        }])
        .with_color_format(Scene3dColorFormat::Rgba8Unorm)
        .with_samples(MsaaSamples::X4)
        .with_depth(Some(CompareOp::GreaterEqual), true)
        .with_cull(CullMode::Back, FrontFace::Ccw)
        .with_blend_alpha(false);
    presenter
        .register_scene3d_pipeline(pipe_desc)
        .expect("register naga-baked unlit_triangle pipeline");

    // 3 CCW vertices (`position: vec3<f32>`, `color: vec4<f32>`) in upper-half Y-up NDC (z = 0.7).
    #[rustfmt::skip]
    let vertices: [f32; 3 * 7] = [
        -0.8, 0.1, 0.7,  0.5, 1.0, 0.5, 1.0,
         0.8, 0.1, 0.7,  0.5, 1.0, 0.5, 1.0,
         0.0, 0.9, 0.7,  0.5, 1.0, 0.5, 1.0,
    ];
    let vb_bytes = floats_to_le_bytes(&vertices);
    let vb_id = MeshBufferId(10);
    presenter
        .create_mesh_buffer(MeshBufferDesc {
            id: vb_id,
            usage: MeshBufferUsage::Vertex,
            byte_len: vb_bytes.len() as u64,
        })
        .expect("create vertex buffer");
    presenter
        .upload_mesh_buffer(Scene3dBufferUpload {
            buffer: vb_id,
            offset: 0,
            bytes: &vb_bytes,
        })
        .expect("upload vertex buffer");

    // `FrameUniforms` (@group(0) @binding(0)): identity `view_proj` + `inv_view_proj` + 5 zero vec4s (208 B).
    #[rustfmt::skip]
    let frame_uniforms: [f32; 52] = [
        // view_proj (identity)
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
        // inv_view_proj (identity)
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        0.0, 0.0, 0.0, 1.0,
        // camera_pos_exposure, sun_dir_intensity, sun_color_ambient, ibl_params, viewport_time
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
    ];
    let frame_ubo_bytes = floats_to_le_bytes(&frame_uniforms);
    let frame_ubo_id = MeshBufferId(11);
    presenter
        .create_mesh_buffer(MeshBufferDesc {
            id: frame_ubo_id,
            usage: MeshBufferUsage::Uniform,
            byte_len: frame_ubo_bytes.len() as u64,
        })
        .expect("create FrameUniforms UBO");
    presenter
        .upload_mesh_buffer(Scene3dBufferUpload {
            buffer: frame_ubo_id,
            offset: 0,
            bytes: &frame_ubo_bytes,
        })
        .expect("upload FrameUniforms UBO");

    // `DrawConstants` (@group(2) @binding(0), 112 B): identity affine model rows + tint `(1.0, 0.5, 0.8, 1.0)`.
    // Final shaded triangle color: `(0.5, 1.0, 0.5, 1.0) * (1.0, 0.5, 0.8, 1.0) = (0.5, 0.5, 0.4, 1.0)`.
    #[rustfmt::skip]
    let draw_constants_f32: [f32; 28] = [
        // model_row0, model_row1, model_row2 (identity)
        1.0, 0.0, 0.0, 0.0,
        0.0, 1.0, 0.0, 0.0,
        0.0, 0.0, 1.0, 0.0,
        // color_tint
        1.0, 0.5, 0.8, 1.0,
        // modal_params, extra_params, flags (zero)
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
    ];
    let draw_constants = floats_to_le_bytes(&draw_constants_f32);

    let draws = [Scene3dDraw {
        pipeline: pipe_id,
        vertex_buffers: &[(0, vb_id)],
        index_buffer: None,
        frame_uniform: Some(frame_ubo_id),
        material_uniform: None,
        draw_constants: &draw_constants,
        storage_buffers: &[],
        textures: &[],
        vertex_or_index_count: 3,
        instance_count: 1,
        first_vertex_or_index: 0,
        vertex_offset: 0,
    }];

    let clear_bg = [0.1f32, 0.2, 0.6, 1.0];
    let receipt3d = presenter
        .execute_scene3d_pass(&Scene3dPass {
            target: target_id,
            clear_color: Some(clear_bg),
            clear_depth: Some(0.0),
            viewport: None,
            draws: &draws,
        })
        .expect("execute naga-baked unlit_triangle pass");
    assert_eq!(receipt3d.draw_calls, 1);
    assert_eq!(receipt3d.triangles_submitted, 1);
    assert_eq!(receipt3d.resolved_atlas_id, atlas_id);

    // Zero-copy 3D-in-2D composite: sample the isolated external `scene3d` atlas directly in 2D.
    let styles = [GpuStyle {
        fill_linear: [1.0, 1.0, 1.0, 1.0],
        border_linear: [0.0, 0.0, w as f32, h as f32],
        specular_linear: [0.0, 0.0, 0.0, 0.0],
    }];
    let prims = [GpuPrimitive {
        rect_px: [0.0, 0.0, w as f32, h as f32],
        kind_flags_radius: PrimitiveKind::Image as u32,
        style_id: 0,
        clip_id: 0,
        payload: 0.0,
    }];
    let splits = [Split::ImageAtlas {
        prim: 0,
        atlas: atlas_id,
    }];
    let fx = GpuFrameEffects {
        layer_splits: &splits,
        ..GpuFrameEffects::EMPTY
    };
    let receipt2d = presenter
        .submit_frame_full(
            &GpuFrame {
                damage: FrameDamage::Full,
                prims: &prims,
                styles: &styles,
                atlas_uploads: &[],
                viewport: [w, h],
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                shaders: &[],
            },
            &[],
            &fx,
        )
        .expect("submit 2D composite frame sampling external scene3d atlas");
    assert!(receipt2d.hardware_dispatched);

    let pixels = presenter
        .read_target_linear([w, h])
        .expect("read_target_linear");
    assert_eq!(pixels.len(), (w * h) as usize);

    // Interior triangle pixel `(x=32, y=20)` must match `(0.5, 0.5, 0.4, 1.0)` (sRGB -> linear).
    let tri_px = pixels[(20 * w + 32) as usize];
    let want_tri = [
        srgb_to_linear_u8(0.5),
        srgb_to_linear_u8(0.5),
        srgb_to_linear_u8(0.4),
        1.0,
    ];
    for c in 0..4 {
        assert!(
            (tri_px[c] - want_tri[c]).abs() < 0.02,
            "baked unlit_triangle interior channel {c} mismatch: got {tri_px:?}, want {want_tri:?}"
        );
    }

    // Lower-half background pixel `(x=32, y=50)` must match clear color `(0.1, 0.2, 0.6, 1.0)`.
    let bg_px = pixels[(50 * w + 32) as usize];
    let want_bg = [
        srgb_to_linear_u8(clear_bg[0]),
        srgb_to_linear_u8(clear_bg[1]),
        srgb_to_linear_u8(clear_bg[2]),
        1.0,
    ];
    for c in 0..4 {
        assert!(
            (bg_px[c] - want_bg[c]).abs() < 0.02,
            "baked unlit_triangle background channel {c} mismatch: got {bg_px:?}, want {want_bg:?}"
        );
    }

    presenter.destroy_scene3d_target(target_id);
    presenter.destroy_scene3d_pipeline(pipe_id);
    presenter.destroy_mesh_buffer(vb_id);
    presenter.destroy_mesh_buffer(frame_ubo_id);
}

#[test]
fn vulkan_scene3d_rejects_missing_clears_and_mismatched_buffer_usage() {
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend != GpuActiveBackend::Vulkan {
        // silent-skip-ok: no Vulkan adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan hardware adapter"
        );
        return;
    }

    let target_id = Scene3dTargetId(20);
    presenter
        .create_scene3d_target(Scene3dTargetDesc {
            id: target_id,
            width: 32,
            height: 32,
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X4,
            depth: true,
            color_atlas_id: AtlasTextureId(AtlasTextureId::SCENE3D_BASE.0 + 2),
        })
        .expect("create_scene3d_target");

    let pipe_id = Scene3dPipelineId(20);
    let pipe_desc = Scene3dPipelineDesc::new(pipe_id, "vs_main", "fs_main")
        .with_spirv_bytes(UNLIT_TRIANGLE_SPV, UNLIT_TRIANGLE_SPV)
        .with_vertex_layouts(vec![VertexBufferLayout {
            slot: 0,
            stride: 28,
            step_instance: false,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float32x3,
                },
                VertexAttribute {
                    location: 1,
                    offset: 12,
                    format: VertexFormat::Float32x4,
                },
            ],
        }])
        .with_color_format(Scene3dColorFormat::Rgba8Unorm)
        .with_samples(MsaaSamples::X4)
        .with_depth(Some(CompareOp::GreaterEqual), true)
        .with_cull(CullMode::Back, FrontFace::Ccw)
        .with_blend_alpha(false);
    presenter
        .register_scene3d_pipeline(pipe_desc)
        .expect("register_scene3d_pipeline");

    let vb_id = MeshBufferId(20);
    let ib_id = MeshBufferId(21);
    let ubo_id = MeshBufferId(22);
    let ssbo_id = MeshBufferId(23);
    for (id, usage, byte_len) in [
        (vb_id, MeshBufferUsage::Vertex, 3 * 28),
        (ib_id, MeshBufferUsage::Index, 16),
        (ubo_id, MeshBufferUsage::Uniform, 208),
        (ssbo_id, MeshBufferUsage::StorageRead, 64),
    ] {
        presenter
            .create_mesh_buffer(MeshBufferDesc {
                id,
                usage,
                byte_len,
            })
            .expect("create_mesh_buffer");
    }

    let valid_draw = [Scene3dDraw {
        pipeline: pipe_id,
        vertex_buffers: &[(0, vb_id)],
        index_buffer: None,
        frame_uniform: Some(ubo_id),
        material_uniform: Some(ubo_id),
        draw_constants: &[0u8; 112],
        storage_buffers: &[(0, ssbo_id)],
        textures: &[],
        vertex_or_index_count: 3,
        instance_count: 1,
        first_vertex_or_index: 0,
        vertex_offset: 0,
    }];

    // `clear_depth: None` on a `depth: true` target must be rejected.
    let missing_depth_clear = presenter.execute_scene3d_pass(&Scene3dPass {
        target: target_id,
        clear_color: Some([0.0, 0.0, 0.0, 1.0]),
        clear_depth: None,
        viewport: None,
        draws: &valid_draw,
    });
    assert!(
        missing_depth_clear.is_err(),
        "clear_depth: None on depth: true target must return Err"
    );

    // `clear_color: None` on an `MsaaSamples::X4` target must be rejected.
    let missing_msaa_color_clear = presenter.execute_scene3d_pass(&Scene3dPass {
        target: target_id,
        clear_color: None,
        clear_depth: Some(0.0),
        viewport: None,
        draws: &valid_draw,
    });
    assert!(
        missing_msaa_color_clear.is_err(),
        "clear_color: None on MsaaSamples::X4 target must return Err"
    );

    // Mismatched `MeshBufferUsage` across vertex, index, frame UBO, material UBO, and storage slots.
    let bad_vb = [Scene3dDraw {
        vertex_buffers: &[(0, ubo_id)],
        ..valid_draw[0]
    }];
    assert!(
        presenter
            .execute_scene3d_pass(&Scene3dPass {
                target: target_id,
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                clear_depth: Some(0.0),
                viewport: None,
                draws: &bad_vb,
            })
            .is_err(),
        "Uniform buffer bound to vertex slot must return Err"
    );

    let bad_ib = [Scene3dDraw {
        index_buffer: Some((vb_id, IndexFormat::Uint16)),
        ..valid_draw[0]
    }];
    assert!(
        presenter
            .execute_scene3d_pass(&Scene3dPass {
                target: target_id,
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                clear_depth: Some(0.0),
                viewport: None,
                draws: &bad_ib,
            })
            .is_err(),
        "Vertex buffer bound to index slot must return Err"
    );

    let bad_frame_ubo = [Scene3dDraw {
        frame_uniform: Some(vb_id),
        ..valid_draw[0]
    }];
    assert!(
        presenter
            .execute_scene3d_pass(&Scene3dPass {
                target: target_id,
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                clear_depth: Some(0.0),
                viewport: None,
                draws: &bad_frame_ubo,
            })
            .is_err(),
        "Vertex buffer bound to frame_uniform slot must return Err"
    );

    let bad_mat_ubo = [Scene3dDraw {
        material_uniform: Some(ssbo_id),
        ..valid_draw[0]
    }];
    assert!(
        presenter
            .execute_scene3d_pass(&Scene3dPass {
                target: target_id,
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                clear_depth: Some(0.0),
                viewport: None,
                draws: &bad_mat_ubo,
            })
            .is_err(),
        "StorageRead buffer bound to material_uniform slot must return Err"
    );

    let bad_ssbo = [Scene3dDraw {
        storage_buffers: &[(0, ubo_id)],
        ..valid_draw[0]
    }];
    assert!(
        presenter
            .execute_scene3d_pass(&Scene3dPass {
                target: target_id,
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                clear_depth: Some(0.0),
                viewport: None,
                draws: &bad_ssbo,
            })
            .is_err(),
        "Uniform buffer bound to storage slot must return Err"
    );

    // Subsequent valid pass must still execute cleanly after rejected passes.
    presenter
        .execute_scene3d_pass(&Scene3dPass {
            target: target_id,
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            clear_depth: Some(0.0),
            viewport: None,
            draws: &valid_draw,
        })
        .expect("valid pass after rejected passes should succeed");

    presenter.destroy_scene3d_target(target_id);
    presenter.destroy_scene3d_pipeline(pipe_id);
    for id in [vb_id, ib_id, ubo_id, ssbo_id] {
        presenter.destroy_mesh_buffer(id);
    }
}

#[test]
fn vulkan_scene3d_rejects_reserved_core_atlas_ids_without_destroying_images() {
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend != GpuActiveBackend::Vulkan {
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan hardware adapter"
        );
        return;
    }

    // Register a live `AtlasTextureId::IMAGES` shelf texture and seed known pixels into it.
    let (iw, ih) = (8u32, 8u32);
    presenter
        .register_atlas(morf_hal_native::AtlasTextureDesc::storage_rgba8(
            AtlasTextureId::IMAGES,
            iw,
            ih,
        ))
        .expect("register IMAGES");
    let seed_px: Vec<u8> = (0..(iw * ih) as usize)
        .flat_map(|_| [17u8, 42, 99, 255])
        .collect();
    let uploads = [morf_hal_native::AtlasUploadDesc {
        texture: AtlasTextureId::IMAGES,
        format: morf_hal_native::AtlasFormat::Rgba8Unorm,
        rect: morf_hal_native::AtlasUploadRect {
            x: 0,
            y: 0,
            width: iw,
            height: ih,
        },
        bytes_per_row: iw * 4,
        bytes: &seed_px,
    }];
    presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &[],
            styles: &[],
            atlas_uploads: &uploads,
            viewport: [16, 16],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        })
        .expect("seed IMAGES upload");

    // Attempting to bind any reserved core atlas slot as a scene3d target must fail cleanly.
    for reserved in [
        AtlasTextureId::GLYPH_CURVES,
        AtlasTextureId::COLOR_RAMP,
        AtlasTextureId::IMAGES,
        AtlasTextureId::SHADER_DATA,
        AtlasTextureId::COMPUTE_TARGET,
    ] {
        let res = presenter.create_scene3d_target(Scene3dTargetDesc {
            id: Scene3dTargetId(40),
            width: 32,
            height: 32,
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X1,
            depth: false,
            color_atlas_id: reserved,
        });
        assert!(
            res.is_err(),
            "create_scene3d_target must reject reserved atlas slot {reserved:?}"
        );
    }

    // Live `AtlasTextureId::IMAGES` contents must remain completely intact!
    let after_reject = presenter
        .read_atlas_rgba8(AtlasTextureId::IMAGES)
        .expect("IMAGES must still be alive after rejected scene3d target");
    assert_eq!(after_reject, seed_px);

    // Valid external scene3d atlas ID succeeds without disturbing `IMAGES`.
    let ext_id = AtlasTextureId::SCENE3D_BASE;
    let resolved = presenter
        .create_scene3d_target(Scene3dTargetDesc {
            id: Scene3dTargetId(41),
            width: 32,
            height: 32,
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X1,
            depth: false,
            color_atlas_id: ext_id,
        })
        .expect("valid external scene3d atlas id must succeed");
    assert_eq!(resolved, ext_id);

    // A second live target cannot steal an atlas ID already owned by target 41.
    assert!(
        presenter
            .create_scene3d_target(Scene3dTargetDesc {
                id: Scene3dTargetId(42),
                width: 32,
                height: 32,
                color_format: Scene3dColorFormat::Rgba8Unorm,
                samples: MsaaSamples::X1,
                depth: false,
                color_atlas_id: ext_id,
            })
            .is_err(),
        "second live scene3d target must not collide on color_atlas_id"
    );

    // Bidirectional ownership protection 1: registering a non-scene3d atlas (ordinary or compute)
    // onto an atlas ID owned by a live scene3d target must fail cleanly without clobbering it.
    assert!(
        presenter
            .register_atlas(AtlasTextureDesc {
                id: ext_id,
                format: AtlasFormat::Rgba8Unorm,
                width: 16,
                height: 16,
                storage: false,
            })
            .is_err(),
        "register_atlas must reject an atlas ID owned by a live scene3d target"
    );
    assert!(
        presenter
            .register_atlas(AtlasTextureDesc {
                id: ext_id,
                format: AtlasFormat::Rgba8Unorm,
                width: 16,
                height: 16,
                storage: true,
            })
            .is_err(),
        "compute storage register_atlas must reject an atlas ID owned by a live scene3d target"
    );

    // Bidirectional ownership protection 2: creating a scene3d target onto an atlas ID already
    // occupied by an ordinary/compute atlas in the 0x0500+ range must fail without clobbering it!
    let dynamic_id = AtlasTextureId(AtlasTextureId::SCENE3D_BASE.0 + 10);
    presenter
        .register_atlas(AtlasTextureDesc {
            id: dynamic_id,
            format: AtlasFormat::Rgba8Unorm,
            width: 8,
            height: 8,
            storage: true,
        })
        .expect("register dynamic compute atlas at SCENE3D_BASE + 10");
    let dyn_seed: Vec<u8> = [20u8, 220, 40, 255].repeat(8 * 8);
    presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &[],
            styles: &[],
            atlas_uploads: &[AtlasUploadDesc {
                texture: dynamic_id,
                format: AtlasFormat::Rgba8Unorm,
                rect: AtlasUploadRect {
                    x: 0,
                    y: 0,
                    width: 8,
                    height: 8,
                },
                bytes: &dyn_seed,
                bytes_per_row: 8 * 4,
            }],
            viewport: [32, 32],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        })
        .expect("seed dynamic compute atlas");
    assert!(
        presenter
            .create_scene3d_target(Scene3dTargetDesc {
                id: Scene3dTargetId(43),
                width: 32,
                height: 32,
                color_format: Scene3dColorFormat::Rgba8Unorm,
                samples: MsaaSamples::X1,
                depth: false,
                color_atlas_id: dynamic_id,
            })
            .is_err(),
        "create_scene3d_target must reject an atlas ID already occupied by a dynamic/compute atlas"
    );
    assert_eq!(
        presenter
            .read_atlas_rgba8(dynamic_id)
            .expect("dynamic atlas must remain intact after rejected scene3d collision"),
        dyn_seed
    );

    // Same-frame 2D composite sampling BOTH `ext_id` (scene3d) AND `AtlasTextureId::IMAGES`:
    // clear `ext_id` to cyan `[0.0, 1.0, 1.0, 1.0]` via an empty 3D pass, then draw left half
    // from `ext_id` and right half from `AtlasTextureId::IMAGES` (`[250, 10, 180, 255]`).
    presenter
        .execute_scene3d_pass(&Scene3dPass {
            target: Scene3dTargetId(41),
            clear_color: Some([0.0, 1.0, 1.0, 1.0]),
            clear_depth: None,
            viewport: None,
            draws: &[],
        })
        .expect("clear scene3d target");
    let styles = [
        GpuStyle {
            fill_linear: [1.0, 1.0, 1.0, 1.0],
            border_linear: [0.0, 0.0, 32.0, 32.0],
            specular_linear: [0.0; 4],
        },
        GpuStyle {
            fill_linear: [1.0, 1.0, 1.0, 1.0],
            border_linear: [0.0, 0.0, 8.0, 8.0],
            specular_linear: [0.0; 4],
        },
    ];
    let prims = [
        GpuPrimitive {
            rect_px: [0.0, 0.0, 16.0, 32.0],
            kind_flags_radius: PrimitiveKind::Image as u32,
            style_id: 0,
            clip_id: 0,
            payload: 0.0,
        },
        GpuPrimitive {
            rect_px: [16.0, 0.0, 16.0, 32.0],
            kind_flags_radius: PrimitiveKind::Image as u32,
            style_id: 1,
            clip_id: 0,
            payload: 0.0,
        },
    ];
    let splits = [
        Split::ImageAtlas {
            prim: 0,
            atlas: ext_id,
        },
        Split::ImageAtlas {
            prim: 1,
            atlas: AtlasTextureId::IMAGES,
        },
    ];
    let mixed_fx = GpuFrameEffects {
        layer_splits: &splits,
        ..GpuFrameEffects::EMPTY
    };
    let mixed = presenter
        .submit_frame_full(
            &GpuFrame {
                damage: FrameDamage::Full,
                prims: &prims,
                styles: &styles,
                atlas_uploads: &[],
                viewport: [32, 32],
                clear_color: Some([0.0, 0.0, 0.0, 1.0]),
                shaders: &[],
            },
            &[],
            &mixed_fx,
        )
        .expect("mixed scene3d + IMAGES 2D composite");
    assert!(mixed.hardware_dispatched);
    let fb = presenter
        .read_target_linear([32, 32])
        .expect("read mixed 2D composite");
    let left_px = fb[(16 * 32 + 8) as usize];
    assert!(
        left_px[0] < 0.02 && left_px[1] > 0.95 && left_px[2] > 0.95,
        "left half must sample cyan scene3d atlas, got {left_px:?}"
    );
    let right_px = fb[(16 * 32 + 24) as usize];
    let want_right = [
        srgb_to_linear_u8(17.0 / 255.0),
        srgb_to_linear_u8(42.0 / 255.0),
        srgb_to_linear_u8(99.0 / 255.0),
        1.0,
    ];
    for c in 0..4 {
        assert!(
            (right_px[c] - want_right[c]).abs() < 0.02,
            "right half channel {c} must sample seeded IMAGES atlas: got {right_px:?}, want {want_right:?}"
        );
    }

    let after_valid = presenter
        .read_atlas_rgba8(AtlasTextureId::IMAGES)
        .expect("IMAGES must remain intact alongside external scene3d target");
    assert_eq!(after_valid, seed_px);

    // Destroying target 41 releases ownership so `register_atlas` can reuse `ext_id`.
    presenter.destroy_scene3d_target(Scene3dTargetId(41));
    presenter
        .register_atlas(AtlasTextureDesc {
            id: ext_id,
            format: AtlasFormat::Rgba8Unorm,
            width: 8,
            height: 8,
            storage: false,
        })
        .expect("atlas ID must be reusable after destroy_scene3d_target");
}

#[test]
fn vulkan_scene3d_second_top_level_pass_resets_external_image_atlas() {
    let mut presenter = GpuPresenter::probe();
    if presenter.capabilities().backend != GpuActiveBackend::Vulkan {
        // silent-skip-ok: no Vulkan adapter on this host; MORF_REQUIRE_GPU=1 makes it a failure.
        assert!(
            std::env::var_os("MORF_REQUIRE_GPU").is_none(),
            "MORF_REQUIRE_GPU set but no Vulkan hardware adapter"
        );
        return;
    }

    // Seed `AtlasTextureId::IMAGES` with a distinct non-cyan color and initialize the 32x32 target.
    presenter
        .register_atlas(AtlasTextureDesc {
            id: AtlasTextureId::IMAGES,
            format: AtlasFormat::Rgba8Unorm,
            width: 8,
            height: 8,
            storage: false,
        })
        .expect("register IMAGES atlas");
    let seed_px = [17u8, 42, 99, 255].repeat(8 * 8);
    let upload = [AtlasUploadDesc {
        texture: AtlasTextureId::IMAGES,
        format: AtlasFormat::Rgba8Unorm,
        rect: AtlasUploadRect {
            x: 0,
            y: 0,
            width: 8,
            height: 8,
        },
        bytes_per_row: 8 * 4,
        bytes: &seed_px,
    }];
    presenter
        .submit_frame(&GpuFrame {
            damage: FrameDamage::Full,
            prims: &[],
            styles: &[],
            atlas_uploads: &upload,
            viewport: [32, 32],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        })
        .expect("seed IMAGES atlas and clear target");

    // Create an external scene3d target cleared to solid cyan (distinct from seeded IMAGES).
    let ext_id = AtlasTextureId(AtlasTextureId::SCENE3D_BASE.0 + 7);
    let target_id = Scene3dTargetId(47);
    presenter
        .create_scene3d_target(Scene3dTargetDesc {
            id: target_id,
            width: 32,
            height: 32,
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X1,
            depth: false,
            color_atlas_id: ext_id,
        })
        .expect("create external scene3d target");
    presenter
        .execute_scene3d_pass(&Scene3dPass {
            target: target_id,
            clear_color: Some([0.0, 1.0, 1.0, 1.0]),
            clear_depth: None,
            viewport: None,
            draws: &[],
        })
        .expect("clear scene3d target to cyan");

    // Build a single command stream with TWO explicit top-level render passes:
    // - Pass 1 binds `ext_id` and draws the left half (`prim 0`).
    // - Pass 2 opens a new top-level render pass WITHOUT `bind_image_atlas` and draws the right
    //   half (`prim 1`), which must sample `AtlasTextureId::IMAGES` rather than stale `ext_id`.
    let styles = [
        GpuStyle {
            fill_linear: [1.0, 1.0, 1.0, 1.0],
            border_linear: [0.0, 0.0, 32.0, 32.0],
            specular_linear: [0.0; 4],
        },
        GpuStyle {
            fill_linear: [1.0, 1.0, 1.0, 1.0],
            border_linear: [0.0, 0.0, 8.0, 8.0],
            specular_linear: [0.0; 4],
        },
    ];
    let prims = [
        GpuPrimitive {
            rect_px: [0.0, 0.0, 16.0, 32.0],
            kind_flags_radius: PrimitiveKind::Image as u32,
            style_id: 0,
            clip_id: 0,
            payload: 0.0,
        },
        GpuPrimitive {
            rect_px: [16.0, 0.0, 16.0, 32.0],
            kind_flags_radius: PrimitiveKind::Image as u32,
            style_id: 1,
            clip_id: 0,
            payload: 0.0,
        },
    ];

    let mut enc = morf_hal_native::CommandEncoder::with_capacity(16);
    {
        let mut pass1 = enc.begin_render_pass(1, [32, 32]).expect("begin pass 1");
        pass1.bind_pipeline(morf_hal_native::PipelineKind::Quad);
        pass1.set_scissor([0, 0, 32, 32]).expect("scissor 1");
        pass1.bind_image_atlas(ext_id);
        pass1.draw_instanced(6, 1, 0).expect("draw pass 1");
    }
    {
        let mut pass2 = enc.begin_render_pass(1, [32, 32]).expect("begin pass 2");
        pass2.bind_pipeline(morf_hal_native::PipelineKind::Quad);
        pass2.set_scissor([0, 0, 32, 32]).expect("scissor 2");
        pass2.draw_instanced(6, 1, 1).expect("draw pass 2");
    }
    let stream = enc.finish().expect("finish two-pass stream");

    let prim_len = prims.len() * 32;
    let style_off = prim_len.next_multiple_of(morf_hal_native::COMPUTE_SSBO_OFFSET_ALIGN);
    let style_len = styles.len() * 48;
    let total = style_off + style_len;

    let dev = presenter.vulkan_device_mut().expect("active Vulkan device");
    let slot = dev
        .ring_slot_mut_with_atlas(total, 0, 0)
        .expect("map staging ring");
    morf_gpu::glyph::write_prims(&prims, 0, &mut slot[..prim_len]);
    morf_gpu::glyph::write_styles(&styles, &mut slot[style_off..style_off + style_len]);

    dev.execute(
        &stream,
        [(0, prim_len), (style_off, style_len)],
        &[],
        &[],
        None,
        [32, 32],
        1.0,
        None,
        &[],
    )
    .expect("execute two-pass command stream");

    let fb = dev.read_target_linear().expect("read two-pass framebuffer");
    let left_px = fb[(16 * 32 + 8) as usize];
    assert!(
        left_px[0] < 0.02 && left_px[1] > 0.95 && left_px[2] > 0.95,
        "Pass 1 left half must sample bound cyan scene3d atlas, got {left_px:?}"
    );
    let right_px = fb[(16 * 32 + 24) as usize];
    let want_right = [
        srgb_to_linear_u8(17.0 / 255.0),
        srgb_to_linear_u8(42.0 / 255.0),
        srgb_to_linear_u8(99.0 / 255.0),
        1.0,
    ];
    for c in 0..4 {
        assert!(
            (right_px[c] - want_right[c]).abs() < 0.02,
            "Pass 2 right half channel {c} must reset to IMAGES (not stale scene3d atlas): got {right_px:?}, want {want_right:?}"
        );
    }

    presenter.destroy_scene3d_target(target_id);
}
