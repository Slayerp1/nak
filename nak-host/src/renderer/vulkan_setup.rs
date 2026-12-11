use std::ffi::{CStr, FromBytesUntilNulError, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};

use ash::{Device, Entry, Instance, ext, khr, vk};
use winit::dpi::PhysicalSize;

use super::{PIPELINE_FORMAT, RendererError, VALIDATION_LAYER};
use crate::os::startup::StartupTimer;

const FALLBACK_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
pub(super) static VALIDATION_MESSAGES: AtomicU32 = AtomicU32::new(0);

#[rustfmt::skip]
pub(super) struct Gpu {
    pub(super) physical_device      : vk::PhysicalDevice,
    pub(super) queue_family         : u32,
    pub(super) timestamp_valid_bits : u32,
    pub(super) timestamp_period     : f32,
    pub(super) name                 : String,
    pub(super) api_version          : u32,
    pub(super) driver_info          : String,
    device_type                     : vk::PhysicalDeviceType,
}

pub(super) struct DebugMessenger {
    pub(super) loader: ext::debug_utils::Instance,
    pub(super) messenger: vk::DebugUtilsMessengerEXT,
}

#[rustfmt::skip]
pub(super) struct MappedBuffer {
    pub(super) buffer  : vk::Buffer,
    memory             : vk::DeviceMemory,
    pub(super) mapped  : NonNull<u8>,
    pub(super) size    : usize,
    pub(super) address : vk::DeviceAddress,
}

impl MappedBuffer {
    pub(super) unsafe fn destroy(&self, device: &Device) {
        unsafe {
            device.unmap_memory(self.memory);
            device.destroy_buffer(self.buffer, None);
            device.free_memory(self.memory, None);
        }
    }
}

// @SAFETY No other buffer shares the mapping, and the worker stops touching it when it hands the buffer over at the join
unsafe impl Send for MappedBuffer {}

pub(super) fn find_gpu(
    instance: &Instance,
    name_of_gpu: Option<&str>,
    timer: &mut StartupTimer,
) -> Result<Gpu, RendererError> {
    let devices = timer
        .time_call("vkEnumeratePhysicalDevices", || unsafe {
            instance.enumerate_physical_devices()
        })
        .map_err(fail_in("vkEnumeratePhysicalDevices"))?;
    let queries_started_ms = timer.read_ms();
    let wanted = name_of_gpu.map(str::to_lowercase);
    let mut matching = Vec::new();
    let mut others = Vec::new();
    let mut summaries_of_gpus = Vec::new();
    for physical_device in devices {
        let properties = unsafe { instance.get_physical_device_properties(physical_device) };
        let families = unsafe { instance.get_physical_device_queue_family_properties(physical_device) };
        let name = convert_to_string(properties.device_name_as_c_str());
        let driver_info = read_driver_info(instance, physical_device, properties.api_version);
        let missing = find_missing_requirement(instance, physical_device, &properties);
        let queue_family = match (missing, find_graphics_queue_family(&families)) {
            (None, Some(queue_family)) => queue_family,
            (missing, _) => {
                let summary = format_summary_of_gpu(&name, properties.api_version, &driver_info);
                let requirement = missing.unwrap_or("a graphics queue");
                summaries_of_gpus.push(format!("{summary}, lacks {requirement}"));
                continue;
            }
        };
        let gpu = Gpu {
            physical_device,
            queue_family: queue_family as u32,
            timestamp_valid_bits: families[queue_family].timestamp_valid_bits,
            timestamp_period: properties.limits.timestamp_period,
            name,
            api_version: properties.api_version,
            driver_info,
            device_type: properties.device_type,
        };
        let is_wanted = wanted
            .as_deref()
            .is_none_or(|wanted| gpu.name.to_lowercase().contains(wanted));
        if is_wanted {
            matching.push(gpu);
        } else {
            others.push(gpu);
        }
    }
    timer.record_call("gpu queries", queries_started_ms);
    let Some(gpu) = matching.into_iter().min_by_key(|gpu| rank_device_type(gpu.device_type)) else {
        return Err(match name_of_gpu {
            Some(name_of_gpu) if !others.is_empty() => RendererError::NoMatchingGpu {
                name_of_gpu: name_of_gpu.to_owned(),
                names_of_suitable_gpus: others.into_iter().map(|gpu| gpu.name).collect(),
            },
            _ => RendererError::NoSuitableGpu { summaries_of_gpus },
        });
    };
    Ok(gpu)
}

