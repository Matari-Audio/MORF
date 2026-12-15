#![forbid(unsafe_code)]

//! Offline WESL + Naga 3D shader baker and Fixed Cross-API 3D Binding Contract
//! enforcer for MORF `scene3d`.

mod sha256;

use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use naga::back::{hlsl, msl, spv};
use naga::front::wgsl;
use naga::proc::Layouter;
use naga::valid::{Capabilities, ModuleInfo, ValidationFlags, Validator};
use naga::{
    AddressSpace, ImageClass, Module, ResourceBinding, ShaderStage, StorageAccess, TypeInner,
};
use wesl::Compiler;

/// Maximum byte size allowed for `@group(2) @binding(0)` draw constants.
pub const MAX_DRAW_CONSTANTS_BYTES: u32 = 128;

/// Dedicated Metal buffer slot reserved for Naga's runtime-array `_mslBufferSizes`
/// table when a shader indexes runtime-sized `storage<read>` arrays.
pub const METAL_BUFFER_SIZES_SLOT: u32 = 30;

/// Relative path to the shader source root inside `morf-shader-xtask`.
pub const SHADERS_DIR_NAME: &str = "shaders";

/// Relative path to the generated shader artifacts directory.
pub const GENERATED_DIR_NAME: &str = "generated";

/// Deterministic lockfile filename recording source and generated SHA-256 hashes.
pub const LOCKFILE_NAME: &str = "shaders.lock.json";

/// Structured error returned by shader baking, contract validation, or drift checks.
#[derive(Debug)]
pub enum BakeError {
    /// WESL module resolution or compilation failed.
    WeslCompile { shader: String, message: String },
    /// Naga failed to parse the WGSL emitted by WESL.
    WgslParse { shader: String, message: String },
    /// Naga failed to validate the parsed WGSL module.
    NagaValidate { shader: String, message: String },
    /// Naga failed to compute memory layouts for validation.
    Layout { shader: String, message: String },
    /// A global resource violated the Fixed Cross-API 3D Binding Contract.
    ContractViolation {
        shader: String,
        variable: String,
        group: u32,
        binding: u32,
        reason: String,
    },
    /// SPIR-V 1.3 generation failed.
    SpvWrite { shader: String, message: String },
    /// HLSL SM 5.0 generation failed.
    HlslWrite { shader: String, message: String },
    /// HLSL SM 5.0 sampler lowering or verification failed.
    HlslSm5Lower { shader: String, message: String },
    /// MSL 2.1 generation failed.
    MslWrite { shader: String, message: String },
    /// Filesystem I/O failure.
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Generated artifacts or lockfile drifted from current sources.
    Drift { diffs: Vec<String> },
}

impl fmt::Display for BakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WeslCompile { shader, message } => {
                write!(f, "[{shader}] WESL compilation failed: {message}")
            }
            Self::WgslParse { shader, message } => {
                write!(f, "[{shader}] WGSL parse failed: {message}")
            }
            Self::NagaValidate { shader, message } => {
                write!(f, "[{shader}] Naga validation failed: {message}")
            }
            Self::Layout { shader, message } => {
                write!(f, "[{shader}] Naga layout calculation failed: {message}")
            }
            Self::ContractViolation {
                shader,
                variable,
                group,
                binding,
                reason,
            } => write!(
                f,
                "[{shader}] binding contract violation on `{variable}` (@group({group}) @binding({binding})): {reason}"
            ),
            Self::SpvWrite { shader, message } => {
                write!(f, "[{shader}] SPIR-V 1.3 codegen failed: {message}")
            }
            Self::HlslWrite { shader, message } => {
                write!(f, "[{shader}] HLSL SM 5.0 codegen failed: {message}")
            }
            Self::HlslSm5Lower { shader, message } => {
                write!(
                    f,
                    "[{shader}] HLSL SM 5.0 sampler lowering failed: {message}"
                )
            }
            Self::MslWrite { shader, message } => {
                write!(f, "[{shader}] MSL 2.1 codegen failed: {message}")
            }
            Self::Io { path, source } => {
                write!(f, "I/O error at `{}`: {source}", path.display())
            }
            Self::Drift { diffs } => {
                writeln!(f, "baked shader artifacts drifted from sources:")?;
                for diff in diffs {
                    writeln!(f, "  - {diff}")?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for BakeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Cross-API compiled outputs for a single entry shader.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BakedShader {
    /// Entry shader stem (e.g. `unlit_triangle`, `pbr_modal`).
    pub name: String,
    /// Intermediate WGSL emitted by `wesl`.
    pub wgsl: String,
    /// SPIR-V 1.3 binary (little-endian `u32` words, Vulkan 1.1 compatible).
    pub spv: Vec<u8>,
    /// Direct3D 11 HLSL Shader Model 5.0 source (`vs_5_0` / `ps_5_0`).
    pub hlsl: String,
    /// Metal Shading Language 2.1 source (`macos-metal2.1`).
    pub metal: String,
}

/// Complete deterministic output of baking all shaders under a project root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BakeBundle {
    /// Baked shaders sorted by entry name.
    pub shaders: Vec<BakedShader>,
    /// Deterministic map of relative generated paths (`generated/<name>.<ext>`) to raw bytes.
    pub generated_files: BTreeMap<String, Vec<u8>>,
    /// Deterministic `shaders.lock.json` content.
    pub lockfile_json: String,
}

/// Builds the Fixed Cross-API 3D Binding Contract map for HLSL SM 5.0.
///
/// - `@group(0) @binding(0)` -> `b0`
/// - `@group(0) @binding(1..=3)` -> `t0..t2`
/// - `@group(0) @binding(4..=5)` -> `s0..s1` (lowered to direct SM 5.0 registers)
/// - `@group(1) @binding(0)` -> `b1`
/// - `@group(1) @binding(1..=4)` -> `t4..t7`
/// - `@group(2) @binding(0)` -> `b2`
/// - `@group(2) @binding(1..=2)` -> `t8..t9`
/// - `@group(2) @binding(3)` -> `u0` (compute-only RW storage)
pub fn fixed_hlsl_binding_map() -> hlsl::BindingMap {
    let mut map = hlsl::BindingMap::new();
    let target = |register: u32| hlsl::BindTarget {
        space: 0,
        register,
        binding_array_size: None,
        dynamic_storage_buffer_offsets_index: None,
        restrict_indexing: false,
    };

    // Group 0: Frame / IBL
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 0,
        },
        target(0),
    ); // b0
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 1,
        },
        target(0),
    ); // t0
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 2,
        },
        target(1),
    ); // t1
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 3,
        },
        target(2),
    ); // t2
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 4,
        },
        target(0),
    ); // s0
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 5,
        },
        target(1),
    ); // s1

    // Group 1: Material
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 0,
        },
        target(1),
    ); // b1
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 1,
        },
        target(4),
    ); // t4
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 2,
        },
        target(5),
    ); // t5
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 3,
        },
        target(6),
    ); // t6
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 4,
        },
        target(7),
    ); // t7

    // Group 2: Dynamic / Modal Deformation
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 0,
        },
        target(2),
    ); // b2
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 1,
        },
        target(8),
    ); // t8
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 2,
        },
        target(9),
    ); // t9
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 3,
        },
        target(0),
    ); // u0

    map
}

