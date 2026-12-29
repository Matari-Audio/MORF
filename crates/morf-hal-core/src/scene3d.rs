#![forbid(unsafe_code)]
//! Opt-in zero-copy 3D-in-2D HAL contract for cross-OS hardware render passes.
//!
//! Applications create offscreen 3D render targets (`Rgba8Unorm` or `Rgba16Float`, optional
//! `D32Float` Reverse-Z depth, 1× or 4× MSAA) whose 1× resolved color texture is registered
//! directly into the backend's atlas texture table (`AtlasTextureId`). The 2D UI pass samples
//! that `AtlasTextureId` straight from VRAM with zero CPU readbacks and zero staging copies.
//!
//! All backends share a fixed cross-API binding contract:
//! - Clip-space Z in `[0.0, 1.0]` with Reverse-Z depth (`clear_depth = Some(0.0)`,
//!   `CompareOp::GreaterEqual`).
//! - `@group(0)` Frame / IBL: `binding(0)` camera/lights UBO, `binding(1..=3)` IBL/LUT textures
//!   (texture slots `0..=2`), `binding(4..=5)` samplers.
//! - `@group(1)` Material: `binding(0)` PBR params UBO, `binding(1..=4)` material textures
//!   (texture slots `4..=7`).
//! - `@group(2)` Dynamic / Deformation: `binding(0)` draw constants (`<= 128 B`),
//!   `binding(1..=2)` read-only storage buffers (storage slots `0..=1`).
//! - Vertex streams bound to input slots `0..4`.

use std::borrow::Cow;

use crate::atlas::{AtlasFormat, AtlasTextureId};
use crate::ffi::FfiError;

/// Maximum vertex buffer binding slots per 3D pipeline (`0..4`).
pub const MAX_SCENE3D_VERTEX_SLOTS: usize = 4;

/// Maximum vertex attributes across all vertex buffer slots in a 3D pipeline.
pub const MAX_SCENE3D_VERTEX_ATTRIBUTES: usize = 16;

/// Maximum per-draw constant payload in bytes (`@group(2) @binding(0)`).
pub const MAX_SCENE3D_DRAW_CONSTANTS: usize = 128;

/// Maximum width or height (in pixels) of a 3D render target.
pub const MAX_SCENE3D_TARGET_DIM: u32 = 8192;

/// Maximum read-only storage buffer slots per draw (`@group(2) @binding(1..=2)` -> slots `0..=1`).
const MAX_SCENE3D_STORAGE_SLOTS: usize = 2;

/// Maximum sampled texture slot index (`t0..t7` / `texture(0..7)`).
const MAX_SCENE3D_TEXTURE_SLOTS: usize = 8;

/// Minimum valid SPIR-V module header size in bytes (5 32-bit words).
const MIN_SPIRV_BYTES: usize = 20;

/// Little-endian SPIR-V magic number (`0x07230203`).
const SPIRV_MAGIC_LE: [u8; 4] = [0x03, 0x02, 0x23, 0x07];

/// Minimum valid DXBC container header size in bytes (`"DXBC"` + 16-byte hash + header fields).
const MIN_DXBC_BYTES: usize = 32;

/// Application-chosen handle for a GPU mesh, index, uniform, or read-only storage buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MeshBufferId(pub u32);

/// Application-chosen handle for an offscreen 3D render target whose resolved color image is
/// exposed as a sampled [`AtlasTextureId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Scene3dTargetId(pub u32);

/// Application-chosen handle for a registered 3D graphics pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Scene3dPipelineId(pub u32);

/// Color attachment pixel format for an offscreen 3D render target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scene3dColorFormat {
    /// 8-bit normalized RGBA (`R8G8B8A8_UNORM`).
    Rgba8Unorm,
    /// 16-bit floating-point linear HDR RGBA (`R16G16B16A16_SFLOAT`).
    Rgba16Float,
}

impl Scene3dColorFormat {
    /// Converts this 3D target color format into its matching 2D [`AtlasFormat`].
    #[must_use]
    pub const fn to_atlas_format(self) -> AtlasFormat {
        match self {
            Self::Rgba8Unorm => AtlasFormat::Rgba8Unorm,
            Self::Rgba16Float => AtlasFormat::Rgba16Float,
        }
    }

    /// Bytes per resolved 1× color texel.
    #[must_use]
    pub const fn bytes_per_texel(self) -> u32 {
        self.to_atlas_format().bytes_per_texel()
    }
}

/// Hardware MSAA sample count for an offscreen 3D render target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum MsaaSamples {
    /// Single-sampled (1×, renders directly into the resolved atlas texture).
    #[default]
    X1 = 1,
    /// 4× multisampling resolved directly into the 1× atlas texture at pass end.
    X4 = 4,
}

impl MsaaSamples {
    /// Returns the numeric sample count (`1` or `4`).
    #[must_use]
    pub const fn count(self) -> u32 {
        self as u32
    }
}

/// Depth buffer comparison operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompareOp {
    Always,
    Less,
    LessEqual,
    Greater,
    GreaterEqual,
}

/// Triangle face culling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CullMode {
    None,
    Front,
    Back,
}

/// Front-facing triangle winding order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FrontFace {
    Ccw,
    Cw,
}

/// Index buffer element format for indexed draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexFormat {
    Uint16,
    Uint32,
}

impl IndexFormat {
    /// Size in bytes of one index element (`2` or `4`).
    #[must_use]
    pub const fn byte_size(self) -> u32 {
        match self {
            Self::Uint16 => 2,
            Self::Uint32 => 4,
        }
    }
}

/// GPU usage category for a [`MeshBufferDesc`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeshBufferUsage {
    Vertex,
    Index,
    Uniform,
    StorageRead,
}

/// Per-vertex attribute storage format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VertexFormat {
    Float32x2,
    Float32x3,
    Float32x4,
    Float16x4,
    Unorm8x4,
}

impl VertexFormat {
    /// Size in bytes of a single attribute value.
    #[must_use]
    pub const fn byte_size(self) -> u32 {
        match self {
            Self::Float32x2 => 8,
            Self::Float32x3 => 12,
            Self::Float32x4 => 16,
            Self::Float16x4 => 8,
            Self::Unorm8x4 => 4,
        }
    }
}

/// Hardware 3D rendering capabilities queried from the active native GPU backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scene3dCapability {
    /// True when the active backend implements the `scene3d` pass contract.
    pub supported: bool,
    /// Maximum supported MSAA sample count for 3D targets.
    pub max_msaa_samples: MsaaSamples,
    /// True when `Rgba16Float` 3D targets + atlas sampling are supported.
    pub supports_rgba16f_target: bool,
    /// True when 32-bit floating-point depth (`D32Float`) is supported.
    pub supports_d32f_depth: bool,
    /// Maximum supported width/height for a 3D target (capped at [`MAX_SCENE3D_TARGET_DIM`]).
    pub max_target_dim: u32,
}

