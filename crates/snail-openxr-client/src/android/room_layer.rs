//! The «Wireframe» room: live depth (`XR_META_environment_depth`) remembered
//! in a volume that stays put, drawn as black squares and straight lines in a
//! layer of its own.
//!
//! Depth does not need light, so this shows the room in the dark, where the
//! cameras are black. Nothing of it leaves the headset. The sensor, the volume
//! and the layer only exist while the overlay asks for them. The runtime gives
//! depth only while passthrough runs, so the overlay keeps it running too.

use std::ptr;
use std::time::Instant;

use ash::vk::{self, Handle as _};
use openxr as xr;
use snail_core::ReferenceSpaceGeneration;
use xr::sys::{self, Handle as _};

use super::{BootstrapError, VulkanContext};
use crate::room_edges::{self, Edges, Map, MAP_SIDE};
use crate::room_tones::{self, Eye, Planes, Segment, Spot, Walls, HAND_JOINTS, VERTEX};
use crate::{RigidPose, RoomTones};

const DATA_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
const MARK_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
/// As in `room_common.glsl`.
const VOXELS: [u32; 3] = [160, 80, 160];
const VOXEL: f32 = 0.04;
/// Voxels in a group of `room_integrate.comp`.
const GROUP: [u32; 3] = [8, 4, 4];
/// The sensor is not believed any further (metres), plus what it fills behind.
const DEPTH_REACH: f32 = 6.4;
/// Side of the map of what each eye sees, as in `room_cast.comp`.
const SIDE: u32 = 400;
/// Points of that map told back to the CPU, four floats each.
const REPORT_SIDE: usize = 50;
const REPORT: usize = REPORT_SIDE * REPORT_SIDE;
/// After them, the distances alone, with more detail.
const REPORT_FLOATS: usize = REPORT * 4 + MAP_SIDE * MAP_SIDE;
/// Fours of `Look` in `room_common.glsl`.
const LOOK: usize = 4 + Planes::MAX + 2 * Edges::MAX;
/// Frames between two readings of the sensor, and between two looks at the
/// report (a third of a second).
const INTEGRATE_EVERY: u64 = 3;
const REPORT_EVERY: u64 = 24;
/// Two eyes of the edges and two hands, with room to spare.
const MAX_FLOATS: usize = 2 * (128 + Edges::MAX) * 6 * VERTEX;
/// Frames without a request before everything is freed (about two seconds).
const IDLE_FRAMES: u32 = 180;
/// Frames timed for each line of the log, about ten seconds.
const TIMED_FRAMES: u64 = 720;
/// The steps of a frame that are timed.
const STEPS: [&str; 4] = ["sensor", "rays", "marks", "eyes"];
/// Head this far from the middle of the volume: it starts again around it.
const MAX_OFF_CENTRE: f32 = 2.0;
const STAGES: vk::ShaderStageFlags = vk::ShaderStageFlags::from_raw(
    vk::ShaderStageFlags::COMPUTE.as_raw() | vk::ShaderStageFlags::FRAGMENT.as_raw(),
);

fn err<E: std::fmt::Display>(stage: &'static str) -> impl Fn(E) -> BootstrapError {
    move |error| BootstrapError::new(stage, error)
}

fn check(stage: &'static str, result: sys::Result) -> Result<(), BootstrapError> {
    if result.into_raw() < 0 {
        return Err(BootstrapError::new(stage, result));
    }
    Ok(())
}

fn bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_ne_bytes())
        .collect()
}

fn eye_of(view: &xr::View) -> Eye {
    eye_from(view.pose, view.fov)
}

fn eye_from(pose: xr::Posef, f: xr::Fovf) -> Eye {
    let (q, p) = (pose.orientation, pose.position);
    Eye {
        turn: [q.x, q.y, q.z, q.w],
        at: [p.x, p.y, p.z],
        tans: [f.angle_left, f.angle_right, f.angle_up, f.angle_down].map(f32::tan),
    }
}

const fn whole(layers: u32) -> vk::ImageSubresourceRange {
    vk::ImageSubresourceRange {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        base_mip_level: 0,
        level_count: 1,
        base_array_layer: 0,
        layer_count: layers,
    }
}

/// The depth sensor.
struct Depth {
    provider: sys::EnvironmentDepthProviderMETA,
    swapchain: sys::EnvironmentDepthSwapchainMETA,
    destroy_provider: sys::pfn::DestroyEnvironmentDepthProviderMETA,
    destroy_swapchain: sys::pfn::DestroyEnvironmentDepthSwapchainMETA,
    images: Vec<vk::Image>,
}

impl Drop for Depth {
    fn drop(&mut self) {
        // SAFETY: both handles are owned by `self` and destroyed once, the
        // swapchain before the provider it came from; their image views are
        // already gone (see the order of `Running`).
        unsafe {
            if self.swapchain != sys::EnvironmentDepthSwapchainMETA::NULL {
                (self.destroy_swapchain)(self.swapchain);
            }
            (self.destroy_provider)(self.provider);
        }
    }
}

impl Depth {
    fn start(
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
    ) -> Result<Self, BootstrapError> {
        const MAX_IMAGES: usize = 8;
        let functions = instance
            .exts()
            .meta_environment_depth
            .as_ref()
            .ok_or_else(|| BootstrapError::new("start room depth", "no extension"))?;
        let mut provider = sys::EnvironmentDepthProviderMETA::NULL;
        let info = sys::EnvironmentDepthProviderCreateInfoMETA {
            ty: sys::EnvironmentDepthProviderCreateInfoMETA::TYPE,
            next: ptr::null(),
            create_flags: sys::EnvironmentDepthProviderCreateFlagsMETA::EMPTY,
        };
        // SAFETY: the session is live and `info` complete.
        check("create room depth provider", unsafe {
            (functions.create_environment_depth_provider)(session.as_raw(), &info, &mut provider)
        })?;
        let mut depth = Self {
            provider,
            swapchain: sys::EnvironmentDepthSwapchainMETA::NULL,
            destroy_provider: functions.destroy_environment_depth_provider,
            destroy_swapchain: functions.destroy_environment_depth_swapchain,
            images: Vec::new(),
        };
        let info = sys::EnvironmentDepthSwapchainCreateInfoMETA {
            ty: sys::EnvironmentDepthSwapchainCreateInfoMETA::TYPE,
            next: ptr::null(),
            create_flags: sys::EnvironmentDepthSwapchainCreateFlagsMETA::EMPTY,
        };
        let hands = sys::EnvironmentDepthHandRemovalSetInfoMETA {
            ty: sys::EnvironmentDepthHandRemovalSetInfoMETA::TYPE,
            next: ptr::null(),
            enabled: sys::TRUE,
        };
        let mut count = 0;
        let mut images = [sys::SwapchainImageVulkanKHR {
            ty: sys::SwapchainImageVulkanKHR::TYPE,
            next: ptr::null_mut(),
            image: Default::default(),
        }; MAX_IMAGES];
        // SAFETY: the provider is live, every structure complete, and the
        // image buffer holds the capacity given.
        unsafe {
            check(
                "create room depth swapchain",
                (functions.create_environment_depth_swapchain)(
                    provider,
                    &info,
                    &mut depth.swapchain,
                ),
            )?;
            check(
                "enumerate room depth images",
                (functions.enumerate_environment_depth_swapchain_images)(
                    depth.swapchain,
                    MAX_IMAGES as u32,
                    &mut count,
                    images.as_mut_ptr().cast(),
                ),
            )?;
            // The hands are drawn on their own. Not every headset can.
            let removed = (functions.set_environment_depth_hand_removal)(provider, &hands);
            if removed.into_raw() < 0 {
                log::info!("room depth keeps the hands in: {removed}");
            }
            check(
                "start room depth",
                (functions.start_environment_depth_provider)(provider),
            )?;
        }
        depth.images = images[..count as usize]
            .iter()
            .map(|image| vk::Image::from_raw(image.image as _))
            .collect();
        if depth.images.is_empty() {
            return Err(BootstrapError::new("enumerate room depth images", "none"));
        }
        Ok(depth)
    }

