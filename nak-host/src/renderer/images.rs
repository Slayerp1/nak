use std::collections::HashMap;
use std::ops::Range;
use std::{iter, mem, slice};

use ash::{Device, Instance, vk};
use nak_abi::MAX_FRAME_ARENA_SIZE;

use super::offscreen::choose_image_memory_type;
use super::vulkan_setup::{
    MappedBuffer, create_image_view, create_staging_buffer, fail_in, find_memory_type,
};
use super::{FRAMES_IN_FLIGHT, RendererError};
use crate::shell::MAX_VIEWS;

pub const NEW_IMAGES_PER_FRAME: u32 = 256;
const FIRST_STAGING_SLOT_BYTES: usize = 1024 * 1024;
const MAX_STAGING_SLOT_BYTES: usize = MAX_VIEWS * MAX_FRAME_ARENA_SIZE as usize;
const MAX_IMAGE_SLOTS: u32 = 16_384;
const FIRST_BLOCK_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BLOCK_BYTES: u64 = 64 * 1024 * 1024;
const DEDICATED_BYTES: u64 = 16 * 1024 * 1024;
const IMAGE_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const IMAGE_BINDING: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub view_serial: u64,
    pub offset: u32,
    pub width: u16,
    pub height: u16,
}

/// Holds no GPU object, so the Shell and its tests place pictures with no device.
#[rustfmt::skip]
pub struct ImageTable {
    entries               : Vec<Option<TableEntry>>,
    slots                 : HashMap<ImageKey, u32>,
    free_slots            : Vec<u32>,
    views                 : HashMap<u64, ViewSlots>,
    uploads               : Vec<Upload>,
    staged_bytes          : usize,
    wanted_bytes          : usize,
    has_deferred_pictures : bool,
    retiring              : Vec<u32>,
    frame                 : u64,
    slot_capacity         : u32,
    max_side              : u16,
}

impl ImageTable {
    pub fn new(slot_capacity: u32, max_side: u32) -> Self {
        Self {
            entries: Vec::new(),
            slots: HashMap::new(),
            free_slots: Vec::new(),
            views: HashMap::new(),
            uploads: Vec::new(),
            staged_bytes: 0,
            wanted_bytes: 0,
            has_deferred_pictures: false,
            retiring: Vec::new(),
            frame: 1,
            slot_capacity,
            max_side: max_side.min(u16::MAX.into()) as u16,
        }
    }

    pub fn staged_bytes(&self) -> usize {
        self.staged_bytes
    }

    pub fn has_deferred_pictures(&self) -> bool {
        self.has_deferred_pictures
    }

    /// The staging slot that holds the bytes the last frame wanted, when a slot of `slot_bytes` holds fewer.
    pub fn calculate_staging_growth(&self, slot_bytes: usize) -> Option<usize> {
        let wanted = self.wanted_bytes;
        (wanted > slot_bytes && slot_bytes < MAX_STAGING_SLOT_BYTES)
            .then(|| wanted.next_power_of_two().min(MAX_STAGING_SLOT_BYTES))
    }

    /// The uploads of a frame that never reached its submit go back, so their images upload again.
    pub fn start_frame(&mut self, frame: u64) {
        debug_assert!(frame > 0);
        for upload in self.uploads.drain(..) {
            if let Some(entry) = &mut self.entries[upload.slot as usize] {
                entry.content = upload.previous;
            }
        }
        for view in self.views.values_mut() {
            view.created = 0;
        }
        self.staged_bytes = 0;
        self.wanted_bytes = 0;
        self.has_deferred_pictures = false;
        self.frame = frame;
    }

    /// Past the room of `staging` an image keeps the last content it got, and a key with no content yet gets `None`. A
    /// picture left for a later frame asks for that frame through `has_deferred_pictures`.
    pub fn place(
        &mut self,
        staging: &mut [u8],
        key: ImageKey,
        content: u64,
        pixels: &[u8],
    ) -> Option<u32> {
        let staged = self.staged_bytes..self.staged_bytes + pixels.len();
        let has_room = staged.end <= staging.len();
        let slot = match self.slots.get(&key) {
            Some(&slot) => slot,
            None if key.width.max(key.height) > self.max_side
                || pixels.len() > MAX_STAGING_SLOT_BYTES =>
            {
                return None;
            }
            None => self.create_slot(key)?,
        };
        let entry = self.entries[slot as usize]
            .as_mut()
            .expect("a slot of a key holds its entry");
        let was_placed = entry.last_draw == self.frame;
        entry.last_draw = self.frame;
        if entry.content == Some(content) {
            return Some(slot);
        }
        // The budget counts the first upload of an image, the one that makes create_images create its VkImage
        if entry.content.is_none() {
            let view = self
                .views
                .get_mut(&key.view_serial)
                .expect("a held slot counts in its View");
            if view.created >= NEW_IMAGES_PER_FRAME {
                self.has_deferred_pictures = true;
                return None;
            }
            if has_room || !was_placed {
                view.created += 1;
            }
        }
        if !has_room {
            self.has_deferred_pictures = true;
            if !was_placed {
                self.wanted_bytes += pixels.len();
            }
            return entry.content.map(|_| slot);
        }
        staging[staged.clone()].copy_from_slice(pixels);
        self.uploads.push(Upload {
            slot,
            staging_offset: staged.start,
            previous: entry.content.replace(content),
        });
        self.staged_bytes = staged.end;
        self.wanted_bytes += pixels.len();
        Some(slot)
    }

