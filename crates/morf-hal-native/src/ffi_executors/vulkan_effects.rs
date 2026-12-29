//! Vulkan pooled RGBA16F layers, Gaussian mirror backdrop, and built-in/custom effect chains.
//!
//! Used by `VulkanDevice` / `VulkanFfiExecutor` inside `vulkan.rs`.

use super::*;
use crate::effects::{GpuBackdrop, GpuFrameEffects, GpuLayer};
use morf_hal_core::effects::{DEFAULT_FX_POOL_BUDGET_BYTES, EffectOps, ParentPass, TargetPool};

const FX_DESC_CAP: u32 = 512;
pub(super) const FX_TARGET_IDLE_FRAMES: u64 = 120;
const PER_SLOT_FX_BUDGET_BYTES: u64 = DEFAULT_FX_POOL_BUDGET_BYTES / FRAMES_IN_FLIGHT as u64;

/// Per-frame-slot pool of RGBA16F render targets plus a transient post-effect descriptor pool.
#[derive(Debug)]
pub(super) struct FxPool {
    pub targets: TargetPool<VulkanImage>,
    pub desc_pool: vk::DescriptorPool,
    pub sets: Vec<((vk::ImageView, vk::ImageView), vk::DescriptorSet)>,
    pub retired: Vec<VulkanImage>,
}

impl Default for FxPool {
    fn default() -> Self {
        Self {
            targets: TargetPool::with_budget(PER_SLOT_FX_BUDGET_BYTES),
            desc_pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
            retired: Vec::new(),
        }
    }
}