    /// The newest map, `None` while there is none. Only once per frame,
    /// between its begin and its end.
    fn acquire(
        &self,
        instance: &xr::Instance,
        space: sys::Space,
        time: xr::Time,
    ) -> Option<sys::EnvironmentDepthImageMETA> {
        let functions = instance.exts().meta_environment_depth.as_ref()?;
        let info = sys::EnvironmentDepthImageAcquireInfoMETA {
            ty: sys::EnvironmentDepthImageAcquireInfoMETA::TYPE,
            next: ptr::null(),
            space,
            display_time: time,
        };
        let eye = sys::EnvironmentDepthImageViewMETA {
            ty: sys::EnvironmentDepthImageViewMETA::TYPE,
            next: ptr::null(),
            fov: sys::Fovf::default(),
            pose: sys::Posef::IDENTITY,
        };
        let mut image = sys::EnvironmentDepthImageMETA {
            ty: sys::EnvironmentDepthImageMETA::TYPE,
            next: ptr::null(),
            swapchain_index: 0,
            near_z: 0.0,
            far_z: 0.0,
            views: [eye; 2],
        };
        // SAFETY: the provider is live and running, inside a begun frame.
        let result = unsafe {
            (functions.acquire_environment_depth_image)(self.provider, &info, &mut image)
        };
        // "Not yet" is a success code of its own.
        (result == sys::Result::SUCCESS && (image.swapchain_index as usize) < self.images.len())
            .then_some(image)
    }
}

/// Every Vulkan object of the layer, so that stopping half way through its
/// creation frees what was made.
struct Objects {
    device: ash::Device,
    views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,
    images: Vec<vk::Image>,
    buffers: Vec<vk::Buffer>,
    memories: Vec<vk::DeviceMemory>,
    samplers: Vec<vk::Sampler>,
    shaders: Vec<vk::ShaderModule>,
    pipelines: Vec<vk::Pipeline>,
    layouts: Vec<vk::PipelineLayout>,
    set_layouts: Vec<vk::DescriptorSetLayout>,
    pools: Vec<vk::DescriptorPool>,
    passes: Vec<vk::RenderPass>,
    commands: Vec<vk::CommandPool>,
    fences: Vec<vk::Fence>,
    queries: Vec<vk::QueryPool>,
    /// A submission may still be running on the GPU.
    submitted: bool,
}

impl Drop for Objects {
    fn drop(&mut self) {
        let d = &self.device;
        // SAFETY: everything was created on `device`, which outlives this
        // owner, and is destroyed once, after the last submission ended.
        unsafe {
            if self.submitted {
                let _ = d.wait_for_fences(&self.fences, true, 1_000_000_000);
            }
            self.fences.iter().for_each(|&it| d.destroy_fence(it, None));
            self.queries
                .iter()
                .for_each(|&it| d.destroy_query_pool(it, None));
            self.commands
                .iter()
                .for_each(|&it| d.destroy_command_pool(it, None));
            self.pipelines
                .iter()
                .for_each(|&it| d.destroy_pipeline(it, None));
            self.shaders
                .iter()
                .for_each(|&it| d.destroy_shader_module(it, None));
            self.layouts
                .iter()
                .for_each(|&it| d.destroy_pipeline_layout(it, None));
            self.pools
                .iter()
                .for_each(|&it| d.destroy_descriptor_pool(it, None));
            self.set_layouts
                .iter()
                .for_each(|&it| d.destroy_descriptor_set_layout(it, None));
            self.framebuffers
                .iter()
                .for_each(|&it| d.destroy_framebuffer(it, None));
            self.passes
                .iter()
                .for_each(|&it| d.destroy_render_pass(it, None));
            self.samplers
                .iter()
                .for_each(|&it| d.destroy_sampler(it, None));
            self.views
                .iter()
                .for_each(|&it| d.destroy_image_view(it, None));
            self.images.iter().for_each(|&it| d.destroy_image(it, None));
            self.buffers
                .iter()
                .for_each(|&it| d.destroy_buffer(it, None));
            // Freeing unmaps.
            self.memories.iter().for_each(|&it| d.free_memory(it, None));
        }
    }
}

impl Objects {
    fn new(device: ash::Device) -> Self {
        Self {
            device,
            views: Vec::new(),
            framebuffers: Vec::new(),
            images: Vec::new(),
            buffers: Vec::new(),
            memories: Vec::new(),
            samplers: Vec::new(),
            shaders: Vec::new(),
            pipelines: Vec::new(),
            layouts: Vec::new(),
            set_layouts: Vec::new(),
            pools: Vec::new(),
            passes: Vec::new(),
            commands: Vec::new(),
            fences: Vec::new(),
            queries: Vec::new(),
            submitted: false,
        }
    }

