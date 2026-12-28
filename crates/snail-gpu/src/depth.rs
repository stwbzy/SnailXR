//! Stereo depth in Vulkan compute (V2 of `docs/plans/SSW_V2_PLAN.md`): the GPU
//! form of [`snail_ssw::estimate_depth`], recorded by
//! [`crate::GpuMotionEstimator`] between turning the previous frame and
//! searching motion (`assets/ssw_depth.comp`).

use ash::vk;
use snail_ssw::{DepthConfig, EyeIntrinsics};

use crate::device::{GpuDevice, GpuError};
use crate::motion::{
    compute_pipeline, create_buffer, memory_barrier, words_as_bytes, Buffer, MappedBuffer, DEVICE,
    HOST,
};

const DEPTH_SPV: &[u8] = include_bytes!("../assets/ssw_depth.spv");

const MODE_TEXTURES: u32 = 0;
const MODE_SCALE: u32 = 1;
const MODE_COST: u32 = 2;
const MODE_AGGREGATE: u32 = 3;
const MODE_PICK: u32 = 4;
const MODE_REFINE: u32 = 5;
const MODE_PLANES: u32 = 6;
const MODE_CORNERS: u32 = 7;
const MODES: usize = 8;

/// `LEVELS` in the shader: one invocation of a workgroup each.
const LEVELS: usize = 32;
const PARAMS_WORDS: usize = 24 + LEVELS + 2 * 20;
const EYES: u32 = 2;
/// Timestamps: before everything and after each of [`STAGES`].
const STAMPS: u32 = STAGES.len() as u32 + 1;
/// What [`GpuDepth::stage_ns`] times.
pub const STAGES: [&str; 6] = ["images", "costs", "paths", "refine", "planes", "corners"];

/// Frame geometry shared with the motion estimator, in input pixels.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DepthSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) grid_w: u32,
    pub(crate) grid_h: u32,
    pub(crate) block: u32,
}

impl DepthSize {
    fn blocks(self) -> u32 {
        self.grid_w * self.grid_h
    }

    fn corners(self) -> u32 {
        (self.grid_w + 1) * (self.grid_h + 1)
    }

    fn small(self) -> [u32; 2] {
        [self.width.div_ceil(2), self.height.div_ceil(2)]
    }
}

/// One eye of [`GpuDepth::write_params`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct DepthEye {
    /// At input resolution.
    pub(crate) intrinsics: EyeIntrinsics,
    /// Where the eye was in the previous frame, as in [`snail_ssw::DepthInput`].
    pub(crate) moved: [f32; 3],
    /// Centre, then edge ratios of the foveated encoding.
    pub(crate) foveation: [f32; 4],
    /// Word offsets in the pixel buffer of the current frame and of the
    /// previous one, already turned.
    pub(crate) planes: [u32; 2],
}

struct ArrayImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
}

impl ArrayImage {
    const NULL: Self = Self {
        image: vk::Image::null(),
        memory: vk::DeviceMemory::null(),
        view: vk::ImageView::null(),
    };
}

pub(crate) struct GpuDepth {
    gpu: GpuDevice,
    size: DepthSize,
    pub(crate) config: DepthConfig,
    pub(crate) ipd_m: f32,
    small: ArrayImage,
    sampler: vk::Sampler,
    cost: Buffer,
    total: Buffer,
    blocks: Buffer,
    votes: Buffer,
    scale: Buffer,
    corners: Buffer,
    params: MappedBuffer,
    set_layout: vk::DescriptorSetLayout,
    pipeline_layout: vk::PipelineLayout,
    /// One per `MODE_*`.
    pipelines: [vk::Pipeline; MODES],
    pool: vk::DescriptorPool,
    set: vk::DescriptorSet,
    timestamps: Option<vk::QueryPool>,
}