    /// Ends the frame at its submit. Every image the frame left unplaced starts to retire, and goes once the GPU has
    /// passed its last draw.
    pub fn finish_frame(&mut self) {
        self.uploads.clear();
        let Self {
            entries,
            slots,
            retiring,
            frame,
            ..
        } = self;
        slots.retain(|_, &mut slot| {
            let entry = entries[slot as usize]
                .as_ref()
                .expect("a slot of a key holds its entry");
            let is_placed = entry.last_draw == *frame;
            if !is_placed {
                retiring.push(slot);
            }
            is_placed
        });
    }

    fn create_slot(&mut self, key: ImageKey) -> Option<u32> {
        let view = self
            .views
            .get(&key.view_serial)
            .copied()
            .unwrap_or_default();
        let has_free_slot =
            !self.free_slots.is_empty() || (self.entries.len() as u32) < self.slot_capacity;
        if view.held >= self.slot_capacity.div_ceil(MAX_VIEWS as u32) || !has_free_slot {
            return None;
        }
        if view.created >= NEW_IMAGES_PER_FRAME {
            self.has_deferred_pictures = true;
            return None;
        }
        let slot = self.free_slots.pop().unwrap_or_else(|| {
            self.entries.push(None);
            self.entries.len() as u32 - 1
        });
        self.views.entry(key.view_serial).or_default().held += 1;
        self.entries[slot as usize] = Some(TableEntry {
            key,
            content: None,
            last_draw: 0,
        });
        self.slots.insert(key, slot);
        Some(slot)
    }

    fn free_retired(&mut self, completed: u64, mut free: impl FnMut(u32)) {
        let Self {
            entries,
            free_slots,
            views,
            retiring,
            ..
        } = self;
        retiring.retain(|&slot| {
            let Some(freed) = entries[slot as usize].take_if(|entry| entry.last_draw <= completed)
            else {
                return true;
            };
            let view_serial = freed.key.view_serial;
            let view = views
                .get_mut(&view_serial)
                .expect("a held slot counts in its View");
            view.held -= 1;
            if view.held == 0 {
                views.remove(&view_serial);
            }
            free_slots.push(slot);
            free(slot);
            false
        });
    }
}

#[rustfmt::skip]
pub(super) struct ImageStore {
    pub(super) table      : ImageTable,
    pub(super) set_layout : vk::DescriptorSetLayout,
    pub(super) set        : vk::DescriptorSet,
    pub(super) staging    : MappedBuffer,
    pool                  : vk::DescriptorPool,
    samplers              : [vk::Sampler; 2],
    memory_properties     : vk::PhysicalDeviceMemoryProperties,
    blocks                : Vec<MemoryBlock>,
    images                : Vec<Option<GpuImage>>,
    barriers              : Vec<vk::ImageMemoryBarrier2<'static>>,
}

