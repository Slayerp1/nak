use std::slice;
use std::sync::atomic::Ordering;

use ash::vk;

use super::vulkan_setup::{VALIDATION_MESSAGES, create_image_view, create_mapped_buffer, fail_in};
use super::{FrameSlot, RendererError, VulkanBase};

impl VulkanBase {
    pub(crate) fn has_validation(&self) -> bool {
        self.debug.is_some()
    }

    pub(crate) fn render_offscreen(
        &mut self,
        slot: usize,
        extent: vk::Extent2D,
        fill: impl FnOnce(FrameSlot<'_>) -> usize,
    ) -> Result<Vec<u8>, RendererError> {
        unsafe { self.device.queue_wait_idle(self.queue) }.map_err(fail_in("vkQueueWaitIdle"))?;
        let primitive_count = fill(self.open_slot(slot, extent));

        let memory_properties = unsafe {
            self.instance
                .get_physical_device_memory_properties(self.physical_device)
        };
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
        let image = unsafe { self.device.create_image(&image_info, None) }
            .map_err(fail_in("vkCreateImage"))?;
        let requirements = unsafe { self.device.get_image_memory_requirements(image) };
        let allocate_info = vk::MemoryAllocateInfo::default()
            .allocation_size(requirements.size)
            .memory_type_index(requirements.memory_type_bits.trailing_zeros());
        let memory = unsafe { self.device.allocate_memory(&allocate_info, None) }
            .map_err(fail_in("vkAllocateMemory"))?;
        unsafe { self.device.bind_image_memory(image, memory, 0) }
            .map_err(fail_in("vkBindImageMemory"))?;
        let view = create_image_view(&self.device, image, self.pipeline_format)?;
        let readback = create_mapped_buffer(
            &self.device,
            &memory_properties,
            (extent.width * extent.height * 4) as usize,
        )?;

        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let to_attachment = [vk::ImageMemoryBarrier2::default()
            .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(image)
            .subresource_range(range)];
        let to_transfer = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
            .image(image)
            .subresource_range(range)];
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
        let command_buffers =
            [vk::CommandBufferSubmitInfo::default().command_buffer(command_buffer)];
        let submit = vk::SubmitInfo2::default().command_buffer_infos(&command_buffers);
        // @SAFETY The queue is idle before this submit and the wait below drains it, so the command buffer, the ring slot and the readback buffer are free on both ends
        unsafe {
            self.device
                .begin_command_buffer(
                    command_buffer,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(fail_in("vkBeginCommandBuffer"))?;
            self.device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(&to_attachment),
            );
            self.record_draw(command_buffer, view, extent, slot, primitive_count as u32);
            self.device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(&to_transfer),
            );
            self.device.cmd_copy_image_to_buffer(
                command_buffer,
                image,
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
            self.device
                .queue_submit2(self.queue, &[submit], vk::Fence::null())
                .map_err(fail_in("vkQueueSubmit2"))?;
            self.device
                .queue_wait_idle(self.queue)
                .map_err(fail_in("vkQueueWaitIdle"))?;
        }
        // @SAFETY The queue wait above finished the copy and the host barrier into this coherent mapping of readback.size bytes
        let pixels =
            unsafe { slice::from_raw_parts(readback.mapped.as_ptr(), readback.size) }.to_vec();
        unsafe {
            readback.destroy(&self.device);
            self.device.destroy_image_view(view, None);
            self.device.destroy_image(image, None);
            self.device.free_memory(memory, None);
        }
        Ok(pixels)
    }
}

pub(crate) fn read_validation_message_count() -> u32 {
    VALIDATION_MESSAGES.load(Ordering::Relaxed)
}
