//! The "fine" chroma mode (VQ-2): the compositor writes the exact luminance
//! and mean colour of the frame to two images, and a second pass
//! (`fine_chroma.comp`) turns them into the stream's planes knowing how the
//! headset will interpolate the colour.

use ash::vk;

use super::{create_device_local_nv12_plane, ImportedDmaBufImage};
use crate::device::GpuError;
use crate::GpuDevice;

const NV12_SPV: &[u8] = include_bytes!("../../assets/fine_chroma_nv12.spv");
const P010_SPV: &[u8] = include_bytes!("../../assets/fine_chroma_p010.spv");

/// How much colour detail is added back. 1.0 undoes the headset's blur to first
/// order; a bit more also covers what the codec loses (measured with
/// `tools/video_quality`).
const STRENGTH: f32 = 1.5;

/// Format of both intermediate images, as `fine_chroma.comp` declares them.
const FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

#[repr(C)]
#[derive(Clone, Copy)]
struct Push {
    chroma_size: [u32; 2],
    strength: f32,
}

pub(super) struct FineChroma {
    gpu: GpuDevice,
    /// Linear luminance of the four pixels of each 2x2 block.
    luminance: ImportedDmaBufImage,
    /// Mean colour of each block.
    chroma: ImportedDmaBufImage,
    set_layout: vk::DescriptorSetLayout,
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    p010: bool,
}

impl Drop for FineChroma {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: the owner waits for its submissions before dropping this;
        // null handles (a creation that stopped half way) are ignored.
        unsafe {
            dev.destroy_pipeline(self.pipeline, None);
            dev.destroy_pipeline_layout(self.layout, None);
            dev.destroy_descriptor_pool(self.pool, None);
            dev.destroy_descriptor_set_layout(self.set_layout, None);
        }
    }
}

impl FineChroma {
    /// For a stream of `extent` pixels, 10-bit when `p010`.
    pub(super) fn new(gpu: &GpuDevice, extent: (u32, u32), p010: bool) -> Result<Self, GpuError> {
        let (y_fmt, uv_fmt) = if p010 {
            (vk::Format::R16_UNORM, vk::Format::R16G16_UNORM)
        } else {
            (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM)
        };
        if !gpu.has_storage_image_extended_formats()
            || !gpu.supports_storage_image_format(y_fmt)
            || !gpu.supports_storage_image_format(uv_fmt)
        {
            return Err(GpuError::Invalid(
                "fine chroma: device lacks required storage image format support",
            ));
        }
        let (width, height) = (extent.0 / 2, extent.1 / 2);
        let mut this = Self {
            gpu: gpu.clone(),
            luminance: create_device_local_nv12_plane(gpu, width, height, FORMAT)?,
            chroma: create_device_local_nv12_plane(gpu, width, height, FORMAT)?,
            set_layout: vk::DescriptorSetLayout::null(),
            pool: vk::DescriptorPool::null(),
            set: vk::DescriptorSet::null(),
            layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            p010,
        };
        let dev = &gpu.0.device;
        let bindings: [_; 4] = std::array::from_fn(|binding| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        let sizes = [vk::DescriptorPoolSize::default()
            .ty(vk::DescriptorType::STORAGE_IMAGE)
            .descriptor_count(4)];
        let push = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .size(std::mem::size_of::<Push>() as u32)];
        let spv = if p010 { P010_SPV } else { NV12_SPV };
        let words: Vec<u32> = spv
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        // SAFETY: every create info outlives its call, and `this` frees what was
        // created if a later step fails.
        unsafe {
            this.set_layout = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            this.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = [this.set_layout];
            this.set = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(this.pool)
                    .set_layouts(&layouts),
            )?[0];
            this.layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&layouts)
                    .push_constant_ranges(&push),
                None,
            )?;
            let shader = dev
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(shader)
                .name(c"main");
            let info = vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(this.layout);
            let built = dev.create_compute_pipelines(vk::PipelineCache::null(), &[info], None);
            dev.destroy_shader_module(shader, None);
            this.pipeline = built.map_err(|(_, error)| GpuError::Vulkan(error))?[0];
        }
        Ok(this)
    }

    pub(super) fn fits(&self, extent: (u32, u32), p010: bool) -> bool {
        (self.chroma.width * 2, self.chroma.height * 2) == extent && self.p010 == p010
    }

    /// What the compositor writes instead of the luma and chroma planes.
    pub(super) fn targets(&self) -> [vk::ImageView; 2] {
        [self.luminance.view, self.chroma.view]
    }

    /// Points the second pass at the stream's planes. The previous frame must
    /// have finished on the GPU.
    pub(super) fn set_planes(&self, luma: vk::ImageView, chroma: vk::ImageView) {
        let infos = [self.luminance.view, self.chroma.view, luma, chroma].map(|view| {
            [vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::GENERAL)]
        });
        let writes: [_; 4] = std::array::from_fn(|binding| {
            vk::WriteDescriptorSet::default()
                .dst_set(self.set)
                .dst_binding(binding as u32)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .image_info(&infos[binding])
        });
        // SAFETY: the views are live and nothing pending uses the set.
        unsafe { self.gpu.0.device.update_descriptor_sets(&writes, &[]) };
    }

    fn barrier(&self, cmd: vk::CommandBuffer, ready: bool) {
        let (from, stage, src, dst) = if ready {
            (
                vk::ImageLayout::GENERAL,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::SHADER_WRITE,
                vk::AccessFlags::SHADER_READ,
            )
        } else {
            (
                vk::ImageLayout::UNDEFINED,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::AccessFlags::empty(),
                vk::AccessFlags::SHADER_WRITE,
            )
        };
        let barriers = [&self.luminance, &self.chroma].map(|image| {
            vk::ImageMemoryBarrier::default()
                .image(image.image)
                .old_layout(from)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_access_mask(src)
                .dst_access_mask(dst)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(
                    vk::ImageSubresourceRange::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .level_count(1)
                        .layer_count(1),
                )
        });
        // SAFETY: `cmd` is recording and the images are live.
        unsafe {
            self.gpu.0.device.cmd_pipeline_barrier(
                cmd,
                stage,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &barriers,
            );
        }
    }

    /// Makes the intermediate images writable. Record it before the compositor.
    pub(super) fn begin(&self, cmd: vk::CommandBuffer) {
        self.barrier(cmd, false);
    }

    /// Records the second pass, after the compositor.
    pub(super) fn record(&self, cmd: vk::CommandBuffer) {
        self.barrier(cmd, true);
        let dev = &self.gpu.0.device;
        let push = Push {
            chroma_size: [self.chroma.width, self.chroma.height],
            strength: STRENGTH,
        };
        // SAFETY: `Push` is `repr(C)` with only 4-byte fields; the handles are
        // live and `cmd` is recording.
        unsafe {
            let bytes = std::slice::from_raw_parts(
                (&raw const push).cast::<u8>(),
                std::mem::size_of::<Push>(),
            );
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.layout,
                0,
                &[self.set],
                &[],
            );
            dev.cmd_push_constants(cmd, self.layout, vk::ShaderStageFlags::COMPUTE, 0, bytes);
            dev.cmd_dispatch(
                cmd,
                self.chroma.width.div_ceil(8),
                self.chroma.height.div_ceil(8),
                1,
            );
        }
    }
}
