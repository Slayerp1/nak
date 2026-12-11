//! Vulkan renderer on Buffer Device Address, dynamic rendering and one static bindless descriptor set of images.
//! Draws every visible guest view and the host shell in one instanced `vkCmdDraw`, into the swapchain or an offscreen image.

use std::ffi::{CStr, c_char};
use std::fmt;
use std::io::Cursor;
use std::mem;
use std::slice;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ash::{Device, Entry, Instance, ext, khr, vk};
use bytemuck::{Pod, Zeroable};
use winit::dpi::PhysicalSize;
use winit::raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle};
#[cfg(unix)]
use winit::raw_window_handle::{HasDisplayHandle, RawDisplayHandle};
use winit::window::Window;

use crate::glyphs::GLYPH_PAGE_PAIR_BYTES;
use crate::gpu_primitive::GpuPrimitive;
use crate::os::picture_window::PictureWindow;
use crate::os::startup::StartupTimer;
use crate::sandbox;
use crate::view::{calculate_elapsed_us, calculate_us_between};
pub use gpu_images::{DecodedImage, FoundImage, ImageKey, ImageNeed, ImageSource, ImageTable};
use gpu_images::{ImageStore, staging_slot_mut};
#[cfg(test)]
pub(crate) use gpu_images::{MAX_DRAWN_BYTES, MAX_KEPT_BYTES, NEW_IMAGES_PER_FRAME};
pub(crate) use gpu_images::{MAX_STALLED_FRAMES, StagedStrips};

use nak_ui::Theme;
#[cfg(test)]
pub(crate) use offscreen::test_support::read_validation_message_count;
use vulkan_setup::{
    DebugMessenger, Gpu, MappedBuffer, VALIDATION_MESSAGES, build_messenger_info, choose_composite_alpha,
    choose_extent, choose_surface_format, create_binary_semaphore, create_device, create_image_view,
    create_mapped_buffer, create_pipeline, fail_in, find_gpu, format_summary_of_gpu, has_validation_layer,
};

mod gpu_images;
mod offscreen;
mod vulkan_setup;

const SPIRV: &[u8] = include_bytes!("../shaders/uber_ui.spv");
const API_VERSION: u32 = vk::make_api_version(0, 1, 4, 0);
const VALIDATION_LAYER: &CStr = c"VK_LAYER_KHRONOS_validation";
#[cfg(windows)]
const SURFACE_EXTENSIONS: [&CStr; 2] = [khr::surface::NAME, khr::win32_surface::NAME];
#[cfg(unix)]
const SURFACE_EXTENSIONS: [&CStr; 3] = [khr::surface::NAME, khr::wayland_surface::NAME, khr::xlib_surface::NAME];
const PUSH_CONSTANT_BYTES: u32 = size_of::<PushConstants>() as u32;
pub(crate) const FRAMES_IN_FLIGHT: usize = 2;
/// The longest wait for the GPU before a frame, after which the window counts as stalled.
pub const GPU_WAIT_TIMEOUT: Duration = Duration::from_secs(1);
const GPU_WAIT_TIMEOUT_NS: u64 = GPU_WAIT_TIMEOUT.as_nanos() as u64;
pub(crate) const RING_SLOT_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const RING_SLOT_PRIMITIVES: usize = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
const TIMESTAMPS_PER_SLOT: u32 = 2;
const PIPELINE_FORMAT: vk::Format = vk::Format::B8G8R8A8_UNORM;
const CYCLED_PRESENT_MODES: [vk::PresentModeKHR; 3] = [
    vk::PresentModeKHR::MAILBOX,
    vk::PresentModeKHR::FIFO,
    vk::PresentModeKHR::IMMEDIATE,
];
pub(crate) const CLEAR_RGBA: [u8; 4] = Theme::MOCHA.bg.to_be_bytes();
const CLEAR_COLOR: [f32; 4] = [
    CLEAR_RGBA[0] as f32 / 255.0,
    CLEAR_RGBA[1] as f32 / 255.0,
    CLEAR_RGBA[2] as f32 / 255.0,
    CLEAR_RGBA[3] as f32 / 255.0,
];

#[derive(Debug)]
pub enum RendererError {
    Load(ash::LoadingError),
    Vulkan {
        call: &'static str,
        result: vk::Result,
    },
    NoSuitableGpu {
        summaries_of_gpus: Vec<String>,
    },
    NoMatchingGpu {
        name_of_gpu: String,
        names_of_suitable_gpus: Vec<String>,
    },
    OnGpu {
        summary_of_gpu: String,
        error: Box<RendererError>,
    },
    WindowHandle(HandleError),
    UnsupportedWindowSystem,
    NoPresentSupport,
    NoSurfaceFormat,
    ImageTooLarge {
        max_side: u32,
    },
}

impl fmt::Display for RendererError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => write!(
                f,
                "the Vulkan loader cannot be loaded, {error}, install or update the GPU driver"
            ),
            Self::Vulkan { call, result } => match describe_vulkan_result(*result) {
                Some(reason) => write!(f, "{reason} ({call} failed with {result:?})"),
                None => write!(f, "{call} failed with {result:?}"),
            },
            Self::NoSuitableGpu { summaries_of_gpus } if summaries_of_gpus.is_empty() => {
                f.write_str("no Vulkan driver reports a GPU, install or update the GPU driver")
            }
            Self::NoSuitableGpu { summaries_of_gpus } => write!(
                f,
                "no GPU has Vulkan 1.3, the required features and a graphics queue. Found {}",
                summaries_of_gpus.join("; ")
            ),
            Self::OnGpu { summary_of_gpu, error } => write!(f, "{error}, on {summary_of_gpu}"),
            Self::NoMatchingGpu {
                name_of_gpu,
                names_of_suitable_gpus,
            } => write!(
                f,
                "no suitable GPU has \"{name_of_gpu}\" in its name, the suitable GPUs are {}",
                names_of_suitable_gpus.join(", ")
            ),
            Self::WindowHandle(error) => write!(f, "the window handle is unavailable, {error}"),
            Self::UnsupportedWindowSystem => f.write_str("the window has no Win32, Wayland or Xlib handle"),
            Self::NoPresentSupport => f.write_str("the queue family cannot present to this surface"),
            Self::NoSurfaceFormat => f.write_str("no surface format with sRGB nonlinear color space"),
            Self::ImageTooLarge { max_side } => {
                write!(f, "the GPU draws images up to {max_side} pixels on a side")
            }
        }
    }
}

pub enum FrameOutcome {
    Presented,
    SwapchainOutOfDate,
    /// No image came within the wait the frame was given, and the frame was dropped with nothing submitted.
    TimedOut,
}

