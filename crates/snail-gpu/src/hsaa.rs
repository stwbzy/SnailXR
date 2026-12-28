//! HSAA on the GPU (plan HSAA-3): runs `assets/hsaa.spv`, the rust-gpu
//! build of `snail_hsaa_kernel::reconstruct`, the same per-pixel function as
//! the CPU reference [`snail_hsaa::Hsaa`]. Source in `tools/hsaa-shader`,
//! rebuilt with `tools/compile_hsaa_shader.sh`.
//!
//! The pieces:
//! - [`HsaaKernel`]: the compute pipeline, shared by the eyes.
//! - [`HsaaEye`]: one eye's state. Its output ping-pongs between two
//!   `rgba16f` images at output size (rgb, accumulated weight in alpha): the
//!   one written this frame is the next frame's history and what the stream
//!   compositor samples 1:1. It reads the render straight from the texture
//!   the game submitted, through a [`SourceRegion`], and records into the
//!   caller's command buffer.
//! - [`StereoHsaa`]: both eyes of the stream (`resample hsaa`), fed from
//!   the compositor's eye images and head pose.
//! - [`GpuHsaa`]: one eye with its own submission, uploading CPU images, for
//!   the lab and the tests against the CPU reference.

use std::ffi::CStr;
use std::io::Cursor;
use std::time::Instant;

use ash::vk;
use snail_hsaa::kernel::{GpuFrame, SourceRegion};
use snail_hsaa::{
    view_params, view_params_with_motion_layout, EyeIntrinsics, EyeView, FrameInput, HsaaConfig,
    Image, MotionGrid, Quat,
};

use crate::device::{GpuDevice, GpuError};
use crate::hsaa_motion::{HsaaMotionEye, HsaaMotionPipelines};
use crate::motion::{create_buffer, Buffer, MappedBuffer, DEVICE, HOST, HOST_READ};

pub(crate) const HSAA_SPV: &[u8] = include_bytes!("../assets/hsaa.spv");
const ENTRY: &CStr = c"hsaa_cs";
/// HSAA fused with the NV12 conversion (plan NQ-8a), one invocation per 2×2
/// block.
const ENTRY_NV12: &CStr = c"nv12::hsaa_nv12_cs";
/// Bytes of the fused kernel's push constants: chroma column, OETF, chroma mode.
const NV12_PUSH_BYTES: u32 = 12;
/// Workgroup side (`threads(8, 8)` in the shader).
pub(crate) const GROUP: u32 = 8;
/// Bytes per block of the motion buffer (`vec4` of `f32`).
pub(crate) const TEXEL: u64 = 16;
/// Format of the output/history images (rgb, weight in alpha).
pub(crate) const OUTPUT_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;
/// Bytes per texel of [`OUTPUT_FORMAT`].
const OUTPUT_TEXEL: u64 = 8;
/// Descriptor types of bindings 0–6 (see the shader's module docs); 5 and 6
/// are the stream's planes, used only by [`ENTRY_NV12`].
const BINDINGS: [vk::DescriptorType; 7] = [
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::SAMPLED_IMAGE,
    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    vk::DescriptorType::STORAGE_IMAGE,
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::STORAGE_IMAGE,
    vk::DescriptorType::STORAGE_IMAGE,
];
/// Largest eye side the kernel accepts, like the CPU reference.
const MAX_DIM: usize = Image::MAX_DIM;

pub(crate) const fn null_buffer() -> Buffer {
    Buffer {
        buffer: vk::Buffer::null(),
        memory: vk::DeviceMemory::null(),
        size: 0,
    }
}

pub(crate) fn destroy_buffer(dev: &ash::Device, b: &Buffer) {
    // SAFETY: callers only destroy buffers no submission uses any more;
    // null handles are no-ops.
    unsafe {
        dev.destroy_buffer(b.buffer, None);
        dev.free_memory(b.memory, None);
    }
}

/// A device-local 2D image with one view.
pub(crate) struct GpuImage {
    pub(crate) image: vk::Image,
    pub(crate) memory: vk::DeviceMemory,
    pub(crate) view: vk::ImageView,
}

impl GpuImage {
    pub(crate) const NULL: Self = Self {
        image: vk::Image::null(),
        memory: vk::DeviceMemory::null(),
        view: vk::ImageView::null(),
    };

    pub(crate) fn new(
        gpu: &GpuDevice,
        (width, height): (u32, u32),
        format: vk::Format,
        usage: vk::ImageUsageFlags,
    ) -> Result<Self, GpuError> {
        let dev = &gpu.0.device;
        let mut this = Self::NULL;
        // SAFETY: every handle is stored in `this` right away and destroyed
        // by `destroy` on the error path; null handles are no-ops there.
        let result = unsafe {
            (|| -> Result<(), GpuError> {
                this.image = dev.create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::TYPE_2D)
                        .format(format)
                        .extent(vk::Extent3D {
                            width,
                            height,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .samples(vk::SampleCountFlags::TYPE_1)
                        .tiling(vk::ImageTiling::OPTIMAL)
                        .usage(usage)
                        .sharing_mode(vk::SharingMode::EXCLUSIVE)
                        .initial_layout(vk::ImageLayout::UNDEFINED),
                    None,
                )?;
                let req = dev.get_image_memory_requirements(this.image);
                let kind =
                    gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
                this.memory = dev.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(kind),
                    None,
                )?;
                dev.bind_image_memory(this.image, this.memory, 0)?;
                this.view = dev.create_image_view(
                    &vk::ImageViewCreateInfo::default()
                        .image(this.image)
                        .view_type(vk::ImageViewType::TYPE_2D)
                        .format(format)
                        .subresource_range(COLOR_RANGE),
                    None,
                )?;
                Ok(())
            })()
        };
        match result {
            Ok(()) => Ok(this),
            Err(error) => {
                this.destroy(dev);
                Err(error)
            }
        }
    }

    pub(crate) fn destroy(&self, dev: &ash::Device) {
        // SAFETY: no submission uses the image any more; null handles are
        // no-ops.
        unsafe {
            dev.destroy_image_view(self.view, None);
            dev.destroy_image(self.image, None);
            dev.free_memory(self.memory, None);
        }
    }
}

const COLOR_RANGE: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 1,
};

pub(crate) fn image_barrier(
    image: vk::Image,
    (old_layout, new_layout): (vk::ImageLayout, vk::ImageLayout),
    (src_access, dst_access): (vk::AccessFlags, vk::AccessFlags),
) -> vk::ImageMemoryBarrier<'static> {
    vk::ImageMemoryBarrier::default()
        .image(image)
        .old_layout(old_layout)
        .new_layout(new_layout)
        .src_access_mask(src_access)
        .dst_access_mask(dst_access)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .subresource_range(COLOR_RANGE)
}

/// The HSAA compute pipeline.
pub(crate) struct HsaaKernel {
    gpu: GpuDevice,
    history_sampler: vk::Sampler,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    /// Null when the device could not build it: callers then compose as usual.
    nv12_pipeline: vk::Pipeline,
}

/// What the fused kernel needs to write the stream's planes, which the eyes'
/// descriptor sets must already point at ([`StereoHsaa::set_planes`]).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Nv12Output {
    /// Whether each eye's reconstruction holds linear light.
    pub linear: [bool; 2],
    /// The compositor's chroma mode (0 = 2×2 mean, 1 = sharp).
    pub chroma_mode: u32,
}

impl HsaaKernel {
    pub(crate) fn new(gpu: &GpuDevice) -> Result<Self, GpuError> {
        if !gpu.has_vulkan_memory_model() {
            return Err(GpuError::Invalid(
                "HSAA: device lacks VK_KHR_vulkan_memory_model (needed by rust-gpu shaders)",
            ));
        }
        if !gpu.has_storage_image_extended_formats() {
            return Err(GpuError::Invalid(
                "HSAA: device lacks shaderStorageImageExtendedFormats",
            ));
        }
        let mut this = Self {
            gpu: gpu.clone(),
            history_sampler: vk::Sampler::null(),
            set_layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipeline: vk::Pipeline::null(),
            nv12_pipeline: vk::Pipeline::null(),
        };
        let dev = &gpu.0.device;
        let bindings: Vec<_> = BINDINGS
            .iter()
            .enumerate()
            .map(|(binding, &ty)| {
                vk::DescriptorSetLayoutBinding::default()
                    .binding(binding as u32)
                    .descriptor_type(ty)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::COMPUTE)
            })
            .collect();
        let words = ash::util::read_spv(&mut Cursor::new(HSAA_SPV))
            .map_err(|_| GpuError::Invalid("HSAA: bad SPIR-V"))?;
        // SAFETY: every created handle is stored in `this` right away, so
        // `Drop` destroys it on any later error; null handles are no-ops.
        unsafe {
            this.history_sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .unnormalized_coordinates(false),
                None,
            )?;
            this.set_layout = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let push = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(NV12_PUSH_BYTES)];
            this.pipeline_layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(std::slice::from_ref(&this.set_layout))
                    .push_constant_ranges(&push),
                None,
            )?;
            let module = dev
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let info = vk::ComputePipelineCreateInfo::default()
                .stage(
                    vk::PipelineShaderStageCreateInfo::default()
                        .stage(vk::ShaderStageFlags::COMPUTE)
                        .module(module)
                        .name(ENTRY),
                )
                .layout(this.pipeline_layout);
            let result = dev.create_compute_pipelines(vk::PipelineCache::null(), &[info], None);
            let nv12 = dev.create_compute_pipelines(
                vk::PipelineCache::null(),
                &[info.stage(info.stage.name(ENTRY_NV12))],
                None,
            );
            dev.destroy_shader_module(module, None);
            match nv12 {
                Ok(p) => this.nv12_pipeline = p[0],
                Err((_, error)) => eprintln!("HSAA: no fused NV12 kernel ({error})"),
            }
            this.pipeline = result.map(|p| p[0]).map_err(|(_, error)| error)?;
        }
        Ok(this)
    }

    /// Records the reconstruction of `eyes` (each prepared for this frame):
    /// motion uploads, one dispatch per eye, and each output image left in
    /// `SHADER_READ_ONLY_OPTIMAL` for compute-shader reads. With `nv12` the
    /// fused kernel also writes the stream's planes (left eye first).
    ///
    /// # Safety
    /// `cmd` is recording on this kernel's device; the eyes and their source
    /// images stay alive until the submission completes, and each source
    /// image is in `SHADER_READ_ONLY_OPTIMAL` when the dispatch runs. With
    /// `nv12`, [`Self::can_write_nv12`] holds and the planes are in `GENERAL`.
    pub(crate) unsafe fn record(
        &self,
        cmd: vk::CommandBuffer,
        eyes: &[&HsaaEye],
        nv12: Option<Nv12Output>,
    ) {
        let dev = &self.gpu.0.device;
        // SAFETY: guaranteed by the caller.
        unsafe {
            for eye in eyes.iter().filter(|e| e.motion_blocks > 0) {
                dev.cmd_copy_buffer(
                    cmd,
                    eye.motion_staging.vk_buffer(),
                    eye.motion.buffer,
                    &[vk::BufferCopy::default().size(eye.motion_blocks as u64 * TEXEL)],
                );
            }
            // The motion uploads before the reads. The image written this
            // frame is rewritten whole, so its old contents (and the reads of
            // it two frames ago) only need ordering; a history image never
            // written yet only needs its layout.
            let memory = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE);
            let mut before = Vec::with_capacity(eyes.len() * 2);
            for e in eyes {
                before.push(image_barrier(
                    e.written().image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
                if e.init_history {
                    before.push(image_barrier(
                        e.images[e.current].image,
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        ),
                        (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_READ),
                    ));
                }
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[memory],
                &[],
                &before,
            );
            let pipeline = if nv12.is_some() {
                self.nv12_pipeline
            } else {
                self.pipeline
            };
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
            for (i, eye) in eyes.iter().enumerate() {
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.pipeline_layout,
                    0,
                    &[eye.sets[eye.current]],
                    &[],
                );
                let (mut w, mut h) = eye.output;
                if let Some(nv12) = nv12 {
                    // One invocation per chroma block.
                    (w, h) = (w / 2, h / 2);
                    let words = [
                        i as u32 * w,
                        u32::from(nv12.linear[i.min(1)]),
                        nv12.chroma_mode,
                    ];
                    dev.cmd_push_constants(
                        cmd,
                        self.pipeline_layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        words.map(u32::to_ne_bytes).as_flattened(),
                    );
                }
                dev.cmd_dispatch(cmd, w.div_ceil(GROUP), h.div_ceil(GROUP), 1);
            }
            let to_read: Vec<_> = eyes
                .iter()
                .map(|e| {
                    image_barrier(
                        e.written().image,
                        (
                            vk::ImageLayout::GENERAL,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        ),
                        (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                    )
                })
                .collect();
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &to_read,
            );
        }
    }
}