impl Scene3dCapability {
    /// Returns a capability descriptor reporting no hardware `scene3d` support.
    #[must_use]
    pub const fn unsupported() -> Self {
        Self {
            supported: false,
            max_msaa_samples: MsaaSamples::X1,
            supports_rgba16f_target: false,
            supports_d32f_depth: false,
            max_target_dim: 0,
        }
    }
}

impl Default for Scene3dCapability {
    fn default() -> Self {
        Self::unsupported()
    }
}

/// Single vertex attribute inside a [`VertexBufferLayout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    /// Shader `@location(N)` index (must be unique across all vertex layouts in a pipeline).
    pub location: u32,
    /// Byte offset from the start of each vertex/instance record.
    pub offset: u32,
    /// Element storage format.
    pub format: VertexFormat,
}

/// Vertex stream layout bound to one of the four input assembly slots (`0..4`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VertexBufferLayout {
    /// Vertex buffer slot index (`0..MAX_SCENE3D_VERTEX_SLOTS`).
    pub slot: u32,
    /// Byte stride between consecutive vertices or instances (must be `> 0`).
    pub stride: u32,
    /// When `true`, advances once per instance instead of once per vertex.
    pub step_instance: bool,
    /// Attributes sourced from this vertex buffer slot.
    pub attributes: Vec<VertexAttribute>,
}

/// Description of a GPU mesh, index, uniform, or read-only storage buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MeshBufferDesc {
    /// Stable buffer handle (re-creating an existing ID replaces the buffer).
    pub id: MeshBufferId,
    /// Intended GPU binding usage.
    pub usage: MeshBufferUsage,
    /// Buffer capacity in bytes (must be non-zero and usage-aligned).
    pub byte_len: u64,
}

impl MeshBufferDesc {
    /// Validates non-zero, usage-aligned, and D3D11/Vulkan/Metal-safe buffer length.
    pub fn validate(&self) -> Result<(), FfiError> {
        if self.byte_len == 0 {
            return Err(FfiError::Backend(
                "scene3d mesh buffer byte_len must be non-zero",
            ));
        }
        if self.byte_len > u64::from(u32::MAX) {
            return Err(FfiError::Backend(
                "scene3d mesh buffer byte_len exceeds u32::MAX",
            ));
        }
        let align = match self.usage {
            MeshBufferUsage::Index => 2,
            MeshBufferUsage::Vertex | MeshBufferUsage::Uniform | MeshBufferUsage::StorageRead => 4,
        };
        if !self.byte_len.is_multiple_of(align) {
            return Err(FfiError::Backend(
                "scene3d mesh buffer byte_len is not properly aligned",
            ));
        }
        Ok(())
    }
}

/// Description of an offscreen 3D render target backed by a zero-copy 2D atlas texture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Scene3dTargetDesc {
    /// Stable target handle (re-creating an existing ID replaces the target).
    pub id: Scene3dTargetId,
    /// Target width in pixels (`1..=MAX_SCENE3D_TARGET_DIM`).
    pub width: u32,
    /// Target height in pixels (`1..=MAX_SCENE3D_TARGET_DIM`).
    pub height: u32,
    /// Resolved 1× color attachment format.
    pub color_format: Scene3dColorFormat,
    /// MSAA sample count (`X1` or `X4`).
    ///
    /// `MsaaSamples::X4` color targets are single-pass transient attachments (enabling TBDR
    /// `Memoryless` on Apple Silicon and `TRANSIENT_ATTACHMENT` on Vulkan) and require
    /// `Scene3dPass::clear_color` to be `Some(...)`. `MsaaSamples::X1` color targets may pass
    /// `clear_color: None` to preserve prior contents.
    pub samples: MsaaSamples,
    /// Whether to allocate a `D32Float` depth attachment for this target.
    ///
    /// `depth: true` targets allocate a single-pass transient depth attachment (enabling TBDR
    /// `Memoryless` on Apple Silicon and `TRANSIENT_ATTACHMENT` on Vulkan) and require
    /// `Scene3dPass::clear_depth` to be `Some(...)`.
    pub depth: bool,
    /// Atlas texture handle registered for zero-copy 2D UI compositing of the resolved color output.
    pub color_atlas_id: AtlasTextureId,
}