impl ImageStore {
    pub(super) fn create(
        instance: &Instance,
        physical_device: vk::PhysicalDevice,
        device: &Device,
    ) -> Result<Self, RendererError> {
        let mut vulkan_12 = vk::PhysicalDeviceVulkan12Properties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut vulkan_12);
        unsafe { instance.get_physical_device_properties2(physical_device, &mut properties) };
        let max_side = properties.properties.limits.max_image_dimension2_d;
        // AMD reports u32::MAX for both limits, which stay u32 up to the layout
        let slot_capacity = MAX_IMAGE_SLOTS
            .min(vulkan_12.max_per_stage_descriptor_update_after_bind_sampled_images)
            .min(vulkan_12.max_descriptor_set_update_after_bind_sampled_images);
        let memory_properties =
            unsafe { instance.get_physical_device_memory_properties(physical_device) };
        let samplers = [
            create_sampler(device, vk::Filter::LINEAR, vk::SamplerMipmapMode::LINEAR)?,
            create_sampler(device, vk::Filter::NEAREST, vk::SamplerMipmapMode::NEAREST)?,
        ];
        let bindings = [
            build_sampler_binding(0, &samplers[..1]),
            build_sampler_binding(1, &samplers[1..]),
            vk::DescriptorSetLayoutBinding::default()
                .binding(IMAGE_BINDING)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(slot_capacity)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let binding_flags = [
            vk::DescriptorBindingFlags::empty(),
            vk::DescriptorBindingFlags::empty(),
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND,
        ];
        let mut flags_info =
            vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&binding_flags);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
            .bindings(&bindings)
            .push_next(&mut flags_info);
        let set_layout = unsafe { device.create_descriptor_set_layout(&layout_info, None) }
            .map_err(fail_in("vkCreateDescriptorSetLayout"))?;
        let pool_sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLER,
                descriptor_count: samplers.len() as u32,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLED_IMAGE,
                descriptor_count: slot_capacity,
            },
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
            .max_sets(1)
            .pool_sizes(&pool_sizes);
        let pool = unsafe { device.create_descriptor_pool(&pool_info, None) }
            .map_err(fail_in("vkCreateDescriptorPool"))?;
        let allocate_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(slice::from_ref(&set_layout));
        let set = unsafe { device.allocate_descriptor_sets(&allocate_info) }
            .map_err(fail_in("vkAllocateDescriptorSets"))?[0];
        let staging = create_staging_buffer(
            device,
            &memory_properties,
            FRAMES_IN_FLIGHT * FIRST_STAGING_SLOT_BYTES,
        )?;
        Ok(Self {
            table: ImageTable::new(slot_capacity, max_side),
            set_layout,
            set,
            staging,
            pool,
            samplers,
            memory_properties,
            blocks: Vec::new(),
            images: Vec::new(),
            barriers: Vec::new(),
        })
    }

    pub(super) fn create_images(&mut self, device: &Device) -> Result<(), RendererError> {
        for index in 0..self.table.uploads.len() {
            let slot = self.table.uploads[index].slot as usize;
            if self.images.get(slot).is_some_and(Option::is_some) {
                continue;
            }
            let key = self.table.entries[slot]
                .as_ref()
                .expect("an upload names a slot with an entry")
                .key;
            let image = self.create_image(device, key.width.into(), key.height.into())?;
            let image_info = [vk::DescriptorImageInfo::default()
                .image_view(image.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(self.set)
                .dst_binding(IMAGE_BINDING)
                .dst_array_element(slot as u32)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(&image_info);
            // @SAFETY The slot is fresh or was freed after the GPU passed its last draw, so no pending command buffer reads
            // this element, which UPDATE_UNUSED_WHILE_PENDING allows to change
            unsafe { device.update_descriptor_sets(&[write], &[]) };
            if self.images.len() <= slot {
                self.images.resize_with(slot + 1, || None);
            }
            self.images[slot] = Some(image);
        }
        Ok(())
    }

    pub(super) fn record_uploads(
        &mut self,
        device: &Device,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
    ) {
        let Self {
            table,
            staging,
            images,
            barriers,
            ..
        } = self;
        if table.uploads.is_empty() {
            return;
        }
        let slot_bytes = staging.size / FRAMES_IN_FLIGHT;
        let find_image = |upload: &Upload| {
            images[upload.slot as usize]
                .as_ref()
                .expect("create_images made the image of every upload")
                .image
        };
        barriers.clear();
        barriers.extend(table.uploads.iter().map(|upload| {
            build_image_barrier(find_image(upload))
                .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
                .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        }));
        // @SAFETY The caller records into a command buffer in the recording state, and every image of an upload exists
        unsafe {
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(barriers),
            );
            for upload in &table.uploads {
                let key = table.entries[upload.slot as usize]
                    .as_ref()
                    .expect("an upload names a slot with an entry")
                    .key;
                let region = vk::BufferImageCopy::default()
                    .buffer_offset((frame_slot * slot_bytes + upload.staging_offset) as u64)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: key.width.into(),
                        height: key.height.into(),
                        depth: 1,
                    });
                device.cmd_copy_buffer_to_image(
                    command_buffer,
                    staging.buffer,
                    find_image(upload),
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            }
            for barrier in barriers.iter_mut() {
                barrier.src_stage_mask = vk::PipelineStageFlags2::COPY;
                barrier.src_access_mask = vk::AccessFlags2::TRANSFER_WRITE;
                barrier.dst_stage_mask = vk::PipelineStageFlags2::FRAGMENT_SHADER;
                barrier.dst_access_mask = vk::AccessFlags2::SHADER_SAMPLED_READ;
                barrier.old_layout = vk::ImageLayout::TRANSFER_DST_OPTIMAL;
                barrier.new_layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
            }
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(barriers),
            );
        }
    }

    pub(super) fn calculate_staging_growth(&self) -> Option<usize> {
        let slot_bytes = self.staging.size / FRAMES_IN_FLIGHT;
        self.table.calculate_staging_growth(slot_bytes)
    }

    /// The caller has waited until the GPU passed the last submit, which may read any slot of the old buffer.
    pub(super) unsafe fn grow_staging(
        &mut self,
        device: &Device,
        slot_bytes: usize,
    ) -> Result<(), RendererError> {
        let staging = create_staging_buffer(
            device,
            &self.memory_properties,
            FRAMES_IN_FLIGHT * slot_bytes,
        )?;
        unsafe { mem::replace(&mut self.staging, staging).destroy(device) };
        Ok(())
    }

    pub(super) fn destroy_retired(&mut self, device: &Device, completed: u64) {
        let Self {
            table,
            images,
            blocks,
            ..
        } = self;
        table.free_retired(completed, |slot| {
            if let Some(image) = images.get_mut(slot as usize).and_then(Option::take) {
                // @SAFETY The GPU passed the last draw of the image, so no submitted work reads it
                unsafe { image.destroy(device, blocks) };
            }
        });
    }

    pub(super) unsafe fn destroy(&mut self, device: &Device) {
        unsafe {
            for image in self.images.drain(..).flatten() {
                image.destroy(device, &mut self.blocks);
            }
            for block in self.blocks.drain(..) {
                device.free_memory(block.memory, None);
            }
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
            for sampler in self.samplers {
                device.destroy_sampler(sampler, None);
            }
            self.staging.destroy(device);
        }
    }

    #[cfg(test)]
    pub(super) fn count_gpu_images(&self) -> usize {
        self.images.iter().flatten().count()
    }

    fn create_image(
        &mut self,
        device: &Device,
        width: u32,
        height: u32,
    ) -> Result<GpuImage, RendererError> {
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(IMAGE_FORMAT)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image =
            unsafe { device.create_image(&image_info, None) }.map_err(fail_in("vkCreateImage"))?;
        let memory = self
            .allocate_image_memory(device, image)
            .inspect_err(|_| unsafe { device.destroy_image(image, None) })?;
        let view = unsafe { device.bind_image_memory(image, memory.memory, memory.range.start) }
            .map_err(fail_in("vkBindImageMemory"))
            .and_then(|()| create_image_view(device, image, IMAGE_FORMAT));
        match view {
            Ok(view) => Ok(GpuImage {
                image,
                view,
                memory,
            }),
            Err(error) => {
                unsafe {
                    device.destroy_image(image, None);
                    memory.free(device, &mut self.blocks);
                }
                Err(error)
            }
        }
    }

    // An image of DEDICATED_BYTES or more gets memory for itself, so its retirement hands the memory back to the driver
    fn allocate_image_memory(
        &mut self,
        device: &Device,
        image: vk::Image,
    ) -> Result<ImageMemory, RendererError> {
        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let memory_type = find_memory_type(
            &self.memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::HOST_VISIBLE,
        )
        .unwrap_or_else(|| {
            choose_image_memory_type(&self.memory_properties, requirements.memory_type_bits)
        });
        if requirements.size >= DEDICATED_BYTES {
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type)
                .push_next(&mut dedicated);
            let memory = unsafe { device.allocate_memory(&info, None) }
                .map_err(fail_in("vkAllocateMemory"))?;
            return Ok(ImageMemory {
                memory,
                range: 0..requirements.size,
            });
        }
        let found = self.blocks.iter_mut().find_map(|block| {
            let range = (block.memory_type == memory_type)
                .then(|| allocate_range(&mut block.free, requirements.size, requirements.alignment))
                .flatten()?;
            Some(ImageMemory {
                memory: block.memory,
                range,
            })
        });
        if let Some(found) = found {
            return Ok(found);
        }
        let all_blocks_bytes = self.blocks.iter().map(|block| block.size).sum();
        let size = FIRST_BLOCK_BYTES
            .max(all_blocks_bytes)
            .max(requirements.size.next_power_of_two())
            .min(MAX_BLOCK_BYTES);
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(size)
            .memory_type_index(memory_type);
        let memory =
            unsafe { device.allocate_memory(&info, None) }.map_err(fail_in("vkAllocateMemory"))?;
        let mut free = iter::once(0..size).collect();
        let range = allocate_range(&mut free, requirements.size, requirements.alignment)
            .expect("an image under DEDICATED_BYTES fits an empty block");
        self.blocks.push(MemoryBlock {
            memory,
            memory_type,
            size,
            free,
        });
        Ok(ImageMemory { memory, range })
    }
}

