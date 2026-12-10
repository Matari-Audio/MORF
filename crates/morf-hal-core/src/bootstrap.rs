//! Native GPU device, swapchain, 3-frame sync ring, and MORF Next shader build plan.

use std::fmt;

pub const FRAMES_IN_FLIGHT: usize = 3;
pub const PRIM_SSBO_STRIDE_BYTES: u32 = core::mem::size_of::<crate::GpuPrimitive>() as u32;
pub const STYLE_SSBO_STRIDE_BYTES: u32 = core::mem::size_of::<crate::GpuStyle>() as u32;
pub const CLIP_SSBO_STRIDE_BYTES: u32 = core::mem::size_of::<crate::GpuClip>() as u32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceFormat { Rgba16FloatLinear, Bgra8UnormSrgb, Rgba8UnormSrgb, Bgra8Unorm, Rgba8Unorm }

impl SurfaceFormat {
    pub const fn is_linear(self) -> bool { matches!(self, Self::Rgba16FloatLinear) }
    pub const fn is_srgb(self) -> bool { matches!(self, Self::Bgra8UnormSrgb | Self::Rgba8UnormSrgb) }
    pub const fn needs_software_srgb(self) -> bool { matches!(self, Self::Bgra8Unorm | Self::Rgba8Unorm) }
    pub const fn bytes_per_pixel(self) -> u32 { if self.is_linear() { 8 } else { 4 } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresentMode { Fifo, Mailbox, Immediate }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwapchainConfig { pub width: u32, pub height: u32, pub format: SurfaceFormat, pub present_mode: PresentMode, pub image_count: u32 }

impl SwapchainConfig {
    pub const fn new_srgb(width: u32, height: u32, present_mode: PresentMode) -> Self {
        Self { width, height, format: SurfaceFormat::Bgra8UnormSrgb, present_mode, image_count: FRAMES_IN_FLIGHT as u32 }
    }
    pub fn validate(&self) -> Result<(), BootstrapError> {
        if self.width == 0 || self.height == 0 { return Err(BootstrapError::InvalidConfig("swapchain dimensions must be non-zero")); }
        if !self.format.is_srgb() && !self.format.needs_software_srgb() { return Err(BootstrapError::InvalidConfig("present swapchain must use an sRGB or UNORM format")); }
        if !(2..=4).contains(&self.image_count) { return Err(BootstrapError::InvalidConfig("swapchain image_count must be in 2..=4")); }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinearOffscreenTarget { pub width: u32, pub height: u32, pub format: SurfaceFormat, pub generation: u64 }

impl LinearOffscreenTarget {
    pub const fn new(width: u32, height: u32, generation: u64) -> Self { Self { width, height, format: SurfaceFormat::Rgba16FloatLinear, generation } }
    pub const fn byte_size(&self) -> u64 { (self.width as u64) * (self.height as u64) * (self.format.bytes_per_pixel() as u64) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShaderKind { MorfQuad, WeldN, BlurDownsample, BlurUpsample, Present }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderEntryPoints { pub vertex: &'static str, pub fragment: &'static str }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderSpec {
    pub kind: ShaderKind, pub wgsl_name: &'static str, pub entry_points: ShaderEntryPoints,
    pub prim_stride: u32, pub style_stride: u32, pub clip_stride: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShaderBuildPlan { pub shaders: [ShaderSpec; 5] }

impl ShaderBuildPlan {
    const fn spec(kind: ShaderKind, wgsl_name: &'static str, vertex: &'static str, fragment: &'static str) -> ShaderSpec {
        ShaderSpec { kind, wgsl_name, entry_points: ShaderEntryPoints { vertex, fragment }, prim_stride: PRIM_SSBO_STRIDE_BYTES, style_stride: STYLE_SSBO_STRIDE_BYTES, clip_stride: CLIP_SSBO_STRIDE_BYTES }
    }
    pub const fn morf_next() -> Self {
        Self { shaders: [
            Self::spec(ShaderKind::MorfQuad, "morf_quad", "vs_main", "fs_main"),
            Self::spec(ShaderKind::WeldN, "weld_n", "vs_fullscreen", "fs_weld"),
            Self::spec(ShaderKind::BlurDownsample, "blur", "vs_fullscreen", "fs_downsample"),
            Self::spec(ShaderKind::BlurUpsample, "blur", "vs_fullscreen", "fs_upsample"),
            Self::spec(ShaderKind::Present, "present", "vs_fullscreen", "fs_present"),
        ] }
    }
    pub fn validate_ssbo_strides(&self) -> Result<(), BootstrapError> {
        for s in &self.shaders {
            if s.prim_stride != PRIM_SSBO_STRIDE_BYTES || s.style_stride != STYLE_SSBO_STRIDE_BYTES || s.clip_stride != CLIP_SSBO_STRIDE_BYTES {
                return Err(BootstrapError::StrideMismatch(s.wgsl_name));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameSyncSlot { pub slot_index: usize, pub epoch: u64, pub image_available_sem: u64, pub render_finished_sem: u64, pub signaled: bool }

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FenceRing { slots: [FrameSyncSlot; FRAMES_IN_FLIGHT], cursor: usize, next_epoch: u64 }

impl Default for FenceRing { fn default() -> Self { Self::new() } }

impl FenceRing {
    pub const fn new() -> Self {
        Self {
            slots: [
                FrameSyncSlot { slot_index: 0, epoch: 0, image_available_sem: 1, render_finished_sem: 101, signaled: true },
                FrameSyncSlot { slot_index: 1, epoch: 0, image_available_sem: 2, render_finished_sem: 102, signaled: true },
                FrameSyncSlot { slot_index: 2, epoch: 0, image_available_sem: 3, render_finished_sem: 103, signaled: true },
            ],
            cursor: 0, next_epoch: 1,
        }
    }

    pub fn acquire_next(&mut self) -> Result<FrameSyncSlot, BootstrapError> {
        let idx = self.cursor;
        if !self.slots[idx].signaled { return Err(BootstrapError::FenceBusy { slot: idx, epoch: self.slots[idx].epoch }); }
        let epoch = self.next_epoch;
        self.next_epoch += 1;
        self.slots[idx].epoch = epoch;
        self.slots[idx].signaled = false;
        self.cursor = (idx + 1) % FRAMES_IN_FLIGHT;
        Ok(self.slots[idx])
    }

    pub fn signal_slot(&mut self, slot_index: usize, epoch: u64) -> Result<(), BootstrapError> {
        let slot = self.slots.get_mut(slot_index).ok_or(BootstrapError::InvalidFenceSlot(slot_index))?;
        if slot.epoch != epoch || slot.signaled { return Err(BootstrapError::InvalidFenceSlot(slot_index)); }
        slot.signaled = true;
        Ok(())
    }

    pub fn wait_idle(&mut self) { for slot in &mut self.slots { slot.signaled = true; } }
    pub const fn current_epoch(&self) -> u64 { self.next_epoch.saturating_sub(1) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind { Vulkan, Metal, D3D12, Mock }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LifecycleState { Uninitialized, Ready, Suboptimal, OutOfDate, Recreated, Destroyed }

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootstrapError {
    InvalidConfig(&'static str), InvalidTransition { from: LifecycleState, action: &'static str },
    FenceBusy { slot: usize, epoch: u64 }, InvalidFenceSlot(usize), StrideMismatch(&'static str),
}

impl fmt::Display for BootstrapError { fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { write!(f, "{self:?}") } }
impl std::error::Error for BootstrapError {}

#[derive(Debug)]
pub struct NativeGpuLifecycle {
    backend: BackendKind, state: LifecycleState, swapchain: Option<SwapchainConfig>,
    offscreen: Option<LinearOffscreenTarget>, fence_ring: FenceRing, shader_plan: ShaderBuildPlan, generation: u64,
}

impl NativeGpuLifecycle {
    pub const fn new(backend: BackendKind) -> Self {
        Self { backend, state: LifecycleState::Uninitialized, swapchain: None, offscreen: None, fence_ring: FenceRing::new(), shader_plan: ShaderBuildPlan::morf_next(), generation: 0 }
    }

    pub fn initialize(&mut self, config: SwapchainConfig) -> Result<(), BootstrapError> {
        if self.state != LifecycleState::Uninitialized { return Err(BootstrapError::InvalidTransition { from: self.state, action: "initialize" }); }
        config.validate()?;
        self.shader_plan.validate_ssbo_strides()?;
        self.generation = 1;
        self.offscreen = Some(LinearOffscreenTarget::new(config.width, config.height, self.generation));
        self.swapchain = Some(config);
        self.state = LifecycleState::Ready;
        Ok(())
    }

    pub fn begin_frame(&mut self) -> Result<FrameSyncSlot, BootstrapError> {
        match self.state {
            LifecycleState::Ready | LifecycleState::Recreated | LifecycleState::Suboptimal => {
                if self.state == LifecycleState::Recreated { self.state = LifecycleState::Ready; }
                self.fence_ring.acquire_next()
            }
            from => Err(BootstrapError::InvalidTransition { from, action: "begin_frame" }),
        }
    }

    pub fn present_frame(&mut self, slot: usize, epoch: u64, suboptimal: bool) -> Result<LifecycleState, BootstrapError> {
        if !matches!(self.state, LifecycleState::Ready | LifecycleState::Suboptimal) {
            return Err(BootstrapError::InvalidTransition { from: self.state, action: "present_frame" });
        }
        self.fence_ring.signal_slot(slot, epoch)?;
        if suboptimal { self.state = LifecycleState::Suboptimal; }
        Ok(self.state)
    }

    pub fn mark_out_of_date(&mut self) -> Result<(), BootstrapError> {
        match self.state {
            LifecycleState::Ready | LifecycleState::Suboptimal | LifecycleState::Recreated => { self.state = LifecycleState::OutOfDate; Ok(()) }
            from => Err(BootstrapError::InvalidTransition { from, action: "mark_out_of_date" }),
        }
    }

    pub fn recreate_swapchain(&mut self, width: u32, height: u32) -> Result<u64, BootstrapError> {
        if !matches!(self.state, LifecycleState::Ready | LifecycleState::Suboptimal | LifecycleState::OutOfDate | LifecycleState::Recreated) {
            return Err(BootstrapError::InvalidTransition { from: self.state, action: "recreate_swapchain" });
        }
        let mut cfg = self.swapchain.ok_or(BootstrapError::InvalidConfig("missing swapchain"))?;
        (cfg.width, cfg.height) = (width, height);
        cfg.validate()?;
        self.fence_ring.wait_idle();
        self.generation += 1;
        (self.swapchain, self.offscreen, self.state) = (Some(cfg), Some(LinearOffscreenTarget::new(width, height, self.generation)), LifecycleState::Recreated);
        Ok(self.generation)
    }

    pub fn destroy(&mut self) {
        self.fence_ring.wait_idle();
        (self.swapchain, self.offscreen, self.state) = (None, None, LifecycleState::Destroyed);
    }

    pub const fn state(&self) -> LifecycleState { self.state }
    pub const fn backend(&self) -> BackendKind { self.backend }
    pub const fn swapchain(&self) -> Option<SwapchainConfig> { self.swapchain }
    pub const fn offscreen(&self) -> Option<LinearOffscreenTarget> { self.offscreen }
    pub const fn shader_plan(&self) -> &ShaderBuildPlan { &self.shader_plan }
    pub const fn fence_ring(&self) -> &FenceRing { &self.fence_ring }
    pub const fn generation(&self) -> u64 { self.generation }
}