impl Scene3dTargetDesc {
    /// Validates non-zero dimensions within [`MAX_SCENE3D_TARGET_DIM`] and ensures
    /// `color_atlas_id` lies in the external `scene3d` range (`>= AtlasTextureId::SCENE3D_BASE`)
    /// so it cannot collide with core 2D UI atlases (`GLYPH_CURVES`, `COLOR_RAMP`, `IMAGES`,
    /// `SHADER_DATA`).
    pub fn validate(&self) -> Result<(), FfiError> {
        if self.width == 0
            || self.height == 0
            || self.width > MAX_SCENE3D_TARGET_DIM
            || self.height > MAX_SCENE3D_TARGET_DIM
        {
            return Err(FfiError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        if !self.color_atlas_id.is_valid_scene3d_target() {
            return Err(FfiError::Backend(
                "scene3d color_atlas_id must be in external range (>= 0x0500) and cannot collide with core UI atlases",
            ));
        }
        Ok(())
    }

    /// Validates both intrinsic descriptor invariants and backend hardware capabilities.
    pub fn validate_against(&self, cap: &Scene3dCapability) -> Result<(), FfiError> {
        self.validate()?;
        if !cap.supported {
            return Err(FfiError::Backend(
                "scene3d is not supported by the active backend",
            ));
        }
        if self.width > cap.max_target_dim || self.height > cap.max_target_dim {
            return Err(FfiError::InvalidDimensions {
                width: self.width,
                height: self.height,
            });
        }
        if self.samples.count() > cap.max_msaa_samples.count() {
            return Err(FfiError::Backend(
                "scene3d MSAA sample count exceeds backend capability",
            ));
        }
        if self.color_format == Scene3dColorFormat::Rgba16Float && !cap.supports_rgba16f_target {
            return Err(FfiError::Backend(
                "scene3d Rgba16Float target is not supported",
            ));
        }
        if self.depth && !cap.supports_d32f_depth {
            return Err(FfiError::Backend(
                "scene3d D32Float depth attachment is not supported",
            ));
        }
        Ok(())
    }
}

/// Cross-OS 3D graphics pipeline description adhering to the fixed MORF 3D binding contract.
///
/// At least one complete VS+FS backend shader payload (`spirv_vs` + `spirv_fs`,
/// `dxbc_vs50` + `dxbc_ps50`, `hlsl_vs50` + `hlsl_ps50`, or `msl`) must be provided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scene3dPipelineDesc {
    /// Stable pipeline handle (re-registering an existing ID replaces the pipeline).
    pub id: Scene3dPipelineId,
    /// Little-endian SPIR-V vertex shader bytes for Vulkan (4-byte aligned, `0x07230203` magic).
    pub spirv_vs: Vec<u8>,
    /// Little-endian SPIR-V fragment shader bytes for Vulkan (4-byte aligned, `0x07230203` magic).
    pub spirv_fs: Vec<u8>,
    /// Optional precompiled Direct3D 11 SM 5.0 (`vs_5_0`) DXBC bytecode (`"DXBC"` header).
    pub dxbc_vs50: Option<Cow<'static, [u8]>>,
    /// Optional precompiled Direct3D 11 SM 5.0 (`ps_5_0`) DXBC bytecode (`"DXBC"` header).
    pub dxbc_ps50: Option<Cow<'static, [u8]>>,
    /// Optional Direct3D 11 SM 5.0 (`vs_5_0`) HLSL source compiled when `dxbc_vs50` is `None`.
    pub hlsl_vs50: Option<Cow<'static, str>>,
    /// Optional Direct3D 11 SM 5.0 (`ps_5_0`) HLSL source compiled when `dxbc_ps50` is `None`.
    pub hlsl_ps50: Option<Cow<'static, str>>,
    /// Optional Metal Shading Language 2.1 source containing both vertex and fragment entry points.
    pub msl: Option<Cow<'static, str>>,
    /// Vertex shader entry point name.
    pub vs_entry: String,
    /// Fragment shader entry point name.
    pub fs_entry: String,
    /// Input vertex buffer layouts (unique slots in `0..4`, unique attribute locations).
    pub vertex_layouts: Vec<VertexBufferLayout>,
    /// Color attachment format this pipeline renders into.
    pub color_format: Scene3dColorFormat,
    /// MSAA sample count matching the target attachment.
    pub samples: MsaaSamples,
    /// Depth test comparison operator; defaults to `Some(CompareOp::GreaterEqual)` for Reverse-Z.
    pub depth_compare: Option<CompareOp>,
    /// Whether passing fragments write to the depth buffer.
    pub depth_write: bool,
    /// Triangle face culling mode.
    pub cull_mode: CullMode,
    /// Front-facing triangle winding order.
    pub front_face: FrontFace,
    /// Enables straight-alpha source-over blending (`SrcAlpha` / `OneMinusSrcAlpha` RGB, `One` / `OneMinusSrcAlpha` Alpha) when `true`.
    pub blend_alpha: bool,
}

fn words_to_le_bytes(words: &[u32]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    bytes
}

fn is_valid_spirv(bytes: &[u8]) -> bool {
    bytes.len() >= MIN_SPIRV_BYTES
        && bytes.len().is_multiple_of(4)
        && bytes.starts_with(&SPIRV_MAGIC_LE)
}

fn is_valid_dxbc(bytes: &[u8]) -> bool {
    bytes.len() >= MIN_DXBC_BYTES && bytes.starts_with(b"DXBC")
}

fn is_valid_shader_source(src: &str) -> bool {
    !src.trim().is_empty() && !src.as_bytes().contains(&0)
}

impl Scene3dPipelineDesc {
    /// Creates a new [`Scene3dPipelineDesc`] with Reverse-Z depth defaults
    /// (`depth_compare = Some(CompareOp::GreaterEqual)`, `depth_write = true`,
    /// `cull_mode = CullMode::Back`, `front_face = FrontFace::Ccw`).
    #[must_use]
    pub fn new(
        id: Scene3dPipelineId,
        vs_entry: impl Into<String>,
        fs_entry: impl Into<String>,
    ) -> Self {
        Self {
            id,
            spirv_vs: Vec::new(),
            spirv_fs: Vec::new(),
            dxbc_vs50: None,
            dxbc_ps50: None,
            hlsl_vs50: None,
            hlsl_ps50: None,
            msl: None,
            vs_entry: vs_entry.into(),
            fs_entry: fs_entry.into(),
            vertex_layouts: Vec::new(),
            color_format: Scene3dColorFormat::Rgba8Unorm,
            samples: MsaaSamples::X1,
            depth_compare: Some(CompareOp::GreaterEqual),
            depth_write: true,
            cull_mode: CullMode::Back,
            front_face: FrontFace::Ccw,
            blend_alpha: false,
        }
    }

    /// Attaches Vulkan SPIR-V vertex and fragment shader modules from 32-bit words.
    #[must_use]
    pub fn with_spirv_words(mut self, vs_words: &[u32], fs_words: &[u32]) -> Self {
        self.spirv_vs = words_to_le_bytes(vs_words);
        self.spirv_fs = words_to_le_bytes(fs_words);
        self
    }

    /// Attaches pre-encoded little-endian Vulkan SPIR-V vertex and fragment byte slices.
    #[must_use]
    pub fn with_spirv_bytes(
        mut self,
        vs_bytes: impl Into<Vec<u8>>,
        fs_bytes: impl Into<Vec<u8>>,
    ) -> Self {
        self.spirv_vs = vs_bytes.into();
        self.spirv_fs = fs_bytes.into();
        self
    }

    /// Attaches offline-precompiled Direct3D 11 SM 5.0 (`vs_5_0` / `ps_5_0`) DXBC bytecode.
    #[must_use]
    pub fn with_dxbc(
        mut self,
        vs50: impl Into<Cow<'static, [u8]>>,
        ps50: impl Into<Cow<'static, [u8]>>,
    ) -> Self {
        self.dxbc_vs50 = Some(vs50.into());
        self.dxbc_ps50 = Some(ps50.into());
        self
    }

    /// Attaches Direct3D 11 SM 5.0 (`vs_5_0` / `ps_5_0`) HLSL sources.
    #[must_use]
    pub fn with_hlsl(
        mut self,
        vs50: impl Into<Cow<'static, str>>,
        ps50: impl Into<Cow<'static, str>>,
    ) -> Self {
        self.hlsl_vs50 = Some(vs50.into());
        self.hlsl_ps50 = Some(ps50.into());
        self
    }

    /// Attaches combined Metal Shading Language 2.1 vertex + fragment shader source.
    #[must_use]
    pub fn with_msl(mut self, msl: impl Into<Cow<'static, str>>) -> Self {
        self.msl = Some(msl.into());
        self
    }

    /// Sets the vertex buffer input layouts for this pipeline.
    #[must_use]
    pub fn with_vertex_layouts(mut self, vertex_layouts: Vec<VertexBufferLayout>) -> Self {
        self.vertex_layouts = vertex_layouts;
        self
    }

    /// Sets the target color attachment format.
    #[must_use]
    pub const fn with_color_format(mut self, color_format: Scene3dColorFormat) -> Self {
        self.color_format = color_format;
        self
    }

    /// Sets the MSAA sample count.
    #[must_use]
    pub const fn with_samples(mut self, samples: MsaaSamples) -> Self {
        self.samples = samples;
        self
    }

    /// Sets the depth comparison operator and depth-write flag.
    #[must_use]
    pub const fn with_depth(mut self, depth_compare: Option<CompareOp>, depth_write: bool) -> Self {
        self.depth_compare = depth_compare;
        self.depth_write = depth_write;
        self
    }

