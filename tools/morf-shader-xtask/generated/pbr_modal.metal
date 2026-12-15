// language: metal2.1
#include <metal_stdlib>
#include <simd/simd.h>

using metal::uint;

struct _mslBufferSizes {
    uint size12;
    uint size13;
};

struct package_common_bindings_FrameUniforms {
    metal::float4x4 view_proj;
    metal::float4x4 inv_view_proj;
    metal::float4 camera_pos_exposure;
    metal::float4 sun_dir_intensity;
    metal::float4 sun_color_ambient;
    metal::float4 ibl_params;
    metal::float4 viewport_time;
};
struct package_common_bindings_MaterialUniforms {
    metal::float4 base_color_factor;
    metal::float4 emissive_factor_ao;
    metal::float4 pbr_params;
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
struct package_common_bindings_InstanceData {
    metal::float4 model_row0_;
    metal::float4 model_row1_;
    metal::float4 model_row2_;
    metal::float4 tint;
};
typedef package_common_bindings_InstanceData type_7[1];
struct package_common_bindings_ModalMode {
    metal::float4 wave_dir_freq;
    metal::float4 amp_phase_damp;
    metal::float4 displacement_axis;
};
typedef package_common_bindings_ModalMode type_8[1];
struct VertexInput {
    metal::float3 position;
    metal::float3 normal;
    metal::float4 tangent;
    metal::float2 uv;
    uint instance_idx;
    char _pad5[4];
};
struct VertexOutput {
    metal::float4 clip_position;
    metal::float3 world_pos;
    metal::float3 world_normal;
    metal::float4 world_tangent;
    metal::float2 uv;
    char _pad5[8];
    metal::float4 instance_tint;
};
constant float PI = 3.1415927;
constant uint MAX_MODAL_MODES = 32u;

metal::float3 package_common_bindings_2transform_affine_point(
    metal::float4 row0_,
    metal::float4 row1_,
    metal::float4 row2_,
    metal::float3 p
) {
    metal::float4 hp = metal::float4(p, 1.0);
    return metal::float3(metal::dot(row0_, hp), metal::dot(row1_, hp), metal::dot(row2_, hp));
}

metal::float3 package_common_bindings_2transform_affine_dir(
    metal::float4 row0_1,
    metal::float4 row1_1,
    metal::float4 row2_1,
    metal::float3 v
) {
    return metal::float3(metal::dot(row0_1.xyz, v), metal::dot(row1_1.xyz, v), metal::dot(row2_1.xyz, v));
}

float distribution_ggx(
    float n_dot_h,
    float roughness
) {
    float a = roughness * roughness;
    float a2_ = a * a;
    float denom = ((n_dot_h * n_dot_h) * (a2_ - 1.0)) + 1.0;
    return a2_ / metal::max((PI * denom) * denom, 0.00001);
}

float geometry_smith_ggx(
    float n_dot_v,
    float n_dot_l,
    float roughness_1
) {
    float r = roughness_1 + 1.0;
    float k = (r * r) * 0.125;
    float ggx_v = n_dot_v / metal::max((n_dot_v * (1.0 - k)) + k, 0.00001);
    float ggx_l = n_dot_l / metal::max((n_dot_l * (1.0 - k)) + k, 0.00001);
    return ggx_v * ggx_l;
}

metal::float3 fresnel_schlick(
    float cos_theta,
    metal::float3 f0_
) {
    float clamped = metal::clamp(1.0 - cos_theta, 0.0, 1.0);
    float p2_ = clamped * clamped;
    return f0_ + ((metal::float3(1.0) - f0_) * ((p2_ * p2_) * clamped));
}

metal::float3 fresnel_schlick_roughness(
    float cos_theta_1,
    metal::float3 f0_1,
    float roughness_2
) {
    float clamped_1 = metal::clamp(1.0 - cos_theta_1, 0.0, 1.0);
    float p2_1 = clamped_1 * clamped_1;
    metal::float3 max_f = metal::max(metal::float3(1.0 - roughness_2), f0_1);
    return f0_1 + ((max_f - f0_1) * ((p2_1 * p2_1) * clamped_1));
}

metal::float2 dir_to_equirect_uv(
    metal::float3 d
) {
    float u = (metal::atan2(d.z, d.x) / 6.2831855) + 0.5;
    float v_1 = metal::acos(metal::clamp(d.y, -1.0, 1.0)) / PI;
    return metal::float2(u, v_1);
}
uint naga_f2u32(float value) {
    return static_cast<uint>(metal::clamp(value, 0.0, 4294967000.0));
}


struct vs_mainInput {
    metal::float3 position [[attribute(0)]];
    metal::float3 normal [[attribute(1)]];
    metal::float4 tangent [[attribute(2)]];
    metal::float2 uv [[attribute(3)]];
};
struct vs_mainOutput {
    metal::float4 clip_position [[position]];
    metal::float3 world_pos [[user(loc0), center_perspective]];
    metal::float3 world_normal [[user(loc1), center_perspective]];
    metal::float4 world_tangent [[user(loc2), center_perspective]];
    metal::float2 uv [[user(loc3), center_perspective]];
    metal::float4 instance_tint [[user(loc4), center_perspective]];
};
vertex vs_mainOutput vs_main(
  vs_mainInput varyings [[stage_in]]
, uint instance_idx [[instance_id]]
, constant package_common_bindings_FrameUniforms& frame [[buffer(0)]]
, constant package_common_bindings_DrawConstants& draw [[buffer(2)]]
, device type_7 const& instances [[buffer(8)]]
, device type_8 const& modal_modes [[buffer(9)]]
, constant _mslBufferSizes& _buffer_sizes [[buffer(30)]]
) {
    const VertexInput in = { varyings.position, varyings.normal, varyings.tangent, varyings.uv, instance_idx };
    metal::float3 local_pos = {};
    metal::float3 local_normal = {};
    bool local = {};
    metal::float3 displacement = metal::float3(0.0, 0.0, 0.0);
    metal::float3 normal_delta = metal::float3(0.0, 0.0, 0.0);
    uint i = 0u;
    VertexOutput out = {};
    local_pos = in.position;
    local_normal = in.normal;
    float _e8 = draw.modal_params.x;
    uint mode_count = metal::min(naga_f2u32(metal::max(_e8, 0.0)), MAX_MODAL_MODES);
    float modal_time = draw.modal_params.y;
    float amp_scale = draw.modal_params.z;
    if (mode_count > 0u) {
        local = amp_scale > 0.0;
    } else {
        local = false;
    }
    bool _e29 = local;
    if (_e29) {
        float radius_sq = metal::dot(in.position, in.position);
        uint2 loop_bound = uint2(4294967295u);
        bool loop_init = true;
        while(true) {
            if (metal::all(loop_bound == uint2(0u))) { break; }
            loop_bound -= uint2(loop_bound.y == 0u, 1u);
            if (!loop_init) {
                uint _e100 = i;
                i = _e100 + 1u;
            }
            loop_init = false;
            uint _e45 = i;
            if (_e45 < mode_count) {
            } else {
                break;
            }
            {
                uint _e48 = i;
                package_common_bindings_ModalMode mode = modal_modes[_e48];
                float spatial_phase = metal::dot(in.position, mode.wave_dir_freq.xyz);
                float phase = (spatial_phase + (mode.wave_dir_freq.w * modal_time)) + mode.amp_phase_damp.y;
                float env = metal::exp(-(metal::max(mode.amp_phase_damp.z, 0.0)) * metal::max(modal_time, 0.0)) * metal::exp(-(metal::max(mode.amp_phase_damp.w, 0.0)) * radius_sq);
                float amp = (mode.amp_phase_damp.x * amp_scale) * env;
                metal::float3 _e83 = displacement;
                displacement = _e83 + (mode.displacement_axis.xyz * (metal::sin(phase) * amp));
                metal::float3 _e90 = normal_delta;
                normal_delta = _e90 + (mode.wave_dir_freq.xyz * ((metal::cos(phase) * amp) * mode.displacement_axis.w));
            }
        }
        metal::float3 _e103 = local_pos;
        metal::float3 _e104 = displacement;
        local_pos = _e103 + _e104;
        metal::float3 _e106 = local_normal;
        metal::float3 _e107 = normal_delta;
        local_normal = metal::normalize(_e106 - _e107);
    }
    float _e114 = draw.modal_params.w;
    uint inst_index = in.instance_idx + naga_f2u32(metal::max(_e114, 0.0));
    package_common_bindings_InstanceData inst = instances[inst_index];
    metal::float3 _e125 = local_pos;
    metal::float3 _e126 = package_common_bindings_2transform_affine_point(inst.model_row0_, inst.model_row1_, inst.model_row2_, _e125);
    metal::float4 _e129 = draw.model_row0_;
    metal::float4 _e132 = draw.model_row1_;
    metal::float4 _e135 = draw.model_row2_;
    metal::float3 _e136 = package_common_bindings_2transform_affine_point(_e129, _e132, _e135, _e126);
    metal::float3 _e140 = local_normal;
    metal::float3 _e141 = package_common_bindings_2transform_affine_dir(inst.model_row0_, inst.model_row1_, inst.model_row2_, _e140);
    metal::float4 _e144 = draw.model_row0_;
    metal::float4 _e147 = draw.model_row1_;
    metal::float4 _e150 = draw.model_row2_;
    metal::float3 _e151 = package_common_bindings_2transform_affine_dir(_e144, _e147, _e150, _e141);
    metal::float3 world_n = metal::normalize(_e151);
    metal::float3 _e158 = package_common_bindings_2transform_affine_dir(inst.model_row0_, inst.model_row1_, inst.model_row2_, in.tangent.xyz);
    metal::float4 _e161 = draw.model_row0_;
    metal::float4 _e164 = draw.model_row1_;
    metal::float4 _e167 = draw.model_row2_;
    metal::float3 _e168 = package_common_bindings_2transform_affine_dir(_e161, _e164, _e167, _e158);
    metal::float3 world_t = metal::normalize(_e168);
    metal::float4x4 _e174 = frame.view_proj;
    out.clip_position = _e174 * metal::float4(_e136, 1.0);
    out.world_pos = _e136;
    out.world_normal = world_n;
    out.world_tangent = metal::float4(world_t, in.tangent.w);
    out.uv = in.uv;
    metal::float4 _e190 = draw.color_tint;
    out.instance_tint = inst.tint * _e190;
    VertexOutput _e192 = out;
    const auto _tmp = _e192;
    return vs_mainOutput { _tmp.clip_position, _tmp.world_pos, _tmp.world_normal, _tmp.world_tangent, _tmp.uv, _tmp.instance_tint };
}


struct fs_mainInput {
    metal::float3 world_pos [[user(loc0), center_perspective]];
    metal::float3 world_normal [[user(loc1), center_perspective]];
    metal::float4 world_tangent [[user(loc2), center_perspective]];
    metal::float2 uv [[user(loc3), center_perspective]];
    metal::float4 instance_tint [[user(loc4), center_perspective]];
};
struct fs_mainOutput {
    metal::float4 member_1 [[color(0)]];
};
fragment fs_mainOutput fs_main(
  fs_mainInput varyings_1 [[stage_in]]
, metal::float4 clip_position [[position]]
, constant package_common_bindings_FrameUniforms& frame [[buffer(0)]]
, metal::texture2d<float, metal::access::sample> ibl_irradiance [[texture(0)]]
, metal::texture2d<float, metal::access::sample> ibl_prefilter [[texture(1)]]
, metal::texture2d<float, metal::access::sample> brdf_lut [[texture(2)]]
, metal::sampler linear_sampler [[sampler(0)]]
, metal::sampler clamp_sampler [[sampler(1)]]
, constant package_common_bindings_MaterialUniforms& material [[buffer(1)]]
, metal::texture2d<float, metal::access::sample> albedo_tex [[texture(4)]]
, metal::texture2d<float, metal::access::sample> normal_tex [[texture(5)]]
, metal::texture2d<float, metal::access::sample> orm_tex [[texture(6)]]
, metal::texture2d<float, metal::access::sample> emissive_tex [[texture(7)]]
) {
    const VertexOutput in_1 = { clip_position, varyings_1.world_pos, varyings_1.world_normal, varyings_1.world_tangent, varyings_1.uv, {}, varyings_1.instance_tint };
    metal::float4 albedo_sample = albedo_tex.sample(linear_sampler, in_1.uv);
    metal::float4 orm_sample = orm_tex.sample(linear_sampler, in_1.uv);
    metal::float4 _e12 = normal_tex.sample(linear_sampler, in_1.uv);
    metal::float3 normal_sample = (_e12.xyz * 2.0) - metal::float3(1.0);
    metal::float4 _e22 = emissive_tex.sample(linear_sampler, in_1.uv);
    metal::float3 emissive_sample = _e22.xyz;
    metal::float4 _e27 = material.base_color_factor;
    metal::float3 base_color = (albedo_sample.xyz * _e27.xyz) * in_1.instance_tint.xyz;
    float _e37 = material.base_color_factor.w;
    float alpha = (albedo_sample.w * _e37) * in_1.instance_tint.w;
    float _e46 = material.emissive_factor_ao.w;
    float ao = metal::mix(1.0, orm_sample.x, metal::clamp(_e46, 0.0, 1.0));
    float _e56 = material.pbr_params.y;
    float roughness_3 = metal::clamp(orm_sample.y * _e56, 0.04, 1.0);
    float _e65 = material.pbr_params.x;
    float metallic = metal::clamp(orm_sample.z * _e65, 0.0, 1.0);
    metal::float3 n_geo = metal::normalize(in_1.world_normal);
    metal::float3 t_ortho = metal::normalize(in_1.world_tangent.xyz - (n_geo * metal::dot(n_geo, in_1.world_tangent.xyz)));
    metal::float3 b_ortho = metal::cross(n_geo, t_ortho) * in_1.world_tangent.w;
    float n_scale = material.pbr_params.z;
    metal::float3 n_ts = metal::normalize(metal::float3(normal_sample.x * n_scale, normal_sample.y * n_scale, normal_sample.z));
    metal::float3 n = metal::normalize(((t_ortho * n_ts.x) + (b_ortho * n_ts.y)) + (n_geo * n_ts.z));
    metal::float4 _e106 = frame.camera_pos_exposure;
    metal::float3 v_2 = metal::normalize(_e106.xyz - in_1.world_pos);
    metal::float4 _e113 = frame.sun_dir_intensity;
    metal::float3 l = metal::normalize(-(_e113.xyz));
    metal::float3 h = metal::normalize(v_2 + l);
    float n_dot_v_1 = metal::max(metal::dot(n, v_2), 0.0001);
    float n_dot_l_1 = metal::max(metal::dot(n, l), 0.0);
    float n_dot_h_1 = metal::max(metal::dot(n, h), 0.0);
    float h_dot_v = metal::max(metal::dot(h, v_2), 0.0);
    metal::float3 f0_2 = metal::mix(metal::float3(0.04), base_color, metallic);
    float _e134 = distribution_ggx(n_dot_h_1, roughness_3);
    float _e135 = geometry_smith_ggx(n_dot_v_1, n_dot_l_1, roughness_3);
    metal::float3 _e136 = fresnel_schlick(h_dot_v, f0_2);
    metal::float3 spec_direct = ((_e134 * _e135) * _e136) / metal::float3(metal::max((4.0 * n_dot_v_1) * n_dot_l_1, 0.0001));
    metal::float3 kd_direct = (metal::float3(1.0) - _e136) * (1.0 - metallic);
    metal::float4 _e154 = frame.sun_color_ambient;
    float _e159 = frame.sun_dir_intensity.w;
    metal::float3 radiance = _e154.xyz * _e159;
    metal::float3 direct = (((kd_direct * (base_color / metal::float3(3.1415927))) + spec_direct) * radiance) * n_dot_l_1;
    metal::float3 r_1 = metal::reflect(-(v_2), n);
    float _e173 = frame.ibl_params.x;
    float max_mip = metal::max(_e173, 0.0);
    float ibl_intensity = frame.ibl_params.y;
    metal::float2 _e182 = dir_to_equirect_uv(n);
    metal::float4 _e183 = ibl_irradiance.sample(linear_sampler, _e182);
    metal::float3 irradiance = _e183.xyz;
    metal::float2 _e187 = dir_to_equirect_uv(r_1);
    metal::float4 _e189 = ibl_prefilter.sample(linear_sampler, _e187, metal::level(roughness_3 * max_mip));
    metal::float3 prefiltered = _e189.xyz;
    metal::float4 _e194 = brdf_lut.sample(clamp_sampler, metal::float2(n_dot_v_1, roughness_3));
    metal::float2 brdf = _e194.xy;
    metal::float3 _e196 = fresnel_schlick_roughness(n_dot_v_1, f0_2, roughness_3);
    metal::float3 kd_ibl = (metal::float3(1.0) - _e196) * (1.0 - metallic);
    metal::float3 diffuse_ibl = (irradiance * base_color) * kd_ibl;
    metal::float3 spec_ibl = prefiltered * ((_e196 * brdf.x) + metal::float3(brdf.y));
    metal::float3 ambient = ((diffuse_ibl + spec_ibl) * ao) * ibl_intensity;
    metal::float4 _e216 = material.emissive_factor_ao;
    metal::float3 emissive = emissive_sample * _e216.xyz;
    float _e224 = frame.camera_pos_exposure.w;
    metal::float3 hdr_color = ((direct + ambient) + emissive) * metal::max(_e224, 0.001);
    return fs_mainOutput { metal::float4(hdr_color, alpha) };
}
