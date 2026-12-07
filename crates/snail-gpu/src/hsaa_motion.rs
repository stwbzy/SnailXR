//! Pre-HSAA GPU scene motion estimator and block-grid pre-dilation (HSAA-4),
//! running pure-Rust compute entry points from `assets/hsaa.spv` at reduced
//! render resolution directly inside `StereoHsaa`'s command buffer.

use std::ffi::CStr;
use std::io::Cursor;

use ash::vk;
use snail_hsaa::kernel::{motion_grid_geometry, MotionFrame, MotionGridGeometry};
use snail_hsaa::{EyeView, ViewMap};

use crate::device::{GpuDevice, GpuError};
use crate::hsaa::{
    destroy_buffer, image_barrier, null_buffer, write_host, EyeSource, GpuImage, GROUP, HSAA_SPV,
    OUTPUT_FORMAT, TEXEL,
};
use crate::motion::{create_buffer, Buffer, DEVICE, HOST};

const PREP_ENTRY: &CStr = c"motion::hsaa_motion_prep_cs";
const DOWN1_ENTRY: &CStr = c"motion::hsaa_motion_down1_cs";
const DOWN2_ENTRY: &CStr = c"motion::hsaa_motion_down2_cs";
const COARSE_ENTRY: &CStr = c"motion::hsaa_motion_coarse_cs";
const L1_ENTRY: &CStr = c"motion::hsaa_motion_l1_cs";
const L0_ENTRY: &CStr = c"motion::hsaa_motion_l0_cs";
const DILATE_ENTRY: &CStr = c"motion::hsaa_motion_dilate_cs";

const PREP_BINDINGS: [vk::DescriptorType; 5] = [
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::SAMPLED_IMAGE,
    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    vk::DescriptorType::STORAGE_IMAGE,
    vk::DescriptorType::STORAGE_IMAGE,
];

const DOWN_BINDINGS: [vk::DescriptorType; 5] = [
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    vk::DescriptorType::STORAGE_IMAGE,
    vk::DescriptorType::STORAGE_IMAGE,
];

const SEARCH_BINDINGS: [vk::DescriptorType; 5] = [
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::STORAGE_BUFFER,
];

const DILATE_BINDINGS: [vk::DescriptorType; 3] = [
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::STORAGE_BUFFER,
    vk::DescriptorType::STORAGE_BUFFER,
];

fn make_set_layout(
    dev: &ash::Device,
    types: &[vk::DescriptorType],
) -> Result<vk::DescriptorSetLayout, vk::Result> {
    let bindings: Vec<_> = types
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
    // SAFETY: valid device handle and stack slice of bindings.
    unsafe {
        dev.create_descriptor_set_layout(
            &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
            None,
        )
    }
}

fn make_pipeline(
    dev: &ash::Device,
    module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    entry: &CStr,
) -> Result<vk::Pipeline, GpuError> {
    let info = vk::ComputePipelineCreateInfo::default()
        .stage(
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(module)
                .name(entry),
        )
        .layout(layout);
    // SAFETY: `module` and `layout` are valid and alive.
    let result = unsafe { dev.create_compute_pipelines(vk::PipelineCache::null(), &[info], None) };
    result.map(|p| p[0]).map_err(|(_, err)| err.into())
}

/// Shared compute pipelines for pre-HSAA scene motion estimation and dilation.
pub(crate) struct HsaaMotionPipelines {
    gpu: GpuDevice,
    prep_set_layout: vk::DescriptorSetLayout,
    down_set_layout: vk::DescriptorSetLayout,
    search_set_layout: vk::DescriptorSetLayout,
    dilate_set_layout: vk::DescriptorSetLayout,
    prep_layout: vk::PipelineLayout,
    down_layout: vk::PipelineLayout,
    search_layout: vk::PipelineLayout,
    dilate_layout: vk::PipelineLayout,
    prep_pipeline: vk::Pipeline,
    down1_pipeline: vk::Pipeline,
    down2_pipeline: vk::Pipeline,
    coarse_pipeline: vk::Pipeline,
    l1_pipeline: vk::Pipeline,
    l0_pipeline: vk::Pipeline,
    dilate_pipeline: vk::Pipeline,
}

