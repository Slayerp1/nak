use std::slice;
use std::time::Instant;

use ash::{Device, vk};

use super::vulkan_setup::{create_image_view, create_mapped_buffer, fail_in, find_memory_type};
use super::{FrameSlot, RendererError, VulkanBase};

impl VulkanBase {
    pub(crate) fn render_offscreen(
        &mut self,
        slot: usize,
        extent: vk::Extent2D,
        fill: impl FnMut(FrameSlot<'_>) -> usize,
    ) -> Result<Vec<u8>, RendererError> {
        let limits = unsafe { self.instance.get_physical_device_properties(self.physical_device) }.limits;
        let max_side = limits.max_image_dimension2_d;
        if extent.width > max_side || extent.height > max_side {
            return Err(RendererError::ImageTooLarge { max_side });
        }
        let primitive_count = self.fill_offscreen_frame(slot, extent, fill)?;

        let memory_properties = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical_device)
        };
        let target = self.create_offscreen_target(extent)?;
        let readback = create_mapped_buffer(
            &self.device,
            &memory_properties,
            extent.width as usize * extent.height as usize * 4,
        )?;

        let to_attachment = [target.build_attachment_barrier()];
        let to_transfer = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .image(target.image)
            .subresource_range(build_color_range())];
        let to_host = [vk::BufferMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::HOST)
            .dst_access_mask(vk::AccessFlags2::HOST_READ)
            .buffer(readback.buffer)
            .size(vk::WHOLE_SIZE)];
        let region = vk::BufferImageCopy::default()
            .image_subresource(
                vk::ImageSubresourceLayers::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .layer_count(1),
            )
            .image_extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            });
        let command_buffer = self.command_buffers[slot];
        // @SAFETY The queue is idle before this submit and the wait below drains it, so the command buffer, the ring
        // slot and the readback buffer are free on both ends
        unsafe {
            self.device
                .begin_command_buffer(
                    command_buffer,
                    &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(fail_in("vkBeginCommandBuffer"))?;
            self.images.record_uploads(&self.device, command_buffer, slot);
            self.device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(&to_attachment),
            );
            self.record_draw(command_buffer, target.view, extent, slot, primitive_count as u32);
            self.device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(&to_transfer),
            );
            self.device.cmd_copy_image_to_buffer(
                command_buffer,
                target.image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                readback.buffer,
                &[region],
            );
            self.device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().buffer_memory_barriers(&to_host),
            );
            self.device
                .end_command_buffer(command_buffer)
                .map_err(fail_in("vkEndCommandBuffer"))?;
        }
        self.submit_and_wait(command_buffer)?;
        // @SAFETY The queue wait above finished the copy and the host barrier into this coherent mapping of readback.size bytes
        let pixels = unsafe { slice::from_raw_parts(readback.mapped.as_ptr(), readback.size) }.to_vec();
        unsafe {
            readback.destroy(&self.device);
            target.destroy(&self.device);
        }
        Ok(pixels)
    }

    fn fill_offscreen_frame(
        &mut self,
        slot: usize,
        extent: vk::Extent2D,
        mut fill: impl FnMut(FrameSlot<'_>) -> usize,
    ) -> Result<usize, RendererError> {
        // @SAFETY The queue belongs to this device, and the offscreen path submits to it from this thread
        unsafe { self.device.queue_wait_idle(self.queue) }.map_err(fail_in("vkQueueWaitIdle"))?;
        self.destroy_retired_resources()?;
        let now = Instant::now();
        if let Some(slot_bytes) = self.images.plan_staging_slot(now) {
            let last_submit = self.next_submit - 1;
            (self.images).resize_staging(&self.device, slot_bytes, last_submit, now)?;
        }
        let primitive_count = fill(self.build_frame_slot(slot, extent, extent));
        self.create_frame_images(slot, primitive_count)?;
        Ok(primitive_count)
    }

    fn submit_and_wait(&mut self, command_buffer: vk::CommandBuffer) -> Result<(), RendererError> {
        let command_buffers = [vk::CommandBufferSubmitInfo::default().command_buffer(command_buffer)];
        let signals = [self.build_timeline_signal()];
        let submit = vk::SubmitInfo2::default()
            .command_buffer_infos(&command_buffers)
            .signal_semaphore_infos(&signals);
        // @SAFETY The command buffer was recorded on an idle queue, and the wait drains the queue before any of its objects
        // is used again
        unsafe {
            self.device
                .queue_submit2(self.queue, &[submit], vk::Fence::null())
                .map_err(fail_in("vkQueueSubmit2"))?;
            self.finish_submit(Instant::now());
            self.device
                .queue_wait_idle(self.queue)
                .map_err(fail_in("vkQueueWaitIdle"))?;
        }
        self.destroy_retired_resources()
    }

    fn create_offscreen_target(&self, extent: vk::Extent2D) -> Result<OffscreenTarget, RendererError> {
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(self.pipeline_format)
            .extent(vk::Extent3D {
                width: extent.width,
                height: extent.height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::COLOR_ATTACHMENT | vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image = unsafe { self.device.create_image(&image_info, None) }.map_err(fail_in("vkCreateImage"))?;
        let requirements = unsafe { self.device.get_image_memory_requirements(image) };
        let memory_properties = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical_device)
        };
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(choose_image_memory_type(
                &memory_properties,
                requirements.memory_type_bits,
            ));
        let memory =
            unsafe { self.device.allocate_memory(&allocate_info, None) }.map_err(fail_in("vkAllocateMemory"))?;
        unsafe { self.device.bind_image_memory(image, memory, 0) }.map_err(fail_in("vkBindImageMemory"))?;
        let view = create_image_view(&self.device, image, self.pipeline_format, 1)?;
        Ok(OffscreenTarget { image, memory, view })
    }
}

