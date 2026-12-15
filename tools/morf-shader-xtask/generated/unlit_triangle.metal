// language: metal2.1
#include <metal_stdlib>
#include <simd/simd.h>

using metal::uint;

struct package_common_bindings_FrameUniforms {
    metal::float4x4 view_proj;
    metal::float4x4 inv_view_proj;
    metal::float4 camera_pos_exposure;
    metal::float4 sun_dir_intensity;
    metal::float4 sun_color_ambient;
    metal::float4 ibl_params;
    metal::float4 viewport_time;
};
struct package_common_bindings_DrawConstants {
    metal::float4 model_row0_;
    metal::float4 model_row1_;
    metal::float4 model_row2_;
    metal::float4 color_tint;
    metal::float4 modal_params;
    metal::float4 extra_params;
    metal::uint4 flags;
};
struct VertexInput {
    metal::float3 position;
    metal::float4 color;
};
struct VertexOutput {
    metal::float4 clip_position;
    metal::float4 color;
};

metal::float3 package_common_bindings_2transform_affine_point(
    metal::float4 row0_,
    metal::float4 row1_,
    metal::float4 row2_,
    metal::float3 p
) {
    metal::float4 hp = metal::float4(p, 1.0);
    return metal::float3(metal::dot(row0_, hp), metal::dot(row1_, hp), metal::dot(row2_, hp));
}

struct vs_mainInput {
    metal::float3 position [[attribute(0)]];
    metal::float4 color [[attribute(1)]];
};
struct vs_mainOutput {
    metal::float4 clip_position [[position]];
    metal::float4 color [[user(loc0), center_perspective]];
};
vertex vs_mainOutput vs_main(
  vs_mainInput varyings [[stage_in]]
, constant package_common_bindings_FrameUniforms& frame [[buffer(0)]]
, constant package_common_bindings_DrawConstants& draw [[buffer(2)]]
) {
    const VertexInput in = { varyings.position, varyings.color };
    VertexOutput out = {};
    metal::float4 _e4 = draw.model_row0_;
    metal::float4 _e7 = draw.model_row1_;
    metal::float4 _e10 = draw.model_row2_;
    metal::float3 _e12 = package_common_bindings_2transform_affine_point(_e4, _e7, _e10, in.position);
    metal::float4x4 _e16 = frame.view_proj;
    out.clip_position = _e16 * metal::float4(_e12, 1.0);
    metal::float4 _e24 = draw.color_tint;
    out.color = in.color * _e24;
    VertexOutput _e26 = out;
    const auto _tmp = _e26;
    return vs_mainOutput { _tmp.clip_position, _tmp.color };
}


struct fs_mainInput {
    metal::float4 color [[user(loc0), center_perspective]];
};
struct fs_mainOutput {
    metal::float4 member_1 [[color(0)]];
};
fragment fs_mainOutput fs_main(
  fs_mainInput varyings_1 [[stage_in]]
, metal::float4 clip_position [[position]]
) {
    const VertexOutput in_1 = { clip_position, varyings_1.color };
    return fs_mainOutput { in_1.color };
}