pub(super) fn format_summary_of_gpu(name: &str, api_version: u32, driver_info: &str) -> String {
    let version = format!(
        "{}.{}.{}",
        vk::api_version_major(api_version),
        vk::api_version_minor(api_version),
        vk::api_version_patch(api_version)
    );
    if driver_info.is_empty() {
        format!("{name}, Vulkan {version}")
    } else {
        format!("{name}, Vulkan {version}, driver {driver_info}")
    }
}

pub(super) fn create_device(
    instance: &Instance,
    physical_device: vk::PhysicalDevice,
    queue_family: u32,
) -> Result<Device, RendererError> {
    let priorities = [1.0f32];
    let queues = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(queue_family)
        .queue_priorities(&priorities)];
    let extensions = [khr::swapchain::NAME.as_ptr()];
    let core_features = vk::PhysicalDeviceFeatures::default().shader_sampled_image_array_dynamic_indexing(true);
    // A test counts the fragments of a draw with a pipeline statistics query on a device that has the feature
    #[cfg(test)]
    let core_features = core_features.pipeline_statistics_query(
        unsafe { instance.get_physical_device_features(physical_device) }.pipeline_statistics_query == vk::TRUE,
    );
    let mut features = vk::PhysicalDeviceFeatures2::default().features(core_features);
    let mut vulkan_11 = vk::PhysicalDeviceVulkan11Features::default().shader_draw_parameters(true);
    let mut vulkan_12 = vk::PhysicalDeviceVulkan12Features::default()
        .buffer_device_address(true)
        .scalar_block_layout(true)
        .timeline_semaphore(true)
        .runtime_descriptor_array(true)
        .shader_sampled_image_array_non_uniform_indexing(true)
        .descriptor_binding_sampled_image_update_after_bind(true)
        .descriptor_binding_partially_bound(true)
        .descriptor_binding_update_unused_while_pending(true);
    let mut vulkan_13 = vk::PhysicalDeviceVulkan13Features::default()
        .dynamic_rendering(true)
        .synchronization2(true)
        .shader_demote_to_helper_invocation(true);
    let info = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&extensions)
        .push_next(&mut features)
        .push_next(&mut vulkan_11)
        .push_next(&mut vulkan_12)
        .push_next(&mut vulkan_13);
    unsafe { instance.create_device(physical_device, &info, None) }.map_err(fail_in("vkCreateDevice"))
}

pub(super) fn create_pipeline(
    device: &Device,
    layout: vk::PipelineLayout,
    shader: vk::ShaderModule,
    format: vk::Format,
) -> Result<vk::Pipeline, RendererError> {
    let stages = [
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::VERTEX)
            .module(shader)
            .name(c"vs_main"),
        vk::PipelineShaderStageCreateInfo::default()
            .stage(vk::ShaderStageFlags::FRAGMENT)
            .module(shader)
            .name(c"fs_main"),
    ];
    let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
    let input_assembly =
        vk::PipelineInputAssemblyStateCreateInfo::default().topology(vk::PrimitiveTopology::TRIANGLE_STRIP);
    let viewport = vk::PipelineViewportStateCreateInfo::default()
        .viewport_count(1)
        .scissor_count(1);
    let rasterization = vk::PipelineRasterizationStateCreateInfo::default()
        .polygon_mode(vk::PolygonMode::FILL)
        .cull_mode(vk::CullModeFlags::NONE)
        .front_face(vk::FrontFace::COUNTER_CLOCKWISE)
        .line_width(1.0);
    let multisample =
        vk::PipelineMultisampleStateCreateInfo::default().rasterization_samples(vk::SampleCountFlags::TYPE_1);
    let blend_attachments = [vk::PipelineColorBlendAttachmentState::default()
        .blend_enable(true)
        .src_color_blend_factor(vk::BlendFactor::ONE)
        .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .color_blend_op(vk::BlendOp::ADD)
        .src_alpha_blend_factor(vk::BlendFactor::ONE)
        .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
        .alpha_blend_op(vk::BlendOp::ADD)
        .color_write_mask(vk::ColorComponentFlags::RGBA)];
    let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
    let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
    let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
    let formats = [format];
    let mut rendering = vk::PipelineRenderingCreateInfo::default().color_attachment_formats(&formats);
    let info = vk::GraphicsPipelineCreateInfo::default()
        .stages(&stages)
        .vertex_input_state(&vertex_input)
        .input_assembly_state(&input_assembly)
        .viewport_state(&viewport)
        .rasterization_state(&rasterization)
        .multisample_state(&multisample)
        .color_blend_state(&blend)
        .dynamic_state(&dynamic)
        .layout(layout)
        .push_next(&mut rendering);
    let pipelines = unsafe { device.create_graphics_pipelines(vk::PipelineCache::null(), &[info], None) }
        .map_err(|(_, result)| fail_in("vkCreateGraphicsPipelines")(result))?;
    Ok(pipelines[0])
}

