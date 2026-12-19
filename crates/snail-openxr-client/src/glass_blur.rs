//! Real Vulkan GPU Dual-Kawase backdrop blur for visionOS glass surfaces (`Con blur` mode).
//!
//! When `OverlayFrameOutput::glass_blur_quads` is empty (`Sin blur` default), this
//! module does zero GPU work (`0 µs`). When non-empty, each frame executes:
//! 1. Downsample PCVR stereo stream (`glass_blur_down.comp`) OR sample Zen sky cube
//!    (`glass_blur_sky.comp`) into a `128×128×2` `R16G16B16A16_SFLOAT` buffer (`mip0`),
//!    reading the decoder's 1/8 blur seed rather than the full stream.
//! 2. 2-pass Dual Kawase compute pyramid (`128 -> 64 -> 128`).
//! 3. Each panel's coplanar blur rects are grouped ([`group_blur_quads`]) and
//!    drawn into one tile of a shared atlas (`glass_blur_apply.{vert,frag}`):
//!    every texel projects its point of the panel into both eyes and averages
//!    the blurred backdrop there. Each tile is submitted as one OpenXR quad
//!    layer behind its panel, so the compositor only touches the panel's
//!    pixels instead of a full-view projection layer.

#[cfg(target_os = "android")]
use crate::overlay::MAX_GLASS_BLUR_QUADS;
use crate::overlay::{GlassBlurQuad, RigidPose};

#[cfg(target_os = "android")]
// The source pass reads the full stream (e.g. 3200×1792 rgba16f) with
// scattered taps and is bound by memory traffic: on Quest 3S it took
// ~0.63 ms at 256² per eye. 128² cuts its reads by 4; the coarsest level
// stays 64², so the blur keeps about the same width with one Kawase level
// less.
pub(crate) const BLUR_MIP0_EXTENT: u32 = 128;
#[cfg(target_os = "android")]
pub(crate) const BLUR_MIP1_EXTENT: u32 = 64;
#[cfg(target_os = "android")]
pub(crate) const BLUR_MIP2_EXTENT: u32 = 32;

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

/// Width and height of the atlas every blur group is drawn into.
pub(crate) const ATLAS_EXTENT: [u32; 2] = [1024, 1024];
/// Texel density of a blur group: the backdrop is low-pass, so this only
/// has to keep the rounded edges clean (~1.6 mm per texel).
const TEXELS_PER_M: f32 = 640.0;
/// Longest side of one group in the atlas; larger panels get fewer texels per metre.
const MAX_TILE: u32 = 512;
/// Transparent texels around each group so the rounded edge is never clipped.
const PAD_TEXELS: u32 = 2;
/// Gap between tiles so the compositor's filter never reaches a neighbour.
const TILE_GAP: u32 = 2;

/// Coplanar blur rects drawn into one tile of the atlas and submitted as one
/// OpenXR quad layer (one layer per panel instead of a full-view projection).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BlurGroup {
    /// Centre of the padded bounds, with the panel's orientation.
    pub pose: RigidPose,
    /// Padded size in metres, matching `tile` exactly.
    pub size: [f32; 2],
    /// `[x, y, width, height]` in atlas texels.
    pub tile: [u32; 4],
    /// Range of this group's members in the list [`group_blur_quads`] returns.
    pub first: usize,
    pub count: usize,
    /// Strongest member opacity (members of one panel share it).
    pub opacity: f32,
}

/// A blur rect in its group's plane: centre and half size in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BlurMember {
    pub center: [f32; 2],
    pub half: [f32; 2],
    pub radius: f32,
}

fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn same_plane(a: &GlassBlurQuad, b: &GlassBlurQuad) -> bool {
    let qa = a.pose.orientation;
    let qb = b.pose.orientation;
    let align = (qa[0] * qb[0] + qa[1] * qb[1] + qa[2] * qb[2] + qa[3] * qb[3]).abs();
    if align < 1.0 - 1e-5 {
        return false;
    }
    let normal = rotate_quat(qa, [0.0, 0.0, 1.0]);
    let d = [
        b.pose.position[0] - a.pose.position[0],
        b.pose.position[1] - a.pose.position[1],
        b.pose.position[2] - a.pose.position[2],
    ];
    dot3(normal, d).abs() < 2e-3
}

