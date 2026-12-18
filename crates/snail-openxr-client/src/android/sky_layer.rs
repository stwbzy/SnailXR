//! Cube swapchain of the zen sky (`XR_KHR_composition_layer_cube`).
//!
//! Created on the first [`crate::SkyRequest`] and recreated when the face size
//! changes. The six faces go into one swapchain image with a single
//! `vkCmdCopyBufferToImage` (one region of six array layers) through a
//! persistently mapped staging buffer, like the quad layers. An upload happens
//! only when the application publishes a newer revision, and never waits.

use ash::vk::{self, Handle};
use openxr as xr;

use super::{BootstrapError, VulkanContext};
use crate::{copy_overlay_pixels, SkyCube};

const BLUR_CUBE_FACE: u32 = 128;

/// The cube swapchain and its upload resources.
pub(super) struct SkyLayer {
    device: ash::Device,
    queue: vk::Queue,
    face: u32,
    swapchain: xr::Swapchain<xr::Vulkan>,
    images: Vec<vk::Image>,
    command_pool: vk::CommandPool,
    command: vk::CommandBuffer,
    fence: vk::Fence,
    staging: vk::Buffer,
    staging_memory: vk::DeviceMemory,
    staging_bytes: *mut u8,
    staging_len: usize,
    blur_cube_image: vk::Image,
    blur_cube_memory: vk::DeviceMemory,
    blur_cube_view: vk::ImageView,
    blur_staging: vk::Buffer,
    blur_staging_memory: vk::DeviceMemory,
    blur_staging_bytes: *mut u8,
    blur_staging_len: usize,
    bgra: bool,
    uploaded_revision: u64,
    rejected_revision: u64,
}