pub(super) fn create_mapped_buffer(
    device: &Device,
    memory_properties: &vk::PhysicalDeviceMemoryProperties,
    size: usize,
) -> Result<MappedBuffer, RendererError> {
    let usage = vk::BufferUsageFlags::STORAGE_BUFFER
        | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS
        | vk::BufferUsageFlags::TRANSFER_DST;
    create_host_buffer(device, memory_properties, size, usage)
}

pub(super) fn create_staging_buffer(
    device: &Device,
    memory_properties: &vk::PhysicalDeviceMemoryProperties,
    size: usize,
) -> Result<MappedBuffer, RendererError> {
    let usage = vk::BufferUsageFlags::TRANSFER_SRC;
    create_host_buffer(device, memory_properties, size, usage)
}

pub(super) fn find_memory_type(
    memory_properties: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    wanted: vk::MemoryPropertyFlags,
    unwanted: vk::MemoryPropertyFlags,
) -> Option<u32> {
    let types = &memory_properties.memory_types[..memory_properties.memory_type_count as usize];
    (0..types.len())
        .find(|&index| {
            let flags = types[index].property_flags;
            type_bits & (1 << index) != 0 && flags.contains(wanted) && !flags.intersects(unwanted)
        })
        .map(|index| index as u32)
}

pub(super) fn create_binary_semaphore(device: &Device) -> Result<vk::Semaphore, RendererError> {
    unsafe { device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }.map_err(fail_in("vkCreateSemaphore"))
}

pub(super) fn create_image_view(
    device: &Device,
    image: vk::Image,
    format: vk::Format,
    levels: u32,
) -> Result<vk::ImageView, RendererError> {
    let info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(format)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(levels)
                .layer_count(1),
        );
    unsafe { device.create_image_view(&info, None) }.map_err(fail_in("vkCreateImageView"))
}

pub(super) fn choose_surface_format(formats: &[vk::SurfaceFormatKHR]) -> Option<vk::SurfaceFormatKHR> {
    [PIPELINE_FORMAT, FALLBACK_FORMAT].into_iter().find_map(|wanted| {
        formats
            .iter()
            .copied()
            .find(|format| format.format == wanted && format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR)
    })
}

pub(super) fn choose_extent(capabilities: &vk::SurfaceCapabilitiesKHR, window_size: PhysicalSize<u32>) -> vk::Extent2D {
    if capabilities.current_extent.width != u32::MAX {
        return capabilities.current_extent;
    }
    vk::Extent2D {
        width: window_size
            .width
            .clamp(capabilities.min_image_extent.width, capabilities.max_image_extent.width),
        height: window_size.height.clamp(
            capabilities.min_image_extent.height,
            capabilities.max_image_extent.height,
        ),
    }
}

pub(super) fn choose_composite_alpha(supported: vk::CompositeAlphaFlagsKHR) -> vk::CompositeAlphaFlagsKHR {
    if supported.contains(vk::CompositeAlphaFlagsKHR::OPAQUE) {
        return vk::CompositeAlphaFlagsKHR::OPAQUE;
    }
    vk::CompositeAlphaFlagsKHR::from_raw(supported.as_raw().isolate_lowest_one())
}

pub(super) fn has_validation_layer(entry: &Entry) -> bool {
    let layers = unsafe { entry.enumerate_instance_layer_properties() }.unwrap_or_default();
    layers
        .iter()
        .any(|layer| layer.layer_name_as_c_str() == Ok(VALIDATION_LAYER))
}

pub(super) fn build_messenger_info() -> vk::DebugUtilsMessengerCreateInfoEXT<'static> {
    vk::DebugUtilsMessengerCreateInfoEXT::default()
        .message_severity(vk::DebugUtilsMessageSeverityFlagsEXT::WARNING | vk::DebugUtilsMessageSeverityFlagsEXT::ERROR)
        .message_type(vk::DebugUtilsMessageTypeFlagsEXT::VALIDATION | vk::DebugUtilsMessageTypeFlagsEXT::PERFORMANCE)
        .pfn_user_callback(Some(report_validation_message))
}