    /// Sets triangle culling mode and front-face winding order.
    #[must_use]
    pub const fn with_cull(mut self, cull_mode: CullMode, front_face: FrontFace) -> Self {
        self.cull_mode = cull_mode;
        self.front_face = front_face;
        self
    }

    /// Sets alpha blending enablement.
    #[must_use]
    pub const fn with_blend_alpha(mut self, blend_alpha: bool) -> Self {
        self.blend_alpha = blend_alpha;
        self
    }

    /// Validates shader payloads, entry points, vertex slots, attribute locations, and strides.
    pub fn validate(&self) -> Result<(), FfiError> {
        if self.vs_entry.is_empty() || self.vs_entry.as_bytes().contains(&0) {
            return Err(FfiError::Backend(
                "invalid scene3d vertex shader entry point",
            ));
        }
        if self.fs_entry.is_empty() || self.fs_entry.as_bytes().contains(&0) {
            return Err(FfiError::Backend(
                "invalid scene3d fragment shader entry point",
            ));
        }

        // SPIR-V VS+FS pair validation
        if self.spirv_vs.is_empty() != self.spirv_fs.is_empty() {
            return Err(FfiError::Backend(
                "incomplete scene3d SPIR-V vertex/fragment pair",
            ));
        }
        let has_spirv = !self.spirv_vs.is_empty();
        if has_spirv && (!is_valid_spirv(&self.spirv_vs) || !is_valid_spirv(&self.spirv_fs)) {
            return Err(FfiError::Backend("invalid scene3d SPIR-V binary"));
        }

        // DXBC VS+PS pair validation
        if self.dxbc_vs50.is_some() != self.dxbc_ps50.is_some() {
            return Err(FfiError::Backend(
                "incomplete scene3d DXBC vertex/pixel pair",
            ));
        }
        let has_dxbc = match (self.dxbc_vs50.as_deref(), self.dxbc_ps50.as_deref()) {
            (Some(vs), Some(ps)) => {
                if !is_valid_dxbc(vs) || !is_valid_dxbc(ps) {
                    return Err(FfiError::Backend("invalid scene3d DXBC binary"));
                }
                true
            }
            _ => false,
        };

        // HLSL VS+PS pair validation
        if self.hlsl_vs50.is_some() != self.hlsl_ps50.is_some() {
            return Err(FfiError::Backend(
                "incomplete scene3d HLSL vertex/pixel pair",
            ));
        }
        let has_hlsl = match (self.hlsl_vs50.as_deref(), self.hlsl_ps50.as_deref()) {
            (Some(vs), Some(ps)) => {
                if !is_valid_shader_source(vs) || !is_valid_shader_source(ps) {
                    return Err(FfiError::Backend("invalid scene3d HLSL source"));
                }
                true
            }
            _ => false,
        };

        // Combined MSL validation
        let has_msl = match self.msl.as_deref() {
            Some(src) => {
                if !is_valid_shader_source(src) {
                    return Err(FfiError::Backend("invalid scene3d MSL source"));
                }
                true
            }
            None => false,
        };

        if !(has_spirv || has_dxbc || has_hlsl || has_msl) {
            return Err(FfiError::Backend("scene3d pipeline has no shader payload"));
        }

        // Vertex layout validation
        if self.vertex_layouts.len() > MAX_SCENE3D_VERTEX_SLOTS {
            return Err(FfiError::Backend("too many scene3d vertex buffer slots"));
        }
        let mut seen_slots = [false; MAX_SCENE3D_VERTEX_SLOTS];
        let mut seen_locations = [0u32; MAX_SCENE3D_VERTEX_ATTRIBUTES];
        let mut total_attributes = 0usize;

        for layout in &self.vertex_layouts {
            let slot_idx = layout.slot as usize;
            if slot_idx >= MAX_SCENE3D_VERTEX_SLOTS {
                return Err(FfiError::Backend(
                    "scene3d vertex buffer slot out of bounds",
                ));
            }
            if seen_slots[slot_idx] {
                return Err(FfiError::Backend("duplicate scene3d vertex buffer slot"));
            }
            seen_slots[slot_idx] = true;

            if layout.stride == 0 {
                return Err(FfiError::Backend(
                    "scene3d vertex buffer stride must be non-zero",
                ));
            }

            for attr in &layout.attributes {
                if total_attributes >= MAX_SCENE3D_VERTEX_ATTRIBUTES {
                    return Err(FfiError::Backend("too many scene3d vertex attributes"));
                }
                if seen_locations[..total_attributes].contains(&attr.location) {
                    return Err(FfiError::Backend(
                        "duplicate scene3d vertex attribute location",
                    ));
                }
                seen_locations[total_attributes] = attr.location;
                total_attributes += 1;

                if attr
                    .offset
                    .checked_add(attr.format.byte_size())
                    .is_none_or(|end| end > layout.stride)
                {
                    return Err(FfiError::Backend(
                        "scene3d vertex attribute exceeds vertex buffer stride",
                    ));
                }
            }
        }

        Ok(())
    }
}

/// Host-to-GPU upload slice targeting a registered [`MeshBufferId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scene3dBufferUpload<'a> {
    /// Destination buffer handle.
    pub buffer: MeshBufferId,
    /// Destination byte offset inside `buffer`.
    pub offset: u64,
    /// Raw bytes to upload.
    pub bytes: &'a [u8],
}

impl Scene3dBufferUpload<'_> {
    /// Validates that `offset + bytes.len()` stays within `buffer_byte_len`.
    pub fn validate(&self, buffer_byte_len: u64) -> Result<(), FfiError> {
        let len = self.bytes.len() as u64;
        if self
            .offset
            .checked_add(len)
            .is_none_or(|end| end > buffer_byte_len)
        {
            return Err(FfiError::Backend("scene3d buffer upload out of bounds"));
        }
        Ok(())
    }
}

/// One draw call inside a [`Scene3dPass`], bound against the fixed cross-API 3D contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scene3dDraw<'a> {
    /// Registered 3D graphics pipeline to bind.
    pub pipeline: Scene3dPipelineId,
    /// Vertex buffers as `(slot, buffer)` pairs (`slot < MAX_SCENE3D_VERTEX_SLOTS`).
    pub vertex_buffers: &'a [(u32, MeshBufferId)],
    /// Optional index buffer and element format for indexed draws.
    pub index_buffer: Option<(MeshBufferId, IndexFormat)>,
    /// Optional frame/camera uniform buffer (`@group(0) @binding(0)`).
    pub frame_uniform: Option<MeshBufferId>,
    /// Optional material uniform buffer (`@group(1) @binding(0)`).
    pub material_uniform: Option<MeshBufferId>,
    /// Per-draw constant bytes (`@group(2) @binding(0)`, `<= 128 B`, multiple of 4).
    pub draw_constants: &'a [u8],
    /// Read-only storage buffers as `(slot, buffer)` pairs
    /// (`@group(2) @binding(1..=2)` -> slot `0` = binding 1, slot `1` = binding 2).
    pub storage_buffers: &'a [(u32, MeshBufferId)],
    /// Sampled atlas textures bound to fixed contract texture slots (`0..=2` for `@group(0)` and
    /// `4..=7` for `@group(1)`; slot `3` is unmapped).
    pub textures: &'a [(u32, AtlasTextureId)],
    /// Vertex count (non-indexed) or index count (indexed); must be `> 0`.
    pub vertex_or_index_count: u32,
    /// Number of instances to draw; must be `> 0`.
    pub instance_count: u32,
    /// First vertex (non-indexed) or first index (indexed).
    pub first_vertex_or_index: u32,
    /// Signed base vertex offset added to each fetched index (indexed draws).
    pub vertex_offset: i32,
}