impl HsaaKernel {
    /// Whether [`Self::record`] can write the NV12 planes itself.
    pub(crate) fn can_write_nv12(&self) -> bool {
        self.nv12_pipeline != vk::Pipeline::null()
    }
}

impl Drop for HsaaKernel {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: owners drop the kernel only once no submission uses it;
        // null handles are no-ops.
        unsafe {
            dev.destroy_pipeline(self.pipeline, None);
            dev.destroy_pipeline(self.nv12_pipeline, None);
            dev.destroy_pipeline_layout(self.pipeline_layout, None);
            dev.destroy_descriptor_set_layout(self.set_layout, None);
            dev.destroy_sampler(self.history_sampler, None);
        }
    }
}

/// Where one eye's render is: a sampled view of the submitted texture (in
/// `SHADER_READ_ONLY_OPTIMAL`) and the eye's rectangle in it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct EyeSource {
    pub view: vk::ImageView,
    pub region: SourceRegion,
    /// Render size in pixels.
    pub size: (u32, u32),
    /// Full submitted texture size in pixels (for clamped hardware bilinear sampling).
    pub texture_size: (u32, u32),
}

/// The rectangle of an eye submitted with UV `bounds` (`[u0, v0, u1, v1]`,
/// either way round) in a texture of `texture` pixels, and its size; `None`
/// when it is empty or not finite. Bounds snap to whole texels, as the
/// compositor's own extent does.
pub(crate) fn source_region(
    bounds: [f32; 4],
    texture: [u32; 2],
) -> Option<(SourceRegion, (u32, u32))> {
    let axis = |a: f32, b: f32, n: u32| -> Option<(i32, i32, u32)> {
        if !a.is_finite() || !b.is_finite() || n == 0 {
            return None;
        }
        let at = |t: f32| (t.clamp(0.0, 1.0) * n as f32).round() as i32;
        let (pa, pb) = (at(a), at(b));
        let len = pa.abs_diff(pb);
        if len == 0 {
            return None;
        }
        Some(if pb > pa {
            (pa, 1, len)
        } else {
            (pa - 1, -1, len)
        })
    };
    let (x0, step_x, w) = axis(bounds[0], bounds[2], texture[0])?;
    let (y0, step_y, h) = axis(bounds[1], bounds[3], texture[1])?;
    Some((
        SourceRegion {
            x0,
            y0,
            step_x,
            step_y,
        },
        (w, h),
    ))
}

/// One eye's reconstruction state on the GPU.
pub(crate) struct HsaaEye {
    gpu: GpuDevice,
    history_sampler: vk::Sampler,
    output: (u32, u32),
    motion_capacity: usize,
    frame: MappedBuffer,
    motion: Buffer,
    motion_staging: MappedBuffer,
    /// Motion blocks to upload with this frame.
    motion_blocks: usize,
    /// Output/history images; `images[current]` holds the last committed
    /// output, the prepared frame writes the other.
    images: [GpuImage; 2],
    /// Which images are in `SHADER_READ_ONLY_OPTIMAL` (written before, or
    /// initialized); the others are still `UNDEFINED`.
    ready: [bool; 2],
    /// The prepared frame must first move `images[current]` out of
    /// `UNDEFINED` (it is bound as the history even when unused).
    init_history: bool,
    pool: vk::DescriptorPool,
    /// Ping-pong descriptor sets pre-bound for `current == 0` and `current == 1`;
    /// only binding 1 (`source`) is updated per frame.
    sets: [vk::DescriptorSet; 2],
    current: usize,
    previous_view: Option<EyeView>,
    /// Output view of the prepared frame, kept by [`Self::commit`].
    pending_view: Option<EyeView>,
}

