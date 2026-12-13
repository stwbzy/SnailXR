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
        let extent = vk::Extent3D {
            width: self.face,
            height: self.face,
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
                    self.device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_transfer],
                    );
                    self.device.cmd_copy_buffer_to_image(
                        command,
                        staging_buffer,
                        destination,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &[vk::BufferImageCopy {
                            buffer_offset: 0,
                            buffer_row_length: 0,
                            buffer_image_height: 0,
                            image_subresource: vk::ImageSubresourceLayers {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                mip_level: 0,
                                base_array_layer: 0,
                                layer_count: SkyCube::FACES as u32,
                            },
                            image_offset: vk::Offset3D::default(),
                            image_extent: extent,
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
                    self.device.cmd_pipeline_barrier(
                        command,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_attachment],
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
            self.device.unmap_memory(self.staging_memory);
            self.device.destroy_buffer(self.staging, None);
            self.device.free_memory(self.staging_memory, None);
            self.device.destroy_command_pool(self.command_pool, None);
        }
    }
}
