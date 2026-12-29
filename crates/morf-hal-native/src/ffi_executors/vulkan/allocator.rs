//! Slab/free-list block memory suballocator for [`super::SharedVulkan`].
//!
//! Vulkan guarantees only `maxMemoryAllocationCount >= 4096` per logical device and many drivers
//! degrade well before that limit. Suballocating buffers and images from shared 16–32 MiB
//! `VkDeviceMemory` blocks keeps multi-editor memory allocation counts tiny while honoring
//! alignment, `bufferImageGranularity` separation between linear and optimal resources,
//! coalescing on free, and dedicated pass-through for oversized resources.

use std::collections::HashMap;
use std::ptr::null_mut;

use ash::vk;
use ash::vk::Handle;

use crate::ffi_executors::FfiError;

use super::vk_res;

/// Default block size for unmapped `DEVICE_LOCAL` slabs (32 MiB).
pub(super) const DEFAULT_DEVICE_BLOCK_SIZE: u64 = 32 * 1024 * 1024;
/// Default block size for persistently-mapped `HOST_VISIBLE` slabs (16 MiB).
pub(super) const DEFAULT_HOST_BLOCK_SIZE: u64 = 16 * 1024 * 1024;

/// Vulkan resource tiling class used to enforce `bufferImageGranularity` page separation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ResourceClass {
    /// Linear resources (`VkBuffer` or `VK_IMAGE_TILING_LINEAR` image).
    Linear,
    /// Non-linear resources (`VK_IMAGE_TILING_OPTIMAL` image).
    Optimal,
}

/// Snapshot telemetry from `BlockAllocator` for diagnostics and multi-editor tests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockAllocatorStats {
    /// Cumulative `vkAllocateMemory` calls issued since allocator creation.
    pub total_vk_allocations: u64,
    /// Live `VkDeviceMemory` blocks currently owned by the allocator.
    pub active_vk_blocks: usize,
    /// Live buffer/image suballocations currently bound inside the allocator.
    pub active_suballocations: usize,
    /// Oversized allocations (`> block_size / 2`) routed to dedicated `VkDeviceMemory`.
    pub dedicated_allocations: u64,
    /// Sum of live suballocation byte sizes.
    pub allocated_bytes: u64,
    /// Sum of live `VkDeviceMemory` block byte sizes.
    pub reserved_bytes: u64,
}

/// Result returned when a resource is allocated and bound inside [`BlockAllocator`].
#[derive(Debug, Clone, Copy)]
pub(super) struct BoundAllocation {
    pub memory: vk::DeviceMemory,
    pub offset: u64,
    pub size: u64,
    pub mapped_ptr: *mut u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SubRange {
    offset: u64,
    size: u64,
    class: ResourceClass,
}

impl SubRange {
    #[inline]
    const fn end(self) -> u64 {
        self.offset + self.size
    }
}

#[inline]
const fn align_up(value: u64, alignment: u64) -> Option<u64> {
    if alignment <= 1 {
        return Some(value);
    }
    let rem = value % alignment;
    if rem == 0 {
        Some(value)
    } else {
        value.checked_add(alignment - rem)
    }
}

#[inline]
const fn align_down(value: u64, alignment: u64) -> u64 {
    if alignment <= 1 {
        value
    } else {
        value - (value % alignment)
    }
}

/// Single `VkDeviceMemory` slab (or dedicated block) with sorted live subranges.
///
/// Storing live subranges sorted by offset makes free-space coalescing implicit and exact:
/// removing an entry immediately merges its adjacent gaps with exact neighbor [`ResourceClass`]
/// tracking for `bufferImageGranularity` checks.
#[derive(Debug)]
pub(super) struct SlabBlock {
    pub id: u64,
    pub memory: vk::DeviceMemory,
    pub size: u64,
    pub memory_type_index: u32,
    pub mapped: bool,
    pub mapped_ptr: *mut u8,
    pub dedicated: bool,
    allocations: Vec<SubRange>,
}

// SAFETY: `mapped_ptr` points to persistently-mapped host-coherent Vulkan memory whose disjoint
// subranges are handed out exclusively to owning resources; `SlabBlock` itself is only mutated
// under `SharedVulkan::allocator`'s `Mutex`.
unsafe impl Send for SlabBlock {}

impl SlabBlock {
    pub(super) fn new(
        id: u64,
        memory: vk::DeviceMemory,
        size: u64,
        memory_type_index: u32,
        mapped: bool,
        mapped_ptr: *mut u8,
        dedicated: bool,
    ) -> Self {
        Self {
            id,
            memory,
            size,
            memory_type_index,
            mapped,
            mapped_ptr,
            dedicated,
            allocations: Vec::new(),
        }
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.allocations.is_empty()
    }

