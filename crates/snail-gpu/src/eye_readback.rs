//! Bounded, synchronous readback of the raw rendered left/right game eye
//! textures (already in sRGB, cropped to `uv_bounds`) for diagnostic HSAA
//! capture (`snail-server --hsaa-record`, plan HSAA-0).
//!
//! Runs after `compose_and_encode_composited_gop` only when an HSAA recording is
//! active (zero GPU overhead when idle). Reuses `spectator_rgba.spv` at `1×1`
//! identity rotation so cropping, V-flip bounds and linear-to-sRGB OETF match
//! the compositor verbatim.

use ash::vk;

use crate::device::{GpuDevice, GpuError};

const SPECTATOR_RGBA_SPV: &[u8] = include_bytes!("../assets/spectator_rgba.spv");

/// Maximum eye width/height accepted by raw eye readback.
pub(crate) const MAX_EYE_READBACK_DIM: u32 = 4_096;

#[repr(C)]
#[derive(Clone, Copy)]
struct EyeReadbackPushConstants {
    bounds: [f32; 4],
    src_fov: [f32; 4],
    out_fov: [f32; 4],
    rot0: [f32; 4],
    rot1: [f32; 4],
    rot2: [f32; 4],
    out_size: [u32; 2],
    src_size: [u32; 2],
    linear_src: u32,
    taps: u32,
}

/// Source descriptor for one eye passed to [`EyeReadback::read`].
#[derive(Clone, Copy)]
pub(crate) struct EyeReadbackSource {
    pub view: vk::ImageView,
    pub tex_size: [u32; 2],
    pub uv_bounds: [f32; 4],
    pub linear_src: bool,
}

/// Staging resources for synchronous raw stereo eye RGB24 readback.
pub(crate) struct EyeReadback {
    gpu: GpuDevice,
    eye_width: u32,
    eye_height: u32,
    dst_images: [vk::Image; 2],
    dst_memories: [vk::DeviceMemory; 2],
    dst_views: [vk::ImageView; 2],
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    sampler: vk::Sampler,
    descriptor_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    descriptor_sets: [vk::DescriptorSet; 2],
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    cmd_pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
}