/// Groups coplanar quads (the rects of one panel), sizes each group's tile
/// and packs the tiles into the atlas in rows. Groups that do not fit are
/// left out. Returns the members in group order, and the groups.
pub(crate) fn group_blur_quads(quads: &[GlassBlurQuad]) -> (Vec<BlurMember>, Vec<BlurGroup>) {
    let mut sets: Vec<Vec<usize>> = Vec::new();
    for (index, quad) in quads.iter().enumerate() {
        match sets.iter_mut().find(|set| same_plane(&quads[set[0]], quad)) {
            Some(set) => set.push(index),
            None => sets.push(vec![index]),
        }
    }

    let mut members = Vec::with_capacity(quads.len());
    let mut groups = Vec::with_capacity(sets.len());
    let (mut cursor_x, mut cursor_y, mut row_h) = (0_u32, 0_u32, 0_u32);
    for set in sets {
        let base = quads[set[0]].pose;
        let right = rotate_quat(base.orientation, [1.0, 0.0, 0.0]);
        let up = rotate_quat(base.orientation, [0.0, 1.0, 0.0]);
        let local: Vec<([f32; 2], &GlassBlurQuad)> = set
            .iter()
            .map(|&i| {
                let q = &quads[i];
                let d = [
                    q.pose.position[0] - base.position[0],
                    q.pose.position[1] - base.position[1],
                    q.pose.position[2] - base.position[2],
                ];
                ([dot3(d, right), dot3(d, up)], q)
            })
            .collect();
        let mut lo = [f32::MAX; 2];
        let mut hi = [f32::MIN; 2];
        for (c, q) in &local {
            for axis in 0..2 {
                lo[axis] = lo[axis].min(c[axis] - q.size[axis] * 0.5);
                hi[axis] = hi[axis].max(c[axis] + q.size[axis] * 0.5);
            }
        }
        let content = [hi[0] - lo[0], hi[1] - lo[1]];
        let longest = content[0].max(content[1]).max(1e-3);
        let texels_per_m = TEXELS_PER_M.min((MAX_TILE - 2 * PAD_TEXELS) as f32 / longest);
        let tile_w = ((content[0] * texels_per_m).ceil() as u32).max(1) + 2 * PAD_TEXELS;
        let tile_h = ((content[1] * texels_per_m).ceil() as u32).max(1) + 2 * PAD_TEXELS;
        if cursor_x + tile_w > ATLAS_EXTENT[0] {
            cursor_x = 0;
            cursor_y += row_h + TILE_GAP;
            row_h = 0;
        }
        if cursor_y + tile_h > ATLAS_EXTENT[1] || tile_w > ATLAS_EXTENT[0] {
            continue;
        }
        let tile = [cursor_x, cursor_y, tile_w, tile_h];
        cursor_x += tile_w + TILE_GAP;
        row_h = row_h.max(tile_h);

        let size = [tile_w as f32 / texels_per_m, tile_h as f32 / texels_per_m];
        let mid = [(lo[0] + hi[0]) * 0.5, (lo[1] + hi[1]) * 0.5];
        let position = [
            base.position[0] + right[0] * mid[0] + up[0] * mid[1],
            base.position[1] + right[1] * mid[0] + up[1] * mid[1],
            base.position[2] + right[2] * mid[0] + up[2] * mid[1],
        ];
        let first = members.len();
        let mut opacity = 0.0_f32;
        for (c, q) in &local {
            members.push(BlurMember {
                center: [c[0] - mid[0], c[1] - mid[1]],
                half: [q.size[0] * 0.5, q.size[1] * 0.5],
                radius: q.corner_radius_m,
            });
            opacity = opacity.max(q.opacity.clamp(0.0, 1.0));
        }
        groups.push(BlurGroup {
            pose: RigidPose {
                position,
                orientation: base.orientation,
            },
            size,
            tile,
            first,
            count: members.len() - first,
            opacity,
        });
    }
    (members, groups)
}

#[cfg(target_os = "android")]
#[repr(C)]
#[derive(Clone, Copy)]
struct GroupGpu {
    /// xyz world centre, w opacity.
    center_opacity: [f32; 4],
    /// xyz world right * half width, w half width.
    right_half: [f32; 4],
    /// xyz world up * half height, w half height.
    up_half: [f32; 4],
}