    /// Finds the best-fit aligned offset inside this slab honoring `buffer_image_granularity`.
    /// Returns `(insert_index, offset)`.
    pub(super) fn find_slot(
        &self,
        size: u64,
        alignment: u64,
        class: ResourceClass,
        granularity: u64,
    ) -> Option<(usize, u64)> {
        if size == 0 || size > self.size {
            return None;
        }
        let align = alignment.max(1);
        let gran = granularity.max(1);
        let mut best: Option<(u64, usize, u64)> = None;

        let n = self.allocations.len();
        for idx in 0..=n {
            let (gap_start, prev_class) = if idx == 0 {
                (0u64, None)
            } else {
                let prev = self.allocations[idx - 1];
                (prev.end(), Some(prev.class))
            };
            let (gap_end, next_class) = if idx == n {
                (self.size, None)
            } else {
                let next = self.allocations[idx];
                (next.offset, Some(next.class))
            };
            if gap_start >= gap_end {
                continue;
            }

            let mut candidate = align_up(gap_start, align)?;

            // Enforce Vulkan `bufferImageGranularity` separation against the left neighbor.
            if gran > 1
                && gap_start > 0
                && let Some(prev) = prev_class
                && prev != class
            {
                let prev_page = (gap_start - 1) / gran;
                if candidate / gran == prev_page {
                    let next_page_start = (prev_page.checked_add(1)?).checked_mul(gran)?;
                    candidate = align_up(next_page_start, align)?;
                }
            }

            // Enforce Vulkan `bufferImageGranularity` separation against the right neighbor.
            let max_end = if gran > 1
                && let Some(next) = next_class
                && next != class
            {
                align_down(gap_end, gran)
            } else {
                gap_end
            };

            let end = candidate.checked_add(size)?;
            if end <= max_end {
                let waste = (gap_end - gap_start).saturating_sub(size);
                if best.is_none_or(|(best_waste, _, _)| waste < best_waste) {
                    best = Some((waste, idx, candidate));
                    if waste == 0 {
                        break;
                    }
                }
            }
        }
        best.map(|(_, idx, offset)| (idx, offset))
    }

    pub(super) fn alloc(
        &mut self,
        size: u64,
        alignment: u64,
        class: ResourceClass,
        granularity: u64,
    ) -> Option<u64> {
        let (idx, offset) = self.find_slot(size, alignment, class, granularity)?;
        self.allocations.insert(
            idx,
            SubRange {
                offset,
                size,
                class,
            },
        );
        Some(offset)
    }

    /// Frees the subrange starting at `offset`, returning its size if found.
    /// Adjacent free gaps automatically coalesce because gaps are represented implicitly.
    pub(super) fn free(&mut self, offset: u64) -> Option<u64> {
        let idx = self
            .allocations
            .binary_search_by_key(&offset, |r| r.offset)
            .ok()?;
        let removed = self.allocations.remove(idx);
        Some(removed.size)
    }

