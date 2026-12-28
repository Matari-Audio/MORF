//! Native GPU command-stream executors (Vulkan, Metal, Direct3D 11), the
//! `dispatch_stream` bridge from [`crate::CommandEncoder`] streams, a
//! zero-dependency recording verifier, and the [`GpuPresenter`] frame path.

use crate::atlas::{AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc};
use crate::{
    BackdropBarrier, CommandEncoder, FrameDamage, GpuPrimitive, GpuStyle, RingSlice, Split,
    StrokeDraw, TripleRingBuffer,
};
use morf_hal_core::device::{FrameExecDesc, GpuDevice, atlas_uploads_bytes};
use morf_hal_core::ffi::validate_upload;
pub use morf_hal_core::ffi::{
    DispatchStats, DrawCall, FfiCommandExecutor, FfiError, FfiExecutor, GpuFrame, GpuShader,
    GpuSubmitError, LayerOrigin, MAX_AGE_RECTS, NativeSurface, PassPx, PipelineId, PresentAges,
    PresentConfig, PresentDamage, RenderPassDesc, RootPx, ScissorRect, StrokeStreamSummary,
    SurfaceId, ValidatedStrokeWindow, dispatch_stream, grow_stroke_scratch_extent,
    stroke_window_for_rect, validate_stroke_window,
};
#[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
use morf_hal_core::ffi::{
    copy_staging, stage_atlas_rows, validate_pass_dims, validate_scissor_i32,
};
use morf_hal_core::resilience::{
    AdapterProbeInfo, CpuFallbackPixelContract, DriverFingerprint, GpuErrorClass,
    GpuRecoveryAction, GpuRetryGate, HardwareRetryDecision,
};

// ============================================================================
// Zero-dependency SPIR-V 1.3 assembler + shader artifacts, MSL, and HLSL SM 5.0
// ============================================================================

/// `spirv-dis` text of the shaders in `shaders/*.{vert,frag}` (regenerate with `shaders/build.sh`).
/// `quad.vert`: instance `i` expands `GpuPrimitive` `i` (binding 0) to 2 triangles, padded 1 px for AA
/// unless it carries its own margin; push constants `[viewport_w, viewport_h, 0, 0]`.
pub const QUAD_VERT_SPVASM: &str = include_str!("../shaders/quad.vert.spvasm");
/// `quad.frag`: premultiplied linear light matching `LinearFramebuffer`. Quad (kind 0: Q8.8 radius,
/// Q4.4 border, OKLab `COLOR_RAMP` gradient when `payload >= 1`, top specular rim), SDF Arc (kind 1,
/// HDR emissive), Glyph outline (kind 2, `GLYPH_CURVES`), analytical erf Shadow (kind 4).
pub const QUAD_FRAG_SPVASM: &str = include_str!("../shaders/quad.frag.spvasm");
/// `post.vert`: fullscreen triangle for the bloom and present passes.
pub const POST_VERT_SPVASM: &str = include_str!("../shaders/post.vert.spvasm");
/// `post.frag`: Dual-Kawase bloom down/up sampling and the HDR present (roll-off, sRGB, IGN dither).
pub const POST_FRAG_SPVASM: &str = include_str!("../shaders/post.frag.spvasm");
/// `stroke.vert`: vertex-extruded oriented segment quads with caps, bevels, and miter joins.
pub const STROKE_VERT_SPVASM: &str = include_str!("../shaders/stroke.vert.spvasm");
/// `stroke.frag`: analytic AA fragment shader for oriented stroke quads (direct Voronoi and union composite).
pub const STROKE_FRAG_SPVASM: &str = include_str!("../shaders/stroke.frag.spvasm");
/// Every shader module the Vulkan backend builds, by source name.
pub const SPIRV_SHADERS: [(&str, &str); 6] = [
    ("quad.vert", QUAD_VERT_SPVASM),
    ("quad.frag", QUAD_FRAG_SPVASM),
    ("post.vert", POST_VERT_SPVASM),
    ("post.frag", POST_FRAG_SPVASM),
    ("stroke.vert", STROKE_VERT_SPVASM),
    ("stroke.frag", STROKE_FRAG_SPVASM),
];

const SPV_OPS: &str = "Undef=1 ExtInstImport=11 ExtInst=12 Capability=17 MemoryModel=14 EntryPoint=15 ExecutionMode=16 Decorate=71 MemberDecorate=72 TypeVoid=19 TypeBool=20 TypeInt=21 \
    TypeFloat=22 TypeVector=23 TypeImage=25 TypeSampledImage=27 TypeArray=28 TypeRuntimeArray=29 TypeStruct=30 TypePointer=32 TypeFunction=33 ConstantTrue=41 ConstantFalse=42 Constant=43 \
    ConstantComposite=44 SpecConstantTrue=48 SpecConstantFalse=49 Function=54 FunctionEnd=56 Variable=59 Load=61 Store=62 AccessChain=65 VectorShuffle=79 CompositeConstruct=80 CompositeExtract=81 \
    ImageFetch=95 ImageWrite=99 Image=100 ImageSampleExplicitLod=88 ConvertFToU=109 ConvertFToS=110 ConvertSToF=111 ConvertUToF=112 Bitcast=124 SNegate=126 FNegate=127 IAdd=128 FAdd=129 ISub=130 FSub=131 IMul=132 FMul=133 UDiv=134 FDiv=136 UMod=137 SMod=139 FMod=141 \
    VectorTimesScalar=142 Dot=148 Any=154 All=155 LogicalOr=166 LogicalAnd=167 LogicalNot=168 Select=169 IEqual=170 INotEqual=171 UGreaterThan=172 SGreaterThan=173 UGreaterThanEqual=174 SGreaterThanEqual=175 ULessThan=176 SLessThan=177 ULessThanEqual=178 SLessThanEqual=179 FOrdEqual=180 FUnordEqual=181 FOrdNotEqual=182 FUnordNotEqual=183 FOrdLessThan=184 FUnordLessThan=185 FOrdGreaterThan=186 FUnordGreaterThan=187 \
    FOrdLessThanEqual=188 FUnordLessThanEqual=189 FOrdGreaterThanEqual=190 FUnordGreaterThanEqual=191 ShiftRightLogical=194 ShiftRightArithmetic=195 ShiftLeftLogical=196 BitwiseOr=197 BitwiseXor=198 BitwiseAnd=199 BitReverse=204 ControlBarrier=224 AtomicCompareExchange=230 Phi=245 LoopMerge=246 SelectionMerge=247 \
    Label=248 Branch=249 BranchConditional=250 Switch=251 Kill=252 Return=253";
const SPV_ENUMS: &str = "SpecId=1 Shader=1 Logical=0 GLSL450=1 Vertex=0 Fragment=4 GLCompute=5 OriginUpperLeft=7 LocalSize=17 ArrayStride=6 Block=2 BuiltIn=11 Flat=14 NonWritable=24 NonReadable=25 \
    Location=30 Binding=33 DescriptorSet=34 Offset=35 Position=0 PointSize=1 ClipDistance=3 CullDistance=4 VertexIndex=42 InstanceIndex=43 FragCoord=15 WorkgroupSize=25 GlobalInvocationId=28 WorkgroupId=26 LocalInvocationId=27 \
    UniformConstant=0 Input=1 Output=3 Workgroup=4 Function=7 PushConstant=9 StorageBuffer=12 None=0 2D=1 Unknown=0 R32f=3 Rgba8=4 Lod=2 \
    Round=1 FAbs=4 FSign=6 Floor=8 Ceil=9 Fract=10 Sin=13 Cos=14 Atan2=25 Pow=26 Exp=27 Log=28 Exp2=29 Log2=30 Sqrt=31 FMin=37 UMin=38 SMin=39 FMax=40 UMax=41 SMax=42 FClamp=43 UClamp=44 SClamp=45 FMix=46 Step=48 SmoothStep=49 Length=66 Normalize=69";

fn spv_lookup(table: &str, name: &str) -> Option<u32> {
    table.split_ascii_whitespace().find_map(|kv| {
        kv.split_once('=')
            .filter(|&(k, _)| k == name)
            .and_then(|(_, v)| v.parse().ok())
    })
}

fn spv_id<'a>(names: &mut std::collections::HashMap<&'a str, u32>, name: &'a str) -> u32 {
    let next = names.len() as u32 + 1;
    *names.entry(name).or_insert(next)
}

/// Assembles `spirv-dis` text (one instruction per line) into a SPIR-V 1.3 module. Like `spirv-as`, every
/// `%name` gets the next id at its first appearance; `OpConstant` literals of `OpTypeFloat` types are `f32`.
pub fn assemble_spirv(text: &str) -> Result<Vec<u32>, FfiError> {
    const BAD: FfiError = FfiError::Backend("malformed SPIR-V assembly");
    let (mut names, mut floats, mut body) = (
        std::collections::HashMap::with_capacity(text.len() / 24),
        Vec::new(),
        Vec::with_capacity(4096),
    );
    let mut toks = Vec::with_capacity(16);
    let mut words: Vec<u32> = Vec::with_capacity(16);
    for line in text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with(';'))
    {
        toks.clear();
        toks.extend(line.split_ascii_whitespace());
        let (result, rest) = match toks.as_slice() {
            [r, "=", rest @ ..] => (Some(r.strip_prefix('%').ok_or(BAD)?), rest),
            rest => (None, rest),
        };
        let (op, args) = rest.split_first().ok_or(BAD)?;
        let opcode = op
            .strip_prefix("Op")
            .and_then(|o| spv_lookup(SPV_OPS, o))
            .ok_or(BAD)?;
        let rid = result.map(|r| spv_id(&mut names, r));
        words.clear();
        for &t in args {
            if let Some(n) = t.strip_prefix('%') {
                words.push(spv_id(&mut names, n));
            } else if let Some(s) = t.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
                let mut bytes = s.as_bytes().to_vec();
                bytes.resize((s.len() + 4) & !3, 0);
                words.extend(
                    bytes
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&w| u32::from_le_bytes(w)),
                );
            } else if let Some(v) = t
                .split('|')
                .try_fold(0, |acc, e| spv_lookup(SPV_ENUMS, e).map(|v| acc | v))
            {
                words.push(v);
            } else if opcode == 43 && words.first().is_some_and(|ty| floats.contains(ty)) {
                words.push(t.parse::<f32>().map_err(|_| BAD)?.to_bits());
            } else {
                words.push(t.parse::<i64>().map_err(|_| BAD)? as u32);
            }
        }
        if let Some(rid) = rid {
            if opcode == 22 {
                floats.push(rid);
            }
            words.insert(
                usize::from(!(op.starts_with("OpType") || matches!(opcode, 11 | 248))),
                rid,
            );
        }
        body.push(((words.len() as u32 + 1) << 16) | opcode);
        body.extend_from_slice(&words);
    }
    Ok([
        &[0x0723_0203, 0x0001_0300, 0, names.len() as u32 + 1, 0][..],
        &body,
    ]
    .concat())
}

/// Metal Shading Language (MSL 2.1+) built-in shaders (from `morf-hal-metal`, parity with Vulkan GLSL).
pub use morf_hal_metal::{POST_MSL_SRC, QUAD_MSL_SRC, STROKE_MSL_SRC};

/// Direct3D 11 HLSL SM 5.0 built-in shaders (from `morf-hal-d3d11`, parity with Vulkan GLSL, validated via FXC/DXC).
pub use morf_hal_d3d11::{POST_HLSL_SRC, QUAD_HLSL_SRC, STROKE_HLSL_SRC};

/// Whether `MORF_REQUIRE_GPU` is enabled in the environment (refuses silent CPU fallback).
#[must_use]
pub fn gpu_required() -> bool {
    std::env::var_os("MORF_REQUIRE_GPU").is_some_and(|v| !v.is_empty() && v != "0")
}

// ============================================================================
// Zero-dependency recording verifier (always compiled with default features)
// ============================================================================

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DryRunReport {
    pub render_passes: u32,
    pub pipeline_binds: u32,
    pub scissor_updates: u32,
    pub upload_calls: u32,
    pub uploaded_bytes: usize,
    pub draw_calls: u32,
    pub total_vertices: u64,
    pub total_instances: u64,
    pub presented_surface: Option<SurfaceId>,
    pub atlas_uploads: u32,
    pub atlas_bytes: usize,
}

/// Validates every command like a strict driver would and records telemetry; the CPU
/// fallback path of [`GpuPresenter`] dispatches through it.
#[derive(Debug)]
pub struct DryRunFfiVerifier {
    max_pipelines: u32,
    staging_capacity: usize,
    active_pass: Option<(u32, u32)>,
    root_extent: [u32; 2],
    layer_depth: u32,
    bound_pipeline: Option<PipelineId>,
    scissor_set: bool,
    report: DryRunReport,
    atlases: Vec<AtlasTextureDesc>,
}

/// The recording executor used by tests and the CPU fallback.
pub type RecordingFfiExecutor = DryRunFfiVerifier;

impl DryRunFfiVerifier {
    #[must_use]
    pub const fn new(max_pipelines: u32, staging_capacity: usize) -> Self {
        Self {
            max_pipelines,
            staging_capacity,
            active_pass: None,
            root_extent: [0; 2],
            layer_depth: 0,
            bound_pipeline: None,
            scissor_set: false,
            report: DryRunReport {
                render_passes: 0,
                pipeline_binds: 0,
                scissor_updates: 0,
                upload_calls: 0,
                uploaded_bytes: 0,
                draw_calls: 0,
                total_vertices: 0,
                total_instances: 0,
                presented_surface: None,
                atlas_uploads: 0,
                atlas_bytes: 0,
            },
            atlases: Vec::new(),
        }
    }
    #[must_use]
    pub fn with_atlases(mut self, atlases: &[AtlasTextureDesc]) -> Self {
        self.atlases = atlases.to_vec();
        self
    }
    /// Registers (or replaces, by id) an atlas texture.
    pub fn register_atlas(&mut self, desc: AtlasTextureDesc) {
        self.atlases.retain(|a| a.id != desc.id);
        self.atlases.push(desc);
    }
    /// Clears per-frame state and telemetry; keeps registered atlases.
    pub fn reset(&mut self, staging_capacity: usize) {
        *self = Self {
            atlases: core::mem::take(&mut self.atlases),
            ..Self::new(self.max_pipelines, staging_capacity)
        };
    }
    #[must_use]
    pub const fn report(&self) -> DryRunReport {
        self.report
    }
}

