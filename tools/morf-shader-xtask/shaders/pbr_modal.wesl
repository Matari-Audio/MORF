// Reference GGX metallic-roughness PBR + split-sum IBL + vertex-shader modal
// eigenmode deformation shader for MORF scene3d.
//
// Strictly follows the Fixed Cross-API 3D Binding Contract:
//   @group(0): binding(0) FrameUniforms, binding(1..=3) IBL/LUT textures, binding(4..=5) Samplers
//   @group(1): binding(0) MaterialUniforms, binding(1..=4) Albedo/Normal/ORM/Emissive textures
//   @group(2): binding(0) DrawConstants (<= 128 B), binding(1..=2) Instance & Modal read-only storage

import package::common::bindings::{
    DrawConstants,
    FrameUniforms,
    InstanceData,
    MaterialUniforms,
    ModalMode,
    transform_affine_dir,
    transform_affine_point,
};

const PI: f32 = 3.14159265359;
const MAX_MODAL_MODES: u32 = 32u;

@group(0) @binding(0) var<uniform> frame: FrameUniforms;
@group(0) @binding(1) var ibl_irradiance: texture_2d<f32>;
@group(0) @binding(2) var ibl_prefilter: texture_2d<f32>;
@group(0) @binding(3) var brdf_lut: texture_2d<f32>;
@group(0) @binding(4) var linear_sampler: sampler;
@group(0) @binding(5) var clamp_sampler: sampler;

@group(1) @binding(0) var<uniform> material: MaterialUniforms;
@group(1) @binding(1) var albedo_tex: texture_2d<f32>;
@group(1) @binding(2) var normal_tex: texture_2d<f32>;
@group(1) @binding(3) var orm_tex: texture_2d<f32>;
@group(1) @binding(4) var emissive_tex: texture_2d<f32>;

@group(2) @binding(0) var<uniform> draw: DrawConstants;
@group(2) @binding(1) var<storage, read> instances: array<InstanceData>;
@group(2) @binding(2) var<storage, read> modal_modes: array<ModalMode>;

struct VertexInput {
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @builtin(instance_index) instance_idx: u32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) world_normal: vec3<f32>,
    @location(2) world_tangent: vec4<f32>,
    @location(3) uv: vec2<f32>,
    @location(4) instance_tint: vec4<f32>,
}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    var local_pos = in.position;
    var local_normal = in.normal;

    let mode_count = min(u32(max(draw.modal_params.x, 0.0)), MAX_MODAL_MODES);
    let modal_time = draw.modal_params.y;
    let amp_scale = draw.modal_params.z;

    if mode_count > 0u && amp_scale > 0.0 {
        let radius_sq = dot(in.position, in.position);
        var displacement = vec3<f32>(0.0, 0.0, 0.0);
        var normal_delta = vec3<f32>(0.0, 0.0, 0.0);

        for (var i: u32 = 0u; i < mode_count; i = i + 1u) {
            let mode = modal_modes[i];
            let spatial_phase = dot(in.position, mode.wave_dir_freq.xyz);
            let phase = spatial_phase + mode.wave_dir_freq.w * modal_time + mode.amp_phase_damp.y;
            let env = exp(-max(mode.amp_phase_damp.z, 0.0) * max(modal_time, 0.0))
                * exp(-max(mode.amp_phase_damp.w, 0.0) * radius_sq);
            let amp = mode.amp_phase_damp.x * amp_scale * env;

            displacement = displacement + mode.displacement_axis.xyz * (sin(phase) * amp);
            normal_delta = normal_delta
                + mode.wave_dir_freq.xyz * (cos(phase) * amp * mode.displacement_axis.w);
        }

        local_pos = local_pos + displacement;
        local_normal = normalize(local_normal - normal_delta);
    }

    let inst_index = in.instance_idx + u32(max(draw.modal_params.w, 0.0));
    let inst = instances[inst_index];

    let inst_pos = transform_affine_point(inst.model_row0, inst.model_row1, inst.model_row2, local_pos);
    let world_pos = transform_affine_point(draw.model_row0, draw.model_row1, draw.model_row2, inst_pos);

    let inst_n = transform_affine_dir(inst.model_row0, inst.model_row1, inst.model_row2, local_normal);
    let world_n = normalize(transform_affine_dir(draw.model_row0, draw.model_row1, draw.model_row2, inst_n));

    let inst_t = transform_affine_dir(inst.model_row0, inst.model_row1, inst.model_row2, in.tangent.xyz);
    let world_t = normalize(transform_affine_dir(draw.model_row0, draw.model_row1, draw.model_row2, inst_t));

    var out: VertexOutput;
    out.clip_position = frame.view_proj * vec4<f32>(world_pos, 1.0);
    out.world_pos = world_pos;
    out.world_normal = world_n;
    out.world_tangent = vec4<f32>(world_t, in.tangent.w);
    out.uv = in.uv;
    out.instance_tint = inst.tint * draw.color_tint;
    return out;
}

fn distribution_ggx(n_dot_h: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / max(PI * denom * denom, 1e-5);
}