impl HsaaEye {
    /// State for an eye of `output` (w, h) pixels. Motion grids of up to one
    /// block per 8×8 output pixels are accepted.
    pub(crate) fn new(kernel: &HsaaKernel, output: (u32, u32)) -> Result<Self, GpuError> {
        let (w, h) = output;
        if w == 0 || h == 0 || w as usize > MAX_DIM || h as usize > MAX_DIM {
            return Err(GpuError::Invalid("HSAA: bad output size"));
        }
        let gpu = &kernel.gpu;
        let motion_capacity = ((w.div_ceil(8) * h.div_ceil(8)) as usize).max(16);
        let mut this = Self {
            gpu: gpu.clone(),
            history_sampler: kernel.history_sampler,
            output,
            motion_capacity,
            frame: MappedBuffer::NULL,
            motion: null_buffer(),
            motion_staging: MappedBuffer::NULL,
            motion_blocks: 0,
            images: [GpuImage::NULL, GpuImage::NULL],
            ready: [false; 2],
            init_history: false,
            pool: vk::DescriptorPool::null(),
            sets: [vk::DescriptorSet::null(); 2],
            current: 0,
            previous_view: None,
            pending_view: None,
        };
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
        let transfer = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        let motion_bytes = motion_capacity as u64 * TEXEL;
        this.frame = MappedBuffer::new(gpu, std::mem::size_of::<GpuFrame>() as u64, storage, HOST)?;
        this.motion = create_buffer(gpu, motion_bytes, storage | transfer, DEVICE)?;
        this.motion_staging =
            MappedBuffer::new(gpu, motion_bytes, vk::BufferUsageFlags::TRANSFER_SRC, HOST)?;
        for image in &mut this.images {
            *image = GpuImage::new(
                gpu,
                output,
                OUTPUT_FORMAT,
                vk::ImageUsageFlags::STORAGE
                    | vk::ImageUsageFlags::SAMPLED
                    | vk::ImageUsageFlags::TRANSFER_SRC,
            )?;
        }
        let dev = &gpu.0.device;
        let sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(4),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(2),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(2),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(6),
        ];
        // SAFETY: handles are stored in `this` right away, so `Drop` frees
        // them on a later error; pre-baked ping-pong descriptors reference only
        // persistent buffers/images owned by `this`.
        unsafe {
            this.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(2)
                    .pool_sizes(&sizes),
                None,
            )?;
            let set_layouts = [kernel.set_layout, kernel.set_layout];
            let allocated = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(this.pool)
                    .set_layouts(&set_layouts),
            )?;
            this.sets = [allocated[0], allocated[1]];

            let buffer = |b: vk::Buffer| {
                [vk::DescriptorBufferInfo::default()
                    .buffer(b)
                    .range(vk::WHOLE_SIZE)]
            };
            let frame_info = buffer(this.frame.vk_buffer());
            let motion_info = buffer(this.motion.buffer);
            let hist0 = [vk::DescriptorImageInfo::default()
                .sampler(this.history_sampler)
                .image_view(this.images[0].view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let hist1 = [vk::DescriptorImageInfo::default()
                .sampler(this.history_sampler)
                .image_view(this.images[1].view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let out0 = [vk::DescriptorImageInfo::default()
                .image_view(this.images[0].view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let out1 = [vk::DescriptorImageInfo::default()
                .image_view(this.images[1].view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let hist_infos = [&hist0, &hist1];
            let out_infos = [&out1, &out0];
            let write = |set: vk::DescriptorSet, binding: u32| {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(binding)
                    .descriptor_type(BINDINGS[binding as usize])
            };
            let mut writes = Vec::with_capacity(8);
            for slot in 0..2 {
                let set = this.sets[slot];
                writes.push(write(set, 0).buffer_info(&frame_info));
                writes.push(write(set, 2).image_info(hist_infos[slot]));
                writes.push(write(set, 3).image_info(out_infos[slot]));
                writes.push(write(set, 4).buffer_info(&motion_info));
            }
            dev.update_descriptor_sets(&writes, &[]);
        }
        Ok(this)
    }

    pub(crate) const fn output(&self) -> (u32, u32) {
        self.output
    }

    /// The image the prepared frame writes (and the compositor samples).
    const fn written(&self) -> &GpuImage {
        &self.images[1 - self.current]
    }

    /// View of [`Self::written`] (`rgba16f`, rgb + weight).
    pub(crate) const fn view(&self) -> vk::ImageView {
        self.written().view
    }

    /// Forgets the history: the next frame starts from the render alone.
    /// Also forgets the image layouts, as after a failed submission.
    pub(crate) fn reset(&mut self) {
        self.previous_view = None;
        self.pending_view = None;
        self.ready = [false; 2];
    }

    /// Writes this frame's parameters, motion and descriptors. The previous
    /// submission that used this eye must have completed.
    pub(crate) fn prepare(
        &mut self,
        config: &HsaaConfig,
        source: &EyeSource,
        render_view: &EyeView,
        output_view: &EyeView,
        motion: Option<&MotionGrid>,
        reset: bool,
    ) -> Result<(), GpuError> {
        let ok = output_view.intrinsics;
        let rk = render_view.intrinsics;
        if (ok.width as u32, ok.height as u32) != self.output
            || (rk.width as u32, rk.height as u32) != source.size
        {
            return Err(GpuError::Invalid("HSAA: frame size differs from the eye"));
        }
        let blocks = motion.map_or(0, |m| {
            let (w, h) = m.grid_size();
            w * h
        });
        if blocks > self.motion_capacity {
            return Err(GpuError::Invalid(
                "HSAA: motion grid finer than 8 px blocks",
            ));
        }
        let params = view_params(
            config,
            render_view,
            output_view,
            self.previous_view.as_ref(),
            motion,
            reset,
        )
        .map_err(|_| GpuError::Invalid("HSAA: invalid frame"))?;
        let frame = GpuFrame {
            params,
            source: source.region,
        };
        self.motion_blocks = 0;
        if let Some(m) = motion {
            let mut words = Vec::with_capacity(blocks * 4);
            for ((v, c), a) in m
                .vectors()
                .iter()
                .zip(m.confidences())
                .zip(m.dilated_activities())
            {
                words.extend_from_slice(&[v[0], v[1], *c, *a]);
            }
            self.motion_staging.write_bytes(f32_bytes(&words))?;
            self.motion_blocks = blocks;
        }
        self.write_descriptors_and_frame(frame, source, output_view)
    }

    /// As [`Self::prepare`], when the motion grid is populated on the GPU in
    /// `self.motion` immediately before this eye dispatches (zero CPU upload).
    pub(crate) fn prepare_with_gpu_motion(
        &mut self,
        config: &HsaaConfig,
        source: &EyeSource,
        render_view: &EyeView,
        output_view: &EyeView,
        gpu_motion: Option<(u32, u32, f32)>,
        reset: bool,
    ) -> Result<(), GpuError> {
        let ok = output_view.intrinsics;
        let rk = render_view.intrinsics;
        if (ok.width as u32, ok.height as u32) != self.output
            || (rk.width as u32, rk.height as u32) != source.size
        {
            return Err(GpuError::Invalid("HSAA: frame size differs from the eye"));
        }
        if let Some((gw, gh, _)) = gpu_motion {
            if gw as usize * gh as usize > self.motion_capacity {
                return Err(GpuError::Invalid(
                    "HSAA: motion grid finer than 8 px blocks",
                ));
            }
        }
        let params = view_params_with_motion_layout(
            config,
            render_view,
            output_view,
            self.previous_view.as_ref(),
            gpu_motion,
            reset,
        )
        .map_err(|_| GpuError::Invalid("HSAA: invalid frame"))?;
        let frame = GpuFrame {
            params,
            source: source.region,
        };
        self.motion_blocks = 0;
        self.write_descriptors_and_frame(frame, source, output_view)
    }

    fn write_descriptors_and_frame(
        &mut self,
        frame: GpuFrame,
        source: &EyeSource,
        output_view: &EyeView,
    ) -> Result<(), GpuError> {
        self.frame.write_bytes(frame_bytes(&frame))?;
        let k = self.current;
        self.init_history = !self.ready[k];
        let source_info = [vk::DescriptorImageInfo::default()
            .image_view(source.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        let write = vk::WriteDescriptorSet::default()
            .dst_set(self.sets[k])
            .dst_binding(1)
            .descriptor_type(BINDINGS[1])
            .image_info(&source_info);
        // SAFETY: `sets[k]` is not in use by a pending submission (caller's
        // contract) and `source.view` is alive until the submission completes.
        unsafe {
            self.gpu
                .0
                .device
                .update_descriptor_sets(std::slice::from_ref(&write), &[])
        };
        self.pending_view = Some(*output_view);
        Ok(())
    }

    /// Keeps the recorded frame as the next history; call once its
    /// submission went through (both images are then in
    /// `SHADER_READ_ONLY_OPTIMAL`).
    pub(crate) fn commit(&mut self) {
        if let Some(view) = self.pending_view.take() {
            self.ready = [true; 2];
            self.current = 1 - self.current;
            self.previous_view = Some(view);
        }
    }
}

impl Drop for HsaaEye {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: owners drop an eye only once no submission uses it; null
        // handles are no-ops.
        unsafe { dev.destroy_descriptor_pool(self.pool, None) };
        for image in &self.images {
            image.destroy(dev);
        }
        self.frame.destroy(dev);
        destroy_buffer(dev, &self.motion);
        self.motion_staging.destroy(dev);
    }
}

/// Per-eye sub-pixel render jitter reported by `snail-vrclient` in
/// [`snail_local_ipc::SubmitEyeMsg`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum EyeJitter {
    #[default]
    None,
    /// Tangent shifts `[d_tan_x, d_tan_y]` applied to `GetProjectionRaw`.
    Projection([f32; 2]),
    /// Sub-pixel quaternion `[qx, qy, qz, qw]` multiplied onto `head` in `WaitGetPoses`.
    Rotation([f32; 4]),
}

impl EyeJitter {
    pub(crate) fn from_submit(msg: &snail_local_ipc::SubmitEyeMsg) -> Self {
        use snail_local_ipc::JitterMode;
        if !msg.is_well_formed() {
            return Self::None;
        }
        match msg.jitter_mode {
            JitterMode::Off => Self::None,
            JitterMode::Projection => Self::Projection([msg.jitter_data[0], msg.jitter_data[1]]),
            JitterMode::Rotation => Self::Rotation(msg.jitter_data),
        }
    }

    pub(crate) const fn is_active(self) -> bool {
        !matches!(self, Self::None)
    }
}

/// Device-local motion buffers produced by [`StereoHsaa`] for the current
/// frame pair, reused by [`crate::GpuMotionEstimator`] (SSW) on the GPU when
/// both run over the same `(previous_q, current_q)` head orientations.
#[derive(Clone, Copy, Debug)]
pub struct HsaaMotionSeed {
    pub(crate) buffers: [vk::Buffer; 2],
    pub(crate) grid_w: u32,
    pub(crate) grid_h: u32,
    pub(crate) block_px: f32,
    pub(crate) output_size: (u32, u32),
    pub(crate) previous_q: Quat,
    pub(crate) current_q: Quat,
}

/// Both eyes of the stream (`resample hsaa`): estimates pre-HSAA scene motion
/// at reduced render resolution and reconstructs the scene eyes the game
/// submitted at the stream's eye size, before the compositor adds fades,
/// overlays and the cursor on top.
pub(crate) struct StereoHsaa {
    kernel: HsaaKernel,
    eyes: [HsaaEye; 2],
    motion_pipelines: HsaaMotionPipelines,
    motion_eyes: [HsaaMotionEye; 2],
    /// Whether each eye's texture decodes to linear light, as last frame.
    linear: [Option<bool>; 2],
    /// Whether sub-pixel jitter was active per eye on the previous frame.
    jitter_active: [Option<bool>; 2],
    /// Seed computed during the latest `prepare`, exposed after `commit`.
    pending_seed: Option<HsaaMotionSeed>,
    committed_seed: Option<HsaaMotionSeed>,
}

impl StereoHsaa {
    /// Both eyes at `output` (w, h) pixels each.
    pub(crate) fn new(gpu: &GpuDevice, output: (u32, u32)) -> Result<Self, GpuError> {
        let kernel = HsaaKernel::new(gpu)?;
        let eyes = [
            HsaaEye::new(&kernel, output)?,
            HsaaEye::new(&kernel, output)?,
        ];
        let motion_pipelines = HsaaMotionPipelines::new(gpu)?;
        let motion_eyes = [
            HsaaMotionEye::new(
                gpu,
                &motion_pipelines,
                kernel.history_sampler,
                output,
                eyes[0].motion.buffer,
            )?,
            HsaaMotionEye::new(
                gpu,
                &motion_pipelines,
                kernel.history_sampler,
                output,
                eyes[1].motion.buffer,
            )?,
        ];
        Ok(Self {
            kernel,
            eyes,
            motion_pipelines,
            motion_eyes,
            linear: [None; 2],
            jitter_active: [None; 2],
            pending_seed: None,
            committed_seed: None,
        })
    }

    /// Eye size the instance was made for.
    pub(crate) const fn output(&self) -> (u32, u32) {
        self.eyes[0].output()
    }

    /// Motion seed produced by the last committed [`StereoHsaa`] dispatch.
    pub(crate) const fn motion_seed(&self) -> Option<HsaaMotionSeed> {
        self.committed_seed
    }

    /// Drops both histories.
    pub(crate) fn reset(&mut self) {
        for eye in &mut self.eyes {
            eye.reset();
        }
        for motion in &mut self.motion_eyes {
            motion.reset_layouts();
        }
        self.linear = [None; 2];
        self.jitter_active = [None; 2];
        self.pending_seed = None;
        self.committed_seed = None;
    }

    /// Prepares both eyes and returns the views the compositor samples
    /// instead of `sources`. `linear[i]` tells whether eye `i`'s texture
    /// decodes to linear light; the output holds the same encoding. `fov`
    /// is each eye's `[tan_left, tan_right, tan_up, tan_down]`,
    /// `orientation` the head pose `[x, y, z, w]` the eyes were rendered
    /// with (the compositor's own parameters), `jitter` the per-eye render
    /// perturbation applied by `snail-vrclient`, and `force_reset` drops both
    /// histories (e.g. after recentering or long frame gaps).
    pub(crate) fn prepare(
        &mut self,
        sources: [EyeSource; 2],
        linear: [bool; 2],
        fov: [[f32; 4]; 2],
        orientation: [f32; 4],
        jitter: [EyeJitter; 2],
        force_reset: bool,
    ) -> Result<[vk::ImageView; 2], GpuError> {
        let q = Quat(orientation).normalized().unwrap_or(Quat::IDENTITY);
        let (ow, oh) = self.output();
        let mut eye_motion: [Option<(u32, u32, f32)>; 2] = [None; 2];
        let mut prev_qs: [Option<Quat>; 2] = [None; 2];
        for (i, (eye, motion_eye)) in self
            .eyes
            .iter_mut()
            .zip(self.motion_eyes.iter_mut())
            .enumerate()
        {
            prev_qs[i] = eye.previous_view.map(|v| v.orientation);
            let [tan_left, tan_right, tan_up, tan_down] = fov[i];
            if !fov[i].iter().all(|t| t.is_finite()) || tan_right <= tan_left || tan_up <= tan_down
            {
                return Err(GpuError::Invalid("HSAA: bad eye frustum"));
            }
            let out_k = EyeIntrinsics {
                tan_left,
                tan_right,
                tan_up,
                tan_down,
                width: ow as usize,
                height: oh as usize,
            };
            let (rw, rh) = sources[i].size;
            let mut render_k = out_k.scaled_to(rw as usize, rh as usize);
            let mut render_q = q;
            match jitter[i] {
                EyeJitter::None => {}
                EyeJitter::Projection([dx, dy]) => {
                    render_k.tan_left += dx;
                    render_k.tan_right += dx;
                    render_k.tan_up -= dy;
                    render_k.tan_down -= dy;
                }
                EyeJitter::Rotation(qj) => {
                    render_q = q * Quat(qj).normalized().unwrap_or(Quat::IDENTITY);
                }
            }
            let is_jittered = jitter[i].is_active();
            let mut eye_cfg = if is_jittered {
                HsaaConfig::live_jittered()
            } else {
                HsaaConfig::live_no_jitter()
            };
            eye_cfg.linear_input = linear[i];
            let reset = force_reset
                || self.linear[i] != Some(linear[i])
                || self.jitter_active[i] != Some(is_jittered);
            let render_view = EyeView::new(render_q, render_k);
            let output_view = EyeView::new(q, out_k);
            let gpu_motion = motion_eye.prepare(
                &sources[i],
                &render_view,
                &output_view,
                eye.previous_view.as_ref(),
                linear[i],
                reset,
            )?;
            eye_motion[i] = gpu_motion;
            eye.prepare_with_gpu_motion(
                &eye_cfg,
                &sources[i],
                &render_view,
                &output_view,
                gpu_motion,
                reset,
            )?;
            self.linear[i] = Some(linear[i]);
            self.jitter_active[i] = Some(is_jittered);
        }
        self.pending_seed = match (eye_motion[0], eye_motion[1], prev_qs[0], prev_qs[1]) {
            (Some((gw, gh, bpx)), Some((gw1, gh1, bpx1)), Some(pq0), Some(pq1))
                if !force_reset
                    && gw == gw1
                    && gh == gh1
                    && (bpx - bpx1).abs() < 1e-4
                    && pq0 == pq1 =>
            {
                Some(HsaaMotionSeed {
                    buffers: [self.eyes[0].motion.buffer, self.eyes[1].motion.buffer],
                    grid_w: gw,
                    grid_h: gh,
                    block_px: bpx,
                    output_size: (ow, oh),
                    previous_q: pq0,
                    current_q: q,
                })
            }
            _ => None,
        };
        Ok([self.eyes[0].view(), self.eyes[1].view()])
    }

    /// Whether [`Self::record`] can also write the NV12 planes.
    pub(crate) fn can_write_nv12(&self) -> bool {
        self.kernel.can_write_nv12()
    }

    /// Points both prepared eyes at the planes the fused kernel writes.
    ///
    /// # Safety
    /// No pending submission uses the eyes, and both views stay alive until
    /// the next one completes.
    pub(crate) unsafe fn set_planes(&mut self, luma: vk::ImageView, chroma: vk::ImageView) {
        let infos = [luma, chroma].map(|view| {
            [vk::DescriptorImageInfo::default()
                .image_view(view)
                .image_layout(vk::ImageLayout::GENERAL)]
        });
        for eye in &self.eyes {
            let writes = [5, 6].map(|binding: u32| {
                vk::WriteDescriptorSet::default()
                    .dst_set(eye.sets[eye.current])
                    .dst_binding(binding)
                    .descriptor_type(BINDINGS[binding as usize])
                    .image_info(&infos[binding as usize - 5])
            });
            // SAFETY: guaranteed by the caller.
            unsafe {
                self.kernel
                    .gpu
                    .0
                    .device
                    .update_descriptor_sets(&writes, &[])
            };
        }
    }

    /// Records both eyes (pre-HSAA motion estimation + HSAA reconstruction).
    ///
    /// # Safety
    /// As [`HsaaKernel::record`], after a successful [`Self::prepare`].
    pub(crate) unsafe fn record(&self, cmd: vk::CommandBuffer, nv12: Option<Nv12Output>) {
        // SAFETY: guaranteed by the caller.
        unsafe {
            self.motion_pipelines
                .record(cmd, &[&self.motion_eyes[0], &self.motion_eyes[1]]);
            self.kernel
                .record(cmd, &[&self.eyes[0], &self.eyes[1]], nv12);
        }
    }

    /// Keeps the recorded frame as both eyes' history.
    pub(crate) fn commit(&mut self) {
        for eye in &mut self.eyes {
            eye.commit();
        }
        for motion in &mut self.motion_eyes {
            motion.commit();
        }
        self.committed_seed = self.pending_seed.take();
    }
}

/// Timing of one [`GpuHsaa::process`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuHsaaTiming {
    /// GPU time of the reconstruction dispatch (timestamp queries), when
    /// the queue supports them.
    pub gpu_ns: Option<u64>,
    /// CPU wall time of the call: upload, submission, wait and readback.
    pub wall_ns: u64,
}

/// A read-back output frame (what the stream compositor samples and the
/// next frame reads as history).
#[derive(Clone, Debug, PartialEq)]
pub struct GpuHsaaOutput {
    pub color: Image,
    /// Accumulated weight per pixel.
    pub weight: Vec<f32>,
}

/// Pixel format of the texture [`GpuHsaa`] uploads the render into.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceFormat {
    /// `R32G32B32A32_SFLOAT`: exact, for comparisons with the CPU.
    #[default]
    Rgba32Float,
    /// `R8G8B8A8_UNORM`: what games usually submit, for timing.
    Rgba8Unorm,
}

impl SourceFormat {
    const fn vk(self) -> vk::Format {
        match self {
            Self::Rgba32Float => vk::Format::R32G32B32A32_SFLOAT,
            Self::Rgba8Unorm => vk::Format::R8G8B8A8_UNORM,
        }
    }

    const fn bytes(self) -> u64 {
        match self {
            Self::Rgba32Float => 16,
            Self::Rgba8Unorm => 4,
        }
    }
}

/// How [`GpuHsaa`] lays the render out in its source texture, like a game
/// submitting both eyes in one texture or upside down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GpuHsaaSource {
    pub format: SourceFormat,
    /// Texture size in pixels.
    pub texture: (u32, u32),
    /// UV rectangle of the render in the texture, `[u0, v0, u1, v1]`; may
    /// run backwards. Must cover exactly the render size in texels.
    pub bounds: [f32; 4],
}

impl GpuHsaaSource {
    /// The render fills the texture, upright.
    pub const fn whole(render: (usize, usize), format: SourceFormat) -> Self {
        Self {
            format,
            texture: (render.0 as u32, render.1 as u32),
            bounds: [0.0, 0.0, 1.0, 1.0],
        }
    }
}

/// One eye with its own synchronous submissions: uploads the render from a
/// CPU [`Image`] into a texture, reconstructs, optionally reads back. For
/// the lab and the tests; the stream uses [`StereoHsaa`].
pub struct GpuHsaa {
    gpu: GpuDevice,
    config: HsaaConfig,
    render: (usize, usize),
    layout: GpuHsaaSource,
    region: SourceRegion,
    eye: HsaaEye,
    kernel: HsaaKernel,
    source: GpuImage,
    staging: Buffer,
    readback: Buffer,
    cmd_pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    timestamps: Option<vk::QueryPool>,
}

impl GpuHsaa {
    /// Reconstruction of `output` (w, h) pixels from renders of `render`
    /// (w, h) uploaded as `RGBA32F`.
    pub fn new(
        gpu: &GpuDevice,
        config: HsaaConfig,
        output: (usize, usize),
        render: (usize, usize),
    ) -> Result<Self, GpuError> {
        Self::with_source(
            gpu,
            config,
            output,
            render,
            GpuHsaaSource::whole(render, SourceFormat::Rgba32Float),
        )
    }

    /// As [`Self::new`], with the render placed in the texture as `layout`
    /// says.
    pub fn with_source(
        gpu: &GpuDevice,
        config: HsaaConfig,
        output: (usize, usize),
        render: (usize, usize),
        layout: GpuHsaaSource,
    ) -> Result<Self, GpuError> {
        if [output.0, output.1, render.0, render.1]
            .iter()
            .any(|&d| d == 0 || d > MAX_DIM)
        {
            return Err(GpuError::Invalid("HSAA: bad image size"));
        }
        let (tw, th) = layout.texture;
        let Some((region, size)) = source_region(layout.bounds, [tw, th]) else {
            return Err(GpuError::Invalid("HSAA: empty source bounds"));
        };
        if size != (render.0 as u32, render.1 as u32) {
            return Err(GpuError::Invalid(
                "HSAA: source bounds do not cover the render",
            ));
        }
        let kernel = HsaaKernel::new(gpu)?;
        let eye = HsaaEye::new(&kernel, (output.0 as u32, output.1 as u32))?;
        let mut this = Self {
            gpu: gpu.clone(),
            config,
            render,
            layout,
            region,
            eye,
            kernel,
            source: GpuImage::NULL,
            staging: null_buffer(),
            readback: null_buffer(),
            cmd_pool: vk::CommandPool::null(),
            cmd: vk::CommandBuffer::null(),
            fence: vk::Fence::null(),
            timestamps: None,
        };
        this.source = GpuImage::new(
            gpu,
            (tw, th),
            layout.format.vk(),
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )?;
        this.staging = create_buffer(
            gpu,
            u64::from(tw) * u64::from(th) * layout.format.bytes(),
            vk::BufferUsageFlags::TRANSFER_SRC,
            HOST,
        )?;
        let pixels = (output.0 * output.1) as u64;
        this.readback = create_buffer(
            gpu,
            pixels * OUTPUT_TEXEL,
            vk::BufferUsageFlags::TRANSFER_DST,
            HOST_READ,
        )?;
        let dev = &gpu.0.device;
        // SAFETY: handles are stored in `this` right away, so `Drop` frees
        // them on a later error.
        unsafe {
            this.cmd_pool = dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.0.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )?;
            this.cmd = dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(this.cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )?[0];
            this.fence = dev.create_fence(&vk::FenceCreateInfo::default(), None)?;
            if gpu.0.timestamp_valid_bits > 0 {
                this.timestamps = Some(
                    dev.create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(2),
                        None,
                    )?,
                );
            }
        }
        Ok(this)
    }

    /// Forgets the history.
    pub fn reset(&mut self) {
        self.eye.reset();
    }

    /// Current tuning.
    pub const fn config(&self) -> &HsaaConfig {
        &self.config
    }

    /// Reconstructs one frame on the GPU and keeps it as the next history.
    /// With `read_back`, also returns the output.
    pub fn process(
        &mut self,
        input: &FrameInput<'_>,
        read_back: bool,
    ) -> Result<(Option<GpuHsaaOutput>, GpuHsaaTiming), GpuError> {
        let start = Instant::now();
        if (input.color.width(), input.color.height()) != self.render {
            return Err(GpuError::Invalid(
                "HSAA: frame size differs from the instance",
            ));
        }
        self.upload(input.color)?;
        let source = EyeSource {
            view: self.source.view,
            region: self.region,
            size: (self.render.0 as u32, self.render.1 as u32),
            texture_size: self.layout.texture,
        };
        self.eye.prepare(
            &self.config,
            &source,
            &input.render_view,
            &input.output_view,
            input.motion,
            input.reset,
        )?;
        let dev = self.gpu.0.device.clone();
        let (ow, oh) = self.eye.output();
        let (tw, th) = self.layout.texture;
        let source_image = self.source.image;
        let (staging, readback) = (self.staging.buffer, self.readback.buffer);
        let output_image = self.eye.written().image;
        let timestamps = self.timestamps;
        let kernel = &self.kernel;
        let eye = &self.eye;
        submit(&self.gpu, self.cmd, self.fence, |cmd| {
            // SAFETY: `cmd` is recording; every resource is owned by `self`
            // and sized for the regions copied.
            unsafe {
                dev.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[image_barrier(
                        source_image,
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        ),
                        (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
                    )],
                );
                dev.cmd_copy_buffer_to_image(
                    cmd,
                    staging,
                    source_image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[vk::BufferImageCopy::default()
                        .image_subresource(vk::ImageSubresourceLayers {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            mip_level: 0,
                            base_array_layer: 0,
                            layer_count: 1,
                        })
                        .image_extent(vk::Extent3D {
                            width: tw,
                            height: th,
                            depth: 1,
                        })],
                );
                dev.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[image_barrier(
                        source_image,
                        (
                            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        ),
                        (
                            vk::AccessFlags::TRANSFER_WRITE,
                            vk::AccessFlags::SHADER_READ,
                        ),
                    )],
                );
                if let Some(pool) = timestamps {
                    dev.cmd_reset_query_pool(cmd, pool, 0, 2);
                    dev.cmd_write_timestamp(cmd, vk::PipelineStageFlags::TOP_OF_PIPE, pool, 0);
                }
                kernel.record(cmd, &[eye], None);
                if let Some(pool) = timestamps {
                    dev.cmd_write_timestamp(cmd, vk::PipelineStageFlags::BOTTOM_OF_PIPE, pool, 1);
                }
                if read_back {
                    dev.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[image_barrier(
                            output_image,
                            (
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            ),
                            (
                                vk::AccessFlags::SHADER_WRITE,
                                vk::AccessFlags::TRANSFER_READ,
                            ),
                        )],
                    );
                    dev.cmd_copy_image_to_buffer(
                        cmd,
                        output_image,
                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        readback,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width: ow,
                                height: oh,
                                depth: 1,
                            })],
                    );
                    // Back to the layout the next frame reads its history in.
                    dev.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::DependencyFlags::empty(),
                        &[vk::MemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .dst_access_mask(vk::AccessFlags::HOST_READ)],
                        &[],
                        &[image_barrier(
                            output_image,
                            (
                                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            ),
                            (vk::AccessFlags::TRANSFER_READ, vk::AccessFlags::SHADER_READ),
                        )],
                    );
                }
            }
        })
        .inspect_err(|_| self.eye.reset())?;
        self.eye.commit();
        let gpu_ns = self.read_timestamps();
        let output = if read_back {
            Some(self.read_output()?)
        } else {
            None
        };
        let timing = GpuHsaaTiming {
            gpu_ns,
            wall_ns: start.elapsed().as_nanos() as u64,
        };
        Ok((output, timing))
    }

    /// Writes the render into the staging buffer laid out as the texture;
    /// texels outside the eye are magenta so leaks would show.
    fn upload(&self, color: &Image) -> Result<(), GpuError> {
        let (tw, th) = self.layout.texture;
        let mut texels = vec![[1.0f32, 0.0, 1.0, 1.0]; (tw * th) as usize];
        let (rw, rh) = self.render;
        for y in 0..rh {
            for x in 0..rw {
                let tx = self.region.texel_x(x as u32) as u32;
                let ty = self.region.texel_y(y as u32) as u32;
                let p = color.pixels()[y * rw + x];
                texels[(ty * tw + tx) as usize] = [p[0], p[1], p[2], 1.0];
            }
        }
        match self.layout.format {
            SourceFormat::Rgba32Float => {
                write_host(&self.gpu, &self.staging, f32_bytes(texels.as_flattened()))
            }
            SourceFormat::Rgba8Unorm => {
                let bytes: Vec<u8> = texels
                    .as_flattened()
                    .iter()
                    .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
                    .collect();
                write_host(&self.gpu, &self.staging, &bytes)
            }
        }
    }

    fn read_output(&self) -> Result<GpuHsaaOutput, GpuError> {
        let (w, h) = self.eye.output();
        let (w, h) = (w as usize, h as usize);
        let pixels = w * h;
        let dev = &self.gpu.0.device;
        let bytes = pixels as u64 * OUTPUT_TEXEL;
        // SAFETY: host-visible memory written by the completed submission
        // (fence waited, transfer→host barrier recorded), mapped for `bytes`.
        let halves: Vec<u16> = unsafe {
            let mapped =
                dev.map_memory(self.readback.memory, 0, bytes, vk::MemoryMapFlags::empty())?;
            let halves = std::slice::from_raw_parts(mapped.cast::<u16>(), pixels * 4).to_vec();
            dev.unmap_memory(self.readback.memory);
            halves
        };
        let mut colors = Vec::with_capacity(pixels);
        let mut weight = Vec::with_capacity(pixels);
        for t in halves.as_chunks::<4>().0 {
            colors.push([f16_to_f32(t[0]), f16_to_f32(t[1]), f16_to_f32(t[2])]);
            weight.push(f16_to_f32(t[3]));
        }
        let color =
            Image::from_vec(w, h, colors).map_err(|_| GpuError::Invalid("HSAA: readback size"))?;
        Ok(GpuHsaaOutput { color, weight })
    }

    fn read_timestamps(&self) -> Option<u64> {
        let pool = self.timestamps?;
        let mut stamps = [0u64; 2];
        // SAFETY: both queries were written by the completed submission.
        unsafe {
            self.gpu
                .0
                .device
                .get_query_pool_results(pool, 0, &mut stamps, vk::QueryResultFlags::TYPE_64)
                .ok()?;
        }
        let bits = self.gpu.0.timestamp_valid_bits.min(64);
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        let ticks = stamps[1].wrapping_sub(stamps[0]) & mask;
        let ns = ticks as f64 * f64::from(self.gpu.0.timestamp_period);
        (ns.is_finite() && ns >= 0.0).then_some(ns as u64)
    }
}