    fn allocate(
        &mut self,
        vulkan: &VulkanContext,
        needs: vk::MemoryRequirements,
        wanted: vk::MemoryPropertyFlags,
    ) -> Result<vk::DeviceMemory, BootstrapError> {
        // SAFETY: the physical device belongs to the instance.
        let types = unsafe {
            vulkan
                .instance
                .get_physical_device_memory_properties(vulkan.physical_device)
        };
        let kind = (0..types.memory_type_count)
            .find(|&i| {
                needs.memory_type_bits & (1 << i) != 0
                    && types.memory_types[i as usize]
                        .property_flags
                        .contains(wanted)
            })
            .ok_or_else(|| BootstrapError::new("allocate room memory", "no such memory"))?;
        let info = vk::MemoryAllocateInfo::default()
            .allocation_size(needs.size)
            .memory_type_index(kind);
        // SAFETY: a plain allocation of a type the device has.
        let memory = unsafe { self.device.allocate_memory(&info, None) }
            .map_err(err("allocate room memory"))?;
        self.memories.push(memory);
        Ok(memory)
    }

    fn image(
        &mut self,
        vulkan: &VulkanContext,
        format: vk::Format,
        info: vk::ImageCreateInfo<'_>,
        kind: vk::ImageViewType,
    ) -> Result<(vk::Image, vk::ImageView), BootstrapError> {
        let info = info
            .format(format)
            .mip_levels(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .usage(
                vk::ImageUsageFlags::STORAGE
                    | vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_DST,
            );
        // SAFETY: complete structures on a live device; the image is kept for
        // `Drop` before anything else can fail.
        unsafe {
            let image = self
                .device
                .create_image(&info, None)
                .map_err(err("create room image"))?;
            self.images.push(image);
            let needs = self.device.get_image_memory_requirements(image);
            let memory = self.allocate(vulkan, needs, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            self.device
                .bind_image_memory(image, memory, 0)
                .map_err(err("bind room image"))?;
            let view = self.view(image, kind, format, whole(info.array_layers))?;
            Ok((image, view))
        }
    }

    fn view(
        &mut self,
        image: vk::Image,
        kind: vk::ImageViewType,
        format: vk::Format,
        range: vk::ImageSubresourceRange,
    ) -> Result<vk::ImageView, BootstrapError> {
        let info = vk::ImageViewCreateInfo::default()
            .image(image)
            .view_type(kind)
            .format(format)
            .subresource_range(range);
        // SAFETY: the image is live and has what the range names.
        let view = unsafe { self.device.create_image_view(&info, None) }
            .map_err(err("create room view"))?;
        self.views.push(view);
        Ok(view)
    }

    /// Nothing is timed on a queue that cannot.
    fn times(&mut self, vulkan: &VulkanContext) -> Option<Times> {
        // SAFETY: the physical device belongs to the instance.
        let (properties, families) = unsafe {
            (
                vulkan
                    .instance
                    .get_physical_device_properties(vulkan.physical_device),
                vulkan
                    .instance
                    .get_physical_device_queue_family_properties(vulkan.physical_device),
            )
        };
        let family = families.get(vulkan.queue_family_index as usize)?;
        if family.timestamp_valid_bits == 0 {
            return None;
        }
        let info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::TIMESTAMP)
            .query_count(STEPS.len() as u32 + 1);
        // SAFETY: a complete structure on a live device.
        let pool = unsafe { self.device.create_query_pool(&info, None) }.ok()?;
        self.queries.push(pool);
        Some(Times {
            pool,
            tick: f64::from(properties.limits.timestamp_period) / 1e6,
            sums: Default::default(),
            frames: 0,
        })
    }

    /// A buffer both sides see, mapped until it is freed.
    fn shared(
        &mut self,
        vulkan: &VulkanContext,
        floats: usize,
        usage: vk::BufferUsageFlags,
    ) -> Result<(vk::Buffer, *mut f32), BootstrapError> {
        let info = vk::BufferCreateInfo::default()
            .size((floats * size_of::<f32>()) as u64)
            .usage(usage);
        // SAFETY: as in `image`.
        unsafe {
            let buffer = self
                .device
                .create_buffer(&info, None)
                .map_err(err("create room buffer"))?;
            self.buffers.push(buffer);
            let needs = self.device.get_buffer_memory_requirements(buffer);
            let wanted =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            // Cached where there is such memory: the CPU reads some of it.
            let cached = wanted | vk::MemoryPropertyFlags::HOST_CACHED;
            let memory = self
                .allocate(vulkan, needs, cached)
                .or_else(|_| self.allocate(vulkan, needs, wanted))?;
            self.device
                .bind_buffer_memory(buffer, memory, 0)
                .map_err(err("bind room buffer"))?;
            let data = self
                .device
                .map_memory(memory, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty())
                .map_err(err("map room buffer"))?;
            ptr::write_bytes(data.cast::<f32>(), 0, floats);
            Ok((buffer, data.cast()))
        }
    }

    fn sampler(&mut self, filter: vk::Filter) -> Result<vk::Sampler, BootstrapError> {
        let edge = vk::SamplerAddressMode::CLAMP_TO_EDGE;
        let info = vk::SamplerCreateInfo::default()
            .mag_filter(filter)
            .min_filter(filter)
            .address_mode_u(edge)
            .address_mode_v(edge)
            .address_mode_w(edge);
        // SAFETY: a complete structure on a live device.
        let sampler = unsafe { self.device.create_sampler(&info, None) }
            .map_err(err("create room sampler"))?;
        self.samplers.push(sampler);
        Ok(sampler)
    }

    fn stage(
        &mut self,
        stage: vk::ShaderStageFlags,
        spirv: &[u8],
    ) -> Result<vk::PipelineShaderStageCreateInfo<'static>, BootstrapError> {
        let code = ash::util::read_spv(&mut std::io::Cursor::new(spirv))
            .map_err(err("read room shader"))?;
        let info = vk::ShaderModuleCreateInfo::default().code(&code);
        // SAFETY: the module is the checked-in, validated SPIR-V.
        let module = unsafe { self.device.create_shader_module(&info, None) }
            .map_err(err("create room shader"))?;
        self.shaders.push(module);
        Ok(vk::PipelineShaderStageCreateInfo::default()
            .stage(stage)
            .module(module)
            .name(c"main"))
    }

    fn compute(
        &mut self,
        layout: vk::PipelineLayout,
        spirv: &[u8],
    ) -> Result<vk::Pipeline, BootstrapError> {
        let stage = self.stage(vk::ShaderStageFlags::COMPUTE, spirv)?;
        let info = [vk::ComputePipelineCreateInfo::default()
            .stage(stage)
            .layout(layout)];
        // SAFETY: the shader and the layout agree on their bindings.
        let made = unsafe {
            self.device
                .create_compute_pipelines(vk::PipelineCache::null(), &info, None)
        };
        let pipeline =
            made.map_err(|(_, code)| BootstrapError::new("create room pipeline", code))?[0];
        self.pipelines.push(pipeline);
        Ok(pipeline)
    }