/// Builds the Fixed Cross-API 3D Binding Contract map for Metal Shading Language 2.1.
///
/// - `@group(0) @binding(0)` -> `buffer(0)`
/// - `@group(0) @binding(1..=3)` -> `texture(0..2)`
/// - `@group(0) @binding(4..=5)` -> `sampler(0..1)`
/// - `@group(1) @binding(0)` -> `buffer(1)`
/// - `@group(1) @binding(1..=4)` -> `texture(4..7)`
/// - `@group(2) @binding(0)` -> `buffer(2)`
/// - `@group(2) @binding(1..=2)` -> `buffer(8..9)`
/// - `@group(2) @binding(3)` -> `buffer(10)` (mutable, compute-only)
pub fn fixed_msl_binding_map() -> msl::BindingMap {
    let mut map = msl::BindingMap::new();
    let buffer = |slot: u8, mutable: bool| msl::BindTarget {
        buffer: Some(slot),
        texture: None,
        sampler: None,
        external_texture: None,
        mutable,
    };
    let texture = |slot: u8| msl::BindTarget {
        buffer: None,
        texture: Some(slot),
        sampler: None,
        external_texture: None,
        mutable: false,
    };
    let sampler = |slot: u8| msl::BindTarget {
        buffer: None,
        texture: None,
        sampler: Some(msl::BindSamplerTarget::Resource(slot)),
        external_texture: None,
        mutable: false,
    };

    // Group 0: Frame / IBL
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 0,
        },
        buffer(0, false),
    );
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 1,
        },
        texture(0),
    );
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 2,
        },
        texture(1),
    );
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 3,
        },
        texture(2),
    );
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 4,
        },
        sampler(0),
    );
    map.insert(
        ResourceBinding {
            group: 0,
            binding: 5,
        },
        sampler(1),
    );

    // Group 1: Material
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 0,
        },
        buffer(1, false),
    );
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 1,
        },
        texture(4),
    );
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 2,
        },
        texture(5),
    );
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 3,
        },
        texture(6),
    );
    map.insert(
        ResourceBinding {
            group: 1,
            binding: 4,
        },
        texture(7),
    );

    // Group 2: Dynamic / Modal Deformation
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 0,
        },
        buffer(2, false),
    );
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 1,
        },
        buffer(8, false),
    );
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 2,
        },
        buffer(9, false),
    );
    map.insert(
        ResourceBinding {
            group: 2,
            binding: 3,
        },
        buffer(10, true),
    );

    map
}