pub(super) fn open_staging_slot(staging: &mut MappedBuffer, frame_slot: usize) -> &mut [u8] {
    let slot_bytes = staging.size / FRAMES_IN_FLIGHT;
    // @SAFETY The staging buffer is mapped coherent memory of FRAMES_IN_FLIGHT slots. The copies of the frame that last
    // read this slot finished before the caller opened it. No other code writes the mapping while the slice lives
    unsafe {
        slice::from_raw_parts_mut(
            staging.mapped.as_ptr().add(frame_slot * slot_bytes),
            slot_bytes,
        )
    }
}

struct TableEntry {
    key: ImageKey,
    content: Option<u64>,
    last_draw: u64,
}

#[derive(Clone, Copy, Default)]
struct ViewSlots {
    held: u32,
    created: u32,
}

struct Upload {
    slot: u32,
    staging_offset: usize,
    previous: Option<u64>,
}

struct MemoryBlock {
    memory: vk::DeviceMemory,
    memory_type: u32,
    size: u64,
    free: Vec<Range<u64>>,
}

struct GpuImage {
    image: vk::Image,
    view: vk::ImageView,
    memory: ImageMemory,
}

impl GpuImage {
    unsafe fn destroy(self, device: &Device, blocks: &mut [MemoryBlock]) {
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            self.memory.free(device, blocks);
        }
    }
}