    #[allow(clippy::too_many_arguments)]
    fn graphics(
        &mut self,
        layout: vk::PipelineLayout,
        pass: vk::RenderPass,
        extent: vk::Extent2D,
        spirv: [&[u8]; 2],
        vertex: vk::PipelineVertexInputStateCreateInfo<'_>,
        blended: bool,
    ) -> Result<vk::Pipeline, BootstrapError> {
        let stages = [
            self.stage(vk::ShaderStageFlags::VERTEX, spirv[0])?,
            self.stage(vk::ShaderStageFlags::FRAGMENT, spirv[1])?,
        ];
        let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
            .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
        let area = [vk::Rect2D {
            offset: vk::Offset2D::default(),
            extent,
        }];
        let viewports = [vk::Viewport {
            x: 0.0,
            y: 0.0,
            width: extent.width as f32,
            height: extent.height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }];
        let viewport = vk::PipelineViewportStateCreateInfo::default()
            .viewports(&viewports)
            .scissors(&area);
        let raster = vk::PipelineRasterizationStateCreateInfo::default().line_width(1.0);
        let samples = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(vk::SampleCountFlags::TYPE_1);
        // Premultiplied, over what is there.
        let over = vk::BlendFactor::ONE_MINUS_SRC_ALPHA;
        let mask = [vk::PipelineColorBlendAttachmentState::default()
            .blend_enable(blended)
            .src_color_blend_factor(vk::BlendFactor::ONE)
            .dst_color_blend_factor(over)
            .src_alpha_blend_factor(vk::BlendFactor::ONE)
            .dst_alpha_blend_factor(over)
            .color_write_mask(vk::ColorComponentFlags::RGBA)];
        let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&mask);
        let info = [vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex)
            .input_assembly_state(&assembly)
            .viewport_state(&viewport)
            .rasterization_state(&raster)
            .multisample_state(&samples)
            .color_blend_state(&blend)
            .layout(layout)
            .render_pass(pass)];
        // SAFETY: complete structures that outlive the call.
        let made = unsafe {
            self.device
                .create_graphics_pipelines(vk::PipelineCache::null(), &info, None)
        };
        let pipeline =
            made.map_err(|(_, code)| BootstrapError::new("create room pipeline", code))?[0];
        self.pipelines.push(pipeline);
        Ok(pipeline)
    }
}

/// How long the GPU takes for each step, told in the log.
struct Times {
    pool: vk::QueryPool,
    /// Milliseconds per tick.
    tick: f64,
    sums: [f64; STEPS.len()],
    frames: u32,
}

impl Times {
    /// Takes in the last submission, which must have ended.
    fn take(&mut self, device: &ash::Device) {
        let mut ticks = [0_u64; STEPS.len() + 1];
        // SAFETY: the pool is of this device; nothing waits without `WAIT`.
        let read = unsafe {
            device.get_query_pool_results(self.pool, 0, &mut ticks, vk::QueryResultFlags::TYPE_64)
        };
        if read.is_ok() && ticks.is_sorted() {
            for (sum, pair) in self.sums.iter_mut().zip(ticks.windows(2)) {
                *sum += (pair[1] - pair[0]) as f64 * self.tick;
            }
            self.frames += 1;
        }
    }

    fn tell(&mut self) {
        if self.frames > 0 {
            let mean = self.sums.map(|sum| sum / f64::from(self.frames));
            let steps: Vec<_> = STEPS
                .iter()
                .zip(mean)
                .map(|(name, ms)| format!("{name}={ms:.2}"))
                .collect();
            log::info!(
                "room depth gpu ms: total={:.2} {} frames={}",
                mean.iter().sum::<f64>(),
                steps.join(" "),
                self.frames
            );
        }
        self.sums = Default::default();
        self.frames = 0;
    }
}

/// What a frame needs besides the request.
pub(super) struct RoomScene<'a> {
    pub(super) space: &'a xr::Space,
    pub(super) time: xr::Time,
    pub(super) views: &'a [xr::View],
    /// The head is where the headset says, not a guess.
    pub(super) tracked: bool,
    /// Height of the floor in `space`.
    pub(super) floor: f32,
    /// Changes when `space` moves in the room.
    pub(super) generation: ReferenceSpaceGeneration,
    pub(super) hands: [Option<[Option<[f32; 3]>; HAND_JOINTS]>; 2],
    /// Controllers held, for a hand with no joints.
    pub(super) grips: [Option<RigidPose>; 2],
}

struct Running {
    // Declared in the order they are destroyed: the views before the images
    // of the swapchain and of the sensor.
    objects: Objects,
    swapchain: xr::Swapchain<xr::Vulkan>,
    depth: Depth,
    queue: vk::Queue,
    extent: vk::Extent2D,
    targets: Vec<[vk::Framebuffer; 2]>,
    pass: vk::RenderPass,
    layout: vk::PipelineLayout,
    integrate: vk::Pipeline,
    marker: vk::Pipeline,
    cast: vk::Pipeline,
    tones: vk::Pipeline,
    hand: vk::Pipeline,
    edge: vk::Pipeline,
    sets: Vec<vk::DescriptorSet>,
    room: vk::Image,
    seen: vk::Image,
    marks: vk::Image,
    times: Option<Times>,
    report: *const f32,
    look: *mut f32,
    vertices: vk::Buffer,
    vertex_data: *mut f32,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    frame: u64,
    /// Low corner of the volume, `None` to start it again.
    origin: Option<[f32; 3]>,
    generation: ReferenceSpaceGeneration,
    walls: Walls,
    planes: Planes,
    edges: Edges,
    /// Where the picture in the swapchain was drawn from.
    drawn: Option<[xr::View; 2]>,
}