impl SkyLayer {
    pub(super) fn create(
        session: &xr::Session<xr::Vulkan>,
        vulkan: &VulkanContext,
        format: vk::Format,
        face: u32,
    ) -> Result<Self, BootstrapError> {
        let device = vulkan.device().clone();
        let swapchain = session
            .create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::TRANSFER_DST
                    | xr::SwapchainUsageFlags::SAMPLED
                    | xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                format: format.as_raw() as u32,
                sample_count: 1,
                width: face,
                height: face,
                face_count: SkyCube::FACES as u32,
                array_size: 1,
                mip_count: 1,
            })
            .map_err(|error| BootstrapError::new("create sky swapchain", error))?;
        let images = swapchain
            .enumerate_images()
            .map_err(|error| BootstrapError::new("enumerate sky swapchain images", error))?
            .into_iter()
            .map(vk::Image::from_raw)
            .collect::<Vec<_>>();
        let staging_len = SkyCube::byte_len(face);
        // SAFETY: the instance and physical device belong to `vulkan`.
        let memory_properties = unsafe {
            vulkan
                .instance
                .get_physical_device_memory_properties(vulkan.physical_device)
        };
        // SAFETY: every handle is created on `device`. On a failing step the
        // ones already made are destroyed before returning, and on success the
        // owner's Drop destroys them.
        unsafe {
            let command_pool = device
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default()
                        .queue_family_index(vulkan.queue_family_index)
                        .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER),
                    None,
                )
                .map_err(|error| BootstrapError::new("create sky command pool", error))?;
            let fail = |step: &'static str, error: vk::Result, undo: &dyn Fn()| {
                undo();
                BootstrapError::new(step, error)
            };
            let command = match device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(command_pool)
                    .command_buffer_count(1),
            ) {
                Ok(commands) => commands[0],
                Err(error) => {
                    return Err(fail("allocate sky command buffer", error, &|| {
                        device.destroy_command_pool(command_pool, None)
                    }))
                }
            };
            let staging = match device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(staging_len as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            ) {
                Ok(buffer) => buffer,
                Err(error) => {
                    return Err(fail("create sky staging buffer", error, &|| {
                        device.destroy_command_pool(command_pool, None)
                    }))
                }
            };
            let requirements = device.get_buffer_memory_requirements(staging);
            let wanted =
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
            let undo_buffer = || {
                device.destroy_buffer(staging, None);
                device.destroy_command_pool(command_pool, None);
            };
            let Some(memory_type_index) = memory_properties.memory_types
                [..memory_properties.memory_type_count as usize]
                .iter()
                .enumerate()
                .find(|(index, memory_type)| {
                    requirements.memory_type_bits & (1_u32 << index) != 0
                        && memory_type.property_flags.contains(wanted)
                })
                .map(|(index, _)| index as u32)
            else {
                undo_buffer();
                return Err(BootstrapError::new(
                    "allocate sky staging memory",
                    "no host-visible coherent memory type",
                ));
            };
            let staging_memory = match device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(requirements.size)
                    .memory_type_index(memory_type_index),
                None,
            ) {
                Ok(memory) => memory,
                Err(error) => {
                    return Err(fail("allocate sky staging memory", error, &undo_buffer));
                }
            };
            let undo_memory = || {
                device.free_memory(staging_memory, None);
                undo_buffer();
            };
            let mapped = device
                .bind_buffer_memory(staging, staging_memory, 0)
                .and_then(|()| {
                    device.map_memory(
                        staging_memory,
                        0,
                        vk::WHOLE_SIZE,
                        vk::MemoryMapFlags::empty(),
                    )
                });
            let staging_bytes = match mapped {
                Ok(pointer) => pointer.cast::<u8>(),
                Err(error) => return Err(fail("map sky staging memory", error, &undo_memory)),
            };
            let fence = match device.create_fence(
                &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                None,
            ) {
                Ok(fence) => fence,
                Err(error) => {
                    return Err(fail("create sky fence", error, &|| {
                        device.unmap_memory(staging_memory);
                        undo_memory();
                    }));
                }
            };
            let undo_fence = || {
                device.destroy_fence(fence, None);
                device.unmap_memory(staging_memory);
                undo_memory();
            };

            let find_mem = |bits: u32, flags: vk::MemoryPropertyFlags| -> Option<u32> {
                memory_properties.memory_types[..memory_properties.memory_type_count as usize]
                    .iter()
                    .enumerate()
                    .find(|(index, mt)| {
                        bits & (1_u32 << index) != 0 && mt.property_flags.contains(flags)
                    })
                    .map(|(index, _)| index as u32)
            };

            // Owned 128×128×6 cubemap sampled by the frosted glass blur compute pass.
            let blur_cube_image = match device.create_image(
                &vk::ImageCreateInfo::default()
                    .flags(vk::ImageCreateFlags::CUBE_COMPATIBLE)
                    .image_type(vk::ImageType::TYPE_2D)
                    .format(format)
                    .extent(vk::Extent3D {
                        width: BLUR_CUBE_FACE,
                        height: BLUR_CUBE_FACE,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(SkyCube::FACES as u32)
                    .samples(vk::SampleCountFlags::TYPE_1)
                    .tiling(vk::ImageTiling::OPTIMAL)
                    .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE)
                    .initial_layout(vk::ImageLayout::UNDEFINED),
                None,
            ) {
                Ok(image) => image,
                Err(error) => return Err(fail("create sky blur cubemap", error, &undo_fence)),
            };
            let undo_blur_image = || {
                device.destroy_image(blur_cube_image, None);
                undo_fence();
            };
            let blur_req = device.get_image_memory_requirements(blur_cube_image);
            let Some(blur_mem_idx) = find_mem(
                blur_req.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .or_else(|| find_mem(blur_req.memory_type_bits, vk::MemoryPropertyFlags::empty())) else {
                undo_blur_image();
                return Err(BootstrapError::new(
                    "allocate sky blur cubemap",
                    "no memory type",
                ));
            };
            let blur_cube_memory = match device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(blur_req.size)
                    .memory_type_index(blur_mem_idx),
                None,
            ) {
                Ok(memory) => memory,
                Err(error) => {
                    return Err(fail(
                        "allocate sky blur cubemap memory",
                        error,
                        &undo_blur_image,
                    ))
                }
            };
            let undo_blur_mem = || {
                device.free_memory(blur_cube_memory, None);
                undo_blur_image();
            };
            if let Err(error) = device.bind_image_memory(blur_cube_image, blur_cube_memory, 0) {
                return Err(fail("bind sky blur cubemap memory", error, &undo_blur_mem));
            }
            let blur_cube_view = match device.create_image_view(
                &vk::ImageViewCreateInfo::default()
                    .image(blur_cube_image)
                    .view_type(vk::ImageViewType::CUBE)
                    .format(format)
                    .subresource_range(vk::ImageSubresourceRange {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        base_mip_level: 0,
                        level_count: 1,
                        base_array_layer: 0,
                        layer_count: SkyCube::FACES as u32,
                    }),
                None,
            ) {
                Ok(view) => view,
                Err(error) => {
                    return Err(fail("create sky blur cubemap view", error, &undo_blur_mem))
                }
            };
            let undo_blur_view = || {
                device.destroy_image_view(blur_cube_view, None);
                undo_blur_mem();
            };
            let blur_staging_len = SkyCube::byte_len(BLUR_CUBE_FACE);
            let blur_staging = match device.create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(blur_staging_len as u64)
                    .usage(vk::BufferUsageFlags::TRANSFER_SRC)
                    .sharing_mode(vk::SharingMode::EXCLUSIVE),
                None,
            ) {
                Ok(buf) => buf,
                Err(error) => return Err(fail("create sky blur staging", error, &undo_blur_view)),
            };
            let undo_blur_buf = || {
                device.destroy_buffer(blur_staging, None);
                undo_blur_view();
            };
            let b_req = device.get_buffer_memory_requirements(blur_staging);
            let Some(b_mem_idx) = find_mem(b_req.memory_type_bits, wanted) else {
                undo_blur_buf();
                return Err(BootstrapError::new(
                    "allocate sky blur staging",
                    "no host-coherent type",
                ));
            };
            let blur_staging_memory = match device.allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(b_req.size)
                    .memory_type_index(b_mem_idx),
                None,
            ) {
                Ok(memory) => memory,
                Err(error) => return Err(fail("allocate sky blur staging", error, &undo_blur_buf)),
            };
            let undo_blur_staging_mem = || {
                device.free_memory(blur_staging_memory, None);
                undo_blur_buf();
            };
            let blur_staging_bytes = match device
                .bind_buffer_memory(blur_staging, blur_staging_memory, 0)
                .and_then(|()| {
                    device.map_memory(
                        blur_staging_memory,
                        0,
                        vk::WHOLE_SIZE,
                        vk::MemoryMapFlags::empty(),
                    )
                }) {
                Ok(ptr) => ptr.cast::<u8>(),
                Err(error) => {
                    return Err(fail("map sky blur staging", error, &undo_blur_staging_mem))
                }
            };
            log::info!(
                "zen sky cube ready: face={face}px format={}",
                format.as_raw()
            );
            Ok(Self {
                device,
                queue: vulkan.queue,
                face,
                swapchain,
                images,
                command_pool,
                command,
                fence,
                staging,
                staging_memory,
                staging_bytes,
                staging_len,
                blur_cube_image,
                blur_cube_memory,
                blur_cube_view,
                blur_staging,
                blur_staging_memory,
                blur_staging_bytes,
                blur_staging_len,
                bgra: matches!(
                    format,
                    vk::Format::B8G8R8A8_SRGB | vk::Format::B8G8R8A8_UNORM
                ),
                uploaded_revision: 0,
                rejected_revision: 0,
            })
        }
    }

    pub(super) const fn face(&self) -> u32 {
        self.face
    }

    /// True once an image the compositor can show was released.
    pub(super) const fn is_ready(&self) -> bool {
        self.uploaded_revision != 0
    }

    pub(super) fn swapchain(&self) -> &xr::Swapchain<xr::Vulkan> {
        &self.swapchain
    }

    pub(super) fn blur_cube_view(&self) -> Option<vk::ImageView> {
        self.is_ready().then_some(self.blur_cube_view)
    }

    /// Uploads `cube` unless it is old, invalid or the staging buffer is
    /// still in use (then it is retried next frame).
    pub(super) fn upload(&mut self, cube: &SkyCube) -> Result<(), BootstrapError> {
        if cube.revision <= self.uploaded_revision || cube.revision == self.rejected_revision {
            return Ok(());
        }
        if cube.face != self.face || !cube.is_valid() {
            self.rejected_revision = cube.revision;
            log::warn!(
                "zen sky cube rejected: face {} ({} bytes), swapchain face is {}",
                cube.face,
                cube.rgba.len(),
                self.face
            );
            return Ok(());
        }
        // SAFETY: the fence belongs to this device; a pending copy still reads
        // the staging buffer, so the upload is deferred instead of waiting.
        let idle = unsafe { self.device.get_fence_status(self.fence) }
            .map_err(|error| BootstrapError::new("poll sky upload fence", error))?;
        if !idle {
            return Ok(());
        }
        // SAFETY: the mapping covers `staging_len` bytes for the owner's
        // lifetime and no GPU work reads it (fence signaled above).
        let staging =
            unsafe { std::slice::from_raw_parts_mut(self.staging_bytes, self.staging_len) };
        copy_overlay_pixels(&cube.rgba, staging, self.bgra);
        let blur_staging = unsafe {
            std::slice::from_raw_parts_mut(self.blur_staging_bytes, self.blur_staging_len)
        };
        downsample_cube_for_blur(
            &cube.rgba,
            cube.face,
            blur_staging,
            BLUR_CUBE_FACE,
            self.bgra,
        );

        let index = self
            .swapchain
            .acquire_image()
            .map_err(|error| BootstrapError::new("acquire sky swapchain image", error))?;
        if let Err(error) = self.swapchain.wait_image(xr::Duration::INFINITE) {
            let _ = self.swapchain.release_image();
            return Err(BootstrapError::new("wait sky swapchain image", error));
        }
        let Some(&destination) = self.images.get(index as usize) else {
            let _ = self.swapchain.release_image();
            return Err(BootstrapError::new(
                "upload sky cube",
                "swapchain index is out of bounds",
            ));
        };
        let range = vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: SkyCube::FACES as u32,
        };
        let (command, fence, staging_buffer) = (self.command, self.fence, self.staging);
        let blur_image = self.blur_cube_image;
        let blur_staging_buffer = self.blur_staging;
        let extent = vk::Extent3D {
            width: self.face,
            height: self.face,
            depth: 1,
        };
        let blur_extent = vk::Extent3D {
            width: BLUR_CUBE_FACE,
            height: BLUR_CUBE_FACE,
            depth: 1,
        };
        // SAFETY: OpenXR completed wait_image for `destination`; the command
        // buffer and fence are idle; every handle belongs to `self.device`.
        // The six array layers are copied from consecutive faces of the
        // buffer, and the image goes back in COLOR_ATTACHMENT_OPTIMAL as
        // XR_KHR_vulkan_enable2 requires, released after the submission.
        // Note: `reset_fences` runs right before `queue_submit` so a recording
        // failure never leaves the fence permanently unsignaled.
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
                .and_then(|()| {
                    let to_transfer = vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(destination)
                        .subresource_range(range);
                    let blur_to_transfer = vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::SHADER_READ)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(blur_image)
                        .subresource_range(range);
                    self.device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TOP_OF_PIPE
                            | vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_transfer, blur_to_transfer],
                    );
                    let copy_subresource = vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: SkyCube::FACES as u32,
                    };
                    self.device.cmd_copy_buffer_to_image(
                        command,
                        staging_buffer,
                        destination,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy {
                            buffer_offset: 0,
                            buffer_row_length: 0,
                            buffer_image_height: 0,
                            image_subresource: copy_subresource,
                            image_offset: vk::Offset3D::default(),
                            image_extent: extent,
                        }],
                    );
                    self.device.cmd_copy_buffer_to_image(
                        command,
                        blur_staging_buffer,
                        blur_image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy {
                            buffer_offset: 0,
                            buffer_row_length: 0,
                            buffer_image_height: 0,
                            image_subresource: copy_subresource,
                            image_offset: vk::Offset3D::default(),
                            image_extent: blur_extent,
                        }],
                    );
                    let to_attachment = vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_READ)
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(destination)
                        .subresource_range(range);
                    let blur_to_sampled = vk::ImageMemoryBarrier::default()
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::SHADER_READ)
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .image(blur_image)
                        .subresource_range(range);
                    self.device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT
                            | vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_attachment, blur_to_sampled],
                    );
                    self.device.end_command_buffer(command)
                })
                .and_then(|()| self.device.reset_fences(&[fence]))
                .and_then(|()| {
                    let commands = [command];
                    self.device.queue_submit(
                        self.queue,
                        &[vk::SubmitInfo::default().command_buffers(&commands)],
                        fence,
                    )
                })
        };
        // Release even after a recording failure so the swapchain stays usable.
        let released = self.swapchain.release_image();
        recorded.map_err(|error| BootstrapError::new("submit sky upload", error))?;
        released.map_err(|error| BootstrapError::new("release sky swapchain image", error))?;
        self.uploaded_revision = cube.revision;
        Ok(())
    }
}