impl FfiExecutor for DryRunFfiVerifier {
    fn begin_render_pass(&mut self, desc: RenderPassDesc) -> Result<(), FfiError> {
        if self.active_pass.is_some() {
            return Err(FfiError::NestedRenderPass);
        }
        if desc.width == 0 || desc.height == 0 {
            return Err(FfiError::InvalidDimensions {
                width: desc.width,
                height: desc.height,
            });
        }
        self.active_pass = Some((desc.width, desc.height));
        self.root_extent = [desc.width, desc.height];
        self.layer_depth = 0;
        self.bound_pipeline = None;
        self.scissor_set = false;
        self.report.render_passes += 1;
        Ok(())
    }
    fn bind_pipeline(&mut self, pipeline: PipelineId) -> Result<(), FfiError> {
        if self.active_pass.is_none() {
            return Err(FfiError::CommandOutsideRenderPass("BindPipeline"));
        }
        if pipeline.0 >= self.max_pipelines {
            return Err(FfiError::UnknownPipeline(pipeline));
        }
        self.bound_pipeline = Some(pipeline);
        self.report.pipeline_binds += 1;
        Ok(())
    }
    fn set_scissor(&mut self, rect: ScissorRect) -> Result<(), FfiError> {
        let Some((pass_w, pass_h)) = self.active_pass else {
            return Err(FfiError::CommandOutsideRenderPass("SetScissor"));
        };
        if rect.width == 0
            || rect.height == 0
            || rect.x.checked_add(rect.width).is_none_or(|x| x > pass_w)
            || rect.y.checked_add(rect.height).is_none_or(|y| y > pass_h)
        {
            return Err(FfiError::ScissorOutOfBounds {
                rect,
                pass_w,
                pass_h,
            });
        }
        self.scissor_set = true;
        self.report.scissor_updates += 1;
        Ok(())
    }
    fn upload_slice(&mut self, offset: usize, bytes: &[u8]) -> Result<usize, FfiError> {
        validate_upload(offset, bytes.len(), self.staging_capacity)?;
        self.report.upload_calls += 1;
        self.report.uploaded_bytes += bytes.len();
        Ok(0)
    }
    fn upload_atlas_rect(&mut self, upload: AtlasUploadDesc<'_>) -> Result<(), FfiError> {
        if self.active_pass.is_some() {
            return Err(FfiError::UploadInsideRenderPass);
        }
        let tex = self
            .atlases
            .iter()
            .find(|a| a.id == upload.texture)
            .ok_or(FfiError::UnknownAtlas(upload.texture))?;
        upload.validate(tex)?;
        self.report.atlas_uploads += 1;
        self.report.atlas_bytes += upload.packed_len();
        Ok(())
    }
    fn draw_instanced(&mut self, draw: DrawCall) -> Result<(), FfiError> {
        if self.active_pass.is_none() {
            return Err(FfiError::CommandOutsideRenderPass("DrawInstanced"));
        }
        if self.bound_pipeline.is_none() {
            return Err(FfiError::NoPipelineBound);
        }
        if !self.scissor_set {
            return Err(FfiError::NoScissorSet);
        }
        if draw.vertex_count == 0 || draw.instance_count == 0 {
            return Err(FfiError::EmptyDrawCall);
        }
        self.report.draw_calls += 1;
        self.report.total_vertices += u64::from(draw.vertex_count);
        self.report.total_instances += u64::from(draw.instance_count);
        Ok(())
    }
    fn backdrop_blur(&mut self, b: BackdropBarrier) -> Result<(), FfiError> {
        let Some((pass_w, pass_h)) = self.active_pass else {
            return Err(FfiError::CommandOutsideRenderPass("BackdropBlur"));
        };
        if self.bound_pipeline.is_none() {
            return Err(FfiError::NoPipelineBound);
        }
        if !self.scissor_set {
            return Err(FfiError::NoScissorSet);
        }
        let [x0, y0, x1, y1] = b.window;
        if x0 >= x1 || y0 >= y1 || x1 > pass_w || y1 > pass_h {
            return Err(FfiError::InvalidDimensions {
                width: x1.saturating_sub(x0),
                height: y1.saturating_sub(y0),
            });
        }
        self.report.draw_calls += 3;
        self.report.total_vertices += 3 + 2 * 6;
        self.report.total_instances += 3;
        Ok(())
    }
    fn draw_stroke(&mut self, s: StrokeDraw) -> Result<(), FfiError> {
        let Some((_pw, _ph)) = self.active_pass else {
            return Err(FfiError::CommandOutsideRenderPass("DrawStroke"));
        };
        if self.bound_pipeline.is_none() {
            return Err(FfiError::NoPipelineBound);
        }
        if !self.scissor_set {
            return Err(FfiError::NoScissorSet);
        }
        if s.segs == 0 {
            return Err(FfiError::EmptyDrawCall);
        }
        if s.union {
            validate_stroke_window(s.window, self.root_extent, [u32::MAX; 2])?;
        }
        self.report.draw_calls += 1 + u32::from(s.union);
        self.report.total_vertices += if s.union { 12 } else { 6 };
        self.report.total_instances += u64::from(s.segs) + u64::from(s.union);
        Ok(())
    }
    fn bind_shader(
        &mut self,
        _slot: Option<u32>,
        _blend: crate::BlendMode,
    ) -> Result<(), FfiError> {
        if self.active_pass.is_none() {
            return Err(FfiError::CommandOutsideRenderPass("BindShader"));
        }
        self.bound_pipeline = Some(PipelineId(0));
        self.report.pipeline_binds += 1;
        Ok(())
    }
    fn push_layer(&mut self, _layer: u32) -> Result<(), FfiError> {
        if self.active_pass.is_none() {
            return Err(FfiError::CommandOutsideRenderPass("PushLayer"));
        }
        self.layer_depth += 1;
        self.bound_pipeline = Some(PipelineId(0));
        Ok(())
    }
    fn pop_layer(&mut self, _layer: u32) -> Result<(), FfiError> {
        if self.active_pass.is_none() {
            return Err(FfiError::CommandOutsideRenderPass("PopLayer"));
        }
        if self.layer_depth == 0 {
            return Err(FfiError::Backend("PopLayer without matching PushLayer"));
        }
        self.layer_depth -= 1;
        self.bound_pipeline = Some(PipelineId(0));
        self.report.draw_calls += 1;
        Ok(())
    }
    fn end_render_pass(&mut self) -> Result<(), FfiError> {
        if self.active_pass.take().is_none() {
            return Err(FfiError::NoActiveRenderPass);
        }
        self.root_extent = [0; 2];
        self.layer_depth = 0;
        self.bound_pipeline = None;
        self.scissor_set = false;
        Ok(())
    }
    fn present(&mut self, surface: SurfaceId) -> Result<(), FfiError> {
        if self.active_pass.is_some() {
            return Err(FfiError::PresentInsideRenderPass);
        }
        if self.report.presented_surface.is_some() {
            return Err(FfiError::DuplicatePresent);
        }
        self.report.presented_surface = Some(surface);
        Ok(())
    }
    fn finish(&mut self) -> Result<(), FfiError> {
        if self.active_pass.is_some() {
            Err(FfiError::UnclosedRenderPass)
        } else {
            Ok(())
        }
    }
}

#[cfg(any(feature = "vulkan", feature = "vulkan-ffi"))]
#[allow(unsafe_code, non_camel_case_types)]
pub mod vulkan;
#[cfg(any(feature = "metal", feature = "metal-ffi"))]
pub mod metal {
    pub use morf_hal_metal::*;
}
#[cfg(any(feature = "d3d11", feature = "d3d11-ffi"))]
pub mod d3d11 {
    pub use morf_hal_d3d11::*;
}

// ============================================================================
// Native GPU hardware probe & presenter (zero external dependencies)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuActiveBackend {
    Vulkan,
    Metal,
    D3d11,
    ParallelCpu,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuCapabilities {
    pub backend: GpuActiveBackend,
    pub driver_loaded: bool,
    pub device_name: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuSubmitReceipt {
    pub backend: GpuActiveBackend,
    pub hardware_dispatched: bool,
    pub frame_index: u64,
    pub primitive_count: usize,
    pub style_count: usize,
    pub uploaded_bytes: usize,
    pub viewport: [u32; 2],
    pub command_count: usize,
    pub draw_calls: usize,
    pub atlas_uploads: usize,
    pub atlas_bytes: usize,
    /// Primitive/style bytes copied again after they were serialized (0 when written in place in the GPU's ring).
    pub copied_bytes: usize,
    /// Pixels the frame redraws: the viewport for full damage, the damage tiles' area otherwise (zgui's per-draw
    /// `damage_px`, `crates/zgui-bench/src/probe.rs`): a work count that, unlike a timing, holds on any machine.
    pub damage_px: u64,
    /// The frame drew into the 8-bit target and was copied, without the HDR present pass ([`PresentConfig::direct`]).
    pub direct: bool,
    /// GPU time of the most recent frame the device has finished (frames run in flight, so usually an earlier
    /// one; [`GpuPresenter::finish`] waits for this one), from timestamp queries. `None` without timestamps.
    pub gpu_ns: Option<u64>,
    /// Presentation outcome of this frame (`Shown`, `Busy`, `Hidden`, or `Retry`).
    pub present_outcome: crate::PresentOutcome,
}

/// The brightest colour a primitive of `frame` paints with: clip rects, path records and column spans also live in
/// the style buffer, but they are reached through other fields and are not colours.
fn hdr_peak(frame: &GpuFrame<'_>) -> f32 {
    frame
        .prims
        .iter()
        .filter(|p| p.kind() != Some(morf_gpu::PrimitiveKind::Shader))
        .filter_map(|p| frame.styles.get(p.style_id as usize))
        .flat_map(|s| &s.fill_linear[..3])
        .fold(0.0f32, |m, &c| m.max(c))
}

/// The bounds `[x, y, w, h]` of `damage`, `None` for a full frame and an empty rect for none.
fn damage_bounds(damage: &FrameDamage) -> Option<[u32; 4]> {
    match *damage {
        FrameDamage::Full => None,
        FrameDamage::None => Some([0; 4]),
        FrameDamage::Tiles { rects, len } => {
            Some(rects[..len].iter().fold([0; 4], |b, &[x, y, tw, th]| {
                if b[2] == 0 || b[3] == 0 {
                    return [x, y, tw, th];
                }
                let (x0, y0) = (b[0].min(x), b[1].min(y));
                [
                    x0,
                    y0,
                    (b[0] + b[2]).max(x.saturating_add(tw)) - x0,
                    (b[1] + b[3]).max(y.saturating_add(th)) - y0,
                ]
            }))
        }
    }
}

/// Scans `prims` and `styles` once to report `(has_clip, has_stroke_grad)` for shader specialization.
fn frame_spec(prims: &[GpuPrimitive], styles: &[GpuStyle]) -> (bool, bool) {
    let (mut has_clip, mut has_stroke_grad) = (false, false);
    for p in prims {
        has_clip |= (p.clip_id & 0x0fff_ffff) != 0;
        if !has_stroke_grad && p.kind() == Some(morf_gpu::PrimitiveKind::Stroke) {
            has_stroke_grad = styles
                .get(p.style_id as usize)
                .is_some_and(|s| s.specular_linear[0] >= 0.5);
        }
    }
    (has_clip, has_stroke_grad)
}

#[cfg(any(
    all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
    all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
    all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
))]
fn frame_has_effects(frame: &GpuFrame<'_>, fx: &crate::GpuFrameEffects<'_>) -> bool {
    !fx.is_empty()
        || frame.prims.iter().any(|p| {
            matches!(
                p.kind(),
                Some(morf_gpu::PrimitiveKind::Backdrop | morf_gpu::PrimitiveKind::Shader)
            ) || p.blend() != crate::BlendMode::SrcOver
        })
}

#[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
type ActiveGpuDevice = vulkan::VulkanDevice;
#[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
const ACTIVE_BACKEND: GpuActiveBackend = GpuActiveBackend::Vulkan;

#[cfg(all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")))]
type ActiveGpuDevice = metal::MetalDevice;
#[cfg(all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")))]
const ACTIVE_BACKEND: GpuActiveBackend = GpuActiveBackend::Metal;

#[cfg(all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")))]
type ActiveGpuDevice = d3d11::D3d11Device;
#[cfg(all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")))]
const ACTIVE_BACKEND: GpuActiveBackend = GpuActiveBackend::D3d11;

#[cfg(any(
    all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
    all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
    all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
))]
fn probe_active_device(
    filter: &crate::AdapterFilter,
) -> (
    Option<Box<ActiveGpuDevice>>,
    GpuCapabilities,
    Option<FfiError>,
) {
    match ActiveGpuDevice::new(filter) {
        Ok(dev) => {
            let caps = GpuCapabilities {
                backend: ACTIVE_BACKEND,
                driver_loaded: true,
                device_name: dev.tier_label(),
            };
            (Some(Box::new(dev)), caps, None)
        }
        Err(e) => (None, CPU_CAPS, Some(e)),
    }
}

/// Number of `crate::PipelineKind` variants (pipeline ids `0..PIPELINE_COUNT`).
pub const PIPELINE_COUNT: u32 = 5;
const SSBO_ALIGN: usize = 256;
const INITIAL_RING_SLOT_BYTES: usize = 64 * 1024;
const CPU_CAPS: GpuCapabilities = GpuCapabilities {
    backend: GpuActiveBackend::ParallelCpu,
    driver_loaded: false,
    device_name: "Parallel CPU (morf-gpu)",
};

/// Frame presenter: serializes primitives/styles once, into the device's mapped ring (or the CPU
/// [`TripleRingBuffer`] without one), encodes with
/// [`CommandEncoder`], and dispatches through [`dispatch_stream`] to the native device
/// (real Vulkan on Linux) or to the [`DryRunFfiVerifier`] CPU-fallback path.
#[derive(Clone, Default)]
struct DebugAsyncWake(Option<crate::HalAsyncErrorWake>);

impl core::fmt::Debug for DebugAsyncWake {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(<wake>)"
        } else {
            "None"
        })
    }
}

#[derive(Clone, Default)]
struct DebugStageHook(Option<std::sync::Arc<dyn crate::HalStageHook>>);

impl core::fmt::Debug for DebugStageHook {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(if self.0.is_some() {
            "Some(<stage_hook>)"
        } else {
            "None"
        })
    }
}

#[derive(Debug)]
pub struct GpuPresenter {
    caps: GpuCapabilities,
    frame_index: u64,
    ring: TripleRingBuffer<u8>,
    encoder: CommandEncoder,
    verifier: DryRunFfiVerifier,
    /// This frame's backdrop blurs and pipeline changes (reused: no allocation once warm).
    splits: Vec<Split>,
    /// Reusable buffers for z-order-preserving direct-stroke batching (zero alloc once warm).
    reordered: Vec<GpuPrimitive>,
    deferred: Vec<GpuPrimitive>,
    /// Staging -> `DEVICE_LOCAL` persistent record buffer copies `(src_ring_off, dst_records_off, byte_len)`.
    record_copies: Vec<(usize, usize, usize)>,
    glyph_cache: morf_gpu::glyph::GlyphAtlasCache,
    require_gpu: bool,
    probe_error: Option<FfiError>,
    retry_gate: GpuRetryGate,
    last_failure_at: Option<std::time::Instant>,
    last_driver_reprobe_at: Option<std::time::Instant>,
    /// Last real hardware adapter fingerprint captured before a fatal device loss dropped the backend to CPU.
    last_hw_fingerprint: Option<DriverFingerprint>,
    /// Backend snapshotted immediately before [`Self::retire_native_device`] drops a failed native
    /// device to `ParallelCpu`, so Diagnostics v2 attributes fatal failures to the real GPU backend.
    last_error_backend: Option<GpuActiveBackend>,
    /// `(domain, frame_no)` snapshotted from the native device immediately before retirement.
    last_error_meta: Option<(&'static str, Option<u64>)>,
    /// Filter used for initial hardware probe, reused when rebuilding a lost backend during recovery.
    adapter_filter: crate::AdapterFilter,
    /// Last configured offscreen/HDR present config so rebuilt backends preserve offscreen mode.
    present_config: Option<PresentConfig>,
    /// Presentation outcome reported by the most recent submitted frame.
    last_present_outcome: crate::PresentOutcome,
    /// Optional lock-free async GPU error wake callback preserved across backend rebuilds.
    async_error_wake: DebugAsyncWake,
    /// Optional fine-grained HAL watchdog stage hook preserved across backend rebuilds.
    stage_hook: DebugStageHook,
    #[cfg(any(
        all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
        all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
        all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
    ))]
    device: Option<Box<ActiveGpuDevice>>,
}

