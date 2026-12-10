//! Vulkan pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.
//!
//! Used by `VulkanDevice` / `VulkanFfiExecutor` inside `vulkan.rs`.

use super::*;
use crate::effects::{GpuBackdrop, GpuFrameEffects, GpuLayer};
use morf_hal_core::effects::{EffectOps, ParentPass, TargetPool};

const FX_DESC_CAP: u32 = 512;

/// Per-frame-slot pool of RGBA16F render targets plus a transient post-effect descriptor pool.
#[derive(Debug, Default)]
pub(super) struct FxPool {
    pub targets: TargetPool<VulkanImage>,
    pub desc_pool: VkHandle,
    pub sets: Vec<((VkHandle, VkHandle), VkHandle)>,
}

impl FxPool {
    pub(super) fn reset_frame(&mut self, device: VkDevice, f: &VkDeviceFns) -> Result<(), FfiError> {
        self.targets.reset_frame();
        self.sets.clear();
        if self.desc_pool != 0 {
            // SAFETY: caller waited on this frame slot's fence; no sets in this pool are in flight.
            vk("vkResetDescriptorPool", unsafe { (f.reset_descriptor_pool)(device, self.desc_pool, 0) })?;
        }
        Ok(())
    }

    fn ensure_desc_pool(&mut self, device: VkDevice, f: &VkDeviceFns) -> Result<(), FfiError> {
        if self.desc_pool != 0 { return Ok(()); }
        let sizes = [
            VkDescriptorPoolSize { descriptor_type: D_IMAGE, descriptor_count: 3 * FX_DESC_CAP },
            VkDescriptorPoolSize { descriptor_type: D_STORAGE, descriptor_count: FX_DESC_CAP },
        ];
        let pci = VkDescriptorPoolCreateInfo { s_type: 33, max_sets: FX_DESC_CAP, pool_size_count: 2, p_pool_sizes: sizes.as_ptr(), ..Zero::ZERO };
        // SAFETY: stack create-info, valid out-pointer.
        vk("vkCreateDescriptorPool", unsafe { (f.create_descriptor_pool)(device, &pci, null(), &mut self.desc_pool) })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_set(
        &mut self, device: VkDevice, f: &VkDeviceFns, layout: VkHandle, sampler: VkHandle,
        src_view: VkHandle, aux_view: VkHandle, styles: VkDescriptorBufferInfo, ramp_view: VkHandle,
    ) -> Result<VkHandle, FfiError> {
        if let Some(&(_, set)) = self.sets.iter().find(|&&(k, _)| k == (src_view, aux_view)) { return Ok(set); }
        self.ensure_desc_pool(device, f)?;
        if self.sets.len() >= FX_DESC_CAP as usize { return Err(FfiError::Backend("effect descriptor pool exhausted")); }
        let ai = VkDescriptorSetAllocateInfo { s_type: 34, p_next: null(), descriptor_pool: self.desc_pool, descriptor_set_count: 1, p_set_layouts: &layout };
        let mut set = 0;
        // SAFETY: live pool and layout.
        vk("vkAllocateDescriptorSets", unsafe { (f.allocate_descriptor_sets)(device, &ai, &mut set) })?;
        let img0 = VkDescriptorImageInfo { sampler, image_view: src_view, image_layout: L_SHADER_READ };
        let img1 = VkDescriptorImageInfo { sampler, image_view: aux_view, image_layout: L_SHADER_READ };
        let img3 = VkDescriptorImageInfo { sampler, image_view: ramp_view, image_layout: L_SHADER_READ };
        let wr = |dst_binding, descriptor_type, p_buffer_info, p_image_info| VkWriteDescriptorSet {
            s_type: 35, dst_set: set, dst_binding, descriptor_count: 1, descriptor_type, p_image_info, p_buffer_info, ..Zero::ZERO
        };
        let writes = [wr(0, D_IMAGE, null(), &img0), wr(1, D_IMAGE, null(), &img1), wr(2, D_STORAGE, &styles, null()), wr(3, D_IMAGE, null(), &img3)];
        // SAFETY: `set` was just allocated; every pointed descriptor info is live for the call.
        unsafe { (f.update_descriptor_sets)(device, 4, writes.as_ptr(), 0, null()) };
        self.sets.push(((src_view, aux_view), set));
        Ok(set)
    }

    pub(super) fn destroy(&mut self, device: VkDevice, f: &VkDeviceFns, free_img: impl FnMut(VulkanImage)) {
        self.targets.drain_with(free_img);
        if self.desc_pool != 0 {
            // SAFETY: device is idle during Drop.
            unsafe { (f.destroy_descriptor_pool)(device, self.desc_pool, null()) };
            self.desc_pool = 0;
        }
        self.sets.clear();
    }
}

/// Saved parent target state while drawing inside a nested layer.
#[derive(Debug, Clone, Copy)]
pub(super) struct SavedTarget {
    pub target: VulkanTarget,
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: VkRect2D,
}

impl SavedTarget {
    fn as_parent_pass(self) -> ParentPass {
        ParentPass {
            pass_extent: self.pass_extent,
            origin: self.origin,
            scissor: [self.scissor.offset.x.max(0) as u32, self.scissor.offset.y.max(0) as u32, self.scissor.extent.width, self.scissor.extent.height],
        }
    }
}

/// Borrowed per-frame Vulkan resources needed to execute `PushLayer`, `PopLayer`, and `BackdropBlur`.
#[derive(Debug)]
pub(super) struct VulkanFx<'a> {
    pub device: VkDevice,
    pub f: &'a VkDeviceFns,
    pub pool: &'a mut FxPool,
    pub mem_props: &'a VkPhysicalDeviceMemoryProperties,
    /// `[opaque, additive, src_over]` post pipelines (`post.vert` + `post.frag`).
    pub post_pipes: [VkPipeline; 3],
    pub post_set_layout: VkHandle,
    pub post_layout: VkHandle,
    pub effect_pipes: &'a [VkPipeline],
    pub sampler: VkHandle,
    pub styles_info: VkDescriptorBufferInfo,
    pub ramp_view: VkHandle,
    pub dummy_view: VkHandle,
    pub fx: GpuFrameEffects<'a>,
}