fn geometry_smith_ggx(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    let r = roughness + 1.0;
    let k = (r * r) * 0.125;
    let ggx_v = n_dot_v / max(n_dot_v * (1.0 - k) + k, 1e-5);
    let ggx_l = n_dot_l / max(n_dot_l * (1.0 - k) + k, 1e-5);
    return ggx_v * ggx_l;
}

fn fresnel_schlick(cos_theta: f32, f0: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(1.0 - cos_theta, 0.0, 1.0);
    let p2 = clamped * clamped;
    return f0 + (vec3<f32>(1.0) - f0) * (p2 * p2 * clamped);
}

fn fresnel_schlick_roughness(cos_theta: f32, f0: vec3<f32>, roughness: f32) -> vec3<f32> {
    let clamped = clamp(1.0 - cos_theta, 0.0, 1.0);
    let p2 = clamped * clamped;
    let max_f = max(vec3<f32>(1.0 - roughness), f0);
    return f0 + (max_f - f0) * (p2 * p2 * clamped);
}

fn dir_to_equirect_uv(d: vec3<f32>) -> vec2<f32> {
    let u = atan2(d.z, d.x) / (2.0 * PI) + 0.5;
    let v = acos(clamp(d.y, -1.0, 1.0)) / PI;
    return vec2<f32>(u, v);
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let albedo_sample = textureSample(albedo_tex, linear_sampler, in.uv);
    let orm_sample = textureSample(orm_tex, linear_sampler, in.uv);
    let normal_sample = textureSample(normal_tex, linear_sampler, in.uv).xyz * 2.0 - vec3<f32>(1.0);
    let emissive_sample = textureSample(emissive_tex, linear_sampler, in.uv).rgb;

    let base_color = albedo_sample.rgb * material.base_color_factor.rgb * in.instance_tint.rgb;
    let alpha = albedo_sample.a * material.base_color_factor.a * in.instance_tint.a;

    let ao = mix(1.0, orm_sample.r, clamp(material.emissive_factor_ao.w, 0.0, 1.0));
    let roughness = clamp(orm_sample.g * material.pbr_params.y, 0.04, 1.0);
    let metallic = clamp(orm_sample.b * material.pbr_params.x, 0.0, 1.0);

    let n_geo = normalize(in.world_normal);
    let t_ortho = normalize(in.world_tangent.xyz - n_geo * dot(n_geo, in.world_tangent.xyz));
    let b_ortho = cross(n_geo, t_ortho) * in.world_tangent.w;
    let n_scale = material.pbr_params.z;
    let n_ts = normalize(vec3<f32>(normal_sample.x * n_scale, normal_sample.y * n_scale, normal_sample.z));
    let n = normalize(t_ortho * n_ts.x + b_ortho * n_ts.y + n_geo * n_ts.z);

    let v = normalize(frame.camera_pos_exposure.xyz - in.world_pos);
    let l = normalize(-frame.sun_dir_intensity.xyz);
    let h = normalize(v + l);

    let n_dot_v = max(dot(n, v), 1e-4);
    let n_dot_l = max(dot(n, l), 0.0);
    let n_dot_h = max(dot(n, h), 0.0);
    let h_dot_v = max(dot(h, v), 0.0);

    let f0 = mix(vec3<f32>(0.04), base_color, metallic);

    // Direct GGX Cook-Torrance specular + Lambert diffuse
    let ndf = distribution_ggx(n_dot_h, roughness);
    let geom = geometry_smith_ggx(n_dot_v, n_dot_l, roughness);
    let fresnel = fresnel_schlick(h_dot_v, f0);
    let spec_direct = (ndf * geom * fresnel) / max(4.0 * n_dot_v * n_dot_l, 1e-4);
    let kd_direct = (vec3<f32>(1.0) - fresnel) * (1.0 - metallic);
    let radiance = frame.sun_color_ambient.rgb * frame.sun_dir_intensity.w;
    let direct = (kd_direct * (base_color / PI) + spec_direct) * radiance * n_dot_l;

    // Split-sum IBL (2D equirectangular irradiance & prefilter maps)
    let r = reflect(-v, n);
    let max_mip = max(frame.ibl_params.x, 0.0);
    let ibl_intensity = frame.ibl_params.y;
    let irradiance = textureSample(ibl_irradiance, linear_sampler, dir_to_equirect_uv(n)).rgb;
    let prefiltered = textureSampleLevel(
        ibl_prefilter,
        linear_sampler,
        dir_to_equirect_uv(r),
        roughness * max_mip,
    ).rgb;
    let brdf = textureSample(brdf_lut, clamp_sampler, vec2<f32>(n_dot_v, roughness)).rg;

    let f_ibl = fresnel_schlick_roughness(n_dot_v, f0, roughness);
    let kd_ibl = (vec3<f32>(1.0) - f_ibl) * (1.0 - metallic);
    let diffuse_ibl = irradiance * base_color * kd_ibl;
    let spec_ibl = prefiltered * (f_ibl * brdf.x + vec3<f32>(brdf.y));
    let ambient = (diffuse_ibl + spec_ibl) * ao * ibl_intensity;

    let emissive = emissive_sample * material.emissive_factor_ao.rgb;
    let hdr_color = (direct + ambient + emissive) * max(frame.camera_pos_exposure.w, 1e-3);

    return vec4<f32>(hdr_color, alpha);
}