fn rebuild_presenter_backend(presenter: &mut GpuPresenter) -> Result<bool, FfiError> {
    presenter.caps = CPU_CAPS;
    presenter.glyph_cache = morf_gpu::glyph::GlyphAtlasCache::default();
    presenter.record_copies.clear();
    presenter.splits.clear();
    presenter.probe_error = None;
    let filter = presenter.adapter_filter;
    #[cfg(any(
        all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
        all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
        all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
    ))]
    {
        presenter.device = None;
        match ActiveGpuDevice::new(&filter) {
            Ok(mut dev) => {
                if let Some(cfg) = presenter.present_config {
                    dev.set_present_config(Some(cfg));
                }
                GpuDevice::set_async_error_wake(&mut dev, presenter.async_error_wake.0.clone());
                GpuDevice::set_stage_hook(&mut dev, presenter.stage_hook.0.clone());
                presenter.caps = GpuCapabilities {
                    backend: ACTIVE_BACKEND,
                    driver_loaded: true,
                    device_name: dev.tier_label(),
                };
                presenter.device = Some(Box::new(dev));
                let fp = presenter.driver_fingerprint();
                presenter.last_hw_fingerprint = Some(fp.clone());
                presenter.last_error_backend = None;
                presenter.last_error_meta = None;
                presenter.last_failure_at = None;
                presenter.last_driver_reprobe_at = None;
                presenter.retry_gate = GpuRetryGate::new(fp, 3, 500, 8_000);
                Ok(true)
            }
            Err(FfiError::NoHardwareAdapter(reason)) => {
                presenter.probe_error = Some(FfiError::NoHardwareAdapter(reason));
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
    #[cfg(not(any(
        all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
        all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
        all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")),
    )))]
    {
        let _ = filter;
        Ok(false)
    }
}

impl GpuPresenter {
    /// Probes native GPU hardware with the default [`crate::AdapterFilter`].
    #[must_use]
    pub fn probe() -> Self {
        Self::probe_with_filter(&crate::AdapterFilter::default())
    }