pub(super) fn fail_in(call: &'static str) -> impl FnOnce(vk::Result) -> RendererError {
    move |result| RendererError::Vulkan { call, result }
}

struct Feature {
    name: &'static str,
    is_supported: vk::Bool32,
}

impl Feature {
    fn new(name: &'static str, is_supported: vk::Bool32) -> Self {
        Self { name, is_supported }
    }
}

struct MappedMemory {
    memory: vk::DeviceMemory,
    mapped: NonNull<u8>,
}

pub(super) fn find_missing_requirement(
    instance: &Instance,
    device: vk::PhysicalDevice,
    properties: &vk::PhysicalDeviceProperties,
) -> Option<&'static str> {
    if properties.api_version < vk::API_VERSION_1_3 {
        return Some("Vulkan 1.3");
    }
    let mut vulkan_11 = vk::PhysicalDeviceVulkan11Features::default();
    let mut vulkan_12 = vk::PhysicalDeviceVulkan12Features::default();
    let mut vulkan_13 = vk::PhysicalDeviceVulkan13Features::default();
    let mut features = vk::PhysicalDeviceFeatures2::default()
        .push_next(&mut vulkan_11)
        .push_next(&mut vulkan_12)
        .push_next(&mut vulkan_13);
    unsafe { instance.get_physical_device_features2(device, &mut features) };
    [
        Feature::new(
            "shaderSampledImageArrayDynamicIndexing",
            features.features.shader_sampled_image_array_dynamic_indexing,
        ),
        Feature::new("shaderDrawParameters", vulkan_11.shader_draw_parameters),
        Feature::new("bufferDeviceAddress", vulkan_12.buffer_device_address),
        Feature::new("scalarBlockLayout", vulkan_12.scalar_block_layout),
        Feature::new("timelineSemaphore", vulkan_12.timeline_semaphore),
        Feature::new("runtimeDescriptorArray", vulkan_12.runtime_descriptor_array),
        Feature::new(
            "shaderSampledImageArrayNonUniformIndexing",
            vulkan_12.shader_sampled_image_array_non_uniform_indexing,
        ),
        Feature::new(
            "descriptorBindingSampledImageUpdateAfterBind",
            vulkan_12.descriptor_binding_sampled_image_update_after_bind,
        ),
        Feature::new(
            "descriptorBindingPartiallyBound",
            vulkan_12.descriptor_binding_partially_bound,
        ),
        Feature::new(
            "descriptorBindingUpdateUnusedWhilePending",
            vulkan_12.descriptor_binding_update_unused_while_pending,
        ),
        Feature::new("dynamicRendering", vulkan_13.dynamic_rendering),
        Feature::new("synchronization2", vulkan_13.synchronization2),
        Feature::new(
            "shaderDemoteToHelperInvocation",
            vulkan_13.shader_demote_to_helper_invocation,
        ),
    ]
    .into_iter()
    .find(|feature| feature.is_supported != vk::TRUE)
    .map(|feature| feature.name)
}

pub(super) fn convert_to_string(text: Result<&CStr, FromBytesUntilNulError>) -> String {
    text.unwrap_or_default().to_string_lossy().into_owned()
}

fn read_driver_info(instance: &Instance, device: vk::PhysicalDevice, api_version: u32) -> String {
    if api_version < vk::API_VERSION_1_2 {
        return String::new();
    }
    let mut vulkan_12 = vk::PhysicalDeviceVulkan12Properties::default();
    let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut vulkan_12);
    unsafe { instance.get_physical_device_properties2(device, &mut properties) };
    convert_to_string(vulkan_12.driver_info_as_c_str())
}

fn rank_device_type(device_type: vk::PhysicalDeviceType) -> u8 {
    match device_type {
        vk::PhysicalDeviceType::DISCRETE_GPU => 0,
        vk::PhysicalDeviceType::INTEGRATED_GPU => 1,
        vk::PhysicalDeviceType::VIRTUAL_GPU => 2,
        vk::PhysicalDeviceType::CPU => 4,
        _ => 3,
    }
}

