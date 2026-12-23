//! Single-pass present of the decoder's image (plan
//! VIDEO_QUALITY_BITRATE_PLAN.md, VQ-5).
//!
//! The usual path converts every decoded image to a linear `rgba16f` copy and
//! then draws that copy onto the swapchain. [`DirectProgram`] draws the YCbCr
//! image itself, one quad per eye, so the copy is neither written nor read.
//! It applies the same steps: foveation, eye crop and dither. The monitor's
//! layer draws its video with it too, as a single eye.
//!
//! There is no OpenXR and no Android here, so the PC test runs the same code.

use std::io::Cursor;

use ash::vk;

const VERTEX_SPV: &[u8] = include_bytes!("../shaders/present.vert.spv");
const FRAGMENT_SPV: &[u8] = include_bytes!("../shaders/direct_present.frag.spv");
const PUSH_BYTES: usize = 48;
/// A multi-planar image may take several descriptors for one combined image
/// sampler; no known driver takes more than its three planes.
const DESCRIPTORS_PER_IMAGE: u32 = 4;

fn failed(step: &'static str) -> impl FnOnce(vk::Result) -> String {
    move |error| format!("{step}: {error}")
}

/// One eye of the image to draw.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DirectEye {
    /// `u0, v0, u_size, v_size` inside the whole (physical) image.
    pub(crate) src_rect: [f32; 4],
    /// `[center_x, center_y, ratio_x, ratio_y]`; ratios of 1 are linear.
    pub(crate) fov: [f32; 4],
}

/// Where the visible picture lies inside the buffer of the decoder, which may
/// be larger: the UV rectangle of `[x0, x1)`.
pub(crate) fn eye_rect(
    (x0, x1): (i32, i32),
    visible_height: u32,
    physical: (u32, u32),
) -> [f32; 4] {
    let (width, height) = (physical.0.max(1) as f32, physical.1.max(1) as f32);
    [
        x0 as f32 / width,
        0.0,
        (x1 - x0).max(1) as f32 / width,
        visible_height as f32 / height,
    ]
}

unsafe fn create_render_pass(
    device: &ash::Device,
    format: vk::Format,
) -> Result<vk::RenderPass, String> {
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
    let dependency = [vk::SubpassDependency::default()
        .src_subpass(vk::SUBPASS_EXTERNAL)
        .dst_subpass(0)
        .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];
    // SAFETY: plain creation on a live device.
    unsafe {
        device.create_render_pass(
            &vk::RenderPassCreateInfo::default()
                .attachments(&attachments)
                .subpasses(&subpass)
                .dependencies(&dependency),
            None,
        )
    }
    .map_err(failed("create render pass"))
}

/// The layers (one per eye) of every image of one swapchain.
pub(crate) struct DirectTargets {
    device: ash::Device,
    render_pass: vk::RenderPass,
    views: Vec<vk::ImageView>,
    framebuffers: Vec<vk::Framebuffer>,
    layers: usize,
    extent: vk::Extent2D,
    query_pool: vk::QueryPool,
    /// `(ns per tick, valid bits)` when the queue has timestamps.
    timestamp_timing: Option<(f32, u32)>,
    timing_pending: Vec<bool>,
}