impl GpuDepth {
    /// `pix` is the pixel buffer of the motion estimator, which must outlive
    /// the returned value.
    pub(crate) fn new(
        gpu: &GpuDevice,
        pix: vk::Buffer,
        size: DepthSize,
        config: DepthConfig,
        ipd_m: f32,
    ) -> Result<Self, GpuError> {
        if !gpu.has_storage_image_extended_formats()
            || !gpu.supports_storage_image_format(vk::Format::R8_UNORM)
        {
            return Err(GpuError::Invalid(
                "SSW depth: device lacks R8_UNORM storage image support",
            ));
        }
        if config.levels != LEVELS
            || config.window > 8
            || !size.block.is_multiple_of(2)
            || !(1..=8).contains(&config.plane_reach)
            || config.plane_rounds == 0
            || !(ipd_m.is_finite() && (0.04..=0.09).contains(&ipd_m))
        {
            return Err(GpuError::Invalid("SSW depth: configuration out of range"));
        }
        let null = || Buffer {
            buffer: vk::Buffer::null(),
            memory: vk::DeviceMemory::null(),
            size: 0,
        };
        // Built empty first so `Drop` frees whatever was created if a later
        // step fails.
        let mut this = Self {
            gpu: gpu.clone(),
            size,
            config,
            ipd_m,
            small: ArrayImage::NULL,
            sampler: vk::Sampler::null(),
            cost: null(),
            total: null(),
            blocks: null(),
            votes: null(),
            scale: null(),
            corners: null(),
            params: MappedBuffer::NULL,
            set_layout: vk::DescriptorSetLayout::null(),
            pipeline_layout: vk::PipelineLayout::null(),
            pipelines: [vk::Pipeline::null(); MODES],
            pool: vk::DescriptorPool::null(),
            set: vk::DescriptorSet::null(),
            timestamps: None,
        };
        this.init_image(size.small())?;
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
        let transfer = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        let blocks = u64::from(size.blocks() * EYES);
        let make = |bytes: u64| create_buffer(gpu, bytes, storage | transfer, DEVICE);
        this.cost = make(blocks * LEVELS as u64 * 4)?;
        this.total = make(blocks * LEVELS as u64 * 4)?;
        this.blocks = make(blocks * 2 * 8)?;
        this.votes = make(16)?;
        this.scale = make(blocks * 4)?;
        this.corners = make(u64::from(size.corners() * EYES) * 4)?;
        this.params = MappedBuffer::new(gpu, PARAMS_WORDS as u64 * 4, storage, HOST)?;
        this.init_pipeline(pix)?;
        Ok(this)
    }