/// How a frame starts, with a slot to write it into, with no swapchain to draw on, or with a GPU that held the last frames
/// past the wait the frame was given.
pub enum FrameStart<'a> {
    Open(FrameSlot<'a>),
    NoSwapchain,
    TimedOut,
}

#[rustfmt::skip]
pub struct FrameSlot<'a> {
    pub primitives      : &'a mut [GpuPrimitive],
    pub glyph_pages     : &'a mut [u8],
    pub images          : &'a mut ImageTable,
    pub staging         : &'a mut [u8],
    pub viewport_width  : u32,
    pub viewport_height : u32,
    pub image_extent    : [u32; 2],
    pub frame           : u64,
}

#[rustfmt::skip]
pub struct VulkanBase {
    entry               : Entry,
    instance            : Instance,
    debug               : Option<DebugMessenger>,
    physical_device     : vk::PhysicalDevice,
    queue_family        : u32,
    name_of_gpu         : String,
    api_version_of_gpu  : u32,
    driver_info         : String,
    device              : Device,
    queue               : vk::Queue,

    shader              : vk::ShaderModule,
    pipeline_layout     : vk::PipelineLayout,
    pipeline            : vk::Pipeline,
    pipeline_format     : vk::Format,

    ring                : MappedBuffer,
    atlas               : MappedBuffer,
    images              : ImageStore,

    command_pool        : vk::CommandPool,
    command_buffers     : [vk::CommandBuffer; FRAMES_IN_FLIGHT],
    timeline            : vk::Semaphore,
    next_submit         : u64,
    has_frame_request   : bool,
    acquire_semaphores  : [vk::Semaphore; FRAMES_IN_FLIGHT],
    is_gpu_stuck        : bool,

    timestamps          : Option<vk::QueryPool>,
    timestamp_period_ns : f32,
}

impl VulkanBase {
    pub fn create(
        validation: bool,
        name_of_gpu: Option<&str>,
        timer: &mut StartupTimer,
    ) -> Result<Self, RendererError> {
        let entry = timer
            .time_call("Entry::load", || unsafe { Entry::load() })
            .map_err(RendererError::Load)?;
        let validation = validation && has_validation_layer(&entry);
        let app_info = vk::ApplicationInfo::default()
            .application_name(c"nak")
            .api_version(API_VERSION);
        let layers: Vec<*const c_char> = if validation {
            vec![VALIDATION_LAYER.as_ptr()]
        } else {
            Vec::new()
        };
        let mut extensions: Vec<*const c_char> = SURFACE_EXTENSIONS.iter().map(|name| name.as_ptr()).collect();
        if validation {
            extensions.push(ext::debug_utils::NAME.as_ptr());
        }
        let mut instance_messenger = build_messenger_info();
        let mut instance_info = vk::InstanceCreateInfo::default()
            .application_info(&app_info)
            .enabled_layer_names(&layers)
            .enabled_extension_names(&extensions);
        if validation {
            instance_info = instance_info.push_next(&mut instance_messenger);
        }
        let instance = timer
            .time_call("vkCreateInstance", || unsafe {
                entry.create_instance(&instance_info, None)
            })
            .map_err(|result| {
                if result == vk::Result::ERROR_INCOMPATIBLE_DRIVER {
                    RendererError::NoSuitableGpu {
                        summaries_of_gpus: Vec::new(),
                    }
                } else {
                    fail_in("vkCreateInstance")(result)
                }
            })?;
        timer.mark("instance_created");
        let debug = if validation {
            let loader = ext::debug_utils::Instance::new(&entry, &instance);
            let messenger = unsafe { loader.create_debug_utils_messenger(&instance_messenger, None) }
                .map_err(fail_in("vkCreateDebugUtilsMessengerEXT"))?;
            Some(DebugMessenger { loader, messenger })
        } else {
            None
        };

        let gpu = match find_gpu(&instance, name_of_gpu, timer) {
            Ok(gpu) => gpu,
            Err(error) => {
                // @SAFETY The messenger is the one object created from the instance, and it goes first
                unsafe {
                    if let Some(debug) = &debug {
                        debug.loader.destroy_debug_utils_messenger(debug.messenger, None);
                    }
                    instance.destroy_instance(None);
                }
                return Err(error);
            }
        };
        let summary_of_gpu = format_summary_of_gpu(&gpu.name, gpu.api_version, &gpu.driver_info);
        Self::create_on_gpu(entry, instance, debug, gpu, timer).map_err(|error| RendererError::OnGpu {
            summary_of_gpu,
            error: Box::new(error),
        })
    }

    pub fn name_of_gpu(&self) -> &str {
        &self.name_of_gpu
    }

    pub fn driver_info(&self) -> &str {
        &self.driver_info
    }

    pub fn format_summary_of_gpu(&self) -> String {
        format_summary_of_gpu(&self.name_of_gpu, self.api_version_of_gpu, &self.driver_info)
    }