impl HsaaMotionPipelines {
    pub(crate) fn new(gpu: &GpuDevice) -> Result<Self, GpuError> {
        let mut this = Self {
            gpu: gpu.clone(),
            prep_set_layout: vk::DescriptorSetLayout::null(),
            down_set_layout: vk::DescriptorSetLayout::null(),
            search_set_layout: vk::DescriptorSetLayout::null(),
            dilate_set_layout: vk::DescriptorSetLayout::null(),
            prep_layout: vk::PipelineLayout::null(),
            down_layout: vk::PipelineLayout::null(),
            search_layout: vk::PipelineLayout::null(),
            dilate_layout: vk::PipelineLayout::null(),
            prep_pipeline: vk::Pipeline::null(),
            down1_pipeline: vk::Pipeline::null(),
            down2_pipeline: vk::Pipeline::null(),
            coarse_pipeline: vk::Pipeline::null(),
            l1_pipeline: vk::Pipeline::null(),
            l0_pipeline: vk::Pipeline::null(),
            dilate_pipeline: vk::Pipeline::null(),
        };
        let dev = &gpu.0.device;
        let words = ash::util::read_spv(&mut Cursor::new(HSAA_SPV))
            .map_err(|_| GpuError::Invalid("HSAA motion: bad SPIR-V"))?;
        // SAFETY: handles are stored in `this` immediately so `Drop` frees
        // any partial set on error; `module` is destroyed before return.
        unsafe {
            this.prep_set_layout = make_set_layout(dev, &PREP_BINDINGS)?;
            this.down_set_layout = make_set_layout(dev, &DOWN_BINDINGS)?;
            this.search_set_layout = make_set_layout(dev, &SEARCH_BINDINGS)?;
            this.dilate_set_layout = make_set_layout(dev, &DILATE_BINDINGS)?;
            let pipe_layout = |set_layout: vk::DescriptorSetLayout| {
                dev.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(std::slice::from_ref(&set_layout)),
                    None,
                )
            };
            this.prep_layout = pipe_layout(this.prep_set_layout)?;
            this.down_layout = pipe_layout(this.down_set_layout)?;
            this.search_layout = pipe_layout(this.search_set_layout)?;
            this.dilate_layout = pipe_layout(this.dilate_set_layout)?;
            let module = dev
                .create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)?;
            let mut build = || -> Result<(), GpuError> {
                this.prep_pipeline = make_pipeline(dev, module, this.prep_layout, PREP_ENTRY)?;
                this.down1_pipeline = make_pipeline(dev, module, this.down_layout, DOWN1_ENTRY)?;
                this.down2_pipeline = make_pipeline(dev, module, this.down_layout, DOWN2_ENTRY)?;
                this.coarse_pipeline =
                    make_pipeline(dev, module, this.search_layout, COARSE_ENTRY)?;
                this.l1_pipeline = make_pipeline(dev, module, this.search_layout, L1_ENTRY)?;
                this.l0_pipeline = make_pipeline(dev, module, this.search_layout, L0_ENTRY)?;
                this.dilate_pipeline =
                    make_pipeline(dev, module, this.dilate_layout, DILATE_ENTRY)?;
                Ok(())
            };
            let res = build();
            dev.destroy_shader_module(module, None);
            res?;
        }
        Ok(this)
    }

    /// Records the pre-HSAA GPU motion estimation & 3×3 pre-dilation into
    /// `cmd` for `eyes`, populating each active eye's bound `motion_out` buffer
    /// before `HsaaKernel::record` runs.
    ///
    /// # Safety
    /// `cmd` is recording on this pipeline's device; all eye resources stay
    /// alive until completion, and each eye's source view is in
    /// `SHADER_READ_ONLY_OPTIMAL`.
    pub(crate) unsafe fn record(&self, cmd: vk::CommandBuffer, eyes: &[&HsaaMotionEye]) {
        if eyes.is_empty() {
            return;
        }
        let dev = &self.gpu.0.device;
        let compute_barrier = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
            .dst_access_mask(vk::AccessFlags::SHADER_READ | vk::AccessFlags::SHADER_WRITE);

        // SAFETY: guaranteed by caller.
        unsafe {
            // Stage 1: L0 prep (rotation warp + YCoCg conversion).
            let mut prep_barriers = Vec::with_capacity(eyes.len() * 3);
            for eye in eyes {
                let w = eye.write_slot();
                let r = 1 - w;
                if !eye.ready_l0[r] {
                    prep_barriers.push(image_barrier(
                        eye.raw_l0[r].image,
                        (
                            vk::ImageLayout::UNDEFINED,
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        ),
                        (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_READ),
                    ));
                }
                prep_barriers.push(image_barrier(
                    eye.raw_l0[w].image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
                prep_barriers.push(image_barrier(
                    eye.warp_l0.image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[compute_barrier],
                &[],
                &prep_barriers,
            );
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.prep_pipeline);
            for eye in eyes {
                let w = eye.write_slot();
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.prep_layout,
                    0,
                    &[eye.prep_sets[w]],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.l0_width.div_ceil(GROUP),
                    eye.geom.l0_height.div_ceil(GROUP),
                    1,
                );
            }

            let active: Vec<&HsaaMotionEye> = eyes
                .iter()
                .copied()
                .filter(|e| e.pending_has_prev)
                .collect();

            // Leave all eyes' `raw_l0[write_slot]` in SHADER_READ_ONLY_OPTIMAL
            // for next frame (or for L0 search if active).
            let mut after_prep = Vec::with_capacity(eyes.len() * 4);
            for eye in eyes {
                let w = eye.write_slot();
                after_prep.push(image_barrier(
                    eye.raw_l0[w].image,
                    (
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                ));
            }
            for eye in &active {
                after_prep.push(image_barrier(
                    eye.warp_l0.image,
                    (
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                ));
                after_prep.push(image_barrier(
                    eye.cur_l1.image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
                after_prep.push(image_barrier(
                    eye.warp_l1.image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &after_prep,
            );

            if active.is_empty() {
                return;
            }

            // Stage 2: L0 -> L1 downsample.
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.down1_pipeline);
            for eye in &active {
                let w = eye.write_slot();
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.down_layout,
                    0,
                    &[eye.down1_sets[w]],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.l1_width.div_ceil(GROUP),
                    eye.geom.l1_height.div_ceil(GROUP),
                    1,
                );
            }
            let mut after_down1 = Vec::with_capacity(active.len() * 4);
            for eye in &active {
                after_down1.push(image_barrier(
                    eye.cur_l1.image,
                    (
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                ));
                after_down1.push(image_barrier(
                    eye.warp_l1.image,
                    (
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                ));
                after_down1.push(image_barrier(
                    eye.cur_l2.image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
                after_down1.push(image_barrier(
                    eye.warp_l2.image,
                    (vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL),
                    (vk::AccessFlags::empty(), vk::AccessFlags::SHADER_WRITE),
                ));
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &after_down1,
            );

            // Stage 3: L1 -> L2 downsample.
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.down2_pipeline);
            for eye in &active {
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.down_layout,
                    0,
                    &[eye.down2_set],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.l2_width.div_ceil(GROUP),
                    eye.geom.l2_height.div_ceil(GROUP),
                    1,
                );
            }
            let mut after_down2 = Vec::with_capacity(active.len() * 2);
            for eye in &active {
                after_down2.push(image_barrier(
                    eye.cur_l2.image,
                    (
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                ));
                after_down2.push(image_barrier(
                    eye.warp_l2.image,
                    (
                        vk::ImageLayout::GENERAL,
                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                    ),
                    (vk::AccessFlags::SHADER_WRITE, vk::AccessFlags::SHADER_READ),
                ));
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &after_down2,
            );

            // Stage 4: Coarse L2 search.
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.coarse_pipeline);
            for eye in &active {
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.search_layout,
                    0,
                    &[eye.coarse_set],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.grid_w.div_ceil(GROUP),
                    eye.geom.grid_h.div_ceil(GROUP),
                    1,
                );
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[compute_barrier],
                &[],
                &[],
            );

            // Stage 5: L1 search.
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.l1_pipeline);
            for eye in &active {
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.search_layout,
                    0,
                    &[eye.l1_set],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.grid_w.div_ceil(GROUP),
                    eye.geom.grid_h.div_ceil(GROUP),
                    1,
                );
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[compute_barrier],
                &[],
                &[],
            );

            // Stage 6: L0 search + quarter-texel refine + residual/confidence.
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.l0_pipeline);
            for eye in &active {
                let w = eye.write_slot();
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.search_layout,
                    0,
                    &[eye.l0_sets[w]],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.grid_w.div_ceil(GROUP),
                    eye.geom.grid_h.div_ceil(GROUP),
                    1,
                );
            }
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::DependencyFlags::empty(),
                &[compute_barrier],
                &[],
                &[],
            );

            // Stage 7: 3×3 median + divergence/shear confidence + dilated activity.
            dev.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.dilate_pipeline);
            for eye in &active {
                dev.cmd_bind_descriptor_sets(
                    cmd,
                    vk::PipelineBindPoint::COMPUTE,
                    self.dilate_layout,
                    0,
                    &[eye.dilate_set],
                    &[],
                );
                dev.cmd_dispatch(
                    cmd,
                    eye.geom.grid_w.div_ceil(GROUP),
                    eye.geom.grid_h.div_ceil(GROUP),
                    1,
                );
            }
        }
    }
}