    /// Probes native GPU hardware (Vulkan/Metal/D3D11) and falls back to `ParallelCpu` when no
    /// adapter passes `filter` or no driver loads.
    #[must_use]
    pub fn probe_with_filter(filter: &crate::AdapterFilter) -> Self {
        #[cfg(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        ))]
        let (device, caps, probe_error) = probe_active_device(filter);
        #[cfg(not(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        )))]
        let (caps, probe_error) = (CPU_CAPS, None);
        let _ = filter;
        let ring = match TripleRingBuffer::new(INITIAL_RING_SLOT_BYTES) {
            Ok(r) => r,
            Err(_) => unreachable!("non-zero ring capacity"),
        };
        let mut presenter = Self {
            caps,
            frame_index: 0,
            ring,
            encoder: CommandEncoder::with_capacity(64),
            verifier: DryRunFfiVerifier::new(PIPELINE_COUNT, 0),
            splits: Vec::new(),
            reordered: Vec::new(),
            deferred: Vec::new(),
            record_copies: Vec::new(),
            glyph_cache: morf_gpu::glyph::GlyphAtlasCache::default(),
            require_gpu: false,
            probe_error,
            retry_gate: GpuRetryGate::new(
                AdapterProbeInfo::no_hardware("cpu").fingerprint,
                3,
                500,
                8_000,
            ),
            last_failure_at: None,
            last_driver_reprobe_at: None,
            last_hw_fingerprint: None,
            last_error_backend: None,
            last_error_meta: None,
            adapter_filter: *filter,
            present_config: None,
            last_present_outcome: crate::PresentOutcome::Shown,
            async_error_wake: DebugAsyncWake::default(),
            stage_hook: DebugStageHook::default(),
            #[cfg(any(
                all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
                all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
                all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
            ))]
            device,
        };
        let fp = presenter.driver_fingerprint();
        if presenter.caps.backend != GpuActiveBackend::ParallelCpu {
            presenter.last_hw_fingerprint = Some(fp.clone());
        }
        presenter.retry_gate = GpuRetryGate::new(fp, 3, 500, 8_000);
        presenter
    }

    #[inline]
    pub(crate) fn gpu_device(&self) -> Option<&dyn GpuDevice> {
        #[cfg(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        ))]
        {
            self.device.as_deref().map(|d| d as &dyn GpuDevice)
        }
        #[cfg(not(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        )))]
        {
            None
        }
    }

    #[inline]
    pub(crate) fn gpu_device_mut(&mut self) -> Option<&mut dyn GpuDevice> {
        #[cfg(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        ))]
        {
            self.device.as_deref_mut().map(|d| d as &mut dyn GpuDevice)
        }
        #[cfg(not(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        )))]
        {
            None
        }
    }

    /// Preserves the real pre-drop hardware fingerprint and error diagnostics metadata before
    /// clearing a lost native GPU device.
    fn retire_native_device(&mut self) {
        if self.caps.backend != GpuActiveBackend::ParallelCpu {
            self.last_error_backend = Some(self.caps.backend);
            let fp = self.driver_fingerprint();
            if fp.is_hardware_identified() || self.last_hw_fingerprint.is_none() {
                self.last_hw_fingerprint = Some(fp);
            }
        }
        if let Some(meta) = self
            .gpu_device_mut()
            .and_then(GpuDevice::take_last_error_domain_and_frame)
        {
            self.last_error_meta = Some(meta);
        }
        #[cfg(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        ))]
        {
            self.device = None;
        }
        self.caps = CPU_CAPS;
        self.last_present_outcome = crate::PresentOutcome::Shown;
    }

    /// Fingerprint used for failure attribution and retry gating: preserves the last real
    /// hardware adapter fingerprint even after a fatal device loss dropped `self.caps` to CPU.
    #[must_use]
    pub fn recovery_fingerprint(&self) -> DriverFingerprint {
        if self.caps.backend != GpuActiveBackend::ParallelCpu {
            self.driver_fingerprint()
        } else if let Some(fp) = &self.last_hw_fingerprint {
            fp.clone()
        } else {
            self.driver_fingerprint()
        }
    }

    /// Tears down any lost/stale backend and rebuilds a fresh native GPU device using the stored
    /// [`crate::AdapterFilter`], restoring `present_config` and resetting staged glyph state.
    /// Returns `Ok(true)` when a hardware backend is active after rebuild, `Ok(false)` when no
    /// hardware adapter is available, or `Err` on fatal creation failure.
    pub fn rebuild_backend(&mut self) -> Result<bool, FfiError> {
        rebuild_presenter_backend(self)
    }

    /// Simulates a fatal GPU device loss by retiring the native backend while preserving its
    /// pre-drop hardware [`DriverFingerprint`].
    #[doc(hidden)]
    pub fn simulate_device_loss(&mut self) {
        self.retire_native_device();
    }

    /// Lightweight platform hardware adapter fingerprint probe (real Vulkan `VkPhysicalDeviceProperties`,
    /// D3D11 `DXGI_ADAPTER_DESC1`, or Metal `MTLDevice` `registryID`/name) without creating a full device.
    #[must_use]
    pub fn probe_driver_fingerprint() -> AdapterProbeInfo {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        {
            vulkan::probe_driver_fingerprint()
        }
        #[cfg(all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")))]
        {
            morf_hal_metal::probe_driver_fingerprint()
        }
        #[cfg(all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")))]
        {
            morf_hal_d3d11::probe_driver_fingerprint()
        }
        #[cfg(not(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")),
        )))]
        {
            let backend = if cfg!(target_os = "linux") {
                "vulkan"
            } else if cfg!(target_os = "macos") {
                "metal"
            } else if cfg!(target_os = "windows") {
                "d3d11"
            } else {
                "cpu"
            };
            AdapterProbeInfo::no_hardware(backend)
        }
    }

    /// Returns the real [`DriverFingerprint`] of the currently active backend/adapter.
    #[must_use]
    pub fn driver_fingerprint(&self) -> DriverFingerprint {
        let backend = match self.caps.backend {
            GpuActiveBackend::Vulkan => "vulkan",
            GpuActiveBackend::Metal => "metal",
            GpuActiveBackend::D3d11 => "d3d11",
            GpuActiveBackend::ParallelCpu => "cpu",
        };
        let (vendor_id, device_id) = self.adapter_pci_ids();
        let ver = self.adapter_driver_version();
        let name = self.adapter_name();
        let driver_version = if !ver.is_empty() && !name.is_empty() && ver != name {
            format!("{ver} ({name})")
        } else if !ver.is_empty() {
            ver.to_owned()
        } else if !name.is_empty() {
            name.to_owned()
        } else {
            format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
        };
        DriverFingerprint {
            backend: backend.to_owned(),
            vendor_id,
            device_id,
            driver_version,
        }
    }

    /// Records a classified GPU submission failure and returns the [`GpuRecoveryAction`] selected by
    /// [`morf_hal_core::resilience::PresentationPolicy`].
    pub fn record_submit_failure(
        &mut self,
        class: GpuErrorClass,
        now: std::time::Instant,
    ) -> GpuRecoveryAction {
        let fp = self.recovery_fingerprint();
        self.last_failure_at = Some(now);
        let action = self.retry_gate.record_failure(class, fp);
        if matches!(action, GpuRecoveryAction::RetireToCpuFallback) {
            self.last_driver_reprobe_at = Some(now);
        }
        action
    }

    /// Resets bounded recovery counters after a hardware-dispatched frame succeeds.
    pub fn record_submit_success(&mut self) {
        let fp = self.driver_fingerprint();
        self.last_failure_at = None;
        self.last_driver_reprobe_at = None;
        self.retry_gate.record_success(Some(fp));
    }

    /// Throttled check (`max_cooldown_ms`, 8 s) for whether a retired GPU path should re-probe
    /// the live platform [`DriverFingerprint`] to detect a driver update or adapter hotplug.
    pub fn should_reprobe_driver_fingerprint(&mut self, now: std::time::Instant) -> bool {
        if !self.retry_gate.is_retired() {
            return false;
        }
        let interval_ms = self.retry_gate.max_cooldown_ms();
        let ready = self.last_driver_reprobe_at.is_none_or(|prev| {
            now.saturating_duration_since(prev).as_millis() as u64 >= interval_ms
        });
        if ready {
            self.last_driver_reprobe_at = Some(now);
        }
        ready
    }

    /// Evaluates whether hardware presentation may be retried based on elapsed cooldown time and
    /// whether `current_fp` differs from the [`DriverFingerprint`] that last failed.
    #[must_use]
    pub fn evaluate_hardware_retry(
        &self,
        now: std::time::Instant,
        current_fp: &DriverFingerprint,
    ) -> HardwareRetryDecision {
        let elapsed_ms = self.last_failure_at.map_or(u64::MAX, |t| {
            now.saturating_duration_since(t).as_millis() as u64
        });
        self.retry_gate.evaluate_retry(elapsed_ms, current_fp)
    }

    /// Current bounded recovery gate state.
    #[must_use]
    pub const fn retry_gate(&self) -> &GpuRetryGate {
        &self.retry_gate
    }

    /// Validates premultiplied-alpha, sRGB color-space, and tight row-pitch invariants before
    /// presenting a CPU fallback buffer over a native surface.
    pub const fn validate_cpu_fallback_buffer(
        width: u32,
        height: u32,
        byte_len: usize,
    ) -> Result<CpuFallbackPixelContract, &'static str> {
        let contract = CpuFallbackPixelContract::rgba8_premul_srgb(width, height);
        match contract.validate_buffer(byte_len) {
            Ok(()) => Ok(contract),
            Err(e) => Err(e),
        }
    }

    /// Marks the active swapchain dirty so the next frame rebuilds it cleanly without retiring GPU.
    pub fn invalidate_swapchain(&mut self) {
        if let Some(dev) = self.gpu_device_mut() {
            dev.invalidate_swapchain();
        }
    }

    /// Evicts transient GPU caches/pools under OOM pressure for bounded recovery.
    pub fn reclaim_memory_for_oom(&mut self) {
        let invalidated = self.gpu_device_mut().is_some_and(|dev| {
            dev.shrink_caches_for_oom();
            dev.take_glyph_atlas_invalidated()
        });
        if invalidated {
            self.glyph_cache.invalidate();
        }
    }

    #[must_use]
    pub const fn capabilities(&self) -> GpuCapabilities {
        self.caps
    }
    /// Exact OS-reported GPU adapter name when available (e.g. `"Intel(R) UHD Graphics 630"` on
    /// D3D11, `"Apple M3 Max"` on Metal, or Vulkan `deviceName`), falling back to the backend tier label.
    #[must_use]
    pub fn adapter_name(&self) -> &str {
        self.gpu_device()
            .map_or(self.caps.device_name, GpuDevice::adapter_name)
    }
    /// Exact OS-reported GPU driver version string when available (e.g. `"31.0.101.2125"` on D3D11,
    /// `"Metal Apple9 (Unified)"` on macOS, or Vulkan driver version on Linux).
    #[must_use]
    pub fn adapter_driver_version(&self) -> &str {
        self.gpu_device()
            .map_or("", GpuDevice::adapter_driver_version)
    }
    /// `(dedicated_vram_mb, shared_system_mem_mb)` when available from the active hardware adapter.
    #[must_use]
    pub fn adapter_memory_mb(&self) -> (u64, u64) {
        self.gpu_device()
            .map_or((0, 0), GpuDevice::adapter_memory_mb)
    }
    /// Estimated bytes available for one new local texture, when reported by the driver.
    #[must_use]
    pub fn local_budget_remaining(&self) -> Option<u64> {
        self.gpu_device()
            .and_then(GpuDevice::local_budget_remaining)
    }

    /// `(pci_vendor_id, pci_device_id)` when available from the active hardware adapter.
    #[must_use]
    pub fn adapter_pci_ids(&self) -> (u32, u32) {
        self.gpu_device().map_or((0, 0), GpuDevice::adapter_pci_ids)
    }
    /// Active swapchain presentation mode name (e.g. `"BitBltDiscard"`, `"Composition"`, `"FlipSequential"`,
    /// `"CAMetalLayer/Async"`, `"Vulkan/Mailbox"`, `"Software"`).
    #[must_use]
    pub fn swapchain_mode_name(&self) -> &'static str {
        if let Some(dev) = self.gpu_device() {
            return dev.swapchain_mode_name();
        }
        match self.caps.backend {
            GpuActiveBackend::ParallelCpu => "Software",
            GpuActiveBackend::Vulkan => "Vulkan",
            GpuActiveBackend::Metal => "Metal",
            GpuActiveBackend::D3d11 => "D3d11",
        }
    }
    /// `true` when rendering runs on CPU software fallback or a software rasterizer
    /// (WARP / Microsoft Basic Render / llvmpipe / lavapipe / SwiftShader / softpipe / PCI `0x1414:0x008C`).
    #[must_use]
    pub fn is_software_rasterizer(&self) -> bool {
        if self.caps.backend == GpuActiveBackend::ParallelCpu {
            return true;
        }
        let (vendor_id, device_id) = self.adapter_pci_ids();
        crate::AdapterFilter::is_software_adapter_identity(
            self.adapter_name(),
            self.caps.device_name,
            vendor_id,
            device_id,
        ) || self
            .caps
            .device_name
            .to_ascii_lowercase()
            .contains("software")
    }
    /// `true` when a native GPU backend resolved to an emulated software rasterizer
    /// (e.g. D3D11 WARP or Vulkan llvmpipe) rather than either hardware GPU or MORF's native `ParallelCpu`.
    #[must_use]
    pub fn is_gpu_software_rasterizer(&self) -> bool {
        self.caps.backend != GpuActiveBackend::ParallelCpu && self.is_software_rasterizer()
    }
    /// Why [`Self::probe_with_filter`] found no GPU device and fell back to `ParallelCpu`.
    #[must_use]
    pub const fn probe_error(&self) -> Option<&FfiError> {
        self.probe_error.as_ref()
    }
    #[must_use]
    pub const fn frame_count(&self) -> u64 {
        self.frame_index
    }
    /// Cumulative `(gpu_bakes, atlas_hits, atlas_clears)` for the GPU-baked glyph coverage atlas.
    #[must_use]
    pub const fn glyph_atlas_stats(&self) -> (u64, u64, u64) {
        self.glyph_cache.stats()
    }
    /// Synchronizes the GPU glyph atlas cache with an explicit monotonic `GLYPH_CURVES` generation ID
    /// (from [`morf_gpu::glyph::GlyphCurves::generation`]).
    pub fn set_glyph_curve_generation(&mut self, generation: u64) {
        self.glyph_cache.note_curve_generation(generation);
    }
    /// Refuses CPU fallback even when `MORF_REQUIRE_GPU` is not set in the environment.
    pub fn set_require_gpu(&mut self, require: bool) {
        self.require_gpu = require;
    }

    /// The live Vulkan device (atlas/target readback, adapter info), if hardware dispatch is active.
    #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
    pub fn vulkan_device_mut(&mut self) -> Option<&mut vulkan::VulkanDevice> {
        self.device.as_deref_mut()
    }
    /// The live Metal device on macOS, if hardware dispatch is active.
    #[cfg(all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")))]
    pub fn metal_device_mut(&mut self) -> Option<&mut metal::MetalDevice> {
        self.device.as_deref_mut()
    }
    /// The live D3D11 device on Windows, if hardware dispatch is active.
    #[cfg(all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")))]
    pub fn d3d11_device_mut(&mut self) -> Option<&mut d3d11::D3d11Device> {
        self.device.as_deref_mut()
    }
    /// Reads back the linear RGBA16F render target from whichever hardware backend is active.
    pub fn read_target_linear(&mut self, viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "no hardware GPU device for target readback",
            ))?
            .read_target_linear(viewport)
    }
    /// Reads back the RGBA8 offscreen present output from whichever hardware backend is active.
    pub fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "no hardware GPU device for present readback",
            ))?
            .read_present_rgba8()
    }

    /// Whether a `viewport` frame draws over the pixels the native device already holds, so partial damage
    /// across a resize is enough. `false` only when the device has no target for it yet or must reallocate it.
    /// Whether `frame` must be submitted as [`FrameDamage::Full`]: its damage is partial, but the device would draw
    /// it into the other of its 8-bit and HDR targets ([`PresentConfig::direct`]). Ask before taking atlas uploads:
    /// [`Self::submit_frame`] refuses such a frame with [`FfiError::NeedsFullFrame`].
    #[must_use]
    pub fn needs_full_frame(&self, frame: &GpuFrame<'_>) -> bool {
        self.needs_full_frame_effects(frame, &crate::GpuFrameEffects::EMPTY)
    }

    #[must_use]
    pub fn needs_full_frame_effects(
        &self,
        frame: &GpuFrame<'_>,
        fx: &crate::GpuFrameEffects<'_>,
    ) -> bool {
        #[cfg(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        ))]
        if let Some(dev) = self.gpu_device() {
            return dev.switches_target(
                hdr_peak(frame),
                frame_has_effects(frame, fx),
                damage_bounds(&frame.damage),
            );
        }
        let _ = (frame, fx);
        false
    }

    #[must_use]
    pub fn keeps_target(&self, viewport: [u32; 2]) -> bool {
        self.gpu_device()
            .is_none_or(|dev| dev.keeps_target(viewport))
    }
    /// Structured [`crate::PresentOutcome`] of the most recent frame (`Shown`, `Busy`, `Hidden`, `Retry`).
    #[must_use]
    pub const fn last_present_outcome(&self) -> crate::PresentOutcome {
        self.last_present_outcome
    }

    /// Returns a point-in-time visibility/geometry snapshot from the active native surface, if any.
    #[must_use]
    pub fn surface_visibility_snapshot(&self) -> Option<crate::SurfaceVisibilitySnapshot> {
        self.gpu_device()
            .and_then(GpuDevice::surface_visibility_snapshot)
    }

    /// Installs a lock-free wake callback triggered when an asynchronous GPU command buffer
    /// completes with an error while the editor is idle.
    pub fn set_async_error_wake(&mut self, wake: Option<crate::HalAsyncErrorWake>) {
        self.async_error_wake = DebugAsyncWake(wake.clone());
        if let Some(dev) = self.gpu_device_mut() {
            dev.set_async_error_wake(wake);
        }
    }

    /// Returns `true` when the active GPU backend has latched an unconsumed asynchronous command
    /// buffer error that requires an immediate recovery redraw.
    #[must_use]
    pub fn has_pending_async_error(&self) -> bool {
        self.gpu_device()
            .is_some_and(GpuDevice::has_pending_async_error)
    }

    /// Monotonic count of GPU-completed, non-occluded presented frames on asynchronous-present
    /// backends (such as Metal), or `None` when submit-time `PresentOutcome::Shown` is synchronous.
    #[must_use]
    pub fn confirmed_present_frames(&self) -> Option<u64> {
        self.gpu_device()
            .and_then(GpuDevice::confirmed_present_frames)
    }

    /// Installs an optional fine-grained HAL watchdog stage hook on the active GPU device.
    pub fn set_stage_hook(&mut self, hook: Option<std::sync::Arc<dyn crate::HalStageHook>>) {
        self.stage_hook = DebugStageHook(hook.clone());
        if let Some(dev) = self.gpu_device_mut() {
            dev.set_stage_hook(hook);
        }
    }

    /// Takes and clears optional `(domain, frame_no)` metadata for the most recent backend error,
    /// falling back to the snapshot captured before fatal device retirement.
    #[must_use]
    pub fn take_last_error_domain_and_frame(&mut self) -> Option<(&'static str, Option<u64>)> {
        self.gpu_device_mut()
            .and_then(GpuDevice::take_last_error_domain_and_frame)
            .or_else(|| self.last_error_meta.take())
    }

    /// Returns and clears the GPU backend responsible for the most recent submit error, preserving
    /// the original native backend (`Vulkan`/`Metal`/`D3d11`) even when fatal retirement already
    /// switched [`Self::capabilities`] to [`GpuActiveBackend::ParallelCpu`].
    #[must_use]
    pub fn take_last_error_backend(&mut self) -> GpuActiveBackend {
        if self.caps.backend != GpuActiveBackend::ParallelCpu {
            self.last_error_backend = None;
            self.caps.backend
        } else {
            self.last_error_backend.take().unwrap_or(self.caps.backend)
        }
    }

    /// Current CPU-side staging ring capacity in bytes (for structured GPU error diagnostics).
    #[must_use]
    pub fn staging_capacity_bytes(&self) -> u64 {
        self.ring.slot_capacity() as u64
    }
    /// Maximum supported 2D texture dimension reported by the active device.
    #[must_use]
    pub fn max_texture_dim_2d(&self) -> u32 {
        self.gpu_device()
            .map_or(crate::GpuLimits::default().max_texture_dim_2d, |dev| {
                dev.limits().max_texture_dim_2d
            })
    }
    /// Sets (or with `None` disables) the offscreen HDR present pass; an attached surface always presents.
    pub fn set_present_config(&mut self, config: Option<PresentConfig>) {
        self.present_config = config;
        if let Some(dev) = self.gpu_device_mut() {
            dev.set_present_config(config);
        }
    }
    /// Presents every later frame to `surface` through a swapchain (Vulkan `VK_KHR_xlib_surface` /
    /// `VK_KHR_wayland_surface`). Errors leave the presenter rendering offscreen.
    pub fn attach_surface(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
    ) -> Result<(), FfiError> {
        self.attach_surface_with_alpha(surface, width, height, false)
    }
    /// Like [`Self::attach_surface`], configuring transparent/premultiplied compositing when `transparent` is `true`.
    pub fn attach_surface_with_alpha(
        &mut self,
        surface: NativeSurface,
        width: u32,
        height: u32,
        transparent: bool,
    ) -> Result<(), FfiError> {
        if width == 0 || height == 0 {
            return Err(FfiError::InvalidDimensions { width, height });
        }
        let (res, invalidated) = match self.gpu_device_mut() {
            Some(dev) => {
                let res = dev.attach_surface_with_alpha(surface, width, height, transparent);
                let inv = dev.take_glyph_atlas_invalidated();
                (res, inv)
            }
            None => (
                Err(FfiError::Backend("no native presentation backend")),
                false,
            ),
        };
        if invalidated {
            self.glyph_cache.invalidate();
        }
        if res.is_ok() {
            self.last_present_outcome = crate::PresentOutcome::Shown;
        }
        res
    }
    /// Updates swapchain transparency on an already-attached surface (rebuilding the swapchain if needed).
    pub fn set_surface_transparent(&mut self, transparent: bool) -> Result<(), FfiError> {
        if let Some(dev) = self.gpu_device_mut() {
            dev.set_surface_transparent(transparent)?;
        }
        Ok(())
    }
    /// Destroys the swapchain and surface (no-op when none is attached); rendering continues offscreen.
    pub fn detach_surface(&mut self) {
        let invalidated = self.gpu_device_mut().is_some_and(|dev| {
            dev.detach_surface();
            dev.take_glyph_atlas_invalidated()
        });
        if invalidated {
            self.glyph_cache.invalidate();
        }
        self.last_present_outcome = crate::PresentOutcome::Shown;
    }

    /// Overrides the on-disk pipeline cache directory (`VkPipelineCache`, `MTLBinaryArchive`, or
    /// D3D11 DXBC/PSO cache) for subsequent `GpuPresenter::probe` calls without mutating process
    /// environment variables (`Some(None)` disables disk persistence; `None` restores default).
    pub fn set_pipeline_cache_dir(dir: Option<Option<std::path::PathBuf>>) {
        #[cfg(all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")))]
        vulkan::set_pipeline_cache_dir(dir.clone());
        #[cfg(all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")))]
        metal::set_pipeline_cache_dir(dir.clone());
        #[cfg(all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi")))]
        d3d11::set_pipeline_cache_dir(dir.clone());
        let _ = dir;
    }

    /// Pre-compiles custom fragment shaders into the persistent pipeline cache (`VkPipelineCache`,
    /// `MTLBinaryArchive`, or D3D11 cache) so the first frame using them does not stall on
    /// compilation. No-op on CPU fallback backends.
    pub fn warm_shaders(&mut self, shaders: &[crate::GpuShader<'_>]) -> Result<(), FfiError> {
        if let Some(dev) = self.gpu_device_mut() {
            dev.warm_shaders(shaders)?;
        }
        Ok(())
    }

    /// Registers (or replaces, by id) an atlas texture on the active device and the CPU verifier.
    pub fn register_atlas(&mut self, desc: AtlasTextureDesc) -> Result<(), FfiError> {
        let max_dim = self.max_texture_dim_2d();
        crate::validate_texture_extent_2d(desc.width, desc.height, max_dim)?;
        if desc.id == AtlasTextureId::GLYPH_CURVES {
            self.glyph_cache.invalidate();
        }
        if let Some(dev) = self.gpu_device_mut() {
            dev.register_atlas(desc)?;
        }
        self.verifier.register_atlas(desc);
        Ok(())
    }

    /// Encodes and dispatches one frame. `FrameDamage::None` with no atlas uploads submits nothing.
    /// A lost GPU device degrades the presenter to `ParallelCpu` and returns the error.
    pub fn submit_frame(
        &mut self,
        frame: &GpuFrame<'_>,
    ) -> Result<GpuSubmitReceipt, GpuSubmitError> {
        self.submit_frame_full(frame, &[], &crate::GpuFrameEffects::EMPTY)
    }

    /// Like [`Self::submit_frame`], also staging `records` into the persistent `DEVICE_LOCAL` record buffer
    /// (binding 6) so cached local-origin path/stroke records upload once on cache miss.
    pub fn submit_frame_records(
        &mut self,
        frame: &GpuFrame<'_>,
        records: &[crate::RecordUpload<'_>],
    ) -> Result<GpuSubmitReceipt, GpuSubmitError> {
        self.submit_frame_full(frame, records, &crate::GpuFrameEffects::EMPTY)
    }

    /// Encodes and dispatches one frame together with layer targets, built-in/custom effect chains, and backdrops.
    pub fn submit_frame_effects(
        &mut self,
        frame: &GpuFrame<'_>,
        fx: &crate::GpuFrameEffects<'_>,
    ) -> Result<GpuSubmitReceipt, GpuSubmitError> {
        self.submit_frame_full(frame, &[], fx)
    }

    /// Full submission combining persistent `records` and `GpuFrameEffects`.
    pub fn submit_frame_full(
        &mut self,
        frame: &GpuFrame<'_>,
        records: &[crate::RecordUpload<'_>],
        fx: &crate::GpuFrameEffects<'_>,
    ) -> Result<GpuSubmitReceipt, GpuSubmitError> {
        #[cfg(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        ))]
        {
            let mut dev = self.device.take();
            let (res, retire) = self.submit_frame_with_device(
                dev.as_deref_mut().map(|d| d as &mut dyn GpuDevice),
                frame,
                records,
                fx,
            );
            self.device = dev;
            if retire {
                self.retire_native_device();
            } else if res.is_ok() {
                self.last_error_backend = None;
                self.last_error_meta = None;
            }
            res
        }
        #[cfg(not(any(
            all(target_os = "linux", any(feature = "vulkan", feature = "vulkan-ffi")),
            all(target_os = "macos", any(feature = "metal", feature = "metal-ffi")),
            all(target_os = "windows", any(feature = "d3d11", feature = "d3d11-ffi"))
        )))]
        {
            let (res, _retire) = self.submit_frame_with_device(None, frame, records, fx);
            res
        }
    }

    fn submit_frame_with_device(
        &mut self,
        mut active_dev: Option<&mut dyn GpuDevice>,
        frame: &GpuFrame<'_>,
        records: &[crate::RecordUpload<'_>],
        fx: &crate::GpuFrameEffects<'_>,
    ) -> (Result<GpuSubmitReceipt, GpuSubmitError>, bool) {
        if let Some(dev) = active_dev.as_deref_mut()
            && dev.take_glyph_atlas_invalidated()
        {
            self.glyph_cache.invalidate();
        }
        let [w, h] = frame.viewport;
        if w == 0 || h == 0 {
            self.glyph_cache.discard_staged();
            return (
                Err(FfiError::InvalidDimensions {
                    width: w,
                    height: h,
                }
                .into()),
                false,
            );
        }
        let count = |n: usize| {
            u32::try_from(n).map_err(|_| FfiError::UploadOutOfBounds {
                offset: 0,
                len: n,
                capacity: u32::MAX as usize,
            })
        };
        let (instances, atlas_count) =
            match (count(frame.prims.len()), count(frame.atlas_uploads.len())) {
                (Ok(i), Ok(a)) => (i, a),
                (Err(e), _) | (_, Err(e)) => {
                    self.glyph_cache.discard_staged();
                    return (Err(e.into()), false);
                }
            };
        let is_direct = |p: &GpuPrimitive| {
            p.kind() == Some(morf_gpu::PrimitiveKind::Stroke)
                && ((p.kind_flags_radius >> 8) & 1) == 0
        };
        let use_glyph_atlas = active_dev.is_some();
        let mut had_curve_upload = false;
        if use_glyph_atlas {
            for u in frame.atlas_uploads {
                if u.texture == AtlasTextureId::GLYPH_CURVES {
                    had_curve_upload = true;
                    self.glyph_cache.stage_curve_upload(
                        u.rect.y,
                        u.rect.height,
                        u.bytes_per_row,
                        u.bytes,
                    );
                }
            }
        }
        let (has_direct, has_glyphs) = (
            fx.layer_splits.is_empty() && frame.prims.iter().any(is_direct),
            use_glyph_atlas
                && !matches!(frame.damage, FrameDamage::None)
                && frame
                    .prims
                    .iter()
                    .any(|p| p.kind() == Some(morf_gpu::PrimitiveKind::Glyph)),
        );
        if has_direct || has_glyphs {
            self.reordered.clear();
            self.deferred.clear();
            if has_direct {
                for &p in frame.prims {
                    if is_direct(&p) {
                        self.deferred.push(p);
                        continue;
                    }
                    let (ax0, ay0, ax1, ay1) = (
                        p.rect_px[0] - 1.0,
                        p.rect_px[1] - 1.0,
                        p.rect_px[0] + p.rect_px[2] + 1.0,
                        p.rect_px[1] + p.rect_px[3] + 1.0,
                    );
                    if matches!(
                        p.kind(),
                        Some(morf_gpu::PrimitiveKind::Backdrop | morf_gpu::PrimitiveKind::Shader)
                    ) || self.deferred.iter().any(|s| {
                        ax0 < s.rect_px[0] + s.rect_px[2]
                            && s.rect_px[0] < ax1
                            && ay0 < s.rect_px[1] + s.rect_px[3]
                            && s.rect_px[1] < ay1
                    }) {
                        self.reordered.append(&mut self.deferred);
                    }
                    self.reordered.push(p);
                }
                self.reordered.append(&mut self.deferred);
            } else {
                self.reordered.extend_from_slice(frame.prims);
            }
        }
        let (bake_prims, bake_styles, clear_glyph_atlas): (&[GpuPrimitive], &[GpuStyle], bool) =
            if has_glyphs {
                self.glyph_cache
                    .prepare_staged(&mut self.reordered, frame.styles)
            } else {
                (&[], &[], false)
            };
        let prims: &[GpuPrimitive] = if has_direct || has_glyphs {
            &self.reordered
        } else {
            frame.prims
        };
        let stroke_segs = |p: &GpuPrimitive| match p.kind_flags_radius >> 16 {
            morf_gpu::WIDE_COUNT => {
                let b = p.payload.to_bits() as usize;
                frame.styles.get(b / 3).map_or(0, |st| {
                    [st.fill_linear, st.border_linear, st.specular_linear][b % 3][3].max(0.0) as u32
                })
            }
            n => n,
        };
        // Pre-scan splits so any contiguous run of >= 2 direct strokes appends a [prim, seg] table after `styles`.
        self.splits.clear();
        let mut synth_bds: Vec<crate::GpuBackdrop> = Vec::new();
        let mut synth_ops: Vec<crate::GpuEffectOp> = Vec::new();
        let (mut pipe_state, mut table_vec4s, mut i, mut li) =
            ((None, crate::BlendMode::SrcOver), 0usize, 0usize, 0usize);
        while i <= prims.len() {
            while li < fx.layer_splits.len() && fx.layer_splits[li].prim() == i as u32 {
                self.splits.push(fx.layer_splits[li]);
                pipe_state = (None, crate::BlendMode::SrcOver);
                li += 1;
            }
            let Some(p) = prims.get(i) else { break };
            let want = (
                (p.kind() == Some(morf_gpu::PrimitiveKind::Shader))
                    .then_some((p.kind_flags_radius >> 8) & 0xff),
                p.blend(),
            );
            if want != pipe_state {
                self.splits.push(Split::Pipeline {
                    prim: i as u32,
                    shader: want.0,
                    blend: want.1,
                });
                pipe_state = want;
            }
            if p.kind() == Some(morf_gpu::PrimitiveKind::Stroke) {
                if is_direct(p) && fx.layer_splits.is_empty() {
                    let (start, mut total_segs) = (i, 0u32);
                    while i < prims.len() && is_direct(&prims[i]) {
                        total_segs = total_segs.saturating_add(stroke_segs(&prims[i]));
                        i += 1;
                    }
                    let batch = i - start > 1 && total_segs > 0;
                    let target = if batch {
                        let base = (frame.styles.len() * 3 + table_vec4s) as u32;
                        table_vec4s += (total_segs as usize).div_ceil(2);
                        base
                    } else {
                        start as u32
                    };
                    if total_segs > 0 {
                        self.splits.push(Split::Stroke(StrokeDraw {
                            prim: start as u32,
                            end_prim: i as u32,
                            target,
                            segs: total_segs,
                            union: false,
                            batch,
                            window: [0; 4],
                        }));
                    }
                    continue;
                }
                let (segs, r) = (stroke_segs(p), p.rect_px);
                if is_direct(p) {
                    if segs > 0 {
                        self.splits.push(Split::Stroke(StrokeDraw {
                            prim: i as u32,
                            end_prim: i as u32 + 1,
                            target: i as u32,
                            segs,
                            union: false,
                            batch: false,
                            window: [0; 4],
                        }));
                    }
                } else if segs > 0
                    && let Some(win) = stroke_window_for_rect(r, [w, h])
                {
                    self.splits.push(Split::Stroke(StrokeDraw {
                        prim: i as u32,
                        end_prim: i as u32 + 1,
                        target: i as u32,
                        segs,
                        union: true,
                        batch: false,
                        window: win,
                    }));
                }
            } else if p.kind() == Some(morf_gpu::PrimitiveKind::Backdrop) {
                if let Some(bd) = fx.backdrops.iter().find(|b| b.prim == i as u32) {
                    let win = bd.window;
                    if win[0] < win[2] && win[1] < win[3] {
                        self.splits.push(Split::Backdrop(BackdropBarrier {
                            prim: i as u32,
                            window: win,
                            radius: 0,
                        }));
                    }
                } else if let Some(st1) = frame.styles.get(p.style_id as usize + 1) {
                    let to_u32 = |arr: [f32; 4]| {
                        arr.map(|v| if v.is_finite() { v.max(0.0) as u32 } else { 0 })
                    };
                    let win = to_u32(st1.border_linear);
                    let px = to_u32(st1.specular_linear);
                    let window = [win[0], win[1], win[2].min(w), win[3].min(h)];
                    let pixels = [px[0], px[1], px[2].min(w), px[3].min(h)];
                    if window[0] < window[2]
                        && window[1] < window[3]
                        && pixels[0] < pixels[2]
                        && pixels[1] < pixels[3]
                    {
                        let start = synth_ops.len() as u32;
                        let sigma = if p.payload.is_finite() {
                            p.payload.max(0.0)
                        } else {
                            0.0
                        };
                        if sigma > 0.0 {
                            synth_ops.push(crate::GpuEffectOp::Blur { sigma });
                        }
                        synth_bds.push(crate::GpuBackdrop {
                            pixels,
                            window,
                            style_vec4: p.style_id * 3,
                            effects_start: start,
                            effects_len: synth_ops.len() as u32 - start,
                            prim: i as u32,
                        });
                        self.splits.push(Split::Backdrop(BackdropBarrier {
                            prim: i as u32,
                            window,
                            radius: 0,
                        }));
                    }
                }
            }
            i += 1;
        }
        let mut merged_bds: Vec<crate::GpuBackdrop> = Vec::new();
        let mut merged_ops: Vec<crate::GpuEffectOp> = Vec::new();
        #[allow(unused_variables)]
        let eff_fx =
            merge_frame_effects(fx, &synth_bds, &synth_ops, &mut merged_bds, &mut merged_ops);
        let prim_len = (prims.len() + bake_prims.len()) * 32;
        let style_off = prim_len.next_multiple_of(SSBO_ALIGN);
        let base_bake_style = (frame.styles.len() * 3 + table_vec4s).div_ceil(3);
        let style_len = if bake_styles.is_empty() {
            frame.styles.len() * 48 + table_vec4s * 16
        } else {
            (base_bake_style + bake_styles.len()) * 48
        };
        let record_off = (style_off + style_len).next_multiple_of(16);
        let record_len: usize = records.iter().map(|r| r.records.len() * 48).sum();
        let total = record_off + record_len;
        // Non-blocking slot preflight before advancing the ring or calling `ring_slot_mut`
        // (which synchronously waits for the recycled slot's GPU command buffer). Skip only
        // live presenting frames with zero persistent GPU uploads or pending compute ops so
        // callers never drop uploads or corrupt glyph-atlas state.
        let has_persistent_uploads = !frame.atlas_uploads.is_empty()
            || record_len > 0
            || !bake_prims.is_empty()
            || clear_glyph_atlas
            || active_dev
                .as_deref()
                .is_some_and(GpuDevice::has_pending_compute);
        let is_presenting_frame = !matches!(frame.damage, FrameDamage::None)
            && (!frame.prims.is_empty() || frame.clear_color.is_some());
        let next_slot = self.ring.next_slot();
        if is_presenting_frame
            && !has_persistent_uploads
            && active_dev
                .as_deref()
                .is_some_and(|dev| dev.ring_slot_is_busy(next_slot))
        {
            self.glyph_cache.discard_staged();
            self.last_present_outcome = crate::PresentOutcome::Busy;
            return (
                Ok(GpuSubmitReceipt {
                    backend: self.caps.backend,
                    hardware_dispatched: true,
                    frame_index: self.frame_index,
                    primitive_count: frame.prims.len(),
                    style_count: frame.styles.len(),
                    uploaded_bytes: 0,
                    viewport: frame.viewport,
                    command_count: 0,
                    draw_calls: 0,
                    atlas_uploads: 0,
                    atlas_bytes: 0,
                    copied_bytes: 0,
                    gpu_ns: None,
                    direct: false,
                    present_outcome: crate::PresentOutcome::Busy,
                    damage_px: 0,
                }),
                false,
            );
        }
        if total > self.ring.slot_capacity() {
            match TripleRingBuffer::new(total.next_power_of_two()) {
                Ok(ring) => self.ring = ring,
                Err(e) => {
                    self.glyph_cache.discard_staged();
                    return (Err(e.into()), false);
                }
            }
        }

        let epoch = self.frame_index + 1;
        let handle = match self.ring.begin_frame(epoch) {
            Ok(h) => h,
            Err(e) => {
                self.glyph_cache.discard_staged();
                return (Err(e.into()), false);
            }
        };
        self.frame_index = epoch;
        let all = match self.ring.reserve(&handle, total) {
            Ok(a) => a,
            Err(e) => {
                self.glyph_cache.discard_staged();
                self.ring.signal_gpu_completed(epoch);
                return (Err(e.into()), false);
            }
        };
        // One host write straight into the mapped staging ring; the native backend copies only the active
        // slices into `DEVICE_LOCAL` VRAM. Ring slot `epoch % 3` is free: at most two frames are in flight.
        let ring_len = self.ring.total_bytes();
        let atlas_bytes = atlas_uploads_bytes(frame.atlas_uploads);
        self.record_copies.clear();
        let record_copies = &mut self.record_copies;
        let splits = &self.splits;
        let mut write_ring = |slot: &mut [u8]| {
            let dst = &mut slot[all.offset_bytes..all.offset_bytes + total];
            let (prim_dst, rest) = dst.split_at_mut(style_off);
            let (style_dst, rec_dst) = rest.split_at_mut(record_off - style_off);
            morf_gpu::glyph::write_prims(prims, 0, prim_dst);
            if !bake_prims.is_empty() {
                morf_gpu::glyph::write_prims(
                    bake_prims,
                    base_bake_style as u32,
                    &mut prim_dst[prims.len() * 32..],
                );
            }
            let (styles_bytes, rest_styles) = style_dst.split_at_mut(frame.styles.len() * 48);
            morf_gpu::glyph::write_styles(frame.styles, styles_bytes);
            if table_vec4s > 0 {
                let (mut cursor, vec4_slots) = (0usize, rest_styles.as_chunks_mut::<16>().0);
                for split in splits {
                    let Split::Stroke(st) = *split else { continue };
                    if !st.batch {
                        continue;
                    }
                    let (mut pair, mut half) = ([0.0f32; 4], 0usize);
                    for pid in st.prim..st.end_prim {
                        for seg in 0..stroke_segs(&prims[pid as usize]) {
                            (pair[half * 2], pair[half * 2 + 1], half) =
                                (pid as f32, seg as f32, half + 1);
                            if half == 2 {
                                for (v, o) in
                                    pair.iter().zip(vec4_slots[cursor].as_chunks_mut::<4>().0)
                                {
                                    *o = v.to_le_bytes();
                                }
                                (cursor, half) = (cursor + 1, 0);
                            }
                        }
                    }
                    if half == 1 {
                        (pair[2], pair[3]) = (0.0, 0.0);
                        for (v, o) in pair.iter().zip(vec4_slots[cursor].as_chunks_mut::<4>().0) {
                            *o = v.to_le_bytes();
                        }
                        cursor += 1;
                    }
                }
            }
            if !bake_styles.is_empty() {
                morf_gpu::glyph::write_styles(bake_styles, &mut style_dst[base_bake_style * 48..]);
            }
            let mut rec_cur = 0usize;
            for r in records {
                let bytes = r.records.len() * 48;
                if bytes == 0 {
                    continue;
                }
                morf_gpu::glyph::write_styles(r.records, &mut rec_dst[rec_cur..rec_cur + bytes]);
                record_copies.push((
                    all.offset_bytes + record_off + rec_cur,
                    r.dst_slot as usize * 48,
                    bytes,
                ));
                rec_cur += bytes;
            }
        };
        let ring_err = match active_dev.as_deref_mut() {
            Some(dev) => match GpuDevice::ring_slot_mut(dev, ring_len, all.slot_index, atlas_bytes)
            {
                Ok(slot) => {
                    write_ring(slot);
                    None
                }
                Err(e) => {
                    let fatal = GpuDevice::is_fatal_error(dev, &e);
                    Some((e, fatal))
                }
            },
            None => {
                write_ring(self.ring.as_mut_slice());
                None
            }
        };
        if let Some((e, fatal)) = ring_err {
            // A `ring_slot_mut` error can surface delayed async GPU failures (e.g. Metal
            // `wait_slot` / `check_async_cb_error`) that dropped the backend's glyph atlas
            // before `execute_frame` ran; invalidate so the next frame re-bakes cleanly.
            self.glyph_cache.invalidate();
            if let Some(dev) = active_dev.as_deref_mut() {
                let _ = dev.take_glyph_atlas_invalidated();
            }
            self.ring.signal_gpu_completed(epoch);
            return (Err(e.into()), fatal);
        }
        #[allow(unused_variables)]
        let bake_spec = (!bake_prims.is_empty()).then_some((
            prims.len() as u32,
            bake_prims.len() as u32,
            clear_glyph_atlas,
        ));
        let slices = [
            RingSlice {
                len_bytes: prim_len,
                ..all
            },
            RingSlice {
                offset_bytes: all.offset_bytes + style_off,
                len_bytes: style_len,
                ..all
            },
        ];
        let stream = match self.encoder.encode_frame(
            epoch,
            frame.viewport,
            &frame.damage,
            &slices,
            atlas_count,
            instances,
            &self.splits,
        ) {
            Ok(s) => s,
            Err(e) => {
                self.glyph_cache.discard_staged();
                self.ring.signal_gpu_completed(epoch);
                return (Err(e.into()), false);
            }
        };
        let mut receipt = GpuSubmitReceipt {
            backend: self.caps.backend,
            hardware_dispatched: false,
            frame_index: epoch,
            primitive_count: frame.prims.len(),
            style_count: frame.styles.len(),
            uploaded_bytes: prim_len + style_len + record_len,
            viewport: frame.viewport,
            command_count: stream.len(),
            draw_calls: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            gpu_ns: None,
            direct: false,
            present_outcome: crate::PresentOutcome::Shown,
            damage_px: match frame.damage {
                FrameDamage::Full => u64::from(w) * u64::from(h),
                FrameDamage::None => 0,
                FrameDamage::Tiles { rects, len } => rects[..len]
                    .iter()
                    .map(|&[x, y, tw, th]| {
                        u64::from(tw.min(w.saturating_sub(x)))
                            * u64::from(th.min(h.saturating_sub(y)))
                    })
                    .sum(),
            },
        };
        #[allow(unused_mut)]
        let mut result: Option<Result<DispatchStats, FfiError>> = None;
        if let Some(dev) = active_dev.as_deref_mut()
            && (!stream.is_empty() || !self.record_copies.is_empty() || dev.has_pending_compute())
        {
            let ssbo = [
                (slices[0].offset_bytes, prim_len),
                (slices[1].offset_bytes, style_len),
            ];
            let (has_clip, has_stroke_grad) = frame_spec(prims, frame.styles);
            let exec = FrameExecDesc {
                glyph_bake: bake_spec,
                frame_spec: (u32::from(has_clip) << 1) | (u32::from(has_stroke_grad) << 2),
                damage_tiles: match frame.damage {
                    FrameDamage::Tiles { ref rects, len } => &rects[..len],
                    _ => &[],
                },
                stream: &stream,
                ssbo,
                record_copies: &self.record_copies,
                atlas: frame.atlas_uploads,
                clear_color: frame.clear_color,
                viewport: frame.viewport,
                hdr_peak: hdr_peak(frame),
                damage: damage_bounds(&frame.damage),
                shaders: frame.shaders,
                fx: &eff_fx,
            };
            let res = GpuDevice::execute_frame(dev, &exec);
            let atlas_invalidated = dev.take_glyph_atlas_invalidated();
            if res.is_err() || atlas_invalidated {
                // Any `execute_frame` error (including delayed async Metal `wait_slot` or
                // completion-handler failures from frames N-1..N-3) invalidates the glyph atlas
                // cache so the next frame re-bakes every glyph cleanly.
                self.glyph_cache.invalidate();
            }
            result = Some(res);
            (receipt.hardware_dispatched, receipt.gpu_ns, receipt.direct) =
                (true, dev.last_gpu_ns(), dev.direct());
        }
        if result.is_none() && !stream.is_empty() {
            if self.require_gpu || gpu_required() {
                self.glyph_cache.discard_staged();
                self.ring.signal_gpu_completed(epoch);
                return (
                    Err(FfiError::GpuRequired(
                        "MORF_REQUIRE_GPU=1 set, but no hardware GPU backend dispatched the frame",
                    )
                    .into()),
                    false,
                );
            }
            let staging = self.ring.as_mut_slice();
            self.verifier.reset(staging.len());
            result = Some(dispatch_stream(
                &mut self.verifier,
                &stream,
                staging,
                frame.atlas_uploads,
                frame.clear_color,
                SurfaceId(0),
            ));
        }
        // The CPU path finishes here; Vulkan keeps at most two frames in flight and waits for a slot's previous
        // frame before reusing it, so by the time this ring slot comes round again (three frames on) it is free.
        self.ring.signal_gpu_completed(epoch);
        let non_presenting = matches!(frame.damage, FrameDamage::None) || stream.is_empty();
        match result {
            None => {
                let outcome = resolve_non_presenting_outcome(self.last_present_outcome);
                receipt.present_outcome = outcome;
                self.last_present_outcome = outcome;
                (Ok(receipt), false)
            }
            Some(Ok(st)) => {
                // Upload-only streams can invalidate existing tiles. Only rendered frames
                // prepare glyph slots, so committing here also preserves a pending clear.
                if had_curve_upload || (has_glyphs && !non_presenting) {
                    self.glyph_cache.commit_staged();
                }
                let outcome = if non_presenting {
                    resolve_non_presenting_outcome(self.last_present_outcome)
                } else {
                    st.present_outcome
                };
                (
                    receipt.draw_calls,
                    receipt.atlas_uploads,
                    receipt.atlas_bytes,
                    receipt.copied_bytes,
                    receipt.present_outcome,
                ) = (
                    st.draw_calls,
                    st.atlas_uploads,
                    st.atlas_bytes,
                    st.copied_bytes,
                    outcome,
                );
                self.last_present_outcome = outcome;
                (Ok(receipt), false)
            }
            Some(Err(e)) => {
                self.glyph_cache.discard_staged();
                let fatal = active_dev
                    .as_deref()
                    .is_some_and(|dev| dev.is_fatal_error(&e));
                (Err(e.into()), fatal)
            }
        }
    }

    /// Waits until the GPU has finished every submitted frame; returns the last frame's GPU ns (timestamps).
    pub fn finish(&mut self) -> Result<Option<u64>, FfiError> {
        let Some(dev) = self.gpu_device_mut() else {
            return Ok(None);
        };
        let res = dev.finish();
        let invalidated = dev.take_glyph_atlas_invalidated();
        let gpu_ns = dev.last_gpu_ns();
        let retire = match &res {
            Ok(()) => dev.is_device_lost(),
            Err(e) => dev.is_fatal_error(e),
        };
        if invalidated {
            self.glyph_cache.invalidate();
        }
        if retire {
            self.retire_native_device();
        }
        res?;
        Ok(gpu_ns)
    }

    /// Full-damage frame without atlas uploads; errors yield a non-dispatched receipt.
    pub fn submit_quads(
        &mut self,
        prims: &[GpuPrimitive],
        styles: &[GpuStyle],
        width: u32,
        height: u32,
    ) -> GpuSubmitReceipt {
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims,
            styles,
            atlas_uploads: &[],
            viewport: [width, height],
            clear_color: None,
            shaders: &[],
        };
        self.submit_frame(&frame).unwrap_or(GpuSubmitReceipt {
            backend: self.caps.backend,
            hardware_dispatched: false,
            frame_index: self.frame_index,
            primitive_count: prims.len(),
            style_count: styles.len(),
            uploaded_bytes: 0,
            viewport: [width, height],
            command_count: 0,
            draw_calls: 0,
            atlas_uploads: 0,
            atlas_bytes: 0,
            copied_bytes: 0,
            gpu_ns: None,
            damage_px: 0,
            direct: false,
            present_outcome: crate::PresentOutcome::Shown,
        })
    }
}