impl VulkanFx<'_> {
    fn alloc_target(&mut self, w: u32, h: u32) -> Result<usize, FfiError> {
        let (device, f, mem_props) = (self.device, self.f, self.mem_props);
        self.pool.targets.acquire(w, h, None, "", |bw, bh, _| create_pooled_rgba16f(device, f, mem_props, bw, bh))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_fx(
        &mut self, c: &VkCmdFns, cmd: VkCommandBuffer, dst_view: VkHandle, vp: [u32; 2],
        area: VkRect2D, load: bool, pipe: VkPipeline, src_view: VkHandle, aux_view: VkHandle, push: [f32; 8],
    ) -> Result<(), FfiError> {
        let set = self.pool.get_set(self.device, self.f, self.post_set_layout, self.sampler, src_view, aux_view, self.styles_info, self.ramp_view)?;
        let att = VkRenderingAttachmentInfo {
            s_type: 1_000_044_001, image_view: dst_view, image_layout: L_COLOR,
            load_op: if load { 0 } else { 2 }, store_op: 0, ..Zero::ZERO
        };
        let info = VkRenderingInfo { s_type: 1_000_044_000, render_area: area, layer_count: 1, color_attachment_count: 1, p_color_attachments: &att, ..Zero::ZERO };
        let viewport = VkViewport { x: 0.0, y: 0.0, width: vp[0] as f32, height: vp[1] as f32, min_depth: 0.0, max_depth: 1.0 };
        // SAFETY: `cmd` is recording; `dst_view` is in COLOR_ATTACHMENT_OPTIMAL; `src_view`/`aux_view` are SHADER_READ_ONLY.
        unsafe {
            (c.cmd_begin_rendering)(cmd, &info);
            (c.cmd_set_viewport)(cmd, 0, 1, &viewport);
            (c.cmd_set_scissor)(cmd, 0, 1, &area);
            (c.cmd_bind_pipeline)(cmd, 0, pipe);
            (c.cmd_bind_descriptor_sets)(cmd, 0, self.post_layout, 0, 1, &set, 0, null());
            (c.cmd_push_constants)(cmd, self.post_layout, 0x10, 0, 32, push.as_ptr().cast());
            (c.cmd_draw)(cmd, 3, 1, 0, 0);
            (c.cmd_end_rendering)(cmd);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn pass_into_view(&mut self, c: &VkCmdFns, cmd: VkCommandBuffer, dst_idx: usize, w: u32, h: u32, pipe: VkPipeline, src_view: VkHandle, aux_view: VkHandle, push: [f32; 8]) -> Result<(), FfiError> {
        let dst = self.pool.targets.targets[dst_idx].item;
        image_barrier(c, cmd, dst.image, [L_UNDEFINED, L_COLOR], [A_SHADER_READ, A_COLOR_WRITE], [S_FRAGMENT, S_COLOR_OUT]);
        let area = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: w, height: h } };
        self.draw_fx(c, cmd, dst.view, [w, h], area, false, pipe, src_view, aux_view, push)?;
        image_barrier(c, cmd, dst.image, [L_COLOR, L_SHADER_READ], [A_COLOR_WRITE, A_SHADER_READ], [S_COLOR_OUT, S_FRAGMENT]);
        Ok(())
    }

    /// Executes `PushLayer`: acquires a pooled RGBA16F target sized to `layer.rect` and opens dynamic rendering.
    pub(super) fn push_layer(&mut self, c: &VkCmdFns, cmd: VkCommandBuffer, layer: GpuLayer) -> Result<(usize, VulkanTarget), FfiError> {
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.alloc_target(rw, rh)?;
        let img = self.pool.targets.targets[idx].item;
        image_barrier(c, cmd, img.image, [L_UNDEFINED, L_COLOR], [A_SHADER_READ, A_COLOR_WRITE], [S_FRAGMENT, S_COLOR_OUT]);
        let att = VkRenderingAttachmentInfo { s_type: 1_000_044_001, image_view: img.view, image_layout: L_COLOR, load_op: 1, store_op: 0, clear_value: [0.0; 4], ..Zero::ZERO };
        let area = VkRect2D { offset: VkOffset2D { x: 0, y: 0 }, extent: VkExtent2D { width: rw, height: rh } };
        let info = VkRenderingInfo { s_type: 1_000_044_000, render_area: area, layer_count: 1, color_attachment_count: 1, p_color_attachments: &att, ..Zero::ZERO };
        let vp = VkViewport { x: 0.0, y: 0.0, width: rw as f32, height: rh as f32, min_depth: 0.0, max_depth: 1.0 };
        // SAFETY: recording buffer; layer image is in COLOR_ATTACHMENT_OPTIMAL.
        unsafe {
            (c.cmd_begin_rendering)(cmd, &info);
            (c.cmd_set_viewport)(cmd, 0, 1, &vp);
            (c.cmd_set_scissor)(cmd, 0, 1, &area);
        }
        Ok((idx, VulkanTarget { image: img.image, view: img.view, extent: [rw, rh] }))
    }

    /// Executes `PopLayer`: runs the layer's effect chain, composites onto `parent`, and releases pooled targets.
    pub(super) fn pop_layer(&mut self, c: &VkCmdFns, cmd: VkCommandBuffer, layer_idx: usize, layer: GpuLayer, parent: SavedTarget) -> Result<(), FfiError> {
        if layer.rect[2] > 0 && layer.rect[3] > 0 {
            let img = self.pool.targets.targets[layer_idx].item;
            image_barrier(c, cmd, img.image, [L_COLOR, L_SHADER_READ], [A_COLOR_WRITE, A_SHADER_READ], [S_COLOR_OUT, S_FRAGMENT]);
        }
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::pop_layer(&mut VkOps { fx: self, c, cmd, parent }, layer_idx, layer, parent.as_parent_pass(), effect_ops)
    }

    /// Executes `BackdropBlur` / `BackdropEffect` via mirror-boundary Gaussian/effect chain onto `parent`.
    pub(super) fn backdrop_effect(&mut self, c: &VkCmdFns, cmd: VkCommandBuffer, bd: GpuBackdrop, parent: SavedTarget) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::backdrop_effect(&mut VkOps { fx: self, c, cmd, parent }, bd, parent.as_parent_pass(), effect_ops)
    }
}