impl Drop for GpuHsaa {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: every submission was waited for, so nothing is pending;
        // destroying null handles is a no-op.
        unsafe {
            if let Some(pool) = self.timestamps {
                dev.destroy_query_pool(pool, None);
            }
            dev.destroy_fence(self.fence, None);
            dev.destroy_command_pool(self.cmd_pool, None);
        }
        self.source.destroy(dev);
        destroy_buffer(dev, &self.staging);
        destroy_buffer(dev, &self.readback);
    }
}

/// Records with `record`, submits and waits for completion.
fn submit(
    gpu: &GpuDevice,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    record: impl FnOnce(vk::CommandBuffer),
) -> Result<(), GpuError> {
    {
        let _queue = gpu
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("queue lock poisoned"))?;
        let dev = &gpu.0.device;
        // SAFETY: the queue is serialized by `queue_lock`; the previous use
        // of the command buffer completed (every submit waits).
        unsafe {
            dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())?;
            dev.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )?;
            record(cmd);
            dev.end_command_buffer(cmd)?;
            dev.reset_fences(&[fence])?;
            let cmds = [cmd];
            dev.queue_submit(
                gpu.0.queue,
                &[vk::SubmitInfo::default().command_buffers(&cmds)],
                fence,
            )?;
        }
    }
    // SAFETY: the fence belongs to the caller.
    unsafe {
        gpu.0
            .device
            .wait_for_fences(&[fence], true, 5_000_000_000)?;
    }
    Ok(())
}

pub(crate) fn write_host(gpu: &GpuDevice, buffer: &Buffer, bytes: &[u8]) -> Result<(), GpuError> {
    let len = bytes.len() as u64;
    if len > buffer.size {
        return Err(GpuError::Invalid("HSAA: host write too large"));
    }
    let dev = &gpu.0.device;
    // SAFETY: host-visible coherent memory, not in use by the GPU (callers
    // write between waited submissions), mapped for exactly `len` bytes.
    unsafe {
        let mapped = dev.map_memory(buffer.memory, 0, len.max(4), vk::MemoryMapFlags::empty())?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), mapped.cast::<u8>(), bytes.len());
        dev.unmap_memory(buffer.memory);
    }
    Ok(())
}