fn build_color_range() -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1)
}

// @PERF The NVIDIA Linux driver lists system memory as the first type an image allows, and a draw into it takes 13 times longer
pub(super) fn choose_image_memory_type(memory_properties: &vk::PhysicalDeviceMemoryProperties, type_bits: u32) -> u32 {
    find_memory_type(
        memory_properties,
        type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
        vk::MemoryPropertyFlags::empty(),
    )
    .unwrap_or(type_bits.trailing_zeros())
}

struct OffscreenTarget {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl OffscreenTarget {
    fn build_attachment_barrier(&self) -> vk::ImageMemoryBarrier2<'static> {
        vk::ImageMemoryBarrier2::default()
            .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.image)
            .subresource_range(build_color_range())
    }

    unsafe fn destroy(&self, device: &Device) {
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            device.free_memory(self.memory, None);
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::mem;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    use ash::vk;

    use crate::gpu_primitive::GpuPrimitive;
    use crate::renderer::vulkan_setup::{
        VALIDATION_MESSAGES, convert_to_string, create_mapped_buffer, fail_in, find_missing_requirement,
    };
    use crate::renderer::{FrameSlot, RendererError, VulkanBase, ring_slot_mut};

    pub(crate) fn read_validation_message_count() -> u32 {
        VALIDATION_MESSAGES.load(Ordering::Relaxed)
    }

    impl VulkanBase {
        pub(crate) fn has_validation(&self) -> bool {
            self.debug.is_some()
        }

        pub(crate) fn find_names_of_other_gpus(&self) -> Vec<String> {
            unsafe { self.instance.enumerate_physical_devices() }
                .expect("the GPUs of the machine")
                .into_iter()
                .filter(|&gpu| gpu != self.physical_device)
                .map(|gpu| (gpu, unsafe { self.instance.get_physical_device_properties(gpu) }))
                .filter(|(gpu, properties)| find_missing_requirement(&self.instance, *gpu, properties).is_none())
                .map(|(_, properties)| convert_to_string(properties.device_name_as_c_str()))
                .collect()
        }

        pub(crate) fn count_images(&self) -> usize {
            self.images.count_gpu_images()
        }

        pub(crate) fn count_memory_blocks(&self) -> usize {
            self.images.count_memory_blocks()
        }

        pub(crate) fn fail_image_allocations(&mut self, count: u32) {
            self.images.fail_allocations(count);
        }

        pub(crate) fn fail_memory_calls(&mut self, count: u32) {
            self.images.fail_memory_calls(count);
        }

        pub(crate) fn read_memory_block_sizes(&self) -> Vec<u64> {
            self.images.read_memory_block_sizes()
        }

        pub(crate) fn count_waiting_keys(&self) -> usize {
            self.images.count_waiting_keys()
        }

        pub(crate) fn take_frame_request(&mut self) -> bool {
            mem::take(&mut self.has_frame_request)
        }

        pub(crate) fn read_ring_slot(&mut self, slot: usize, index: usize) -> GpuPrimitive {
            ring_slot_mut(&mut self.ring, slot)[index]
        }

        pub(crate) fn move_buffers_to_system_memory(&mut self) -> Result<bool, RendererError> {
            let mut memory_properties = unsafe {
                self.instance
                    .get_physical_device_memory_properties(self.physical_device)
            };
            let types = &mut memory_properties.memory_types[..memory_properties.memory_type_count as usize];
            for memory_type in types.iter_mut() {
                if memory_type
                    .property_flags
                    .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
                {
                    memory_type.property_flags &= !vk::MemoryPropertyFlags::HOST_VISIBLE;
                }
            }
            let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            if !types
                .iter()
                .any(|memory_type| memory_type.property_flags.contains(host))
            {
                return Ok(false);
            }
            let ring = create_mapped_buffer(&self.device, &memory_properties, self.ring.size)?;
            let atlas = create_mapped_buffer(&self.device, &memory_properties, self.atlas.size)?;
            unsafe { self.device.queue_wait_idle(self.queue) }.map_err(fail_in("vkQueueWaitIdle"))?;
            // @SAFETY The queue is idle, so no draw reads the old buffers, and the new ones have the sizes of the old
            unsafe {
                self.ring.destroy(&self.device);
                self.atlas.destroy(&self.device);
                ring.mapped.write_bytes(0, ring.size);
            }
            self.ring = ring;
            self.atlas = atlas;
            Ok(true)
        }

        pub(crate) fn time_offscreen_draws(
            &mut self,
            slot: usize,
            extent: vk::Extent2D,
            draws: u32,
            fill: impl FnMut(FrameSlot<'_>) -> usize,
        ) -> Result<Vec<Duration>, RendererError> {
            if self.timestamps.is_none() {
                return Ok(Vec::new());
            }
            let primitive_count = self.fill_offscreen_frame(slot, extent, fill)?;
            let target = self.create_offscreen_target(extent)?;
            let query_count = draws * 2;
            let query_info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(query_count);
            let pool =
                unsafe { self.device.create_query_pool(&query_info, None) }.map_err(fail_in("vkCreateQueryPool"))?;

            let to_attachment = [target.build_attachment_barrier()];
            let between_draws = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
                .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)];
            let command_buffer = self.command_buffers[slot];
            // @SAFETY The queue is idle before this submit and the wait below drains it, so the command buffer, the
            // ring slot and the query pool are free on both ends
            unsafe {
                self.device
                    .begin_command_buffer(
                        command_buffer,
                        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(fail_in("vkBeginCommandBuffer"))?;
                self.images.record_uploads(&self.device, command_buffer, slot);
                self.device.cmd_reset_query_pool(command_buffer, pool, 0, query_count);
                self.device.cmd_pipeline_barrier2(
                    command_buffer,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_attachment),
                );
                for draw in 0..draws {
                    self.device.cmd_write_timestamp2(
                        command_buffer,
                        vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                        pool,
                        draw * 2,
                    );
                    self.record_draw(command_buffer, target.view, extent, slot, primitive_count as u32);
                    self.device.cmd_write_timestamp2(
                        command_buffer,
                        vk::PipelineStageFlags2::BOTTOM_OF_PIPE,
                        pool,
                        draw * 2 + 1,
                    );
                    self.device.cmd_pipeline_barrier2(
                        command_buffer,
                        &vk::DependencyInfo::default().memory_barriers(&between_draws),
                    );
                }
                self.device
                    .end_command_buffer(command_buffer)
                    .map_err(fail_in("vkEndCommandBuffer"))?;
            }
            self.submit_and_wait(command_buffer)?;
            let mut ticks = vec![0u64; query_count as usize];
            unsafe {
                self.device
                    .get_query_pool_results(pool, 0, &mut ticks, vk::QueryResultFlags::TYPE_64)
            }
            .map_err(fail_in("vkGetQueryPoolResults"))?;
            unsafe {
                self.device.destroy_query_pool(pool, None);
                target.destroy(&self.device);
            }
            let period_ns = f64::from(self.timestamp_period_ns);
            Ok(ticks
                .as_chunks::<2>()
                .0
                .iter()
                .map(|[start, end]| Duration::from_nanos((end.saturating_sub(*start) as f64 * period_ns) as u64))
                .collect())
        }

        pub(crate) fn count_offscreen_fragments(
            &mut self,
            slot: usize,
            extent: vk::Extent2D,
            fill: impl FnMut(FrameSlot<'_>) -> usize,
        ) -> Result<Option<u64>, RendererError> {
            let features = unsafe { self.instance.get_physical_device_features(self.physical_device) };
            if features.pipeline_statistics_query != vk::TRUE {
                return Ok(None);
            }
            let primitive_count = self.fill_offscreen_frame(slot, extent, fill)?;
            let target = self.create_offscreen_target(extent)?;
            let query_info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::PIPELINE_STATISTICS)
                .query_count(1)
                .pipeline_statistics(vk::QueryPipelineStatisticFlags::FRAGMENT_SHADER_INVOCATIONS);
            let pool =
                unsafe { self.device.create_query_pool(&query_info, None) }.map_err(fail_in("vkCreateQueryPool"))?;
            let to_attachment = [target.build_attachment_barrier()];
            let command_buffer = self.command_buffers[slot];
            // @SAFETY The queue is idle before this submit and the wait below drains it, so the command buffer, the
            // ring slot and the query pool are free on both ends
            unsafe {
                self.device
                    .begin_command_buffer(
                        command_buffer,
                        &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                    )
                    .map_err(fail_in("vkBeginCommandBuffer"))?;
                self.images.record_uploads(&self.device, command_buffer, slot);
                self.device.cmd_reset_query_pool(command_buffer, pool, 0, 1);
                self.device.cmd_pipeline_barrier2(
                    command_buffer,
                    &vk::DependencyInfo::default().image_memory_barriers(&to_attachment),
                );
                self.device
                    .cmd_begin_query(command_buffer, pool, 0, vk::QueryControlFlags::empty());
                self.record_draw(command_buffer, target.view, extent, slot, primitive_count as u32);
                self.device.cmd_end_query(command_buffer, pool, 0);
                self.device
                    .end_command_buffer(command_buffer)
                    .map_err(fail_in("vkEndCommandBuffer"))?;
            }
            self.submit_and_wait(command_buffer)?;
            let mut fragments = [0u64; 1];
            unsafe {
                self.device
                    .get_query_pool_results(pool, 0, &mut fragments, vk::QueryResultFlags::TYPE_64)
            }
            .map_err(fail_in("vkGetQueryPoolResults"))?;
            unsafe {
                self.device.destroy_query_pool(pool, None);
                target.destroy(&self.device);
            }
            Ok(Some(fragments[0]))
        }
    }
}