fn find_graphics_queue_family(families: &[vk::QueueFamilyProperties]) -> Option<usize> {
    families
        .iter()
        .position(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
}

fn create_host_buffer(
    device: &Device,
    memory_properties: &vk::PhysicalDeviceMemoryProperties,
    size: usize,
    usage: vk::BufferUsageFlags,
) -> Result<MappedBuffer, RendererError> {
    let buffer_info = vk::BufferCreateInfo::default()
        .size(size as vk::DeviceSize)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    let buffer = unsafe { device.create_buffer(&buffer_info, None) }.map_err(fail_in("vkCreateBuffer"))?;
    let requirements = unsafe { device.get_buffer_memory_requirements(buffer) };
    let has_address = usage.contains(vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS);
    let allocate_flags = if has_address {
        vk::MemoryAllocateFlags::DEVICE_ADDRESS
    } else {
        vk::MemoryAllocateFlags::empty()
    };
    let mut allocation = Err(fail_in("vkAllocateMemory")(vk::Result::ERROR_OUT_OF_DEVICE_MEMORY));
    let mut memory_types = find_memory_types(memory_properties, requirements.memory_type_bits);
    // @PERF A buffer the shaders read by address tries the BAR first, which the GPU reads from its own memory, and falls back
    // to system memory when a 256 MB BAR without ReBAR is full. The staging buffer tries system memory first and leaves the
    // BAR to the ring and the atlas
    if !has_address {
        memory_types.reverse();
    }
    for memory_type in memory_types.into_iter().flatten() {
        allocation = allocate_mapped_memory(device, requirements.size, memory_type, allocate_flags);
        if allocation.is_ok() {
            break;
        }
    }
    let MappedMemory { memory, mapped } = match allocation {
        Ok(allocation) => allocation,
        Err(error) => {
            unsafe { device.destroy_buffer(buffer, None) };
            return Err(error);
        }
    };
    unsafe { device.bind_buffer_memory(buffer, memory, 0) }.map_err(fail_in("vkBindBufferMemory"))?;
    let address = if has_address {
        let address_info = vk::BufferDeviceAddressInfo::default().buffer(buffer);
        unsafe { device.get_buffer_device_address(&address_info) }
    } else {
        0
    };
    Ok(MappedBuffer {
        buffer,
        memory,
        mapped,
        size,
        address,
    })
}

fn find_memory_types(memory_properties: &vk::PhysicalDeviceMemoryProperties, type_bits: u32) -> [Option<u32>; 2] {
    let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    let device_local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
    let find = |wanted, unwanted| find_memory_type(memory_properties, type_bits, wanted, unwanted);
    [
        find(host | device_local, vk::MemoryPropertyFlags::empty()),
        find(host, device_local),
    ]
}

fn allocate_mapped_memory(
    device: &Device,
    size: vk::DeviceSize,
    memory_type: u32,
    flags: vk::MemoryAllocateFlags,
) -> Result<MappedMemory, RendererError> {
    let mut allocate_flags = vk::MemoryAllocateFlagsInfo::default().flags(flags);
    let allocate_info = vk::MemoryAllocateInfo::default()
        .allocation_size(size)
        .memory_type_index(memory_type)
        .push_next(&mut allocate_flags);
    let memory = unsafe { device.allocate_memory(&allocate_info, None) }.map_err(fail_in("vkAllocateMemory"))?;
    let mapped = unsafe { device.map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()) }
        .map_err(fail_in("vkMapMemory"))
        .and_then(|mapped| {
            NonNull::new(mapped.cast::<u8>()).ok_or_else(|| fail_in("vkMapMemory")(vk::Result::ERROR_MEMORY_MAP_FAILED))
        });
    match mapped {
        Ok(mapped) => Ok(MappedMemory { memory, mapped }),
        Err(error) => {
            unsafe { device.free_memory(memory, None) };
            Err(error)
        }
    }
}

unsafe extern "system" fn report_validation_message(
    severity: vk::DebugUtilsMessageSeverityFlagsEXT,
    _kind: vk::DebugUtilsMessageTypeFlagsEXT,
    data: *const vk::DebugUtilsMessengerCallbackDataEXT<'_>,
    _user_data: *mut c_void,
) -> vk::Bool32 {
    VALIDATION_MESSAGES.fetch_add(1, Ordering::Relaxed);
    // @SAFETY The layer passes a callback data struct and a message string that stay valid for the whole call
    let message = unsafe { data.as_ref().and_then(|data| data.message_as_c_str()) };
    eprintln!("validation {severity:?} {}", message.unwrap_or(c"").to_string_lossy());
    vk::FALSE
}