#[cfg(feature = "scene3d")]
impl GpuPresenter {
    /// Queries hardware `scene3d` capabilities of the active native GPU backend.
    #[must_use]
    pub fn scene3d_capability(&self) -> morf_hal_core::scene3d::Scene3dCapability {
        self.gpu_device().map_or_else(
            morf_hal_core::scene3d::Scene3dCapability::unsupported,
            |dev| dev.as_scene3d().scene3d_capability(),
        )
    }

    /// Creates (or replaces) an offscreen 3D render target and registers its resolved 1× color
    /// texture directly in the active backend's atlas table.
    pub fn create_scene3d_target(
        &mut self,
        desc: morf_hal_core::scene3d::Scene3dTargetDesc,
    ) -> Result<AtlasTextureId, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "scene3d operations require a hardware GPU backend",
            ))?
            .as_scene3d_mut()
            .create_scene3d_target(desc)
    }

    /// Destroys a registered 3D render target and its backing attachments if present.
    pub fn destroy_scene3d_target(&mut self, id: morf_hal_core::scene3d::Scene3dTargetId) {
        if let Some(dev) = self.gpu_device_mut() {
            dev.as_scene3d_mut().destroy_scene3d_target(id);
        }
    }

    /// Returns the registered [`AtlasTextureId`] for `id` if the 3D render target currently exists.
    #[must_use]
    pub fn target_color_atlas_id(
        &self,
        id: morf_hal_core::scene3d::Scene3dTargetId,
    ) -> Option<AtlasTextureId> {
        self.gpu_device()
            .and_then(|dev| dev.as_scene3d().target_color_atlas_id(id))
    }

    /// Allocates (or replaces) a GPU mesh, index, uniform, or read-only storage buffer.
    pub fn create_mesh_buffer(
        &mut self,
        desc: morf_hal_core::scene3d::MeshBufferDesc,
    ) -> Result<(), FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "scene3d operations require a hardware GPU backend",
            ))?
            .as_scene3d_mut()
            .create_mesh_buffer(desc)
    }

    /// Destroys a registered mesh buffer if present.
    pub fn destroy_mesh_buffer(&mut self, id: morf_hal_core::scene3d::MeshBufferId) {
        if let Some(dev) = self.gpu_device_mut() {
            dev.as_scene3d_mut().destroy_mesh_buffer(id);
        }
    }

    /// Uploads raw bytes into a registered mesh buffer at `upload.offset`.
    pub fn upload_mesh_buffer(
        &mut self,
        upload: morf_hal_core::scene3d::Scene3dBufferUpload<'_>,
    ) -> Result<(), FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "scene3d operations require a hardware GPU backend",
            ))?
            .as_scene3d_mut()
            .upload_mesh_buffer(upload)
    }

    /// Registers (or replaces) a cross-OS 3D graphics pipeline.
    pub fn register_scene3d_pipeline(
        &mut self,
        desc: morf_hal_core::scene3d::Scene3dPipelineDesc,
    ) -> Result<(), FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "scene3d operations require a hardware GPU backend",
            ))?
            .as_scene3d_mut()
            .register_scene3d_pipeline(desc)
    }

    /// Destroys a registered 3D graphics pipeline if present.
    pub fn destroy_scene3d_pipeline(&mut self, id: morf_hal_core::scene3d::Scene3dPipelineId) {
        if let Some(dev) = self.gpu_device_mut() {
            dev.as_scene3d_mut().destroy_scene3d_pipeline(id);
        }
    }

    /// Executes an offscreen 3D render pass, resolving MSAA directly into the target's atlas
    /// texture ready for zero-copy 2D UI compositing.
    pub fn execute_scene3d_pass(
        &mut self,
        pass: &morf_hal_core::scene3d::Scene3dPass<'_>,
    ) -> Result<morf_hal_core::scene3d::Scene3dReceipt, FfiError> {
        self.gpu_device_mut()
            .ok_or(FfiError::Backend(
                "scene3d operations require a hardware GPU backend",
            ))?
            .as_scene3d_mut()
            .execute_scene3d_pass(pass)
    }
}