    fn init_image(&mut self, [width, height]: [u32; 2]) -> Result<(), GpuError> {
        let gpu = self.gpu.clone();
        let dev = &gpu.0.device;
        let target = &mut self.small;
        // SAFETY: every handle is stored in `self` right away, so `Drop`
        // destroys it on any later error.
        unsafe {
            target.image = dev.create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(vk::Format::R8_UNORM)
                    .extent(vk::Extent3D {
                        width,
                        height,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(2 * EYES)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(
                        vk::ImageUsageFlags::STORAGE
                            | vk::ImageUsageFlags::SAMPLED
                            | vk::ImageUsageFlags::TRANSFER_SRC,
                    )
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            )?;
            let req = dev.get_image_memory_requirements(target.image);
            let kind =
                gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            target.memory = dev.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(kind),
                None,
            )?;
            dev.bind_image_memory(target.image, target.memory, 0)?;
            target.view = dev.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(target.image)
                    .view_type(vk::ImageViewType::TYPE_2D_ARRAY)
                    .format(vk::Format::R8_UNORM)
                    .subresource_range(LAYERS),
                None,
            )?;
        }
        Ok(())
    }

    fn init_pipeline(&mut self, pix: vk::Buffer) -> Result<(), GpuError> {
        let gpu = self.gpu.clone();
        let dev = &gpu.0.device;
        let kinds = [
            (0, vk::DescriptorType::STORAGE_BUFFER),
            (1, vk::DescriptorType::COMBINED_IMAGE_SAMPLER),
            (2, vk::DescriptorType::STORAGE_IMAGE),
            (3, vk::DescriptorType::STORAGE_BUFFER),
            (4, vk::DescriptorType::STORAGE_BUFFER),
            (5, vk::DescriptorType::STORAGE_BUFFER),
            (6, vk::DescriptorType::STORAGE_BUFFER),
            (7, vk::DescriptorType::STORAGE_BUFFER),
            (8, vk::DescriptorType::STORAGE_BUFFER),
            (9, vk::DescriptorType::STORAGE_BUFFER),
        ];
        let bindings = kinds.map(|(binding, kind)| {
            vk::DescriptorSetLayoutBinding::default()
                .binding(binding)
                .descriptor_type(kind)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
        });
        let pool_sizes = [
            (vk::DescriptorType::STORAGE_BUFFER, 8),
            (vk::DescriptorType::COMBINED_IMAGE_SAMPLER, 1),
            (vk::DescriptorType::STORAGE_IMAGE, 1),
        ]
        .map(|(kind, n)| {
            vk::DescriptorPoolSize::default()
                .ty(kind)
                .descriptor_count(n)
        });
        // SAFETY: every created handle is stored in `self` right away, so
        // `Drop` destroys it on any later error; null handles are no-ops.
        unsafe {
            self.sampler = dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )?;
            self.set_layout = dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )?;
            let push = [vk::PushConstantRange::default()
                .stage_flags(vk::ShaderStageFlags::COMPUTE)
                .size(8)];
            self.pipeline_layout = dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(std::slice::from_ref(&self.set_layout))
                    .push_constant_ranges(&push),
                None,
            )?;
            for (mode, pipeline) in self.pipelines.iter_mut().enumerate() {
                *pipeline =
                    compute_pipeline(&gpu, DEPTH_SPV, self.pipeline_layout, Some(mode as u32))?;
            }
            self.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&pool_sizes),
                None,
            )?;
            self.set = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(self.pool)
                    .set_layouts(std::slice::from_ref(&self.set_layout)),
            )?[0];
            let buffers = [
                (0, pix),
                (3, self.cost.buffer),
                (4, self.total.buffer),
                (5, self.blocks.buffer),
                (6, self.votes.buffer),
                (7, self.params.vk_buffer()),
                (8, self.scale.buffer),
                (9, self.corners.buffer),
            ]
            .map(|(binding, buffer)| {
                let info = [vk::DescriptorBufferInfo::default()
                    .buffer(buffer)
                    .range(vk::WHOLE_SIZE)];
                (binding, info)
            });
            let images = [1, 2].map(|binding| {
                let info = [vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(self.small.view)
                    .image_layout(vk::ImageLayout::GENERAL)];
                (binding, info)
            });
            let write = |binding: u32| {
                vk::WriteDescriptorSet::default()
                    .dst_set(self.set)
                    .dst_binding(binding)
                    .descriptor_type(kinds[binding as usize].1)
            };
            let writes: Vec<_> = buffers
                .iter()
                .map(|(binding, info)| write(*binding).buffer_info(info))
                .chain(
                    images
                        .iter()
                        .map(|(binding, info)| write(*binding).image_info(info)),
                )
                .collect();
            dev.update_descriptor_sets(&writes, &[]);
            if gpu.0.timestamp_valid_bits > 0 {
                self.timestamps = Some(
                    dev.create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(STAMPS),
                        None,
                    )?,
                );
            }
        }
        Ok(())
    }

    /// Size of an eye of [`Self::halves`].
    pub(crate) fn halves_size(&self) -> [u32; 2] {
        self.size.small()
    }

    /// The halved image that every estimate leaves in `GENERAL` layout, and how to
    /// copy the current frame out of it: both eyes in packed rows.
    pub(crate) fn halves(&self) -> (vk::Image, [vk::BufferImageCopy; 2]) {
        let [width, height] = self.size.small();
        let eye = |eye: u32| {
            vk::BufferImageCopy::default()
                .buffer_offset(u64::from(eye) * u64::from(width * height).next_multiple_of(4))
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .base_array_layer(2 * eye)
                        .layer_count(1),
                )
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                })
        };
        (self.small.image, [eye(0), eye(1)])
    }

    /// Inverse depth at the block corners, both eyes, read by the pre-warp.
    pub(crate) fn corner_buffer(&self) -> vk::Buffer {
        self.corners.buffer
    }

    /// Where the result is: `vec2(inverse depth, trust)` per block, both eyes.
    pub(crate) fn result(&self) -> (vk::Buffer, vk::BufferCopy) {
        let slot = u64::from(self.size.blocks() * EYES) * 8;
        let copy = vk::BufferCopy::default()
            .src_offset(u64::from(self.final_slot()) * slot)
            .size(slot);
        (self.blocks.buffer, copy)
    }

    /// The refinement leaves slot 1 and every round of the plane fit swaps.
    fn final_slot(&self) -> u32 {
        (self.config.plane_rounds as u32 + 1) % 2
    }

    /// The caller must have waited for the previous submission.
    pub(crate) fn write_params(&self, eyes: &[DepthEye; 2]) -> Result<(), GpuError> {
        self.params
            .write_u32s(&pack(self.size, &self.config, self.ipd_m, eyes))
    }

    /// Records every stage; the result is ready for compute shaders and copies.
    ///
    /// # Safety
    /// `cmd` must be recording, and the planes of [`DepthEye`] visible to it.
    pub(crate) unsafe fn record(&self, dev: &ash::Device, cmd: vk::CommandBuffer) {
        let size = self.size;
        let per_block = [size.blocks().div_ceil(32), EYES, 1];
        let [small_w, small_h] = size.small();
        let lines = size.grid_w + size.grid_h;
        // SAFETY: guaranteed by the caller; every handle belongs to `self`.
        unsafe {
            let stamp = |index: u32| {
                if let Some(pool) = self.timestamps {
                    let stage = vk::PipelineStageFlags::BOTTOM_OF_PIPE;
                    dev.cmd_write_timestamp(cmd, stage, pool, index);
                }
            };
            if let Some(pool) = self.timestamps {
                dev.cmd_reset_query_pool(cmd, pool, 0, STAMPS);
            }
            stamp(0);
            for buffer in [&self.total, &self.votes] {
                dev.cmd_fill_buffer(cmd, buffer.buffer, 0, vk::WHOLE_SIZE, 0);
            }
            let to_general = [vk::ImageMemoryBarrier::default()
                .image(self.small.image)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                .subresource_range(LAYERS)];
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &to_general,
            );
            dev.cmd_bind_descriptor_sets(
                cmd,
                vk::PipelineBindPoint::COMPUTE,
                self.pipeline_layout,
                0,
                &[self.set],
                &[],
            );
            let dispatch = |[mode, src, dst]: [u32; 3], groups: [u32; 3]| {
                let pipeline = self.pipelines[mode as usize];
                dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                dev.cmd_push_constants(
                    cmd,
                    self.pipeline_layout,
                    vk::ShaderStageFlags::COMPUTE,
                    0,
                    words_as_bytes(&[src, dst]),
                );
                dev.cmd_dispatch(cmd, groups[0], groups[1], groups[2]);
            };
            dispatch([MODE_TEXTURES, 0, 0], [small_w.div_ceil(32), small_h, EYES]);
            // Reads the same planes and writes elsewhere: no barrier between.
            dispatch([MODE_SCALE, 0, 0], per_block);
            memory_barrier(dev, cmd);
            stamp(1);
            dispatch([MODE_COST, 0, 0], [size.grid_w, size.grid_h, EYES]);
            memory_barrier(dev, cmd);
            stamp(2);
            dispatch([MODE_AGGREGATE, 0, 0], [lines, 8, EYES]);
            memory_barrier(dev, cmd);
            dispatch([MODE_PICK, 0, 0], per_block);
            memory_barrier(dev, cmd);
            stamp(3);
            dispatch([MODE_REFINE, 0, 1], per_block);
            memory_barrier(dev, cmd);
            stamp(4);
            let mut slot = 1;
            for _ in 0..self.config.plane_rounds {
                dispatch([MODE_PLANES, slot, 1 - slot], per_block);
                memory_barrier(dev, cmd);
                slot = 1 - slot;
            }
            debug_assert_eq!(slot, self.final_slot());
            stamp(5);
            dispatch(
                [MODE_CORNERS, slot, 0],
                [size.corners().div_ceil(32), EYES, 1],
            );
            memory_barrier(dev, cmd);
            stamp(6);
        }
    }

    /// Time of each of [`STAGES`] in the last completed submission.
    pub(crate) fn stage_ns(&self) -> Option<[u64; STAGES.len()]> {
        let mut stamps = [0u64; STAMPS as usize];
        // SAFETY: every query was written by the completed submission.
        unsafe {
            self.gpu
                .0
                .device
                .get_query_pool_results(
                    self.timestamps?,
                    0,
                    &mut stamps,
                    vk::QueryResultFlags::TYPE_64,
                )
                .ok()?;
        }
        let bits = self.gpu.0.timestamp_valid_bits.min(64);
        let mask = u64::MAX >> (64 - bits);
        let period = f64::from(self.gpu.0.timestamp_period);
        Some(std::array::from_fn(|i| {
            ((stamps[i + 1].wrapping_sub(stamps[i]) & mask) as f64 * period) as u64
        }))
    }
}