    fn create_on_gpu(
        entry: Entry,
        instance: Instance,
        debug: Option<DebugMessenger>,
        gpu: Gpu,
        timer: &mut StartupTimer,
    ) -> Result<Self, RendererError> {
        let device = timer.time_call("vkCreateDevice", || {
            create_device(&instance, gpu.physical_device, gpu.queue_family)
        })?;
        timer.mark("device_created");
        sandbox::restore_fault_handler();
        let queue = unsafe { device.get_device_queue(gpu.queue_family, 0) };

        #[expect(
            clippy::expect_used,
            reason = "the SPIR-V is compiled into the binary and reads in every build"
        )]
        let words =
            ash::util::read_spv(&mut Cursor::new(SPIRV)).expect("the embedded SPIR-V is a whole number of words");
        let shader_info = vk::ShaderModuleCreateInfo::default().code(&words);
        let shader =
            unsafe { device.create_shader_module(&shader_info, None) }.map_err(fail_in("vkCreateShaderModule"))?;
        let images = timer.time_call("image store", || {
            ImageStore::create(&instance, gpu.physical_device, &device)
        })?;
        let push_constants = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .size(PUSH_CONSTANT_BYTES)];
        let layout_info = vk::PipelineLayoutCreateInfo::default()
            .set_layouts(slice::from_ref(&images.set_layout))
            .push_constant_ranges(&push_constants);
        let pipeline_layout =
            unsafe { device.create_pipeline_layout(&layout_info, None) }.map_err(fail_in("vkCreatePipelineLayout"))?;
        let pipeline = timer.time_call("vkCreateGraphicsPipelines", || {
            create_pipeline(&device, pipeline_layout, shader, PIPELINE_FORMAT)
        })?;
        timer.mark("pipeline_created");

        let memory_properties = unsafe { instance.get_physical_device_memory_properties(gpu.physical_device) };
        let ring = timer.time_call("ring buffer", || {
            create_mapped_buffer(&device, &memory_properties, FRAMES_IN_FLIGHT * RING_SLOT_BYTES)
        })?;
        let atlas = timer.time_call("atlas buffer", || {
            create_mapped_buffer(&device, &memory_properties, GLYPH_PAGE_PAIR_BYTES)
        })?;
        timer.mark("buffers_mapped");
        // @PERF The glyph pages are written only where the glyph cache places a glyph, so their 8 MB stay unwritten here
        // @SAFETY The mapping of the ring is ring.size bytes
        unsafe { ring.mapped.write_bytes(0, ring.size) };
        timer.mark("buffers_ready");

        let pool_info = vk::CommandPoolCreateInfo::default()
            .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
            .queue_family_index(gpu.queue_family);
        let command_pool =
            unsafe { device.create_command_pool(&pool_info, None) }.map_err(fail_in("vkCreateCommandPool"))?;
        let allocate_info = vk::CommandBufferAllocateInfo::default()
            .command_pool(command_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(FRAMES_IN_FLIGHT as u32);
        #[expect(
            clippy::expect_used,
            reason = "vkAllocateCommandBuffers writes the count of the allocate info"
        )]
        let command_buffers = unsafe { device.allocate_command_buffers(&allocate_info) }
            .map_err(fail_in("vkAllocateCommandBuffers"))?
            .try_into()
            .expect("Vulkan allocates exactly the requested command buffers");
        let mut timeline_type = vk::SemaphoreTypeCreateInfo::default()
            .semaphore_type(vk::SemaphoreType::TIMELINE)
            .initial_value(0);
        let timeline_info = vk::SemaphoreCreateInfo::default().push_next(&mut timeline_type);
        let timeline =
            unsafe { device.create_semaphore(&timeline_info, None) }.map_err(fail_in("vkCreateSemaphore"))?;
        let acquire_semaphores = [create_binary_semaphore(&device)?, create_binary_semaphore(&device)?];
        let timestamps = if gpu.timestamp_valid_bits > 0 {
            let query_info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(FRAMES_IN_FLIGHT as u32 * TIMESTAMPS_PER_SLOT);
            let pool = unsafe { device.create_query_pool(&query_info, None) }.map_err(fail_in("vkCreateQueryPool"))?;
            Some(pool)
        } else {
            None
        };

        Ok(Self {
            entry,
            instance,
            debug,
            physical_device: gpu.physical_device,
            queue_family: gpu.queue_family,
            name_of_gpu: gpu.name,
            api_version_of_gpu: gpu.api_version,
            driver_info: gpu.driver_info,
            device,
            queue,
            shader,
            pipeline_layout,
            pipeline,
            pipeline_format: PIPELINE_FORMAT,
            ring,
            atlas,
            images,
            command_pool,
            command_buffers,
            timeline,
            next_submit: 1,
            has_frame_request: false,
            acquire_semaphores,
            is_gpu_stuck: false,
            timestamps,
            timestamp_period_ns: gpu.timestamp_period,
        })
    }

    fn rebuild_pipeline(&mut self, format: vk::Format) -> Result<(), RendererError> {
        // @SAFETY The base has submitted no work yet, so the old pipeline is idle when it is destroyed
        unsafe { self.device.destroy_pipeline(self.pipeline, None) };
        self.pipeline = vk::Pipeline::null();
        self.pipeline = create_pipeline(&self.device, self.pipeline_layout, self.shader, format)?;
        self.pipeline_format = format;
        Ok(())
    }

    fn build_frame_slot(&mut self, slot: usize, extent: vk::Extent2D, image_extent: vk::Extent2D) -> FrameSlot<'_> {
        // @PERF The primitives are written straight into the mapped ring slot. Five points keep it fast.
        // (1) The slot is write-combining memory, behind PCIe when it sits in the BAR. One read from the BAR
        //     costs 1 to 2 µs at Gen1, so the solver never reads the slot back. It only writes and keeps the
        //     `written` cursor in a local.
        // (2) The writes happen one primitive at a time inside Pass 4, so the transfer over the link runs
        //     while the solver computes the next primitive. A `Vec` with one memcpy at the end measured
        //     12 % slower at 17,074 primitives (880 µs against 775 µs on the RTX 3070).
        // (3) The store kind makes no difference. memcpy, SSE2 aligned stores, SSE2 and AVX2 non-temporal
        //     stores all measured 23 GB/s into the BAR and 31 GB/s into system memory from 512 KB to 4 MB.
        // (4) In the BAR the bandwidth is the link's. The GPU idles at PCIe Gen1 and P8 with about 3 GB/s
        //     into the BAR and reaches Gen4 with 23 GB/s only under GPU load. No host code changes that.
        // (5) The ring is zeroed once at creation, so the `&mut [GpuPrimitive]` over the ring slot stays valid for the
        //     whole run. The glyph pages hold the bytes the driver mapped, which are valid as `u8`.
        // A change that buffers the primitives before the slot or reads the slot back brings the cost back.
        // The one read of the slot is the refusal of an image without memory, which runs cold after `vkAllocateMemory`
        // failed twice and reads each primitive of that one frame.
        let primitives = ring_slot_mut(&mut self.ring, slot);
        // @SAFETY The glyph pages lie inside mapped, coherent memory apart from the ring, and other code does not write them
        // while the slice lives. The glyph cache writes them only past every byte a frame in flight reads, and rewrites a page
        // only after the frames that read it finished
        let glyph_pages = unsafe { slice::from_raw_parts_mut(self.atlas.mapped.as_ptr(), GLYPH_PAGE_PAIR_BYTES) };
        let frame = self.next_submit;
        let ImageStore { table, staging, .. } = &mut self.images;
        table.start_frame(frame);
        FrameSlot {
            primitives,
            glyph_pages,
            images: table,
            staging: staging_slot_mut(staging, slot),
            viewport_width: extent.width,
            viewport_height: extent.height,
            image_extent: [image_extent.width, image_extent.height],
            frame,
        }
    }

    // @INVARIANT Every submit of the window and of the offscreen path signals the timeline with its own value, so an image
    // retires only after the GPU passed the last submit that drew it
    fn build_timeline_signal(&self) -> vk::SemaphoreSubmitInfo<'static> {
        vk::SemaphoreSubmitInfo::default()
            .semaphore(self.timeline)
            .value(self.next_submit)
            .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
    }

    fn finish_submit(&mut self, now: Instant) {
        self.next_submit += 1;
        self.images.table.finish_frame(now);
    }

    // Creates the images of the uploads of the frame in the ring slot `slot`, after the placement wrote its
    // `primitive_count` primitives
    fn create_frame_images(&mut self, slot: usize, primitive_count: usize) -> Result<(), RendererError> {
        if !self.images.table.has_uploads() {
            return Ok(());
        }
        let primitives = ring_slot_mut(&mut self.ring, slot);
        let primitives = &mut primitives[..primitive_count.min(RING_SLOT_PRIMITIVES)];
        let has_frame_request = (self.images).create_images(&self.device, self.timeline, primitives)?;
        self.has_frame_request |= has_frame_request;
        Ok(())
    }

    fn destroy_retired_resources(&mut self) -> Result<(), RendererError> {
        if !self.images.has_retired_resources() {
            return Ok(());
        }
        // @SAFETY The timeline belongs to this device
        let completed = unsafe { self.device.get_semaphore_counter_value(self.timeline) }
            .map_err(fail_in("vkGetSemaphoreCounterValue"))?;
        self.images.destroy_retired(&self.device, completed);
        Ok(())
    }

    fn record_draw(
        &self,
        command_buffer: vk::CommandBuffer,
        image_view: vk::ImageView,
        extent: vk::Extent2D,
        slot: usize,
        instance_count: u32,
    ) {
        let push_constants = PushConstants {
            primitives: self.ring.address + (slot * RING_SLOT_BYTES) as u64,
            atlas: self.atlas.address,
            viewport: [extent.width as f32, extent.height as f32],
        };
        let attachments = [vk::RenderingAttachmentInfo::default()
            .image_view(image_view)
            .image_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .load_op(vk::AttachmentLoadOp::CLEAR)
            .store_op(vk::AttachmentStoreOp::STORE)
            .clear_value(vk::ClearValue {
                color: vk::ClearColorValue { float32: CLEAR_COLOR },
            })];
        let render_area = vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent,
        };
        let rendering = vk::RenderingInfo::default()
            .render_area(render_area)
            .layer_count(1)
            .color_attachments(&attachments);
        let viewports = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: extent.width as f32,
            height: extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        // @SAFETY Callers record into a command buffer in the recording state, after a barrier that moved the image of
        // the view to COLOR_ATTACHMENT_OPTIMAL
        unsafe {
            self.device.cmd_begin_rendering(command_buffer, &rendering);
            self.device
                .cmd_bind_pipeline(command_buffer, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
            self.device.cmd_bind_descriptor_sets(
                command_buffer,
                vk::PipelineBindPoint::GRAPHICS,
                self.pipeline_layout,
                0,
                slice::from_ref(&self.images.set),
                &[],
            );
            self.device.cmd_set_viewport(command_buffer, 0, &viewports);
            self.device
                .cmd_set_scissor(command_buffer, 0, slice::from_ref(&render_area));
            self.device.cmd_push_constants(
                command_buffer,
                self.pipeline_layout,
                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                0,
                bytemuck::bytes_of(&push_constants),
            );
            self.device.cmd_draw(command_buffer, 4, instance_count, 0, 0);
            self.device.cmd_end_rendering(command_buffer);
        }
    }
}