#[cfg(feature = "scene3d")]
impl morf_hal_core::scene3d::Scene3dExecutor for GpuPresenter {
    fn scene3d_capability(&self) -> morf_hal_core::scene3d::Scene3dCapability {
        Self::scene3d_capability(self)
    }

    fn create_scene3d_target(
        &mut self,
        desc: morf_hal_core::scene3d::Scene3dTargetDesc,
    ) -> Result<AtlasTextureId, FfiError> {
        Self::create_scene3d_target(self, desc)
    }

    fn destroy_scene3d_target(&mut self, id: morf_hal_core::scene3d::Scene3dTargetId) {
        Self::destroy_scene3d_target(self, id);
    }

    fn target_color_atlas_id(
        &self,
        id: morf_hal_core::scene3d::Scene3dTargetId,
    ) -> Option<AtlasTextureId> {
        Self::target_color_atlas_id(self, id)
    }

    fn create_mesh_buffer(
        &mut self,
        desc: morf_hal_core::scene3d::MeshBufferDesc,
    ) -> Result<(), FfiError> {
        Self::create_mesh_buffer(self, desc)
    }

    fn destroy_mesh_buffer(&mut self, id: morf_hal_core::scene3d::MeshBufferId) {
        Self::destroy_mesh_buffer(self, id);
    }

    fn upload_mesh_buffer(
        &mut self,
        upload: morf_hal_core::scene3d::Scene3dBufferUpload<'_>,
    ) -> Result<(), FfiError> {
        Self::upload_mesh_buffer(self, upload)
    }

    fn register_scene3d_pipeline(
        &mut self,
        desc: morf_hal_core::scene3d::Scene3dPipelineDesc,
    ) -> Result<(), FfiError> {
        Self::register_scene3d_pipeline(self, desc)
    }

    fn destroy_scene3d_pipeline(&mut self, id: morf_hal_core::scene3d::Scene3dPipelineId) {
        Self::destroy_scene3d_pipeline(self, id);
    }

    fn execute_scene3d_pass(
        &mut self,
        pass: &morf_hal_core::scene3d::Scene3dPass<'_>,
    ) -> Result<morf_hal_core::scene3d::Scene3dReceipt, FfiError> {
        Self::execute_scene3d_pass(self, pass)
    }
}

