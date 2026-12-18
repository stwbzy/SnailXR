//! Real Vulkan GPU Dual-Kawase backdrop blur for visionOS glass surfaces (`Con blur` mode).
//!
//! When `OverlayFrameOutput::glass_blur_quads` is empty (`Sin blur` default), this
//! module does zero GPU work (`0 µs`). When non-empty, each frame executes:
//! 1. Downsample PCVR stereo stream (`glass_blur_down.comp`) OR sample Zen sky cube
//!    (`glass_blur_sky.comp`) into a `256×256×2` `R16G16B16A16_SFLOAT` buffer (`mip0`).
//! 2. 4-pass Dual Kawase compute pyramid (`256 -> 128 -> 64 -> 128 -> 256`).
//! 3. Per-eye rounded-rectangle SDF composition (`glass_blur_apply.{vert,frag}`) into
//!    a `512×512×2` OpenXR projection swapchain layered directly behind UI quads.

#[cfg(target_os = "android")]
use crate::overlay::MAX_GLASS_BLUR_QUADS;
use crate::overlay::{GlassBlurQuad, RigidPose};

#[cfg(target_os = "android")]
pub(crate) const BLUR_TARGET_EXTENT: u32 = 512;
#[cfg(target_os = "android")]
pub(crate) const BLUR_MIP0_EXTENT: u32 = 256;
#[cfg(target_os = "android")]
pub(crate) const BLUR_MIP1_EXTENT: u32 = 128;
#[cfg(target_os = "android")]
pub(crate) const BLUR_MIP2_EXTENT: u32 = 64;

const SHADER_DOWN: &[u8] = include_bytes!("../shaders/glass_blur_down.comp.spv");
const SHADER_SKY: &[u8] = include_bytes!("../shaders/glass_blur_sky.comp.spv");
const SHADER_KAWASE: &[u8] = include_bytes!("../shaders/glass_blur_kawase.comp.spv");
const SHADER_APPLY_VERT: &[u8] = include_bytes!("../shaders/glass_blur_apply.vert.spv");
const SHADER_APPLY_FRAG: &[u8] = include_bytes!("../shaders/glass_blur_apply.frag.spv");

pub(crate) fn rotate_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
    let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
    let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
    [
        v[0] + q[3] * tx + (q[1] * tz - q[2] * ty),
        v[1] + q[3] * ty + (q[2] * tx - q[0] * tz),
        v[2] + q[3] * tz + (q[0] * ty - q[1] * tx),
    ]
}