impl Scene3dDraw<'_> {
    /// Check the exclusive end against the logical length, before issuing an indexed draw.
    pub fn validate_index_range(&self, byte_len: u64) -> Result<(), FfiError> {
        if let Some((_, format)) = self.index_buffer {
            let end = (u64::from(self.first_vertex_or_index)
                + u64::from(self.vertex_or_index_count))
            .checked_mul(u64::from(format.byte_size()));
            if end.is_none_or(|end| end > byte_len) {
                return Err(FfiError::Backend(
                    "scene3d indexed draw exceeds index buffer bounds",
                ));
            }
        }
        Ok(())
    }

    /// Validates draw counts, draw-constant bounds/alignment, and unique in-range binding slots.
    pub fn validate(&self) -> Result<(), FfiError> {
        if self.vertex_or_index_count == 0 || self.instance_count == 0 {
            return Err(FfiError::EmptyDrawCall);
        }
        if self.draw_constants.len() > MAX_SCENE3D_DRAW_CONSTANTS {
            return Err(FfiError::Backend(
                "scene3d draw constants exceed maximum 128 bytes",
            ));
        }
        if !self.draw_constants.len().is_multiple_of(4) {
            return Err(FfiError::Backend(
                "scene3d draw constants must be 4-byte aligned",
            ));
        }

        let mut seen_vb = [false; MAX_SCENE3D_VERTEX_SLOTS];
        for &(slot, _) in self.vertex_buffers {
            let idx = slot as usize;
            if idx >= MAX_SCENE3D_VERTEX_SLOTS {
                return Err(FfiError::Backend(
                    "scene3d draw vertex buffer slot out of bounds",
                ));
            }
            if seen_vb[idx] {
                return Err(FfiError::Backend(
                    "duplicate scene3d draw vertex buffer slot",
                ));
            }
            seen_vb[idx] = true;
        }

        let mut seen_sb = [false; MAX_SCENE3D_STORAGE_SLOTS];
        for &(slot, _) in self.storage_buffers {
            let idx = slot as usize;
            if idx >= MAX_SCENE3D_STORAGE_SLOTS {
                return Err(FfiError::Backend(
                    "scene3d draw storage buffer slot out of bounds",
                ));
            }
            if seen_sb[idx] {
                return Err(FfiError::Backend(
                    "duplicate scene3d draw storage buffer slot",
                ));
            }
            seen_sb[idx] = true;
        }

        let mut seen_tex = [false; MAX_SCENE3D_TEXTURE_SLOTS];
        for &(slot, _) in self.textures {
            let idx = slot as usize;
            if slot == 3 || idx >= MAX_SCENE3D_TEXTURE_SLOTS {
                return Err(FfiError::Backend(
                    "scene3d draw texture slot must be in 0..=2 or 4..=7 (slot 3 is unmapped)",
                ));
            }
            if seen_tex[idx] {
                return Err(FfiError::Backend("duplicate scene3d draw texture slot"));
            }
            seen_tex[idx] = true;
        }

        Ok(())
    }

    /// Computes submitted triangle count assuming triangle-list topology.
    #[must_use]
    pub const fn triangle_count(&self) -> u64 {
        (self.vertex_or_index_count as u64 / 3).saturating_mul(self.instance_count as u64)
    }
}

/// One offscreen 3D render pass targeting a [`Scene3dTargetId`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Scene3dPass<'a> {
    /// Registered offscreen target to render into and resolve to its atlas texture.
    pub target: Scene3dTargetId,
    /// Optional RGBA clear color.
    ///
    /// `MsaaSamples::X4` color targets are single-pass transient attachments (enabling TBDR
    /// `Memoryless` on Apple Silicon and `TRANSIENT_ATTACHMENT` on Vulkan) and require
    /// `clear_color: Some(...)` when `samples == MsaaSamples::X4`. `MsaaSamples::X1` color
    /// targets may pass `clear_color: None` to preserve prior contents.
    pub clear_color: Option<[f32; 4]>,
    /// Optional depth clear value (`Some(0.0)` for Reverse-Z).
    ///
    /// `depth: true` targets are single-pass transient attachments (enabling TBDR `Memoryless`
    /// on Apple Silicon and `TRANSIENT_ATTACHMENT` on Vulkan) and require
    /// `clear_depth: Some(...)` when `depth == true`.
    pub clear_depth: Option<f32>,
    /// Optional viewport `[x, y, width, height]` in target pixels (`None` uses the full target).
    pub viewport: Option<[f32; 4]>,
    /// Sequence of draw calls executed inside this render pass.
    pub draws: &'a [Scene3dDraw<'a>],
}

impl Scene3dPass<'_> {
    /// Validates clear values, viewport rectangle, and every draw call in the pass.
    pub fn validate(&self) -> Result<(), FfiError> {
        if let Some(color) = self.clear_color
            && !color.iter().all(|c| c.is_finite())
        {
            return Err(FfiError::Backend(
                "scene3d clear_color must contain finite values",
            ));
        }
        if let Some(depth) = self.clear_depth
            && (!depth.is_finite() || !(0.0..=1.0).contains(&depth))
        {
            return Err(FfiError::Backend(
                "scene3d clear_depth must be finite and within [0.0, 1.0]",
            ));
        }
        if let Some([x, y, w, h]) = self.viewport
            && (!x.is_finite()
                || !y.is_finite()
                || !w.is_finite()
                || !h.is_finite()
                || x < 0.0
                || y < 0.0
                || w <= 0.0
                || h <= 0.0)
        {
            return Err(FfiError::Backend("invalid scene3d viewport"));
        }
        for draw in self.draws {
            draw.validate()?;
        }
        Ok(())
    }
}

/// Telemetry and resolved atlas handle returned by [`Scene3dExecutor::execute_scene3d_pass`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scene3dReceipt {
    /// Number of draw calls submitted in the pass.
    pub draw_calls: u32,
    /// Total triangles submitted across all draw calls in the pass.
    pub triangles_submitted: u64,
    /// Atlas texture handle containing the 1× resolved color output ready for 2D UI sampling.
    pub resolved_atlas_id: AtlasTextureId,
}