struct VkOps<'a, 'b> { fx: &'a mut VulkanFx<'b>, c: &'a VkCmdFns, cmd: VkCommandBuffer, parent: SavedTarget }

impl EffectOps for VkOps<'_, '_> {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> { self.fx.alloc_target(w, h) }
    fn release(&mut self, idx: usize) { self.fx.pool.targets.release(idx); }
    fn pass_into(&mut self, dst: usize, w: u32, h: u32, src: usize, aux: Option<usize>, custom_slot: Option<u32>, push: [f32; 8]) -> Result<(), FfiError> {
        let pipe = match custom_slot {
            Some(slot) => *self.fx.effect_pipes.get(slot as usize).ok_or(FfiError::Backend("effect shader slot out of range"))?,
            None => self.fx.post_pipes[0],
        };
        let sv = self.fx.pool.targets.targets[src].item.view;
        let av = aux.map_or(self.fx.dummy_view, |i| self.fx.pool.targets.targets[i].item.view);
        self.fx.pass_into_view(self.c, self.cmd, dst, w, h, pipe, sv, av, push)
    }
    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        image_barrier(self.c, self.cmd, self.parent.target.image, [L_COLOR, L_SHADER_READ], [A_COLOR_WRITE, A_SHADER_READ], [S_COLOR_OUT, S_FRAGMENT]);
        let res = self.fx.pass_into_view(self.c, self.cmd, dst, w, h, self.fx.post_pipes[0], self.parent.target.view, self.fx.dummy_view, push);
        image_barrier(self.c, self.cmd, self.parent.target.image, [L_SHADER_READ, L_COLOR], [A_SHADER_READ, A_COLOR_READ | A_COLOR_WRITE], [S_FRAGMENT, S_COLOR_OUT]);
        res
    }
    fn draw_parent(&mut self, area: [u32; 4], src: usize, aux: Option<usize>, src_over: bool, push: [f32; 8]) -> Result<(), FfiError> {
        let pipe = if src_over { self.fx.post_pipes[2] } else { self.fx.post_pipes[0] };
        let sv = self.fx.pool.targets.targets[src].item.view;
        let av = aux.map_or(self.fx.dummy_view, |i| self.fx.pool.targets.targets[i].item.view);
        let rect = VkRect2D { offset: VkOffset2D { x: area[0] as i32, y: area[1] as i32 }, extent: VkExtent2D { width: area[2], height: area[3] } };
        self.fx.draw_fx(self.c, self.cmd, self.parent.target.view, self.parent.pass_extent, rect, true, pipe, sv, av, push)
    }
}