pub(crate) fn conj_quat(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

pub(crate) fn mul_quat(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Column-major world -> Vulkan clip matrix for an OpenXR stereo eye (`[l, r, u, d]` radians).
pub(crate) fn eye_view_proj_matrix(eye_pose: RigidPose, fov: [f32; 4]) -> [[f32; 4]; 4] {
    let tan_l = fov[0].tan();
    let tan_r = fov[1].tan();
    let tan_u = fov[2].tan();
    let tan_d = fov[3].tan();

    let inv_w = 1.0 / (tan_r - tan_l);
    let inv_h = 1.0 / (tan_u - tan_d);
    let a_x = 2.0 * inv_w;
    let b_x = (tan_r + tan_l) * inv_w;
    // Vulkan clip Y points down: +tan_u maps to -1 (top), tan_d maps to +1 (bottom).
    let a_y = -2.0 * inv_h;
    let b_y = -(tan_u + tan_d) * inv_h;

    let near = 0.05_f32;
    let far = 80.0_f32;
    let q_z = -far / (far - near);
    let c_z = -(far * near) / (far - near);

    let proj = [
        [a_x, 0.0, 0.0, 0.0],
        [0.0, a_y, 0.0, 0.0],
        [b_x, b_y, q_z, -1.0],
        [0.0, 0.0, c_z, 0.0],
    ];

    let inv_q = conj_quat(eye_pose.orientation);
    let r_x = rotate_quat(inv_q, [1.0, 0.0, 0.0]);
    let r_y = rotate_quat(inv_q, [0.0, 1.0, 0.0]);
    let r_z = rotate_quat(inv_q, [0.0, 0.0, 1.0]);
    let p = eye_pose.position;
    let t = rotate_quat(inv_q, [-p[0], -p[1], -p[2]]);

    let view = [
        [r_x[0], r_x[1], r_x[2], 0.0],
        [r_y[0], r_y[1], r_y[2], 0.0],
        [r_z[0], r_z[1], r_z[2], 0.0],
        [t[0], t[1], t[2], 1.0],
    ];
    mul_mat4(proj, view)
}

pub(crate) fn mul_mat4(a: [[f32; 4]; 4], b: [[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut out = [[0.0_f32; 4]; 4];
    for col in 0..4 {
        for row in 0..4 {
            out[col][row] = a[0][row] * b[col][0]
                + a[1][row] * b[col][1]
                + a[2][row] * b[col][2]
                + a[3][row] * b[col][3];
        }
    }
    out
}

/// CPU reference of `glass_blur_sky.comp` ray direction for unit testing.
#[cfg(test)]
pub(crate) fn sky_ray_dir(
    uv: [f32; 2],
    fov: [f32; 4],
    eye_quat: [f32; 4],
    sky_quat: [f32; 4],
) -> [f32; 3] {
    let tan_l = fov[0].tan();
    let tan_r = fov[1].tan();
    let tan_u = fov[2].tan();
    let tan_d = fov[3].tan();
    let rx = tan_l + (tan_r - tan_l) * uv[0];
    let ry = tan_u + (tan_d - tan_u) * uv[1];
    let len = (rx * rx + ry * ry + 1.0).sqrt();
    let local = [rx / len, ry / len, -1.0 / len];
    let eye_to_sky = mul_quat(conj_quat(sky_quat), eye_quat);
    rotate_quat(eye_to_sky, local)
}

#[cfg(any(target_os = "android", test))]
#[repr(C)]
#[derive(Clone, Copy)]
struct QuadDataGpu {
    center_radius: [f32; 4],
    right_half: [f32; 4],
    up_half: [f32; 4],
}

#[cfg(target_os = "android")]
#[repr(C)]
#[derive(Clone, Copy)]
struct ApplyUbo {
    eye_view_proj: [[[f32; 4]; 4]; 2],
    quads: [QuadDataGpu; MAX_GLASS_BLUR_QUADS],
}

fn pack_quad_gpu(q: GlassBlurQuad) -> QuadDataGpu {
    let hw = q.size[0] * 0.5;
    let hh = q.size[1] * 0.5;
    let right = rotate_quat(q.pose.orientation, [1.0, 0.0, 0.0]);
    let up = rotate_quat(q.pose.orientation, [0.0, 1.0, 0.0]);
    QuadDataGpu {
        center_radius: [
            q.pose.position[0],
            q.pose.position[1],
            q.pose.position[2],
            q.corner_radius_m,
        ],
        right_half: [right[0] * hw, right[1] * hw, right[2] * hw, hw],
        up_half: [up[0] * hh, up[1] * hh, up[2] * hh, hh],
    }
}

#[cfg(target_os = "android")]
mod android_impl {
    use super::*;
    use crate::android::{BootstrapError, VulkanContext, MAX_SWAPCHAIN_IMAGE_COUNT};
    use ash::vk::{self, Handle};
    use openxr as xr;
    use snail_core::FoveationParams;

    const LINEAR_FOV: [f32; 4] = [0.5, 0.5, 1.0, 1.0];
    const MIP_FORMAT: vk::Format = vk::Format::R16G16B16A16_SFLOAT;

    #[repr(C)]
    struct DownPush {
        src_rects: [[f32; 4]; 2],
        fov_warp: [[f32; 4]; 2],
        texel_size: [f32; 2],
    }

    #[repr(C)]
    struct SkyPush {
        eye_to_sky_quat: [[f32; 4]; 2],
        fov_tan: [[f32; 4]; 2],
    }

    #[repr(C)]
    struct KawasePush {
        src_texel: [f32; 2],
        mode: u32,
        radius: f32,
    }

    #[repr(C)]
    struct ApplyPush {
        eye: u32,
        brightness: f32,
    }

    pub(crate) enum BlurSourceInput {
        Pcvr {
            revision: u64,
            image: vk::Image,
            view: vk::ImageView,
            extent: vk::Extent2D,
            eye_x: [(i32, i32); 2],
            foveation: Option<FoveationParams>,
        },
        Sky {
            cube_view: vk::ImageView,
            sky_orientation: [f32; 4],
        },
    }

    struct MipTarget {
        image: vk::Image,
        memory: vk::DeviceMemory,
        view: vk::ImageView,
        extent: u32,
    }

    struct Slot {
        color_views: [vk::ImageView; 2],
        framebuffers: [vk::Framebuffer; 2],
        command: vk::CommandBuffer,
        fence: vk::Fence,
        down_set: vk::DescriptorSet,
        apply_set: vk::DescriptorSet,
        ubo_buffer: vk::Buffer,
        ubo_memory: vk::DeviceMemory,
        ubo_mapped: *mut ApplyUbo,
        source_revision: u64,
        timing_pending: bool,
    }

    pub(crate) struct GlassBlurLayer {
        device: ash::Device,
        queue: vk::Queue,
        swapchain: xr::Swapchain<xr::Vulkan>,
        extent: vk::Extent2D,
        command_pool: vk::CommandPool,
        descriptor_pool: vk::DescriptorPool,
        sampler: vk::Sampler,
        compute_layout: vk::DescriptorSetLayout,
        apply_layout: vk::DescriptorSetLayout,
        down_pipe_layout: vk::PipelineLayout,
        sky_pipe_layout: vk::PipelineLayout,
        kawase_pipe_layout: vk::PipelineLayout,
        apply_pipe_layout: vk::PipelineLayout,
        down_pipe: vk::Pipeline,
        sky_pipe: vk::Pipeline,
        kawase_pipe: vk::Pipeline,
        apply_pipe: vk::Pipeline,
        render_pass: vk::RenderPass,
        shaders: [vk::ShaderModule; 5],
        mips: [MipTarget; 3],
        kawase_sets: [vk::DescriptorSet; 4],
        query_pool: vk::QueryPool,
        timestamp_timing: Option<(f32, u32)>,
        slots: Vec<Slot>,
        last_gpu_us: u32,
    }

    unsafe impl Send for GlassBlurLayer {}

    fn as_bytes<T>(val: &T) -> &[u8] {
        // SAFETY: all push-constant structs are `#[repr(C)]` plain data.
        unsafe {
            std::slice::from_raw_parts((val as *const T).cast::<u8>(), std::mem::size_of::<T>())
        }
    }

    fn find_mem(
        props: &vk::PhysicalDeviceMemoryProperties,
        bits: u32,
        wanted: vk::MemoryPropertyFlags,
    ) -> Option<u32> {
        props.memory_types[..props.memory_type_count as usize]
            .iter()
            .enumerate()
            .find(|(index, mt)| bits & (1_u32 << index) != 0 && mt.property_flags.contains(wanted))
            .map(|(index, _)| index as u32)
    }

    fn create_shader(device: &ash::Device, spv: &[u8]) -> Result<vk::ShaderModule, BootstrapError> {
        let mut words = Vec::with_capacity(spv.len() / 4);
        for chunk in spv.as_chunks::<4>().0 {
            words.push(u32::from_le_bytes(*chunk));
        }
        // SAFETY: valid SPIR-V module created on live `device`.
        unsafe {
            device.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
        }
        .map_err(|error| BootstrapError::new("create blur shader module", error))
    }

    fn create_mip_target(
        device: &ash::Device,
        mem_props: &vk::PhysicalDeviceMemoryProperties,
        extent: u32,
    ) -> Result<MipTarget, BootstrapError> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(MIP_FORMAT)
            .extent(vk::Extent3D {
                width: extent,
                height: extent,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(2)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: valid device and memory allocation.
        unsafe {
            let image = device
                .create_image(&info, None)
                .map_err(|error| BootstrapError::new("create blur mip image", error))?;
            let req = device.get_image_memory_requirements(image);
            let Some(idx) = find_mem(
                mem_props,
                req.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .or_else(|| {
                find_mem(
                    mem_props,
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::empty(),
                )
            }) else {
                device.destroy_image(image, None);
                return Err(BootstrapError::new(
                    "select blur mip memory",
                    "no compatible type",
                ));
            };
            let memory = match device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(idx),
                None,
            ) {
                Ok(m) => m,
                Err(error) => {
                    device.destroy_image(image, None);
                    return Err(BootstrapError::new("allocate blur mip memory", error));
                }
            };
            if let Err(error) = device.bind_image_memory(image, memory, 0) {
                device.free_memory(memory, None);
                device.destroy_image(image, None);
                return Err(BootstrapError::new("bind blur mip memory", error));
            }
            let view = match device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(image)
                    .view_type(vk::ImageViewType::TYPE_2D_ARRAY)
                    .format(MIP_FORMAT)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: 2,
                    }),
                None,
            ) {
                Ok(v) => v,
                Err(error) => {
                    device.free_memory(memory, None);
                    device.destroy_image(image, None);
                    return Err(BootstrapError::new("create blur mip view", error));
                }
            };
            Ok(MipTarget {
                image,
                memory,
                view,
                extent,
            })
        }
    }

    impl GlassBlurLayer {
        pub(crate) fn create(
            session: &xr::Session<xr::Vulkan>,
            vulkan: &VulkanContext,
            format: vk::Format,
        ) -> Result<Self, BootstrapError> {
            let extent = vk::Extent2D {
                width: BLUR_TARGET_EXTENT,
                height: BLUR_TARGET_EXTENT,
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
                .map_err(|error| BootstrapError::new("create glass blur swapchain", error))?;
            let images: Vec<vk::Image> = swapchain
                .enumerate_images()
                .map_err(|error| BootstrapError::new("enumerate blur swapchain images", error))?
                .into_iter()
                .map(vk::Image::from_raw)
                .collect();
            if images.is_empty() || images.len() > MAX_SWAPCHAIN_IMAGE_COUNT {
                return Err(BootstrapError::new(
                    "validate blur swapchain",
                    format!("unexpected swapchain image count {}", images.len()),
                ));
            }

            let device = vulkan.device().clone();
            // SAFETY: `vulkan` instance/device are live for the OpenXR session lifetime.
            let mem_props = unsafe {
                vulkan
                    .instance
                    .get_physical_device_memory_properties(vulkan.physical_device)
            };
            let props = unsafe {
                vulkan
                    .instance
                    .get_physical_device_properties(vulkan.physical_device)
            };
            let valid_bits = unsafe {
                vulkan
                    .instance
                    .get_physical_device_queue_family_properties(vulkan.physical_device)
            }
            .get(vulkan.queue_family_index as usize)
            .map_or(0, |f| f.timestamp_valid_bits);
            let timestamp_timing = (valid_bits > 0 && props.limits.timestamp_period > 0.0)
                .then_some((props.limits.timestamp_period, valid_bits));

            let command_pool = unsafe {
                device.create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(vulkan.queue_family_index)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur command pool", error))?;

            let mips = [
                create_mip_target(&device, &mem_props, BLUR_MIP0_EXTENT)?,
                create_mip_target(&device, &mem_props, BLUR_MIP1_EXTENT)?,
                create_mip_target(&device, &mem_props, BLUR_MIP2_EXTENT)?,
            ];

            let mut program = Self {
                device: device.clone(),
                queue: vulkan.queue,
                swapchain,
                extent,
                command_pool,
                descriptor_pool: vk::DescriptorPool::null(),
                sampler: vk::Sampler::null(),
                compute_layout: vk::DescriptorSetLayout::null(),
                apply_layout: vk::DescriptorSetLayout::null(),
                down_pipe_layout: vk::PipelineLayout::null(),
                sky_pipe_layout: vk::PipelineLayout::null(),
                kawase_pipe_layout: vk::PipelineLayout::null(),
                apply_pipe_layout: vk::PipelineLayout::null(),
                down_pipe: vk::Pipeline::null(),
                sky_pipe: vk::Pipeline::null(),
                kawase_pipe: vk::Pipeline::null(),
                apply_pipe: vk::Pipeline::null(),
                render_pass: vk::RenderPass::null(),
                shaders: [vk::ShaderModule::null(); 5],
                mips,
                kawase_sets: [vk::DescriptorSet::null(); 4],
                query_pool: vk::QueryPool::null(),
                timestamp_timing,
                slots: Vec::with_capacity(images.len()),
                last_gpu_us: 0,
            };

            unsafe {
                program.init_pipelines_and_slots(&mem_props, format, &images)?;
            }
            log::info!(
                "glass blur pipeline ready: {}x{}x2 images={} timestamps={}",
                extent.width,
                extent.height,
                images.len(),
                program.timestamp_timing.is_some()
            );
            Ok(program)
        }

        unsafe fn init_pipelines_and_slots(
            &mut self,
            mem_props: &vk::PhysicalDeviceMemoryProperties,
            format: vk::Format,
            images: &[vk::Image],
        ) -> Result<(), BootstrapError> {
            let device = self.device.clone();
            self.sampler = unsafe {
                device.create_sampler(
                    &vk::SamplerCreateInfo::default()
                        .mag_filter(vk::Filter::LINEAR)
                        .min_filter(vk::Filter::LINEAR)
                        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
                        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
                        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur sampler", error))?;

            let comp_bindings = [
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
            self.compute_layout = unsafe {
                device.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&comp_bindings),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur compute layout", error))?;

            let apply_bindings = [
                vk::DescriptorSetLayoutBinding::default()
                    .binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::FRAGMENT),
                vk::DescriptorSetLayoutBinding::default()
                    .binding(1)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(1)
                    .stage_flags(vk::ShaderStageFlags::VERTEX),
            ];
            self.apply_layout = unsafe {
                device.create_descriptor_set_layout(
                    &vk::DescriptorSetLayoutCreateInfo::default().bindings(&apply_bindings),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur apply layout", error))?;

            self.down_pipe_layout = unsafe {
                device.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[self.compute_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .offset(0)
                            .size(std::mem::size_of::<DownPush>() as u32)]),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur down pipeline layout", error))?;

            self.sky_pipe_layout = unsafe {
                device.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[self.compute_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .offset(0)
                            .size(std::mem::size_of::<SkyPush>() as u32)]),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur sky pipeline layout", error))?;

            self.kawase_pipe_layout = unsafe {
                device.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[self.compute_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(vk::ShaderStageFlags::COMPUTE)
                            .offset(0)
                            .size(std::mem::size_of::<KawasePush>() as u32)]),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur kawase pipeline layout", error))?;

            self.apply_pipe_layout = unsafe {
                device.create_pipeline_layout(
                    &vk::PipelineLayoutCreateInfo::default()
                        .set_layouts(&[self.apply_layout])
                        .push_constant_ranges(&[vk::PushConstantRange::default()
                            .stage_flags(
                                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                            )
                            .offset(0)
                            .size(std::mem::size_of::<ApplyPush>() as u32)]),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur apply pipeline layout", error))?;

            self.shaders = [
                create_shader(&device, SHADER_DOWN)?,
                create_shader(&device, SHADER_SKY)?,
                create_shader(&device, SHADER_KAWASE)?,
                create_shader(&device, SHADER_APPLY_VERT)?,
                create_shader(&device, SHADER_APPLY_FRAG)?,
            ];

            let entry = c"main";
            let comp_infos = [
                vk::ComputePipelineCreateInfo::default()
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(self.shaders[0])
                            .name(entry),
                    )
                    .layout(self.down_pipe_layout),
                vk::ComputePipelineCreateInfo::default()
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(self.shaders[1])
                            .name(entry),
                    )
                    .layout(self.sky_pipe_layout),
                vk::ComputePipelineCreateInfo::default()
                    .stage(
                        vk::PipelineShaderStageCreateInfo::default()
                            .stage(vk::ShaderStageFlags::COMPUTE)
                            .module(self.shaders[2])
                            .name(entry),
                    )
                    .layout(self.kawase_pipe_layout),
            ];
            let comp_pipes = unsafe {
                device.create_compute_pipelines(vk::PipelineCache::null(), &comp_infos, None)
            }
            .map_err(|(_, error)| BootstrapError::new("create blur compute pipelines", error))?;
            self.down_pipe = comp_pipes[0];
            self.sky_pipe = comp_pipes[1];
            self.kawase_pipe = comp_pipes[2];

            // Graphics render pass (per-eye swapchain color attachment, cleared to transparent 0).
            let attachments = [vk::AttachmentDescription::default()
                .format(format)
                .samples(vk::SampleCountFlags::TYPE_1)
                .load_op(vk::AttachmentLoadOp::CLEAR)
                .store_op(vk::AttachmentStoreOp::STORE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .final_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)];
            let color_ref = [vk::AttachmentReference {
                attachment: 0,
                layout: vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL,
            }];
            let subpass = [vk::SubpassDescription::default()
                .pipeline_bind_point(vk::PipelineBindPoint::GRAPHICS)
                .color_attachments(&color_ref)];
            let dep = [vk::SubpassDependency::default()
                .src_subpass(vk::SUBPASS_EXTERNAL)
                .dst_subpass(0)
                .src_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                .dst_stage_mask(vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)];
            self.render_pass = unsafe {
                device.create_render_pass(
                    &vk::RenderPassCreateInfo::default()
                        .attachments(&attachments)
                        .subpasses(&subpass)
                        .dependencies(&dep),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur render pass", error))?;

            let stages = [
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::VERTEX)
                    .module(self.shaders[3])
                    .name(entry),
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(self.shaders[4])
                    .name(entry),
            ];
            let vertex_input = vk::PipelineVertexInputStateCreateInfo::default();
            let input_assembly = vk::PipelineInputAssemblyStateCreateInfo::default()
                .topology(vk::PrimitiveTopology::TRIANGLE_LIST);
            let viewport = [vk::Viewport {
                x: 0.0,
                y: 0.0,
                width: self.extent.width as f32,
                height: self.extent.height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }];
            let scissor = [vk::Rect2D {
                offset: vk::Offset2D { x: 0, y: 0 },
                extent: self.extent,
            }];
            let viewport_state = vk::PipelineViewportStateCreateInfo::default()
                .viewports(&viewport)
                .scissors(&scissor);
            let raster = vk::PipelineRasterizationStateCreateInfo::default()
                .polygon_mode(vk::PolygonMode::FILL)
                .cull_mode(vk::CullModeFlags::NONE)
                .line_width(1.0);
            let multisample = vk::PipelineMultisampleStateCreateInfo::default()
                .rasterization_samples(vk::SampleCountFlags::TYPE_1);
            let blend_attach = [vk::PipelineColorBlendAttachmentState::default()
                .blend_enable(true)
                .src_color_blend_factor(vk::BlendFactor::ONE)
                .dst_color_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .color_blend_op(vk::BlendOp::ADD)
                .src_alpha_blend_factor(vk::BlendFactor::ONE)
                .dst_alpha_blend_factor(vk::BlendFactor::ONE_MINUS_SRC_ALPHA)
                .alpha_blend_op(vk::BlendOp::ADD)
                .color_write_mask(vk::ColorComponentFlags::RGBA)];
            let color_blend =
                vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attach);
            let gfx_info = [vk::GraphicsPipelineCreateInfo::default()
                .stages(&stages)
                .vertex_input_state(&vertex_input)
                .input_assembly_state(&input_assembly)
                .viewport_state(&viewport_state)
                .rasterization_state(&raster)
                .multisample_state(&multisample)
                .color_blend_state(&color_blend)
                .layout(self.apply_pipe_layout)
                .render_pass(self.render_pass)
                .subpass(0)];
            self.apply_pipe = unsafe {
                device.create_graphics_pipelines(vk::PipelineCache::null(), &gfx_info, None)
            }
            .map_err(|(_, error)| BootstrapError::new("create blur apply pipeline", error))?[0];

            let slot_count = images.len() as u32;
            let total_sets = slot_count * 2 + 4;
            let pool_sizes = [
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .descriptor_count(slot_count * 2 + 4),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::STORAGE_IMAGE)
                    .descriptor_count(slot_count + 4),
                vk::DescriptorPoolSize::default()
                    .ty(vk::DescriptorType::UNIFORM_BUFFER)
                    .descriptor_count(slot_count),
            ];
            self.descriptor_pool = unsafe {
                device.create_descriptor_pool(
                    &vk::DescriptorPoolCreateInfo::default()
                        .max_sets(total_sets)
                        .pool_sizes(&pool_sizes),
                    None,
                )
            }
            .map_err(|error| BootstrapError::new("create blur descriptor pool", error))?;

            if self.timestamp_timing.is_some() {
                self.query_pool = unsafe {
                    device.create_query_pool(
                        &vk::QueryPoolCreateInfo::default()
                            .query_type(vk::QueryType::TIMESTAMP)
                            .query_count(slot_count * 2),
                        None,
                    )
                }
                .map_err(|error| BootstrapError::new("create blur timestamp query pool", error))?;
            }

            // 4 static Kawase sets: 0->1, 1->2, 2->1, 1->0.
            let kawase_layouts = [self.compute_layout; 4];
            let k_sets = unsafe {
                device.allocate_descriptor_sets(
                    &vk::DescriptorSetAllocateInfo::default()
                        .descriptor_pool(self.descriptor_pool)
                        .set_layouts(&kawase_layouts),
                )
            }
            .map_err(|error| BootstrapError::new("allocate kawase descriptor sets", error))?;
            let pairs = [(0usize, 1usize), (1, 2), (2, 1), (1, 0)];
            for (idx, (src_idx, dst_idx)) in pairs.into_iter().enumerate() {
                self.kawase_sets[idx] = k_sets[idx];
                let src_info = [vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(self.mips[src_idx].view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let dst_info = [vk::DescriptorImageInfo::default()
                    .image_view(self.mips[dst_idx].view)
                    .image_layout(vk::ImageLayout::GENERAL)];
                unsafe {
                    device.update_descriptor_sets(
                        &[
                            vk::WriteDescriptorSet::default()
                                .dst_set(k_sets[idx])
                                .dst_binding(0)
                                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                                .image_info(&src_info),
                            vk::WriteDescriptorSet::default()
                                .dst_set(k_sets[idx])
                                .dst_binding(1)
                                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                                .image_info(&dst_info),
                        ],
                        &[],
                    );
                }
            }

            let commands = unsafe {
                device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.command_pool)
                        .command_buffer_count(slot_count),
                )
            }
            .map_err(|error| BootstrapError::new("allocate blur command buffers", error))?;

            let ubo_bytes = std::mem::size_of::<ApplyUbo>() as u64;
            let coherent =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;

            for (slot_idx, &image) in images.iter().enumerate() {
                let sets = unsafe {
                    device.allocate_descriptor_sets(
                        &vk::DescriptorSetAllocateInfo::default()
                            .descriptor_pool(self.descriptor_pool)
                            .set_layouts(&[self.compute_layout, self.apply_layout]),
                    )
                }
                .map_err(|error| BootstrapError::new("allocate blur slot sets", error))?;

                let fence = unsafe {
                    device.create_fence(
                        &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                        None,
                    )
                }
                .map_err(|error| BootstrapError::new("create blur slot fence", error))?;

                let ubo_buffer = unsafe {
                    device.create_buffer(
                        &vk::BufferCreateInfo::default()
                            .size(ubo_bytes)
                            .usage(vk::BufferUsageFlags::UNIFORM_BUFFER)
                            .sharing_mode(vk::SharingMode::EXCLUSIVE),
                        None,
                    )
                }
                .map_err(|error| BootstrapError::new("create blur UBO", error))?;
                let req = unsafe { device.get_buffer_memory_requirements(ubo_buffer) };
                let Some(mem_idx) = find_mem(mem_props, req.memory_type_bits, coherent) else {
                    unsafe { device.destroy_buffer(ubo_buffer, None) };
                    unsafe { device.destroy_fence(fence, None) };
                    return Err(BootstrapError::new(
                        "allocate blur UBO",
                        "no coherent memory",
                    ));
                };
                let ubo_memory = unsafe {
                    device.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(req.size)
                            .memory_type_index(mem_idx),
                        None,
                    )
                }
                .map_err(|error| BootstrapError::new("allocate blur UBO memory", error))?;
                let ubo_mapped = unsafe {
                    device
                        .bind_buffer_memory(ubo_buffer, ubo_memory, 0)
                        .and_then(|()| {
                            device.map_memory(ubo_memory, 0, ubo_bytes, vk::MemoryMapFlags::empty())
                        })
                }
                .map_err(|error| BootstrapError::new("map blur UBO memory", error))?
                .cast::<ApplyUbo>();

                let mut color_views = [vk::ImageView::null(); 2];
                let mut framebuffers = [vk::Framebuffer::null(); 2];
                for eye in 0..2 {
                    color_views[eye] = unsafe {
                        device.create_image_view(
                            &vk::ImageViewCreateInfo::default()
                                .image(image)
                                .view_type(vk::ImageViewType::TYPE_2D)
                                .format(format)
                                .subresource_range(vk::ImageSubresourceRange {
                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                    base_mip_level: 0,
                                    level_count: 1,
                                    base_array_layer: eye as u32,
                                    layer_count: 1,
                                }),
                            None,
                        )
                    }
                    .map_err(|error| BootstrapError::new("create blur eye view", error))?;
                    framebuffers[eye] = unsafe {
                        device.create_framebuffer(
                            &vk::FramebufferCreateInfo::default()
                                .render_pass(self.render_pass)
                                .attachments(&[color_views[eye]])
                                .width(self.extent.width)
                                .height(self.extent.height)
                                .layers(1),
                            None,
                        )
                    }
                    .map_err(|error| BootstrapError::new("create blur eye framebuffer", error))?;
                }

                // Wire static bindings of apply_set (blurred mip0 + slot UBO) & dst mip0 of down_set.
                let mip0_info = [vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(self.mips[0].view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
                let ubo_info = [vk::DescriptorBufferInfo::default()
                    .buffer(ubo_buffer)
                    .offset(0)
                    .range(ubo_bytes)];
                let down_dst_info = [vk::DescriptorImageInfo::default()
                    .image_view(self.mips[0].view)
                    .image_layout(vk::ImageLayout::GENERAL)];
                unsafe {
                    device.update_descriptor_sets(
                        &[
                            vk::WriteDescriptorSet::default()
                                .dst_set(sets[1])
                                .dst_binding(0)
                                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                                .image_info(&mip0_info),
                            vk::WriteDescriptorSet::default()
                                .dst_set(sets[1])
                                .dst_binding(1)
                                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                                .buffer_info(&ubo_info),
                            vk::WriteDescriptorSet::default()
                                .dst_set(sets[0])
                                .dst_binding(1)
                                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                                .image_info(&down_dst_info),
                        ],
                        &[],
                    );
                }

                self.slots.push(Slot {
                    color_views,
                    framebuffers,
                    command: commands[slot_idx],
                    fence,
                    down_set: sets[0],
                    apply_set: sets[1],
                    ubo_buffer,
                    ubo_memory,
                    ubo_mapped,
                    source_revision: 0,
                    timing_pending: false,
                });
            }
            Ok(())
        }

        pub(crate) fn swapchain(&self) -> &xr::Swapchain<xr::Vulkan> {
            &self.swapchain
        }

        pub(crate) const fn extent(&self) -> vk::Extent2D {
            self.extent
        }

        pub(crate) fn poll_completed_sources(&mut self) {
            for slot in &mut self.slots {
                if slot.source_revision != 0 {
                    // SAFETY: fence belongs to `self.device`.
                    if unsafe { self.device.get_fence_status(slot.fence) }.unwrap_or(false) {
                        slot.source_revision = 0;
                    }
                }
            }
        }

        pub(crate) fn active_revisions(&self) -> [u64; MAX_SWAPCHAIN_IMAGE_COUNT] {
            let mut revs = [0_u64; MAX_SWAPCHAIN_IMAGE_COUNT];
            for (slot, dst) in self.slots.iter().zip(revs.iter_mut()) {
                *dst = slot.source_revision;
            }
            revs
        }

        pub(crate) fn render(
            &mut self,
            quads: &[GlassBlurQuad],
            located_views: &[xr::View],
            source: BlurSourceInput,
            brightness: f32,
        ) -> Result<u32, BootstrapError> {
            if quads.is_empty() || located_views.len() < 2 {
                return Ok(self.last_gpu_us);
            }

            let image_index = self
                .swapchain
                .acquire_image()
                .map_err(|error| BootstrapError::new("acquire blur swapchain image", error))?
                as usize;
            if let Err(error) = self.swapchain.wait_image(xr::Duration::INFINITE) {
                let _ = self.swapchain.release_image();
                return Err(BootstrapError::new("wait blur swapchain image", error));
            }
            if image_index >= self.slots.len() {
                let _ = self.swapchain.release_image();
                return Err(BootstrapError::new(
                    "blur slot",
                    "swapchain index out of range",
                ));
            }

            let slot_fence = self.slots[image_index].fence;
            unsafe {
                self.device
                    .wait_for_fences(&[slot_fence], true, u64::MAX)
                    .map_err(|error| BootstrapError::new("wait blur slot fence", error))?;
            }
            self.slots[image_index].source_revision = 0;

            if let (true, Some((period_ns, valid_bits)), pool) = (
                self.slots[image_index].timing_pending,
                self.timestamp_timing,
                self.query_pool,
            ) {
                if pool != vk::QueryPool::null() {
                    let mut timestamps = [0_u64; 2];
                    let first_q = (image_index as u32) * 2;
                    let ok = unsafe {
                        self.device.get_query_pool_results(
                            pool,
                            first_q,
                            &mut timestamps,
                            vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                        )
                    };
                    if ok.is_ok() {
                        let mask = if valid_bits >= 64 {
                            u64::MAX
                        } else {
                            (1_u64 << valid_bits) - 1
                        };
                        let delta = timestamps[1].wrapping_sub(timestamps[0]) & mask;
                        let ns = delta as f64 * f64::from(period_ns);
                        self.last_gpu_us = (ns / 1000.0).round().clamp(0.0, 999_999.0) as u32;
                    }
                }
                self.slots[image_index].timing_pending = false;
            }

            // Prepare UBO for pass 5.
            let eye_fovs = [0_usize, 1].map(|e| {
                let v = &located_views[e];
                let pose = RigidPose {
                    position: [v.pose.position.x, v.pose.position.y, v.pose.position.z],
                    orientation: [
                        v.pose.orientation.x,
                        v.pose.orientation.y,
                        v.pose.orientation.z,
                        v.pose.orientation.w,
                    ],
                };
                let fov = [
                    v.fov.angle_left,
                    v.fov.angle_right,
                    v.fov.angle_up,
                    v.fov.angle_down,
                ];
                (pose, fov, eye_view_proj_matrix(pose, fov))
            });

            let quad_count = quads.len().min(MAX_GLASS_BLUR_QUADS);
            let zero_quad = QuadDataGpu {
                center_radius: [0.0; 4],
                right_half: [0.0; 4],
                up_half: [0.0; 4],
            };
            let mut ubo = ApplyUbo {
                eye_view_proj: [eye_fovs[0].2, eye_fovs[1].2],
                quads: [zero_quad; MAX_GLASS_BLUR_QUADS],
            };
            for (dst, &q) in ubo.quads.iter_mut().zip(quads.iter().take(quad_count)) {
                *dst = pack_quad_gpu(q);
            }
            // SAFETY: fence signaled above; ubo_mapped covers size_of::<ApplyUbo>().
            unsafe {
                std::ptr::write(self.slots[image_index].ubo_mapped, ubo);
            }

            // Update source view in slot's down_set (safe after fence wait).
            let src_view = match &source {
                BlurSourceInput::Pcvr { view, .. } => *view,
                BlurSourceInput::Sky { cube_view, .. } => *cube_view,
            };
            let src_info = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(src_view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            unsafe {
                self.device.update_descriptor_sets(
                    &[vk::WriteDescriptorSet::default()
                        .dst_set(self.slots[image_index].down_set)
                        .dst_binding(0)
                        .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                        .image_info(&src_info)],
                    &[],
                );
            }

            let command = self.slots[image_index].command;
            let down_set = self.slots[image_index].down_set;
            let apply_set = self.slots[image_index].apply_set;
            let framebuffers = self.slots[image_index].framebuffers;
            let mip_range = |layers| vk::ImageSubresourceRange {
                aspect_mask: vk::ImageAspectFlags::COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: 0,
                layer_count: layers,
            };
            let barrier_img = |image, old_l, new_l, src_a, dst_a, layers| {
                vk::ImageMemoryBarrier::default()
                    .src_access_mask(src_a)
                    .dst_access_mask(dst_a)
                    .old_layout(old_l)
                    .new_layout(new_l)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .image(image)
                    .subresource_range(mip_range(layers))
            };

            let first_q = (image_index as u32) * 2;
            let has_queries =
                self.timestamp_timing.is_some() && self.query_pool != vk::QueryPool::null();

            let recorded = unsafe {
                self.device
                    .reset_command_buffer(command, vk::CommandBufferResetFlags::empty())
                    .and_then(|()| {
                        self.device.begin_command_buffer(
                            command,
                            &vk::CommandBufferBeginInfo::default()
                                .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                        )
                    })
                    .map(|()| {
                        if has_queries {
                            self.device
                                .cmd_reset_query_pool(command, self.query_pool, first_q, 2);
                            self.device.cmd_write_timestamp(
                                command,
                                vk::PipelineStageFlags::TOP_OF_PIPE,
                                self.query_pool,
                                first_q,
                            );
                        }

                        // Pass 0: downsample PCVR or sample sky cubemap into mip0 (GENERAL).
                        match &source {
                            BlurSourceInput::Pcvr {
                                image,
                                extent: src_ext,
                                eye_x,
                                foveation,
                                ..
                            } => {
                                let w = (src_ext.width as f32).max(1.0);
                                let h = (src_ext.height as f32).max(1.0);
                                let rect = |(x0, x1): (i32, i32)| {
                                    [x0 as f32 / w, 0.0, (x1 - x0).max(1) as f32 / w, 1.0]
                                };
                                let fv = |eye: usize| {
                                    foveation.map_or(LINEAR_FOV, |f| {
                                        let [cx, cy] = f.center(eye == 1);
                                        [cx, cy, f.edge_ratio[0], f.edge_ratio[1]]
                                    })
                                };
                                let push = DownPush {
                                    src_rects: [rect(eye_x[0]), rect(eye_x[1])],
                                    fov_warp: [fv(0), fv(1)],
                                    texel_size: [1.0 / w, 1.0 / h],
                                };
                                self.device.cmd_pipeline_barrier(
                                    command,
                                    vk::PipelineStageFlags::FRAGMENT_SHADER
                                        | vk::PipelineStageFlags::TRANSFER,
                                    vk::PipelineStageFlags::COMPUTE_SHADER,
                                    vk::DependencyFlags::empty(),
                                    &[],
                                    &[],
                                    &[
                                        barrier_img(
                                            *image,
                                            vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                            vk::AccessFlags::SHADER_READ
                                                | vk::AccessFlags::TRANSFER_READ,
                                            vk::AccessFlags::SHADER_READ,
                                            1,
                                        ),
                                        barrier_img(
                                            self.mips[0].image,
                                            vk::ImageLayout::UNDEFINED,
                                            vk::ImageLayout::GENERAL,
                                            vk::AccessFlags::empty(),
                                            vk::AccessFlags::SHADER_WRITE,
                                            2,
                                        ),
                                    ],
                                );
                                self.device.cmd_bind_pipeline(
                                    command,
                                    vk::PipelineBindPoint::COMPUTE,
                                    self.down_pipe,
                                );
                                self.device.cmd_bind_descriptor_sets(
                                    command,
                                    vk::PipelineBindPoint::COMPUTE,
                                    self.down_pipe_layout,
                                    0,
                                    &[down_set],
                                    &[],
                                );
                                self.device.cmd_push_constants(
                                    command,
                                    self.down_pipe_layout,
                                    vk::ShaderStageFlags::COMPUTE,
                                    0,
                                    as_bytes(&push),
                                );
                                self.device.cmd_dispatch(
                                    command,
                                    BLUR_MIP0_EXTENT.div_ceil(8),
                                    BLUR_MIP0_EXTENT.div_ceil(8),
                                    2,
                                );
                                self.device.cmd_pipeline_barrier(
                                    command,
                                    vk::PipelineStageFlags::COMPUTE_SHADER,
                                    vk::PipelineStageFlags::TRANSFER,
                                    vk::DependencyFlags::empty(),
                                    &[],
                                    &[],
                                    &[barrier_img(
                                        *image,
                                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                        vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                                        vk::AccessFlags::SHADER_READ,
                                        vk::AccessFlags::TRANSFER_READ,
                                        1,
                                    )],
                                );
                            }
                            BlurSourceInput::Sky {
                                sky_orientation, ..
                            } => {
                                let inv_sky = conj_quat(*sky_orientation);
                                let push = SkyPush {
                                    eye_to_sky_quat: [
                                        mul_quat(inv_sky, eye_fovs[0].0.orientation),
                                        mul_quat(inv_sky, eye_fovs[1].0.orientation),
                                    ],
                                    fov_tan: [
                                        eye_fovs[0].1.map(f32::tan),
                                        eye_fovs[1].1.map(f32::tan),
                                    ],
                                };
                                self.device.cmd_pipeline_barrier(
                                    command,
                                    vk::PipelineStageFlags::TOP_OF_PIPE,
                                    vk::PipelineStageFlags::COMPUTE_SHADER,
                                    vk::DependencyFlags::empty(),
                                    &[],
                                    &[],
                                    &[barrier_img(
                                        self.mips[0].image,
                                        vk::ImageLayout::UNDEFINED,
                                        vk::ImageLayout::GENERAL,
                                        vk::AccessFlags::empty(),
                                        vk::AccessFlags::SHADER_WRITE,
                                        2,
                                    )],
                                );
                                self.device.cmd_bind_pipeline(
                                    command,
                                    vk::PipelineBindPoint::COMPUTE,
                                    self.sky_pipe,
                                );
                                self.device.cmd_bind_descriptor_sets(
                                    command,
                                    vk::PipelineBindPoint::COMPUTE,
                                    self.sky_pipe_layout,
                                    0,
                                    &[down_set],
                                    &[],
                                );
                                self.device.cmd_push_constants(
                                    command,
                                    self.sky_pipe_layout,
                                    vk::ShaderStageFlags::COMPUTE,
                                    0,
                                    as_bytes(&push),
                                );
                                self.device.cmd_dispatch(
                                    command,
                                    BLUR_MIP0_EXTENT.div_ceil(8),
                                    BLUR_MIP0_EXTENT.div_ceil(8),
                                    2,
                                );
                            }
                        }

                        // Passes 1..=4: Dual Kawase pyramid.
                        self.device.cmd_bind_pipeline(
                            command,
                            vk::PipelineBindPoint::COMPUTE,
                            self.kawase_pipe,
                        );
                        let steps = [
                            (0usize, 1usize, 0u32, 1.25_f32, vk::ImageLayout::UNDEFINED),
                            (1, 2, 0, 1.50, vk::ImageLayout::UNDEFINED),
                            (2, 1, 1, 1.50, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                            (1, 0, 1, 1.25, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                        ];
                        for (pass_idx, (src_m, dst_m, mode, radius, dst_old)) in
                            steps.into_iter().enumerate()
                        {
                            self.device.cmd_pipeline_barrier(
                                command,
                                vk::PipelineStageFlags::COMPUTE_SHADER,
                                vk::PipelineStageFlags::COMPUTE_SHADER,
                                vk::DependencyFlags::empty(),
                                &[],
                                &[],
                                &[
                                    barrier_img(
                                        self.mips[src_m].image,
                                        vk::ImageLayout::GENERAL,
                                        vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                        vk::AccessFlags::SHADER_WRITE,
                                        vk::AccessFlags::SHADER_READ,
                                        2,
                                    ),
                                    barrier_img(
                                        self.mips[dst_m].image,
                                        dst_old,
                                        vk::ImageLayout::GENERAL,
                                        vk::AccessFlags::SHADER_READ,
                                        vk::AccessFlags::SHADER_WRITE,
                                        2,
                                    ),
                                ],
                            );
                            self.device.cmd_bind_descriptor_sets(
                                command,
                                vk::PipelineBindPoint::COMPUTE,
                                self.kawase_pipe_layout,
                                0,
                                &[self.kawase_sets[pass_idx]],
                                &[],
                            );
                            let inv_src = 1.0 / (self.mips[src_m].extent as f32);
                            let push = KawasePush {
                                src_texel: [inv_src, inv_src],
                                mode,
                                radius,
                            };
                            self.device.cmd_push_constants(
                                command,
                                self.kawase_pipe_layout,
                                vk::ShaderStageFlags::COMPUTE,
                                0,
                                as_bytes(&push),
                            );
                            let dst_ext = self.mips[dst_m].extent;
                            self.device.cmd_dispatch(
                                command,
                                dst_ext.div_ceil(8),
                                dst_ext.div_ceil(8),
                                2,
                            );
                        }

                        // Transition mip0 -> SHADER_READ_ONLY_OPTIMAL for fragment apply passes.
                        self.device.cmd_pipeline_barrier(
                            command,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::PipelineStageFlags::FRAGMENT_SHADER,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &[barrier_img(
                                self.mips[0].image,
                                vk::ImageLayout::GENERAL,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                vk::AccessFlags::SHADER_WRITE,
                                vk::AccessFlags::SHADER_READ,
                                2,
                            )],
                        );

                        // Pass 5: Draw rounded glass blur quads into left/right eye views.
                        let clear = [vk::ClearValue {
                            color: vk::ClearColorValue { float32: [0.0; 4] },
                        }];
                        for (eye, framebuffer) in framebuffers.into_iter().enumerate() {
                            self.device.cmd_begin_render_pass(
                                command,
                                &vk::RenderPassBeginInfo::default()
                                    .render_pass(self.render_pass)
                                    .framebuffer(framebuffer)
                                    .render_area(vk::Rect2D {
                                        offset: vk::Offset2D { x: 0, y: 0 },
                                        extent: self.extent,
                                    })
                                    .clear_values(&clear),
                                vk::SubpassContents::INLINE,
                            );
                            self.device.cmd_bind_pipeline(
                                command,
                                vk::PipelineBindPoint::GRAPHICS,
                                self.apply_pipe,
                            );
                            self.device.cmd_bind_descriptor_sets(
                                command,
                                vk::PipelineBindPoint::GRAPHICS,
                                self.apply_pipe_layout,
                                0,
                                &[apply_set],
                                &[],
                            );
                            let push = ApplyPush {
                                eye: eye as u32,
                                brightness: brightness.clamp(0.0, 1.0),
                            };
                            self.device.cmd_push_constants(
                                command,
                                self.apply_pipe_layout,
                                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                                0,
                                as_bytes(&push),
                            );
                            self.device.cmd_draw(command, 6, quad_count as u32, 0, 0);
                            self.device.cmd_end_render_pass(command);
                        }

                        if has_queries {
                            self.device.cmd_write_timestamp(
                                command,
                                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                                self.query_pool,
                                first_q + 1,
                            );
                        }
                    })
                    .and_then(|()| self.device.end_command_buffer(command))
                    .and_then(|()| self.device.reset_fences(&[slot_fence]))
                    .and_then(|()| {
                        let commands = [command];
                        self.device.queue_submit(
                            self.queue,
                            &[vk::SubmitInfo::default().command_buffers(&commands)],
                            slot_fence,
                        )
                    })
            };

            let release = self.swapchain.release_image();
            recorded.map_err(|error| BootstrapError::new("submit blur frame", error))?;
            release.map_err(|error| BootstrapError::new("release blur swapchain image", error))?;

            if let BlurSourceInput::Pcvr { revision, .. } = source {
                self.slots[image_index].source_revision = revision;
            }
            self.slots[image_index].timing_pending = has_queries;
            Ok(self.last_gpu_us)
        }
    }

    impl Drop for GlassBlurLayer {
        fn drop(&mut self) {
            unsafe {
                let fences: Vec<_> = self.slots.iter().map(|s| s.fence).collect();
                if !fences.is_empty() {
                    let _ = self.device.wait_for_fences(&fences, true, 1_000_000_000);
                }
                for slot in &self.slots {
                    for fb in slot.framebuffers {
                        if fb != vk::Framebuffer::null() {
                            self.device.destroy_framebuffer(fb, None);
                        }
                    }
                    for v in slot.color_views {
                        if v != vk::ImageView::null() {
                            self.device.destroy_image_view(v, None);
                        }
                    }
                    if slot.ubo_buffer != vk::Buffer::null() {
                        self.device.unmap_memory(slot.ubo_memory);
                        self.device.destroy_buffer(slot.ubo_buffer, None);
                        self.device.free_memory(slot.ubo_memory, None);
                    }
                    if slot.fence != vk::Fence::null() {
                        self.device.destroy_fence(slot.fence, None);
                    }
                }
                if self.query_pool != vk::QueryPool::null() {
                    self.device.destroy_query_pool(self.query_pool, None);
                }
                if self.descriptor_pool != vk::DescriptorPool::null() {
                    self.device
                        .destroy_descriptor_pool(self.descriptor_pool, None);
                }
                for p in [
                    self.down_pipe,
                    self.sky_pipe,
                    self.kawase_pipe,
                    self.apply_pipe,
                ] {
                    if p != vk::Pipeline::null() {
                        self.device.destroy_pipeline(p, None);
                    }
                }
                for pl in [
                    self.down_pipe_layout,
                    self.sky_pipe_layout,
                    self.kawase_pipe_layout,
                    self.apply_pipe_layout,
                ] {
                    if pl != vk::PipelineLayout::null() {
                        self.device.destroy_pipeline_layout(pl, None);
                    }
                }
                for dl in [self.compute_layout, self.apply_layout] {
                    if dl != vk::DescriptorSetLayout::null() {
                        self.device.destroy_descriptor_set_layout(dl, None);
                    }
                }
                if self.render_pass != vk::RenderPass::null() {
                    self.device.destroy_render_pass(self.render_pass, None);
                }
                for sh in self.shaders {
                    if sh != vk::ShaderModule::null() {
                        self.device.destroy_shader_module(sh, None);
                    }
                }
                if self.sampler != vk::Sampler::null() {
                    self.device.destroy_sampler(self.sampler, None);
                }
                for mip in &self.mips {
                    self.device.destroy_image_view(mip.view, None);
                    self.device.destroy_image(mip.image, None);
                    self.device.free_memory(mip.memory, None);
                }
                self.device.destroy_command_pool(self.command_pool, None);
            }
        }
    }
}

#[cfg(target_os = "android")]
pub(crate) use android_impl::{BlurSourceInput, GlassBlurLayer};

#[cfg(test)]
mod tests {
    use super::*;

    fn mul_mat4_vec4(m: [[f32; 4]; 4], v: [f32; 4]) -> [f32; 4] {
        [
            m[0][0] * v[0] + m[1][0] * v[1] + m[2][0] * v[2] + m[3][0] * v[3],
            m[0][1] * v[0] + m[1][1] * v[1] + m[2][1] * v[2] + m[3][1] * v[3],
            m[0][2] * v[0] + m[1][2] * v[1] + m[2][2] * v[2] + m[3][2] * v[3],
            m[0][3] * v[0] + m[1][3] * v[1] + m[2][3] * v[2] + m[3][3] * v[3],
        ]
    }

    #[test]
    fn embedded_glass_blur_spirv_shaders_have_valid_headers() {
        for (name, bytes) in [
            ("glass_blur_down.comp.spv", SHADER_DOWN),
            ("glass_blur_sky.comp.spv", SHADER_SKY),
            ("glass_blur_kawase.comp.spv", SHADER_KAWASE),
            ("glass_blur_apply.vert.spv", SHADER_APPLY_VERT),
            ("glass_blur_apply.frag.spv", SHADER_APPLY_FRAG),
        ] {
            assert!(bytes.len() >= 20 && bytes.len().is_multiple_of(4), "{name}");
            let magic = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
            assert_eq!(magic, 0x0723_0203, "{name} SPIR-V magic mismatch");
        }
    }

    #[test]
    fn asymmetric_projection_maps_center_and_fov_corners_correctly() {
        let fov = [-0.8_f32, 0.7, 0.75, -0.85];
        let vp = eye_view_proj_matrix(RigidPose::IDENTITY, fov);
        // Point straight ahead along -Z at 2 m projects near center.
        let z = -2.0_f32;
        let clip_center = mul_mat4_vec4(vp, [0.0, 0.0, z, 1.0]);
        assert!(clip_center[3] > 1.9);
        // Top-right corner ray at depth 2 m lands at Vulkan NDC (+1, -1).
        let x_right = fov[1].tan() * 2.0;
        let y_top = fov[2].tan() * 2.0;
        let clip_tr = mul_mat4_vec4(vp, [x_right, y_top, z, 1.0]);
        let ndc_x = clip_tr[0] / clip_tr[3];
        let ndc_y = clip_tr[1] / clip_tr[3];
        assert!((ndc_x - 1.0).abs() < 1e-4, "ndc_x={ndc_x}");
        assert!((ndc_y + 1.0).abs() < 1e-4, "ndc_y={ndc_y}");
    }

    #[test]
    fn sky_ray_dir_matches_openxr_view_directions() {
        let fov = [-0.7, 0.7, 0.7, -0.7];
        let id = [0.0, 0.0, 0.0, 1.0];
        let center = sky_ray_dir([0.5, 0.5], fov, id, id);
        assert!(center[0].abs() < 1e-5);
        assert!(center[1].abs() < 1e-5);
        assert!((center[2] + 1.0).abs() < 1e-5);
        // Top (v=0) looks up (+Y), right (u=1) looks right (+X).
        let top_right = sky_ray_dir([1.0, 0.0], fov, id, id);
        assert!(top_right[0] > 0.4 && top_right[1] > 0.4 && top_right[2] < 0.0);
    }

    #[test]
    fn glass_blur_quad_packs_world_axes_and_extents() {
        let q = GlassBlurQuad {
            pose: RigidPose {
                position: [0.0, 1.5, -1.2],
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size: [0.8, 0.4],
            corner_radius_m: 0.028,
        };
        assert!(q.is_submittable());
        let packed = pack_quad_gpu(q);
        assert!((packed.center_radius[3] - 0.028).abs() < 1e-6);
        assert!((packed.right_half[0] - 0.4).abs() < 1e-6);
        assert!((packed.up_half[1] - 0.2).abs() < 1e-6);
    }
}