impl Running {
    fn create(
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
        vulkan: &VulkanContext,
        format: vk::Format,
        eye: vk::Extent2D,
    ) -> Result<Self, BootstrapError> {
        let depth = Depth::start(instance, session)?;
        // Soft tones need few pixels.
        let extent = vk::Extent2D {
            width: (eye.width * 3 / 5).max(1),
            height: (eye.height * 3 / 5).max(1),
        };
        let swapchain = session
            .create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                format: format.as_raw() as u32,
                sample_count: 1,
                width: extent.width,
                height: extent.height,
                face_count: 1,
                array_size: 2,
                mip_count: 1,
            })
            .map_err(err("create room swapchain"))?;
        let images = swapchain
            .enumerate_images()
            .map_err(err("enumerate room swapchain"))?;
        let mut objects = Objects::new(vulkan.device().clone());
        let d = vulkan.device();

        let attachments = [vk::AttachmentDescription::default()
            .format(format)
            .samples(vk::SampleCountFlags::TYPE_1)
            .load_op(vk::AttachmentLoadOp::DONT_CARE)
            .store_op(vk::AttachmentStoreOp::STORE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
        let color = [vk::AttachmentReference {
            attachment: 0,
            layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
        }];
        let subpass = [vk::SubpassDescription::default()
            .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
            .color_attachments(&color)];
        let info = vk::RenderPassCreateInfo::default()
            .attachments(&attachments)
            .subpasses(&subpass);
        // SAFETY: a complete structure on a live device.
        let pass = unsafe { d.create_render_pass(&info, None) }.map_err(err("create room pass"))?;
        objects.passes.push(pass);
        let mut targets = Vec::new();
        for image in images {
            let mut pair = [vk::Framebuffer::null(); 2];
            for (layer, slot) in (0_u32..).zip(pair.iter_mut()) {
                let range = vk::ImageSubresourceRange {
                    base_array_layer: layer,
                    ..whole(1)
                };
                let view = [objects.view(
                    vk::Image::from_raw(image),
                    vk::ImageViewType::TYPE_2D,
                    format,
                    range,
                )?];
                let info = vk::FramebufferCreateInfo::default()
                    .render_pass(pass)
                    .attachments(&view)
                    .width(extent.width)
                    .height(extent.height)
                    .layers(1);
                // SAFETY: the view fits the pass and the size.
                *slot = unsafe { d.create_framebuffer(&info, None) }
                    .map_err(err("create room framebuffer"))?;
                objects.framebuffers.push(*slot);
            }
            targets.push(pair);
        }

        let [width, height, depth_size] = VOXELS;
        let (room, room_view) = objects.image(
            vulkan,
            DATA_FORMAT,
            vk::ImageCreateInfo::default()
                .image_type(vk::ImageType::TYPE_3D)
                .array_layers(1)
                .extent(vk::Extent3D {
                    width,
                    height,
                    depth: depth_size,
                }),
            vk::ImageViewType::TYPE_3D,
        )?;
        let map = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .array_layers(2)
            .extent(vk::Extent3D {
                width: SIDE,
                height: SIDE,
                depth: 1,
            });
        let both = vk::ImageViewType::TYPE_2D_ARRAY;
        let (seen, seen_view) = objects.image(vulkan, DATA_FORMAT, map, both)?;
        let (marks, marks_view) = objects.image(vulkan, MARK_FORMAT, map, both)?;
        let mut maps = Vec::new();
        for &image in &depth.images {
            let range = vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::DEPTH,
                ..whole(2)
            };
            let kind = vk::ImageViewType::TYPE_2D_ARRAY;
            maps.push(objects.view(image, kind, vk::Format::D16_UNORM, range)?);
        }
        let storage_buffer = vk::BufferUsageFlags::STORAGE_BUFFER;
        let (report_buffer, report) = objects.shared(vulkan, REPORT_FLOATS, storage_buffer)?;
        let (look_buffer, look) = objects.shared(vulkan, LOOK * 4, storage_buffer)?;
        let times = objects.times(vulkan);
        let (vertices, vertex_data) =
            objects.shared(vulkan, MAX_FLOATS, vk::BufferUsageFlags::VERTEX_BUFFER)?;
        let plain = objects.sampler(vk::Filter::NEAREST)?;
        let smooth = objects.sampler(vk::Filter::LINEAR)?;

        let (texture, storage, block) = (
            vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
            vk::DescriptorType::STORAGE_IMAGE,
            vk::DescriptorType::STORAGE_BUFFER,
        );
        let kinds = [
            texture, storage, texture, storage, texture, block, block, storage, texture,
        ];
        let bindings: Vec<_> = (0_u32..)
            .zip(kinds)
            .map(|(at, kind)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(at)
                    .descriptor_type(kind)
                    .descriptor_count(1)
                    .stage_flags(STAGES)
            })
            .collect();
        let n = maps.len() as u32;
        let sizes =
            [(texture, 4), (storage, 3), (block, 2)].map(|(ty, each)| vk::DescriptorPoolSize {
                ty,
                descriptor_count: each * n,
            });
        // SAFETY: complete structures on a live device; the sets go with
        // their pool, the command buffer with its own.
        let (sets, layout, command, fence) = unsafe {
            let info = vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings);
            let set_layout = d
                .create_descriptor_set_layout(&info, None)
                .map_err(err("create room set layout"))?;
            objects.set_layouts.push(set_layout);
            let info = vk::DescriptorPoolCreateInfo::default()
                .max_sets(n)
                .pool_sizes(&sizes);
            let pool = d
                .create_descriptor_pool(&info, None)
                .map_err(err("create room descriptor pool"))?;
            objects.pools.push(pool);
            let set_layouts = vec![set_layout; maps.len()];
            let info = vk::DescriptorSetAllocateInfo::default()
                .descriptor_pool(pool)
                .set_layouts(&set_layouts);
            let sets = d
                .allocate_descriptor_sets(&info)
                .map_err(err("allocate room sets"))?;
            let push = [vk::PushConstantRange {
                stage_flags: STAGES,
                offset: 0,
                size: 128,
            }];
            let set_layouts = [set_layout];
            let info = vk::PipelineLayoutCreateInfo::default()
                .set_layouts(&set_layouts)
                .push_constant_ranges(&push);
            let layout = d
                .create_pipeline_layout(&info, None)
                .map_err(err("create room layout"))?;
            objects.layouts.push(layout);
            let info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(vulkan.queue_family_index)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            let commands = d
                .create_command_pool(&info, None)
                .map_err(err("create room command pool"))?;
            objects.commands.push(commands);
            let info = vk::CommandBufferAllocateInfo::default()
                .command_pool(commands)
                .command_buffer_count(1);
            let command = d
                .allocate_command_buffers(&info)
                .map_err(err("allocate room command buffer"))?[0];
            let fence = d
                .create_fence(&vk::FenceCreateInfo::default(), None)
                .map_err(err("create room fence"))?;
            objects.fences.push(fence);
            (sets, layout, command, fence)
        };
        let general = vk::ImageLayout::GENERAL;
        let none = vk::Sampler::null();
        for (set, map) in sets.iter().zip(&maps) {
            let pictures = [
                (
                    0,
                    plain,
                    *map,
                    vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL,
                ),
                (1, none, room_view, general),
                (2, smooth, room_view, general),
                (3, none, seen_view, general),
                (4, smooth, seen_view, general),
                (7, none, marks_view, general),
                (8, plain, marks_view, general),
            ];
            for (at, sampler, view, layout) in pictures {
                let info = [vk::DescriptorImageInfo::default()
                    .sampler(sampler)
                    .image_view(view)
                    .image_layout(layout)];
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(*set)
                    .dst_binding(at)
                    .descriptor_type(kinds[at as usize])
                    .image_info(&info);
                // SAFETY: nothing uses the set yet.
                unsafe { d.update_descriptor_sets(&[write], &[]) };
            }
            for (at, buffer) in [(5, report_buffer), (6, look_buffer)] {
                let info = [vk::DescriptorBufferInfo::default()
                    .buffer(buffer)
                    .range(vk::WHOLE_SIZE)];
                let write = vk::WriteDescriptorSet::default()
                    .dst_set(*set)
                    .dst_binding(at)
                    .descriptor_type(block)
                    .buffer_info(&info);
                // SAFETY: as above.
                unsafe { d.update_descriptor_sets(&[write], &[]) };
            }
        }
        let integrate = objects.compute(
            layout,
            include_bytes!("../../shaders/room_integrate.comp.spv"),
        )?;
        let marker =
            objects.compute(layout, include_bytes!("../../shaders/room_marks.comp.spv"))?;
        let cast = objects.compute(layout, include_bytes!("../../shaders/room_cast.comp.spv"))?;
        let tones = objects.graphics(
            layout,
            pass,
            extent,
            [
                include_bytes!("../../shaders/room_tones.vert.spv"),
                include_bytes!("../../shaders/room_tones.frag.spv"),
            ],
            vk::PipelineVertexInputStateCreateInfo::default(),
            false,
        )?;
        let strides = [vk::VertexInputBindingDescription {
            binding: 0,
            stride: (VERTEX * size_of::<f32>()) as u32,
            input_rate: vk::VertexInputRate::VERTEX,
        }];
        let fields = [
            vk::VertexInputAttributeDescription {
                location: 0,
                binding: 0,
                format: vk::Format::R32G32B32A32_SFLOAT,
                offset: 0,
            },
            vk::VertexInputAttributeDescription {
                location: 1,
                binding: 0,
                format: vk::Format::R32G32_SFLOAT,
                offset: 16,
            },
        ];
        let mut strokes = |fragment: &[u8]| {
            objects.graphics(
                layout,
                pass,
                extent,
                [include_bytes!("../../shaders/room_hand.vert.spv"), fragment],
                vk::PipelineVertexInputStateCreateInfo::default()
                    .vertex_binding_descriptions(&strides)
                    .vertex_attribute_descriptions(&fields),
                true,
            )
        };
        let hand = strokes(include_bytes!("../../shaders/room_hand.frag.spv"))?;
        let edge = strokes(include_bytes!("../../shaders/room_edge.frag.spv"))?;
        Ok(Self {
            objects,
            swapchain,
            depth,
            queue: vulkan.queue,
            extent,
            targets,
            pass,
            layout,
            integrate,
            marker,
            cast,
            tones,
            hand,
            edge,
            sets,
            room,
            seen,
            marks,
            times,
            report,
            look,
            vertices,
            vertex_data,
            command,
            fence,
            frame: 0,
            origin: None,
            generation: ReferenceSpaceGeneration::INITIAL,
            walls: Walls::default(),
            planes: Planes::default(),
            edges: Edges::default(),
            drawn: None,
        })
    }

    /// Takes in the newest depth and draws both eyes. While the GPU is still
    /// busy with the last picture, that one stays.
    fn draw(
        &mut self,
        instance: &xr::Instance,
        tones: RoomTones,
        scene: &RoomScene<'_>,
    ) -> Result<(), BootstrapError> {
        let &[left, right] = scene.views else {
            return Ok(());
        };
        let d = self.objects.device.clone();
        if self.objects.submitted {
            // SAFETY: the fence belongs to the last submission.
            if !unsafe { d.get_fence_status(self.fence) }.map_err(err("ask room fence"))? {
                return Ok(());
            }
            self.objects.submitted = false;
            if let Some(times) = &mut self.times {
                times.take(&d);
                if self.frame.is_multiple_of(TIMED_FRAMES) {
                    times.tell();
                }
            }
            if self.frame.is_multiple_of(REPORT_EVERY) {
                let report = self.report.cast::<[f32; 4]>();
                // SAFETY: the buffer is mapped, coherent, holds `REPORT`
                // fours, and the GPU is done with it.
                let points: Vec<_> = (0..REPORT)
                    .map(|i| unsafe { ptr::read_volatile(report.add(i)) })
                    .collect();
                let met = points.iter().filter(|v| v[0] > 0.0);
                self.walls.take(met.map(|v| [v[1], v[3]]));
                if let (Some([left, _]), Some(origin)) = (self.drawn, self.origin) {
                    let eye = eye_of(&left);
                    // The middle of the point of the map each one is.
                    let at = |i: usize| (i as f32 * 8.0 + 4.5) / SIDE as f32;
                    let spots = points.iter().enumerate().filter_map(|(i, met)| {
                        let place = [at(i % REPORT_SIDE), at(i / REPORT_SIDE)];
                        let patch = 1.0 / REPORT as f32;
                        Spot::seen(*met, place, patch, &eye, origin, self.walls.steady)
                    });
                    self.planes.take(spots.collect());
                }
            } else if self.frame % REPORT_EVERY == REPORT_EVERY / 2 {
                // In a frame of its own, to share out the work.
                if let (Some([left, _]), Some(origin)) = (self.drawn, self.origin) {
                    let mut inv = vec![0.0_f32; MAP_SIDE * MAP_SIDE];
                    // SAFETY: as above; the distances follow the `REPORT` fours.
                    unsafe {
                        let from = self.report.add(REPORT * 4);
                        ptr::copy_nonoverlapping(from, inv.as_mut_ptr(), inv.len());
                    }
                    self.edges.take(&Map {
                        inv: &inv,
                        eye: eye_of(&left),
                        origin,
                        walls: self.walls.steady,
                    });
                }
            }
        }
        let head = left.pose.position;
        let half = VOXELS[0] as f32 * VOXEL / 2.0;
        let strayed = self
            .origin
            .is_some_and(|[x, _, z]| (head.x - x - half).hypot(head.z - z - half) > MAX_OFF_CENTRE);
        if strayed || self.generation != scene.generation {
            self.origin = None;
        }
        self.generation = scene.generation;
        let fresh = self.origin.is_none();
        if fresh {
            self.walls = Walls::default();
            self.planes = Planes::default();
            self.edges = Edges::default();
        }
        let origin =
            *self
                .origin
                .get_or_insert([head.x - half, scene.floor - 4.0 * VOXEL, head.z - half]);
        let map = self
            .depth
            .acquire(instance, scene.space.as_raw(), scene.time);

        let opacity = tones.opacity();
        let mut lines: Vec<Segment> = Vec::new();
        let mut near = [[0.0_f32; 4]; 2];
        for (hand, near) in near.iter_mut().enumerate() {
            let middle = if let Some(joints) = &scene.hands[hand] {
                lines.extend(room_tones::bones(joints));
                joints[0]
            } else if let Some(grip) = scene.grips[hand] {
                lines.push(room_tones::handle(grip.position, grip.orientation));
                Some(grip.position)
            } else {
                None
            };
            if let Some([x, y, z]) = middle {
                *near = [x, y, z, 1.0];
            }
        }
        let edges = self.edges.segments();
        let [r, g, b] = tones.color();
        let mut look = [[0.0_f32; 4]; LOOK];
        let mut planes = 0;
        for ([axis, place], slot) in self.planes.sure().zip(&mut look[4..]) {
            *slot = [axis, place, 0.0, 0.0];
            planes += 1;
        }
        look[0] = near[0];
        look[1] = near[1];
        look[2] = [r, g, b, opacity * tones.strength()];
        look[3] = [
            f32::from(u8::from(tones.near_only)),
            opacity * tones.squares(),
            planes as f32,
            edges.len() as f32,
        ];
        for ([a, b], slot) in edges.iter().zip(look[4 + Planes::MAX..].chunks_mut(2)) {
            slot[0] = [a[0], a[1], a[2], 0.0];
            slot[1] = [b[0], b[1], b[2], 0.0];
        }
        let edges: Vec<Segment> = edges
            .into_iter()
            .map(|edge| room_edges::in_space(edge, origin, self.walls.steady))
            .collect();
        let eyes = [left, right].map(|view| eye_of(&view));
        let pixel = [
            1.0 / self.extent.width as f32,
            1.0 / self.extent.height as f32,
        ];
        let mut shapes = Vec::new();
        // First and last vertex of the edges and the hands of each eye.
        let mut strokes = [[[0_u32; 2]; 2]; 2];
        for (eye, strokes) in eyes.iter().zip(&mut strokes) {
            for (lines, stroke) in [&edges, &lines].into_iter().zip(strokes) {
                stroke[0] = (shapes.len() / VERTEX) as u32;
                room_tones::project(lines, opacity, eye, pixel, &mut shapes);
                shapes.truncate(MAX_FLOATS / (VERTEX * 6) * (VERTEX * 6));
                stroke[1] = (shapes.len() / VERTEX) as u32;
            }
        }

        let target = self
            .swapchain
            .acquire_image()
            .map_err(err("acquire room image"))? as usize;
        self.swapchain
            .wait_image(xr::Duration::INFINITE)
            .map_err(err("wait room image"))?;
        let c = self.command;
        // SAFETY: the fence said the last submission ended, so the command
        // buffer and the shared buffers are idle; the swapchain image is
        // acquired and waited for; the buffers hold what is copied.
        unsafe {
            ptr::copy_nonoverlapping(look.as_ptr().cast::<f32>(), self.look, LOOK * 4);
            ptr::copy_nonoverlapping(shapes.as_ptr(), self.vertex_data, shapes.len());
            let begin = vk::CommandBufferBeginInfo::default()
                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
            d.begin_command_buffer(c, &begin)
                .map_err(err("begin room commands"))?;
            if fresh {
                for (image, layers, start) in [
                    (self.room, 1, [1.0, 0.0, 0.0, 0.0]),
                    (self.seen, 2, [0.0; 4]),
                    (self.marks, 2, [1.0; 4]),
                ] {
                    let barrier = vk::ImageMemoryBarrier::default()
                        .image(image)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .subresource_range(whole(layers));
                    d.cmd_pipeline_barrier(
                        c,
                        vk::PipelineStageFlags::ALL_COMMANDS,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[barrier],
                    );
                    d.cmd_clear_color_image(
                        c,
                        image,
                        vk::ImageLayout::GENERAL,
                        &vk::ClearColorValue { float32: start },
                        &[whole(layers)],
                    );
                }
            }
            let stamp = |step: u32| {
                if let Some(times) = &self.times {
                    let end = vk::PipelineStageFlags::BOTTOM_OF_PIPE;
                    d.cmd_write_timestamp(c, end, times.pool, step);
                }
            };
            if let Some(times) = &self.times {
                d.cmd_reset_query_pool(c, times.pool, 0, STEPS.len() as u32 + 1);
            }
            // Every step reads what the one before wrote.
            let settle = || {
                let barrier = [vk::MemoryBarrier::default()
                    .src_access_mask(
                        vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE,
                    )
                    .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE)];
                d.cmd_pipeline_barrier(
                    c,
                    vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COMPUTE_SHADER
                        | vk::PipelineStageFlags::FRAGMENT_SHADER,
                    vk::DependencyFlags::empty(),
                    &barrier,
                    &[],
                    &[],
                );
            };
            let index = map.as_ref().map_or(0, |map| map.swapchain_index as usize);
            let set = [self.sets[index]];
            for point in [
                vk::PipelineBindPoint::COMPUTE,
                vk::PipelineBindPoint::GRAPHICS,
            ] {
                d.cmd_bind_descriptor_sets(c, point, self.layout, 0, &set, &[]);
            }
            settle();
            stamp(0);

            if let Some(map) = map
                .as_ref()
                .filter(|_| self.frame.is_multiple_of(INTEGRATE_EVERY))
            {
                let side = (self.frame / INTEGRATE_EVERY % 2) as usize;
                let from = &map.views[side];
                let (q, at, fov) = (from.pose.orientation, from.pose.position, from.fov);
                // Only what is in front of the sensor is gone through.
                let [low, high] = room_tones::in_sight(&eye_from(from.pose, from.fov), DEPTH_REACH);
                let place = |at: f32, i: usize, up: f32| {
                    let groups = (at - origin[i]) / (VOXEL * GROUP[i] as f32);
                    (groups + up)
                        .floor()
                        .clamp(0.0, (VOXELS[i] / GROUP[i]) as f32) as u32
                };
                let first = [0, 1, 2].map(|i| place(low[i], i, 0.0));
                let end = [0, 1, 2].map(|i| place(high[i], i, 1.0));
                let push = bytes(&[
                    q.x,
                    q.y,
                    q.z,
                    q.w,
                    at.x,
                    at.y,
                    at.z,
                    map.near_z,
                    // The first row of the map looks down.
                    fov.angle_left.tan(),
                    fov.angle_right.tan(),
                    fov.angle_down.tan(),
                    fov.angle_up.tan(),
                    origin[0],
                    origin[1],
                    origin[2],
                    0.0,
                    side as f32,
                    (first[0] * GROUP[0]) as f32,
                    (first[1] * GROUP[1]) as f32,
                    (first[2] * GROUP[2]) as f32,
                ]);
                d.cmd_push_constants(c, self.layout, STAGES, 0, &push);
                d.cmd_bind_pipeline(c, vk::PipelineBindPoint::COMPUTE, self.integrate);
                let [x, y, z] = [0, 1, 2].map(|i| end[i].saturating_sub(first[i]));
                d.cmd_dispatch(c, x, y, z);
                settle();
            }
            stamp(1);

            let [x, y, z] = origin;
            let (sin, cos) = self.walls.steady.sin_cos();
            let view: Vec<f32> = eyes
                .iter()
                .flat_map(|eye| eye.turn)
                .chain(
                    eyes.iter()
                        .flat_map(|eye| [eye.at[0], eye.at[1], eye.at[2], 0.0]),
                )
                .chain(eyes.iter().flat_map(|eye| eye.tans))
                .chain([x, y, z, 0.0, 0.0, cos, sin, 0.0])
                .collect();
            d.cmd_push_constants(c, self.layout, STAGES, 0, &bytes(&view));
            d.cmd_bind_pipeline(c, vk::PipelineBindPoint::COMPUTE, self.cast);
            d.cmd_dispatch(c, SIDE / 8, SIDE / 8, 2);
            settle();
            stamp(2);
            d.cmd_bind_pipeline(c, vk::PipelineBindPoint::COMPUTE, self.marker);
            d.cmd_dispatch(c, SIDE / 8, SIDE / 8, 2);
            settle();
            stamp(3);

            d.cmd_bind_vertex_buffers(c, 0, &[self.vertices], &[0]);
            for (eye, framebuffer) in self.targets[target].iter().enumerate() {
                d.cmd_push_constants(c, self.layout, STAGES, 112, &bytes(&[eye as f32]));
                let begin = vk::RenderPassBeginInfo::default()
                    .render_pass(self.pass)
                    .framebuffer(*framebuffer)
                    .render_area(vk::Rect2D {
                        offset: vk::Offset2D::default(),
                        extent: self.extent,
                    });
                d.cmd_begin_render_pass(c, &begin, vk::SubpassContents::INLINE);
                d.cmd_bind_pipeline(c, vk::PipelineBindPoint::GRAPHICS, self.tones);
                d.cmd_draw(c, 3, 1, 0, 0);
                for (pipeline, [from, to]) in [self.edge, self.hand].into_iter().zip(strokes[eye]) {
                    if to > from {
                        d.cmd_bind_pipeline(c, vk::PipelineBindPoint::GRAPHICS, pipeline);
                        d.cmd_draw(c, to - from, 1, from, 0);
                    }
                }
                d.cmd_end_render_pass(c);
            }
            stamp(4);
            // The CPU reads the report once the fence says so.
            let report = [vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)];
            d.cmd_pipeline_barrier(
                c,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &report,
                &[],
                &[],
            );
            d.end_command_buffer(c).map_err(err("end room commands"))?;
            d.reset_fences(&[self.fence])
                .map_err(err("reset room fence"))?;
            let commands = [c];
            let submit = [vk::SubmitInfo::default().command_buffers(&commands)];
            d.queue_submit(self.queue, &submit, self.fence)
                .map_err(err("submit room commands"))?;
        }
        self.objects.submitted = true;
        self.frame += 1;
        self.swapchain
            .release_image()
            .map_err(err("release room image"))?;
        self.drawn = Some([left, right]);
        Ok(())
    }
}