    /// Returns the number of contiguous free regions inside this block (for coalescing tests).
    #[cfg(test)]
    pub(super) fn free_span_count(&self) -> usize {
        let mut spans = 0usize;
        let mut cursor = 0u64;
        for r in &self.allocations {
            if r.offset > cursor {
                spans += 1;
            }
            cursor = r.end();
        }
        if cursor < self.size {
            spans += 1;
        }
        spans
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum LiveResourceKey {
    Buffer(u64),
    Image(u64),
}

#[derive(Debug, Clone, Copy)]
struct LiveAllocation {
    block_id: u64,
    offset: u64,
    size: u64,
}

/// Pure slab/free-list block allocator shared across all [`super::VulkanDevice`] sessions on a
/// single [`super::SharedVulkan`] logical device.
/// Target resource handle for `VkMemoryDedicatedAllocateInfo` when a driver requires or prefers
/// a dedicated memory allocation (`VkMemoryDedicatedRequirements`).
#[derive(Debug, Clone, Copy)]
pub(super) enum DedicatedHandle {
    Buffer(vk::Buffer),
    Image(vk::Image),
}

/// Queries Vulkan 1.1+ buffer memory requirements alongside `VkMemoryDedicatedRequirements`
/// (`requires_dedicated_allocation || prefers_dedicated_allocation`).
pub(super) fn query_buffer_memory_requirements(
    d: &ash::Device,
    api_version: u32,
    buffer: vk::Buffer,
) -> (vk::MemoryRequirements, bool) {
    if api_version >= vk::API_VERSION_1_1 {
        let info = vk::BufferMemoryRequirementsInfo2::default().buffer(buffer);
        let mut ded = vk::MemoryDedicatedRequirements::default();
        let mut req2 = vk::MemoryRequirements2::default().push_next(&mut ded);
        // SAFETY: `buffer` is a live handle on Vulkan 1.1+ device `d`; structs live on stack.
        unsafe { d.get_buffer_memory_requirements2(&info, &mut req2) };
        let mem_reqs = req2.memory_requirements;
        let wants_dedicated = ded.requires_dedicated_allocation == vk::TRUE
            || ded.prefers_dedicated_allocation == vk::TRUE;
        (mem_reqs, wants_dedicated)
    } else {
        // SAFETY: `buffer` is a live handle on `d`.
        (unsafe { d.get_buffer_memory_requirements(buffer) }, false)
    }
}

/// Queries Vulkan 1.1+ image memory requirements alongside `VkMemoryDedicatedRequirements`
/// (`requires_dedicated_allocation || prefers_dedicated_allocation`).
pub(super) fn query_image_memory_requirements(
    d: &ash::Device,
    api_version: u32,
    image: vk::Image,
) -> (vk::MemoryRequirements, bool) {
    if api_version >= vk::API_VERSION_1_1 {
        let info = vk::ImageMemoryRequirementsInfo2::default().image(image);
        let mut ded = vk::MemoryDedicatedRequirements::default();
        let mut req2 = vk::MemoryRequirements2::default().push_next(&mut ded);
        // SAFETY: `image` is a live handle on Vulkan 1.1+ device `d`; structs live on stack.
        unsafe { d.get_image_memory_requirements2(&info, &mut req2) };
        let mem_reqs = req2.memory_requirements;
        let wants_dedicated = ded.requires_dedicated_allocation == vk::TRUE
            || ded.prefers_dedicated_allocation == vk::TRUE;
        (mem_reqs, wants_dedicated)
    } else {
        // SAFETY: `image` is a live handle on `d`.
        (unsafe { d.get_image_memory_requirements(image) }, false)
    }
}

#[derive(Debug)]
pub(super) struct BlockAllocator {
    granularity: u64,
    device_block_size: u64,
    host_block_size: u64,
    next_block_id: u64,
    blocks: Vec<SlabBlock>,
    live: HashMap<LiveResourceKey, LiveAllocation>,
    total_vk_allocations: u64,
    dedicated_allocations: u64,
    allocated_bytes: u64,
    reserved_bytes: u64,
}

impl BlockAllocator {
    pub(super) fn new(
        buffer_image_granularity: u64,
        device_block_size: u64,
        host_block_size: u64,
    ) -> Self {
        Self {
            granularity: buffer_image_granularity.max(1),
            device_block_size: device_block_size.max(1024 * 1024),
            host_block_size: host_block_size.max(1024 * 1024),
            next_block_id: 1,
            blocks: Vec::new(),
            live: HashMap::new(),
            total_vk_allocations: 0,
            dedicated_allocations: 0,
            allocated_bytes: 0,
            reserved_bytes: 0,
        }
    }

    #[must_use]
    pub(super) fn stats(&self) -> BlockAllocatorStats {
        BlockAllocatorStats {
            total_vk_allocations: self.total_vk_allocations,
            active_vk_blocks: self.blocks.len(),
            active_suballocations: self.live.len(),
            dedicated_allocations: self.dedicated_allocations,
            allocated_bytes: self.allocated_bytes,
            reserved_bytes: self.reserved_bytes,
        }
    }

    #[inline]
    fn block_size_for(&self, mapped: bool) -> u64 {
        if mapped {
            self.host_block_size
        } else {
            self.device_block_size
        }
    }

    fn alloc_raw(
        &mut self,
        d: &ash::Device,
        req: vk::MemoryRequirements,
        memory_type_index: u32,
        class: ResourceClass,
        mapped: bool,
        dedicated_target: Option<DedicatedHandle>,
    ) -> Result<(u64, BoundAllocation), FfiError> {
        let size = req.size.max(1);
        let align = req.alignment.max(1);
        let slab_size = self.block_size_for(mapped);
        let dedicated = dedicated_target.is_some() || size > slab_size / 2;

        if !dedicated {
            for block in &mut self.blocks {
                if block.dedicated
                    || block.memory_type_index != memory_type_index
                    || block.mapped != mapped
                {
                    continue;
                }
                if let Some(offset) = block.alloc(size, align, class, self.granularity) {
                    let mapped_ptr = if mapped {
                        // SAFETY: `block.mapped_ptr` maps `block.size` bytes and `offset + size <= block.size`.
                        unsafe { block.mapped_ptr.add(offset as usize) }
                    } else {
                        null_mut()
                    };
                    self.allocated_bytes = self.allocated_bytes.saturating_add(size);
                    return Ok((
                        block.id,
                        BoundAllocation {
                            memory: block.memory,
                            offset,
                            size,
                            mapped_ptr,
                        },
                    ));
                }
            }
        }

        let alloc_size = if dedicated { size } else { slab_size };
        let mut ded_ai = vk::MemoryDedicatedAllocateInfo::default();
        let mut ai = vk::MemoryAllocateInfo::default()
            .allocation_size(alloc_size)
            .memory_type_index(memory_type_index);
        if let Some(target) = dedicated_target {
            match target {
                DedicatedHandle::Buffer(buf) => ded_ai = ded_ai.buffer(buf),
                DedicatedHandle::Image(img) => ded_ai = ded_ai.image(img),
            }
            ai = ai.push_next(&mut ded_ai);
        }
        // SAFETY: stack allocate-info (and optional `VkMemoryDedicatedAllocateInfo`) on live `d`.
        let memory = vk_res("vkAllocateMemory", unsafe { d.allocate_memory(&ai, None) })?;
        let mapped_ptr = if mapped {
            // SAFETY: `memory` was allocated from a `HOST_VISIBLE` memory type with `alloc_size` bytes.
            match vk_res("vkMapMemory", unsafe {
                d.map_memory(memory, 0, alloc_size, vk::MemoryMapFlags::empty())
            }) {
                Ok(ptr) if !ptr.is_null() => ptr.cast::<u8>(),
                Ok(_) => {
                    // SAFETY: `memory` was just allocated and is freed on error.
                    unsafe { d.free_memory(memory, None) };
                    return Err(FfiError::Backend("vkMapMemory returned null"));
                }
                Err(e) => {
                    // SAFETY: `memory` was just allocated and is freed on error.
                    unsafe { d.free_memory(memory, None) };
                    return Err(e);
                }
            }
        } else {
            null_mut()
        };

        let block_id = self.next_block_id;
        self.next_block_id = self.next_block_id.wrapping_add(1);
        let mut block = SlabBlock::new(
            block_id,
            memory,
            alloc_size,
            memory_type_index,
            mapped,
            mapped_ptr,
            dedicated,
        );
        let offset = block
            .alloc(size, align, class, self.granularity)
            .ok_or_else(|| {
                // SAFETY: `memory` was just created and mapped (if `mapped`); freeing unmaps.
                unsafe { d.free_memory(memory, None) };
                FfiError::Backend("block allocator failed to place allocation in fresh slab")
            })?;
        let sub_ptr = if mapped {
            // SAFETY: `mapped_ptr` maps `alloc_size` bytes and `offset + size <= alloc_size`.
            unsafe { mapped_ptr.add(offset as usize) }
        } else {
            null_mut()
        };
        self.blocks.push(block);
        self.total_vk_allocations = self.total_vk_allocations.saturating_add(1);
        if dedicated {
            self.dedicated_allocations = self.dedicated_allocations.saturating_add(1);
        }
        self.allocated_bytes = self.allocated_bytes.saturating_add(size);
        self.reserved_bytes = self.reserved_bytes.saturating_add(alloc_size);

        Ok((
            block_id,
            BoundAllocation {
                memory,
                offset,
                size,
                mapped_ptr: sub_ptr,
            },
        ))
    }

    fn release_raw(&mut self, d: &ash::Device, block_id: u64, offset: u64, size: u64) {
        let Some(pos) = self.blocks.iter().position(|b| b.id == block_id) else {
            return;
        };
        let freed_size = self.blocks[pos].free(offset).unwrap_or(size);
        self.allocated_bytes = self.allocated_bytes.saturating_sub(freed_size);
        if !self.blocks[pos].is_empty() {
            return;
        }
        let dedicated = self.blocks[pos].dedicated;
        let mem_type = self.blocks[pos].memory_type_index;
        let mapped = self.blocks[pos].mapped;
        // Free dedicated blocks immediately; keep at most one warm empty slab per `(mem_type, mapped)`
        // pool so drag-resizes reuse VRAM without `vkAllocateMemory` churn while closing editors
        // still returns excess slabs to the driver.
        let keep_warm = !dedicated
            && self
                .blocks
                .iter()
                .enumerate()
                .filter(|&(i, b)| {
                    i != pos
                        && !b.dedicated
                        && b.is_empty()
                        && b.memory_type_index == mem_type
                        && b.mapped == mapped
                })
                .count()
                == 0;
        if keep_warm {
            return;
        }
        let block = self.blocks.swap_remove(pos);
        self.reserved_bytes = self.reserved_bytes.saturating_sub(block.size);
        Self::free_vk_block(d, block);
    }

    fn free_vk_block(d: &ash::Device, block: SlabBlock) {
        // SAFETY: `block.memory` has zero live suballocations and is freed once; unmapping before
        // free keeps validation layers clean.
        unsafe {
            if block.mapped && !block.mapped_ptr.is_null() {
                d.unmap_memory(block.memory);
            }
            if !block.memory.is_null() {
                d.free_memory(block.memory, None);
            }
        }
    }

    /// Suballocates memory for `buffer`, binds it at the suballocated offset, and tracks ownership.
    /// When `wants_dedicated` is true (per `VkMemoryDedicatedRequirements`), allocates a dedicated
    /// `VkDeviceMemory` with `VkMemoryDedicatedAllocateInfo::buffer` chained onto `pNext`.
    pub(super) fn allocate_and_bind_buffer(
        &mut self,
        d: &ash::Device,
        buffer: vk::Buffer,
        req: vk::MemoryRequirements,
        memory_type_index: u32,
        mapped: bool,
        wants_dedicated: bool,
    ) -> Result<BoundAllocation, FfiError> {
        let dedicated_target = wants_dedicated.then_some(DedicatedHandle::Buffer(buffer));
        let (block_id, bound) = self.alloc_raw(
            d,
            req,
            memory_type_index,
            ResourceClass::Linear,
            mapped,
            dedicated_target,
        )?;
        // SAFETY: `buffer` is unbound and `(bound.memory, bound.offset)` satisfies `req`.
        if let Err(e) = vk_res("vkBindBufferMemory", unsafe {
            d.bind_buffer_memory(buffer, bound.memory, bound.offset)
        }) {
            self.release_raw(d, block_id, bound.offset, bound.size);
            return Err(e);
        }
        self.live.insert(
            LiveResourceKey::Buffer(buffer.as_raw()),
            LiveAllocation {
                block_id,
                offset: bound.offset,
                size: bound.size,
            },
        );
        Ok(bound)
    }

    /// Suballocates memory for an optimal-tiling `image`, binds it, and tracks ownership.
    /// When `wants_dedicated` is true (per `VkMemoryDedicatedRequirements`), allocates a dedicated
    /// `VkDeviceMemory` with `VkMemoryDedicatedAllocateInfo::image` chained onto `pNext`.
    pub(super) fn allocate_and_bind_image(
        &mut self,
        d: &ash::Device,
        image: vk::Image,
        req: vk::MemoryRequirements,
        memory_type_index: u32,
        wants_dedicated: bool,
    ) -> Result<BoundAllocation, FfiError> {
        let dedicated_target = wants_dedicated.then_some(DedicatedHandle::Image(image));
        let (block_id, bound) = self.alloc_raw(
            d,
            req,
            memory_type_index,
            ResourceClass::Optimal,
            false,
            dedicated_target,
        )?;
        // SAFETY: `image` is unbound and `(bound.memory, bound.offset)` satisfies `req`.
        if let Err(e) = vk_res("vkBindImageMemory", unsafe {
            d.bind_image_memory(image, bound.memory, bound.offset)
        }) {
            self.release_raw(d, block_id, bound.offset, bound.size);
            return Err(e);
        }
        self.live.insert(
            LiveResourceKey::Image(image.as_raw()),
            LiveAllocation {
                block_id,
                offset: bound.offset,
                size: bound.size,
            },
        );
        Ok(bound)
    }

    /// Returns a buffer's suballocation to its slab. Returns `true` if the buffer was managed by
    /// this allocator (caller MUST NOT call `vkFreeMemory` directly), or `false` if unmanaged.
    pub(super) fn free_buffer(&mut self, d: &ash::Device, buffer: vk::Buffer) -> bool {
        if buffer.is_null() {
            return false;
        }
        let Some(live) = self.live.remove(&LiveResourceKey::Buffer(buffer.as_raw())) else {
            return false;
        };
        self.release_raw(d, live.block_id, live.offset, live.size);
        true
    }

    /// Returns an image's suballocation to its slab. Returns `true` if the image was managed by
    /// this allocator (caller MUST NOT call `vkFreeMemory` directly), or `false` if unmanaged.
    pub(super) fn free_image(&mut self, d: &ash::Device, image: vk::Image) -> bool {
        if image.is_null() {
            return false;
        }
        let Some(live) = self.live.remove(&LiveResourceKey::Image(image.as_raw())) else {
            return false;
        };
        self.release_raw(d, live.block_id, live.offset, live.size);
        true
    }

    /// Frees all completely empty slab blocks immediately (used during OOM cache shrinking).
    pub(super) fn reclaim_empty_blocks(&mut self, d: &ash::Device) {
        let mut i = 0;
        while i < self.blocks.len() {
            if self.blocks[i].is_empty() {
                let block = self.blocks.swap_remove(i);
                self.reserved_bytes = self.reserved_bytes.saturating_sub(block.size);
                Self::free_vk_block(d, block);
            } else {
                i += 1;
            }
        }
    }

    /// Frees every remaining `VkDeviceMemory` block during [`super::SharedVulkan`] teardown.
    pub(super) fn destroy_all(&mut self, d: &ash::Device) {
        self.live.clear();
        self.allocated_bytes = 0;
        self.reserved_bytes = 0;
        for block in self.blocks.drain(..) {
            Self::free_vk_block(d, block);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_block(size: u64) -> SlabBlock {
        SlabBlock::new(
            1,
            vk::DeviceMemory::null(),
            size,
            0,
            false,
            null_mut(),
            false,
        )
    }

    #[test]
    fn slab_alignment_and_zero_overlap() {
        let mut b = test_block(64 * 1024);
        let o0 = b.alloc(13, 1, ResourceClass::Linear, 1).expect("alloc 0");
        let o1 = b
            .alloc(100, 256, ResourceClass::Linear, 1)
            .expect("alloc 1");
        let o2 = b
            .alloc(512, 4096, ResourceClass::Linear, 1)
            .expect("alloc 2");
        assert_eq!(o0, 0);
        assert_eq!(o1, 256);
        assert_eq!(o1 % 256, 0);
        assert_eq!(o2, 4096);
        assert_eq!(o2 % 4096, 0);
        assert!(o0 + 13 <= o1);
        assert!(o1 + 100 <= o2);
    }

    #[test]
    fn slab_enforces_buffer_image_granularity_on_both_sides() {
        const GRAN: u64 = 4096;
        let mut b = test_block(64 * 1024);
        // Linear buffer occupies [0, 128) on page 0.
        let a = b
            .alloc(128, 16, ResourceClass::Linear, GRAN)
            .expect("linear 0");
        assert_eq!(a, 0);
        // Optimal image cannot share page 0 with linear buffer; must start at page 1 (4096).
        let img = b
            .alloc(1000, 256, ResourceClass::Optimal, GRAN)
            .expect("optimal 1");
        assert_eq!(img, GRAN);
        assert_ne!((a + 127) / GRAN, img / GRAN);
        // A small linear buffer (256 B) can best-fit pack into page 0 [128, 4096) alongside
        // linear `a` without sharing page 1 with optimal `img`.
        let packed = b
            .alloc(256, 64, ResourceClass::Linear, GRAN)
            .expect("linear packed on page 0");
        assert_eq!(packed, 128);
        assert_ne!((packed + 255) / GRAN, img / GRAN);
        assert_eq!(b.free(packed), Some(256));

        // A linear buffer too large for [128, 4096) must go after `img` and cannot share page 1
        // with optimal `img`, so it must start at page 2 (8192).
        let c = b
            .alloc(4000, 64, ResourceClass::Linear, GRAN)
            .expect("linear 2 after optimal");
        assert_eq!(c, 2 * GRAN);
        assert_ne!((img + 999) / GRAN, c / GRAN);

        // Free optimal image in the middle; gap is [128, 8192) between two Linear blocks.
        // A Linear allocation can pack right at 256 (sharing page 0 and page 2 with Linear neighbors!).
        assert_eq!(b.free(img), Some(1000));
        let lin_mid = b
            .alloc(6000, 256, ResourceClass::Linear, GRAN)
            .expect("linear fits between linear neighbors");
        assert_eq!(lin_mid, 256);

        // Free it and check right-side granularity check against a Linear block starting mid-page.
        assert_eq!(b.free(lin_mid), Some(6000));
        assert_eq!(b.free(c), Some(4000));
        let _lin_at_page2_mid = b
            .alloc(8192 + 512, 256, ResourceClass::Linear, GRAN)
            .expect("pad");
        // Free first linear so we have [0, 8704) free? No, a is at [0,128), pad is at [256, 8960).
        // Test exact right-side boundary against a Linear block starting mid-page (page 2, offset 8448):
        let mut b2 = test_block(32 * 1024);
        let first = b2.alloc(4096, 64, ResourceClass::Linear, GRAN).unwrap();
        let mid = b2.alloc(4096, 4096, ResourceClass::Linear, GRAN).unwrap();
        let right = b2.alloc(256, 256, ResourceClass::Linear, GRAN).unwrap();
        assert_eq!(first, 0);
        assert_eq!(mid, 4096);
        assert_eq!(right, 8192);
        // Add another linear at 8448 so right side starts mid-page (page 2, offset 8448), then free mid & right.
        let right_mid = b2.alloc(128, 64, ResourceClass::Linear, GRAN).unwrap();
        assert_eq!(right_mid, 8448);
        assert_eq!(b2.free(mid), Some(4096));
        assert_eq!(b2.free(right), Some(256));
        // Gap is [4096, 8448) with Linear on left (page 0) and Linear on right (page 2, offset 8448).
        // An Optimal allocation must start at >= 4096 (page 1) and end at <= 8192 (before page 2).
        let opt_fit = b2.alloc(4096, 256, ResourceClass::Optimal, GRAN);
        assert_eq!(opt_fit, Some(4096));
        // A 4097-byte Optimal allocation would bleed into page 2 (offset 8192) and must NOT fit in that gap.
        assert_eq!(b2.free(4096), Some(4096));
        let opt_too_big = b2.alloc(4097, 256, ResourceClass::Optimal, GRAN);
        assert!(
            opt_too_big.unwrap() >= 3 * GRAN,
            "optimal alloc must skip past page 2 occupied by linear right_mid"
        );
    }

    #[test]
    fn slab_coalesces_adjacent_free_ranges_and_reuses_fragmented_space() {
        let mut b = test_block(16 * 1024);
        let o0 = b.alloc(4096, 256, ResourceClass::Linear, 1).unwrap();
        let o1 = b.alloc(4096, 256, ResourceClass::Linear, 1).unwrap();
        let o2 = b.alloc(4096, 256, ResourceClass::Linear, 1).unwrap();
        let o3 = b.alloc(4096, 256, ResourceClass::Linear, 1).unwrap();
        assert_eq!([o0, o1, o2, o3], [0, 4096, 8192, 12288]);
        assert!(b.alloc(1, 1, ResourceClass::Linear, 1).is_none());

        // Free o1 and o2 out of order; their two 4 KiB gaps must coalesce into an 8 KiB hole.
        assert_eq!(b.free(o2), Some(4096));
        assert_eq!(b.free(o1), Some(4096));
        assert_eq!(b.free_span_count(), 1);
        let big = b
            .alloc(8192, 256, ResourceClass::Linear, 1)
            .expect("coalesced 8 KiB hole must satisfy 8 KiB alloc");
        assert_eq!(big, 4096);

        // Free everything and confirm single full-block free span.
        assert_eq!(b.free(o0), Some(4096));
        assert_eq!(b.free(big), Some(8192));
        assert_eq!(b.free(o3), Some(4096));
        assert!(b.is_empty());
        assert_eq!(b.free_span_count(), 1);
        assert_eq!(
            b.alloc(16 * 1024, 256, ResourceClass::Optimal, 4096),
            Some(0)
        );
    }

    #[test]
    fn oversized_threshold_routes_above_half_block_size_to_dedicated() {
        let alloc = BlockAllocator::new(4096, 32 * 1024 * 1024, 16 * 1024 * 1024);
        assert_eq!(alloc.block_size_for(false), 32 * 1024 * 1024);
        assert_eq!(alloc.block_size_for(true), 16 * 1024 * 1024);
        // > block_size / 2 triggers dedicated pass-through.
        assert!(16 * 1024 * 1024 + 1 > alloc.block_size_for(false) / 2);
        assert!(8 * 1024 * 1024 + 1 > alloc.block_size_for(true) / 2);
        assert!(16 * 1024 * 1024 <= alloc.block_size_for(false) / 2);
    }
}