struct ImageMemory {
    memory: vk::DeviceMemory,
    range: Range<u64>,
}

impl ImageMemory {
    // Memory that no block holds is the dedicated memory of one image
    unsafe fn free(self, device: &Device, blocks: &mut [MemoryBlock]) {
        match blocks.iter_mut().find(|block| block.memory == self.memory) {
            Some(block) => free_range(&mut block.free, self.range),
            None => unsafe { device.free_memory(self.memory, None) },
        }
    }
}

fn create_sampler(
    device: &Device,
    filter: vk::Filter,
    mipmap_mode: vk::SamplerMipmapMode,
) -> Result<vk::Sampler, RendererError> {
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(mipmap_mode)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .max_lod(vk::LOD_CLAMP_NONE);
    unsafe { device.create_sampler(&info, None) }.map_err(fail_in("vkCreateSampler"))
}

fn build_sampler_binding(
    binding: u32,
    sampler: &[vk::Sampler],
) -> vk::DescriptorSetLayoutBinding<'_> {
    vk::DescriptorSetLayoutBinding::default()
        .binding(binding)
        .descriptor_type(vk::DescriptorType::SAMPLER)
        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        .immutable_samplers(sampler)
}

fn build_image_barrier(image: vk::Image) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        )
}

// The free ranges of a block stay sorted by their start and apart from each other, and the first that holds `size` at
// `alignment` gives its start, while the bytes skipped for the alignment stay free
fn allocate_range(free: &mut Vec<Range<u64>>, size: u64, alignment: u64) -> Option<Range<u64>> {
    let (index, start) = free.iter().enumerate().find_map(|(index, range)| {
        let start = range.start.next_multiple_of(alignment);
        (start + size <= range.end).then_some((index, start))
    })?;
    let taken = start..start + size;
    let range = free[index].clone();
    let kept = [range.start..taken.start, taken.end..range.end];
    free.splice(
        index..=index,
        kept.into_iter().filter(|kept| !kept.is_empty()),
    );
    Some(taken)
}