/// Validates every resource-bound `GlobalVariable` in `module` against the
/// Fixed Cross-API 3D Binding Contract.
pub fn validate_binding_contract(
    shader: &str,
    module: &Module,
    info: &ModuleInfo,
) -> Result<(), BakeError> {
    let mut layouter = Layouter::default();
    layouter
        .update(module.to_ctx())
        .map_err(|err| BakeError::Layout {
            shader: shader.to_owned(),
            message: err.to_string(),
        })?;

    let mut seen_group2_binding1 = false;

    for (handle, var) in module.global_variables.iter() {
        let Some(ResourceBinding { group, binding }) = var.binding else {
            continue;
        };

        let var_name = var
            .name
            .clone()
            .unwrap_or_else(|| format!("global_{}", handle.index()));
        let ty = &module.types[var.ty].inner;

        let violation = |reason: String| BakeError::ContractViolation {
            shader: shader.to_owned(),
            variable: var_name.clone(),
            group,
            binding,
            reason,
        };

        let is_sampled_texture = matches!(
            ty,
            TypeInner::Image {
                class: ImageClass::Sampled { .. } | ImageClass::Depth { .. },
                ..
            }
        );
        let is_sampler = matches!(ty, TypeInner::Sampler { .. });

        match (group, binding) {
            (0, 0) | (1, 0) => {
                if var.space != AddressSpace::Uniform {
                    return Err(violation(format!(
                        "expected `var<uniform>`, found address space `{:?}`",
                        var.space
                    )));
                }
            }
            (0, 1..=3) | (1, 1..=4) => {
                if var.space != AddressSpace::Handle || !is_sampled_texture {
                    return Err(violation(format!(
                        "expected sampled texture handle, found space `{:?}` / type `{:?}`",
                        var.space, ty
                    )));
                }
            }
            (0, 4..=5) => {
                if var.space != AddressSpace::Handle || !is_sampler {
                    return Err(violation(format!(
                        "expected sampler handle, found space `{:?}` / type `{:?}`",
                        var.space, ty
                    )));
                }
            }
            (2, 0) => {
                if var.space != AddressSpace::Uniform {
                    return Err(violation(format!(
                        "expected draw constants `var<uniform>`, found address space `{:?}`",
                        var.space
                    )));
                }
                let size_bytes = layouter[var.ty].size;
                if size_bytes > MAX_DRAW_CONSTANTS_BYTES {
                    return Err(violation(format!(
                        "draw constants uniform size is {size_bytes} bytes, exceeding the {MAX_DRAW_CONSTANTS_BYTES}-byte limit"
                    )));
                }
            }
            (2, 1) => {
                match var.space {
                    AddressSpace::Storage { access } if !access.contains(StorageAccess::STORE) => {}
                    other => {
                        return Err(violation(format!(
                            "expected read-only storage buffer `var<storage, read>`, found `{other:?}`"
                        )));
                    }
                }
                seen_group2_binding1 = true;
            }
            (2, 2) => {
                match var.space {
                    AddressSpace::Storage { access } if !access.contains(StorageAccess::STORE) => {}
                    other => {
                        return Err(violation(format!(
                            "expected read-only storage buffer `var<storage, read>`, found `{other:?}`"
                        )));
                    }
                }
                if !seen_group2_binding1 {
                    return Err(violation(
                        "@group(2) @binding(2) requires @group(2) @binding(1) to be declared before it in module order for Metal _mslBufferSizes buffer(30) alignment"
                            .to_owned(),
                    ));
                }
            }
            (2, 3) => {
                match var.space {
                    AddressSpace::Storage { access }
                        if access.contains(StorageAccess::LOAD)
                            && access.contains(StorageAccess::STORE) => {}
                    other => {
                        return Err(violation(format!(
                            "expected read-write storage buffer `var<storage, read_write>`, found `{other:?}`"
                        )));
                    }
                }
                let used_in_non_compute =
                    module.entry_points.iter().enumerate().any(|(ep_idx, ep)| {
                        ep.stage != ShaderStage::Compute
                            && !info.get_entry_point(ep_idx)[handle].is_empty()
                    });
                let has_any_non_compute = module
                    .entry_points
                    .iter()
                    .any(|ep| ep.stage != ShaderStage::Compute);
                if used_in_non_compute || (module.entry_points.is_empty() || has_any_non_compute) {
                    return Err(violation(
                        "@group(2) @binding(3) read-write storage is compute-only".to_owned(),
                    ));
                }
            }
            _ => {
                return Err(violation(
                    "binding slot is outside the Fixed Cross-API 3D Binding Contract".to_owned(),
                ));
            }
        }
    }

    Ok(())
}

/// Compiles a WGSL source string (already resolved by WESL or supplied directly
/// in tests) into validated SPIR-V 1.3, HLSL SM 5.0, and MSL 2.1.
pub fn bake_wgsl_source(name: &str, wgsl_source: &str) -> Result<BakedShader, BakeError> {
    let module = wgsl::parse_str(wgsl_source).map_err(|err| BakeError::WgslParse {
        shader: name.to_owned(),
        message: err.emit_to_string(wgsl_source),
    })?;

    let mut validator = Validator::new(ValidationFlags::all(), Capabilities::empty());
    let info = validator
        .validate(&module)
        .map_err(|err| BakeError::NagaValidate {
            shader: name.to_owned(),
            message: err.emit_to_string(wgsl_source),
        })?;

    validate_binding_contract(name, &module, &info)?;

    let spv = emit_spirv(name, &module, &info)?;
    let hlsl = emit_hlsl_sm5(name, &module, &info)?;
    let metal = emit_msl_2_1(name, &module, &info)?;

    Ok(BakedShader {
        name: name.to_owned(),
        wgsl: wgsl_source.to_owned(),
        spv,
        hlsl,
        metal,
    })
}