impl FxPool {
    pub(super) fn reset_frame(
        &mut self,
        device: &ash::Device,
        reset_descs: bool,
    ) -> (Vec<VulkanImage>, Result<(), FfiError>) {
        let mut stale = core::mem::take(&mut self.retired);
        self.targets
            .reset_frame_and_evict(FX_TARGET_IDLE_FRAMES, |img| stale.push(img));
        let reset_res = if reset_descs || !stale.is_empty() {
            self.sets.clear();
            if !self.desc_pool.is_null() {
                vk_res(
                    "vkResetDescriptorPool",
                    // SAFETY: caller waited on this frame slot's fence; no sets in this pool are in flight.
                    unsafe {
                        device.reset_descriptor_pool(
                            self.desc_pool,
                            vk::DescriptorPoolResetFlags::empty(),
                        )
                    },
                )
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        (stale, reset_res)
    }

    pub(super) fn trim_idle(
        &mut self,
        device: &ash::Device,
    ) -> (Vec<VulkanImage>, Result<(), FfiError>) {
        let mut stale = core::mem::take(&mut self.retired);
        self.targets.trim_idle(|img| stale.push(img));
        let reset_res = if !stale.is_empty() {
            self.sets.clear();
            if !self.desc_pool.is_null() {
                vk_res(
                    "vkResetDescriptorPool(trim_idle)",
                    // SAFETY: caller waited for device idle (`finish()`) before trimming slots.
                    unsafe {
                        device.reset_descriptor_pool(
                            self.desc_pool,
                            vk::DescriptorPoolResetFlags::empty(),
                        )
                    },
                )
            } else {
                Ok(())
            }
        } else {
            Ok(())
        };
        (stale, reset_res)
    }

    fn ensure_desc_pool(&mut self, device: &ash::Device) -> Result<(), FfiError> {
        if !self.desc_pool.is_null() {
            return Ok(());
        }
        let sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(3 * FX_DESC_CAP),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(FX_DESC_CAP),
        ];
        let pci = vk::DescriptorPoolCreateInfo::default()
            .max_sets(FX_DESC_CAP)
            .pool_sizes(&sizes);
        // SAFETY: stack create-info on live device.
        self.desc_pool = vk_res("vkCreateDescriptorPool", unsafe {
            device.create_descriptor_pool(&pci, None)
        })?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn get_set(
        &mut self,
        device: &ash::Device,
        layout: vk::DescriptorSetLayout,
        sampler: vk::Sampler,
        src_view: vk::ImageView,
        aux_view: vk::ImageView,
        styles: vk::DescriptorBufferInfo,
        ramp_view: vk::ImageView,
    ) -> Result<vk::DescriptorSet, FfiError> {
        if let Some(&(_, set)) = self.sets.iter().find(|&&(k, _)| k == (src_view, aux_view)) {
            return Ok(set);
        }
        self.ensure_desc_pool(device)?;
        if self.sets.len() >= FX_DESC_CAP as usize {
            return Err(FfiError::Backend("effect descriptor pool exhausted"));
        }
        let layouts = [layout];
        let ai = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(self.desc_pool)
            .set_layouts(&layouts);
        // SAFETY: live pool and layout on `device`.
        let set = vk_res("vkAllocateDescriptorSets", unsafe {
            device.allocate_descriptor_sets(&ai)
        })?[0];
        let img0 = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(src_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let img1 = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(aux_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let buf2 = [styles];
        let img3 = [vk::DescriptorImageInfo::default()
            .sampler(sampler)
            .image_view(ramp_view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let writes = [
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img0),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img1),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                .buffer_info(&buf2),
            vk::WriteDescriptorSet::default()
                .dst_set(set)
                .dst_binding(3)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .image_info(&img3),
        ];
        // SAFETY: `set` was just allocated; every referenced descriptor info is live for the call.
        unsafe { device.update_descriptor_sets(&writes, &[]) };
        self.sets.push(((src_view, aux_view), set));
        Ok(set)
    }

    pub(super) fn destroy(&mut self, device: &ash::Device, mut free_img: impl FnMut(VulkanImage)) {
        for img in self.retired.drain(..) {
            free_img(img);
        }
        self.targets.drain_with(free_img);
        if !self.desc_pool.is_null() {
            // SAFETY: device is idle during Drop.
            unsafe { device.destroy_descriptor_pool(self.desc_pool, None) };
            self.desc_pool = vk::DescriptorPool::null();
        }
        self.sets.clear();
    }
}

/// Saved parent target state while drawing inside a nested layer.
#[derive(Clone, Copy)]
pub(super) struct SavedTarget {
    pub target: VulkanTarget,
    pub format: vk::Format,
    pub fb_extent: [u32; 2],
    pub pass_extent: [u32; 2],
    pub origin: [u32; 2],
    pub scissor: vk::Rect2D,
}

impl SavedTarget {
    fn as_parent_pass(self) -> ParentPass {
        ParentPass {
            pass_extent: self.pass_extent,
            origin: self.origin,
            scissor: [
                self.scissor.offset.x.max(0) as u32,
                self.scissor.offset.y.max(0) as u32,
                self.scissor.extent.width,
                self.scissor.extent.height,
            ],
        }
    }
}

/// Borrowed per-frame Vulkan resources needed to execute `PushLayer`, `PopLayer`, and `BackdropBlur`.
pub(super) struct VulkanFx<'a> {
    pub device: &'a ash::Device,
    pub rp: RenderPassCtx<'a>,
    pub pool: &'a mut FxPool,
    pub mem_props: &'a vk::PhysicalDeviceMemoryProperties,
    pub max_image_dimension2_d: u32,
    /// `[opaque, additive, src_over]` post pipelines (`post.vert` + `post.frag`).
    pub post_pipes: [vk::Pipeline; 3],
    pub post_set_layout: vk::DescriptorSetLayout,
    pub post_layout: vk::PipelineLayout,
    pub effect_pipes: &'a [vk::Pipeline],
    pub sampler: vk::Sampler,
    pub styles_info: vk::DescriptorBufferInfo,
    pub ramp_view: vk::ImageView,
    pub dummy_view: vk::ImageView,
    pub fx: GpuFrameEffects<'a>,
}

impl VulkanFx<'_> {
    fn alloc_target(&mut self, w: u32, h: u32) -> Result<usize, FfiError> {
        let (device, mem_props, max_dim) =
            (self.device, self.mem_props, self.max_image_dimension2_d);
        let pool = &mut *self.pool;
        let sets = &mut pool.sets;
        let retired = &mut pool.retired;
        pool.targets.acquire(
            w,
            h,
            None,
            "",
            |bw, bh, _| create_pooled_rgba16f(device, mem_props, max_dim, bw, bh),
            |old| {
                sets.retain(|((s, a), _)| *s != old.view && *a != old.view);
                retired.push(old);
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_fx(
        &mut self,
        cmd: vk::CommandBuffer,
        dst_view: vk::ImageView,
        dst_format: vk::Format,
        fb_extent: [u32; 2],
        vp: [u32; 2],
        area: vk::Rect2D,
        load: bool,
        pipe: vk::Pipeline,
        src_view: vk::ImageView,
        aux_view: vk::ImageView,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let set = self.pool.get_set(
            self.device,
            self.post_set_layout,
            self.sampler,
            src_view,
            aux_view,
            self.styles_info,
            self.ramp_view,
        )?;
        let load_op = if load {
            vk::AttachmentLoadOp::LOAD
        } else {
            vk::AttachmentLoadOp::DONT_CARE
        };
        let viewport = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: vp[0] as f32,
            height: vp[1] as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        let push_bytes = f32x8_to_bytes(push);
        self.rp.begin(
            cmd, dst_view, dst_format, fb_extent, area, load_op, [0.0; 4],
        )?;
        // SAFETY: `cmd` is recording inside a live Vulkan 1.1 render pass over `dst_view`; `src_view`/`aux_view` are SHADER_READ_ONLY.
        unsafe {
            self.device.cmd_set_viewport(cmd, 0, &[viewport]);
            self.device.cmd_set_scissor(cmd, 0, &[area]);
            self.device
                .cmd_bind_pipeline(cmd, vk::PipelineBindPoint::GRAPHICS, pipe);
            self.device.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::GRAPHICS,
                self.post_layout,
                0,
                &[set],
                &[],
            );
            self.device.cmd_push_constants(
                cmd,
                self.post_layout,
                vk::ShaderStageFlags::FRAGMENT,
                0,
                &push_bytes,
            );
            self.device.cmd_draw(cmd, 3, 1, 0, 0);
        }
        self.rp.end(cmd);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn pass_into_view(
        &mut self,
        cmd: vk::CommandBuffer,
        dst_idx: usize,
        w: u32,
        h: u32,
        pipe: vk::Pipeline,
        src_view: vk::ImageView,
        aux_view: vk::ImageView,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let pooled = &self.pool.targets.targets[dst_idx];
        let (dst, fb_extent) = (pooled.item, pooled.extent);
        image_barrier(
            self.device,
            cmd,
            dst.image,
            [
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::empty(),
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: w,
                height: h,
            },
        };
        self.draw_fx(
            cmd,
            dst.view,
            TARGET_FORMAT,
            fb_extent,
            [w, h],
            area,
            false,
            pipe,
            src_view,
            aux_view,
            push,
        )?;
        image_barrier(
            self.device,
            cmd,
            dst.image,
            [
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ],
            [
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::SHADER_READ,
            ],
            [
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            ],
        );
        Ok(())
    }

    /// Executes `PushLayer`: acquires a pooled RGBA16F target sized to `layer.rect` and opens a Vulkan 1.1 render pass.
    pub(super) fn push_layer(
        &mut self,
        cmd: vk::CommandBuffer,
        layer: GpuLayer,
    ) -> Result<(usize, VulkanTarget, [u32; 2]), FfiError> {
        let (rw, rh) = (layer.rect[2].max(1), layer.rect[3].max(1));
        let idx = self.alloc_target(rw, rh)?;
        let pooled = &self.pool.targets.targets[idx];
        let (img, fb_extent) = (pooled.item, pooled.extent);
        image_barrier(
            self.device,
            cmd,
            img.image,
            [
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::empty(),
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
        let clear_area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: fb_extent[0],
                height: fb_extent[1],
            },
        };
        let area = vk::Rect2D {
            offset: vk::Offset2D { x: 0, y: 0 },
            extent: vk::Extent2D {
                width: rw,
                height: rh,
            },
        };
        let vp = vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: rw as f32,
            height: rh as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        };
        self.rp.begin(
            cmd,
            img.view,
            TARGET_FORMAT,
            fb_extent,
            clear_area,
            vk::AttachmentLoadOp::CLEAR,
            [0.0; 4],
        )?;
        // SAFETY: recording buffer inside the newly opened render pass.
        unsafe {
            self.device.cmd_set_viewport(cmd, 0, &[vp]);
            self.device.cmd_set_scissor(cmd, 0, &[area]);
        }
        Ok((
            idx,
            VulkanTarget {
                image: img.image,
                view: img.view,
                extent: [rw, rh],
            },
            fb_extent,
        ))
    }

    /// Executes `PopLayer`: runs the layer's effect chain, composites onto `parent`, and releases pooled targets.
    pub(super) fn pop_layer(
        &mut self,
        cmd: vk::CommandBuffer,
        layer_idx: usize,
        layer: GpuLayer,
        parent: SavedTarget,
    ) -> Result<(), FfiError> {
        if layer.rect[2] > 0 && layer.rect[3] > 0 {
            let img = self.pool.targets.targets[layer_idx].item;
            image_barrier(
                self.device,
                cmd,
                img.image,
                [
                    vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                ],
                [
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    vk::AccessFlags::SHADER_READ,
                ],
                [
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::PipelineStageFlags::FRAGMENT_SHADER,
                ],
            );
        }
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::pop_layer(
            &mut VkOps {
                fx: self,
                cmd,
                parent,
            },
            layer_idx,
            layer,
            parent.as_parent_pass(),
            effect_ops,
        )
    }

    /// Executes `BackdropBlur` / `BackdropEffect` via mirror-boundary Gaussian/effect chain onto `parent`.
    pub(super) fn backdrop_effect(
        &mut self,
        cmd: vk::CommandBuffer,
        bd: GpuBackdrop,
        parent: SavedTarget,
    ) -> Result<(), FfiError> {
        let effect_ops = self.fx.effect_ops;
        morf_hal_core::effects::backdrop_effect(
            &mut VkOps {
                fx: self,
                cmd,
                parent,
            },
            bd,
            parent.as_parent_pass(),
            effect_ops,
        )
    }
}

struct VkOps<'a, 'b> {
    fx: &'a mut VulkanFx<'b>,
    cmd: vk::CommandBuffer,
    parent: SavedTarget,
}

impl EffectOps for VkOps<'_, '_> {
    fn acquire(&mut self, w: u32, h: u32) -> Result<usize, FfiError> {
        self.fx.alloc_target(w, h)
    }
    fn release(&mut self, idx: usize) {
        let pool = &mut *self.fx.pool;
        let sets = &mut pool.sets;
        let retired = &mut pool.retired;
        pool.targets.release_with(idx, |old| {
            sets.retain(|&((s, a), _)| s != old.view && a != old.view);
            retired.push(old);
        });
    }
    fn pass_into(
        &mut self,
        dst: usize,
        w: u32,
        h: u32,
        src: usize,
        aux: Option<usize>,
        custom_slot: Option<u32>,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let pipe = match custom_slot {
            Some(slot) => *self
                .fx
                .effect_pipes
                .get(slot as usize)
                .ok_or(FfiError::Backend("effect shader slot out of range"))?,
            None => self.fx.post_pipes[0],
        };
        let sv = self.fx.pool.targets.targets[src].item.view;
        let av = aux.map_or(self.fx.dummy_view, |i| {
            self.fx.pool.targets.targets[i].item.view
        });
        self.fx
            .pass_into_view(self.cmd, dst, w, h, pipe, sv, av, push)
    }
    fn copy_parent(&mut self, dst: usize, w: u32, h: u32, push: [f32; 8]) -> Result<(), FfiError> {
        image_barrier(
            self.fx.device,
            self.cmd,
            self.parent.target.image,
            [
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ],
            [
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::AccessFlags::SHADER_READ,
            ],
            [
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            ],
        );
        let res = self.fx.pass_into_view(
            self.cmd,
            dst,
            w,
            h,
            self.fx.post_pipes[0],
            self.parent.target.view,
            self.fx.dummy_view,
            push,
        );
        image_barrier(
            self.fx.device,
            self.cmd,
            self.parent.target.image,
            [
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            ],
            [
                vk::AccessFlags::SHADER_READ,
                vk::AccessFlags::COLOR_ATTACHMENT_READ | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
            ],
            [
                vk::PipelineStageFlags::FRAGMENT_SHADER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ],
        );
        res
    }
    fn draw_parent(
        &mut self,
        area: [u32; 4],
        src: usize,
        aux: Option<usize>,
        src_over: bool,
        push: [f32; 8],
    ) -> Result<(), FfiError> {
        let pipe = if src_over {
            self.fx.post_pipes[2]
        } else {
            self.fx.post_pipes[0]
        };
        let sv = self.fx.pool.targets.targets[src].item.view;
        let av = aux.map_or(self.fx.dummy_view, |i| {
            self.fx.pool.targets.targets[i].item.view
        });
        let rect = vk::Rect2D {
            offset: vk::Offset2D {
                x: area[0] as i32,
                y: area[1] as i32,
            },
            extent: vk::Extent2D {
                width: area[2],
                height: area[3],
            },
        };
        self.fx.draw_fx(
            self.cmd,
            self.parent.target.view,
            self.parent.format,
            self.parent.fb_extent,
            self.parent.pass_extent,
            rect,
            true,
            pipe,
            sv,
            av,
            push,
        )
    }
}

fn create_pooled_rgba16f(
    device: &ash::Device,
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    max_image_dimension2_d: u32,
    width: u32,
    height: u32,
) -> Result<VulkanImage, FfiError> {
    morf_hal_core::validate_texture_extent_2d(width, height, max_image_dimension2_d)?;
    let ici = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(TARGET_FORMAT)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::COLOR_ATTACHMENT);
    // SAFETY: stack create-info on live device.
    let image = vk_res("vkCreateImage", unsafe { device.create_image(&ici, None) })?;
    // SAFETY: live image handle on `device`.
    let req = unsafe { device.get_image_memory_requirements(image) };
    let Some(mem_type) = (0..mem_props.memory_type_count.min(32)).find(|&i| {
        req.memory_type_bits & (1 << i) != 0
            && mem_props.memory_types[i as usize]
                .property_flags
                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
    }) else {
        // SAFETY: image was just created on this device and is never exposed.
        unsafe { device.destroy_image(image, None) };
        return Err(FfiError::Backend("no device-local Vulkan memory type"));
    };
    let ai = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(mem_type);
    // SAFETY: stack allocate-info on live device.
    let memory = match vk_res("vkAllocateMemory", unsafe {
        device.allocate_memory(&ai, None)
    }) {
        Ok(m) => m,
        Err(e) => {
            // SAFETY: image was just created on this device and is never exposed.
            unsafe { device.destroy_image(image, None) };
            return Err(e);
        }
    };
    // SAFETY: image and memory belong to this device; offset 0 satisfies alignment.
    if let Err(e) = vk_res("vkBindImageMemory", unsafe {
        device.bind_image_memory(image, memory, 0)
    }) {
        // SAFETY: image and memory were just created on this device and are never exposed.
        unsafe {
            device.destroy_image(image, None);
            device.free_memory(memory, None);
        }
        return Err(e);
    }
    let vci = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(TARGET_FORMAT)
        .subresource_range(COLOR_RANGE);
    // SAFETY: live bound image on `device`.
    let view = match vk_res("vkCreateImageView", unsafe {
        device.create_image_view(&vci, None)
    }) {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: image and memory were just created on this device and are never exposed.
            unsafe {
                device.destroy_image(image, None);
                device.free_memory(memory, None);
            }
            return Err(e);
        }
    };
    Ok(VulkanImage {
        image,
        memory,
        view,
    })
}