fn free_range(free: &mut Vec<Range<u64>>, range: Range<u64>) {
    let index = free.partition_point(|free| free.end <= range.start);
    let joins_next = free.get(index).is_some_and(|next| next.start == range.end);
    let joins_previous = index > 0 && free[index - 1].end == range.start;
    match (joins_previous, joins_next) {
        (true, true) => {
            free[index - 1].end = free[index].end;
            free.remove(index);
        }
        (true, false) => free[index - 1].end = range.end,
        (false, true) => free[index].start = range.start,
        (false, false) => free.insert(index, range),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: ImageKey = ImageKey {
        view_serial: 1,
        offset: 64,
        width: 2,
        height: 1,
    };

    // Catches an alignment taken from the start of the block, which overlaps two images, and the padding of an alignment
    // lost for later allocations, on the image alignments the RTX 3070 and the Radeon integrated GPU report
    #[test]
    fn a_range_starts_at_its_alignment_and_leaves_the_padding_free() {
        for alignment in [256, 1024, 4096, 65536] {
            let mut free = build_free_list(FIRST_BLOCK_BYTES);
            let first = allocate_range(&mut free, 100, alignment).unwrap();
            let second = allocate_range(&mut free, 100, alignment).unwrap();
            assert_eq!([first.start, second.start], [0, alignment]);
            assert_eq!(free, [100..alignment, alignment + 100..FIRST_BLOCK_BYTES]);
            assert_eq!(allocate_range(&mut free, 100, 4), Some(100..200));
        }
    }

    // Catches a full block that still hands out a range, which lays a second image over the first, so the store takes a
    // new block, and a search that skips a hole of the right size at the front
    #[test]
    fn a_full_block_gives_no_range_and_a_freed_hole_takes_the_next_image() {
        let mut free = build_free_list(FIRST_BLOCK_BYTES);
        let halves =
            [0, 1].map(|_| allocate_range(&mut free, FIRST_BLOCK_BYTES / 2, 1024).unwrap());
        assert!(free.is_empty());
        assert_eq!(allocate_range(&mut free, 1024, 1024), None);
        free_range(&mut free, halves[0].clone());
        assert_eq!(allocate_range(&mut free, 1024, 1024), Some(0..1024));
    }

    // Catches a freed range kept apart from its free neighbours, which splits a block into holes too small for an image
    // the block has room for
    #[test]
    fn freed_neighbours_merge_into_one_range() {
        let mut free = build_free_list(FIRST_BLOCK_BYTES);
        let ranges = [0, 1, 2].map(|_| allocate_range(&mut free, 4096, 4096).unwrap());
        free_range(&mut free, ranges[0].clone());
        free_range(&mut free, ranges[2].clone());
        assert_eq!(free, [0..4096, 8192..FIRST_BLOCK_BYTES]);
        free_range(&mut free, ranges[1].clone());
        assert_eq!(free, build_free_list(FIRST_BLOCK_BYTES));
    }

    // Catches an image whose slot frees before the GPU passed its last draw, which lets a new image take a descriptor a
    // frame in flight still samples, and an image that stays once no frame places it
    #[test]
    fn an_image_left_unplaced_frees_its_slot_once_the_timeline_passes_its_last_draw() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let mut staging = vec![0; 64];
        let wide = ImageKey { width: 4, ..KEY };
        table.start_frame(1);
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table.finish_frame();
        table.start_frame(2);
        let new_slot = table.place(&mut staging, wide, 2, &[2; 16]).unwrap();
        table.finish_frame();
        assert_ne!(new_slot, slot);
        assert_eq!(table.retiring, [slot]);
        let mut freed = Vec::new();
        table.free_retired(0, |slot| freed.push(slot));
        assert!(freed.is_empty());
        table.free_retired(1, |slot| freed.push(slot));
        assert_eq!(freed, [slot]);
        assert_eq!(table.free_slots, [slot]);
    }

    // Catches a full staging slot that drops a picture with an image or draws a new one with no content, and a deferred
    // upload that asks for no next frame or waits for the next guest render
    #[test]
    fn past_a_full_staging_slot_a_picture_keeps_its_content_and_uploads_in_the_next_frame() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let mut staging = vec![0; 16];
        let square = ImageKey {
            offset: 128,
            width: 2,
            height: 2,
            ..KEY
        };
        let other = ImageKey { offset: 256, ..KEY };
        table.start_frame(1);
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table.finish_frame();
        table.start_frame(2);
        let square_slot = table.place(&mut staging, square, 1, &[2; 16]);
        assert!(square_slot.is_some());
        assert_eq!(table.place(&mut staging, KEY, 2, &[3; 8]), Some(slot));
        assert!(table.has_deferred_pictures());
        assert_eq!(table.place(&mut staging, other, 1, &[4; 8]), None);
        assert_eq!([table.staged_bytes, table.wanted_bytes], [16, 32]);
        table.finish_frame();
        table.start_frame(3);
        assert_eq!(table.place(&mut staging, square, 1, &[2; 16]), square_slot);
        assert_eq!(table.place(&mut staging, KEY, 2, &[3; 8]), Some(slot));
        assert_eq!(table.staged_bytes(), 8);
        assert!(!table.has_deferred_pictures());
        assert_eq!(staging[..8], [3; 8]);
    }

    // Catches a picture past the room of the slot that leaves its bytes out of the wanted bytes, which keeps the staging
    // buffer at a size that never holds it, and a slot as large as the wanted bytes that still defers the picture
    #[test]
    fn a_picture_past_the_slot_counts_in_the_wanted_bytes_and_stages_once_the_slot_holds_them() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let square = ImageKey { height: 2, ..KEY };
        let mut staging = vec![0; 12];
        table.start_frame(1);
        assert_eq!(table.place(&mut staging, square, 1, &[1; 16]), None);
        assert!(table.has_deferred_pictures());
        assert_eq!(table.wanted_bytes, 16);
        table.finish_frame();
        let mut grown = vec![0; table.wanted_bytes];
        table.start_frame(2);
        assert!(table.place(&mut grown, square, 1, &[1; 16]).is_some());
        assert_eq!([table.staged_bytes, table.wanted_bytes], [16, 16]);
        assert!(!table.has_deferred_pictures());
    }

    // Catches a slot that grows to the bytes wanted with no power of two, which makes the next larger frame grow it again,
    // a slot past the cap of four panes at the Pass 0 limit, and a slot at the cap that keeps growing on every frame
    #[test]
    fn the_staging_slot_grows_to_the_next_power_of_two_of_the_wanted_bytes_up_to_its_cap() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        table.wanted_bytes = 1_313_280;
        assert_eq!(
            table.calculate_staging_growth(FIRST_STAGING_SLOT_BYTES),
            Some(2 * 1024 * 1024)
        );
        assert_eq!(table.calculate_staging_growth(2 * 1024 * 1024), None);
        table.wanted_bytes = MAX_STAGING_SLOT_BYTES + 1;
        assert_eq!(
            table.calculate_staging_growth(FIRST_STAGING_SLOT_BYTES),
            Some(MAX_STAGING_SLOT_BYTES)
        );
        assert_eq!(table.calculate_staging_growth(MAX_STAGING_SLOT_BYTES), None);
    }

    // Catches a frame that never reached its submit and keeps the content of its uploads, which leaves their images empty,
    // and a key past the largest image, past the largest staging slot or past the last slot that gets a slot or asks for a
    // frame
    #[test]
    fn an_unsubmitted_frame_stages_again_and_a_key_no_frame_can_place_gets_no_slot() {
        let mut table = ImageTable::new(1, 2);
        let mut staging = vec![0; 12];
        let wide = ImageKey { width: 3, ..KEY };
        let square = ImageKey { height: 2, ..KEY };
        let oversized = vec![0; MAX_STAGING_SLOT_BYTES + 4];
        let other_view = ImageKey {
            view_serial: 2,
            ..KEY
        };
        table.start_frame(1);
        assert_eq!(table.place(&mut staging, wide, 1, &[1; 12]), None);
        assert_eq!(table.place(&mut staging, square, 1, &oversized), None);
        assert!(!table.has_deferred_pictures());
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table.start_frame(1);
        assert_eq!(table.place(&mut staging, KEY, 1, &[1; 8]), Some(slot));
        assert_eq!(table.staged_bytes(), 8);
        assert_eq!(table.place(&mut staging, other_view, 1, &[2; 8]), None);
        assert!(!table.has_deferred_pictures());
    }

    // Catches a View that takes the slots of the other panes, a share that leaves out an image still retiring, which lets
    // the View hold more slots than its share, and a share that stays spent once an image of the View was freed
    #[test]
    fn a_view_at_its_share_gets_no_slot_while_another_view_does_until_one_of_its_images_frees() {
        let mut table = ImageTable::new(8, 4096);
        let mut staging = vec![0; 64];
        let [first, second, third] = [64, 128, 192].map(|offset| ImageKey { offset, ..KEY });
        let other_view = ImageKey {
            view_serial: 2,
            ..KEY
        };
        let mut place = |table: &mut ImageTable, key| table.place(&mut staging, key, 1, &[1; 8]);
        table.start_frame(1);
        assert!(place(&mut table, first).is_some());
        assert!(place(&mut table, second).is_some());
        assert_eq!(place(&mut table, third), None);
        assert!(place(&mut table, other_view).is_some());
        assert!(!table.has_deferred_pictures());
        table.finish_frame();
        table.start_frame(2);
        assert!(place(&mut table, second).is_some());
        table.finish_frame();
        table.free_retired(0, |_| {});
        table.start_frame(3);
        assert!(place(&mut table, second).is_some());
        assert_eq!(place(&mut table, third), None);
        table.finish_frame();
        table.free_retired(1, |_| {});
        table.start_frame(4);
        assert!(place(&mut table, third).is_some());
    }

    // Catches a View that creates more than NEW_IMAGES_PER_FRAME images in one frame, a picture left for the next frame
    // that asks for no frame, and a budget still spent in the next frame
    #[test]
    fn past_the_creation_budget_new_pictures_ask_for_the_next_frame_and_get_their_slots_there() {
        let count = NEW_IMAGES_PER_FRAME + 4;
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let mut staging = vec![0; count as usize * 4];
        let keys: Vec<_> = (0..count)
            .map(|index| ImageKey {
                offset: index * 4,
                width: 1,
                height: 1,
                ..KEY
            })
            .collect();
        let mut place_all = |table: &mut ImageTable| {
            keys.iter()
                .filter(|&&key| table.place(&mut staging, key, 1, &[1; 4]).is_some())
                .count()
        };
        table.start_frame(1);
        assert_eq!(place_all(&mut table), NEW_IMAGES_PER_FRAME as usize);
        assert!(table.has_deferred_pictures());
        table.finish_frame();
        table.start_frame(2);
        assert_eq!(place_all(&mut table), count as usize);
        assert!(!table.has_deferred_pictures());
        assert_eq!(table.staged_bytes(), 4 * 4);
    }

    // Catches a picture placed again in its frame that adds its bytes to the wanted bytes each time, which grows the staging
    // slot of a sprite drawn many times up to its cap, for a new key and for a known key with new content
    #[test]
    fn a_picture_placed_three_times_with_no_room_wants_its_bytes_once() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let mut staging = vec![0; 8];
        let square = ImageKey { height: 2, ..KEY };
        let other = ImageKey { offset: 256, ..KEY };
        table.start_frame(1);
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        for _ in 0..3 {
            assert_eq!(table.place(&mut staging, square, 1, &[2; 16]), None);
        }
        assert_eq!(table.wanted_bytes, 8 + 16);
        table.finish_frame();
        table.start_frame(2);
        assert!(table.place(&mut staging, other, 1, &[3; 8]).is_some());
        for _ in 0..3 {
            assert_eq!(table.place(&mut staging, KEY, 2, &[4; 8]), Some(slot));
        }
        assert_eq!(table.wanted_bytes, 8 + 8);
    }

    // Catches a new picture past the creation budget that adds its bytes to the wanted bytes, which grows the staging slot
    // for pictures the next frame cannot create, and a picture with an entry that the slot of the wanted bytes leaves out
    #[test]
    fn the_wanted_bytes_hold_the_pictures_of_the_creation_budget_and_the_next_frame_stages_them_all()
     {
        let budget = NEW_IMAGES_PER_FRAME as usize;
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let keys: Vec<_> = (0..NEW_IMAGES_PER_FRAME + 10)
            .map(|index| ImageKey {
                offset: index * 4,
                width: 1,
                height: 1,
                ..KEY
            })
            .collect();
        let place_all = |table: &mut ImageTable, staging: &mut [u8]| -> Vec<_> {
            keys.iter()
                .map(|&key| table.place(staging, key, 1, &[1; 4]))
                .collect()
        };
        let mut staging = vec![0; 2 * 4];
        table.start_frame(1);
        place_all(&mut table, &mut staging);
        assert_eq!(table.wanted_bytes, budget * 4);
        table.finish_frame();
        let mut staging = vec![0; table.wanted_bytes];
        table.start_frame(2);
        let placed = place_all(&mut table, &mut staging);
        assert!(placed[..budget].iter().all(Option::is_some));
    }

    // Catches an image whose first upload waits for a frame with room and leaves the creation budget out, which lets one View
    // create the waiting images and NEW_IMAGES_PER_FRAME new ones in the same frame
    #[test]
    fn waiting_images_and_new_keys_share_the_creation_budget_of_the_frame_of_their_first_upload() {
        let budget = NEW_IMAGES_PER_FRAME as usize;
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096);
        let keys: Vec<_> = (0..2 * NEW_IMAGES_PER_FRAME)
            .map(|index| ImageKey {
                offset: index * 4,
                width: 1,
                height: 1,
                ..KEY
            })
            .collect();
        let new_keys_first: Vec<_> = keys.iter().rev().copied().collect();
        let place_keys =
            |table: &mut ImageTable, staging: &mut [u8], keys: &[ImageKey]| -> Vec<_> {
                keys.iter()
                    .map(|&key| table.place(staging, key, 1, &[1; 4]))
                    .collect()
            };
        table.start_frame(1);
        assert!(
            place_keys(&mut table, &mut [], &keys)
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(
            [table.slots.len(), table.wanted_bytes],
            [budget, budget * 4]
        );
        table.finish_frame();
        let mut staging = vec![0; 2 * budget * 4];
        table.start_frame(2);
        let placed = place_keys(&mut table, &mut staging, &new_keys_first);
        assert_eq!(
            [table.uploads.len(), table.wanted_bytes],
            [budget, budget * 4]
        );
        assert!(placed[..budget].iter().all(Option::is_some));
        assert!(placed[budget..].iter().all(Option::is_none));
        assert!(table.has_deferred_pictures());
        table.finish_frame();
        table.start_frame(3);
        let placed = place_keys(&mut table, &mut staging, &keys);
        assert_eq!(table.uploads.len(), budget);
        assert!(placed.iter().all(Option::is_some));
        assert!(!table.has_deferred_pictures());
    }

    fn build_free_list(size: u64) -> Vec<Range<u64>> {
        iter::once(0..size).collect()
    }
}