impl Drop for VulkanBase {
    // @INVARIANT A GPU that never finished the last frame leaves every handle to the end of the process, so a close never
    // waits for it
    fn drop(&mut self) {
        if self.is_gpu_stuck {
            return;
        }
        // @SAFETY The device is idle after the wait, every handle below was created by this base, and each is destroyed once
        unsafe {
            let _ = self.device.device_wait_idle();
            if let Some(pool) = self.timestamps {
                self.device.destroy_query_pool(pool, None);
            }
            for semaphore in self.acquire_semaphores {
                self.device.destroy_semaphore(semaphore, None);
            }
            self.device.destroy_semaphore(self.timeline, None);
            self.device.destroy_command_pool(self.command_pool, None);
            self.images.destroy(&self.device);
            self.atlas.destroy(&self.device);
            self.ring.destroy(&self.device);
            self.device.destroy_pipeline(self.pipeline, None);
            self.device.destroy_pipeline_layout(self.pipeline_layout, None);
            self.device.destroy_shader_module(self.shader, None);
            self.device.destroy_device(None);
            if let Some(debug) = &self.debug {
                debug.loader.destroy_debug_utils_messenger(debug.messenger, None);
            }
            self.instance.destroy_instance(None);
        }
        if self.debug.is_some() {
            eprintln!("validation\t{} messages", VALIDATION_MESSAGES.load(Ordering::Relaxed));
        }
    }
}

#[rustfmt::skip]
pub struct Renderer {
    base                    : VulkanBase,
    picture_window          : Option<PictureWindow>,
    window                  : Arc<Window>,

    surface_loader          : khr::surface::Instance,
    surface                 : vk::SurfaceKHR,
    swapchain_loader        : khr::swapchain::Device,
    swapchain               : vk::SwapchainKHR,
    images                  : Vec<vk::Image>,
    image_views             : Vec<vk::ImageView>,
    render_finished         : Vec<vk::Semaphore>,
    format                  : vk::SurfaceFormatKHR,
    extent                  : vk::Extent2D,
    image_extent            : vk::Extent2D,
    swapchain_is_stale      : bool,
    has_resized             : bool,
    swapchain_count         : u64,

    present_mode            : vk::PresentModeKHR,
    swapchain_present_mode  : vk::PresentModeKHR,
    supported_present_modes : Vec<vk::PresentModeKHR>,

    slot_is_open            : bool,
    timestamps_pending      : [bool; FRAMES_IN_FLIGHT],

    gpu_time_us             : f64,
    record_submit_us        : f64,
    wait_us                 : f64,
}

impl Renderer {
    pub fn attach_window(
        base: VulkanBase,
        window: Arc<Window>,
        present_mode: vk::PresentModeKHR,
        timer: &mut StartupTimer,
    ) -> Result<Self, RendererError> {
        let surface_loader = khr::surface::Instance::new(&base.entry, &base.instance);
        let swapchain_loader = khr::swapchain::Device::new(&base.instance, &base.device);
        let raw_window = window.window_handle().map_err(RendererError::WindowHandle)?.as_raw();
        let picture_window = PictureWindow::create(raw_window, calculate_picture_size(&window), CLEAR_RGBA);
        let surface = timer.time_call("surface", || {
            create_surface(&base.entry, &base.instance, &window, picture_window.as_ref())
        })?;
        let mut renderer = Self {
            base,
            picture_window,
            window,
            surface_loader,
            surface,
            swapchain_loader,
            swapchain: vk::SwapchainKHR::null(),
            images: Vec::new(),
            image_views: Vec::new(),
            render_finished: Vec::new(),
            format: vk::SurfaceFormatKHR::default(),
            extent: vk::Extent2D::default(),
            image_extent: vk::Extent2D::default(),
            swapchain_is_stale: true,
            has_resized: false,
            swapchain_count: 0,
            present_mode,
            swapchain_present_mode: present_mode,
            supported_present_modes: Vec::new(),
            slot_is_open: false,
            timestamps_pending: [false; FRAMES_IN_FLIGHT],
            gpu_time_us: 0.0,
            record_submit_us: 0.0,
            wait_us: 0.0,
        };
        timer.time_call("surface queries", || renderer.configure_surface())?;
        timer.time_call("first swapchain", || {
            renderer.recreate_swapchain(GPU_WAIT_TIMEOUT_NS).map(drop)
        })?;
        Ok(renderer)
    }