fn frame_bytes(frame: &GpuFrame) -> &[u8] {
    // SAFETY: `GpuFrame` is `repr(C)` with only 4-byte `f32`/`u32`/`i32`
    // fields (no padding, see `frame_matches_the_shader_layout`); the slice
    // covers it.
    unsafe {
        std::slice::from_raw_parts(
            (frame as *const GpuFrame).cast::<u8>(),
            std::mem::size_of::<GpuFrame>(),
        )
    }
}

fn f32_bytes(words: &[f32]) -> &[u8] {
    // SAFETY: f32 has no padding; the slice is valid for its byte length.
    unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u8>(), std::mem::size_of_val(words)) }
}

/// IEEE 754 half → single precision.
fn f16_to_f32(h: u16) -> f32 {
    let sign = u32::from(h >> 15) << 31;
    let exp = u32::from((h >> 10) & 0x1f);
    let mant = u32::from(h & 0x3ff);
    let bits = match (exp, mant) {
        (0, 0) => sign,
        (0, m) => {
            // Subnormal: value = m · 2⁻²⁴.
            let v = m as f32 * f32::from_bits(0x3380_0000);
            return if sign != 0 { -v } else { v };
        }
        (0x1f, m) => sign | 0x7f80_0000 | (m << 13),
        (e, m) => sign | ((e + 112) << 23) | (m << 13),
    };
    f32::from_bits(bits)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shader's parameter block is `Params` (60 four-byte members) plus
    /// the 4-member `SourceRegion` (offsets 0..=252 in `spirv-dis
    /// assets/hsaa.spv`), so the host struct must be too.
    #[test]
    fn frame_matches_the_shader_layout() {
        assert_eq!(std::mem::size_of::<snail_hsaa::kernel::Params>(), 240);
        assert_eq!(std::mem::size_of::<GpuFrame>(), 256);
        assert_eq!(std::mem::align_of::<GpuFrame>(), 4);
    }

    #[test]
    fn source_regions_follow_the_uv_bounds() {
        // Left half of a side-by-side texture.
        let (r, size) = source_region([0.0, 0.0, 0.5, 1.0], [200, 90]).unwrap();
        assert_eq!(size, (100, 90));
        assert_eq!((r.x0, r.y0, r.step_x, r.step_y), (0, 0, 1, 1));
        // Right half, upside down: render row 0 is the texture's last row.
        let (r, size) = source_region([0.5, 1.0, 1.0, 0.0], [200, 90]).unwrap();
        assert_eq!(size, (100, 90));
        assert_eq!((r.x0, r.y0, r.step_x, r.step_y), (100, 89, 1, -1));
        assert_eq!(r.texel_y(89), 0);
        // Empty or broken bounds.
        assert!(source_region([0.3, 0.0, 0.3, 1.0], [200, 90]).is_none());
        assert!(source_region([f32::NAN, 0.0, 1.0, 1.0], [200, 90]).is_none());
    }

    #[test]
    fn half_floats_decode() {
        assert_eq!(f16_to_f32(0x0000), 0.0);
        assert_eq!(f16_to_f32(0x3c00), 1.0);
        assert_eq!(f16_to_f32(0xc000), -2.0);
        assert_eq!(f16_to_f32(0x3800), 0.5);
        assert!((f16_to_f32(0x0001) - 5.960_464_5e-8).abs() < 1e-12);
        assert!(f16_to_f32(0x7c00).is_infinite());
    }
}

#[cfg(test)]
mod gpu_tests {
    use super::*;
    use snail_hsaa::{jitter_tangents, psnr, Hsaa, JitterSequence};

    fn gpu() -> Option<GpuDevice> {
        let software = std::env::var("SNAILXR_GPU_TEST_SOFTWARE").is_ok_and(|v| v == "1");
        match GpuDevice::create_compute_test(software) {
            Ok(gpu) if gpu.has_vulkan_memory_model() => Some(gpu),
            Ok(gpu) => {
                eprintln!("SKIP: {} lacks VK_KHR_vulkan_memory_model", gpu.name());
                None
            }
            Err(error) => {
                eprintln!(
                    "SKIP: no Vulkan device ({error}); SNAILXR_GPU_TEST_SOFTWARE=1 allows lavapipe"
                );
                None
            }
        }
    }

    /// Fine stripes plus a square that moves `shift` pixels right.
    fn scene(k: EyeIntrinsics, q: Quat, shift: f32) -> Image {
        Image::from_fn(k.width, k.height, |x, y| {
            let r = k.ray(x as f32 + 0.5, y as f32 + 0.5);
            let d = q.rotate(r);
            let (u, v) = (d[0] / -d[2], d[1] / -d[2]);
            let s = ((u * 90.0 + v * 30.0).sin() * 0.5 + 0.5).powf(1.5);
            let sq = (u * 4.0 - shift * 0.05).abs() < 0.6 && v.abs() < 0.3;
            if sq {
                [0.9, 0.3 + 0.2 * (v * 60.0).sin(), 0.2]
            } else {
                [s, 0.5 * s + 0.2, 1.0 - s]
            }
        })
        .unwrap()
    }

    fn max_abs_diff(a: &Image, b: &Image) -> f32 {
        a.pixels()
            .iter()
            .zip(b.pixels())
            .flat_map(|(a, b)| (0..3).map(move |i| (a[i] - b[i]).abs()))
            .fold(0.0f32, f32::max)
    }