/// Combines pre-encoded `fx` backdrops/ops with synthesized legacy backdrop blur entries without
/// dropping pre-encoded backdrops or shifting `fx.layers` / `fx.backdrops` effect-op indices.
fn merge_frame_effects<'a>(
    fx: &crate::GpuFrameEffects<'a>,
    synth_bds: &[crate::GpuBackdrop],
    synth_ops: &[crate::GpuEffectOp],
    merged_bds: &'a mut Vec<crate::GpuBackdrop>,
    merged_ops: &'a mut Vec<crate::GpuEffectOp>,
) -> crate::GpuFrameEffects<'a> {
    if synth_bds.is_empty() {
        return *fx;
    }
    merged_ops.clear();
    merged_ops.reserve(fx.effect_ops.len() + synth_ops.len());
    merged_ops.extend_from_slice(fx.effect_ops);
    let ops_base = merged_ops.len() as u32;
    merged_ops.extend_from_slice(synth_ops);

    merged_bds.clear();
    merged_bds.reserve(fx.backdrops.len() + synth_bds.len());
    merged_bds.extend_from_slice(fx.backdrops);
    merged_bds.extend(synth_bds.iter().map(|&bd| crate::GpuBackdrop {
        effects_start: bd.effects_start + ops_base,
        ..bd
    }));

    crate::GpuFrameEffects {
        backdrops: merged_bds,
        effect_ops: merged_ops,
        ..*fx
    }
}

/// Preserves sticky `Hidden` / `Retry` outcomes across non-presenting (`FrameDamage::None` or
/// empty-stream) frames so upload/compute-only ticks never clear `unseen_retry`, while clearing
/// transient `Busy` back to `Shown`.
#[inline]
const fn resolve_non_presenting_outcome(prev: crate::PresentOutcome) -> crate::PresentOutcome {
    match prev {
        crate::PresentOutcome::Hidden | crate::PresentOutcome::Retry => prev,
        crate::PresentOutcome::Shown | crate::PresentOutcome::Busy => crate::PresentOutcome::Shown,
    }
}

#[cfg(test)]
mod backdrop_merge_tests {
    use super::*;

