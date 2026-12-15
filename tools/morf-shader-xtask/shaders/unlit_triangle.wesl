// Minimal 3D unlit vertex-colored shader for cross-API HAL smoke tests.
// Uses Reverse-Z [0, 1] clip-space depth and the fixed 3D binding contract:
//   @group(0) @binding(0) -> FrameUniforms (D3D11 b0, Metal buffer(0), Vulkan set=0 binding=0)
//   @group(2) @binding(0) -> DrawConstants (D3D11 b2, Metal buffer(2), Vulkan set=2 binding=0)

import package::common::bindings::{
    DrawConstants,
    FrameUniforms,
    transform_affine_point,
};

@group(0) @binding(0)
var<uniform> frame: FrameUniforms;

@group(2) @binding(0)
var<uniform> draw: DrawConstants;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var out: VertexOutput;
    let world_pos = transform_affine_point(
        draw.model_row0,
        draw.model_row1,
        draw.model_row2,
        in.position,
    );
    out.clip_position = frame.view_proj * vec4<f32>(world_pos, 1.0);
    out.color = in.color * draw.color_tint;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    return in.color;
}