impl Drop for HsaaMotionPipelines {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: owners drop pipelines only when no submission uses them.
        unsafe {
            for pipe in [
                self.prep_pipeline,
                self.down1_pipeline,
                self.down2_pipeline,
                self.coarse_pipeline,
                self.l1_pipeline,
                self.l0_pipeline,
                self.dilate_pipeline,
            ] {
                dev.destroy_pipeline(pipe, None);
            }
            for layout in [
                self.prep_layout,
                self.down_layout,
                self.search_layout,
                self.dilate_layout,
            ] {
                dev.destroy_pipeline_layout(layout, None);
            }
            for set_layout in [
                self.prep_set_layout,
                self.down_set_layout,
                self.search_set_layout,
                self.dilate_set_layout,
            ] {
                dev.destroy_descriptor_set_layout(set_layout, None);
            }
        }
    }
}

/// One eye's persistent GPU pyramid & motion estimator state.
pub(crate) struct HsaaMotionEye {
    gpu: GpuDevice,
    geom: MotionGridGeometry,
    frame: Buffer,
    raw_l0: [GpuImage; 2],
    ready_l0: [bool; 2],
    warp_l0: GpuImage,
    cur_l1: GpuImage,
    warp_l1: GpuImage,
    cur_l2: GpuImage,
    warp_l2: GpuImage,
    motion_tmp: Buffer,
    motion_mid: Buffer,
    pool: vk::DescriptorPool,
    prep_sets: [vk::DescriptorSet; 2],
    down1_sets: [vk::DescriptorSet; 2],
    down2_set: vk::DescriptorSet,
    coarse_set: vk::DescriptorSet,
    l1_set: vk::DescriptorSet,
    l0_sets: [vk::DescriptorSet; 2],
    dilate_set: vk::DescriptorSet,
    /// Slot holding the last committed L0 image (the next frame writes `1 - current_l0`).
    current_l0: usize,
    has_primed: bool,
    has_prev_motion: bool,
    pending_has_prev: bool,
}