impl DirectTargets {
    /// # Safety
    /// `images` are live images of `device` with `layers` layers and
    /// `COLOR_ATTACHMENT` usage and outlive the targets.
    pub(crate) unsafe fn new(
        device: &ash::Device,
        format: vk::Format,
        extent: vk::Extent2D,
        images: &[vk::Image],
        layers: u32,
        timestamp_timing: Option<(f32, u32)>,
    ) -> Result<Self, String> {
        let per_image = layers as usize;
        let mut targets = Self {
            device: device.clone(),
            render_pass: vk::RenderPass::null(),
            views: Vec::with_capacity(images.len() * per_image),
            framebuffers: Vec::with_capacity(images.len() * per_image),
            layers: per_image,
            extent,
            query_pool: vk::QueryPool::null(),
            timestamp_timing: timestamp_timing.filter(|&(_, bits)| bits > 0),
            timing_pending: vec![false; images.len()],
        };
        // SAFETY: plain creation on a live device; on error `targets` drops
        // and destroys what exists so far.
        unsafe {
            targets.render_pass = create_render_pass(device, format)?;
            if targets.timestamp_timing.is_some() {
                targets.query_pool = device
                    .create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(images.len() as u32 * 2),
                        None,
                    )
                    .map_err(failed("create timestamp pool"))?;
            }
            for &image in images {
                for layer in 0..layers {
                    let view = device
                        .create_image_view(
                            &vk::ImageViewCreateInfo::default()
                                .image(image)
                                .view_type(vk::ImageViewType::TYPE_2D)
                                .format(format)
                                .subresource_range(vk::ImageSubresourceRange {
                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                    base_mip_level: 0,
                                    level_count: 1,
                                    base_array_layer: layer,
                                    layer_count: 1,
                                }),
                            None,
                        )
                        .map_err(failed("create eye view"))?;
                    targets.views.push(view);
                    let attachments = [view];
                    let framebuffer = device
                        .create_framebuffer(
                            &vk::FramebufferCreateInfo::default()
                                .render_pass(targets.render_pass)
                                .attachments(&attachments)
                                .width(extent.width)
                                .height(extent.height)
                                .layers(1),
                            None,
                        )
                        .map_err(failed("create eye framebuffer"))?;
                    targets.framebuffers.push(framebuffer);
                }
            }
        }
        Ok(targets)
    }

    /// GPU time of the previous drawing of `slot`, in µs.
    ///
    /// # Safety
    /// The previous submission that used `slot` has completed.
    unsafe fn take_timing(&mut self, slot: usize) -> Option<u32> {
        let (period, bits) = self.timestamp_timing?;
        if !std::mem::take(&mut self.timing_pending[slot]) {
            return None;
        }
        let mut stamps = [0_u64; 2];
        // SAFETY: the queries were written by a completed submission.
        unsafe {
            self.device.get_query_pool_results(
                self.query_pool,
                slot as u32 * 2,
                &mut stamps,
                vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
            )
        }
        .ok()?;
        let mask = if bits >= 64 {
            u64::MAX
        } else {
            (1_u64 << bits) - 1
        };
        let ticks = stamps[1].wrapping_sub(stamps[0]) & mask;
        Some((ticks as f64 * f64::from(period) / 1_000.0).round() as u32)
    }
}

impl Drop for DirectTargets {
    fn drop(&mut self) {
        // SAFETY: the owner waits for the device to be idle first; null
        // handles are ignored.
        unsafe {
            for framebuffer in self.framebuffers.drain(..) {
                self.device.destroy_framebuffer(framebuffer, None);
            }
            for view in self.views.drain(..) {
                self.device.destroy_image_view(view, None);
            }
            self.device.destroy_query_pool(self.query_pool, None);
            self.device.destroy_render_pass(self.render_pass, None);
        }
    }
}

/// The pipeline for one decoder format (its immutable sampler) and one
/// swapchain format. It draws into any [`DirectTargets`] of that format.
pub(crate) struct DirectProgram {
    device: ash::Device,
    render_pass: vk::RenderPass,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    shaders: [vk::ShaderModule; 2],
    pipeline: vk::Pipeline,
    descriptor_pool: vk::DescriptorPool,
    /// One per swapchain image.
    sets: Vec<vk::DescriptorSet>,
}