#[cfg(test)]
mod tests {
    use ash::vk;

    use super::choose_image_memory_type;

    fn build_memory_properties(types: &[vk::MemoryPropertyFlags]) -> vk::PhysicalDeviceMemoryProperties {
        let mut memory_properties = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: types.len() as u32,
            ..Default::default()
        };
        for (memory_type, &property_flags) in memory_properties.memory_types.iter_mut().zip(types) {
            memory_type.property_flags = property_flags;
        }
        memory_properties
    }

    // Catches an offscreen image placed in system memory on the NVIDIA Linux driver, which lists that type first
    // and makes the measured draw 13 times slower
    #[test]
    fn an_image_goes_to_the_first_allowed_device_local_type() {
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let device_local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let memory_properties = build_memory_properties(&[host, device_local, device_local]);
        assert_eq!(choose_image_memory_type(&memory_properties, 0b111), 1);
        assert_eq!(choose_image_memory_type(&memory_properties, 0b101), 2);
    }

    #[test]
    fn an_image_goes_to_the_first_allowed_type_when_none_is_device_local() {
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let device_local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let memory_properties = build_memory_properties(&[host, device_local, host]);
        assert_eq!(choose_image_memory_type(&memory_properties, 0b101), 0);
        assert_eq!(choose_image_memory_type(&memory_properties, 0b100), 2);
    }
}