impl Drop for SkyLayer {
    fn drop(&mut self) {
        // SAFETY: every handle was created on `self.device`, which outlives
        // this owner. Waiting for the fence ends a copy that still reads the
        // staging buffer.
        unsafe {
            let _ = self
                .device
                .wait_for_fences(&[self.fence], true, 1_000_000_000);
            self.device.destroy_fence(self.fence, None);
            self.device.unmap_memory(self.blur_staging_memory);
            self.device.destroy_buffer(self.blur_staging, None);
            self.device.free_memory(self.blur_staging_memory, None);
            self.device.destroy_image_view(self.blur_cube_view, None);
            self.device.destroy_image(self.blur_cube_image, None);
            self.device.free_memory(self.blur_cube_memory, None);
            self.device.unmap_memory(self.staging_memory);
            self.device.destroy_buffer(self.staging, None);
            self.device.free_memory(self.staging_memory, None);
            self.device.destroy_command_pool(self.command_pool, None);
        }
    }
}

fn downsample_cube_for_blur(
    src_rgba: &[u8],
    src_face: u32,
    dst: &mut [u8],
    dst_face: u32,
    bgra: bool,
) {
    let src_stride = (src_face as usize) * (src_face as usize) * 4;
    let dst_stride = (dst_face as usize) * (dst_face as usize) * 4;
    for face in 0..SkyCube::FACES {
        let s_face = &src_rgba[face * src_stride..(face + 1) * src_stride];
        let d_face = &mut dst[face * dst_stride..(face + 1) * dst_stride];
        for dy in 0..dst_face {
            let y0 = (dy * src_face / dst_face) as usize;
            let y1 = (((dy + 1) * src_face).div_ceil(dst_face))
                .max(y0 as u32 + 1)
                .min(src_face) as usize;
            for dx in 0..dst_face {
                let x0 = (dx * src_face / dst_face) as usize;
                let x1 = (((dx + 1) * src_face).div_ceil(dst_face))
                    .max(x0 as u32 + 1)
                    .min(src_face) as usize;
                let (mut r, mut g, mut b, mut a, mut n) = (0_u32, 0_u32, 0_u32, 0_u32, 0_u32);
                for sy in y0..y1 {
                    let row = sy * src_face as usize;
                    for sx in x0..x1 {
                        let p = (row + sx) * 4;
                        r += u32::from(s_face[p]);
                        g += u32::from(s_face[p + 1]);
                        b += u32::from(s_face[p + 2]);
                        a += u32::from(s_face[p + 3]);
                        n += 1;
                    }
                }
                let q = (dy as usize * dst_face as usize + dx as usize) * 4;
                let half = n / 2;
                let rr = ((r + half) / n) as u8;
                let gg = ((g + half) / n) as u8;
                let bb = ((b + half) / n) as u8;
                let aa = ((a + half) / n) as u8;
                if bgra {
                    d_face[q] = bb;
                    d_face[q + 1] = gg;
                    d_face[q + 2] = rr;
                } else {
                    d_face[q] = rr;
                    d_face[q + 1] = gg;
                    d_face[q + 2] = bb;
                }
                d_face[q + 3] = aa;
            }
        }
    }
}