/// Compiles a `.wesl` entry shader on disk (resolving modular imports relative
/// to its directory) into SPIR-V 1.3, HLSL SM 5.0, and MSL 2.1.
pub fn bake_wesl_file(shader_path: &Path) -> Result<BakedShader, BakeError> {
    let name = shader_path
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| BakeError::WeslCompile {
            shader: shader_path.display().to_string(),
            message: "shader filename is not valid UTF-8".to_owned(),
        })?
        .to_owned();

    let compiler = Compiler::default();
    let compiled = compiler
        .compile(shader_path)
        .map_err(|err| BakeError::WeslCompile {
            shader: name.clone(),
            message: err.to_string(),
        })?;

    let wgsl_source = compiled.to_string();
    bake_wgsl_source(&name, &wgsl_source)
}

fn emit_spirv(name: &str, module: &Module, info: &ModuleInfo) -> Result<Vec<u8>, BakeError> {
    // Vulkan 1.1 uses negative viewport height (VK_KHR_maintenance1) for Y-parity,
    // so ADJUST_COORDINATE_SPACE is explicitly NOT set.
    let options = spv::Options {
        lang_version: (1, 3),
        flags: spv::WriterFlags::DEBUG | spv::WriterFlags::LABEL_VARYINGS,
        ..spv::Options::default()
    };

    let words =
        spv::write_vec(module, info, &options, None).map_err(|err| BakeError::SpvWrite {
            shader: name.to_owned(),
            message: err.to_string(),
        })?;

    let mut bytes = Vec::with_capacity(words.len() * 4);
    for word in words {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    Ok(bytes)
}

fn emit_hlsl_sm5(name: &str, module: &Module, info: &ModuleInfo) -> Result<String, BakeError> {
    let mut sampler_buffer_binding_map = hlsl::SamplerIndexBufferBindingMap::new();
    sampler_buffer_binding_map.insert(
        hlsl::SamplerIndexBufferKey { group: 0 },
        hlsl::BindTarget {
            space: 0,
            register: 15,
            binding_array_size: None,
            dynamic_storage_buffer_offsets_index: None,
            restrict_indexing: false,
        },
    );

    let options = hlsl::Options {
        shader_model: hlsl::ShaderModel::V5_0,
        binding_map: fixed_hlsl_binding_map(),
        fake_missing_bindings: false,
        sampler_buffer_binding_map,
        ..hlsl::Options::default()
    };
    let pipeline_options = hlsl::PipelineOptions::default();

    let mut raw_hlsl = String::new();
    let mut writer = hlsl::Writer::new(&mut raw_hlsl, &options, &pipeline_options);
    let reflection = writer
        .write(module, info, None)
        .map_err(|err| BakeError::HlslWrite {
            shader: name.to_owned(),
            message: err.to_string(),
        })?;

    for (idx, ep_res) in reflection.entry_point_names.iter().enumerate() {
        if let Err(err) = ep_res {
            let ep_name = module
                .entry_points
                .get(idx)
                .map_or("<unknown>", |ep| ep.name.as_str());
            return Err(BakeError::HlslWrite {
                shader: name.to_owned(),
                message: format!("entry point `{ep_name}` failed HLSL emission: {err}"),
            });
        }
    }

    lower_hlsl_samplers_to_sm5(name, &raw_hlsl)
}

/// Lowers Naga 31's DX12 sampler-heap boilerplate (`nagaSamplerHeap[2048]` +
/// `nagaGroup0SamplerIndexArray` with SM 5.1 `, spaceN` syntax) to direct
/// Direct3D 11 SM 5.0 `SamplerState <name> : register(s<N>);` declarations.
fn lower_hlsl_samplers_to_sm5(shader: &str, raw_hlsl: &str) -> Result<String, BakeError> {
    let mut out = String::with_capacity(raw_hlsl.len());

    for line in raw_hlsl.lines() {
        let trimmed = line.trim();

        // Drop Naga's DX12 sampler heap and group index array boilerplate declarations.
        if (trimmed.starts_with("SamplerState nagaSamplerHeap[")
            || trimmed.starts_with("SamplerComparisonState nagaComparisonSamplerHeap["))
            && trimmed.ends_with(");")
        {
            continue;
        }
        if trimmed.starts_with("StructuredBuffer<uint> nagaGroup")
            && trimmed.contains("SamplerIndexArray")
            && trimmed.ends_with(");")
        {
            continue;
        }

        // Rewrite:
        //   static const SamplerState foo = nagaSamplerHeap[nagaGroup0SamplerIndexArray[0]];
        // into:
        //   SamplerState foo : register(s0);
        if let Some(rewritten) = try_rewrite_sm5_sampler_line(
            trimmed,
            "static const SamplerState ",
            "SamplerState",
            "nagaSamplerHeap[",
        )
        .or_else(|| {
            try_rewrite_sm5_sampler_line(
                trimmed,
                "static const SamplerComparisonState ",
                "SamplerComparisonState",
                "nagaComparisonSamplerHeap[",
            )
        }) {
            out.push_str(&rewritten);
            out.push('\n');
            continue;
        }

        out.push_str(line);
        out.push('\n');
    }

    if out.contains("nagaSamplerHeap")
        || out.contains("nagaComparisonSamplerHeap")
        || out.contains("SamplerIndexArray")
    {
        return Err(BakeError::HlslSm5Lower {
            shader: shader.to_owned(),
            message: "residual DX12 sampler heap reference remained after SM 5.0 lowering"
                .to_owned(),
        });
    }
    if out.contains(", space") {
        return Err(BakeError::HlslSm5Lower {
            shader: shader.to_owned(),
            message: "SM 5.1 `, spaceN` register syntax remained in SM 5.0 HLSL output".to_owned(),
        });
    }

    Ok(out)
}

fn try_rewrite_sm5_sampler_line(
    trimmed: &str,
    prefix: &str,
    hlsl_ty: &str,
    heap_prefix: &str,
) -> Option<String> {
    let rest = trimmed.strip_prefix(prefix)?;
    let (ident, rhs) = rest.split_once(" = ")?;
    let inside_heap = rhs.strip_prefix(heap_prefix)?.strip_suffix("]];")?;
    let (_, reg_str) = inside_heap.split_once('[')?;
    let reg: u32 = reg_str.parse().ok()?;
    Some(format!("{hlsl_ty} {ident} : register(s{reg});"))
}

fn emit_msl_2_1(name: &str, module: &Module, info: &ModuleInfo) -> Result<String, BakeError> {
    let resources = fixed_msl_binding_map();
    let mut per_entry_point_map = msl::EntryPointResourceMap::new();
    for ep in &module.entry_points {
        per_entry_point_map.insert(
            ep.name.clone(),
            msl::EntryPointResources {
                resources: resources.clone(),
                immediates_buffer: None,
                sizes_buffer: Some(METAL_BUFFER_SIZES_SLOT as u8),
            },
        );
    }

    let options = msl::Options {
        lang_version: (2, 1),
        per_entry_point_map,
        inline_samplers: Vec::new(),
        fake_missing_bindings: false,
        ..msl::Options::default()
    };
    let pipeline_options = msl::PipelineOptions::default();

    let (metal, translation_info) = msl::write_string(module, info, &options, &pipeline_options)
        .map_err(|err| BakeError::MslWrite {
            shader: name.to_owned(),
            message: err.to_string(),
        })?;

    for (idx, ep_res) in translation_info.entry_point_names.iter().enumerate() {
        if let Err(err) = ep_res {
            let ep_name = module
                .entry_points
                .get(idx)
                .map_or("<unknown>", |ep| ep.name.as_str());
            return Err(BakeError::MslWrite {
                shader: name.to_owned(),
                message: format!("entry point `{ep_name}` failed MSL emission: {err}"),
            });
        }
    }

    Ok(metal)
}

/// Discovers and bakes all top-level `shaders/*.wesl` entry shaders under `root`
/// in memory, producing deterministic generated artifacts and `shaders.lock.json`.
pub fn bake_all_in_memory(root: &Path) -> Result<BakeBundle, BakeError> {
    let shaders_dir = root.join(SHADERS_DIR_NAME);

    // Hash every `.wesl` file under `shaders/` (including shared imported modules).
    let mut all_source_paths = Vec::new();
    collect_wesl_files_recursive(&shaders_dir, &mut all_source_paths)?;
    all_source_paths.sort();

    let mut source_hashes = BTreeMap::new();
    for path in &all_source_paths {
        let rel = relative_unix_path(root, path);
        let bytes = fs::read(path).map_err(|source| BakeError::Io {
            path: path.clone(),
            source,
        })?;
        source_hashes.insert(rel, sha256::hex_digest(&bytes));
    }

    // Entry shaders are top-level `shaders/*.wesl` files, sorted deterministically.
    let mut entry_paths = Vec::new();
    for entry in fs::read_dir(&shaders_dir).map_err(|source| BakeError::Io {
        path: shaders_dir.clone(),
        source,
    })? {
        let entry = entry.map_err(|source| BakeError::Io {
            path: shaders_dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("wesl") {
            entry_paths.push(path);
        }
    }
    entry_paths.sort();

    let mut shaders = Vec::with_capacity(entry_paths.len());
    let mut generated_files = BTreeMap::new();
    let mut generated_hashes = BTreeMap::new();

    for entry_path in &entry_paths {
        let baked = bake_wesl_file(entry_path)?;
        let spv_rel = format!("{GENERATED_DIR_NAME}/{}.spv", baked.name);
        let hlsl_rel = format!("{GENERATED_DIR_NAME}/{}.hlsl", baked.name);
        let metal_rel = format!("{GENERATED_DIR_NAME}/{}.metal", baked.name);

        generated_hashes.insert(spv_rel.clone(), sha256::hex_digest(&baked.spv));
        generated_hashes.insert(hlsl_rel.clone(), sha256::hex_digest(baked.hlsl.as_bytes()));
        generated_hashes.insert(
            metal_rel.clone(),
            sha256::hex_digest(baked.metal.as_bytes()),
        );

        generated_files.insert(spv_rel, baked.spv.clone());
        generated_files.insert(hlsl_rel, baked.hlsl.as_bytes().to_vec());
        generated_files.insert(metal_rel, baked.metal.as_bytes().to_vec());
        shaders.push(baked);
    }

    let lockfile_json = format_lockfile_json(&source_hashes, &generated_hashes);

    Ok(BakeBundle {
        shaders,
        generated_files,
        lockfile_json,
    })
}

/// Bakes all shaders under `root` and writes `generated/` and `shaders.lock.json`.
pub fn write_bake_bundle(root: &Path) -> Result<BakeBundle, BakeError> {
    let bundle = bake_all_in_memory(root)?;
    let generated_dir = root.join(GENERATED_DIR_NAME);
    fs::create_dir_all(&generated_dir).map_err(|source| BakeError::Io {
        path: generated_dir.clone(),
        source,
    })?;

    // Remove stale files inside `generated/` that are no longer emitted.
    for entry in fs::read_dir(&generated_dir).map_err(|source| BakeError::Io {
        path: generated_dir.clone(),
        source,
    })? {
        let entry = entry.map_err(|source| BakeError::Io {
            path: generated_dir.clone(),
            source,
        })?;
        let path = entry.path();
        if path.is_file() {
            let rel = relative_unix_path(root, &path);
            if !bundle.generated_files.contains_key(&rel) {
                fs::remove_file(&path).map_err(|source| BakeError::Io { path, source })?;
            }
        }
    }

    for (rel, bytes) in &bundle.generated_files {
        let full = root.join(rel);
        fs::write(&full, bytes).map_err(|source| BakeError::Io { path: full, source })?;
    }

    let lock_path = root.join(LOCKFILE_NAME);
    fs::write(&lock_path, bundle.lockfile_json.as_bytes()).map_err(|source| BakeError::Io {
        path: lock_path,
        source,
    })?;

    Ok(bundle)
}

/// Bakes all shaders under `root` in memory and verifies every file in
/// `generated/` and `shaders.lock.json` matches byte-for-byte.
pub fn check_bake_bundle(root: &Path) -> Result<BakeBundle, BakeError> {
    let bundle = bake_all_in_memory(root)?;
    let mut diffs = Vec::new();

    for (rel, expected) in &bundle.generated_files {
        let full = root.join(rel);
        match fs::read(&full) {
            Ok(actual) if actual == *expected => {}
            Ok(actual) => {
                diffs.push(format!(
                    "{rel}: content mismatch (expected sha256={} [{} B], actual sha256={} [{} B])",
                    sha256::hex_digest(expected),
                    expected.len(),
                    sha256::hex_digest(&actual),
                    actual.len(),
                ));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                diffs.push(format!("{rel}: missing generated artifact"));
            }
            Err(source) => return Err(BakeError::Io { path: full, source }),
        }
    }

    let generated_dir = root.join(GENERATED_DIR_NAME);
    if generated_dir.is_dir() {
        let mut extras = Vec::new();
        for entry in fs::read_dir(&generated_dir).map_err(|source| BakeError::Io {
            path: generated_dir.clone(),
            source,
        })? {
            let entry = entry.map_err(|source| BakeError::Io {
                path: generated_dir.clone(),
                source,
            })?;
            let path = entry.path();
            if path.is_file() {
                let rel = relative_unix_path(root, &path);
                if !bundle.generated_files.contains_key(&rel) {
                    extras.push(rel);
                }
            }
        }
        extras.sort();
        for extra in extras {
            diffs.push(format!("{extra}: unexpected stale generated artifact"));
        }
    }

    let lock_path = root.join(LOCKFILE_NAME);
    match fs::read(&lock_path) {
        Ok(actual) if actual == bundle.lockfile_json.as_bytes() => {}
        Ok(actual) => {
            diffs.push(format!(
                "{LOCKFILE_NAME}: lockfile mismatch (expected sha256={}, actual sha256={})",
                sha256::hex_digest(bundle.lockfile_json.as_bytes()),
                sha256::hex_digest(&actual),
            ));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            diffs.push(format!("{LOCKFILE_NAME}: missing lockfile"));
        }
        Err(source) => {
            return Err(BakeError::Io {
                path: lock_path,
                source,
            });
        }
    }

    if diffs.is_empty() {
        Ok(bundle)
    } else {
        Err(BakeError::Drift { diffs })
    }
}

fn collect_wesl_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), BakeError> {
    for entry in fs::read_dir(dir).map_err(|source| BakeError::Io {
        path: dir.to_path_buf(),
        source,
    })? {
        let entry = entry.map_err(|source| BakeError::Io {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect_wesl_files_recursive(&path, out)?;
        } else if path.is_file() && path.extension().and_then(|e| e.to_str()) == Some("wesl") {
            out.push(path);
        }
    }
    Ok(())
}

fn relative_unix_path(root: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

fn format_lockfile_json(
    sources: &BTreeMap<String, String>,
    generated: &BTreeMap<String, String>,
) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str("  \"contract\": \"morf-scene3d-v1\",\n");
    out.push_str("  \"generated\": {\n");
    write_json_string_map(&mut out, generated);
    out.push_str("  },\n");
    out.push_str("  \"schema_version\": 1,\n");
    out.push_str("  \"sources\": {\n");
    write_json_string_map(&mut out, sources);
    out.push_str("  }\n");
    out.push_str("}\n");
    out
}

fn write_json_string_map(out: &mut String, map: &BTreeMap<String, String>) {
    let len = map.len();
    for (idx, (key, value)) in map.iter().enumerate() {
        let comma = if idx + 1 == len { "" } else { "," };
        let _ = writeln!(
            out,
            "    \"{}\": \"{}\"{}",
            escape_json_str(key),
            escape_json_str(value),
            comma
        );
    }
}

fn escape_json_str(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPIRV_MAGIC: u32 = 0x0723_0203;

    fn crate_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    #[test]
    fn bake_unlit_triangle_produces_valid_cross_api_outputs() {
        let path = crate_root().join("shaders/unlit_triangle.wesl");
        let baked = bake_wesl_file(&path).expect("unlit_triangle.wesl must bake cleanly");

        assert_eq!(baked.name, "unlit_triangle");
        assert!(baked.spv.len() >= 20 && baked.spv.len() % 4 == 0);
        let magic = u32::from_le_bytes([baked.spv[0], baked.spv[1], baked.spv[2], baked.spv[3]]);
        assert_eq!(magic, SPIRV_MAGIC, "SPIR-V magic mismatch");

        // HLSL SM 5.0 registers matching Fixed Cross-API 3D Binding Contract.
        assert!(baked.hlsl.contains("register(b0)"), "HLSL:\n{}", baked.hlsl);
        assert!(baked.hlsl.contains("register(b2)"), "HLSL:\n{}", baked.hlsl);
        assert!(!baked.hlsl.contains(", space"), "HLSL:\n{}", baked.hlsl);
        assert!(baked.hlsl.contains("vs_main"), "HLSL:\n{}", baked.hlsl);
        assert!(baked.hlsl.contains("fs_main"), "HLSL:\n{}", baked.hlsl);

        // MSL 2.1 explicit buffer slots matching Fixed Cross-API 3D Binding Contract.
        assert!(baked.metal.contains("buffer(0)"), "MSL:\n{}", baked.metal);
        assert!(baked.metal.contains("buffer(2)"), "MSL:\n{}", baked.metal);
        assert!(baked.metal.contains("vs_main"), "MSL:\n{}", baked.metal);
        assert!(baked.metal.contains("fs_main"), "MSL:\n{}", baked.metal);
    }

    #[test]
    fn bake_pbr_modal_produces_valid_cross_api_outputs() {
        let path = crate_root().join("shaders/pbr_modal.wesl");
        let baked = bake_wesl_file(&path).expect("pbr_modal.wesl must bake cleanly");

        assert_eq!(baked.name, "pbr_modal");
        assert!(baked.spv.len() >= 20 && baked.spv.len() % 4 == 0);
        let magic = u32::from_le_bytes([baked.spv[0], baked.spv[1], baked.spv[2], baked.spv[3]]);
        assert_eq!(magic, SPIRV_MAGIC, "SPIR-V magic mismatch");

        // Verify all fixed HLSL SM 5.0 registers across groups 0, 1, and 2.
        for expected in [
            "register(b0)",
            "register(t0)",
            "register(t1)",
            "register(t2)",
            "register(s0)",
            "register(s1)",
            "register(b1)",
            "register(t4)",
            "register(t5)",
            "register(t6)",
            "register(t7)",
            "register(b2)",
            "register(t8)",
            "register(t9)",
        ] {
            assert!(
                baked.hlsl.contains(expected),
                "expected `{expected}` in HLSL:\n{}",
                baked.hlsl
            );
        }
        assert!(
            !baked.hlsl.contains(", space"),
            "SM 5.0 HLSL must not contain SM 5.1 space syntax:\n{}",
            baked.hlsl
        );
        assert!(
            !baked.hlsl.contains("nagaSamplerHeap"),
            "SM 5.0 HLSL must not contain DX12 sampler heaps:\n{}",
            baked.hlsl
        );

        assert!(
            !baked.hlsl.contains("TextureCube"),
            "pbr_modal HLSL must use 2D equirectangular IBL textures, not TextureCube:\n{}",
            baked.hlsl
        );
        assert!(
            !baked.metal.contains("texturecube"),
            "pbr_modal MSL must use 2D equirectangular IBL textures, not texturecube:\n{}",
            baked.metal
        );

        // Verify all fixed MSL 2.1 slots across groups 0, 1, and 2.
        for expected in [
            "buffer(0)",
            "texture(0)",
            "texture(1)",
            "texture(2)",
            "sampler(0)",
            "sampler(1)",
            "buffer(1)",
            "texture(4)",
            "texture(5)",
            "texture(6)",
            "texture(7)",
            "buffer(2)",
            "buffer(8)",
            "buffer(9)",
        ] {
            assert!(
                baked.metal.contains(expected),
                "expected `{expected}` in MSL:\n{}",
                baked.metal
            );
        }
    }

    #[test]
    fn rejects_invalid_binding_slots() {
        let bad_group3 = r#"
            struct Ubo { v: vec4<f32> }
            @group(3) @binding(0) var<uniform> bad: Ubo;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> { return bad.v; }
        "#;
        let err = bake_wgsl_source("bad_group3", bad_group3)
            .expect_err("@group(3) @binding(0) must be rejected");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 3,
                    binding: 0,
                    ..
                }
            ),
            "unexpected error: {err}"
        );

        let bad_group0_b9 = r#"
            struct Ubo { v: vec4<f32> }
            @group(0) @binding(9) var<uniform> bad: Ubo;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> { return bad.v; }
        "#;
        let err = bake_wgsl_source("bad_group0_b9", bad_group0_b9)
            .expect_err("@group(0) @binding(9) must be rejected");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 0,
                    binding: 9,
                    ..
                }
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_oversized_draw_constants_uniform() {
        // 9 * 16 = 144 bytes > 128-byte limit on @group(2) @binding(0).
        let oversized = r#"
            struct TooBigDraw {
                v0: vec4<f32>,
                v1: vec4<f32>,
                v2: vec4<f32>,
                v3: vec4<f32>,
                v4: vec4<f32>,
                v5: vec4<f32>,
                v6: vec4<f32>,
                v7: vec4<f32>,
                v8: vec4<f32>,
            }
            @group(2) @binding(0) var<uniform> draw: TooBigDraw;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> { return draw.v0 + draw.v8; }
        "#;
        let err = bake_wgsl_source("oversized_draw", oversized)
            .expect_err("draw constants > 128 bytes must be rejected");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 2,
                    binding: 0,
                    ..
                }
            ),
            "unexpected error: {err}"
        );
        assert!(err.to_string().contains("144"), "unexpected error: {err}");
    }

    #[test]
    fn rejects_rw_storage_in_graphics_stage() {
        let rw_in_vs = r#"
            @group(2) @binding(3) var<storage, read_write> rw_buf: array<vec4<f32>>;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> {
                rw_buf[0] = vec4<f32>(1.0);
                return rw_buf[0];
            }
        "#;
        let err = bake_wgsl_source("rw_in_vs", rw_in_vs)
            .expect_err("@group(2) @binding(3) RW storage must be compute-only");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 2,
                    binding: 3,
                    ..
                }
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_wrong_resource_kind_for_slot() {
        // Group 0 binding 1 expects a sampled texture, not a uniform buffer.
        let wrong_kind = r#"
            struct Ubo { v: vec4<f32> }
            @group(0) @binding(1) var<uniform> bad_slot: Ubo;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> { return bad_slot.v; }
        "#;
        let err = bake_wgsl_source("wrong_kind", wrong_kind)
            .expect_err("uniform in sampled texture slot must be rejected");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 0,
                    binding: 1,
                    ..
                }
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_group2_binding2_without_prior_binding1() {
        // Case 1: @group(2) @binding(2) without @group(2) @binding(1).
        let missing_binding1 = r#"
            @group(2) @binding(2) var<storage, read> modal_modes: array<vec4<f32>>;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> {
                return modal_modes[0];
            }
        "#;
        let err = bake_wgsl_source("missing_g2_b1", missing_binding1)
            .expect_err("@group(2) @binding(2) without @binding(1) must be rejected");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 2,
                    binding: 2,
                    ..
                }
            ),
            "unexpected error: {err}"
        );

        // Case 2: @group(2) @binding(2) declared BEFORE @group(2) @binding(1).
        let reversed_order = r#"
            @group(2) @binding(2) var<storage, read> modal_modes: array<vec4<f32>>;
            @group(2) @binding(1) var<storage, read> instances: array<vec4<f32>>;
            @vertex fn vs_main() -> @builtin(position) vec4<f32> {
                return instances[0] + modal_modes[0];
            }
        "#;
        let err = bake_wgsl_source("reversed_g2_order", reversed_order)
            .expect_err("@group(2) @binding(2) declared before @binding(1) must be rejected");
        assert!(
            matches!(
                err,
                BakeError::ContractViolation {
                    group: 2,
                    binding: 2,
                    ..
                }
            ),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn allows_rw_storage_at_group2_binding3_in_compute_stage() {
        let compute_wgsl = r#"
            @group(2) @binding(3) var<storage, read_write> rw_buf: array<vec4<f32>>;
            @compute @workgroup_size(1)
            fn cs_main(@builtin(global_invocation_id) gid: vec3<u32>) {
                rw_buf[gid.x] = vec4<f32>(1.0, 2.0, 3.0, 4.0);
            }
        "#;
        let baked = bake_wgsl_source("compute_rw", compute_wgsl)
            .expect("compute-only @group(2) @binding(3) must succeed");
        assert!(baked.hlsl.contains("register(u0)"), "HLSL:\n{}", baked.hlsl);
        assert!(baked.metal.contains("buffer(10)"), "MSL:\n{}", baked.metal);
    }

    #[test]
    fn check_bake_bundle_passes_on_crate_root_and_detects_drift() {
        // Verify checked-in artifacts in the crate root are fresh.
        check_bake_bundle(&crate_root()).expect("checked-in generated artifacts must match");

        // Copy shaders into a temp directory, bake, then tamper and verify drift detection.
        let tmp = std::env::temp_dir().join(format!(
            "morf-shader-xtask-drift-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(tmp.join("shaders/common")).expect("create tmp shaders dir");
        for rel in [
            "shaders/common/bindings.wesl",
            "shaders/unlit_triangle.wesl",
            "shaders/pbr_modal.wesl",
        ] {
            fs::copy(crate_root().join(rel), tmp.join(rel)).expect("copy shader");
        }

        write_bake_bundle(&tmp).expect("initial bake in tmp");
        check_bake_bundle(&tmp).expect("fresh bake must pass check");

        // Tamper with a generated file and verify drift is detected.
        let hlsl_path = tmp.join("generated/unlit_triangle.hlsl");
        let mut contents = fs::read_to_string(&hlsl_path).expect("read hlsl");
        contents.push_str("// drift\n");
        fs::write(&hlsl_path, contents).expect("write tampered hlsl");

        let err = check_bake_bundle(&tmp).expect_err("tampered artifact must fail drift check");
        assert!(
            matches!(err, BakeError::Drift { ref diffs } if diffs.iter().any(|d| d.contains("unlit_triangle.hlsl"))),
            "unexpected error: {err}"
        );

        let _ = fs::remove_dir_all(&tmp);
    }
}