/// Native GPU backend contract for zero-copy 3D-in-2D render passes.
pub trait Scene3dExecutor {
    /// Queries hardware `scene3d` capabilities for the active backend.
    fn scene3d_capability(&self) -> Scene3dCapability;

    /// Creates (or replaces) an offscreen 3D render target and registers its resolved 1× color
    /// image directly in the backend atlas table, returning its [`AtlasTextureId`].
    fn create_scene3d_target(
        &mut self,
        desc: Scene3dTargetDesc,
    ) -> Result<AtlasTextureId, FfiError>;

    /// Destroys a registered 3D render target and its backing attachments if present.
    fn destroy_scene3d_target(&mut self, id: Scene3dTargetId);

    /// Returns the registered [`AtlasTextureId`] for `id` if the target currently exists.
    fn target_color_atlas_id(&self, id: Scene3dTargetId) -> Option<AtlasTextureId>;

    /// Allocates (or replaces) a GPU mesh, index, uniform, or read-only storage buffer.
    fn create_mesh_buffer(&mut self, desc: MeshBufferDesc) -> Result<(), FfiError>;

    /// Destroys a registered mesh buffer if present.
    fn destroy_mesh_buffer(&mut self, id: MeshBufferId);

    /// Uploads raw bytes into a registered mesh buffer at `upload.offset`.
    fn upload_mesh_buffer(&mut self, upload: Scene3dBufferUpload<'_>) -> Result<(), FfiError>;

    /// Registers (or replaces) a cross-OS 3D graphics pipeline.
    fn register_scene3d_pipeline(&mut self, desc: Scene3dPipelineDesc) -> Result<(), FfiError>;

    /// Destroys a registered 3D graphics pipeline if present.
    fn destroy_scene3d_pipeline(&mut self, id: Scene3dPipelineId);

    /// Executes an offscreen 3D render pass, resolving MSAA directly into the target's atlas
    /// texture and emitting the barrier required for subsequent 2D fragment sampling.
    fn execute_scene3d_pass(&mut self, pass: &Scene3dPass<'_>) -> Result<Scene3dReceipt, FfiError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_spirv_words() -> [u32; 5] {
        [0x0723_0203u32, 0x0001_0300, 0, 1, 0]
    }

    fn valid_dxbc() -> Vec<u8> {
        let mut buf = vec![0u8; MIN_DXBC_BYTES];
        buf[..4].copy_from_slice(b"DXBC");
        buf
    }

    fn sample_vertex_layout() -> VertexBufferLayout {
        VertexBufferLayout {
            slot: 0,
            stride: 32,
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
                    format: VertexFormat::Float32x3,
                },
                VertexAttribute {
                    location: 2,
                    offset: 24,
                    format: VertexFormat::Float32x2,
                },
            ],
        }
    }

    fn sample_draw<'a>(draw_constants: &'a [u8]) -> Scene3dDraw<'a> {
        Scene3dDraw {
            pipeline: Scene3dPipelineId(1),
            vertex_buffers: &[(0, MeshBufferId(1))],
            index_buffer: Some((MeshBufferId(2), IndexFormat::Uint32)),
            frame_uniform: Some(MeshBufferId(3)),
            material_uniform: Some(MeshBufferId(4)),
            draw_constants,
            storage_buffers: &[(0, MeshBufferId(5)), (1, MeshBufferId(6))],
            textures: &[(0, AtlasTextureId(0x500)), (4, AtlasTextureId(0x501))],
            vertex_or_index_count: 36,
            instance_count: 2,
            first_vertex_or_index: 0,
            vertex_offset: 0,
        }
    }

    #[test]
    fn index_range_includes_first_index_and_does_not_wrap() {
        let mut draw = sample_draw(&[]);
        draw.first_vertex_or_index = 2;
        assert!(draw.validate_index_range(152).is_ok());
        assert!(draw.validate_index_range(151).is_err());
        draw.first_vertex_or_index = u32::MAX;
        assert!(draw.validate_index_range(u64::from(u32::MAX) * 4).is_err());
    }

    #[test]
    fn capability_and_format_helpers() {
        let cap = Scene3dCapability::unsupported();
        assert!(!cap.supported);
        assert_eq!(cap.max_msaa_samples, MsaaSamples::X1);
        assert_eq!(cap.max_msaa_samples.count(), 1);
        assert_eq!(MsaaSamples::X4.count(), 4);
        assert!(!cap.supports_rgba16f_target);
        assert!(!cap.supports_d32f_depth);
        assert_eq!(cap.max_target_dim, 0);
        assert_eq!(Scene3dCapability::default(), cap);

        assert_eq!(
            Scene3dColorFormat::Rgba8Unorm.to_atlas_format(),
            AtlasFormat::Rgba8Unorm
        );
        assert_eq!(
            Scene3dColorFormat::Rgba16Float.to_atlas_format(),
            AtlasFormat::Rgba16Float
        );
        assert_eq!(Scene3dColorFormat::Rgba8Unorm.bytes_per_texel(), 4);
        assert_eq!(Scene3dColorFormat::Rgba16Float.bytes_per_texel(), 8);

        assert_eq!(VertexFormat::Float32x2.byte_size(), 8);
        assert_eq!(VertexFormat::Float32x3.byte_size(), 12);
        assert_eq!(VertexFormat::Float32x4.byte_size(), 16);
        assert_eq!(VertexFormat::Float16x4.byte_size(), 8);
        assert_eq!(VertexFormat::Unorm8x4.byte_size(), 4);
    }

    #[test]
    fn target_desc_validation_checks_bounds_and_capability() {
        let base = Scene3dTargetDesc {
            id: Scene3dTargetId(1),
            width: 1024,
            height: 768,
            color_format: Scene3dColorFormat::Rgba16Float,
            samples: MsaaSamples::X4,
            depth: true,
            color_atlas_id: AtlasTextureId(0x500),
        };
        assert!(base.validate().is_ok());

        // Zero width or height rejected.
        assert!(Scene3dTargetDesc { width: 0, ..base }.validate().is_err());
        assert!(Scene3dTargetDesc { height: 0, ..base }.validate().is_err());
        for reserved in [
            AtlasTextureId::GLYPH_CURVES,
            AtlasTextureId::COLOR_RAMP,
            AtlasTextureId::IMAGES,
            AtlasTextureId::SHADER_DATA,
            AtlasTextureId::COMPUTE_TARGET,
        ] {
            assert!(
                Scene3dTargetDesc {
                    color_atlas_id: reserved,
                    ..base
                }
                .validate()
                .is_err(),
                "reserved atlas id {reserved:?} must be rejected for scene3d target"
            );
        }
        assert!(
            Scene3dTargetDesc {
                color_atlas_id: AtlasTextureId::SCENE3D_BASE,
                ..base
            }
            .validate()
            .is_ok()
        );

        // Dimensions > MAX_SCENE3D_TARGET_DIM rejected.
        assert!(
            Scene3dTargetDesc {
                width: MAX_SCENE3D_TARGET_DIM,
                ..base
            }
            .validate()
            .is_ok()
        );
        assert!(
            Scene3dTargetDesc {
                width: MAX_SCENE3D_TARGET_DIM + 1,
                ..base
            }
            .validate()
            .is_err()
        );
        assert!(
            Scene3dTargetDesc {
                height: MAX_SCENE3D_TARGET_DIM + 1,
                ..base
            }
            .validate()
            .is_err()
        );

        // Capability checks.
        assert!(
            base.validate_against(&Scene3dCapability::unsupported())
                .is_err()
        );
        let cap = Scene3dCapability {
            supported: true,
            max_msaa_samples: MsaaSamples::X4,
            supports_rgba16f_target: true,
            supports_d32f_depth: true,
            max_target_dim: 4096,
        };
        assert!(base.validate_against(&cap).is_ok());
        assert!(
            base.validate_against(&Scene3dCapability {
                max_msaa_samples: MsaaSamples::X1,
                ..cap
            })
            .is_err()
        );
        assert!(
            base.validate_against(&Scene3dCapability {
                supports_rgba16f_target: false,
                ..cap
            })
            .is_err()
        );
        assert!(
            base.validate_against(&Scene3dCapability {
                supports_d32f_depth: false,
                ..cap
            })
            .is_err()
        );
    }

    #[test]
    fn mesh_buffer_desc_validation() {
        assert!(
            MeshBufferDesc {
                id: MeshBufferId(1),
                usage: MeshBufferUsage::Vertex,
                byte_len: 128
            }
            .validate()
            .is_ok()
        );
        // 3 u16 indices = 6 bytes is valid for Index buffers.
        assert!(
            MeshBufferDesc {
                id: MeshBufferId(2),
                usage: MeshBufferUsage::Index,
                byte_len: 6
            }
            .validate()
            .is_ok()
        );
        // Zero length rejected.
        assert!(
            MeshBufferDesc {
                id: MeshBufferId(3),
                usage: MeshBufferUsage::Uniform,
                byte_len: 0
            }
            .validate()
            .is_err()
        );
        // Misaligned lengths rejected.
        assert!(
            MeshBufferDesc {
                id: MeshBufferId(4),
                usage: MeshBufferUsage::Index,
                byte_len: 3
            }
            .validate()
            .is_err()
        );
        assert!(
            MeshBufferDesc {
                id: MeshBufferId(5),
                usage: MeshBufferUsage::StorageRead,
                byte_len: 6,
            }
            .validate()
            .is_err()
        );
        // Oversized (> u32::MAX) rejected.
        assert!(
            MeshBufferDesc {
                id: MeshBufferId(6),
                usage: MeshBufferUsage::Vertex,
                byte_len: u64::from(u32::MAX) + 4,
            }
            .validate()
            .is_err()
        );

        // Buffer upload bounds validation.
        let upload = Scene3dBufferUpload {
            buffer: MeshBufferId(1),
            offset: 12,
            bytes: &[0u8; 4],
        };
        assert!(upload.validate(16).is_ok());
        assert!(upload.validate(15).is_err());
    }

    #[test]
    fn pipeline_desc_defaults_and_shader_payload_validation() {
        let base = Scene3dPipelineDesc::new(Scene3dPipelineId(1), "vs_main", "fs_main")
            .with_vertex_layouts(vec![sample_vertex_layout()]);

        // Defaults to Reverse-Z depth testing.
        assert_eq!(base.depth_compare, Some(CompareOp::GreaterEqual));
        assert!(base.depth_write);
        assert_eq!(base.cull_mode, CullMode::Back);
        assert_eq!(base.front_face, FrontFace::Ccw);
        assert!(!base.blend_alpha);

        // Missing shader payload rejected.
        assert!(base.validate().is_err());

        // Valid SPIR-V payload accepted.
        let words = valid_spirv_words();
        let spirv_ok = base.clone().with_spirv_words(&words, &words);
        assert!(spirv_ok.validate().is_ok());

        // Bad SPIR-V magic rejected.
        let mut bad_spirv = spirv_ok.clone();
        bad_spirv.spirv_vs[0] = 0xFF;
        assert!(bad_spirv.validate().is_err());

        // Unaligned SPIR-V rejected.
        let mut unaligned_spirv = spirv_ok.clone();
        unaligned_spirv.spirv_fs.push(0);
        assert!(unaligned_spirv.validate().is_err());

        // Incomplete SPIR-V pair rejected.
        let mut half_spirv = spirv_ok;
        half_spirv.spirv_fs.clear();
        assert!(half_spirv.validate().is_err());

        // Valid DXBC accepted; bad DXBC magic / short buffer / incomplete pair rejected.
        let dxbc = valid_dxbc();
        assert!(
            base.clone()
                .with_dxbc(dxbc.clone(), dxbc.clone())
                .validate()
                .is_ok()
        );
        assert!(
            base.clone()
                .with_dxbc(&b"NOPE"[..], dxbc.clone())
                .validate()
                .is_err()
        );
        let mut bad_dxbc_magic = dxbc.clone();
        bad_dxbc_magic[0] = b'X';
        assert!(
            base.clone()
                .with_dxbc(dxbc.clone(), bad_dxbc_magic)
                .validate()
                .is_err()
        );
        let mut half_dxbc = base.clone().with_dxbc(dxbc.clone(), dxbc);
        half_dxbc.dxbc_ps50 = None;
        assert!(half_dxbc.validate().is_err());

        // Valid HLSL & MSL accepted; blank or NUL-containing rejected.
        assert!(
            base.clone()
                .with_hlsl("void vs_main() {}", "void fs_main() {}")
                .validate()
                .is_ok()
        );
        assert!(
            base.clone()
                .with_hlsl("   ", "void fs_main() {}")
                .validate()
                .is_err()
        );
        assert!(
            base.clone()
                .with_msl("vertex void vs_main() {} fragment void fs_main() {}")
                .validate()
                .is_ok()
        );
        assert!(base.clone().with_msl("\0bad").validate().is_err());

        // Empty entry points rejected.
        let mut empty_vs = base.clone().with_msl("vertex void v() {}");
        empty_vs.vs_entry.clear();
        assert!(empty_vs.validate().is_err());
        let mut empty_fs = base.with_msl("vertex void v() {}");
        empty_fs.fs_entry.clear();
        assert!(empty_fs.validate().is_err());
    }

    #[test]
    fn pipeline_desc_vertex_layout_validation() {
        let mk = |layouts: Vec<VertexBufferLayout>| {
            Scene3dPipelineDesc::new(Scene3dPipelineId(2), "vs_main", "fs_main")
                .with_msl("vertex void vs_main() {} fragment void fs_main() {}")
                .with_vertex_layouts(layouts)
        };

        // Valid multi-slot vertex + instance layout.
        let inst_layout = VertexBufferLayout {
            slot: 1,
            stride: 16,
            step_instance: true,
            attributes: vec![VertexAttribute {
                location: 3,
                offset: 0,
                format: VertexFormat::Float32x4,
            }],
        };
        assert!(
            mk(vec![sample_vertex_layout(), inst_layout])
                .validate()
                .is_ok()
        );

        // Out-of-bounds vertex slot (>= 4) rejected.
        let oob_slot = VertexBufferLayout {
            slot: MAX_SCENE3D_VERTEX_SLOTS as u32,
            ..sample_vertex_layout()
        };
        assert!(mk(vec![oob_slot]).validate().is_err());

        // Duplicate vertex slot rejected.
        let dup_slot = VertexBufferLayout {
            slot: 0,
            stride: 8,
            step_instance: false,
            attributes: vec![VertexAttribute {
                location: 5,
                offset: 0,
                format: VertexFormat::Float16x4,
            }],
        };
        assert!(
            mk(vec![sample_vertex_layout(), dup_slot])
                .validate()
                .is_err()
        );

        // Duplicate attribute locations (same slot and across slots) rejected.
        let dup_loc_same_slot = VertexBufferLayout {
            slot: 0,
            stride: 16,
            step_instance: false,
            attributes: vec![
                VertexAttribute {
                    location: 0,
                    offset: 0,
                    format: VertexFormat::Float32x2,
                },
                VertexAttribute {
                    location: 0,
                    offset: 8,
                    format: VertexFormat::Float32x2,
                },
            ],
        };
        assert!(mk(vec![dup_loc_same_slot]).validate().is_err());

        let dup_loc_cross_slot = VertexBufferLayout {
            slot: 1,
            stride: 16,
            step_instance: true,
            attributes: vec![VertexAttribute {
                location: 1,
                offset: 0,
                format: VertexFormat::Float32x4,
            }],
        };
        assert!(
            mk(vec![sample_vertex_layout(), dup_loc_cross_slot])
                .validate()
                .is_err()
        );

        // Zero stride rejected.
        let zero_stride = VertexBufferLayout {
            stride: 0,
            attributes: Vec::new(),
            ..sample_vertex_layout()
        };
        assert!(mk(vec![zero_stride]).validate().is_err());

        // Attribute exceeding stride rejected (offset 24 + 12 = 36 > 32).
        let attr_oob = VertexBufferLayout {
            slot: 0,
            stride: 32,
            step_instance: false,
            attributes: vec![VertexAttribute {
                location: 0,
                offset: 24,
                format: VertexFormat::Float32x3,
            }],
        };
        assert!(mk(vec![attr_oob]).validate().is_err());
    }

    #[test]
    fn pass_and_draw_validation() {
        let constants_ok = [0u8; 64];
        let draw_ok = sample_draw(&constants_ok);
        assert_eq!(draw_ok.triangle_count(), 24);

        let pass_ok = Scene3dPass {
            target: Scene3dTargetId(1),
            clear_color: Some([0.0, 0.0, 0.0, 1.0]),
            clear_depth: Some(0.0),
            viewport: Some([0.0, 0.0, 640.0, 480.0]),
            draws: &[draw_ok],
        };
        assert!(pass_ok.validate().is_ok());

        // draw_constants > 128 B rejected.
        let constants_big = [0u8; MAX_SCENE3D_DRAW_CONSTANTS + 4];
        let draw_big = sample_draw(&constants_big);
        assert!(
            Scene3dPass {
                draws: &[draw_big],
                ..pass_ok
            }
            .validate()
            .is_err()
        );

        // Unaligned draw_constants rejected.
        let constants_unaligned = [0u8; 6];
        let draw_unaligned = sample_draw(&constants_unaligned);
        assert!(
            Scene3dPass {
                draws: &[draw_unaligned],
                ..pass_ok
            }
            .validate()
            .is_err()
        );

        // Zero instance_count rejected.
        let draw_zero_inst = Scene3dDraw {
            instance_count: 0,
            ..draw_ok
        };
        assert!(
            Scene3dPass {
                draws: &[draw_zero_inst],
                ..pass_ok
            }
            .validate()
            .is_err()
        );

        // Zero vertex_or_index_count rejected.
        let draw_zero_verts = Scene3dDraw {
            vertex_or_index_count: 0,
            ..draw_ok
        };
        assert!(
            Scene3dPass {
                draws: &[draw_zero_verts],
                ..pass_ok
            }
            .validate()
            .is_err()
        );

        // Out-of-bounds vertex/storage/texture slots rejected.
        let draw_bad_vb = Scene3dDraw {
            vertex_buffers: &[(4, MeshBufferId(1))],
            ..draw_ok
        };
        assert!(draw_bad_vb.validate().is_err());
        let draw_bad_sb = Scene3dDraw {
            storage_buffers: &[(2, MeshBufferId(1))],
            ..draw_ok
        };
        assert!(draw_bad_sb.validate().is_err());
        let draw_bad_tex = Scene3dDraw {
            textures: &[(8, AtlasTextureId(1))],
            ..draw_ok
        };
        assert!(draw_bad_tex.validate().is_err());

        // Unmapped texture slot 3 rejected; all mapped slots (0..=2, 4..=7) accepted.
        let draw_unmapped_tex_slot3 = Scene3dDraw {
            textures: &[(3, AtlasTextureId(1))],
            ..draw_ok
        };
        assert!(draw_unmapped_tex_slot3.validate().is_err());
        assert!(
            Scene3dPass {
                draws: &[draw_unmapped_tex_slot3],
                ..pass_ok
            }
            .validate()
            .is_err()
        );
        let draw_all_mapped_tex = Scene3dDraw {
            textures: &[
                (0, AtlasTextureId(0x500)),
                (1, AtlasTextureId(0x501)),
                (2, AtlasTextureId(0x502)),
                (4, AtlasTextureId(0x504)),
                (5, AtlasTextureId(0x505)),
                (6, AtlasTextureId(0x506)),
                (7, AtlasTextureId(0x507)),
            ],
            ..draw_ok
        };
        assert!(draw_all_mapped_tex.validate().is_ok());

        // Invalid clear_depth / viewport rejected.
        assert!(
            Scene3dPass {
                clear_depth: Some(1.5),
                ..pass_ok
            }
            .validate()
            .is_err()
        );
        assert!(
            Scene3dPass {
                clear_depth: Some(f32::NAN),
                ..pass_ok
            }
            .validate()
            .is_err()
        );
        assert!(
            Scene3dPass {
                viewport: Some([0.0, 0.0, 0.0, 100.0]),
                ..pass_ok
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn executor_trait_is_object_safe() {
        fn _assert_dyn(_: &mut dyn Scene3dExecutor) {}
    }
}