#[cfg(target_os = "android")]
#[repr(C)]
#[derive(Clone, Copy)]
struct MemberGpu {
    /// Centre and half size in the group's plane, metres.
    rect: [f32; 4],
    /// x corner radius in metres.
    radius: [f32; 4],
}

#[cfg(target_os = "android")]
#[repr(C)]
#[derive(Clone, Copy)]
struct ApplyUbo {
    eye_view_proj: [[[f32; 4]; 4]; 2],
    groups: [GroupGpu; MAX_GLASS_BLUR_QUADS],
    members: [MemberGpu; MAX_GLASS_BLUR_QUADS],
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
    /// Timestamps per slot: start, after the source barrier, after the
    /// source dispatch, after the source pass, after pyramid, end.
    const QUERIES_PER_SLOT: u32 = 6;
    /// Diagnostic: end of a second, identical source dispatch.
    const Q_SOURCE_IN: u32 = 1;
    const Q_SOURCE_DISPATCH: u32 = 2;
    const Q_SOURCE_END: u32 = 3;
    const Q_PYRAMID_END: u32 = 4;
    const Q_END: u32 = 5;
    /// How often the averaged per-pass GPU timing is logged.
    const PASS_LOG_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

    /// Per-pass GPU time accumulated between two log lines.
    #[derive(Default)]
    struct PassTiming {
        barrier_in_us: u64,
        dispatch_us: u64,
        barrier_out_us: u64,
        source_us: u64,
        pyramid_us: u64,
        apply_us: u64,
        samples: u32,
    }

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
        group: u32,
        first: u32,
        count: u32,
        brightness: f32,
    }

    pub(crate) enum BlurSourceInput {
        Pcvr {
            revision: u64,
            /// The decoded frame's blur seed (SHADER_READ_ONLY_OPTIMAL): its
            /// pixels averaged over 8x8 blocks by the conversion pass.
            view: vk::ImageView,
            /// Extent of the full decoded frame the seed was made from.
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
        color_views: [vk::ImageView; 1],
        framebuffers: [vk::Framebuffer; 1],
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
        /// Groups drawn by the last successful [`Self::render`].
        groups: Vec<BlurGroup>,
        last_gpu_us: u32,
        pass_timing: PassTiming,
        pass_log_at: std::time::Instant,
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
                width: ATLAS_EXTENT[0],
                height: ATLAS_EXTENT[1],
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
                    array_size: 1,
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
                groups: Vec::new(),
                last_gpu_us: 0,
                pass_timing: PassTiming::default(),
                pass_log_at: std::time::Instant::now(),
            };

            unsafe {
                program.init_pipelines_and_slots(&mem_props, format, &images)?;
            }
            log::info!(
                "glass blur pipeline ready: atlas {}x{} images={} timestamps={}",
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
                    .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT),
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

            // Graphics render pass (atlas color attachment, cleared to transparent 0).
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
            // Viewport and scissor are set per group (its tile of the atlas).
            let viewport_state = vk::PipelineViewportStateCreateInfo::default()
                .viewport_count(1)
                .scissor_count(1);
            let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
            let dynamic =
                vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);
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
                .dynamic_state(&dynamic)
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
                            .query_count(slot_count * QUERIES_PER_SLOT),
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

                let mut color_views = [vk::ImageView::null(); 1];
                let mut framebuffers = [vk::Framebuffer::null(); 1];
                for eye in 0..1 {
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
                    .map_err(|error| BootstrapError::new("create blur atlas view", error))?;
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
                    .map_err(|error| BootstrapError::new("create blur atlas framebuffer", error))?;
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

        /// The groups the last [`Self::render`] drew, one quad layer each.
        pub(crate) fn groups(&self) -> &[BlurGroup] {
            &self.groups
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

        /// Accumulates one frame's per-pass GPU time and logs the average
        /// every [`PASS_LOG_INTERVAL`], so the cost split can be read from
        /// logcat without a profiler.
        fn record_pass_timing(
            &mut self,
            [barrier_in, dispatch, barrier_out, pyramid, apply]: [u32; 5],
        ) {
            let t = &mut self.pass_timing;
            t.barrier_in_us += u64::from(barrier_in);
            t.dispatch_us += u64::from(dispatch);
            t.barrier_out_us += u64::from(barrier_out);
            t.source_us += u64::from(barrier_in + dispatch + barrier_out);
            t.pyramid_us += u64::from(pyramid);
            t.apply_us += u64::from(apply);
            t.samples += 1;
            if self.pass_log_at.elapsed() < PASS_LOG_INTERVAL {
                return;
            }
            let n = u64::from(t.samples.max(1));
            log::info!(
                "glass blur gpu us: source={} (in={} dispatch={} out={}) pyramid={} apply={} total={} frames={}",
                t.source_us / n,
                t.barrier_in_us / n,
                t.dispatch_us / n,
                t.barrier_out_us / n,
                t.pyramid_us / n,
                t.apply_us / n,
                (t.source_us + t.pyramid_us + t.apply_us) / n,
                t.samples
            );
            self.pass_timing = PassTiming::default();
            self.pass_log_at = std::time::Instant::now();
        }

        pub(crate) fn render(
            &mut self,
            quads: &[GlassBlurQuad],
            located_views: &[xr::View],
            source: BlurSourceInput,
            brightness: f32,
        ) -> Result<u32, BootstrapError> {
            if quads.is_empty() || located_views.len() < 2 {
                self.groups.clear();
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
                    let mut timestamps = [0_u64; QUERIES_PER_SLOT as usize];
                    let first_q = (image_index as u32) * QUERIES_PER_SLOT;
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
                        let us = |a: usize, b: usize| {
                            let delta = timestamps[b].wrapping_sub(timestamps[a]) & mask;
                            let ns = delta as f64 * f64::from(period_ns);
                            (ns / 1000.0).round().clamp(0.0, 999_999.0) as u32
                        };
                        self.last_gpu_us = us(0, 5);
                        self.record_pass_timing([us(0, 1), us(1, 2), us(2, 3), us(3, 4), us(4, 5)]);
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

            let quads = &quads[..quads.len().min(MAX_GLASS_BLUR_QUADS)];
            let (members, groups) = group_blur_quads(quads);
            let zero_group = GroupGpu {
                center_opacity: [0.0; 4],
                right_half: [0.0; 4],
                up_half: [0.0; 4],
            };
            let zero_member = MemberGpu {
                rect: [0.0; 4],
                radius: [0.0; 4],
            };
            let mut ubo = ApplyUbo {
                eye_view_proj: [eye_fovs[0].2, eye_fovs[1].2],
                groups: [zero_group; MAX_GLASS_BLUR_QUADS],
                members: [zero_member; MAX_GLASS_BLUR_QUADS],
            };
            for (dst, g) in ubo.groups.iter_mut().zip(&groups) {
                let hw = g.size[0] * 0.5;
                let hh = g.size[1] * 0.5;
                let right = rotate_quat(g.pose.orientation, [1.0, 0.0, 0.0]);
                let up = rotate_quat(g.pose.orientation, [0.0, 1.0, 0.0]);
                let p = g.pose.position;
                *dst = GroupGpu {
                    center_opacity: [p[0], p[1], p[2], g.opacity],
                    right_half: [right[0] * hw, right[1] * hw, right[2] * hw, hw],
                    up_half: [up[0] * hh, up[1] * hh, up[2] * hh, hh],
                };
            }
            for (dst, m) in ubo.members.iter_mut().zip(&members) {
                *dst = MemberGpu {
                    rect: [m.center[0], m.center[1], m.half[0], m.half[1]],
                    radius: [m.radius, 0.0, 0.0, 0.0],
                };
            }
            // Clear and store only the atlas rows in use.
            let used_height = groups
                .iter()
                .map(|g| g.tile[1] + g.tile[3])
                .max()
                .unwrap_or(1)
                .min(self.extent.height);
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

            let first_q = (image_index as u32) * QUERIES_PER_SLOT;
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
                            self.device.cmd_reset_query_pool(
                                command,
                                self.query_pool,
                                first_q,
                                QUERIES_PER_SLOT,
                            );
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
                                extent: src_ext,
                                eye_x,
                                foveation,
                                ..
                            } => {
                                // The seed has one texel per 8x8 block of the
                                // frame, so it spans a multiple of 8 pixels.
                                let seed_w = src_ext.width.div_ceil(8).max(1);
                                let seed_h = src_ext.height.div_ceil(8).max(1);
                                let w = (seed_w * 8) as f32;
                                let h_cover = src_ext.height.max(1) as f32 / (seed_h * 8) as f32;
                                let rect = |(x0, x1): (i32, i32)| {
                                    [x0 as f32 / w, 0.0, (x1 - x0).max(1) as f32 / w, h_cover]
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
                                    texel_size: [1.0 / seed_w as f32, 1.0 / seed_h as f32],
                                };
                                // The seed was left SHADER_READ_ONLY_OPTIMAL by the
                                // conversion submit, which completed before the
                                // frame was installed: no transition here.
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
                                if has_queries {
                                    self.device.cmd_write_timestamp(
                                        command,
                                        vk::PipelineStageFlags::COMPUTE_SHADER,
                                        self.query_pool,
                                        first_q + Q_SOURCE_IN,
                                    );
                                }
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
                                if has_queries {
                                    self.device.cmd_write_timestamp(
                                        command,
                                        vk::PipelineStageFlags::COMPUTE_SHADER,
                                        self.query_pool,
                                        first_q + Q_SOURCE_DISPATCH,
                                    );
                                }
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
                                if has_queries {
                                    self.device.cmd_write_timestamp(
                                        command,
                                        vk::PipelineStageFlags::COMPUTE_SHADER,
                                        self.query_pool,
                                        first_q + Q_SOURCE_IN,
                                    );
                                }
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
                                if has_queries {
                                    self.device.cmd_write_timestamp(
                                        command,
                                        vk::PipelineStageFlags::COMPUTE_SHADER,
                                        self.query_pool,
                                        first_q + Q_SOURCE_DISPATCH,
                                    );
                                }
                            }
                        }

                        if has_queries {
                            self.device.cmd_write_timestamp(
                                command,
                                vk::PipelineStageFlags::COMPUTE_SHADER,
                                self.query_pool,
                                first_q + Q_SOURCE_END,
                            );
                        }

                        // Passes 1..=4: Dual Kawase pyramid.
                        self.device.cmd_bind_pipeline(
                            command,
                            vk::PipelineBindPoint::COMPUTE,
                            self.kawase_pipe,
                        );
                        // (Kawase set, src mip, dst mip, mode, radius, dst old layout):
                        // 128 -> 64 -> 128. Sets 1 and 2 (the 32² level) are unused.
                        let steps = [
                            (
                                0usize,
                                0usize,
                                1usize,
                                0u32,
                                1.5_f32,
                                vk::ImageLayout::UNDEFINED,
                            ),
                            (3, 1, 0, 1, 1.5, vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                        ];
                        for (pass_idx, src_m, dst_m, mode, radius, dst_old) in steps {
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

                        if has_queries {
                            self.device.cmd_write_timestamp(
                                command,
                                vk::PipelineStageFlags::COMPUTE_SHADER,
                                self.query_pool,
                                first_q + Q_PYRAMID_END,
                            );
                        }

                        // Pass 5: draw each group's rounded rects into its atlas tile.
                        let clear = [vk::ClearValue {
                            color: vk::ClearColorValue { float32: [0.0; 4] },
                        }];
                        self.device.cmd_begin_render_pass(
                            command,
                            &vk::RenderPassBeginInfo::default()
                                .render_pass(self.render_pass)
                                .framebuffer(framebuffers[0])
                                .render_area(vk::Rect2D {
                                    offset: vk::Offset2D { x: 0, y: 0 },
                                    extent: vk::Extent2D {
                                        width: self.extent.width,
                                        height: used_height,
                                    },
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
                        for (index, g) in groups.iter().enumerate() {
                            let [x, y, w, h] = g.tile;
                            self.device.cmd_set_viewport(
                                command,
                                0,
                                &[vk::Viewport {
                                    x: x as f32,
                                    y: y as f32,
                                    width: w as f32,
                                    height: h as f32,
                                    min_depth: 0.0,
                                    max_depth: 1.0,
                                }],
                            );
                            self.device.cmd_set_scissor(
                                command,
                                0,
                                &[vk::Rect2D {
                                    offset: vk::Offset2D {
                                        x: x as i32,
                                        y: y as i32,
                                    },
                                    extent: vk::Extent2D {
                                        width: w,
                                        height: h,
                                    },
                                }],
                            );
                            let push = ApplyPush {
                                group: index as u32,
                                first: g.first as u32,
                                count: g.count as u32,
                                brightness: brightness.clamp(0.0, 1.0),
                            };
                            self.device.cmd_push_constants(
                                command,
                                self.apply_pipe_layout,
                                vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT,
                                0,
                                as_bytes(&push),
                            );
                            self.device.cmd_draw(command, 6, 1, 0, 0);
                        }
                        self.device.cmd_end_render_pass(command);

                        if has_queries {
                            self.device.cmd_write_timestamp(
                                command,
                                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                                self.query_pool,
                                first_q + Q_END,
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
            self.groups = groups;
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

    fn quad(position: [f32; 3], size: [f32; 2]) -> GlassBlurQuad {
        GlassBlurQuad {
            pose: RigidPose {
                position,
                orientation: [0.0, 0.0, 0.0, 1.0],
            },
            size,
            corner_radius_m: 0.02,
            opacity: 1.0,
        }
    }

    #[test]
    fn coplanar_rects_share_one_group_sized_to_their_bounds() {
        // Two rects of one panel (tab bar above the window) and the keyboard
        // in another plane.
        let quads = [
            quad([0.0, 1.5, -1.2], [0.8, 0.4]),
            quad([0.0, 1.8, -1.2], [0.4, 0.1]),
            quad([0.0, 1.0, -0.6], [0.5, 0.2]),
        ];
        let (members, groups) = group_blur_quads(&quads);
        assert_eq!(groups.len(), 2);
        assert_eq!((groups[0].first, groups[0].count), (0, 2));
        assert_eq!((groups[1].first, groups[1].count), (2, 1));
        assert_eq!(members.len(), 3);

        // Bounds y: 1.3..1.85 -> centre 1.575; content 0.8 x 0.55 m.
        let g = groups[0];
        assert!((g.pose.position[1] - 1.575).abs() < 1e-4);
        let texels_per_m = g.tile[2] as f32 / g.size[0];
        assert!((g.tile[3] as f32 / g.size[1] - texels_per_m).abs() < 1e-3);
        assert!(g.size[0] > 0.8 && g.size[1] > 0.55);
        assert!(g.size[0] < 0.82 && g.size[1] < 0.57);
        // Members are relative to the group centre.
        assert!((members[0].center[1] - (1.5 - 1.575)).abs() < 1e-4);
        assert!((members[1].center[1] - (1.8 - 1.575)).abs() < 1e-4);
        assert!((members[0].half[0] - 0.4).abs() < 1e-6);
    }

    #[test]
    fn tiles_fit_the_atlas_without_overlap() {
        let quads: Vec<_> = (0..MAX_GLASS_BLUR_QUADS_TEST)
            .map(|i| quad([0.0, 0.0, -1.0 - i as f32 * 0.1], [1.2, 0.9]))
            .collect();
        let (_, groups) = group_blur_quads(&quads);
        assert!(!groups.is_empty());
        for (i, a) in groups.iter().enumerate() {
            assert!(a.tile[2] <= MAX_TILE && a.tile[3] <= MAX_TILE);
            assert!(a.tile[0] + a.tile[2] <= ATLAS_EXTENT[0]);
            assert!(a.tile[1] + a.tile[3] <= ATLAS_EXTENT[1]);
            for b in &groups[i + 1..] {
                let apart = a.tile[0] + a.tile[2] <= b.tile[0]
                    || b.tile[0] + b.tile[2] <= a.tile[0]
                    || a.tile[1] + a.tile[3] <= b.tile[1]
                    || b.tile[1] + b.tile[3] <= a.tile[1];
                assert!(apart, "{a:?} overlaps {b:?}");
            }
        }
    }

    #[test]
    fn group_opacity_follows_its_panel() {
        let quads = [quad([0.0, 1.5, -1.2], [0.8, 0.4]).with_opacity(0.3)];
        let (_, groups) = group_blur_quads(&quads);
        assert!((groups[0].opacity - 0.3).abs() < 1e-6);
        assert!(!quad([0.0; 3], [0.1, 0.1])
            .with_opacity(0.0)
            .is_submittable());
    }

    const MAX_GLASS_BLUR_QUADS_TEST: usize = 16;
}