/// The `Params` buffer of `ssw_depth.comp` as std430 words.
fn pack(size: DepthSize, config: &DepthConfig, ipd_m: f32, eyes: &[DepthEye; 2]) -> Vec<u32> {
    let mut w = Vec::with_capacity(PARAMS_WORDS);
    let f = |v: f32| v.to_bits();
    let [small_w, small_h] = size.small();
    w.extend([size.width, size.height, small_w, small_h]);
    w.extend([size.grid_w, size.grid_h, size.block, size.blocks()]);
    let [stereo, motion] = config.weights;
    w.extend([stereo, motion, config.texture_scale, config.cost_cap].map(f));
    let [near, far] = config.smoothness;
    w.extend([near, far, config.motion_mismatch, config.attached_cost].map(f));
    w.extend([config.plane_tolerance, config.max_inverse, 0.0, 0.0].map(f));
    w.extend([config.window, config.refine_steps, config.plane_reach, 0].map(|v| v as u32));
    w.extend((0..LEVELS).map(|l| f(config.level(l as f32))));
    for (e, eye) in eyes.iter().enumerate() {
        let k = eye.intrinsics;
        w.extend([k.tan_left, k.tan_right, k.tan_up, k.tan_down].map(f));
        w.extend([if e == 0 { ipd_m } else { -ipd_m }, 0.0, 0.0, 0.0].map(f));
        let [x, y, z] = eye.moved;
        w.extend([x, y, z, 0.0].map(f));
        w.extend(eye.foveation.map(f));
        w.extend([eye.planes[0], eye.planes[1], 0, 0]);
    }
    debug_assert_eq!(w.len(), PARAMS_WORDS);
    w
}