impl DirectProgram {
    /// # Safety
    /// `sampler` belongs to `device`, carries the YCbCr conversion of the
    /// images to draw and outlives the program.
    pub(crate) unsafe fn new(
        device: &ash::Device,
        format: vk::Format,
        sampler: vk::Sampler,
        slots: u32,
    ) -> Result<Self, String> {
        let mut program = Self {
            device: device.clone(),
            render_pass: vk::RenderPass::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            shaders: [vk::ShaderModule::null(); 2],
            pipeline: vk::Pipeline::null(),
            descriptor_pool: vk::DescriptorPool::null(),
            sets: Vec::new(),
        };
        // SAFETY: as above; on error `program` drops what exists so far.
        unsafe {
            program.render_pass = create_render_pass(device, format)?;
            program.create_layouts(sampler)?;
            program.create_pipeline(format)?;
            let sizes = [vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(slots * DESCRIPTORS_PER_IMAGE)];
            program.descriptor_pool = device
                .create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(slots)
                        .pool_sizes(&sizes),
                    None,
                )
                .map_err(failed("create descriptor pool"))?;
            let layouts = vec![program.set_layout; slots as usize];
            program.sets = device
                .allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(program.descriptor_pool)
                        .set_layouts(&layouts),
                )
                .map_err(failed("allocate descriptor sets"))?;
        }
        Ok(program)
    }

    unsafe fn create_layouts(&mut self, sampler: vk::Sampler) -> Result<(), String> {
        let samplers = [sampler];
        let bindings = [vk::DescriptorSetLayoutBinding::default()
            .binding(0)
            .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
            .descriptor_count(1)
            .stage_flags(vk::ShaderStageFlags::FRAGMENT)
            .immutable_samplers(&samplers)];
        let push = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .size(PUSH_BYTES as u32)];
        // SAFETY: plain creation on a live device (see `new`).
        unsafe {
            self.set_layout = self
                .device
                .create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                    None,
                )
                .map_err(failed("create descriptor set layout"))?;
            let set_layouts = [self.set_layout];
            self.pipeline_layout = self
                .device
                .create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&set_layouts)
                        .push_constant_ranges(&push),
                    None,
                )
                .map_err(failed("create pipeline layout"))?;
        }
        Ok(())
    }

    unsafe fn create_pipeline(&mut self, format: vk::Format) -> Result<(), String> {
        let device = &self.device;
        // SAFETY: plain creation on a live device (see `new`).
        unsafe {
            for (shader, spv) in self.shaders.iter_mut().zip([VERTEX_SPV, FRAGMENT_SPV]) {
                let words = ash::util::read_spv(&mut Cursor::new(spv))
                    .map_err(|error| format!("read SPIR-V: {error}"))?;
                *shader = device
                    .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
                    .map_err(failed("create shader module"))?;
            }
            let entries = [vk::SpecializationMapEntry {
                constant_id: 0,
                offset: 0,
                size: 4,
            }];
            let data = u32::from(crate::ssw_warp::is_srgb(format)).to_le_bytes();
            let spec = vk::SpecializationInfo::default()
                .map_entries(&entries)
                .data(&data);
            let stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(self.shaders[0])
                    .name(c"main"),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(self.shaders[1])
                    .name(c"main")
                    .specialization_info(&spec),
            ];
            let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
            let assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let viewport = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            let raster = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .line_width(1.0);
            let multisample = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let attachment = [vk::PipelineColorBlendAttachmentState::default()
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let blend = vk::PipelineColorBlendStateCreateInfo::default().attachments(&attachment);
            let states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&states);
            self.pipeline = device
                .create_graphics_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::GraphicsPipelineCreateInfo::default()
                        .stages(&stages)
                        .vertex_input_state(&vertex_input)
                        .input_assembly_state(&assembly)
                        .viewport_state(&viewport)
                        .rasterization_state(&raster)
                        .multisample_state(&multisample)
                        .color_blend_state(&blend)
                        .dynamic_state(&dynamic)
                        .layout(self.pipeline_layout)
                        .render_pass(self.render_pass)
                        .subpass(0)],
                    None,
                )
                .map_err(|(_, error)| format!("create graphics pipeline: {error}"))?[0];
        }
        Ok(())
    }

    /// Records `eyes` into swapchain image `slot` of `targets`, leaving it
    /// in `COLOR_ATTACHMENT_OPTIMAL`. Returns the GPU time of the previous
    /// drawing of this slot, in µs.
    ///
    /// # Safety
    /// `command` is recording on a graphics queue; the previous submission
    /// that used `slot` has completed; `view` is made with the conversion of
    /// the program's sampler, and its image is in `SHADER_READ_ONLY_OPTIMAL`
    /// and stays alive until this submission completes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) unsafe fn record(
        &self,
        command: vk::CommandBuffer,
        targets: &mut DirectTargets,
        slot: usize,
        view: vk::ImageView,
        physical: (u32, u32),
        eyes: &[DirectEye],
        dither: bool,
    ) -> Result<Option<u32>, String> {
        let first = slot * targets.layers;
        let (Some(&set), Some(framebuffers)) = (
            self.sets.get(slot),
            targets.framebuffers.get(first..first + targets.layers),
        ) else {
            return Err("swapchain image index is out of range".to_owned());
        };
        if eyes.len() != framebuffers.len() {
            return Err("one picture per layer is needed".to_owned());
        }
        let framebuffers = framebuffers.to_vec();
        let device = &self.device;
        let extent = targets.extent;
        let half_texel = [
            0.5 / physical.0.max(1) as f32,
            0.5 / physical.1.max(1) as f32,
        ];
        // SAFETY: see the function contract.
        unsafe {
            let previous_us = targets.take_timing(slot);
            let image_info = [vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&image_info)],
                &[],
            );
            let query = slot as u32 * 2;
            if targets.timestamp_timing.is_some() {
                device.cmd_reset_query_pool(command, targets.query_pool, query, 2);
                device.cmd_write_timestamp(
                    command,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    targets.query_pool,
                    query,
                );
            }
            let area = vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent,
            };
            for (&eye, framebuffer) in eyes.iter().zip(framebuffers) {
                device.cmd_begin_render_pass(
                    command,
                    &vk::RenderPassBeginInfo::default()
                        .render_pass(targets.render_pass)
                        .framebuffer(framebuffer)
                        .render_area(area),
                    vk::SubpassContents::INLINE,
                );
                device.cmd_bind_pipeline(command, vk::PipelineBindPoint::GRAPHICS, self.pipeline);
                device.cmd_bind_descriptor_sets(
                    command,
                    vk::PipelineBindPoint::GRAPHICS,
                    self.pipeline_layout,
                    0,
                    &[set],
                    &[],
                );
                device.cmd_set_viewport(
                    command,
                    0,
                    &[vk::Viewport {
                        x: 0.0,
                        y: 0.0,
                        width: extent.width as f32,
                        height: extent.height as f32,
                        min_depth: 0.0,
                        max_depth: 1.0,
                    }],
                );
                device.cmd_set_scissor(command, 0, &[area]);
                device.cmd_push_constants(
                    command,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                    0,
                    &push_constants(eye, half_texel, dither),
                );
                device.cmd_draw(command, 6, 1, 0, 0);
                device.cmd_end_render_pass(command);
            }
            if targets.timestamp_timing.is_some() {
                device.cmd_write_timestamp(
                    command,
                    vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                    targets.query_pool,
                    query + 1,
                );
                targets.timing_pending[slot] = true;
            }
            Ok(previous_us)
        }
    }
}

fn push_constants(eye: DirectEye, half_texel: [f32; 2], dither: bool) -> [u8; PUSH_BYTES] {
    let mut bytes = [0_u8; PUSH_BYTES];
    let floats = eye.src_rect.into_iter().chain(eye.fov).chain(half_texel);
    for (index, value) in floats.enumerate() {
        bytes[index * 4..index * 4 + 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes[40..44].copy_from_slice(&u32::from(dither).to_le_bytes());
    bytes
}

impl Drop for DirectProgram {
    fn drop(&mut self) {
        // SAFETY: the owner waits for the device to be idle first; null
        // handles are ignored.
        unsafe {
            self.device
                .destroy_descriptor_pool(self.descriptor_pool, None);
            self.device.destroy_pipeline(self.pipeline, None);
            for shader in self.shaders {
                self.device.destroy_shader_module(shader, None);
            }
            self.device
                .destroy_pipeline_layout(self.pipeline_layout, None);
            self.device
                .destroy_descriptor_set_layout(self.set_layout, None);
            self.device.destroy_render_pass(self.render_pass, None);
        }
    }
}

#[cfg(test)]
#[path = "direct_present_tests.rs"]
mod tests;