    #[test]
    fn submit_frame_effects_handles_mixed_preencoded_and_synthetic_backdrops() {
        let mut presenter = GpuPresenter::probe();
        let region_a = morf_gpu::BlurRegion {
            pixels: [8, 8, 64, 48],
            window: [0, 0, 80, 64],
            radius: 6,
        };
        let region_b = morf_gpu::BlurRegion {
            pixels: [16, 16, 72, 56],
            window: [0, 0, 88, 72],
            radius: 12,
        };
        let mut bd_a = GpuPrimitive::backdrop(&region_a, 0, 0);
        bd_a.payload = 6.0;
        let mut bd_b = GpuPrimitive::backdrop(&region_b, 2, 0);
        bd_b.payload = 12.0;
        let prims = [bd_a, bd_b];
        let styles = [
            GpuStyle {
                fill_linear: [0.0; 4],
                border_linear: [0.0; 4],
                specular_linear: [36.0, 28.0, 28.0, 20.0],
            },
            GpuStyle {
                fill_linear: [-1.0, 0.0, 0.0, 0.0],
                border_linear: [0.0, 0.0, 80.0, 64.0],
                specular_linear: [8.0, 8.0, 64.0, 48.0],
            },
            GpuStyle {
                fill_linear: [0.0; 4],
                border_linear: [0.0; 4],
                specular_linear: [44.0, 36.0, 28.0, 20.0],
            },
            GpuStyle {
                fill_linear: [-1.0, 0.0, 0.0, 0.0],
                border_linear: [0.0, 0.0, 88.0, 72.0],
                specular_linear: [16.0, 16.0, 72.0, 56.0],
            },
        ];
        // Pre-encode only prim 0; prim 1 falls through to synthetic synthesis.
        let pre_ops = [crate::GpuEffectOp::Blur { sigma: 6.0 }];
        let pre_bds = [crate::GpuBackdrop {
            pixels: region_a.pixels,
            window: region_a.window,
            style_vec4: 0,
            effects_start: 0,
            effects_len: 1,
            prim: 0,
        }];
        let fx = crate::GpuFrameEffects {
            layers: &[],
            layer_splits: &[],
            backdrops: &pre_bds,
            effect_ops: &pre_ops,
            effect_shaders: &[],
        };
        // Fast path: no synthetic backdrops allocates nothing.
        let (mut mb, mut mo) = (Vec::new(), Vec::new());
        let passthrough = merge_frame_effects(&fx, &[], &[], &mut mb, &mut mo);
        assert_eq!(
            (passthrough.backdrops.len(), passthrough.effect_ops.len()),
            (1, 1)
        );
        assert!(mb.is_empty() && mo.is_empty());

        // Mixed path shifts synthetic op offsets cleanly and submits end-to-end.
        let synth_ops = [crate::GpuEffectOp::Blur { sigma: 12.0 }];
        let synth_bds = [crate::GpuBackdrop {
            pixels: region_b.pixels,
            window: region_b.window,
            style_vec4: 6,
            effects_start: 0,
            effects_len: 1,
            prim: 1,
        }];
        let merged = merge_frame_effects(&fx, &synth_bds, &synth_ops, &mut mb, &mut mo);
        assert_eq!(
            (
                merged.backdrops.len(),
                merged.effect_ops.len(),
                merged.backdrops[1].effects_start
            ),
            (2, 2, 1)
        );

        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        };
        let receipt = presenter
            .submit_frame_effects(&frame, &fx)
            .expect("mixed backdrops must submit without error");
        assert_eq!(receipt.primitive_count, 2);
    }

    #[test]
    fn non_presenting_frame_preserves_sticky_hidden_and_retry_outcomes() {
        use crate::PresentOutcome;
        // Pure state-transition rule: sticky Hidden/Retry survive non-presenting frames; Busy clears to Shown.
        assert_eq!(
            resolve_non_presenting_outcome(PresentOutcome::Hidden),
            PresentOutcome::Hidden
        );
        assert_eq!(
            resolve_non_presenting_outcome(PresentOutcome::Retry),
            PresentOutcome::Retry
        );
        assert_eq!(
            resolve_non_presenting_outcome(PresentOutcome::Busy),
            PresentOutcome::Shown
        );
        assert_eq!(
            resolve_non_presenting_outcome(PresentOutcome::Shown),
            PresentOutcome::Shown
        );

        let mut presenter = GpuPresenter::probe();
        let idle = GpuFrame {
            damage: FrameDamage::None,
            prims: &[],
            styles: &[],
            atlas_uploads: &[],
            viewport: [64, 64],
            clear_color: None,
            shaders: &[],
        };
        let upload_records = [morf_gpu::GpuStyle::default()];
        let uploads = [crate::RecordUpload {
            dst_slot: 0,
            records: &upload_records,
        }];

        // Empty FrameDamage::None AND upload-only FrameDamage::None both preserve Hidden & Retry.
        for sticky in [PresentOutcome::Hidden, PresentOutcome::Retry] {
            presenter.last_present_outcome = sticky;
            let r1 = presenter.submit_frame(&idle).expect("idle submit");
            assert_eq!(r1.present_outcome, sticky);
            assert_eq!(presenter.last_present_outcome(), sticky);

            let r2 = presenter
                .submit_frame_full(&idle, &uploads, &crate::GpuFrameEffects::EMPTY)
                .expect("upload-only non-presenting submit");
            assert_eq!(r2.present_outcome, sticky);
            assert_eq!(presenter.last_present_outcome(), sticky);
        }

        // Transient Busy clears to Shown on a non-presenting frame.
        presenter.last_present_outcome = PresentOutcome::Busy;
        let r3 = presenter.submit_frame(&idle).expect("idle after busy");
        assert_eq!(r3.present_outcome, PresentOutcome::Shown);
        assert_eq!(presenter.last_present_outcome(), PresentOutcome::Shown);
    }

    #[test]
    fn submit_frame_busy_slot_preflight_skips_ring_wait_unless_uploads_pending() {
        use morf_hal_core::compute::{
            ComputeBufferDesc, ComputeBufferId, ComputeCapability, ComputeOp, ComputePipelineDesc,
            ComputePipelineId,
        };
        use morf_hal_core::{AtlasTextureDesc, AtlasTextureId, AtlasUploadDesc, PresentOutcome};

        struct StubBusyDevice {
            busy: bool,
            panic_on_ring_wait: bool,
            pending_compute: bool,
            ring_buf: Vec<u8>,
            ring_slots_acquired: Vec<usize>,
            exec_count: usize,
        }

        impl StubBusyDevice {
            fn new(busy: bool) -> Self {
                Self {
                    busy,
                    panic_on_ring_wait: false,
                    pending_compute: false,
                    ring_buf: vec![0u8; 4096],
                    ring_slots_acquired: Vec::new(),
                    exec_count: 0,
                }
            }
        }

        impl GpuDevice for StubBusyDevice {
            fn tier_label(&self) -> &'static str {
                "Stub"
            }
            fn adapter_name(&self) -> &str {
                "Stub"
            }
            fn adapter_driver_version(&self) -> &str {
                "0"
            }
            fn adapter_memory_mb(&self) -> (u64, u64) {
                (0, 0)
            }
            fn local_budget_remaining(&self) -> Option<u64> {
                None
            }
            fn adapter_pci_ids(&self) -> (u32, u32) {
                (0, 0)
            }
            fn swapchain_mode_name(&self) -> &'static str {
                "Stub"
            }
            fn last_gpu_ns(&self) -> Option<u64> {
                None
            }
            fn direct(&self) -> bool {
                true
            }
            fn is_device_lost(&self) -> bool {
                false
            }
            fn invalidate_swapchain(&mut self) {}
            fn shrink_caches_for_oom(&mut self) {}
            fn set_present_config(&mut self, _config: Option<PresentConfig>) {}
            fn attach_surface_with_alpha(
                &mut self,
                _surface: NativeSurface,
                _width: u32,
                _height: u32,
                _transparent: bool,
            ) -> Result<(), FfiError> {
                Ok(())
            }
            fn set_surface_transparent(&mut self, _transparent: bool) -> Result<(), FfiError> {
                Ok(())
            }
            fn detach_surface(&mut self) {}
            fn keeps_target(&self, _viewport: [u32; 2]) -> bool {
                true
            }
            fn switches_target(
                &self,
                _hdr_peak: f32,
                _effects: bool,
                _damage: Option<[u32; 4]>,
            ) -> bool {
                false
            }
            fn register_atlas(&mut self, _desc: AtlasTextureDesc) -> Result<(), FfiError> {
                Ok(())
            }
            fn warm_shaders(&mut self, _shaders: &[GpuShader<'_>]) -> Result<(), FfiError> {
                Ok(())
            }
            fn has_pending_compute(&self) -> bool {
                self.pending_compute
            }
            fn ring_slot_is_busy(&self, _slot: usize) -> bool {
                self.busy
            }
            fn ring_slot_mut(
                &mut self,
                len: usize,
                slot: usize,
                _atlas_bytes: usize,
            ) -> Result<&mut [u8], FfiError> {
                assert!(
                    !self.panic_on_ring_wait,
                    "ring_slot_mut must not be called when slot {slot} is busy without persistent uploads"
                );
                if self.ring_buf.len() < len {
                    self.ring_buf.resize(len, 0);
                }
                self.ring_slots_acquired.push(slot);
                Ok(&mut self.ring_buf[..len])
            }
            fn execute_frame(
                &mut self,
                _frame: &FrameExecDesc<'_, '_>,
            ) -> Result<DispatchStats, FfiError> {
                self.exec_count += 1;
                Ok(DispatchStats {
                    present_outcome: PresentOutcome::Shown,
                    ..DispatchStats::default()
                })
            }
            fn finish(&mut self) -> Result<(), FfiError> {
                Ok(())
            }
            fn read_target_linear(
                &mut self,
                _viewport: [u32; 2],
            ) -> Result<Vec<[f32; 4]>, FfiError> {
                Ok(Vec::new())
            }
            fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
                Ok(Vec::new())
            }
            fn compute_capability(&self) -> ComputeCapability {
                ComputeCapability::default()
            }
            fn register_compute_pipeline(
                &mut self,
                _desc: ComputePipelineDesc,
            ) -> Result<(), FfiError> {
                Ok(())
            }
            fn destroy_compute_pipeline(&mut self, _id: ComputePipelineId) -> Result<(), FfiError> {
                Ok(())
            }
            fn create_compute_buffer(&mut self, _desc: ComputeBufferDesc) -> Result<(), FfiError> {
                Ok(())
            }
            fn destroy_compute_buffer(&mut self, _id: ComputeBufferId) -> Result<(), FfiError> {
                Ok(())
            }
            fn queue_compute_op(&mut self, _op: ComputeOp) -> Result<(), FfiError> {
                Ok(())
            }
            fn clear_queued_compute(&mut self) {}
            fn execute_compute_ops(
                &mut self,
                _ops: Vec<ComputeOp>,
            ) -> Result<Option<u64>, FfiError> {
                Ok(None)
            }
            fn compute_buffer_bytes(&self) -> (usize, usize) {
                (0, 0)
            }
            fn read_compute_buffer(
                &mut self,
                _id: ComputeBufferId,
                _offset: u64,
                _size: usize,
            ) -> Result<Vec<u8>, FfiError> {
                Ok(Vec::new())
            }
            fn read_atlas_rgba8(&mut self, _id: AtlasTextureId) -> Result<Vec<u8>, FfiError> {
                Ok(Vec::new())
            }
            #[cfg(feature = "scene3d")]
            fn as_scene3d(&self) -> &dyn morf_hal_core::scene3d::Scene3dExecutor {
                unreachable!("scene3d unused in busy-slot test")
            }
            #[cfg(feature = "scene3d")]
            fn as_scene3d_mut(&mut self) -> &mut dyn morf_hal_core::scene3d::Scene3dExecutor {
                unreachable!("scene3d unused in busy-slot test")
            }
        }

        let mut presenter = GpuPresenter::probe();
        let prims = [GpuPrimitive::default()];
        let styles = [morf_gpu::GpuStyle::default()];
        let live_frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        };

        // 1. Busy slot with NO persistent uploads: skips `ring_slot_mut` (would panic!) and
        //    `execute_frame`, keeps `frame_index` and `ring.next_slot()` intact, and records Busy.
        let mut dev = StubBusyDevice::new(true);
        dev.panic_on_ring_wait = true;
        let slot_before = presenter.ring.next_slot();
        let epoch_before = presenter.frame_index;
        let (res, retire) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &live_frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(!retire);
        let receipt = res.expect("busy deferral must succeed");
        assert_eq!(receipt.present_outcome, PresentOutcome::Busy);
        assert!(receipt.hardware_dispatched);
        assert_eq!(presenter.last_present_outcome(), PresentOutcome::Busy);
        assert_eq!(presenter.frame_index, epoch_before);
        assert_eq!(presenter.ring.next_slot(), slot_before);
        assert!(dev.ring_slots_acquired.is_empty());
        assert_eq!(dev.exec_count, 0);

        // 2. Once the slot becomes free (`busy = false`), the exact same slot is acquired & executed.
        dev.busy = false;
        dev.panic_on_ring_wait = false;
        let (res, retire) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &live_frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(!retire);
        let receipt = res.expect("unbusy submit must succeed");
        assert_eq!(receipt.present_outcome, PresentOutcome::Shown);
        assert_eq!(presenter.last_present_outcome(), PresentOutcome::Shown);
        assert_eq!(dev.ring_slots_acquired, vec![slot_before]);
        assert_eq!(dev.exec_count, 1);

        // 3. Busy slot WITH persistent record uploads must NOT skip `ring_slot_mut` / `execute_frame`.
        dev.busy = true;
        let rec_styles = [morf_gpu::GpuStyle::default()];
        let rec_uploads = [crate::RecordUpload {
            dst_slot: 0,
            records: &rec_styles,
        }];
        let (res, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &live_frame,
            &rec_uploads,
            &crate::GpuFrameEffects::EMPTY,
        );
        assert_eq!(
            res.expect("record upload submit").present_outcome,
            PresentOutcome::Shown
        );
        assert_eq!(dev.exec_count, 2);

        // 4. Busy slot WITH atlas uploads must NOT skip `ring_slot_mut` / `execute_frame`.
        let atlas_bytes = [255u8; 4];
        let atlas_uploads = [AtlasUploadDesc {
            texture: AtlasTextureId::IMAGES,
            rect: morf_hal_core::AtlasUploadRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            },
            format: morf_hal_core::AtlasFormat::Rgba8Unorm,
            bytes_per_row: 4,
            bytes: &atlas_bytes,
        }];
        let atlas_frame = GpuFrame {
            atlas_uploads: &atlas_uploads,
            ..live_frame
        };
        let (res, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &atlas_frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert_eq!(
            res.expect("atlas upload submit").present_outcome,
            PresentOutcome::Shown
        );
        assert_eq!(dev.exec_count, 3);

        // 5. Busy slot WITH pending compute ops must NOT skip `ring_slot_mut` / `execute_frame`.
        dev.pending_compute = true;
        let (res, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &live_frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert_eq!(
            res.expect("compute submit").present_outcome,
            PresentOutcome::Shown
        );
        assert_eq!(dev.exec_count, 4);
    }

    struct StubFailingDevice {
        ring_buf: Vec<u8>,
        fail_next: Option<FfiError>,
        fail_ring_slot_next: Option<FfiError>,
        atlas_invalidated: bool,
        seen_bakes: Vec<Option<(u32, u32, bool)>>,
    }

    impl StubFailingDevice {
        fn new() -> Self {
            Self {
                ring_buf: vec![0u8; 64 * 1024],
                fail_next: None,
                fail_ring_slot_next: None,
                atlas_invalidated: false,
                seen_bakes: Vec::new(),
            }
        }
    }

    impl GpuDevice for StubFailingDevice {
        fn tier_label(&self) -> &'static str {
            "Stub"
        }
        fn adapter_name(&self) -> &str {
            "Stub"
        }
        fn adapter_driver_version(&self) -> &str {
            "0"
        }
        fn adapter_memory_mb(&self) -> (u64, u64) {
            (0, 0)
        }
        fn local_budget_remaining(&self) -> Option<u64> {
            None
        }
        fn adapter_pci_ids(&self) -> (u32, u32) {
            (0, 0)
        }
        fn swapchain_mode_name(&self) -> &'static str {
            "Offscreen"
        }
        fn last_gpu_ns(&self) -> Option<u64> {
            None
        }
        fn direct(&self) -> bool {
            true
        }
        fn is_device_lost(&self) -> bool {
            false
        }
        fn invalidate_swapchain(&mut self) {}
        fn shrink_caches_for_oom(&mut self) {}
        fn set_present_config(&mut self, _config: Option<PresentConfig>) {}
        fn attach_surface_with_alpha(
            &mut self,
            _surface: NativeSurface,
            _width: u32,
            _height: u32,
            _transparent: bool,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn set_surface_transparent(&mut self, _transparent: bool) -> Result<(), FfiError> {
            Ok(())
        }
        fn detach_surface(&mut self) {}
        fn warm_shaders(&mut self, _shaders: &[crate::GpuShader<'_>]) -> Result<(), FfiError> {
            Ok(())
        }
        fn register_atlas(
            &mut self,
            _desc: morf_hal_core::AtlasTextureDesc,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn keeps_target(&self, _viewport: [u32; 2]) -> bool {
            true
        }
        fn switches_target(
            &self,
            _hdr_peak: f32,
            _effects: bool,
            _damage: Option<[u32; 4]>,
        ) -> bool {
            false
        }
        fn take_glyph_atlas_invalidated(&mut self) -> bool {
            core::mem::take(&mut self.atlas_invalidated)
        }
        fn ring_slot_mut(
            &mut self,
            len: usize,
            _slot: usize,
            _atlas_bytes: usize,
        ) -> Result<&mut [u8], FfiError> {
            if let Some(err) = self.fail_ring_slot_next.take() {
                return Err(err);
            }
            if self.ring_buf.len() < len {
                self.ring_buf.resize(len, 0);
            }
            Ok(&mut self.ring_buf[..len])
        }
        fn execute_frame(
            &mut self,
            _frame: &FrameExecDesc<'_, '_>,
        ) -> Result<DispatchStats, FfiError> {
            self.seen_bakes.push(_frame.glyph_bake);
            if let Some(err) = self.fail_next.take() {
                return Err(err);
            }
            Ok(DispatchStats {
                present_outcome: morf_hal_core::PresentOutcome::Shown,
                ..DispatchStats::default()
            })
        }
        fn finish(&mut self) -> Result<(), FfiError> {
            Ok(())
        }
        fn read_target_linear(&mut self, _viewport: [u32; 2]) -> Result<Vec<[f32; 4]>, FfiError> {
            Ok(Vec::new())
        }
        fn read_present_rgba8(&mut self) -> Result<Vec<u8>, FfiError> {
            Ok(Vec::new())
        }
        fn compute_capability(&self) -> morf_hal_core::compute::ComputeCapability {
            morf_hal_core::compute::ComputeCapability::default()
        }
        fn register_compute_pipeline(
            &mut self,
            _desc: morf_hal_core::compute::ComputePipelineDesc,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn destroy_compute_pipeline(
            &mut self,
            _id: morf_hal_core::compute::ComputePipelineId,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn create_compute_buffer(
            &mut self,
            _desc: morf_hal_core::compute::ComputeBufferDesc,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn destroy_compute_buffer(
            &mut self,
            _id: morf_hal_core::compute::ComputeBufferId,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn queue_compute_op(
            &mut self,
            _op: morf_hal_core::compute::ComputeOp,
        ) -> Result<(), FfiError> {
            Ok(())
        }
        fn clear_queued_compute(&mut self) {}
        fn execute_compute_ops(
            &mut self,
            _ops: Vec<morf_hal_core::compute::ComputeOp>,
        ) -> Result<Option<u64>, FfiError> {
            Ok(None)
        }
        fn compute_buffer_bytes(&self) -> (usize, usize) {
            (0, 0)
        }
        fn read_compute_buffer(
            &mut self,
            _id: morf_hal_core::compute::ComputeBufferId,
            _offset: u64,
            _size: usize,
        ) -> Result<Vec<u8>, FfiError> {
            Ok(Vec::new())
        }
        fn read_atlas_rgba8(
            &mut self,
            _id: morf_hal_core::AtlasTextureId,
        ) -> Result<Vec<u8>, FfiError> {
            Ok(Vec::new())
        }
        #[cfg(feature = "scene3d")]
        fn as_scene3d(&self) -> &dyn morf_hal_core::scene3d::Scene3dExecutor {
            unreachable!("scene3d unused in glyph-invalidation test")
        }
        #[cfg(feature = "scene3d")]
        fn as_scene3d_mut(&mut self) -> &mut dyn morf_hal_core::scene3d::Scene3dExecutor {
            unreachable!("scene3d unused in glyph-invalidation test")
        }
    }

    fn sample_glyph_prim_and_style() -> ([GpuPrimitive; 1], [morf_gpu::GpuStyle; 1]) {
        let glyph_prim = GpuPrimitive {
            rect_px: [10.0, 10.0, 24.0, 24.0],
            kind_flags_radius: morf_gpu::PrimitiveKind::Glyph as u32,
            style_id: 0,
            clip_id: u32::MAX,
            payload: 4.0,
        };
        let glyph_style = morf_gpu::GpuStyle {
            fill_linear: [1.0, 1.0, 1.0, 1.0],
            border_linear: [0.02, 0.0, 0.0, 0.0],
            specular_linear: [0.0; 4],
        };
        ([glyph_prim], [glyph_style])
    }

    #[test]
    fn curve_only_upload_survives_discard_and_forces_a_clean_rebake() {
        let mut presenter = GpuPresenter::probe();
        let mut dev = StubFailingDevice::new();
        let (prims, styles) = sample_glyph_prim_and_style();
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.0; 4]),
            shaders: &[],
        };
        for (damage, bytes) in [(FrameDamage::Full, [1u8; 16]), (FrameDamage::None, [2; 16])] {
            let uploads = [AtlasUploadDesc {
                texture: AtlasTextureId::GLYPH_CURVES,
                rect: morf_hal_core::AtlasUploadRect {
                    x: 0,
                    y: 0,
                    width: 1,
                    height: 1,
                },
                format: morf_hal_core::AtlasFormat::Rgba32Float,
                bytes_per_row: 16,
                bytes: &bytes,
            }];
            let upload = GpuFrame {
                damage,
                atlas_uploads: &uploads,
                ..frame
            };
            presenter
                .submit_frame_with_device(
                    Some(&mut dev),
                    &upload,
                    &[],
                    &crate::GpuFrameEffects::EMPTY,
                )
                .0
                .unwrap();
        }
        assert!(dev.seen_bakes[0].is_some());
        assert_eq!(dev.seen_bakes[1], None);
        // A subsequent busy-slot skip discards only the skipped frame's staging.
        presenter.glyph_cache.discard_staged();
        presenter
            .submit_frame_with_device(Some(&mut dev), &frame, &[], &crate::GpuFrameEffects::EMPTY)
            .0
            .unwrap();
        assert!(matches!(dev.seen_bakes[2], Some((_, 1, true))));
    }

    #[test]
    fn execute_frame_error_invalidates_glyph_cache_even_without_current_frame_bake() {
        let mut presenter = GpuPresenter::probe();
        let mut dev = StubFailingDevice::new();
        let (prims, styles) = sample_glyph_prim_and_style();
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        };

        // An idle frame cannot publish a cache entry without encoding the bake.
        let idle = GpuFrame {
            damage: FrameDamage::None,
            ..frame
        };
        let (result, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &idle,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(result.is_ok());
        assert!(dev.seen_bakes.iter().all(Option::is_none));
        dev.seen_bakes.clear();

        // Frame 1: caches glyph into `glyph_cache` (requires bake).
        let (r1, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r1.is_ok());
        assert!(
            dev.seen_bakes[0].is_some(),
            "frame 1 must stage a glyph bake"
        );

        // Frame 2: same glyph is already cached (`bake_spec == None`), but `execute_frame` fails
        // with a delayed Metal async CB error from frame N-1..N-3.
        dev.fail_next = Some(FfiError::Metal {
            call: "command buffer execution failed",
            code: 2,
        });
        let (r2, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r2.is_err());
        assert!(
            dev.seen_bakes[1].is_none(),
            "frame 2 hit warm cache and had no bake_spec"
        );

        // Frame 3: because frame 2 errored, `glyph_cache.invalidate()` MUST have run even with
        // `bake_spec == None`, forcing frame 3 to re-bake the glyph atlas cleanly.
        let (r3, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r3.is_ok());
        assert!(
            dev.seen_bakes[2].is_some(),
            "frame 3 must re-bake glyphs after delayed execute_frame error on frame 2"
        );
    }

    #[test]
    fn ring_slot_mut_error_invalidates_glyph_cache() {
        let mut presenter = GpuPresenter::probe();
        let mut dev = StubFailingDevice::new();
        let (prims, styles) = sample_glyph_prim_and_style();
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        };

        // Frame 1: warms `glyph_cache` (requires bake).
        let (r1, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r1.is_ok());
        assert!(
            dev.seen_bakes[0].is_some(),
            "frame 1 must stage a glyph bake"
        );

        // Frame 2: delayed async CB error surfaces during `ring_slot_mut` before `execute_frame`.
        dev.fail_ring_slot_next = Some(FfiError::Metal {
            call: "command buffer async completion failed",
            code: 2,
        });
        let (r2, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r2.is_err());
        assert_eq!(
            dev.seen_bakes.len(),
            1,
            "execute_frame must not run when ring_slot_mut errors"
        );

        // Frame 3: `ring_slot_mut` error must have invalidated `glyph_cache` so frame 3 re-bakes.
        let (r3, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r3.is_ok());
        assert!(
            dev.seen_bakes[1].is_some(),
            "frame 3 must re-bake glyphs after ring_slot_mut async error"
        );
    }

    #[test]
    fn backend_atlas_invalidation_invalidates_glyph_cache_on_next_frame() {
        let mut presenter = GpuPresenter::probe();
        let mut dev = StubFailingDevice::new();
        let (prims, styles) = sample_glyph_prim_and_style();
        let frame = GpuFrame {
            damage: FrameDamage::Full,
            prims: &prims,
            styles: &styles,
            atlas_uploads: &[],
            viewport: [128, 128],
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            shaders: &[],
        };

        // Frame 1: warms `glyph_cache` (requires bake).
        let (r1, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r1.is_ok());
        assert!(
            dev.seen_bakes[0].is_some(),
            "frame 1 must stage a glyph bake"
        );

        // Simulate a benign `detach_surface()` / `shrink_caches_for_oom()` swallowing an async CB
        // error that dropped the backend's `glyph_atlas` without returning an error to the caller.
        dev.atlas_invalidated = true;

        // Frame 2: succeeds, and MUST detect the backend invalidation before `prepare_staged` so
        // the glyph is re-baked immediately rather than sampling a missing/blank atlas.
        let (r2, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r2.is_ok());
        assert!(
            dev.seen_bakes[1].is_some(),
            "frame 2 must re-bake glyphs when backend reported atlas invalidation"
        );

        // Frame 3: invalidation flag was consumed, so warm cache hits without redundant re-bake.
        let (r3, _) = presenter.submit_frame_with_device(
            Some(&mut dev),
            &frame,
            &[],
            &crate::GpuFrameEffects::EMPTY,
        );
        assert!(r3.is_ok());
        assert!(
            dev.seen_bakes[2].is_none(),
            "frame 3 should reuse warm glyph cache once invalidation was consumed"
        );
    }

    #[test]
    fn fatal_retire_preserves_original_gpu_backend_and_error_meta() {
        let mut presenter = GpuPresenter::probe();
        presenter.caps = GpuCapabilities {
            backend: GpuActiveBackend::Metal,
            driver_loaded: true,
            device_name: "Metal 3",
        };
        presenter.last_error_meta = Some(("MTLCommandBufferErrorDomain", Some(77)));
        presenter.retire_native_device();

        assert_eq!(
            presenter.capabilities().backend,
            GpuActiveBackend::ParallelCpu,
            "retired presenter must fall back to ParallelCpu capabilities"
        );
        assert_eq!(
            presenter.take_last_error_backend(),
            GpuActiveBackend::Metal,
            "M09: fatal error attribution must report original GPU backend, not ParallelCpu"
        );
        assert_eq!(
            presenter.take_last_error_domain_and_frame(),
            Some(("MTLCommandBufferErrorDomain", Some(77))),
            "M09: fatal error attribution must preserve (domain, frame_no) across retirement"
        );
        // Consumed once: subsequent take returns current fallback backend / None.
        assert_eq!(
            presenter.take_last_error_backend(),
            GpuActiveBackend::ParallelCpu
        );
        assert_eq!(presenter.take_last_error_domain_and_frame(), None);
    }
}
