struct package_common_bindings_FrameUniforms {
    row_major float4x4 view_proj;
    row_major float4x4 inv_view_proj;
    float4 camera_pos_exposure;
    float4 sun_dir_intensity;
    float4 sun_color_ambient;
    float4 ibl_params;
    float4 viewport_time;
};

struct package_common_bindings_DrawConstants {
    float4 model_row0_;
    float4 model_row1_;
    float4 model_row2_;
    float4 color_tint;
    float4 modal_params;
    float4 extra_params;
    uint4 flags;
};

struct VertexInput {
    float3 position : LOC0;
    float4 color : LOC1;
};

struct VertexOutput {
    float4 clip_position : SV_Position;
    float4 color : LOC0;
};

cbuffer frame : register(b0) { package_common_bindings_FrameUniforms frame; }
cbuffer draw : register(b2) { package_common_bindings_DrawConstants draw; }

struct VertexOutput_vs_main {
    float4 color : LOC0;
    float4 clip_position : SV_Position;
};

struct FragmentInput_fs_main {
    float4 color_1 : LOC0;
    float4 clip_position_1 : SV_Position;
};

float3 package_common_bindings_2transform_affine_point(float4 row0_, float4 row1_, float4 row2_, float3 p)
{
    float4 hp = float4(p, 1.0);
    return float3(dot(row0_, hp), dot(row1_, hp), dot(row2_, hp));
}

VertexOutput_vs_main vs_main(VertexInput in_)
{
    VertexOutput out_ = (VertexOutput)0;

    float4 _e4 = draw.model_row0_;
    float4 _e7 = draw.model_row1_;
    float4 _e10 = draw.model_row2_;
    const float3 _e12 = package_common_bindings_2transform_affine_point(_e4, _e7, _e10, in_.position);
    float4x4 _e16 = frame.view_proj;
    out_.clip_position = mul(float4(_e12, 1.0), _e16);
    float4 _e24 = draw.color_tint;
    out_.color = (in_.color * _e24);
    VertexOutput _e26 = out_;
    const VertexOutput vertexoutput = _e26;
    const VertexOutput_vs_main vertexoutput_1 = { vertexoutput.color, vertexoutput.clip_position };
    return vertexoutput_1;
}

float4 fs_main(FragmentInput_fs_main fragmentinput_fs_main) : SV_Target0
{
    VertexOutput in_1 = { float4(fragmentinput_fs_main.clip_position_1.xyz, 1.0 / fragmentinput_fs_main.clip_position_1.w), fragmentinput_fs_main.color_1 };
    return in_1.color;
}