    /// 12 frames with jitter, a head turn, motion with varying confidence,
    /// frames without motion and a reset, from a render that sits in the
    /// texture as `layout` says. GPU history and output image vs the CPU.
    fn compare_with_the_cpu_config(
        config: HsaaConfig,
        render_size: (usize, usize),
        layout: impl Fn((usize, usize)) -> GpuHsaaSource,
    ) {
        let Some(gpu) = gpu() else { return };
        let out_k = EyeIntrinsics::symmetric(0.5, 120, 104);
        let render_k = out_k.scaled_to(render_size.0, render_size.1);
        let mut cpu = Hsaa::new(config);
        let mut gpu_hsaa =
            GpuHsaa::with_source(&gpu, config, (120, 104), render_size, layout(render_size))
                .unwrap();
        let mut seq = JitterSequence::new(config.jitter_phases.max(1));
        let grid = |f: u32| {
            // 15×13 blocks of 8 px; the middle band "moves".
            let (gw, gh) = (15, 13);
            let vectors = (0..gw * gh)
                .map(|i| {
                    if (i / gw) % 13 >= 5 && (i / gw) % 13 <= 7 {
                        [1.5, -0.5 * (f % 3) as f32]
                    } else {
                        [0.0, 0.0]
                    }
                })
                .collect();
            let conf = (0..gw * gh).map(|i| (i % 7) as f32 / 6.0).collect();
            MotionGrid::new(gw, gh, 8.0, vectors, conf).unwrap()
        };
        let mut worst = f64::INFINITY;
        for f in 0..12u32 {
            let q = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.004 * f as f32);
            let rk = if config.jitter_phases > 1 {
                jitter_tangents(render_k, seq.advance())
            } else {
                render_k
            };
            let img = scene(rk, q, f as f32);
            let m = grid(f);
            let input = FrameInput {
                color: &img,
                render_view: EyeView::new(q, rk),
                output_view: EyeView::new(q, out_k),
                motion: (f % 4 != 3).then_some(&m),
                reset: f == 6,
            };
            let c = cpu.process(&input).unwrap().clone();
            let (g, _) = gpu_hsaa.process(&input, true).unwrap();
            let g = g.unwrap();
            let db = psnr(&g.color, &c);
            let max_diff = max_abs_diff(&g.color, &c);
            let changed = g
                .color
                .pixels()
                .iter()
                .zip(c.pixels())
                .filter(|(a, b)| a != b)
                .count();
            eprintln!(
                "frame {f}: GPU vs CPU {db:.1} dB, max |Δ| {max_diff:.2e}, {changed} of {} pixels differ",
                c.pixels().len()
            );
            worst = worst.min(db);
            // Both keep the history in half precision, and the GPU samples the
            // history with hardware `VK_FILTER_LINEAR` whose sub-texel weights
            // are quantized to ~8-bit fixed point (`subTexelPrecisionBits`,
            // ~1/256) whereas the CPU evaluates `f32` bilinear weights.
            assert!(max_diff < 1.2e-2, "frame {f}: max |Δ| {max_diff}");
        }
        assert!(worst > 55.0, "worst {worst:.1} dB");
    }

    fn compare_with_the_cpu(layout: impl Fn((usize, usize)) -> GpuHsaaSource) {
        compare_with_the_cpu_config(HsaaConfig::default(), (48, 42), layout);
    }

    #[test]
    fn gpu_matches_the_cpu_reference() {
        compare_with_the_cpu(|render| GpuHsaaSource::whole(render, SourceFormat::Rgba32Float));
    }

    #[test]
    fn gpu_matches_cpu_with_live_no_jitter_and_linear() {
        let cfg = HsaaConfig {
            linear_input: true,
            ..HsaaConfig::live_no_jitter()
        };
        compare_with_the_cpu_config(cfg, (47, 41), |render| {
            GpuHsaaSource::whole(render, SourceFormat::Rgba32Float)
        });
    }

    /// The right eye of a side-by-side texture with a margin, upside down:
    /// the kernel must read exactly the render's texels.
    #[test]
    fn gpu_reads_a_flipped_eye_out_of_a_shared_texture() {
        compare_with_the_cpu(|(rw, rh)| {
            let (tw, th) = (2 * rw as u32 + 6, rh as u32 + 4);
            let (u0, u1) = (
                (rw as f32 + 4.0) / tw as f32,
                (2.0 * rw as f32 + 4.0) / tw as f32,
            );
            let (v_top, v_bottom) = (1.0 / th as f32, (rh as f32 + 1.0) / th as f32);
            GpuHsaaSource {
                format: SourceFormat::Rgba32Float,
                texture: (tw, th),
                bounds: [u0, v_bottom, u1, v_top],
            }
        });
    }

    /// Dispatch time at the Quest 3S stream size (two eyes of 1600×1792)
    /// for render scales of 20, 35, 50, 70 and 100 % per axis, from `RGBA8` renders
    /// as games submit them.
    /// `cargo test -p snail-gpu --release -- --ignored hsaa_gpu_time --nocapture`
    #[test]
    #[ignore = "timing; run on the target GPU"]
    fn hsaa_gpu_time() {
        let Some(gpu) = gpu() else { return };
        eprintln!("device {}", gpu.name());
        let (ow, oh) = (1600usize, 1792usize);
        let out_k = EyeIntrinsics::symmetric(1.0, ow, oh);
        for scale in [0.20f32, 0.35, 0.50, 0.70, 1.00] {
            let (rw, rh) = (
                (ow as f32 * scale).round() as usize,
                (oh as f32 * scale).round() as usize,
            );
            let render_k = out_k.scaled_to(rw, rh);
            let img = scene(render_k, Quat::IDENTITY, 0.0);
            let source = GpuHsaaSource::whole((rw, rh), SourceFormat::Rgba8Unorm);
            let mut eyes = [
                GpuHsaa::with_source(&gpu, HsaaConfig::default(), (ow, oh), (rw, rh), source)
                    .unwrap(),
                GpuHsaa::with_source(&gpu, HsaaConfig::default(), (ow, oh), (rw, rh), source)
                    .unwrap(),
            ];
            for motion in [false, true] {
                let m = MotionGrid::new(
                    ow.div_ceil(16),
                    oh.div_ceil(16),
                    16.0,
                    vec![[0.0, 0.0]; ow.div_ceil(16) * oh.div_ceil(16)],
                    vec![1.0; ow.div_ceil(16) * oh.div_ceil(16)],
                )
                .unwrap();
                let mut times = Vec::new();
                for f in 0..72 {
                    let mut frame_ns = 0u64;
                    for eye in &mut eyes {
                        let input = FrameInput {
                            color: &img,
                            render_view: EyeView::new(Quat::IDENTITY, render_k),
                            output_view: EyeView::new(Quat::IDENTITY, out_k),
                            motion: motion.then_some(&m),
                            reset: false,
                        };
                        let (_, t) = eye.process(&input, false).unwrap();
                        frame_ns += t.gpu_ns.unwrap_or(t.wall_ns);
                    }
                    if f >= 8 {
                        times.push(frame_ns as f64 / 1e6);
                    }
                }
                times.sort_by(f64::total_cmp);
                eprintln!(
                    "{:.0}% ({rw}×{rh} → 2×{ow}×{oh}, motion {motion}): best {:.2} ms, median {:.2} ms (both eyes)",
                    scale * 100.0,
                    times[0],
                    times[times.len() / 2]
                );
            }
        }
    }

    struct GpuPowerSensor {
        energy_path: Option<std::path::PathBuf>,
        power_avg_path: Option<std::path::PathBuf>,
        power_max_path: Option<std::path::PathBuf>,
        freq_path: Option<std::path::PathBuf>,
    }

    impl GpuPowerSensor {
        fn read_u64(path: &std::path::Path) -> Option<u64> {
            std::fs::read_to_string(path).ok()?.trim().parse().ok()
        }

        fn discover() -> Option<Self> {
            let drm = std::fs::read_dir("/sys/class/drm").ok()?;
            for entry in drm.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with("card") || name.contains('-') {
                    continue;
                }
                let card_dir = entry.path();
                let hwmon_root = card_dir.join("device/hwmon");
                let Ok(hwmons) = std::fs::read_dir(&hwmon_root) else {
                    continue;
                };
                for hw in hwmons.flatten() {
                    let hw_path = hw.path();
                    let energy_path = hw_path.join("energy1_input");
                    let power_avg_path = hw_path.join("power1_average");
                    let has_energy = Self::read_u64(&energy_path).is_some();
                    let has_power = Self::read_u64(&power_avg_path).is_some();
                    if !has_energy && !has_power {
                        continue;
                    }
                    let power_max_path = hw_path.join("power1_max");
                    let freq_candidates = [
                        card_dir.join("gt_act_freq_mhz"),
                        card_dir.join("gt/gt0/rps_act_freq_mhz"),
                    ];
                    let freq_path = freq_candidates
                        .into_iter()
                        .find(|p| Self::read_u64(p).is_some());
                    return Some(Self {
                        energy_path: has_energy.then_some(energy_path),
                        power_avg_path: has_power.then_some(power_avg_path),
                        power_max_path: Self::read_u64(&power_max_path)
                            .is_some()
                            .then_some(power_max_path),
                        freq_path,
                    });
                }
            }
            None
        }

        fn power_limit_w(&self) -> Option<f64> {
            self.power_max_path
                .as_deref()
                .and_then(Self::read_u64)
                .map(|uw| uw as f64 / 1e6)
        }

        fn gt_act_freq_mhz(&self) -> Option<u64> {
            self.freq_path.as_deref().and_then(Self::read_u64)
        }

        fn measure_watts_during<R>(&self, f: impl FnOnce() -> R) -> (R, Option<f64>) {
            if let Some(ep) = self.energy_path.as_deref() {
                let e0 = Self::read_u64(ep);
                let t0 = std::time::Instant::now();
                let res = f();
                let dt = t0.elapsed().as_secs_f64();
                let e1 = Self::read_u64(ep);
                let watts = match (e0, e1) {
                    (Some(a), Some(b)) if b >= a && dt > 0.0 => Some((b - a) as f64 / (dt * 1e6)),
                    _ => None,
                };
                return (res, watts);
            }
            if let Some(pp) = self.power_avg_path.as_deref() {
                let p0 = Self::read_u64(pp);
                let res = f();
                let p1 = Self::read_u64(pp);
                let watts = match (p0, p1) {
                    (Some(a), Some(b)) => Some((a + b) as f64 / 2e6),
                    (Some(a), None) | (None, Some(a)) => Some(a as f64 / 1e6),
                    (None, None) => None,
                };
                return (res, watts);
            }
            (f(), None)
        }
    }

    /// End-to-end GPU time and 72 Hz real power draw (`ΔW`) of `StereoHsaa`
    /// (pre-HSAA motion estimation + dilation + HSAA reconstruction for both
    /// eyes at `2×1600×1792`), across scales `20, 35, 50, 70, 100 %`, matching
    /// the compositor command buffer path without CPU readback.
    /// `cargo test -p snail-gpu --release -- --ignored hsaa_stereo_with_motion_gpu_time --nocapture`
    #[test]
    #[ignore = "timing; run on the target GPU"]
    fn hsaa_stereo_with_motion_gpu_time() {
        let Some(gpu) = gpu() else { return };
        if gpu.0.timestamp_valid_bits == 0 {
            eprintln!("SKIP: GPU has no timestamp queries");
            return;
        }
        eprintln!("device {}", gpu.name());
        let sensor = GpuPowerSensor::discover();
        let idle_w = sensor.as_ref().and_then(|s| {
            let ((), w) = s.measure_watts_during(|| {
                std::thread::sleep(std::time::Duration::from_millis(500));
            });
            let limit = s
                .power_limit_w()
                .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1} W"));
            let mhz = s
                .gt_act_freq_mhz()
                .map_or_else(|| "n/a".to_owned(), |v| format!("{v} MHz"));
            let w_str = w.map_or_else(|| "n/a".to_owned(), |v| format!("{v:.2} W"));
            eprintln!("power baseline (0.5 s idle): {w_str}, limit {limit}, gt_act {mhz}");
            w
        });

        let (ow, oh) = (1600u32, 1792u32);
        let fov = [[-1.0, 1.0, 1.0, -1.0], [-1.0, 1.0, 1.0, -1.0]];
        let dev = &gpu.0.device;
        let cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.0.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .unwrap()
        };
        let cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0]
        };
        let fence = unsafe {
            dev.create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap()
        };
        let query_pool = unsafe {
            dev.create_query_pool(
                &vk::QueryPoolCreateInfo::default()
                    .query_type(vk::QueryType::TIMESTAMP)
                    .query_count(3),
                None,
            )
            .unwrap()
        };
        let bits = gpu.0.timestamp_valid_bits.min(64);
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };

        for scale in [0.20f32, 0.35, 0.50, 0.70, 1.00] {
            let rw = (ow as f32 * scale).round() as usize;
            let rh = (oh as f32 * scale).round() as usize;
            let mut stereo = StereoHsaa::new(&gpu, (ow, oh)).unwrap();
            let k = EyeIntrinsics::symmetric(1.0, rw, rh);
            let mut imgs = Vec::with_capacity(2);
            let mut stgs = Vec::with_capacity(2);
            for shift in [0.0f32, 4.0] {
                let img = scene(k, Quat::IDENTITY, shift);
                let src = GpuImage::new(
                    &gpu,
                    (rw as u32, rh as u32),
                    SourceFormat::Rgba8Unorm.vk(),
                    vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
                )
                .unwrap();
                let stg = create_buffer(
                    &gpu,
                    (rw * rh * 4) as u64,
                    vk::BufferUsageFlags::TRANSFER_SRC,
                    HOST,
                )
                .unwrap();
                let bytes: Vec<u8> = img
                    .pixels()
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 1.0])
                    .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
                    .collect();
                write_host(&gpu, &stg, &bytes).unwrap();
                submit(&gpu, cmd, fence, |c| unsafe {
                    dev.cmd_pipeline_barrier(
                        c,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[image_barrier(
                            src.image,
                            (
                                vk::ImageLayout::UNDEFINED,
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            ),
                            (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
                        )],
                    );
                    dev.cmd_copy_buffer_to_image(
                        c,
                        stg.buffer,
                        src.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width: rw as u32,
                                height: rh as u32,
                                depth: 1,
                            })],
                    );
                    dev.cmd_pipeline_barrier(
                        c,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[image_barrier(
                            src.image,
                            (
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            ),
                            (
                                vk::AccessFlags::TRANSFER_WRITE,
                                vk::AccessFlags::SHADER_READ,
                            ),
                        )],
                    );
                })
                .unwrap();
                imgs.push(src);
                stgs.push(stg);
            }

            let run_step = |stereo: &mut StereoHsaa,
                            f: usize,
                            moving: bool,
                            reset: bool|
             -> (f64, f64, f64) {
                let idx = if moving { f % 2 } else { 0 };
                let src_eye = EyeSource {
                    view: imgs[idx].view,
                    region: SourceRegion::WHOLE,
                    size: (rw as u32, rh as u32),
                    texture_size: (rw as u32, rh as u32),
                };
                let q = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.002 * f as f32).0;
                stereo
                    .prepare(
                        [src_eye, src_eye],
                        [false, false],
                        fov,
                        q,
                        [EyeJitter::None; 2],
                        reset,
                    )
                    .unwrap();
                submit(&gpu, cmd, fence, |c| unsafe {
                    dev.cmd_reset_query_pool(c, query_pool, 0, 3);
                    dev.cmd_write_timestamp(c, vk::PipelineStageFlags::TOP_OF_PIPE, query_pool, 0);
                    stereo
                        .motion_pipelines
                        .record(c, &[&stereo.motion_eyes[0], &stereo.motion_eyes[1]]);
                    dev.cmd_write_timestamp(
                        c,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        query_pool,
                        1,
                    );
                    stereo
                        .kernel
                        .record(c, &[&stereo.eyes[0], &stereo.eyes[1]], None);
                    dev.cmd_write_timestamp(
                        c,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        query_pool,
                        2,
                    );
                })
                .unwrap();
                stereo.commit();
                let mut stamps = [0u64; 3];
                unsafe {
                    dev.get_query_pool_results(
                        query_pool,
                        0,
                        &mut stamps,
                        vk::QueryResultFlags::TYPE_64,
                    )
                    .unwrap();
                }
                let ns_per_tick = f64::from(gpu.0.timestamp_period);
                let m_ms = ((stamps[1].wrapping_sub(stamps[0]) & mask) as f64 * ns_per_tick) / 1e6;
                let h_ms = ((stamps[2].wrapping_sub(stamps[1]) & mask) as f64 * ns_per_tick) / 1e6;
                let t_ms = ((stamps[2].wrapping_sub(stamps[0]) & mask) as f64 * ns_per_tick) / 1e6;
                (m_ms, h_ms, t_ms)
            };

            for (label, moving) in [("static", false), ("moving", true)] {
                stereo.reset();
                let mut motion_times = Vec::new();
                let mut hsaa_times = Vec::new();
                let mut total_times = Vec::new();
                for f in 0..72usize {
                    let (m_ms, h_ms, t_ms) = run_step(&mut stereo, f, moving, f == 0);
                    if f >= 8 {
                        motion_times.push(m_ms);
                        hsaa_times.push(h_ms);
                        total_times.push(t_ms);
                    }
                }
                for s in [&mut motion_times, &mut hsaa_times, &mut total_times] {
                    s.sort_by(f64::total_cmp);
                }
                let mid = total_times.len() / 2;
                eprintln!(
                    "{:.0}% ({rw}×{rh} → 2×{ow}×{oh}, {label}): motion best {:.2} / med {:.2} ms, hsaa best {:.2} / med {:.2} ms, total best {:.2} / med {:.2} ms",
                    scale * 100.0,
                    motion_times[0],
                    motion_times[mid],
                    hsaa_times[0],
                    hsaa_times[mid],
                    total_times[0],
                    total_times[mid]
                );
            }

            if let Some(sensor) = sensor.as_ref() {
                stereo.reset();
                let frame_period = std::time::Duration::from_secs_f64(1.0 / 72.0);
                let (_, power_w) = sensor.measure_watts_during(|| {
                    let start = std::time::Instant::now();
                    for f in 0..72usize {
                        let _ = run_step(&mut stereo, f, false, f == 0);
                        let next_deadline = start + frame_period.saturating_mul((f + 1) as u32);
                        if let Some(rem) =
                            next_deadline.checked_duration_since(std::time::Instant::now())
                        {
                            std::thread::sleep(rem);
                        }
                    }
                });
                let p_str = power_w.map_or_else(|| "n/a".to_owned(), |w| format!("{w:.2} W"));
                let dw_str = match (power_w, idle_w) {
                    (Some(p), Some(i)) => format!("{:+.2} W", p - i),
                    _ => "n/a".to_owned(),
                };
                let mhz = sensor
                    .gt_act_freq_mhz()
                    .map_or_else(|| "n/a".to_owned(), |v| format!("{v} MHz"));
                let limit = sensor
                    .power_limit_w()
                    .map_or_else(|| "n/a".to_owned(), |v| format!("{v:.1} W"));
                eprintln!(
                    "{:.0}% 72 Hz paced (static): power {p_str} (ΔW {dw_str}), gt_act {mhz}, limit {limit}",
                    scale * 100.0
                );
            }

            for img in imgs {
                img.destroy(dev);
            }
            for stg in stgs {
                destroy_buffer(dev, &stg);
            }
        }
        unsafe {
            dev.destroy_query_pool(query_pool, None);
            dev.destroy_fence(fence, None);
            dev.destroy_command_pool(cmd_pool, None);
        }
    }

    #[test]
    fn stereo_hsaa_unjitters_projection_and_rotation_and_keeps_motion_static() {
        use snail_hsaa::{jitter_rotation, jitter_tangents, JitterSequence, LIVE_PHASES};

        let Some(gpu) = gpu() else { return };
        let (ow, oh) = (256u32, 256u32);
        let (rw, rh) = (52u32, 52u32); // ~20% per axis
        let fov = [[-1.0f32, 1.0, 1.0, -1.0], [-1.0, 1.0, 1.0, -1.0]];
        let out_k = EyeIntrinsics::symmetric(1.0, ow as usize, oh as usize);
        let render_k = out_k.scaled_to(rw as usize, rh as usize);
        let jitter_scene = |k: EyeIntrinsics, q: Quat, aa: usize| -> Image {
            let inv = aa as f32;
            Image::from_fn(k.width, k.height, |x, y| {
                let mut acc = [0.0f32; 3];
                for sy in 0..aa {
                    for sx in 0..aa {
                        let r = k.ray(
                            x as f32 + (sx as f32 + 0.5) / inv,
                            y as f32 + (sy as f32 + 0.5) / inv,
                        );
                        let d = q.rotate(r);
                        let (u, v) = (d[0] / -d[2], d[1] / -d[2]);
                        // Tilted ~3.1-render-px striped fence + concentric sharp boxes
                        // (edges every ~1.5 render px: above Nyquist so aa=1 jitter phases do
                        // not flip polarity, yet still coarse-staircased without HSAA).
                        let fence = ((0.92 * u + 0.39 * v + 2.0) / 0.12).rem_euclid(2.0) < 1.0;
                        let mut col = if fence {
                            [0.82, 0.80, 0.72]
                        } else {
                            [0.14, 0.18, 0.28]
                        };
                        if u.abs() < 0.32 && v.abs() < 0.28 {
                            let border = u.abs() > 0.27 || v.abs() > 0.23;
                            col = if border {
                                [0.06, 0.08, 0.12]
                            } else {
                                [0.22, 0.65, 0.88]
                            };
                        }
                        for (dst, src) in acc.iter_mut().zip(col) {
                            *dst += src;
                        }
                    }
                }
                let n = (aa * aa) as f32;
                [acc[0] / n, acc[1] / n, acc[2] / n]
            })
            .unwrap()
        };
        let reference = jitter_scene(out_k, Quat::IDENTITY, 4);

        let dev = &gpu.0.device;
        let cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.0.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .unwrap()
        };
        let cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0]
        };
        let fence = unsafe {
            dev.create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap()
        };
        let src_img = GpuImage::new(
            &gpu,
            (rw, rh),
            SourceFormat::Rgba32Float.vk(),
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )
        .unwrap();
        let stg = create_buffer(
            &gpu,
            (rw * rh * 16) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            HOST,
        )
        .unwrap();
        let out_readback = create_buffer(
            &gpu,
            u64::from(ow * oh) * OUTPUT_TEXEL,
            vk::BufferUsageFlags::TRANSFER_DST,
            HOST_READ,
        )
        .unwrap();
        let geom = snail_hsaa::kernel::motion_grid_geometry(ow, oh);
        let motion_count = (geom.grid_w * geom.grid_h) as usize;
        let motion_readback = create_buffer(
            &gpu,
            motion_count as u64 * TEXEL,
            vk::BufferUsageFlags::TRANSFER_DST,
            HOST_READ,
        )
        .unwrap();
        let mut stereo = StereoHsaa::new(&gpu, (ow, oh)).unwrap();

        let rmse_of = |halves: &[u16]| -> f64 {
            let mut se = 0.0f64;
            for (i, t) in halves.as_chunks::<4>().0.iter().enumerate() {
                let ref_p = reference.pixels()[i];
                for c in 0..3 {
                    let d = f64::from(f16_to_f32(t[c]) - ref_p[c]);
                    se += d * d;
                }
            }
            (se / (reference.pixels().len() * 3) as f64).sqrt()
        };

        let frames = LIVE_PHASES * 2;
        for mode_idx in 0..2u8 {
            stereo.reset();
            let mut seq = JitterSequence::new(LIVE_PHASES);
            let mut first_rmse = 0.0f64;
            let mut last_rmse = 0.0f64;
            let mut mags = Vec::new();
            for frame in 0..frames {
                let j = seq.advance();
                let (rq, rk, eye_jitter) = if mode_idx == 0 {
                    let kj = jitter_tangents(render_k, j);
                    let dx = kj.tan_left - render_k.tan_left;
                    let dy = render_k.tan_up - kj.tan_up;
                    (Quat::IDENTITY, kj, EyeJitter::Projection([dx, dy]))
                } else {
                    let qj = jitter_rotation(render_k, j);
                    (qj, render_k, EyeJitter::Rotation(qj.0))
                };
                let img = jitter_scene(rk, rq, 1);
                let floats: Vec<f32> = img
                    .pixels()
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2], 1.0])
                    .collect();
                write_host(&gpu, &stg, f32_bytes(&floats)).unwrap();

                let src_eye = EyeSource {
                    view: src_img.view,
                    region: SourceRegion::WHOLE,
                    size: (rw, rh),
                    texture_size: (rw, rh),
                };
                stereo
                    .prepare(
                        [src_eye, src_eye],
                        [false, false],
                        fov,
                        Quat::IDENTITY.0,
                        [eye_jitter, eye_jitter],
                        frame == 0,
                    )
                    .unwrap();
                let written_img = stereo.eyes[0].written().image;
                let motion_buf = stereo.eyes[0].motion.buffer;
                submit(&gpu, cmd, fence, |c| unsafe {
                    dev.cmd_pipeline_barrier(
                        c,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[image_barrier(
                            src_img.image,
                            (
                                vk::ImageLayout::UNDEFINED,
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                            ),
                            (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
                        )],
                    );
                    dev.cmd_copy_buffer_to_image(
                        c,
                        stg.buffer,
                        src_img.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy::default()
                            .image_subresource(vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: 1,
                            })
                            .image_extent(vk::Extent3D {
                                width: rw,
                                height: rh,
                                depth: 1,
                            })],
                    );
                    dev.cmd_pipeline_barrier(
                        c,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[image_barrier(
                            src_img.image,
                            (
                                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            ),
                            (
                                vk::AccessFlags::TRANSFER_WRITE,
                                vk::AccessFlags::SHADER_READ,
                            ),
                        )],
                    );
                    stereo.record(c, None);
                    if frame == 0 || frame + 1 == frames {
                        dev.cmd_pipeline_barrier(
                            c,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::DependencyFlags::empty(),
                            &[vk::MemoryBarrier::default()
                                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                                .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
                            &[],
                            &[image_barrier(
                                written_img,
                                (
                                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                ),
                                (
                                    vk::AccessFlags::SHADER_WRITE,
                                    vk::AccessFlags::TRANSFER_READ,
                                ),
                            )],
                        );
                        dev.cmd_copy_image_to_buffer(
                            c,
                            written_img,
                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            out_readback.buffer,
                            &[vk::BufferImageCopy::default()
                                .image_subresource(vk::ImageSubresourceLayers {
                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                    mip_level: 0,
                                    base_array_layer: 0,
                                    layer_count: 1,
                                })
                                .image_extent(vk::Extent3D {
                                    width: ow,
                                    height: oh,
                                    depth: 1,
                                })],
                        );
                        dev.cmd_copy_buffer(
                            c,
                            motion_buf,
                            motion_readback.buffer,
                            &[vk::BufferCopy::default().size(motion_count as u64 * TEXEL)],
                        );
                        dev.cmd_pipeline_barrier(
                            c,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::PipelineStageFlags::HOST | vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::DependencyFlags::empty(),
                            &[vk::MemoryBarrier::default()
                                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                                .dst_access_mask(vk::AccessFlags::HOST_READ)],
                            &[],
                            &[image_barrier(
                                written_img,
                                (
                                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                ),
                                (vk::AccessFlags::TRANSFER_READ, vk::AccessFlags::SHADER_READ),
                            )],
                        );
                    }
                })
                .unwrap();
                stereo.commit();

                if frame == 0 || frame + 1 == frames {
                    let out_bytes = u64::from(ow * oh) * OUTPUT_TEXEL;
                    let halves = unsafe {
                        let ptr = dev
                            .map_memory(
                                out_readback.memory,
                                0,
                                out_bytes,
                                vk::MemoryMapFlags::empty(),
                            )
                            .unwrap();
                        let v =
                            std::slice::from_raw_parts(ptr.cast::<u16>(), (ow * oh * 4) as usize)
                                .to_vec();
                        dev.unmap_memory(out_readback.memory);
                        v
                    };
                    let rmse = rmse_of(&halves);
                    if frame == 0 {
                        first_rmse = rmse;
                    } else {
                        last_rmse = rmse;
                        let m_bytes = motion_count as u64 * TEXEL;
                        let vecs = unsafe {
                            let ptr = dev
                                .map_memory(
                                    motion_readback.memory,
                                    0,
                                    m_bytes,
                                    vk::MemoryMapFlags::empty(),
                                )
                                .unwrap();
                            let v = std::slice::from_raw_parts(ptr.cast::<f32>(), motion_count * 4)
                                .to_vec();
                            dev.unmap_memory(motion_readback.memory);
                            v
                        };
                        for c in vecs.as_chunks::<4>().0 {
                            mags.push(c[0].hypot(c[1]));
                        }
                    }
                }
            }
            mags.sort_by(f32::total_cmp);
            let median_v = mags[mags.len() / 2];
            let static_blocks = mags.iter().filter(|&&v| v <= 0.25).count();
            eprintln!(
                "stereo_hsaa_jitter mode={mode_idx}: first_rmse={first_rmse:.5} last_rmse={last_rmse:.5} median_v={median_v:.3} static={static_blocks}/{}",
                mags.len()
            );
            assert!(
                last_rmse < first_rmse,
                "mode={mode_idx}: expected 8-phase jittered convergence (first_rmse={first_rmse:.5} -> last_rmse={last_rmse:.5})"
            );
            assert!(
                median_v < 0.5,
                "mode={mode_idx}: expected static motion under jitter (median |v|={median_v:.3})"
            );
        }

        src_img.destroy(dev);
        destroy_buffer(dev, &stg);
        destroy_buffer(dev, &out_readback);
        destroy_buffer(dev, &motion_readback);
        unsafe {
            dev.destroy_fence(fence, None);
            dev.destroy_command_pool(cmd_pool, None);
        }
    }

    fn upload_sbs_r8_luma(
        gpu: &GpuDevice,
        cmd: vk::CommandBuffer,
        fence: vk::Fence,
        eye_img: &Image,
    ) -> Option<(GpuImage, Buffer)> {
        let dev = &gpu.0.device;
        let props = unsafe {
            gpu.0
                .instance
                .get_physical_device_format_properties(gpu.0.physical, vk::Format::R8_UNORM)
        };
        if !props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::STORAGE_IMAGE)
        {
            return None;
        }
        let (ew, eh) = (eye_img.width() as u32, eye_img.height() as u32);
        let (sw, sh) = (ew * 2, eh);
        let tex = GpuImage::new(
            gpu,
            (sw, sh),
            vk::Format::R8_UNORM,
            vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_DST,
        )
        .unwrap();
        let stg = create_buffer(
            gpu,
            u64::from(sw * sh),
            vk::BufferUsageFlags::TRANSFER_SRC,
            HOST,
        )
        .unwrap();
        let mut luma = vec![0u8; (sw * sh) as usize];
        for y in 0..eh as usize {
            for x in 0..ew as usize {
                let p = eye_img.pixels()[y * ew as usize + x];
                let y_f =
                    16.0 + 219.0 * (0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2]).clamp(0.0, 1.0);
                let byte = y_f.round() as u8;
                luma[y * sw as usize + x] = byte;
                luma[y * sw as usize + ew as usize + x] = byte;
            }
        }
        write_host(gpu, &stg, &luma).unwrap();
        submit(gpu, cmd, fence, |c| unsafe {
            dev.cmd_pipeline_barrier(
                c,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image_barrier(
                    tex.image,
                    (
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    ),
                    (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
                )],
            );
            dev.cmd_copy_buffer_to_image(
                c,
                stg.buffer,
                tex.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: sw,
                        height: sh,
                        depth: 1,
                    })],
            );
            dev.cmd_pipeline_barrier(
                c,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image_barrier(
                    tex.image,
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::ImageLayout::GENERAL,
                    ),
                    (
                        vk::AccessFlags::TRANSFER_WRITE,
                        vk::AccessFlags::SHADER_WRITE,
                    ),
                )],
            );
        })
        .unwrap();
        Some((tex, stg))
    }

    fn upload_rgba8_source(
        gpu: &GpuDevice,
        cmd: vk::CommandBuffer,
        fence: vk::Fence,
        img: &Image,
    ) -> (GpuImage, Buffer) {
        let dev = &gpu.0.device;
        let (rw, rh) = (img.width() as u32, img.height() as u32);
        let tex = GpuImage::new(
            gpu,
            (rw, rh),
            SourceFormat::Rgba8Unorm.vk(),
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )
        .unwrap();
        let stg = create_buffer(
            gpu,
            u64::from(rw * rh * 4),
            vk::BufferUsageFlags::TRANSFER_SRC,
            HOST,
        )
        .unwrap();
        let bytes: Vec<u8> = img
            .pixels()
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 1.0])
            .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
            .collect();
        write_host(gpu, &stg, &bytes).unwrap();
        submit(gpu, cmd, fence, |c| unsafe {
            dev.cmd_pipeline_barrier(
                c,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image_barrier(
                    tex.image,
                    (
                        vk::ImageLayout::UNDEFINED,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    ),
                    (vk::AccessFlags::empty(), vk::AccessFlags::TRANSFER_WRITE),
                )],
            );
            dev.cmd_copy_buffer_to_image(
                c,
                stg.buffer,
                tex.image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: rw,
                        height: rh,
                        depth: 1,
                    })],
            );
            dev.cmd_pipeline_barrier(
                c,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[image_barrier(
                    tex.image,
                    (
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (
                        vk::AccessFlags::TRANSFER_WRITE,
                        vk::AccessFlags::SHADER_READ,
                    ),
                )],
            );
        })
        .unwrap();
        (tex, stg)
    }

    #[test]
    fn hsaa_seeded_ssw_tracks_motion_and_static_scenes() {
        use crate::motion::GpuMotionEstimator;
        use snail_ssw::{EstimatorConfig, Scan};

        let Some(gpu) = gpu() else { return };
        let (ow, oh) = (384u32, 384u32);
        let (rw, rh) = (192u32, 192u32);
        let fov = [[-0.5f32, 0.5, 0.5, -0.5], [-0.5, 0.5, 0.5, -0.5]];
        let out_k = EyeIntrinsics::symmetric(0.5, ow as usize, oh as usize);
        let render_k = out_k.scaled_to(rw as usize, rh as usize);
        let ssw_k = out_k.scaled_to((ow / 2) as usize, (oh / 2) as usize);
        let ssw_cfg = EstimatorConfig {
            scan: Scan::Parallel,
            ..EstimatorConfig::default()
        }
        .fitting(2, (ow / 2) as usize, (oh / 2) as usize);

        let dev = &gpu.0.device;
        let cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.0.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .unwrap()
        };
        let cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0]
        };
        let fence = unsafe {
            dev.create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap()
        };

        let render_world =
            |k: EyeIntrinsics, q: Quat, obj_center: Option<[f32; 2]>, flash: bool| {
                Image::from_fn(k.width, k.height, |x, y| {
                    if flash {
                        return [0.95, 0.95, 0.95];
                    }
                    let r = k.ray(x as f32 + 0.5, y as f32 + 0.5);
                    let d = q.rotate(r);
                    let (u, v) = (d[0] / -d[2], d[1] / -d[2]);
                    let sx = u * ow as f32;
                    let sy = -v * oh as f32;
                    let tex = ((u * 24.0).sin() * (v * 24.0).cos()) * 0.5 + 0.5;
                    let mut c = [0.04 + 0.06 * tex, 0.04 + 0.05 * tex, 0.06 + 0.08 * tex];
                    if let Some([ox, oy]) = obj_center {
                        let dx = sx - ox;
                        let dy = sy - oy;
                        if dx.abs() < 52.0 && dy.abs() < 52.0 {
                            let pat = ((dx * 0.11).sin() * (dy * 0.17).cos()
                                + 0.6 * ((dx + dy) * 0.07).cos())
                                * 0.18
                                + 0.68;
                            let tint = (0.35 + 0.15 * (dx * 0.04)).clamp(0.1, 0.7);
                            c = [pat, tint, (0.25 - 0.08 * (dy * 0.04)).clamp(0.05, 0.6)];
                        }
                    }
                    c
                })
                .unwrap()
            };

        let mut stereo = StereoHsaa::new(&gpu, (ow, oh)).unwrap();
        let mut ssw_seeded = GpuMotionEstimator::new(&gpu, &[ssw_k, ssw_k], ssw_cfg).unwrap();
        let mut ssw_unseeded = GpuMotionEstimator::new(&gpu, &[ssw_k, ssw_k], ssw_cfg).unwrap();

        let mut step = |q: Quat, obj: Option<[f32; 2]>, flash: bool, reset: bool| {
            let r_img = render_world(render_k, q, obj, flash);
            let o_img = render_world(out_k, q, obj, flash);
            let (src_tex, src_stg) = upload_rgba8_source(&gpu, cmd, fence, &r_img);
            let Some((luma_tex, luma_stg)) = upload_sbs_r8_luma(&gpu, cmd, fence, &o_img) else {
                src_tex.destroy(dev);
                destroy_buffer(dev, &src_stg);
                return None;
            };
            let src_eye = EyeSource {
                view: src_tex.view,
                region: SourceRegion::WHOLE,
                size: (rw, rh),
                texture_size: (rw, rh),
            };
            stereo
                .prepare(
                    [src_eye, src_eye],
                    [false, false],
                    fov,
                    q.0,
                    [EyeJitter::None; 2],
                    reset,
                )
                .unwrap();
            submit(&gpu, cmd, fence, |c| unsafe { stereo.record(c, None) }).unwrap();
            stereo.commit();
            let seed = stereo.motion_seed();
            let seeded_has = ssw_seeded
                .submit_sbs_view_seeded(luma_tex.view, ow * 2, oh, q, None, seed)
                .unwrap();
            let seeded_res = ssw_seeded.collect().unwrap();
            let unseeded_has = ssw_unseeded
                .submit_sbs_view_seeded(luma_tex.view, ow * 2, oh, q, None, None)
                .unwrap();
            let unseeded_res = ssw_unseeded.collect().unwrap();
            assert_eq!(seeded_has, unseeded_has);
            luma_tex.destroy(dev);
            destroy_buffer(dev, &luma_stg);
            src_tex.destroy(dev);
            destroy_buffer(dev, &src_stg);
            Some((seeded_res.map(|x| x.0), unseeded_res.map(|x| x.0)))
        };

        // 1. Static rotated scene.
        let q0 = Quat::IDENTITY;
        let q1 = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.01);
        let Some((s0, _)) = step(q0, None, false, true) else {
            unsafe {
                dev.destroy_fence(fence, None);
                dev.destroy_command_pool(cmd_pool, None);
            }
            return;
        };
        assert!(s0.is_none());
        let (Some(s_est), Some(_u_est)) = step(q1, None, false, false).unwrap() else {
            panic!("expected static estimate");
        };
        assert!(!s_est.scene_cut);
        assert!(
            s_est.field.confident_fraction() > 0.7,
            "confident_fraction={}",
            s_est.field.confident_fraction()
        );
        let mut static_mags: Vec<f32> = s_est
            .field
            .vectors()
            .iter()
            .map(|v| f32::from(v[0]).hypot(f32::from(v[1])))
            .collect();
        static_mags.sort_by(f32::total_cmp);
        let med_static = static_mags[static_mags.len() / 2];
        assert!(med_static < 1.0, "static median vector {med_static}");

        // 2. Moving textured square [+16, -8] encoded px/frame.
        let q2 = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.02);
        let _ = step(q1, Some([-16.0, 8.0]), false, true).unwrap();
        let (Some(mv_s), Some(mv_u)) = step(q2, Some([0.0, 0.0]), false, false).unwrap() else {
            panic!("expected moving estimate");
        };
        let gw = usize::from(mv_s.field.shape().grid_w());
        let gh = usize::from(mv_s.field.shape().grid_h());
        let scale = f32::from(mv_s.field.shape().quant());
        let mut best_s = [0.0f32; 2];
        let mut best_err_s = f32::INFINITY;
        let mut best_u = [0.0f32; 2];
        let mut best_err_u = f32::INFINITY;
        for by in (gh / 2).saturating_sub(2)..=(gh / 2 + 2).min(gh - 1) {
            for bx in (gw / 2).saturating_sub(2)..=(gw / 2 + 2).min(gw - 1) {
                let idx = by * gw + bx;
                let vs = mv_s.field.vectors()[idx];
                let ps = [f32::from(vs[0]) / scale, f32::from(vs[1]) / scale];
                let es = (ps[0] - 16.0).abs() + (ps[1] + 8.0).abs();
                if es < best_err_s {
                    best_err_s = es;
                    best_s = ps;
                }
                let vu = mv_u.field.vectors()[idx];
                let pu = [f32::from(vu[0]) / scale, f32::from(vu[1]) / scale];
                let eu = (pu[0] - 16.0).abs() + (pu[1] + 8.0).abs();
                if eu < best_err_u {
                    best_err_u = eu;
                    best_u = pu;
                }
            }
        }
        assert!(
            best_err_s <= 2.5 && best_err_u <= 2.5,
            "seeded={best_s:?} (err={best_err_s}) unseeded={best_u:?} (err={best_err_u})"
        );

        // 3. Global bright flash triggers scene_cut even when seeded.
        let (Some(cut_est), _) = step(q2, None, true, false).unwrap() else {
            panic!("expected scene-cut estimate");
        };
        assert!(cut_est.scene_cut, "expected scene_cut=true on flash");

        unsafe {
            dev.destroy_fence(fence, None);
            dev.destroy_command_pool(cmd_pool, None);
        }
    }

    /// `cargo test -p snail-gpu --release --lib -- --ignored me_gpu_time_with_hsaa_seed --nocapture`
    #[test]
    #[ignore = "timing; run on the target GPU"]
    fn me_gpu_time_with_hsaa_seed() {
        use crate::motion::GpuMotionEstimator;
        use snail_ssw::{EstimatorConfig, Scan};

        let Some(gpu) = gpu() else { return };
        eprintln!("device {}", gpu.name());
        let (ow, oh) = (1600u32, 1792u32);
        let (rw, rh) = (800u32, 896u32);
        let fov = [[-1.0, 1.0, 1.0, -1.0], [-1.0, 1.0, 1.0, -1.0]];
        let out_k = EyeIntrinsics::symmetric(1.0, ow as usize, oh as usize);
        let ssw_k = out_k.scaled_to((ow / 2) as usize, (oh / 2) as usize);
        let ssw_cfg = EstimatorConfig {
            scan: Scan::Parallel,
            ..EstimatorConfig::default()
        }
        .fitting(2, (ow / 2) as usize, (oh / 2) as usize);

        let dev = &gpu.0.device;
        let cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .queue_family_index(gpu.0.queue_family)
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                None,
            )
            .unwrap()
        };
        let cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0]
        };
        let fence = unsafe {
            dev.create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap()
        };

        let r_k = out_k.scaled_to(rw as usize, rh as usize);
        let mut src_imgs = Vec::with_capacity(2);
        let mut src_stgs = Vec::with_capacity(2);
        let mut luma_imgs = Vec::with_capacity(2);
        let mut luma_stgs = Vec::with_capacity(2);
        for shift in [0.0f32, 4.0] {
            let r_img = scene(r_k, Quat::IDENTITY, shift);
            let o_img = scene(out_k, Quat::IDENTITY, shift);
            let (st, ss) = upload_rgba8_source(&gpu, cmd, fence, &r_img);
            let Some((lt, ls)) = upload_sbs_r8_luma(&gpu, cmd, fence, &o_img) else {
                eprintln!("SKIP: R8 storage images unsupported");
                return;
            };
            src_imgs.push(st);
            src_stgs.push(ss);
            luma_imgs.push(lt);
            luma_stgs.push(ls);
        }

        let mut stereo = StereoHsaa::new(&gpu, (ow, oh)).unwrap();
        let mut est = GpuMotionEstimator::new(&gpu, &[ssw_k, ssw_k], ssw_cfg).unwrap();

        for (label, use_seed) in [("unseeded", false), ("hsaa-seeded", true)] {
            stereo.reset();
            est.reset();
            let mut times = Vec::new();
            for f in 0..32usize {
                let idx = f % 2;
                let q = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.002 * f as f32);
                let seed = if use_seed {
                    let src_eye = EyeSource {
                        view: src_imgs[idx].view,
                        region: SourceRegion::WHOLE,
                        size: (rw, rh),
                        texture_size: (rw, rh),
                    };
                    stereo
                        .prepare(
                            [src_eye, src_eye],
                            [false, false],
                            fov,
                            q.0,
                            [EyeJitter::None; 2],
                            f == 0,
                        )
                        .unwrap();
                    submit(&gpu, cmd, fence, |c| unsafe { stereo.record(c, None) }).unwrap();
                    stereo.commit();
                    stereo.motion_seed()
                } else {
                    None
                };
                if est
                    .submit_sbs_view_seeded(luma_imgs[idx].view, ow * 2, oh, q, None, seed)
                    .unwrap()
                {
                    if let Some((_, timing)) = est.collect().unwrap() {
                        if f >= 4 {
                            times.push(timing.gpu_ns.unwrap_or(timing.wall_ns) as f64 / 1e6);
                        }
                    }
                } else {
                    let _ = est.collect().unwrap();
                }
            }
            times.sort_by(f64::total_cmp);
            eprintln!(
                "SSW ME at 2×{ow}×{oh} ({label}): best {:.2} ms, median {:.2} ms",
                times[0],
                times[times.len() / 2]
            );
        }

        for img in src_imgs.into_iter().chain(luma_imgs) {
            img.destroy(dev);
        }
        for stg in src_stgs.into_iter().chain(luma_stgs) {
            destroy_buffer(dev, &stg);
        }
        unsafe {
            dev.destroy_fence(fence, None);
            dev.destroy_command_pool(cmd_pool, None);
        }
    }
}
