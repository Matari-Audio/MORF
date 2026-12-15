struct package_common_bindings_FrameUniforms {
    row_major float4x4 view_proj;
    row_major float4x4 inv_view_proj;
    float4 camera_pos_exposure;
    float4 sun_dir_intensity;
    float4 sun_color_ambient;
    float4 ibl_params;
    float4 viewport_time;
};

struct package_common_bindings_MaterialUniforms {
    float4 base_color_factor;
    float4 emissive_factor_ao;
    float4 pbr_params;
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

struct package_common_bindings_InstanceData {
    float4 model_row0_;
    float4 model_row1_;
    float4 model_row2_;
    float4 tint;
};

struct package_common_bindings_ModalMode {
    float4 wave_dir_freq;
    float4 amp_phase_damp;
    float4 displacement_axis;
};

struct VertexInput {
    float3 position : LOC0;
    float3 normal : LOC1;
    float4 tangent : LOC2;
    float2 uv : LOC3;
    uint instance_idx : SV_InstanceID;
};

struct VertexOutput {
    float4 clip_position : SV_Position;
    float3 world_pos : LOC0;
    float3 world_normal : LOC1;
    float4 world_tangent : LOC2;
    float2 uv : LOC3;
    float4 instance_tint : LOC4;
};

static const float PI = 3.1415927;
static const uint MAX_MODAL_MODES = 32u;

cbuffer frame : register(b0) { package_common_bindings_FrameUniforms frame; }
Texture2D<float4> ibl_irradiance : register(t0);
Texture2D<float4> ibl_prefilter : register(t1);
Texture2D<float4> brdf_lut : register(t2);
SamplerState linear_sampler : register(s0);
SamplerState clamp_sampler : register(s1);
cbuffer material : register(b1) { package_common_bindings_MaterialUniforms material; }
Texture2D<float4> albedo_tex : register(t4);
Texture2D<float4> normal_tex : register(t5);
Texture2D<float4> orm_tex : register(t6);
Texture2D<float4> emissive_tex : register(t7);
cbuffer draw : register(b2) { package_common_bindings_DrawConstants draw; }
ByteAddressBuffer instances : register(t8);
ByteAddressBuffer modal_modes : register(t9);

struct VertexOutput_vs_main {
    float3 world_pos : LOC0;
    float3 world_normal : LOC1;
    float4 world_tangent : LOC2;
    float2 uv : LOC3;
    float4 instance_tint : LOC4;
    float4 clip_position : SV_Position;
};

struct FragmentInput_fs_main {
    float3 world_pos_1 : LOC0;
    float3 world_normal_1 : LOC1;
    float4 world_tangent_1 : LOC2;
    float2 uv_1 : LOC3;
    float4 instance_tint_1 : LOC4;
    float4 clip_position_1 : SV_Position;
};

float3 package_common_bindings_2transform_affine_point(float4 row0_, float4 row1_, float4 row2_, float3 p)
{
    float4 hp = float4(p, 1.0);
    return float3(dot(row0_, hp), dot(row1_, hp), dot(row2_, hp));
}

float3 package_common_bindings_2transform_affine_dir(float4 row0_1, float4 row1_1, float4 row2_1, float3 v)
{
    return float3(dot(row0_1.xyz, v), dot(row1_1.xyz, v), dot(row2_1.xyz, v));
}

float distribution_ggx(float n_dot_h, float roughness)
{
    float a = (roughness * roughness);
    float a2_ = (a * a);
    float denom = (((n_dot_h * n_dot_h) * (a2_ - 1.0)) + 1.0);
    return (a2_ / max(((PI * denom) * denom), 1e-5));
}

float geometry_smith_ggx(float n_dot_v, float n_dot_l, float roughness_1)
{
    float r = (roughness_1 + 1.0);
    float k = ((r * r) * 0.125);
    float ggx_v = (n_dot_v / max(((n_dot_v * (1.0 - k)) + k), 1e-5));
    float ggx_l = (n_dot_l / max(((n_dot_l * (1.0 - k)) + k), 1e-5));
    return (ggx_v * ggx_l);
}

float3 fresnel_schlick(float cos_theta, float3 f0_)
{
    float clamped = clamp((1.0 - cos_theta), 0.0, 1.0);
    float p2_ = (clamped * clamped);
    return (f0_ + (((1.0).xxx - f0_) * ((p2_ * p2_) * clamped)));
}

float3 fresnel_schlick_roughness(float cos_theta_1, float3 f0_1, float roughness_2)
{
    float clamped_1 = clamp((1.0 - cos_theta_1), 0.0, 1.0);
    float p2_1 = (clamped_1 * clamped_1);
    float3 max_f = max(((1.0 - roughness_2)).xxx, f0_1);
    return (f0_1 + ((max_f - f0_1) * ((p2_1 * p2_1) * clamped_1)));
}

float2 dir_to_equirect_uv(float3 d)
{
    float u = ((atan2(d.z, d.x) / 6.2831855) + 0.5);
    float v_1 = (acos(clamp(d.y, -1.0, 1.0)) / PI);
    return float2(u, v_1);
}

uint naga_f2u32(float value) {
    return uint(clamp(value, 0.0, 4294967000.0));
}

package_common_bindings_ModalMode Constructpackage_common_bindings_ModalMode(float4 arg0, float4 arg1, float4 arg2) {
    package_common_bindings_ModalMode ret = (package_common_bindings_ModalMode)0;
    ret.wave_dir_freq = arg0;
    ret.amp_phase_damp = arg1;
    ret.displacement_axis = arg2;
    return ret;
}

package_common_bindings_InstanceData Constructpackage_common_bindings_InstanceData(float4 arg0, float4 arg1, float4 arg2, float4 arg3) {
    package_common_bindings_InstanceData ret = (package_common_bindings_InstanceData)0;
    ret.model_row0_ = arg0;
    ret.model_row1_ = arg1;
    ret.model_row2_ = arg2;
    ret.tint = arg3;
    return ret;
}

VertexOutput_vs_main vs_main(VertexInput in_)
{
    float3 local_pos = (float3)0;
    float3 local_normal = (float3)0;
    bool local = (bool)0;
    float3 displacement = float3(0.0, 0.0, 0.0);
    float3 normal_delta = float3(0.0, 0.0, 0.0);
    uint i = 0u;
    VertexOutput out_ = (VertexOutput)0;

    local_pos = in_.position;
    local_normal = in_.normal;
    float _e8 = draw.modal_params.x;
    uint mode_count = min(naga_f2u32(max(_e8, 0.0)), MAX_MODAL_MODES);
    float modal_time = draw.modal_params.y;
    float amp_scale = draw.modal_params.z;
    if ((mode_count > 0u)) {
        local = (amp_scale > 0.0);
    } else {
        local = false;
    }
    bool _e29 = local;
    if (_e29) {
        float radius_sq = dot(in_.position, in_.position);
        uint2 loop_bound = uint2(4294967295u, 4294967295u);
        bool loop_init = true;
        while(true) {
            if (all(loop_bound == uint2(0u, 0u))) { break; }
            loop_bound -= uint2(loop_bound.y == 0u, 1u);
            if (!loop_init) {
                uint _e100 = i;
                i = (_e100 + 1u);
            }
            loop_init = false;
            uint _e45 = i;
            if ((_e45 < mode_count)) {
            } else {
                break;
            }
            {
                uint _e48 = i;
                package_common_bindings_ModalMode mode = Constructpackage_common_bindings_ModalMode(asfloat(modal_modes.Load4(_e48*48+0)), asfloat(modal_modes.Load4(_e48*48+16)), asfloat(modal_modes.Load4(_e48*48+32)));
                float spatial_phase = dot(in_.position, mode.wave_dir_freq.xyz);
                float phase = ((spatial_phase + (mode.wave_dir_freq.w * modal_time)) + mode.amp_phase_damp.y);
                float env = (exp((-(max(mode.amp_phase_damp.z, 0.0)) * max(modal_time, 0.0))) * exp((-(max(mode.amp_phase_damp.w, 0.0)) * radius_sq)));
                float amp = ((mode.amp_phase_damp.x * amp_scale) * env);
                float3 _e83 = displacement;
                displacement = (_e83 + (mode.displacement_axis.xyz * (sin(phase) * amp)));
                float3 _e90 = normal_delta;
                normal_delta = (_e90 + (mode.wave_dir_freq.xyz * ((cos(phase) * amp) * mode.displacement_axis.w)));
            }
        }
        float3 _e103 = local_pos;
        float3 _e104 = displacement;
        local_pos = (_e103 + _e104);
        float3 _e106 = local_normal;
        float3 _e107 = normal_delta;
        local_normal = normalize((_e106 - _e107));
    }
    float _e114 = draw.modal_params.w;
    uint inst_index = (in_.instance_idx + naga_f2u32(max(_e114, 0.0)));
    package_common_bindings_InstanceData inst = Constructpackage_common_bindings_InstanceData(asfloat(instances.Load4(inst_index*64+0)), asfloat(instances.Load4(inst_index*64+16)), asfloat(instances.Load4(inst_index*64+32)), asfloat(instances.Load4(inst_index*64+48)));
    float3 _e125 = local_pos;
    const float3 _e126 = package_common_bindings_2transform_affine_point(inst.model_row0_, inst.model_row1_, inst.model_row2_, _e125);
    float4 _e129 = draw.model_row0_;
    float4 _e132 = draw.model_row1_;
    float4 _e135 = draw.model_row2_;
    const float3 _e136 = package_common_bindings_2transform_affine_point(_e129, _e132, _e135, _e126);
    float3 _e140 = local_normal;
    const float3 _e141 = package_common_bindings_2transform_affine_dir(inst.model_row0_, inst.model_row1_, inst.model_row2_, _e140);
    float4 _e144 = draw.model_row0_;
    float4 _e147 = draw.model_row1_;
    float4 _e150 = draw.model_row2_;
    const float3 _e151 = package_common_bindings_2transform_affine_dir(_e144, _e147, _e150, _e141);
    float3 world_n = normalize(_e151);
    const float3 _e158 = package_common_bindings_2transform_affine_dir(inst.model_row0_, inst.model_row1_, inst.model_row2_, in_.tangent.xyz);
    float4 _e161 = draw.model_row0_;
    float4 _e164 = draw.model_row1_;
    float4 _e167 = draw.model_row2_;
    const float3 _e168 = package_common_bindings_2transform_affine_dir(_e161, _e164, _e167, _e158);
    float3 world_t = normalize(_e168);
    float4x4 _e174 = frame.view_proj;
    out_.clip_position = mul(float4(_e136, 1.0), _e174);
    out_.world_pos = _e136;
    out_.world_normal = world_n;
    out_.world_tangent = float4(world_t, in_.tangent.w);
    out_.uv = in_.uv;
    float4 _e190 = draw.color_tint;
    out_.instance_tint = (inst.tint * _e190);
    VertexOutput _e192 = out_;
    const VertexOutput vertexoutput = _e192;
    const VertexOutput_vs_main vertexoutput_1 = { vertexoutput.world_pos, vertexoutput.world_normal, vertexoutput.world_tangent, vertexoutput.uv, vertexoutput.instance_tint, vertexoutput.clip_position };
    return vertexoutput_1;
}

float4 fs_main(FragmentInput_fs_main fragmentinput_fs_main) : SV_Target0
{
    VertexOutput in_1 = { float4(fragmentinput_fs_main.clip_position_1.xyz, 1.0 / fragmentinput_fs_main.clip_position_1.w), fragmentinput_fs_main.world_pos_1, fragmentinput_fs_main.world_normal_1, fragmentinput_fs_main.world_tangent_1, fragmentinput_fs_main.uv_1, fragmentinput_fs_main.instance_tint_1 };
    float4 albedo_sample = albedo_tex.Sample(linear_sampler, in_1.uv);
    float4 orm_sample = orm_tex.Sample(linear_sampler, in_1.uv);
    float4 _e12 = normal_tex.Sample(linear_sampler, in_1.uv);
    float3 normal_sample = ((_e12.xyz * 2.0) - (1.0).xxx);
    float4 _e22 = emissive_tex.Sample(linear_sampler, in_1.uv);
    float3 emissive_sample = _e22.xyz;
    float4 _e27 = material.base_color_factor;
    float3 base_color = ((albedo_sample.xyz * _e27.xyz) * in_1.instance_tint.xyz);
    float _e37 = material.base_color_factor.w;
    float alpha = ((albedo_sample.w * _e37) * in_1.instance_tint.w);
    float _e46 = material.emissive_factor_ao.w;
    float ao = lerp(1.0, orm_sample.x, clamp(_e46, 0.0, 1.0));
    float _e56 = material.pbr_params.y;
    float roughness_3 = clamp((orm_sample.y * _e56), 0.04, 1.0);
    float _e65 = material.pbr_params.x;
    float metallic = clamp((orm_sample.z * _e65), 0.0, 1.0);
    float3 n_geo = normalize(in_1.world_normal);
    float3 t_ortho = normalize((in_1.world_tangent.xyz - (n_geo * dot(n_geo, in_1.world_tangent.xyz))));
    float3 b_ortho = (cross(n_geo, t_ortho) * in_1.world_tangent.w);
    float n_scale = material.pbr_params.z;
    float3 n_ts = normalize(float3((normal_sample.x * n_scale), (normal_sample.y * n_scale), normal_sample.z));
    float3 n = normalize((((t_ortho * n_ts.x) + (b_ortho * n_ts.y)) + (n_geo * n_ts.z)));
    float4 _e106 = frame.camera_pos_exposure;
    float3 v_2 = normalize((_e106.xyz - in_1.world_pos));
    float4 _e113 = frame.sun_dir_intensity;
    float3 l = normalize(-(_e113.xyz));
    float3 h = normalize((v_2 + l));
    float n_dot_v_1 = max(dot(n, v_2), 0.0001);
    float n_dot_l_1 = max(dot(n, l), 0.0);
    float n_dot_h_1 = max(dot(n, h), 0.0);
    float h_dot_v = max(dot(h, v_2), 0.0);
    float3 f0_2 = lerp((0.04).xxx, base_color, metallic);
    const float _e134 = distribution_ggx(n_dot_h_1, roughness_3);
    const float _e135 = geometry_smith_ggx(n_dot_v_1, n_dot_l_1, roughness_3);
    const float3 _e136 = fresnel_schlick(h_dot_v, f0_2);
    float3 spec_direct = (((_e134 * _e135) * _e136) / (max(((4.0 * n_dot_v_1) * n_dot_l_1), 0.0001)).xxx);
    float3 kd_direct = (((1.0).xxx - _e136) * (1.0 - metallic));
    float4 _e154 = frame.sun_color_ambient;
    float _e159 = frame.sun_dir_intensity.w;
    float3 radiance = (_e154.xyz * _e159);
    float3 direct = ((((kd_direct * (base_color / (3.1415927).xxx)) + spec_direct) * radiance) * n_dot_l_1);
    float3 r_1 = reflect(-(v_2), n);
    float _e173 = frame.ibl_params.x;
    float max_mip = max(_e173, 0.0);
    float ibl_intensity = frame.ibl_params.y;
    const float2 _e182 = dir_to_equirect_uv(n);
    float4 _e183 = ibl_irradiance.Sample(linear_sampler, _e182);
    float3 irradiance = _e183.xyz;
    const float2 _e187 = dir_to_equirect_uv(r_1);
    float4 _e189 = ibl_prefilter.SampleLevel(linear_sampler, _e187, (roughness_3 * max_mip));
    float3 prefiltered = _e189.xyz;
    float4 _e194 = brdf_lut.Sample(clamp_sampler, float2(n_dot_v_1, roughness_3));
    float2 brdf = _e194.xy;
    const float3 _e196 = fresnel_schlick_roughness(n_dot_v_1, f0_2, roughness_3);
    float3 kd_ibl = (((1.0).xxx - _e196) * (1.0 - metallic));
    float3 diffuse_ibl = ((irradiance * base_color) * kd_ibl);
    float3 spec_ibl = (prefiltered * ((_e196 * brdf.x) + (brdf.y).xxx));
    float3 ambient = (((diffuse_ibl + spec_ibl) * ao) * ibl_intensity);
    float4 _e216 = material.emissive_factor_ao;
    float3 emissive = (emissive_sample * _e216.xyz);
    float _e224 = frame.camera_pos_exposure.w;
    float3 hdr_color = (((direct + ambient) + emissive) * max(_e224, 0.001));
    return float4(hdr_color, alpha);
}