impl HsaaMotionEye {
    pub(crate) fn new(
        gpu: &GpuDevice,
        pipelines: &HsaaMotionPipelines,
        linear_sampler: vk::Sampler,
        output: (u32, u32),
        motion_out_buffer: vk::Buffer,
    ) -> Result<Self, GpuError> {
        let geom = motion_grid_geometry(output.0, output.1);
        let mut this = Self {
            gpu: gpu.clone(),
            geom,
            frame: null_buffer(),
            raw_l0: [GpuImage::NULL, GpuImage::NULL],
            ready_l0: [false; 2],
            warp_l0: GpuImage::NULL,
            cur_l1: GpuImage::NULL,
            warp_l1: GpuImage::NULL,
            cur_l2: GpuImage::NULL,
            warp_l2: GpuImage::NULL,
            motion_tmp: null_buffer(),
            motion_mid: null_buffer(),
            pool: vk::DescriptorPool::null(),
            prep_sets: [vk::DescriptorSet::null(); 2],
            down1_sets: [vk::DescriptorSet::null(); 2],
            down2_set: vk::DescriptorSet::null(),
            coarse_set: vk::DescriptorSet::null(),
            l1_set: vk::DescriptorSet::null(),
            l0_sets: [vk::DescriptorSet::null(); 2],
            dilate_set: vk::DescriptorSet::null(),
            current_l0: 0,
            has_primed: false,
            has_prev_motion: false,
            pending_has_prev: false,
        };
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
        let blocks = (geom.grid_w * geom.grid_h) as u64;
        this.frame = create_buffer(
            gpu,
            std::mem::size_of::<MotionFrame>() as u64,
            storage,
            HOST,
        )?;
        this.motion_tmp = create_buffer(gpu, blocks * TEXEL, storage, DEVICE)?;
        this.motion_mid = create_buffer(gpu, blocks * TEXEL, storage, DEVICE)?;

        let img_usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED;
        for img in &mut this.raw_l0 {
            *img = GpuImage::new(
                gpu,
                (geom.l0_width, geom.l0_height),
                OUTPUT_FORMAT,
                img_usage,
            )?;
        }
        this.warp_l0 = GpuImage::new(
            gpu,
            (geom.l0_width, geom.l0_height),
            OUTPUT_FORMAT,
            img_usage,
        )?;
        this.cur_l1 = GpuImage::new(
            gpu,
            (geom.l1_width, geom.l1_height),
            OUTPUT_FORMAT,
            img_usage,
        )?;
        this.warp_l1 = GpuImage::new(
            gpu,
            (geom.l1_width, geom.l1_height),
            OUTPUT_FORMAT,
            img_usage,
        )?;
        this.cur_l2 = GpuImage::new(
            gpu,
            (geom.l2_width, geom.l2_height),
            OUTPUT_FORMAT,
            img_usage,
        )?;
        this.warp_l2 = GpuImage::new(
            gpu,
            (geom.l2_width, geom.l2_height),
            OUTPUT_FORMAT,
            img_usage,
        )?;

        let dev = &gpu.0.device;
        let sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_BUFFER)
                .descriptor_count(20),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(2),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(16),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(10),
        ];
        // SAFETY: all handles belong to `this` and are destroyed in `Drop`.
        unsafe {
            this.pool = dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(10)
                    .pool_sizes(&sizes),
                None,
            )?;
            let layouts = [
                pipelines.prep_set_layout,
                pipelines.prep_set_layout,
                pipelines.down_set_layout,
                pipelines.down_set_layout,
                pipelines.down_set_layout,
                pipelines.search_set_layout,
                pipelines.search_set_layout,
                pipelines.search_set_layout,
                pipelines.search_set_layout,
                pipelines.dilate_set_layout,
            ];
            let sets = dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(this.pool)
                    .set_layouts(&layouts),
            )?;
            this.prep_sets = [sets[0], sets[1]];
            this.down1_sets = [sets[2], sets[3]];
            this.down2_set = sets[4];
            this.coarse_set = sets[5];
            this.l1_set = sets[6];
            this.l0_sets = [sets[7], sets[8]];
            this.dilate_set = sets[9];

            let buf_info = |b: vk::Buffer| {
                [vk::DescriptorBufferInfo::default()
                    .buffer(b)
                    .range(vk::WHOLE_SIZE)]
            };
            let sampled_info = |view: vk::ImageView| {
                [vk::DescriptorImageInfo::default()
                    .sampler(linear_sampler)
                    .image_view(view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)]
            };
            let storage_img_info = |view: vk::ImageView| {
                [vk::DescriptorImageInfo::default()
                    .image_view(view)
                    .image_layout(vk::ImageLayout::GENERAL)]
            };
            fn w_buf<'a>(
                set: vk::DescriptorSet,
                binding: u32,
                info: &'a [vk::DescriptorBufferInfo; 1],
            ) -> vk::WriteDescriptorSet<'a> {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(binding)
                    .descriptor_type(vk::DescriptorType::STORAGE_BUFFER)
                    .buffer_info(info)
            }
            fn w_img<'a>(
                set: vk::DescriptorSet,
                binding: u32,
                ty: vk::DescriptorType,
                info: &'a [vk::DescriptorImageInfo; 1],
            ) -> vk::WriteDescriptorSet<'a> {
                vk::WriteDescriptorSet::default()
                    .dst_set(set)
                    .dst_binding(binding)
                    .descriptor_type(ty)
                    .image_info(info)
            }
            let w_samp = |set, binding, info| {
                w_img(
                    set,
                    binding,
                    vk::DescriptorType::COMBINED_IMAGE_SAMPLER,
                    info,
                )
            };
            let w_simg =
                |set, binding, info| w_img(set, binding, vk::DescriptorType::STORAGE_IMAGE, info);

            let f_info = buf_info(this.frame.buffer);
            let tmp_info = buf_info(this.motion_tmp.buffer);
            let mid_info = buf_info(this.motion_mid.buffer);
            let out_info = buf_info(motion_out_buffer);

            let raw0_samp = sampled_info(this.raw_l0[0].view);
            let raw1_samp = sampled_info(this.raw_l0[1].view);
            let raw_samps = [&raw0_samp, &raw1_samp];
            let raw0_simg = storage_img_info(this.raw_l0[0].view);
            let raw1_simg = storage_img_info(this.raw_l0[1].view);
            let raw_simgs = [&raw0_simg, &raw1_simg];

            let warp0_samp = sampled_info(this.warp_l0.view);
            let warp0_simg = storage_img_info(this.warp_l0.view);
            let cur1_samp = sampled_info(this.cur_l1.view);
            let cur1_simg = storage_img_info(this.cur_l1.view);
            let warp1_samp = sampled_info(this.warp_l1.view);
            let warp1_simg = storage_img_info(this.warp_l1.view);
            let cur2_samp = sampled_info(this.cur_l2.view);
            let cur2_simg = storage_img_info(this.cur_l2.view);
            let warp2_samp = sampled_info(this.warp_l2.view);
            let warp2_simg = storage_img_info(this.warp_l2.view);

            let mut writes = Vec::with_capacity(38);
            for slot in 0..2usize {
                let prev = 1 - slot;
                // prep_sets[slot]: frame, (source updated in prepare), prev_l0, raw_l0[slot], warp_l0
                writes.push(w_buf(this.prep_sets[slot], 0, &f_info));
                writes.push(w_samp(this.prep_sets[slot], 2, raw_samps[prev]));
                writes.push(w_simg(this.prep_sets[slot], 3, raw_simgs[slot]));
                writes.push(w_simg(this.prep_sets[slot], 4, &warp0_simg));

                // down1_sets[slot]: frame, raw_l0[slot], warp_l0, cur_l1, warp_l1
                writes.push(w_buf(this.down1_sets[slot], 0, &f_info));
                writes.push(w_samp(this.down1_sets[slot], 1, raw_samps[slot]));
                writes.push(w_samp(this.down1_sets[slot], 2, &warp0_samp));
                writes.push(w_simg(this.down1_sets[slot], 3, &cur1_simg));
                writes.push(w_simg(this.down1_sets[slot], 4, &warp1_simg));

                // l0_sets[slot]: frame, raw_l0[slot], warp_l0, motion_mid, motion_tmp
                writes.push(w_buf(this.l0_sets[slot], 0, &f_info));
                writes.push(w_samp(this.l0_sets[slot], 1, raw_samps[slot]));
                writes.push(w_samp(this.l0_sets[slot], 2, &warp0_samp));
                writes.push(w_buf(this.l0_sets[slot], 3, &mid_info));
                writes.push(w_buf(this.l0_sets[slot], 4, &tmp_info));
            }
            // down2_set
            writes.push(w_buf(this.down2_set, 0, &f_info));
            writes.push(w_samp(this.down2_set, 1, &cur1_samp));
            writes.push(w_samp(this.down2_set, 2, &warp1_samp));
            writes.push(w_simg(this.down2_set, 3, &cur2_simg));
            writes.push(w_simg(this.down2_set, 4, &warp2_simg));

            // coarse_set: frame, cur_l2, warp_l2, motion_out (temporal), motion_tmp
            writes.push(w_buf(this.coarse_set, 0, &f_info));
            writes.push(w_samp(this.coarse_set, 1, &cur2_samp));
            writes.push(w_samp(this.coarse_set, 2, &warp2_samp));
            writes.push(w_buf(this.coarse_set, 3, &out_info));
            writes.push(w_buf(this.coarse_set, 4, &tmp_info));

            // l1_set: frame, cur_l1, warp_l1, motion_tmp, motion_mid
            writes.push(w_buf(this.l1_set, 0, &f_info));
            writes.push(w_samp(this.l1_set, 1, &cur1_samp));
            writes.push(w_samp(this.l1_set, 2, &warp1_samp));
            writes.push(w_buf(this.l1_set, 3, &tmp_info));
            writes.push(w_buf(this.l1_set, 4, &mid_info));

            // dilate_set: frame, motion_tmp, motion_out
            writes.push(w_buf(this.dilate_set, 0, &f_info));
            writes.push(w_buf(this.dilate_set, 1, &tmp_info));
            writes.push(w_buf(this.dilate_set, 2, &out_info));

            dev.update_descriptor_sets(&writes, &[]);
        }
        Ok(this)
    }

    #[inline]
    const fn write_slot(&self) -> usize {
        1 - self.current_l0
    }

    pub(crate) fn reset_layouts(&mut self) {
        self.ready_l0 = [false; 2];
        self.has_primed = false;
        self.has_prev_motion = false;
        self.pending_has_prev = false;
    }

    pub(crate) fn prepare(
        &mut self,
        source: &EyeSource,
        render_view: &EyeView,
        output_view: &EyeView,
        previous_view: Option<&EyeView>,
        linear: bool,
        reset: bool,
    ) -> Result<Option<(u32, u32, f32)>, GpuError> {
        let has_prev = !reset && self.has_primed && previous_view.is_some();
        let to_previous = match previous_view {
            Some(prev) if has_prev => ViewMap::new(output_view, prev).projection(),
            _ => Default::default(),
        };
        let mut flags = 0u32;
        if has_prev {
            flags |= MotionFrame::HAS_PREV;
            if self.has_prev_motion {
                flags |= MotionFrame::HAS_TEMPORAL;
            }
        }
        if linear {
            flags |= MotionFrame::LINEAR_INPUT;
        }
        let ok = output_view.intrinsics;
        let mf = MotionFrame {
            to_render: ViewMap::new(output_view, render_view).projection(),
            to_previous,
            source: source.region,
            output_width: ok.width as u32,
            output_height: ok.height as u32,
            l0_width: self.geom.l0_width,
            l0_height: self.geom.l0_height,
            l1_width: self.geom.l1_width,
            l1_height: self.geom.l1_height,
            l2_width: self.geom.l2_width,
            l2_height: self.geom.l2_height,
            grid_w: self.geom.grid_w,
            grid_h: self.geom.grid_h,
            l0_scale: self.geom.l0_scale,
            flags,
        };
        write_host(&self.gpu, &self.frame, motion_frame_bytes(&mf))?;
        let w = self.write_slot();
        let source_info = [vk::DescriptorImageInfo::default()
            .image_view(source.view)
            .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
        // SAFETY: no pending submission references `prep_sets[w]` and `source.view` is valid.
        unsafe {
            self.gpu.0.device.update_descriptor_sets(
                &[vk::WriteDescriptorSet::default()
                    .dst_set(self.prep_sets[w])
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                    .image_info(&source_info)],
                &[],
            );
        }
        self.pending_has_prev = has_prev;
        if has_prev {
            Ok(Some((
                self.geom.grid_w,
                self.geom.grid_h,
                self.geom.block_px,
            )))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn commit(&mut self) {
        self.ready_l0[self.write_slot()] = true;
        self.current_l0 = self.write_slot();
        self.has_primed = true;
        self.has_prev_motion = self.pending_has_prev;
    }
}

impl Drop for HsaaMotionEye {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: owners drop only after all submissions complete; null handles are no-ops.
        unsafe { dev.destroy_descriptor_pool(self.pool, None) };
        for img in &self.raw_l0 {
            img.destroy(dev);
        }
        for img in [
            &self.warp_l0,
            &self.cur_l1,
            &self.warp_l1,
            &self.cur_l2,
            &self.warp_l2,
        ] {
            img.destroy(dev);
        }
        for buf in [&self.frame, &self.motion_tmp, &self.motion_mid] {
            destroy_buffer(dev, buf);
        }
    }
}

fn motion_frame_bytes(frame: &MotionFrame) -> &[u8] {
    // SAFETY: `MotionFrame` is `repr(C)` with only 4-byte scalars (`f32`/`u32`/`i32`)
    // and zero padding (checked by `motion_frame_matches_the_shader_layout`).
    unsafe {
        std::slice::from_raw_parts(
            (frame as *const MotionFrame).cast::<u8>(),
            std::mem::size_of::<MotionFrame>(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_hsaa::kernel::SourceRegion;
    use snail_hsaa::{EyeIntrinsics, Image, Quat};

    #[test]
    fn motion_frame_matches_the_shader_layout() {
        assert_eq!(std::mem::size_of::<MotionFrame>(), 232);
        assert_eq!(std::mem::align_of::<MotionFrame>(), 4);
    }

    fn upload_image(
        gpu: &GpuDevice,
        cmd: vk::CommandBuffer,
        fence: vk::Fence,
        img: &Image,
    ) -> (GpuImage, Buffer) {
        let (w, h) = (img.width() as u32, img.height() as u32);
        let tex = GpuImage::new(
            gpu,
            (w, h),
            vk::Format::R32G32B32A32_SFLOAT,
            vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST,
        )
        .unwrap();
        let mut floats = Vec::with_capacity((w * h * 4) as usize);
        for p in img.pixels() {
            floats.extend_from_slice(&[p[0], p[1], p[2], 1.0]);
        }
        let staging = create_buffer(
            gpu,
            (floats.len() * 4) as u64,
            vk::BufferUsageFlags::TRANSFER_SRC,
            HOST,
        )
        .unwrap();
        let bytes =
            unsafe { std::slice::from_raw_parts(floats.as_ptr().cast::<u8>(), floats.len() * 4) };
        write_host(gpu, &staging, bytes).unwrap();
        let dev = &gpu.0.device;
        unsafe {
            dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                .unwrap();
            dev.begin_command_buffer(
                cmd,
                &vk::CommandBufferBeginInfo::default()
                    .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
            )
            .unwrap();
            dev.cmd_pipeline_barrier(
                cmd,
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
                cmd,
                staging.buffer,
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
                        width: w,
                        height: h,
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
            dev.end_command_buffer(cmd).unwrap();
            dev.reset_fences(&[fence]).unwrap();
            let cmds = [cmd];
            {
                let _q = gpu.0.queue_lock.lock().unwrap();
                dev.queue_submit(
                    gpu.0.queue,
                    &[vk::SubmitInfo::default().command_buffers(&cmds)],
                    fence,
                )
                .unwrap();
            }
            dev.wait_for_fences(&[fence], true, 5_000_000_000).unwrap();
        }
        (tex, staging)
    }

    #[test]
    fn gpu_motion_tracks_moving_object_rotation_and_ui_flash() {
        let software = std::env::var("SNAILXR_GPU_TEST_SOFTWARE").is_ok_and(|v| v == "1");
        let gpu = match GpuDevice::create_compute_test(software) {
            Ok(g) if g.has_vulkan_memory_model() => g,
            _ => return,
        };
        let (ow, oh) = (384u32, 384u32);
        let (rw, rh) = (128u32, 128u32);
        let geom = motion_grid_geometry(ow, oh);
        let blocks = (geom.grid_w * geom.grid_h) as usize;
        let dev = &gpu.0.device;
        let pipelines = HsaaMotionPipelines::new(&gpu).unwrap();
        let sampler = unsafe {
            dev.create_sampler(
                &vk::SamplerCreateInfo::default()
                    .mag_filter(vk::Filter::LINEAR)
                    .min_filter(vk::Filter::LINEAR)
                    .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                    .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                    .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                None,
            )
            .unwrap()
        };
        let motion_out = create_buffer(
            &gpu,
            blocks as u64 * TEXEL,
            vk::BufferUsageFlags::STORAGE_BUFFER | vk::BufferUsageFlags::TRANSFER_SRC,
            DEVICE,
        )
        .unwrap();
        let readback = create_buffer(
            &gpu,
            blocks as u64 * TEXEL,
            vk::BufferUsageFlags::TRANSFER_DST,
            crate::motion::HOST_READ,
        )
        .unwrap();
        let mut eye =
            HsaaMotionEye::new(&gpu, &pipelines, sampler, (ow, oh), motion_out.buffer).unwrap();
        let pool = unsafe {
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
                    .command_pool(pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
            .unwrap()[0]
        };
        let fence = unsafe {
            dev.create_fence(&vk::FenceCreateInfo::default(), None)
                .unwrap()
        };

        let out_k = EyeIntrinsics::symmetric(0.5, ow as usize, oh as usize);
        let render_k = out_k.scaled_to(rw as usize, rh as usize);
        let render_world = |q: Quat, obj_center: Option<[f32; 2]>, ui_flash: bool| {
            Image::from_fn(rw as usize, rh as usize, |x, y| {
                let r = render_k.ray(x as f32 + 0.5, y as f32 + 0.5);
                let d = q.rotate(r);
                let (u, v) = (d[0] / -d[2], d[1] / -d[2]);
                let sx = u * ow as f32;
                let sy = -v * oh as f32;
                let tex = ((u * 24.0).sin() * (v * 24.0).cos()) * 0.5 + 0.5;
                let mut c = [0.02 + 0.04 * tex, 0.02 + 0.03 * tex, 0.03 + 0.05 * tex];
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
                if ui_flash && sx.abs() < 48.0 && (sy - 80.0).abs() < 32.0 {
                    c = [0.05, 0.75, 0.85];
                }
                c
            })
            .unwrap()
        };

        let mut step = |q: Quat,
                        prev_q: Option<Quat>,
                        obj: Option<[f32; 2]>,
                        ui: bool,
                        reset: bool|
         -> Vec<[f32; 4]> {
            let img = render_world(q, obj, ui);
            let (tex, stg) = upload_image(&gpu, cmd, fence, &img);
            let src = EyeSource {
                view: tex.view,
                region: SourceRegion::WHOLE,
                size: (rw, rh),
            };
            let rv = EyeView::new(q, render_k);
            let ov = EyeView::new(q, out_k);
            let prev = prev_q.map(|pq| EyeView::new(pq, out_k));
            let res = eye
                .prepare(&src, &rv, &ov, prev.as_ref(), true, reset)
                .unwrap();
            unsafe {
                dev.reset_command_buffer(cmd, vk::CommandBufferResetFlags::empty())
                    .unwrap();
                dev.begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .unwrap();
                pipelines.record(cmd, &[&eye]);
                if res.is_some() {
                    dev.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[vk::MemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)],
                        &[],
                        &[],
                    );
                    dev.cmd_copy_buffer(
                        cmd,
                        motion_out.buffer,
                        readback.buffer,
                        &[vk::BufferCopy::default().size(blocks as u64 * TEXEL)],
                    );
                    dev.cmd_pipeline_barrier(
                        cmd,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::HOST,
                        vk::DependencyFlags::empty(),
                        &[vk::MemoryBarrier::default()
                            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                            .dst_access_mask(vk::AccessFlags::HOST_READ)],
                        &[],
                        &[],
                    );
                }
                dev.end_command_buffer(cmd).unwrap();
                dev.reset_fences(&[fence]).unwrap();
                let cmds = [cmd];
                {
                    let _q = gpu.0.queue_lock.lock().unwrap();
                    dev.queue_submit(
                        gpu.0.queue,
                        &[vk::SubmitInfo::default().command_buffers(&cmds)],
                        fence,
                    )
                    .unwrap();
                }
                dev.wait_for_fences(&[fence], true, 5_000_000_000).unwrap();
            }
            eye.commit();
            tex.destroy(dev);
            destroy_buffer(dev, &stg);
            if res.is_none() {
                return Vec::new();
            }
            let mapped = unsafe {
                dev.map_memory(
                    readback.memory,
                    0,
                    blocks as u64 * TEXEL,
                    vk::MemoryMapFlags::empty(),
                )
                .unwrap()
            };
            let words = unsafe { std::slice::from_raw_parts(mapped.cast::<f32>(), blocks * 4) };
            let out: Vec<[f32; 4]> = words.as_chunks::<4>().0.to_vec();
            unsafe { dev.unmap_memory(readback.memory) };
            out
        };

        // Case A: Static textured scene with head rotation -> zero motion & is_static.
        let q0 = Quat::IDENTITY;
        let q1 = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.01);
        assert!(step(q0, None, None, false, true).is_empty());
        let static_field = step(q1, Some(q0), None, false, false);
        let mut interior_total = 0;
        let mut interior_static = 0;
        let mut interior_mags = Vec::new();
        for by in 2..geom.grid_h - 2 {
            for bx in 2..geom.grid_w - 2 {
                let v = static_field[(by * geom.grid_w + bx) as usize];
                interior_total += 1;
                if v[3] <= 0.25 {
                    interior_static += 1;
                }
                interior_mags.push((v[0] * v[0] + v[1] * v[1]).sqrt());
            }
        }
        interior_mags.sort_by(f32::total_cmp);
        let med_static = interior_mags[interior_mags.len() / 2];
        assert!(
            med_static < 0.5 && interior_static * 2 > interior_total,
            "static rotated scene falsely detected motion: med={med_static}, static={interior_static}/{interior_total}"
        );

        // Case B: Bright textured square moving [+16, -8] output px/frame over dark room + head turn.
        let q2 = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.02);
        let q3 = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.03);
        let _ = step(q2, Some(q1), Some([-16.0, 8.0]), false, true);
        let _ = step(q2, Some(q2), Some([-16.0, 8.0]), false, true);
        let move_field = step(q3, Some(q2), Some([0.0, 0.0]), false, false);
        let cx = geom.grid_w / 2;
        let cy = geom.grid_h / 2;
        let mut best_center: Option<[f32; 4]> = None;
        let mut best_err = f32::INFINITY;
        for by in cy.saturating_sub(2)..=(cy + 2).min(geom.grid_h - 1) {
            for bx in cx.saturating_sub(2)..=(cx + 2).min(geom.grid_w - 1) {
                let m = move_field[(by * geom.grid_w + bx) as usize];
                let err = (m[0] - 16.0).abs() + (m[1] + 8.0).abs();
                if err < best_err {
                    best_err = err;
                    best_center = Some(m);
                }
            }
        }
        let mc = best_center.unwrap();
        assert!(
            (mc[0] - 16.0).abs() <= 2.5
                && (mc[1] + 8.0).abs() <= 2.5
                && mc[2] > 0.4
                && mc[3] >= 12.0,
            "moving square missed target [+16, -8]: got {mc:?}"
        );

        // Case C: Sudden UI flash over static scene triggers dilated_activity > 0.25.
        let _ = step(q0, None, None, false, true);
        let ui_field = step(q0, Some(q0), None, true, false);
        let ui_by = ((oh as f32 * 0.5 + 80.0) / geom.block_px) as u32;
        let ui_m = ui_field[(ui_by * geom.grid_w + cx) as usize];
        assert!(
            ui_m[3] > 0.25,
            "sudden UI flash failed to raise dilated_activity > 0.25: {ui_m:?}"
        );

        unsafe {
            dev.destroy_fence(fence, None);
            dev.destroy_command_pool(pool, None);
            dev.destroy_sampler(sampler, None);
        }
        destroy_buffer(dev, &motion_out);
        destroy_buffer(dev, &readback);
    }
}