const LAYERS: vk::ImageSubresourceRange = vk::ImageSubresourceRange {
    aspect_mask: vk::ImageAspectFlags::COLOR,
    base_mip_level: 0,
    level_count: 1,
    base_array_layer: 0,
    layer_count: 2 * EYES,
};

impl Drop for GpuDepth {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: the motion estimator waits for its submissions before
        // dropping this; destroying null handles is a no-op.
        unsafe {
            if let Some(pool) = self.timestamps {
                dev.destroy_query_pool(pool, None);
            }
            dev.destroy_descriptor_pool(self.pool, None);
            for pipeline in self.pipelines {
                dev.destroy_pipeline(pipeline, None);
            }
            dev.destroy_pipeline_layout(self.pipeline_layout, None);
            dev.destroy_descriptor_set_layout(self.set_layout, None);
            dev.destroy_sampler(self.sampler, None);
            dev.destroy_image_view(self.small.view, None);
            dev.destroy_image(self.small.image, None);
            dev.free_memory(self.small.memory, None);
            for b in [
                &self.cost,
                &self.total,
                &self.blocks,
                &self.votes,
                &self.scale,
                &self.corners,
            ] {
                dev.destroy_buffer(b.buffer, None);
                dev.free_memory(b.memory, None);
            }
        }
        self.params.destroy(dev);
    }
}
