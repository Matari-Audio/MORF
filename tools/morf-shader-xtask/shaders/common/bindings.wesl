// Shared 3D scene structs and affine math helpers for MORF scene3d shaders.
// All uniform and storage structs use explicit 16-byte vector alignment so
// Vulkan SPIR-V, Direct3D 11 HLSL SM 5.0, and Metal 2.1 share identical layouts.

struct FrameUniforms {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    camera_pos_exposure: vec4<f32>,
    sun_dir_intensity: vec4<f32>,
    sun_color_ambient: vec4<f32>,
    ibl_params: vec4<f32>,
    viewport_time: vec4<f32>,
}

struct MaterialUniforms {
    base_color_factor: vec4<f32>,
    emissive_factor_ao: vec4<f32>,
    // x = metallic, y = roughness, z = normal_scale, w = alpha_cutoff
    pbr_params: vec4<f32>,
}

// @group(2) @binding(0) Draw constants: strictly <= 128 bytes (7 * 16 = 112 B).
struct DrawConstants {
    model_row0: vec4<f32>,
    model_row1: vec4<f32>,
    model_row2: vec4<f32>,
    color_tint: vec4<f32>,
    // x = mode_count, y = time, z = amplitude_scale, w = instance_base
    modal_params: vec4<f32>,
    extra_params: vec4<f32>,
    flags: vec4<u32>,
}

// @group(2) @binding(1) Per-instance transform and color tint (64 B).
struct InstanceData {
    model_row0: vec4<f32>,
    model_row1: vec4<f32>,
    model_row2: vec4<f32>,
    tint: vec4<f32>,
}

// @group(2) @binding(2) Read-only modal eigenmode descriptor (48 B).
struct ModalMode {
    // xyz = spatial wave vector, w = angular frequency (rad/s)
    wave_dir_freq: vec4<f32>,
    // x = amplitude, y = phase offset, z = temporal damping, w = radial falloff
    amp_phase_damp: vec4<f32>,
    // xyz = unit displacement axis, w = normal perturbation weight
    displacement_axis: vec4<f32>,
}

fn transform_affine_point(
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    p: vec3<f32>,
) -> vec3<f32> {
    let hp = vec4<f32>(p, 1.0);
    return vec3<f32>(dot(row0, hp), dot(row1, hp), dot(row2, hp));
}

fn transform_affine_dir(
    row0: vec4<f32>,
    row1: vec4<f32>,
    row2: vec4<f32>,
    v: vec3<f32>,
) -> vec3<f32> {
    return vec3<f32>(dot(row0.xyz, v), dot(row1.xyz, v), dot(row2.xyz, v));
}