impl EyeReadback {
    pub(crate) fn new(gpu: &GpuDevice, eye_width: u32, eye_height: u32) -> Result<Self, GpuError> {
        if eye_width == 0
            || eye_height == 0
            || eye_width > MAX_EYE_READBACK_DIM
            || eye_height > MAX_EYE_READBACK_DIM
        {
            return Err(GpuError::Invalid("eye readback extent out of bounds"));
        }
        let dev = &gpu.0.device;
        let mut out = Self {
            gpu: gpu.clone(),
            eye_width,
            eye_height,
            dst_images: [vk::Image::null(); 2],
            dst_memories: [vk::DeviceMemory::null(); 2],
            dst_views: [vk::ImageView::null(); 2],
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            sampler: vk::Sampler::null(),
            descriptor_layout: vk::DescriptorSetLayout::null(),
            descriptor_pool: vk::DescriptorPool::null(),
            descriptor_sets: [vk::DescriptorSet::null(); 2],
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            cmd_pool: vk::CommandPool::null(),
            cmd: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
        };

        let eye_rgba_bytes = u64::from(eye_width) * u64::from(eye_height) * 4;
        // SAFETY: every Vulkan handle created below belongs to `out` and is cleaned
        // up by `Drop` (destroying null handles is a no-op).
        unsafe {
            out.sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;

            let bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE),
            ];
            out.descriptor_layout = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let pool_sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(2),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(2),
            ];
            out.descriptor_pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(2)
                    .pool_sizes(&pool_sizes),
                None,
            )?;
            let set_layouts = [out.descriptor_layout, out.descriptor_layout];
            let sets = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(out.descriptor_pool)
                    .set_layouts(&set_layouts),
            )?;
            out.descriptor_sets = [sets[0], sets[1]];

            let push_range = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .offset(0)
                .size(std::mem::size_of::<EyeReadbackPushConstants>() as u32)];
            let pipeline_set_layouts = [out.descriptor_layout];
            out.pipeline_layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&pipeline_set_layouts)
                    .push_constant_ranges(&push_range),
                None,
            )?;
            let words: Vec<u32> = SPECTATOR_RGBA_SPV
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect();
            let shader = dev
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(shader)
                .name(c"main");
            let cp_info = vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(out.pipeline_layout);
            let pipeline_res =
                dev.create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None);
            dev.destroy_shader_module(shader, None);
            out.pipeline = pipeline_res.map_err(|(_, e)| GpuError::Vulkan(e))?[0];

            let sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            for i in 0..2 {
                let image = dev.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(vk::Format::R8G8B8A8_UNORM)
                        .extent(vk::Extent3D {
                            width: eye_width,
                            height: eye_height,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )?;
                out.dst_images[i] = image;
                let req = dev.get_image_memory_requirements(image);
                let mem_type = gpu
                    .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                    .or_else(|_| {
                        gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty())
                    })?;
                let memory = dev.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(mem_type),
                    None,
                )?;
                out.dst_memories[i] = memory;
                dev.bind_image_memory(image, memory, 0)?;
                out.dst_views[i] = dev.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(vk::Format::R8G8B8A8_UNORM)
                        .subresource_range(sub),
                    None,
                )?;
            }

            out.buffer = dev.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(eye_rgba_bytes * 2)
                    .usage(vk::BufferUsageFlags::TRANSFER_DST)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            )?;
            let buf_req = dev.get_buffer_memory_requirements(out.buffer);
            let coherent =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let buf_mem_type = gpu
                .memory_type(
                    buf_req.memory_type_bits,
                    coherent | vk::MemoryPropertyFlags::HOST_CACHED,
                )
                .or_else(|_| gpu.memory_type(buf_req.memory_type_bits, coherent))?;
            out.memory = dev.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(buf_req.size)
                    .memory_type_index(buf_mem_type),
                None,
            )?;
            dev.bind_buffer_memory(out.buffer, out.memory, 0)?;

            out.cmd_pool = dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.0.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?;
            out.cmd = dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(out.cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            out.fence = dev.create_fence(&vk::FenceCreateInfo::default(), None)?;
        }
        Ok(out)
    }

    pub(crate) const fn extent(&self) -> (u32, u32) {
        (self.eye_width, self.eye_height)
    }

    /// Crops/converts both submitted eye views into sRGB RGB24 side-by-side rows
    /// (`width = 2 * eye_width`, `height = eye_height`) inside `out_sbs_rgb`.
    pub(crate) fn read(
        &mut self,
        left: &EyeReadbackSource,
        right: &EyeReadbackSource,
        out_sbs_rgb: &mut Vec<u8>,
    ) -> Result<(), GpuError> {
        let eye_rgba_bytes = self.eye_width as usize * self.eye_height as usize * 4;
        let _queue = self
            .gpu
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("queue lock poisoned"))?;
        let dev = &self.gpu.0.device;
        let sources = [left, right];
        let sub = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);

        // SAFETY: queue is serialized by `queue_lock`; all descriptor targets and
        // staging buffers remain alive across the fence wait.
        unsafe {
            for (i, src) in sources.iter().enumerate() {
                let src_info = [vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(src.view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let dst_info = [vk::DescriptorImageInfo::default()
                    .image_view(self.dst_views[i])
                    .image_layout(vk::ImageLayout::GENERAL)];
                let writes = [
                    vk::WriteDescriptorSet::default()
                        .dst_set(self.descriptor_sets[i])
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&src_info),
                    vk::WriteDescriptorSet::default()
                        .dst_set(self.descriptor_sets[i])
                        .dst_binding(1)
                        .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                        .image_info(&dst_info),
                ];
                dev.update_descriptor_sets(&writes, &[]);
            }

            dev.reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty())?;
            dev.begin_command_buffer(
                self.cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;

            let to_general = [0, 1].map(|i| {
                vk::ImageMemoryBarrier::default()
                    .image(self.dst_images[i])
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::GENERAL)
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(sub)
            });
            dev.cmd_pipeline_barrier(
                self.cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &to_general,
            );

            dev.cmd_bind_pipeline(self.cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            let gx = self.eye_width.div_ceil(8);
            let gy = self.eye_height.div_ceil(8);
            for (i, src) in sources.iter().enumerate() {
                dev.cmd_bind_descriptor_sets(
                    self.cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.pipeline_layout,
                    0,
                    &[self.descriptor_sets[i]],
                    &[],
                );
                let push = EyeReadbackPushConstants {
                    bounds: src.uv_bounds,
                    src_fov: [-1.0, 1.0, 1.0, -1.0],
                    out_fov: [-1.0, 1.0, 1.0, -1.0],
                    rot0: [1.0, 0.0, 0.0, 0.0],
                    rot1: [0.0, 1.0, 0.0, 0.0],
                    rot2: [0.0, 0.0, 1.0, 0.0],
                    out_size: [self.eye_width, self.eye_height],
                    src_size: src.tex_size,
                    linear_src: u32::from(src.linear_src),
                    taps: 1,
                };
                let push_bytes = std::slice::from_raw_parts(
                    (&push as *const EyeReadbackPushConstants).cast::<u8>(),
                    std::mem::size_of::<EyeReadbackPushConstants>(),
                );
                dev.cmd_push_constants(
                    self.cmd,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    push_bytes,
                );
                dev.cmd_dispatch(self.cmd, gx, gy, 1);
            }

            let to_transfer = [0, 1].map(|i| {
                vk::ImageMemoryBarrier::default()
                    .image(self.dst_images[i])
                    .old_layout(vk::ImageLayout::GENERAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(sub)
            });
            dev.cmd_pipeline_barrier(
                self.cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &to_transfer,
            );

            for i in 0..2 {
                let copy = [vk::BufferImageCopy::default()
                    .buffer_offset((i * eye_rgba_bytes) as u64)
                    .image_subresource(
                        vk::ImageSubresourceLayers::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .layer_count(1),
                    )
                    .image_extent(vk::Extent3D {
                        width: self.eye_width,
                        height: self.eye_height,
                        depth: 1,
                    })];
                dev.cmd_copy_image_to_buffer(
                    self.cmd,
                    self.dst_images[i],
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    self.buffer,
                    &copy,
                );
            }

            let after = [vk::BufferMemoryBarrier::default()
                .buffer(self.buffer)
                .size(vk::WHOLE_SIZE)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)];
            dev.cmd_pipeline_barrier(
                self.cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[],
                &after,
                &[],
            );
            dev.end_command_buffer(self.cmd)?;

            dev.reset_fences(&[self.fence])?;
            let cmds = [self.cmd];
            dev.queue_submit(
                self.gpu.0.queue,
                &[vk::SubmitInfo::default().command_buffers(&cmds)],
                self.fence,
            )?;
            dev.wait_for_fences(&[self.fence], true, 2_000_000_000)?;

            let mapped = dev.map_memory(
                self.memory,
                0,
                (eye_rgba_bytes * 2) as u64,
                vk::MemoryMapFlags::empty(),
            )?;
            let rgba = std::slice::from_raw_parts(mapped.cast::<u8>(), eye_rgba_bytes * 2);
            let ew = self.eye_width as usize;
            let eh = self.eye_height as usize;
            let eye_row_rgba = ew * 4;
            out_sbs_rgb.clear();
            out_sbs_rgb.reserve(2 * ew * eh * 3);
            let left_rgba = &rgba[..eye_rgba_bytes];
            let right_rgba = &rgba[eye_rgba_bytes..];
            for y in 0..eh {
                let lrow = &left_rgba[y * eye_row_rgba..][..eye_row_rgba];
                for px in lrow.as_chunks::<4>().0 {
                    out_sbs_rgb.extend_from_slice(&px[..3]);
                }
                let rrow = &right_rgba[y * eye_row_rgba..][..eye_row_rgba];
                for px in rrow.as_chunks::<4>().0 {
                    out_sbs_rgb.extend_from_slice(&px[..3]);
                }
            }
            dev.unmap_memory(self.memory);
        }
        Ok(())
    }
}

impl Drop for EyeReadback {
    fn drop(&mut self) {
        // SAFETY: `read` waits on `self.fence` before returning, so nothing is in flight.
        unsafe {
            let dev = &self.gpu.0.device;
            dev.destroy_fence(self.fence, None);
            dev.destroy_command_pool(self.cmd_pool, None);
            dev.destroy_pipeline(self.pipeline, None);
            dev.destroy_pipeline_layout(self.pipeline_layout, None);
            dev.destroy_descriptor_pool(self.descriptor_pool, None);
            dev.destroy_descriptor_set_layout(self.descriptor_layout, None);
            dev.destroy_sampler(self.sampler, None);
            dev.destroy_buffer(self.buffer, None);
            dev.free_memory(self.memory, None);
            for i in 0..2 {
                dev.destroy_image_view(self.dst_views[i], None);
                dev.destroy_image(self.dst_images[i], None);
                dev.free_memory(self.dst_memories[i], None);
            }
        }
    }
}