fn create_pooled_rgba16f(device: VkDevice, f: &VkDeviceFns, mem_props: &VkPhysicalDeviceMemoryProperties, width: u32, height: u32) -> Result<VulkanImage, FfiError> {
    let ici = VkImageCreateInfo {
        s_type: 14, image_type: 1, format: TARGET_FORMAT, extent: VkExtent3D { width, height, depth: 1 },
        mip_levels: 1, array_layers: 1, samples: 1, tiling: 0, usage: 0x4 | 0x10, ..Zero::ZERO
    };
    let mut image = 0;
    // SAFETY: stack create-info, valid out-pointer.
    vk("vkCreateImage", unsafe { (f.create_image)(device, &ici, null(), &mut image) })?;
    let mut req = VkMemoryRequirements::ZERO;
    // SAFETY: live image handle.
    unsafe { (f.image_requirements)(device, image, &mut req) };
    let mem_type = (0..mem_props.memory_type_count.min(32))
        .find(|&i| req.memory_type_bits & (1 << i) != 0 && mem_props.memory_types[i as usize].property_flags & 1 == 1)
        .ok_or(FfiError::Backend("no device-local Vulkan memory type"))?;
    let ai = VkMemoryAllocateInfo { s_type: 5, p_next: null(), allocation_size: req.size, memory_type_index: mem_type };
    let mut memory = 0;
    // SAFETY: stack allocate-info.
    if let Err(e) = vk("vkAllocateMemory", unsafe { (f.allocate_memory)(device, &ai, null(), &mut memory) }) {
        // SAFETY: image was just created on this device and is never exposed.
        unsafe { (f.destroy_image)(device, image, null()) };
        return Err(e);
    }
    // SAFETY: image and memory belong to this device; offset 0 satisfies alignment.
    if let Err(e) = vk("vkBindImageMemory", unsafe { (f.bind_image_memory)(device, image, memory, 0) }) {
        // SAFETY: image and memory were just created on this device and are never exposed.
        unsafe { (f.destroy_image)(device, image, null()); (f.free_memory)(device, memory, null()); }
        return Err(e);
    }
    let vci = VkImageViewCreateInfo { s_type: 15, image, view_type: 1, format: TARGET_FORMAT, subresource_range: COLOR_RANGE, ..Zero::ZERO };
    let mut view = 0;
    // SAFETY: live bound image.
    if let Err(e) = vk("vkCreateImageView", unsafe { (f.create_image_view)(device, &vci, null(), &mut view) }) {
        // SAFETY: image and memory were just created on this device and are never exposed.
        unsafe { (f.destroy_image)(device, image, null()); (f.free_memory)(device, memory, null()); }
        return Err(e);
    }
    Ok(VulkanImage { image, memory, view })
}