    pub fn mark_resized(&mut self) {
        self.has_resized = true;
    }

    pub fn swapchain_count(&self) -> u64 {
        self.swapchain_count
    }

    pub fn set_present_mode(&mut self, mode: vk::PresentModeKHR) {
        if mode != self.present_mode {
            self.present_mode = mode;
            self.swapchain_is_stale = true;
        }
    }

    pub fn cycle_present_mode(&mut self) {
        let modes = &self.supported_present_modes;
        let next = modes
            .iter()
            .position(|&mode| mode == self.present_mode)
            .map_or(0, |index| (index + 1) % modes.len());
        if let Some(&mode) = modes.get(next) {
            self.set_present_mode(mode);
        }
    }

    pub fn gpu_time_us(&self) -> f64 {
        self.gpu_time_us
    }

    pub fn record_submit_us(&self) -> f64 {
        self.record_submit_us
    }

    pub fn wait_us(&self) -> f64 {
        self.wait_us
    }

    pub fn format_present_mode_name(&self, is_paced: bool) -> &'static str {
        format_present_mode_name(self.present_mode, is_paced)
    }

    pub fn is_mailbox_mode(&self) -> bool {
        self.present_mode == vk::PresentModeKHR::MAILBOX
    }

    pub fn uses_fifo(&self) -> bool {
        [self.present_mode, self.swapchain_present_mode].contains(&vk::PresentModeKHR::FIFO)
    }

    /// When the image store has something to free without a frame.
    pub fn find_image_wake(&self) -> Option<Instant> {
        self.base.images.table.find_wake()
    }

    /// Frees the images due at `now` without a frame and shrinks a staging slot at the end of its quiet time, and returns
    /// whether a picture that waited for room can get it now, which the next frame asks for.
    pub fn free_due_resources(&mut self, now: Instant) -> Result<bool, RendererError> {
        let base = &mut self.base;
        // @SAFETY The timeline belongs to this device
        let completed = unsafe { base.device.get_semaphore_counter_value(base.timeline) }
            .map_err(fail_in("vkGetSemaphoreCounterValue"))?;
        let last_submit = base.next_submit - 1;
        (base.images).free_due_resources(&base.device, completed, last_submit, now)
    }

    /// Starts the clock of every decoded image while the window does not draw a frame.
    pub fn hide_images(&mut self, now: Instant) {
        self.base.images.table.hide_images(now);
    }

    /// Whether the last frame asks for the next one, after a slot freed for a picture that waited for room or an image was
    /// refused its memory.
    pub fn take_frame_request(&mut self) -> bool {
        mem::take(&mut self.base.has_frame_request)
    }

    // @INVARIANT Every wait for the GPU of a frame ends after `wait_ns`, so a GPU that waits for an image the compositor
    // never releases stalls the window and leaves the event loop running
    pub fn start_frame(&mut self, wait_ns: u64) -> Result<FrameStart<'_>, RendererError> {
        if self.has_resized && !self.fit_window() {
            return Ok(FrameStart::NoSwapchain);
        }
        if self.swapchain_is_stale {
            if !self.recreate_swapchain(wait_ns)? {
                return Ok(FrameStart::TimedOut);
            }
            if self.swapchain_is_stale {
                return Ok(FrameStart::NoSwapchain);
            }
        }
        let slot = self.calculate_slot();
        let wait_started = Instant::now();
        let has_finished =
            self.wait_for_frame(self.base.next_submit.saturating_sub(FRAMES_IN_FLIGHT as u64), wait_ns)?;
        self.wait_us = calculate_elapsed_us(wait_started);
        if !has_finished {
            return Ok(FrameStart::TimedOut);
        }
        self.read_gpu_time(slot)?;
        self.base.destroy_retired_resources()?;
        let now = Instant::now();
        if let Some(slot_bytes) = self.base.images.plan_staging_slot(now) {
            let base = &mut self.base;
            let last_submit = base.next_submit - 1;
            (base.images).resize_staging(&base.device, slot_bytes, last_submit, now)?;
        }
        let frame_slot = self.base.build_frame_slot(slot, self.extent, self.image_extent);
        self.slot_is_open = true;
        Ok(FrameStart::Open(frame_slot))
    }

    pub fn finish_frame(&mut self, primitive_count: usize, wait_ns: u64) -> Result<FrameOutcome, RendererError> {
        assert!(mem::replace(&mut self.slot_is_open, false));
        let slot = self.calculate_slot();
        let command_buffer = self.base.command_buffers[slot];
        let acquire_semaphore = self.base.acquire_semaphores[slot];
        let images_started = self.base.images.table.has_uploads().then(Instant::now);
        self.base.create_frame_images(slot, primitive_count)?;
        // @SAFETY The timeline wait in start_frame proves the slot's command buffer and acquire semaphore are free
        // before they are reused
        unsafe {
            let acquire_started = Instant::now();
            let images_us = images_started.map_or(0.0, |started| calculate_us_between(started, acquire_started));
            let acquired =
                self.swapchain_loader
                    .acquire_next_image(self.swapchain, wait_ns, acquire_semaphore, vk::Fence::null());
            self.wait_us += calculate_elapsed_us(acquire_started);
            let image_index = match acquired {
                Ok((index, suboptimal)) => {
                    self.swapchain_is_stale |= suboptimal;
                    index
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.swapchain_is_stale = true;
                    return Ok(FrameOutcome::SwapchainOutOfDate);
                }
                Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
                    return Ok(FrameOutcome::TimedOut);
                }
                Err(result) => return Err(fail_in("vkAcquireNextImageKHR")(result)),
            };
            // @INVARIANT Wayland gets the frame callback only for a frame that reaches the present, because a callback
            // asked for with no commit after it holds back every later RedrawRequested of winit
            self.window.pre_present_notify();
            let record_started = Instant::now();
            self.record_frame(
                command_buffer,
                image_index as usize,
                slot,
                primitive_count.min(RING_SLOT_PRIMITIVES) as u32,
            )?;

            let render_finished = self.render_finished[image_index as usize];
            let waits = [vk::SemaphoreSubmitInfo::default()
                .semaphore(acquire_semaphore)
                .stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)];
            let signals = [
                vk::SemaphoreSubmitInfo::default()
                    .semaphore(render_finished)
                    .stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS),
                self.base.build_timeline_signal(),
            ];
            let command_buffers = [vk::CommandBufferSubmitInfo::default().command_buffer(command_buffer)];
            let submit = vk::SubmitInfo2::default()
                .wait_semaphore_infos(&waits)
                .command_buffer_infos(&command_buffers)
                .signal_semaphore_infos(&signals);
            self.base
                .device
                .queue_submit2(self.base.queue, &[submit], vk::Fence::null())
                .map_err(fail_in("vkQueueSubmit2"))?;
            let submitted = Instant::now();
            self.base.finish_submit(submitted);
            self.record_submit_us = images_us + calculate_us_between(record_started, submitted);
            self.timestamps_pending[slot] = self.base.timestamps.is_some();

            let present_waits = [render_finished];
            let swapchains = [self.swapchain];
            let image_indices = [image_index];
            let present = vk::PresentInfoKHR::default()
                .wait_semaphores(&present_waits)
                .swapchains(&swapchains)
                .image_indices(&image_indices);
            let present_started = Instant::now();
            let presented = self.swapchain_loader.queue_present(self.base.queue, &present);
            self.wait_us += calculate_elapsed_us(present_started);
            match presented {
                Ok(suboptimal) => {
                    self.swapchain_is_stale |= suboptimal;
                    Ok(FrameOutcome::Presented)
                }
                Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
                    self.swapchain_is_stale = true;
                    Ok(FrameOutcome::SwapchainOutOfDate)
                }
                Err(result) => Err(fail_in("vkQueuePresentKHR")(result)),
            }
        }
    }

    fn configure_surface(&mut self) -> Result<(), RendererError> {
        let physical_device = self.base.physical_device;
        unsafe {
            let supported = self
                .surface_loader
                .get_physical_device_surface_support(physical_device, self.base.queue_family, self.surface)
                .map_err(fail_in("vkGetPhysicalDeviceSurfaceSupportKHR"))?;
            if !supported {
                return Err(RendererError::NoPresentSupport);
            }
            let formats = self
                .surface_loader
                .get_physical_device_surface_formats(physical_device, self.surface)
                .map_err(fail_in("vkGetPhysicalDeviceSurfaceFormatsKHR"))?;
            self.format = choose_surface_format(&formats).ok_or(RendererError::NoSurfaceFormat)?;
            if self.format.format != self.base.pipeline_format {
                self.base.rebuild_pipeline(self.format.format)?;
            }
            let present_modes = self
                .surface_loader
                .get_physical_device_surface_present_modes(physical_device, self.surface)
                .map_err(fail_in("vkGetPhysicalDeviceSurfacePresentModesKHR"))?;
            self.supported_present_modes = CYCLED_PRESENT_MODES
                .into_iter()
                .filter(|mode| present_modes.contains(mode))
                .collect();
            if !present_modes.contains(&self.present_mode) {
                let is_immediate = self.present_mode == vk::PresentModeKHR::IMMEDIATE;
                let fallback = if is_immediate && present_modes.contains(&vk::PresentModeKHR::MAILBOX) {
                    vk::PresentModeKHR::MAILBOX
                } else {
                    vk::PresentModeKHR::FIFO
                };
                eprintln!(
                    "nak: the surface has no {:?} present mode, {fallback:?} is used",
                    self.present_mode
                );
                self.present_mode = fallback;
            }
        }
        Ok(())
    }

    fn fit_window(&mut self) -> bool {
        let size = self.window.inner_size();
        if size.width == 0 || size.height == 0 {
            return false;
        }
        match &self.picture_window {
            Some(_) if size.width <= self.image_extent.width && size.height <= self.image_extent.height => {
                self.extent = vk::Extent2D {
                    width: size.width,
                    height: size.height,
                };
            }
            Some(picture_window) => {
                let monitor = find_largest_monitor_size(&self.window);
                let largest = picture_window.find_largest_window_size();
                let image = self.image_extent;
                picture_window.resize(PhysicalSize::new(
                    calculate_grown_side(size.width, image.width, monitor.width, largest.width),
                    calculate_grown_side(size.height, image.height, monitor.height, largest.height),
                ));
                self.swapchain_is_stale = true;
            }
            None => self.swapchain_is_stale = true,
        }
        self.has_resized = false;
        true
    }

    // Returns false when the GPU still ran the last frames after `wait_ns`, and leaves the swapchain stale then
    fn recreate_swapchain(&mut self, wait_ns: u64) -> Result<bool, RendererError> {
        // @SAFETY The last frame finished before the per image objects and the old swapchain are destroyed
        unsafe {
            let capabilities = self
                .surface_loader
                .get_physical_device_surface_capabilities(self.base.physical_device, self.surface)
                .map_err(fail_in("vkGetPhysicalDeviceSurfaceCapabilitiesKHR"))?;
            let window_size = self.window.inner_size();
            let image_extent = choose_extent(&capabilities, window_size);
            let extent = match self.picture_window {
                Some(_) => vk::Extent2D {
                    width: window_size.width.min(image_extent.width),
                    height: window_size.height.min(image_extent.height),
                },
                None => image_extent,
            };
            if extent.width == 0 || extent.height == 0 {
                return Ok(true);
            }
            if !self.wait_for_frame(self.base.next_submit - 1, wait_ns)? {
                return Ok(false);
            }
            // @INVARIANT The bounded wait for the last frame comes first, so the wait for an idle device that also covers
            // its present never starts on a GPU stuck on an image, and the per image semaphores go only after it
            self.base
                .device
                .device_wait_idle()
                .map_err(fail_in("vkDeviceWaitIdle"))?;
            self.destroy_per_image_objects();
            // @WORKAROUND A present mode change builds the swapchain with a null old_swapchain, because on the RTX 3070
            // (drivers 610.88 and 621.14) a swapchain built over a retired one with another present mode shows stretched
            // old frames on every later resize, while each acquire and present succeeds and the extent equals the window.
            // A fixed driver does not remove it, since old drivers stay in use
            if self.swapchain_present_mode != self.present_mode {
                self.swapchain_loader.destroy_swapchain(self.swapchain, None);
                self.swapchain = vk::SwapchainKHR::null();
            }
            let max_images = match capabilities.max_image_count {
                0 => u32::MAX,
                max => max,
            };
            let info = vk::SwapchainCreateInfoKHR::default()
                .surface(self.surface)
                .min_image_count((capabilities.min_image_count + 1).min(max_images))
                .image_format(self.format.format)
                .image_color_space(self.format.color_space)
                .image_extent(image_extent)
                .image_array_layers(1)
                .image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
                .image_sharing_mode(vk::SharingMode::EXCLUSIVE)
                .pre_transform(capabilities.current_transform)
                .composite_alpha(choose_composite_alpha(capabilities.supported_composite_alpha))
                .present_mode(self.present_mode)
                .clipped(true)
                .old_swapchain(self.swapchain);
            let swapchain = self
                .swapchain_loader
                .create_swapchain(&info, None)
                .map_err(fail_in("vkCreateSwapchainKHR"))?;
            self.swapchain_loader.destroy_swapchain(self.swapchain, None);
            self.swapchain = swapchain;
            self.swapchain_present_mode = self.present_mode;
            self.images = self
                .swapchain_loader
                .get_swapchain_images(swapchain)
                .map_err(fail_in("vkGetSwapchainImagesKHR"))?;
            for &image in &self.images {
                let view = create_image_view(&self.base.device, image, self.format.format, 1)?;
                self.image_views.push(view);
                let semaphore = create_binary_semaphore(&self.base.device)?;
                self.render_finished.push(semaphore);
            }
            self.extent = extent;
            self.image_extent = image_extent;
            self.swapchain_count += 1;
        }
        self.swapchain_is_stale = false;
        Ok(true)
    }

    // The frames are the only submissions of the queue while a window draws. The present after a frame has no signal of
    // its own in Vulkan with no extension, so a wait for the frame covers the submit and the wait for an idle device after
    // it covers the present
    fn wait_for_frame(&self, frame: u64, wait_ns: u64) -> Result<bool, RendererError> {
        let values = [frame];
        let wait = vk::SemaphoreWaitInfo::default()
            .semaphores(slice::from_ref(&self.base.timeline))
            .values(&values);
        // @SAFETY The timeline belongs to this device and the wait reads one value from a local
        match unsafe { self.base.device.wait_semaphores(&wait, wait_ns) } {
            Ok(()) => Ok(true),
            Err(vk::Result::TIMEOUT) => Ok(false),
            Err(result) => Err(fail_in("vkWaitSemaphores")(result)),
        }
    }

    fn calculate_slot(&self) -> usize {
        (self.base.next_submit % FRAMES_IN_FLIGHT as u64) as usize
    }

    fn read_gpu_time(&mut self, slot: usize) -> Result<(), RendererError> {
        let Some(pool) = self.base.timestamps else {
            return Ok(());
        };
        if !self.timestamps_pending[slot] {
            return Ok(());
        }
        let mut ticks = [0u64; TIMESTAMPS_PER_SLOT as usize];
        unsafe {
            self.base.device.get_query_pool_results(
                pool,
                slot as u32 * TIMESTAMPS_PER_SLOT,
                &mut ticks,
                vk::QueryResultFlags::TYPE_64,
            )
        }
        .map_err(fail_in("vkGetQueryPoolResults"))?;
        self.timestamps_pending[slot] = false;
        let [start, end] = ticks;
        self.gpu_time_us = end.saturating_sub(start) as f64 * f64::from(self.base.timestamp_period_ns) / 1e3;
        Ok(())
    }

    fn record_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        image_index: usize,
        slot: usize,
        instance_count: u32,
    ) -> Result<(), RendererError> {
        let device = &self.base.device;
        let first_timestamp = slot as u32 * TIMESTAMPS_PER_SLOT;
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let to_attachment = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .dst_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .dst_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .image(self.images[image_index])
            .subresource_range(range)];
        let to_present = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT)
            .src_access_mask(vk::AccessFlags2::COLOR_ATTACHMENT_WRITE)
            .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
            .new_layout(vk::ImageLayout::PRESENT_SRC_KHR)
            .image(self.images[image_index])
            .subresource_range(range)];
        // @SAFETY The caller waited on the timeline for this command buffer, and the image index came from the
        // acquire of this frame
        unsafe {
            device
                .reset_command_buffer(command_buffer, vk::CommandBufferResetFlags::empty())
                .map_err(fail_in("vkResetCommandBuffer"))?;
            device
                .begin_command_buffer(
                    command_buffer,
                    &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(fail_in("vkBeginCommandBuffer"))?;
            if let Some(pool) = self.base.timestamps {
                device.cmd_reset_query_pool(command_buffer, pool, first_timestamp, TIMESTAMPS_PER_SLOT);
            }
            self.base.images.record_uploads(device, command_buffer, slot);
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(&to_attachment),
            );
            if let Some(pool) = self.base.timestamps {
                device.cmd_write_timestamp2(
                    command_buffer,
                    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT,
                    pool,
                    first_timestamp,
                );
            }
            self.base.record_draw(
                command_buffer,
                self.image_views[image_index],
                self.image_extent,
                slot,
                instance_count,
            );
            if let Some(pool) = self.base.timestamps {
                device.cmd_write_timestamp2(
                    command_buffer,
                    vk::PipelineStageFlags2::BOTTOM_OF_PIPE,
                    pool,
                    first_timestamp + 1,
                );
            }
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(&to_present),
            );
            device
                .end_command_buffer(command_buffer)
                .map_err(fail_in("vkEndCommandBuffer"))
        }
    }

    fn destroy_per_image_objects(&mut self) {
        // @SAFETY Callers wait for the device to go idle first, so no submitted frame still uses these objects
        unsafe {
            for view in self.image_views.drain(..) {
                self.base.device.destroy_image_view(view, None);
            }
            for semaphore in self.render_finished.drain(..) {
                self.base.device.destroy_semaphore(semaphore, None);
            }
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        if !self
            .wait_for_frame(self.base.next_submit - 1, GPU_WAIT_TIMEOUT_NS)
            .unwrap_or(false)
        {
            self.base.is_gpu_stuck = true;
            return;
        }
        // @SAFETY The last frame finished and the device is idle after the wait, and the window outlives the surface because
        // the renderer holds it
        unsafe {
            let _ = self.base.device.device_wait_idle();
            self.destroy_per_image_objects();
            self.swapchain_loader.destroy_swapchain(self.swapchain, None);
            self.surface_loader.destroy_surface(self.surface, None);
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct PushConstants {
    primitives: vk::DeviceAddress,
    atlas: vk::DeviceAddress,
    viewport: [f32; 2],
}

// @SAFETY The slot lies inside the mapped, coherent memory of the ring, apart from every other slot, and other code does
// not write it while the slice lives. The GPU reads a slot only after its submit, and every caller waits on the timeline or an
// idle queue before it opens the slot
fn ring_slot_mut(ring: &mut MappedBuffer, slot: usize) -> &mut [GpuPrimitive] {
    unsafe {
        slice::from_raw_parts_mut(
            ring.mapped.as_ptr().add(slot * RING_SLOT_BYTES).cast::<GpuPrimitive>(),
            RING_SLOT_PRIMITIVES,
        )
    }
}

fn calculate_picture_size(window: &Window) -> PhysicalSize<u32> {
    let size = window.inner_size();
    let monitor_size = window.current_monitor().map_or(size, |monitor| monitor.size());
    PhysicalSize::new(size.width.max(monitor_size.width), size.height.max(monitor_size.height))
}

fn find_largest_monitor_size(window: &Window) -> PhysicalSize<u32> {
    window
        .available_monitors()
        .fold(PhysicalSize::default(), |largest, monitor| {
            let size = monitor.size();
            PhysicalSize::new(largest.width.max(size.width), largest.height.max(size.height))
        })
}

// @PERF A side longer than every monitor grows once to the longest a window takes, since every swapchain of a drag over
// two monitors stalls the window, up to 107 ms on a GPU of Intel
fn calculate_grown_side(side: u32, image_side: u32, monitor_side: u32, largest_side: u32) -> u32 {
    if side <= image_side {
        image_side
    } else if side <= monitor_side {
        monitor_side
    } else {
        side.max(largest_side)
    }
}

#[cfg(windows)]
fn create_surface(
    entry: &Entry,
    instance: &Instance,
    window: &Window,
    picture_window: Option<&PictureWindow>,
) -> Result<vk::SurfaceKHR, RendererError> {
    let RawWindowHandle::Win32(handle) = window.window_handle().map_err(RendererError::WindowHandle)?.as_raw() else {
        return Err(RendererError::UnsupportedWindowSystem);
    };
    let Some(hinstance) = handle.hinstance else {
        return Err(RendererError::UnsupportedWindowSystem);
    };
    let info = vk::Win32SurfaceCreateInfoKHR::default()
        .hinstance(hinstance.get())
        .hwnd(picture_window.map_or(handle.hwnd.get(), PictureWindow::hwnd));
    let loader = khr::win32_surface::Instance::new(entry, instance);
    // @SAFETY The HWND belongs to a window that the renderer keeps alive until the surface is destroyed
    unsafe { loader.create_win32_surface(&info, None) }.map_err(fail_in("vkCreateWin32SurfaceKHR"))
}

#[cfg(unix)]
fn create_surface(
    entry: &Entry,
    instance: &Instance,
    window: &Window,
    _picture_window: Option<&PictureWindow>,
) -> Result<vk::SurfaceKHR, RendererError> {
    let display = window.display_handle().map_err(RendererError::WindowHandle)?.as_raw();
    let handle = window.window_handle().map_err(RendererError::WindowHandle)?.as_raw();
    // @SAFETY The display and the window belong to a window that the renderer keeps alive until the surface is destroyed
    unsafe {
        match (display, handle) {
            (RawDisplayHandle::Wayland(display), RawWindowHandle::Wayland(surface)) => {
                let info = vk::WaylandSurfaceCreateInfoKHR::default()
                    .display(display.display.as_ptr())
                    .surface(surface.surface.as_ptr());
                khr::wayland_surface::Instance::new(entry, instance)
                    .create_wayland_surface(&info, None)
                    .map_err(fail_in("vkCreateWaylandSurfaceKHR"))
            }
            (RawDisplayHandle::Xlib(display), RawWindowHandle::Xlib(xlib)) => {
                let Some(connection) = display.display else {
                    return Err(RendererError::UnsupportedWindowSystem);
                };
                let info = vk::XlibSurfaceCreateInfoKHR::default()
                    .dpy(connection.as_ptr())
                    .window(xlib.window);
                khr::xlib_surface::Instance::new(entry, instance)
                    .create_xlib_surface(&info, None)
                    .map_err(fail_in("vkCreateXlibSurfaceKHR"))
            }
            _ => Err(RendererError::UnsupportedWindowSystem),
        }
    }
}

fn format_present_mode_name(mode: vk::PresentModeKHR, is_paced: bool) -> &'static str {
    match mode {
        vk::PresentModeKHR::MAILBOX if is_paced => "MAILBOX (paced)",
        vk::PresentModeKHR::MAILBOX => "MAILBOX",
        vk::PresentModeKHR::FIFO => "FIFO",
        vk::PresentModeKHR::IMMEDIATE => "IMMEDIATE",
        vk::PresentModeKHR::FIFO_RELAXED => "FIFO_RELAXED",
        _ => "other",
    }
}

fn describe_vulkan_result(result: vk::Result) -> Option<&'static str> {
    match result {
        vk::Result::ERROR_DEVICE_LOST => Some("the GPU driver reset or crashed"),
        vk::Result::ERROR_OUT_OF_HOST_MEMORY => Some("the computer ran out of memory"),
        vk::Result::ERROR_OUT_OF_DEVICE_MEMORY => Some("the GPU ran out of memory"),
        vk::Result::ERROR_SURFACE_LOST_KHR => Some("the window lost its drawing surface"),
        vk::Result::ERROR_INITIALIZATION_FAILED => {
            Some("the GPU driver failed to start, install or update the GPU driver")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a drag over two monitors that builds a swapchain for every size, a side that shrinks, and a window inside
    // one monitor that takes the room of all of them.
    #[test]
    fn a_side_past_every_monitor_grows_the_picture_once() {
        let grow = |side, image_side| calculate_grown_side(side, image_side, 1800, 3620);
        assert_eq!(grow(1801, 1800), 3620);
        assert_eq!(grow(1700, 2160), 2160);
        assert_eq!(grow(1700, 1080), 1800);
    }

    // Catches a paced MAILBOX label that looks identical to unpaced MAILBOX, or a non-MAILBOX mode that shows as paced.
    #[test]
    fn paced_label_applies_only_to_mailbox() {
        assert_eq!(
            format_present_mode_name(vk::PresentModeKHR::MAILBOX, true),
            "MAILBOX (paced)"
        );
        assert_eq!(format_present_mode_name(vk::PresentModeKHR::MAILBOX, false), "MAILBOX");
        assert_eq!(format_present_mode_name(vk::PresentModeKHR::FIFO, true), "FIFO");
        assert_eq!(
            format_present_mode_name(vk::PresentModeKHR::IMMEDIATE, true),
            "IMMEDIATE"
        );
    }
}