/// The «Wireframe» room of one session.
pub(super) struct RoomLayer {
    /// `XR_META_environment_depth` is enabled.
    enabled: bool,
    running: Option<Running>,
    /// Starting or drawing failed: not retried until the requests stop.
    refused: bool,
    idle_frames: u32,
    /// The current frame has a picture to compose.
    shown: bool,
}

impl RoomLayer {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            running: None,
            refused: false,
            idle_frames: 0,
            shown: false,
        }
    }

    /// The room can be shown.
    pub(super) fn available(&self) -> bool {
        self.enabled && !self.refused
    }

    /// Follows this frame's request: starts the sensor, draws, or frees
    /// everything once nothing has asked for a while.
    pub(super) fn update(
        &mut self,
        instance: &xr::Instance,
        session: &xr::Session<xr::Vulkan>,
        vulkan: &VulkanContext,
        format: vk::Format,
        eye: vk::Extent2D,
        request: Option<(RoomTones, RoomScene<'_>)>,
    ) {
        self.shown = false;
        let Some((tones, scene)) = request.filter(|_| self.enabled) else {
            self.idle_frames = self.idle_frames.saturating_add(1);
            if self.idle_frames > IDLE_FRAMES {
                if self.running.take().is_some() {
                    log::info!("room depth stopped");
                }
                self.refused = false;
            }
            return;
        };
        self.idle_frames = 0;
        if self.refused {
            return;
        }
        if self.running.is_none() {
            let start = Instant::now();
            match Running::create(instance, session, vulkan, format, eye) {
                Ok(running) => {
                    log::info!(
                        "room depth started in {} ms, {}x{} per eye",
                        start.elapsed().as_millis(),
                        running.extent.width,
                        running.extent.height
                    );
                    self.running = Some(running);
                }
                Err(error) => {
                    log::warn!("room depth unavailable: {error}");
                    self.refused = true;
                    return;
                }
            }
        }
        // Lost tracking would show walls where there are none.
        if !scene.tracked {
            return;
        }
        if let Some(running) = self.running.as_mut() {
            if let Err(error) = running.draw(instance, tones, &scene) {
                log::warn!("room depth stopped drawing: {error}");
                self.running = None;
                self.refused = true;
                return;
            }
            self.shown = running.drawn.is_some() && tones.opacity() > 0.001;
        }
    }

    /// Both eyes of the picture to compose this frame, over the PC projection
    /// and the camera room, blended by its (premultiplied) alpha.
    pub(super) fn composition(
        &self,
    ) -> Option<[xr::CompositionLayerProjectionView<'_, xr::Vulkan>; 2]> {
        let running = self.running.as_ref().filter(|_| self.shown)?;
        let views = running.drawn?;
        let rect = xr::Rect2Di {
            offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di {
                width: running.extent.width as i32,
                height: running.extent.height as i32,
            },
        };
        Some([0, 1].map(|eye| {
            xr::CompositionLayerProjectionView::new()
                .pose(views[eye].pose)
                .fov(views[eye].fov)
                .sub_image(
                    xr::SwapchainSubImage::new()
                        .swapchain(&running.swapchain)
                        .image_array_index(eye as u32)
                        .image_rect(rect),
                )
        }))
    }
}
