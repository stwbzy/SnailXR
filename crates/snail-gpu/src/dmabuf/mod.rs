//! Zero-copy Vulkan DMA-BUF import/export, dynamic SBS NV12 compute pipeline,
//! and direct VA-API encode session orchestration.

use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};
use std::path::Path;
use std::sync::Arc;

use ash::vk;
use snail_core::{ClockDomain, FoveationParams, FrameId, TimestampNs};
use snail_local_ipc::{ColorSpace, ImageTable, RegisterImageMsg, SubmitEyeMsg};

use crate::device::{DeviceInner, GpuError};
use crate::hsaa::{source_region, EyeJitter, EyeSource, HsaaMotionSeed, Nv12Output, StereoHsaa};
use crate::nvenc_encoder::NvencCudaEncoder;
use crate::sampling::{
    resolve_effective_shader_sampling, resolve_hsaa_post_sampling, ResampleQuality, SamplingStats,
};
use crate::vaapi_encoder::{PixelFormat, VaapiDmaBufEncoder, VaapiSurfaceDescriptor};
use crate::{EncodedAccessUnit, GpuDevice};
use snail_timing::SamplingFilter;

mod padding;
use padding::nv12_plane_padding_copies;
pub use padding::{
    configured_encoder_preference, parse_encoder_preference, CompositedEncodeTimings,
    EncodeBackendKind, EncoderPreference, ExternalDmaBufPlaneDesc,
};

const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = u64::MAX;
const DYNAMIC_SBS_NV12_SPV: &[u8] = include_bytes!("../../assets/dynamic_sbs_nv12.spv");
const DYNAMIC_SBS_P010_SPV: &[u8] = include_bytes!("../../assets/dynamic_sbs_p010.spv");

/// Imported DMA-BUF backed `vk::Image` + `vk::ImageView` with deterministic RAII teardown.
pub struct ImportedDmaBufImage {
    gpu: GpuDevice,
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub memory: vk::DeviceMemory,
    pub width: u32,
    pub height: u32,
    pub format: vk::Format,
    pub linear_sampling: bool,
}

impl Drop for ImportedDmaBufImage {
    fn drop(&mut self) {
        // SAFETY: owner guarantees all command buffers referencing this image completed prior to drop.
        unsafe {
            self.gpu.0.device.destroy_image_view(self.view, None);
            self.gpu.0.device.destroy_image(self.image, None);
            self.gpu.0.device.free_memory(self.memory, None);
        }
    }
}

/// Exportable linear DMA-BUF RGBA image used by GPU tests and producers.
pub struct ExportedDmaBufRgba {
    gpu: GpuDevice,
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    pub offset: u32,
    pub mem_size: u64,
    pub drm_modifier: u64,
    pub vk_format: vk::Format,
    /// The memory can be mapped by the host (linear canvases read back with
    /// [`ExportedDmaBufRgba::read_rgba`]).
    pub host_visible: bool,
}

impl Drop for ExportedDmaBufRgba {
    fn drop(&mut self) {
        // SAFETY: owner ensures GPU work finished before dropping this backing.
        unsafe {
            self.gpu.0.device.destroy_image(self.image, None);
            self.gpu.0.device.free_memory(self.memory, None);
        }
    }
}

impl ExportedDmaBufRgba {
    /// Creates an exportable DMA-BUF `R8G8B8A8_UNORM` image (`DRM_FORMAT_MOD_LINEAR`),
    /// uploads `rgba` pixels synchronously, and prepares it for `FrameIpc` submission.
    pub fn create_and_upload(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Self, GpuError> {
        Self::create_and_upload_raw(gpu, width, height, vk::Format::R8G8B8A8_UNORM, 4, rgba)
    }

    /// Creates an exportable DMA-BUF `R8G8B8A8_SRGB` image (`DRM_FORMAT_MOD_LINEAR`),
    /// uploads `rgba` pixels synchronously, and prepares it for `FrameIpc` submission.
    pub fn create_and_upload_srgb(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Self, GpuError> {
        Self::create_and_upload_raw(gpu, width, height, vk::Format::R8G8B8A8_SRGB, 4, rgba)
    }

    #[cfg(test)]
    pub(crate) fn create_and_upload_rgba16f(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        rgba_f16: &[[u16; 4]],
    ) -> Result<Self, GpuError> {
        let pixels: Vec<u8> = rgba_f16
            .iter()
            .flat_map(|px| px.iter().flat_map(|v| v.to_le_bytes()))
            .collect();
        Self::create_and_upload_raw(
            gpu,
            width,
            height,
            vk::Format::R16G16B16A16_SFLOAT,
            8,
            &pixels,
        )
    }

    fn create_and_upload_raw(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        vk_format: vk::Format,
        bytes_per_pixel: usize,
        pixels: &[u8],
    ) -> Result<Self, GpuError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(bytes_per_pixel))
            .ok_or(GpuError::Invalid("RGBA extent overflow"))?;
        if width == 0 || height == 0 || pixels.len() != expected {
            return Err(GpuError::Invalid("invalid ExportedDmaBufRgba input"));
        }

        let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk_format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::LINEAR)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_SRC)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::PREINITIALIZED)
            .push_next(&mut ext_mem);
        // SAFETY: info pointers stay valid across create_image.
        let image = unsafe { gpu.0.device.create_image(&info, None) }?;
        let drm_modifier = DRM_FORMAT_MOD_LINEAR;

        // SAFETY: image was created on this live device.
        let req = unsafe { gpu.0.device.get_image_memory_requirements(image) };
        let host_coherent =
            vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let mem_type = gpu
            .memory_type(req.memory_type_bits, host_coherent)
            .or_else(|_| gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty()))?;
        let host_visible = gpu.memory_type_flags(mem_type).contains(host_coherent);

        let mut export_info = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut ded_info = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type)
            .push_next(&mut export_info)
            .push_next(&mut ded_info);

        // SAFETY: alloc_info references valid heap-independent structs for this call.
        let memory = match unsafe { gpu.0.device.allocate_memory(&alloc_info, None) } {
            Ok(mem) => mem,
            Err(err) => {
                // SAFETY: unbound image has never been submitted.
                unsafe { gpu.0.device.destroy_image(image, None) };
                return Err(err.into());
            }
        };
        // SAFETY: dedicated allocation matches image requirements at offset 0.
        if let Err(err) = unsafe { gpu.0.device.bind_image_memory(image, memory, 0) } {
            // SAFETY: unsubmitted resources owned by this struct.
            unsafe {
                gpu.0.device.destroy_image(image, None);
                gpu.0.device.free_memory(memory, None);
            }
            return Err(err.into());
        }

        // SAFETY: query subresource layout of LINEAR image.
        let layout = unsafe {
            gpu.0.device.get_image_subresource_layout(
                image,
                vk::ImageSubresource {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    array_layer: 0,
                },
            )
        };

        // Write host-visible RGBA pixels directly into linear image rows.
        // SAFETY: memory is HOST_VISIBLE | HOST_COHERENT and unreferenced by GPU.
        let mapped = unsafe {
            gpu.0
                .device
                .map_memory(memory, 0, req.size, vk::MemoryMapFlags::empty())
        }?;
        let row_bytes = (width as usize) * bytes_per_pixel;
        for row in 0..height as usize {
            let dst_offset = (layout.offset as usize) + row * (layout.row_pitch as usize);
            let src_offset = row * row_bytes;
            // SAFETY: dst_offset + row_bytes fits within layout.offset + height * row_pitch <= req.size.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    pixels.as_ptr().add(src_offset),
                    mapped.cast::<u8>().add(dst_offset),
                    row_bytes,
                );
            }
        }
        // SAFETY: finished CPU writes; memory was mapped above.
        unsafe { gpu.0.device.unmap_memory(memory) };

        // Transition PREINITIALIZED -> SHADER_READ_ONLY_OPTIMAL once on GPU queue.
        let out = Self {
            gpu: gpu.clone(),
            image,
            memory,
            width,
            height,
            stride: layout.row_pitch as u32,
            offset: layout.offset as u32,
            mem_size: req.size,
            drm_modifier,
            vk_format,
            host_visible,
        };
        out.transition_to_shader_read()?;
        Ok(out)
    }

    /// Creates a linear RGBA8 canvas that compute shaders write as a storage
    /// image and other devices or processes import as a DMA-BUF (Streamers
    /// spectator view, RFC-0010). Video memory is preferred; when it is also
    /// host visible (ReBAR) the canvas can be read back without a copy. The
    /// image is left with undefined contents.
    pub fn create_storage_canvas(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
    ) -> Result<Self, GpuError> {
        if width == 0 || height == 0 || width > 8_192 || height > 8_192 {
            return Err(GpuError::Invalid("invalid spectator canvas extent"));
        }
        let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC;
        // SAFETY: physical device handle is live for the device lifetime.
        let supported = unsafe {
            gpu.0.instance.get_physical_device_image_format_properties(
                gpu.0.physical,
                vk::Format::R8G8B8A8_UNORM,
                vk::ImageType::TYPE_2D,
                vk::ImageTiling::LINEAR,
                usage,
                vk::ImageCreateFlags::empty(),
            )
        };
        match supported {
            Ok(props) if props.max_extent.width >= width && props.max_extent.height >= height => {}
            _ => {
                return Err(GpuError::Invalid(
                    "linear RGBA8 storage images are not supported on this GPU",
                ))
            }
        }

        let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::LINEAR)
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_mem);
        // SAFETY: create info chain lives for the call.
        let image = unsafe { gpu.0.device.create_image(&info, None) }?;
        // SAFETY: image is live.
        let req = unsafe { gpu.0.device.get_image_memory_requirements(image) };
        // Video memory first (the GPU writes it every frame and the encoder
        // reads it), falling back across heaps if a small PCIe BAR runs out of
        // host-visible VRAM.
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let local = vk::MemoryPropertyFlags::DEVICE_LOCAL;
        let preferences = [local | host, local, host, vk::MemoryPropertyFlags::empty()];
        let mut allocated = None;
        let mut last_err = None;
        for flags in preferences {
            let Ok(mem_type) = gpu.memory_type(req.memory_type_bits, flags) else {
                continue;
            };
            let mut export_info = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut ded_info = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let alloc_info = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_type)
                .push_next(&mut export_info)
                .push_next(&mut ded_info);
            // SAFETY: allocation info chain lives for the call.
            match unsafe { gpu.0.device.allocate_memory(&alloc_info, None) } {
                Ok(mem) => {
                    allocated = Some((mem_type, mem));
                    break;
                }
                Err(err) => last_err = Some(err),
            }
        }
        let Some((mem_type, memory)) = allocated else {
            // SAFETY: image has no bound memory yet.
            unsafe { gpu.0.device.destroy_image(image, None) };
            return Err(last_err
                .map(GpuError::Vulkan)
                .unwrap_or(GpuError::Invalid("no memory type for the spectator canvas")));
        };
        let host_visible = gpu.memory_type_flags(mem_type).contains(host);
        // SAFETY: memory was allocated for this image's requirements.
        if let Err(err) = unsafe { gpu.0.device.bind_image_memory(image, memory, 0) } {
            // SAFETY: neither handle is in use.
            unsafe {
                gpu.0.device.destroy_image(image, None);
                gpu.0.device.free_memory(memory, None);
            }
            return Err(err.into());
        }
        // SAFETY: linear image with bound memory.
        let layout = unsafe {
            gpu.0.device.get_image_subresource_layout(
                image,
                vk::ImageSubresource {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    array_layer: 0,
                },
            )
        };
        let row_bytes = u64::from(width) * 4;
        let required_end = layout
            .offset
            .saturating_add(u64::from(height - 1).saturating_mul(layout.row_pitch))
            .saturating_add(row_bytes);
        if layout.row_pitch < row_bytes || required_end > req.size {
            unsafe {
                gpu.0.device.destroy_image(image, None);
                gpu.0.device.free_memory(memory, None);
            }
            return Err(GpuError::Invalid(
                "invalid linear canvas subresource layout",
            ));
        }
        Ok(Self {
            gpu: gpu.clone(),
            image,
            memory,
            width,
            height,
            stride: layout.row_pitch as u32,
            offset: layout.offset as u32,
            mem_size: req.size,
            drm_modifier: DRM_FORMAT_MOD_LINEAR,
            vk_format: vk::Format::R8G8B8A8_UNORM,
            host_visible,
        })
    }

    /// Copies the pixels of a host-visible canvas into `out` as tightly packed
    /// RGBA rows. The caller makes sure no GPU work writes the canvas meanwhile.
    pub fn read_rgba(&self, out: &mut Vec<u8>) -> Result<(), GpuError> {
        if !self.host_visible {
            return Err(GpuError::Invalid("canvas memory is not host visible"));
        }
        let row_bytes = self.width as usize * 4;
        let span = u64::from(self.offset)
            .saturating_add(
                u64::from(self.height.saturating_sub(1)).saturating_mul(u64::from(self.stride)),
            )
            .saturating_add(row_bytes as u64);
        if usize::try_from(self.stride)
            .ok()
            .is_none_or(|s| s < row_bytes)
            || span > self.mem_size
        {
            return Err(GpuError::Invalid("canvas stride/size out of bounds"));
        }
        out.resize(row_bytes * self.height as usize, 0);
        // SAFETY: host-visible coherent memory of this image, mapped for the copy only.
        unsafe {
            let mapped = self.gpu.0.device.map_memory(
                self.memory,
                0,
                self.mem_size,
                vk::MemoryMapFlags::empty(),
            )?;
            for row in 0..self.height as usize {
                let src = self.offset as usize + row * self.stride as usize;
                std::ptr::copy_nonoverlapping(
                    mapped.cast::<u8>().add(src),
                    out.as_mut_ptr().add(row * row_bytes),
                    row_bytes,
                );
            }
            self.gpu.0.device.unmap_memory(self.memory);
        }
        Ok(())
    }

    /// Creates an exportable linear DMA-BUF image matching DRM fourcc
    /// `drm_format` (`XR24`, `AR24`, `XB24`, `AB24`, `XR30`, `AR30`, `XB30`,
    /// `AB30`) for uploading CPU/SHM desktop frames (`SPA_DATA_MemFd`/`MemPtr`).
    pub fn create_host_upload_for_drm_format(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        drm_format: u32,
    ) -> Result<Self, GpuError> {
        let vk_format = crate::device::scanout_vk_format(drm_format)
            .ok_or(GpuError::Invalid("unsupported SHM DRM fourcc"))?;
        let zero_len = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or(GpuError::Invalid("SHM extent overflow"))?;
        let blank = vec![0_u8; zero_len];
        let img = Self::create_and_upload_raw(gpu, width, height, vk_format, 4, &blank)?;
        if !img.host_visible {
            return Err(GpuError::Invalid("SHM upload image is not host visible"));
        }
        Ok(img)
    }

    /// Overwrites a host-visible linear image from strided 4-byte pixel rows
    /// (e.g., PipeWire `SPA_DATA_MemFd` / `SPA_DATA_MemPtr` desktop frames).
    pub fn write_strided_pixels(&self, src: &[u8], src_stride: usize) -> Result<(), GpuError> {
        if !self.host_visible {
            return Err(GpuError::Invalid("upload image memory is not host visible"));
        }
        let row_bytes = (self.width as usize)
            .checked_mul(4)
            .ok_or(GpuError::Invalid("row bytes overflow"))?;
        if src_stride < row_bytes {
            return Err(GpuError::Invalid("source stride narrower than row"));
        }
        let needed_src = (self.height as usize)
            .checked_sub(1)
            .and_then(|h| h.checked_mul(src_stride))
            .and_then(|base| base.checked_add(row_bytes))
            .unwrap_or(0);
        if self.height > 0 && src.len() < needed_src {
            return Err(GpuError::Invalid("source SHM buffer truncated"));
        }
        let span = u64::from(self.offset)
            .saturating_add(
                u64::from(self.height.saturating_sub(1)).saturating_mul(u64::from(self.stride)),
            )
            .saturating_add(row_bytes as u64);
        if usize::try_from(self.stride)
            .ok()
            .is_none_or(|s| s < row_bytes)
            || span > self.mem_size
        {
            return Err(GpuError::Invalid("upload image stride/size out of bounds"));
        }
        // SAFETY: host-visible coherent memory of this image, mapped for the copy only.
        unsafe {
            let mapped = self.gpu.0.device.map_memory(
                self.memory,
                0,
                self.mem_size,
                vk::MemoryMapFlags::empty(),
            )?;
            for row in 0..self.height as usize {
                let dst = self.offset as usize + row * self.stride as usize;
                let src_off = row * src_stride;
                std::ptr::copy_nonoverlapping(
                    src.as_ptr().add(src_off),
                    mapped.cast::<u8>().add(dst),
                    row_bytes,
                );
            }
            self.gpu.0.device.unmap_memory(self.memory);
        }
        Ok(())
    }

    /// Overwrites the pixels of a host-visible linear canvas from tightly packed
    /// RGBA rows. The caller ensures no GPU work reads the image concurrently.
    pub fn write_rgba(&self, rgba: &[u8]) -> Result<(), GpuError> {
        if !self.host_visible {
            return Err(GpuError::Invalid("canvas memory is not host visible"));
        }
        if self.vk_format != vk::Format::R8G8B8A8_UNORM
            && self.vk_format != vk::Format::R8G8B8A8_SRGB
        {
            return Err(GpuError::Invalid("image format is not 8-bit RGBA"));
        }
        let row_bytes = self.width as usize * 4;
        if rgba.len() != row_bytes * self.height as usize {
            return Err(GpuError::Invalid("write_rgba length mismatch"));
        }
        let span = u64::from(self.offset)
            .saturating_add(
                u64::from(self.height.saturating_sub(1)).saturating_mul(u64::from(self.stride)),
            )
            .saturating_add(row_bytes as u64);
        if usize::try_from(self.stride)
            .ok()
            .is_none_or(|s| s < row_bytes)
            || span > self.mem_size
        {
            return Err(GpuError::Invalid("canvas stride/size out of bounds"));
        }
        // SAFETY: host-visible coherent memory of this image, mapped for the copy only.
        unsafe {
            let mapped = self.gpu.0.device.map_memory(
                self.memory,
                0,
                self.mem_size,
                vk::MemoryMapFlags::empty(),
            )?;
            for row in 0..self.height as usize {
                let dst = self.offset as usize + row * self.stride as usize;
                std::ptr::copy_nonoverlapping(
                    rgba.as_ptr().add(row * row_bytes),
                    mapped.cast::<u8>().add(dst),
                    row_bytes,
                );
            }
            self.gpu.0.device.unmap_memory(self.memory);
        }
        Ok(())
    }

    fn transition_to_shader_read(&self) -> Result<(), GpuError> {
        let _guard = self
            .gpu
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("queue lock poisoned"))?;
        // SAFETY: one-shot setup command buffer waited via fence before returning image.
        unsafe {
            let pool = self.gpu.0.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(self.gpu.0.queue_family),
                None,
            )?;
            let res = (|| -> Result<(), GpuError> {
                let cmd = self.gpu.0.device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )?[0];
                self.gpu.0.device.begin_command_buffer(
                    cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let barrier = vk::ImageMemoryBarrier::default()
                    .image(self.image)
                    .old_layout(vk::ImageLayout::PREINITIALIZED)
                    .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::HOST_WRITE)
                    .dst_access_mask(vk::AccessFlags::SHADER_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(
                        vk::ImageSubresourceRange::default()
                            .aspect_mask(vk::ImageAspectFlags::COLOR)
                            .level_count(1)
                            .layer_count(1),
                    );
                self.gpu.0.device.cmd_pipeline_barrier(
                    cmd,
                    vk::PipelineStageFlags::HOST,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                self.gpu.0.device.end_command_buffer(cmd)?;
                let fence = self
                    .gpu
                    .0
                    .device
                    .create_fence(&vk::FenceCreateInfo::default(), None)?;
                let cmds = [cmd];
                let submit = self.gpu.0.device.queue_submit(
                    self.gpu.0.queue,
                    &[vk::SubmitInfo::default().command_buffers(&cmds)],
                    fence,
                );
                let wait = submit.and_then(|()| {
                    self.gpu
                        .0
                        .device
                        .wait_for_fences(&[fence], true, 2_000_000_000)
                });
                self.gpu.0.device.destroy_fence(fence, None);
                wait.map_err(Into::into)
            })();
            self.gpu.0.device.destroy_command_pool(pool, None);
            res
        }
    }

    /// Exports a duplicate DMA-BUF FD and matching [`RegisterImageMsg`].
    pub fn export_dmabuf(&self, image_id: u64) -> Result<(RegisterImageMsg, OwnedFd), GpuError> {
        let ext_fd =
            ash::khr::external_memory_fd::Device::new(&self.gpu.0.instance, &self.gpu.0.device);
        let info = vk::MemoryGetFdInfoKHR::default()
            .memory(self.memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        // SAFETY: memory was allocated with VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT.
        let raw_fd = unsafe { ext_fd.get_memory_fd(&info) }?;
        if raw_fd < 0 {
            return Err(GpuError::Invalid("vkGetMemoryFdKHR returned negative fd"));
        }
        // SAFETY: vkGetMemoryFdKHR returns a fresh caller-owned fd.
        let fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        Ok((
            RegisterImageMsg {
                image_id,
                width: self.width,
                height: self.height,
                vk_format: self.vk_format.as_raw() as u32,
                sample_count: 1,
                drm_modifier: self.drm_modifier,
                plane_count: 1,
                offsets: [self.offset, 0, 0, 0],
                strides: [self.stride, 0, 0, 0],
                mem_size: self.mem_size,
            },
            fd,
        ))
    }
}

/// Imports a DMA-BUF FD into Vulkan (`VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` or `OPTIMAL`).
pub fn import_dmabuf_image(
    gpu: &GpuDevice,
    desc: &ExternalDmaBufPlaneDesc,
    usage: vk::ImageUsageFlags,
    dmabuf_fd: OwnedFd,
) -> Result<ImportedDmaBufImage, GpuError> {
    if desc.width == 0
        || desc.height == 0
        || !(1..=4).contains(&desc.plane_count)
        || desc.mem_size == 0
    {
        return Err(GpuError::Invalid(
            "invalid DMA-BUF import dimensions/planes",
        ));
    }

    let mut layouts = [vk::SubresourceLayout::default(); 4];
    let n = usize::from(desc.plane_count);
    for (idx, layout) in layouts.iter_mut().enumerate().take(n) {
        *layout = vk::SubresourceLayout::default()
            .offset(desc.offsets[idx])
            .row_pitch(desc.strides[idx]);
    }
    let use_explicit_mod = desc.drm_modifier != DRM_FORMAT_MOD_INVALID;
    let mut mod_create = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default()
        .drm_format_modifier(desc.drm_modifier)
        .plane_layouts(&layouts[..n]);
    let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);

    let mut image_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(desc.vk_format)
        .extent(vk::Extent3D {
            width: desc.width,
            height: desc.height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(desc.sample_count)
        .tiling(if use_explicit_mod {
            vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
        } else {
            vk::ImageTiling::OPTIMAL
        })
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut ext_mem);
    if use_explicit_mod {
        image_info = image_info.push_next(&mut mod_create);
    }

    // SAFETY: pNext chain points to initialized stack structs valid for create_image.
    let image = unsafe { gpu.0.device.create_image(&image_info, None) }?;

    let ext_fd = ash::khr::external_memory_fd::Device::new(&gpu.0.instance, &gpu.0.device);
    let mut fd_props = vk::MemoryFdPropertiesKHR::default();
    // SAFETY: dmabuf_fd is open while querying compatible Vulkan memory types.
    if let Err(err) = unsafe {
        ext_fd.get_memory_fd_properties(
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
            dmabuf_fd.as_raw_fd(),
            &mut fd_props,
        )
    } {
        // SAFETY: unbound image never submitted.
        unsafe { gpu.0.device.destroy_image(image, None) };
        return Err(err.into());
    }
    // SAFETY: image created on this live device.
    let req = unsafe { gpu.0.device.get_image_memory_requirements(image) };
    let compatible_bits = req.memory_type_bits & fd_props.memory_type_bits;
    let mem_type = match gpu
        .memory_type(compatible_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|_| gpu.memory_type(compatible_bits, vk::MemoryPropertyFlags::empty()))
    {
        Ok(idx) => idx,
        Err(err) => {
            // SAFETY: unbound image never submitted.
            unsafe { gpu.0.device.destroy_image(image, None) };
            return Err(err);
        }
    };

    let raw_fd = dmabuf_fd.into_raw_fd();
    let mut import_fd = vk::ImportMemoryFdInfoKHR::default()
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT)
        .fd(raw_fd);
    let mut ded = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc_size = req.size.max(desc.mem_size);
    let mut alloc = vk::MemoryAllocateInfo::default()
        .allocation_size(alloc_size)
        .memory_type_index(mem_type)
        .push_next(&mut import_fd);
    // Dedicated allocation is valid only when subresource offset is zero (single-plane dedicated).
    if desc.offsets[0] == 0 && alloc_size == req.size {
        alloc = alloc.push_next(&mut ded);
    }

    // SAFETY: Vulkan allocate_memory takes ownership of raw_fd ONLY if allocation succeeds.
    // On failure, we reclaim ownership and close raw_fd via OwnedFd::from_raw_fd.
    let memory = match unsafe { gpu.0.device.allocate_memory(&alloc, None) } {
        Ok(mem) => mem,
        Err(err) => {
            // SAFETY: Vulkan spec guarantees failed import does NOT take ownership of fd.
            let _reclaimed = unsafe { OwnedFd::from_raw_fd(raw_fd) };
            // SAFETY: unbound image never submitted.
            unsafe { gpu.0.device.destroy_image(image, None) };
            return Err(err.into());
        }
    };

    // SAFETY: bind at offset 0 (explicit plane offsets are inside `mod_create` when non-zero).
    if let Err(err) = unsafe { gpu.0.device.bind_image_memory(image, memory, 0) } {
        // SAFETY: both image and memory belong exclusively to this failed call.
        unsafe {
            gpu.0.device.destroy_image(image, None);
            gpu.0.device.free_memory(memory, None);
        }
        return Err(err.into());
    }

    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(desc.vk_format)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1),
        );
    // SAFETY: image is bound and backed by live memory.
    let view = match unsafe { gpu.0.device.create_image_view(&view_info, None) } {
        Ok(view) => view,
        Err(err) => {
            // SAFETY: no view created; clean up image and memory.
            unsafe {
                gpu.0.device.destroy_image(image, None);
                gpu.0.device.free_memory(memory, None);
            }
            return Err(err.into());
        }
    };

    Ok(ImportedDmaBufImage {
        gpu: gpu.clone(),
        image,
        view,
        memory,
        width: desc.width,
        height: desc.height,
        format: desc.vk_format,
        linear_sampling: is_linear_format(desc.vk_format),
    })
}

impl ImportedDmaBufImage {
    /// Whether sampling this image yields linear light, so the compositor has
    /// to apply the sRGB curve.
    pub fn needs_oetf(&self, color_space: ColorSpace) -> bool {
        needs_oetf(self.format, color_space)
    }
}

/// A UNORM format says nothing by itself about its values: the application can
/// declare linear light in it (OpenVR `EColorSpace`).
fn needs_oetf(format: vk::Format, color_space: ColorSpace) -> bool {
    is_linear_format(format) || (color_space == ColorSpace::Linear && is_unorm_color(format))
}

fn is_unorm_color(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::R8G8B8A8_UNORM
            | vk::Format::B8G8R8A8_UNORM
            | vk::Format::A8B8G8R8_UNORM_PACK32
            | vk::Format::A2B10G10R10_UNORM_PACK32
            | vk::Format::A2R10G10B10_UNORM_PACK32
            | vk::Format::R16G16B16A16_UNORM
    )
}

fn is_linear_format(format: vk::Format) -> bool {
    matches!(
        format,
        vk::Format::R16G16B16A16_SFLOAT
            | vk::Format::R32G32B32A32_SFLOAT
            | vk::Format::R8G8B8A8_SRGB
            | vk::Format::B8G8R8A8_SRGB
            | vk::Format::A8B8G8R8_SRGB_PACK32
    )
}

/// Pair of Vulkan `R8_UNORM` + `R8G8_UNORM` storage images importing one VA-API NV12 surface.
///
/// The imported `vk::Image` handles cover the VA-API surface's full aligned
/// extent (`aligned_width x aligned_height`, e.g. `1920x1088` for `1080p`) so
/// the padding rows/columns outside the visible frame can be edge-replicated
/// before encoding. `y_plane.{width,height}` and `uv_plane.{width,height}`
/// remain the visible stream dimensions for compute dispatch, SSW, and readback.
pub struct VaapiNv12Target {
    pub y_plane: ImportedDmaBufImage,
    pub uv_plane: ImportedDmaBufImage,
    pub aligned_width: u32,
    pub aligned_height: u32,
}

impl VaapiNv12Target {
    pub fn from_va_descriptor(
        gpu: &GpuDevice,
        va: VaapiSurfaceDescriptor,
    ) -> Result<Self, GpuError> {
        let uv_fd = va
            .dmabuf_fd
            .try_clone()
            .map_err(|_| GpuError::Invalid("dup VA-API DMA-BUF fd failed"))?;
        let aligned_width = va.aligned_width.max(va.width);
        let aligned_height = va.aligned_height.max(va.height);
        let (y_vk_format, uv_vk_format) = match va.pixel_format {
            PixelFormat::Nv12 => (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM),
            PixelFormat::P010 => (vk::Format::R16_UNORM, vk::Format::R16G16_UNORM),
        };
        let y_desc = ExternalDmaBufPlaneDesc {
            width: aligned_width,
            height: aligned_height,
            vk_format: y_vk_format,
            sample_count: vk::SampleCountFlags::TYPE_1,
            drm_modifier: va.drm_modifier,
            plane_count: 1,
            offsets: [u64::from(va.y_offset), 0, 0, 0],
            strides: [u64::from(va.y_pitch), 0, 0, 0],
            mem_size: u64::from(va.object_size),
        };
        let uv_desc = ExternalDmaBufPlaneDesc {
            width: aligned_width / 2,
            height: aligned_height / 2,
            vk_format: uv_vk_format,
            sample_count: vk::SampleCountFlags::TYPE_1,
            drm_modifier: va.drm_modifier,
            plane_count: 1,
            offsets: [u64::from(va.uv_offset), 0, 0, 0],
            strides: [u64::from(va.uv_pitch), 0, 0, 0],
            mem_size: u64::from(va.object_size),
        };
        let usage = vk::ImageUsageFlags::STORAGE
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        let mut y_plane = import_dmabuf_image(gpu, &y_desc, usage, va.dmabuf_fd)?;
        let mut uv_plane = import_dmabuf_image(gpu, &uv_desc, usage, uv_fd)?;
        y_plane.width = va.width;
        y_plane.height = va.height;
        uv_plane.width = va.width / 2;
        uv_plane.height = va.height / 2;
        Ok(Self {
            y_plane,
            uv_plane,
            aligned_width,
            aligned_height,
        })
    }
}

/// Pair of device-local `R8_UNORM` + `R8G8_UNORM` images copied in VRAM into
/// `VkVideoEncoder`'s `G8_B8R8_2PLANE_420_UNORM` source ring (RFC-0012).
pub struct VkVideoNv12Target {
    pub y_plane: ImportedDmaBufImage,
    pub uv_plane: ImportedDmaBufImage,
}

impl VkVideoNv12Target {
    fn create(gpu: &GpuDevice, width: u32, height: u32) -> Result<Self, String> {
        let y_plane = create_device_local_nv12_plane(gpu, width, height, vk::Format::R8_UNORM)
            .map_err(|e| e.to_string())?;
        let uv_plane =
            create_device_local_nv12_plane(gpu, width / 2, height / 2, vk::Format::R8G8_UNORM)
                .map_err(|e| e.to_string())?;
        Ok(Self { y_plane, uv_plane })
    }
}

/// Pair of device-local `R8_UNORM` + `R8G8_UNORM` images plus one exported
/// `OPAQUE_FD` linear NV12 `vk::Buffer` mapped into CUDA for zero-copy NVENC.
pub struct NvencNv12Target {
    gpu: GpuDevice,
    pub y_plane: ImportedDmaBufImage,
    pub uv_plane: ImportedDmaBufImage,
    pub buffer: vk::Buffer,
    pub memory: vk::DeviceMemory,
    pub pitch: u32,
    pub buffer_bytes: u64,
    pub mem_size: u64,
}

impl Drop for NvencNv12Target {
    fn drop(&mut self) {
        // SAFETY: owner quiesces GPU and unregisters CUDA external memory before dropping.
        unsafe {
            self.gpu.0.device.destroy_buffer(self.buffer, None);
            self.gpu.0.device.free_memory(self.memory, None);
        }
    }
}

fn create_device_local_nv12_plane(
    gpu: &GpuDevice,
    width: u32,
    height: u32,
    vk_format: vk::Format,
) -> Result<ImportedDmaBufImage, GpuError> {
    let dev = &gpu.0.device;
    let image_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk_format)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: `image_info` is valid for this call.
    let image = unsafe { dev.create_image(&image_info, None) }?;
    // SAFETY: `image` was created on `dev`.
    let req = unsafe { dev.get_image_memory_requirements(image) };
    let mem_type = gpu
        .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .or_else(|_| gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty()))?;
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(mem_type);
    // SAFETY: `alloc_info` is valid; destroy `image` if allocation/bind/view fails.
    let memory = match unsafe { dev.allocate_memory(&alloc_info, None) } {
        Ok(mem) => mem,
        Err(err) => {
            unsafe { dev.destroy_image(image, None) };
            return Err(err.into());
        }
    };
    if let Err(err) = unsafe { dev.bind_image_memory(image, memory, 0) } {
        unsafe {
            dev.destroy_image(image, None);
            dev.free_memory(memory, None);
        }
        return Err(err.into());
    }
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk_format)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    // SAFETY: `image` is bound to `memory`.
    let view = match unsafe { dev.create_image_view(&view_info, None) } {
        Ok(v) => v,
        Err(err) => {
            unsafe {
                dev.destroy_image(image, None);
                dev.free_memory(memory, None);
            }
            return Err(err.into());
        }
    };
    Ok(ImportedDmaBufImage {
        gpu: gpu.clone(),
        image,
        view,
        memory,
        width,
        height,
        format: vk_format,
        linear_sampling: false,
    })
}

impl NvencNv12Target {
    pub fn create_and_register(
        gpu: &GpuDevice,
        encoder: &mut NvencCudaEncoder,
        slot: u32,
    ) -> Result<Self, String> {
        let width = encoder.width();
        let height = encoder.height();
        let pixel_format = encoder.pixel_format();
        let (y_bpe, y_vk_format, uv_vk_format) = match pixel_format {
            PixelFormat::Nv12 => (1_u32, vk::Format::R8_UNORM, vk::Format::R8G8_UNORM),
            PixelFormat::P010 => (2_u32, vk::Format::R16_UNORM, vk::Format::R16G16_UNORM),
        };
        let align = u32::try_from(gpu.0.buffer_copy_row_pitch_alignment.max(256)).unwrap_or(256);
        let pitch = (width * y_bpe).div_ceil(align) * align;
        let buffer_bytes = u64::from(pitch) * u64::from(height + height / 2);

        let y_plane = create_device_local_nv12_plane(gpu, width, height, y_vk_format)
            .map_err(|e| e.to_string())?;
        let uv_plane = create_device_local_nv12_plane(gpu, width / 2, height / 2, uv_vk_format)
            .map_err(|e| e.to_string())?;

        let dev = &gpu.0.device;
        let mut ext_buf = vk::ExternalMemoryBufferCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let buf_info = vk::BufferCreateInfo::default()
            .size(buffer_bytes)
            .usage(vk::BufferUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .push_next(&mut ext_buf);
        // SAFETY: `buf_info` and `ext_buf` live across `create_buffer`.
        let buffer = unsafe { dev.create_buffer(&buf_info, None) }.map_err(|e| e.to_string())?;
        // SAFETY: `buffer` belongs to `dev`.
        let req = unsafe { dev.get_buffer_memory_requirements(buffer) };
        let mem_type = gpu
            .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .or_else(|_| gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty()))
            .map_err(|e| {
                unsafe { dev.destroy_buffer(buffer, None) };
                e.to_string()
            })?;

        let mut export_info = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        let mut ded_info = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type)
            .push_next(&mut export_info)
            .push_next(&mut ded_info);
        // SAFETY: structs live across `allocate_memory`.
        let memory = unsafe { dev.allocate_memory(&alloc_info, None) }.map_err(|e| {
            unsafe { dev.destroy_buffer(buffer, None) };
            e.to_string()
        })?;
        if let Err(err) = unsafe { dev.bind_buffer_memory(buffer, memory, 0) } {
            unsafe {
                dev.destroy_buffer(buffer, None);
                dev.free_memory(memory, None);
            }
            return Err(err.to_string());
        }

        let ext_fd = ash::khr::external_memory_fd::Device::new(&gpu.0.instance, dev);
        let fd_info = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD);
        // SAFETY: `memory` was allocated with `OPAQUE_FD`.
        let raw_fd = unsafe { ext_fd.get_memory_fd(&fd_info) }.map_err(|e| {
            unsafe {
                dev.destroy_buffer(buffer, None);
                dev.free_memory(memory, None);
            }
            e.to_string()
        })?;
        // SAFETY: `raw_fd` is a newly exported FD owned by us.
        let owned_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
        let target = Self {
            gpu: gpu.clone(),
            y_plane,
            uv_plane,
            buffer,
            memory,
            pitch,
            buffer_bytes,
            mem_size: req.size,
        };
        encoder.register_slot(slot, owned_fd, req.size, buffer_bytes, pitch, true)?;
        Ok(target)
    }
}

/// World-space planar quad parameters for one composited overlay layer.
#[derive(Clone, Copy, Debug)]
pub struct OverlayRenderQuad {
    pub image_id: u64,
    pub center: [f32; 3],
    pub u_axis: [f32; 3],
    pub v_axis: [f32; 3],
    pub normal: [f32; 3],
    pub color_rgba: [f32; 4],
    pub uv_bounds: [f32; 4],
    /// Ignore texture alpha (for opaque `XRGB8888` KMS scanout buffers).
    pub opaque: bool,
    /// Acquire/release this image across `QUEUE_FAMILY_FOREIGN_EXT` (KMS DMA-BUF).
    pub foreign_queue: bool,
    /// Optional KMS hardware cursor plane to blend onto this quad.
    pub cursor: Option<DesktopCursor>,
}

/// Optional compositor layers (fades, grid, skybox override, and 3D overlays)
/// composited inside [`DynamicSbsNv12Pipeline::dispatch_composited`].
#[derive(Clone, Debug)]
pub struct CompositorRenderParams {
    pub has_scene_eyes: bool,
    pub scene_fade_rgba: [f32; 4],
    pub bg_fade_rgba: [f32; 4],
    pub grid_alpha: f32,
    pub left_fov_tan: [f32; 4],
    pub right_fov_tan: [f32; 4],
    pub hmd_pos: [f32; 3],
    pub half_ipd: f32,
    pub hmd_quat: [f32; 4],
    pub skybox_image_ids: [u64; 6],
    pub skybox_count: u8,
    pub overlays: Vec<OverlayRenderQuad>,
    /// Desktop mode: encode this scanout buffer instead of the scene eyes.
    /// Fades, grid, skybox and overlays are ignored while it is set.
    pub desktop: Option<DesktopCompose>,
    /// Drop HSAA's temporal history on this frame (recenter, frame gap…).
    pub hsaa_reset: bool,
}

/// One desktop frame: a registered scanout buffer plus the cursor plane.
///
/// The stream is the buffer itself, not a stereo pair: the left half of the
/// encoded frame samples the left half of the buffer and the right half the
/// right half, so with a stream as large as the buffer every output pixel is
/// one source pixel. This dispatch is also the explicit, measured copy out of
/// the compositor's buffer (ADR-0010): the encoder never reads it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopCompose {
    /// Registered image of the scanout buffer (`XRGB8888` and friends).
    pub image_id: u64,
    /// `[uMin, vMin, uMax, vMax]` of the buffer shown on the monitor.
    pub source_uv: [f32; 4],
    /// Cursor plane drawn over it, when visible.
    pub cursor: Option<DesktopCursor>,
}

impl DesktopCompose {
    /// The whole buffer `image_id`, without a cursor.
    pub const fn whole(image_id: u64) -> Self {
        Self {
            image_id,
            source_uv: [0.0, 0.0, 1.0, 1.0],
            cursor: None,
        }
    }
}

/// Hardware cursor plane placed over a [`DesktopCompose`] buffer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopCursor {
    /// Registered image of the cursor buffer (premultiplied `ARGB8888`).
    pub image_id: u64,
    /// `[uMin, vMin, uMax, vMax]` of the cursor in the desktop buffer.
    pub rect_uv: [f32; 4],
}

impl DesktopCursor {
    /// Cursor of `size` pixels at `position` (top-left in buffer pixels, may
    /// be negative or past the edge) on a desktop buffer of `desktop` pixels.
    pub fn at(image_id: u64, position: [i32; 2], size: [u32; 2], desktop: [u32; 2]) -> Self {
        let w = desktop[0].max(1) as f32;
        let h = desktop[1].max(1) as f32;
        let x = position[0] as f32;
        let y = position[1] as f32;
        Self {
            image_id,
            rect_uv: [
                x / w,
                y / h,
                (x + size[0] as f32) / w,
                (y + size[1] as f32) / h,
            ],
        }
    }
}

impl Default for CompositorRenderParams {
    fn default() -> Self {
        Self {
            has_scene_eyes: true,
            scene_fade_rgba: [0.0; 4],
            bg_fade_rgba: [0.0; 4],
            grid_alpha: 0.0,
            left_fov_tan: [-1.15, 1.0, 1.11, -1.19],
            right_fov_tan: [-1.0, 1.15, 1.11, -1.19],
            hmd_pos: [0.0, 1.6, 0.0],
            half_ipd: 0.032,
            hmd_quat: [0.0, 0.0, 0.0, 1.0],
            skybox_image_ids: [0; 6],
            skybox_count: 0,
            overlays: Vec::new(),
            desktop: None,
            hsaa_reset: false,
        }
    }
}

/// `SNAILXR_CHROMA=sharp` asks for chroma averaged in linear light with the
/// luma corrected to match; anything else keeps the 2x2 mean of sRGB values.
/// Off by default until it is compared in the headset.
fn chroma_mode(value: Option<&str>) -> u32 {
    u32::from(value.is_some_and(|value| value.trim().eq_ignore_ascii_case("sharp")))
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DynamicSbsPushConstants {
    bounds_left: [f32; 4],
    bounds_right: [f32; 4],
    stream_size: [u32; 2],
    left_linear: u32,
    right_linear: u32,
    left_tex_size: [u32; 2],
    right_tex_size: [u32; 2],
    filter_mode: u32,
    sharpness: f32,
    /// 0 = 2x2 mean of sRGB for chroma, 1 = linear-light mean + luma correction.
    chroma_mode: u32,
    /// Keeps `cursor_rect` on the 16-byte boundary GLSL gives a `vec4`.
    _pad: u32,
    cursor_rect: [f32; 4],
    cursor_enabled: u32,
    cursor_linear: u32,
    /// Foveated encoding; `fov_ratio` of 1.0 writes a linear image.
    fov_center_l: [f32; 2],
    fov_center_r: [f32; 2],
    fov_ratio: [f32; 2],
}

// Vulkan only guarantees 128 bytes of push constants.
const _: () = assert!(std::mem::size_of::<DynamicSbsPushConstants>() == 128);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct GpuOverlayQuad {
    center: [f32; 4],
    u_axis: [f32; 4],
    v_axis: [f32; 4],
    normal: [f32; 4],
    color_rgba: [f32; 4],
    uv_bounds: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CompositorUniforms {
    scene_fade: [f32; 4],
    bg_fade: [f32; 4],
    left_fov: [f32; 4],
    right_fov: [f32; 4],
    hmd_pos_ipd: [f32; 4],
    hmd_quat: [f32; 4],
    mode_counts: [u32; 4],
    grid_params: [f32; 4],
    overlays: [GpuOverlayQuad; 4],
}

fn create_compositor_uniform_buffer(
    gpu: &GpuDevice,
    size: vk::DeviceSize,
) -> Result<(vk::Buffer, vk::DeviceMemory, MappedUniforms), GpuError> {
    let dev = &gpu.0.device;
    let buf_info = vk::BufferCreateInfo::default()
        .size(size)
        .usage(vk::BufferUsageFlags::UNIFORM_BUFFER)
        .sharing_mode(vk::SharingMode::EXCLUSIVE);
    // SAFETY: valid POD create info.
    let buffer = unsafe { dev.create_buffer(&buf_info, None) }?;
    // SAFETY: buffer belongs to dev.
    let req = unsafe { dev.get_buffer_memory_requirements(buffer) };
    let mem_type = gpu.memory_type(
        req.memory_type_bits,
        vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
    )?;
    let alloc_info = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(mem_type);
    // SAFETY: alloc_info is stack-local valid POD.
    let memory = match unsafe { dev.allocate_memory(&alloc_info, None) } {
        Ok(m) => m,
        Err(err) => {
            // SAFETY: buffer was never bound or submitted.
            unsafe { dev.destroy_buffer(buffer, None) };
            return Err(err.into());
        }
    };
    // SAFETY: offset 0 fits dedicated memory allocation for `buffer`.
    if let Err(err) = unsafe { dev.bind_buffer_memory(buffer, memory, 0) } {
        // SAFETY: unbound failed resources cleaned up cleanly.
        unsafe {
            dev.destroy_buffer(buffer, None);
            dev.free_memory(memory, None);
        }
        return Err(err.into());
    }
    // SAFETY: the memory is HOST_VISIBLE and not mapped yet; freeing it unmaps.
    let mapped = unsafe { dev.map_memory(memory, 0, size, vk::MemoryMapFlags::empty()) }?;
    let mapped =
        std::ptr::NonNull::new(mapped).ok_or(GpuError::Invalid("uniform memory mapped to null"))?;
    Ok((buffer, memory, MappedUniforms(mapped)))
}

/// The persistent mapping of the compositor uniform buffer.
struct MappedUniforms(std::ptr::NonNull<std::ffi::c_void>);

// SAFETY: the pointer is only written through by the pipeline that owns the
// memory, which moves between threads as a whole.
unsafe impl Send for MappedUniforms {}

/// Image ID bit identifying desktop/cursor scanout buffers (`DESKTOP_IMAGE_BASE`),
/// isolated into a dedicated LRU table so desktop capture never evicts live VR eyes.
const DESKTOP_IMAGE_ID_BIT: u64 = 0x4000_0000_0000_0000;

/// GPU compute pipeline implementing Contract 3 (`dynamic_sbs_nv12.comp` + bounded `ImageTable`).
pub struct DynamicSbsNv12Pipeline {
    gpu: GpuDevice,
    images: ImageTable<ImportedDmaBufImage>,
    desktop_images: ImageTable<ImportedDmaBufImage>,
    fallback_rgba: ExportedDmaBufRgba,
    fallback_view: vk::ImageView,
    uniform_buffer: vk::Buffer,
    uniform_memory: vk::DeviceMemory,
    /// `uniform_memory` stays mapped for the life of the pipeline.
    uniform_mapped: MappedUniforms,
    sampler: vk::Sampler,
    descriptor_layout: vk::DescriptorSetLayout,
    descriptor_pool: vk::DescriptorPool,
    descriptor_set: vk::DescriptorSet,
    pipeline_layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    pipeline_p010: vk::Pipeline,
    cmd_pool: vk::CommandPool,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    timestamp_pool: Option<vk::QueryPool>,
    last_gpu_shader_ns: Option<u64>,
    sampling_filter: SamplingFilter,
    resample_quality: ResampleQuality,
    sharpness_mille: u16,
    explicit_sharpness_percent: u8,
    foveation: Option<FoveationParams>,
    sampling_stats: SamplingStats,
    /// `DynamicSbsPushConstants::chroma_mode`, from `SNAILXR_CHROMA` at start.
    chroma_mode: u32,
    /// HSAA state while `resample_quality` is [`ResampleQuality::Hsaa`].
    hsaa: Option<StereoHsaa>,
    hsaa_status: HsaaStatus,
    /// Experimental (`SNAIL_HSAA_NV12=1`): HSAA writes the planes itself on
    /// frames with nothing to composite.
    hsaa_nv12: bool,
    hsaa_nv12_frames: u64,
    /// The last composite showed the game's eyes without HSAA.
    scene_without_hsaa: bool,
    /// Compositions in a row without HSAA; its memory is freed after
    /// [`HSAA_IDLE_FREE`].
    hsaa_idle: u32,
    /// Device-local HSAA motion seed produced by the latest composition, cleared
    /// whenever HSAA did not run or failed.
    last_hsaa_motion_seed: Option<HsaaMotionSeed>,
    /// Lazy staging buffers for synchronous raw eye readback (`--hsaa-record` only).
    eye_readback: Option<crate::eye_readback::EyeReadback>,
}

/// Compositions without HSAA (about a second) after which its state
/// (~230 MB at 2×1600×1792) is freed.
const HSAA_IDLE_FREE: u32 = 90;

/// Whether HSAA can run on this pipeline's device, and what was reported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HsaaStatus {
    #[default]
    Untried,
    Running,
    /// Could not be created (e.g. no `VK_KHR_vulkan_memory_model`): the
    /// stream stays on the Lanczos fallback.
    Unavailable,
    /// A frame failed to prepare; reported once.
    FrameRejected,
}

impl Drop for DynamicSbsNv12Pipeline {
    fn drop(&mut self) {
        let _ = self.gpu.quiesce_lifecycle();
        self.eye_readback = None;
        self.images.clear();
        self.desktop_images.clear();
        // SAFETY: GPU queue is idle and all descriptors/resources belong to this struct.
        unsafe {
            if let Some(pool) = self.timestamp_pool {
                self.gpu.0.device.destroy_query_pool(pool, None);
            }
            self.gpu.0.device.destroy_fence(self.fence, None);
            self.gpu.0.device.destroy_command_pool(self.cmd_pool, None);
            self.gpu.0.device.destroy_pipeline(self.pipeline, None);
            self.gpu.0.device.destroy_pipeline(self.pipeline_p010, None);
            self.gpu
                .0
                .device
                .destroy_pipeline_layout(self.pipeline_layout, None);
            self.gpu
                .0
                .device
                .destroy_descriptor_pool(self.descriptor_pool, None);
            self.gpu
                .0
                .device
                .destroy_descriptor_set_layout(self.descriptor_layout, None);
            self.gpu.0.device.destroy_sampler(self.sampler, None);
            self.gpu
                .0
                .device
                .destroy_image_view(self.fallback_view, None);
            self.gpu.0.device.destroy_buffer(self.uniform_buffer, None);
            self.gpu.0.device.free_memory(self.uniform_memory, None);
        }
        let _ = &self.fallback_rgba;
    }
}

impl DynamicSbsNv12Pipeline {
    pub fn new(gpu: &GpuDevice) -> Result<Self, GpuError> {
        let dev = &gpu.0.device;
        let fallback_rgba = ExportedDmaBufRgba::create_and_upload(gpu, 1, 1, &[0, 0, 0, 0])?;
        let fallback_view_info = vk::ImageViewCreateInfo::default()
            .image(fallback_rgba.image)
            .view_type(vk::ImageViewType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .subresource_range(
                vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1),
            );
        // SAFETY: `fallback_rgba.image` is live R8G8B8A8_UNORM image.
        let fallback_view = unsafe { dev.create_image_view(&fallback_view_info, None) }?;
        let (uniform_buffer, uniform_memory, uniform_mapped) = create_compositor_uniform_buffer(
            gpu,
            std::mem::size_of::<CompositorUniforms>() as vk::DeviceSize,
        )?;

        let sampler_info = vk::SamplerCreateInfo::default()
            .mag_filter(vk::Filter::LINEAR)
            .min_filter(vk::Filter::LINEAR)
            .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
            .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE);
        // SAFETY: sampler_info has default safe constants.
        let sampler = unsafe { dev.create_sampler(&sampler_info, None) }?;

        let bindings = [
            vk::DescriptorSetLayoutBinding::default()
                .binding(0)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(1)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(2)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(3)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(4)
                .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(5)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(10)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
        ];
        // SAFETY: bindings slice lives across layout creation.
        let descriptor_layout = unsafe {
            dev.create_descriptor_set_layout(
                &vk::DescriptorSetLayoutCreateInfo::default().bindings(&bindings),
                None,
            )
        }?;

        let pool_sizes = [
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(12),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(2),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::UNIFORM_BUFFER)
                .descriptor_count(1),
        ];
        // SAFETY: pool_sizes live across pool creation.
        let descriptor_pool = unsafe {
            dev.create_descriptor_pool(
                &vk::DescriptorPoolCreateInfo::default()
                    .max_sets(1)
                    .pool_sizes(&pool_sizes),
                None,
            )
        }?;
        let set_layouts = [descriptor_layout];
        // SAFETY: set_layouts valid for allocate_descriptor_sets.
        let descriptor_set = unsafe {
            dev.allocate_descriptor_sets(
                &vk::DescriptorSetAllocateInfo::default()
                    .descriptor_pool(descriptor_pool)
                    .set_layouts(&set_layouts),
            )
        }?[0];

        let push_range = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::COMPUTE)
            .offset(0)
            .size(std::mem::size_of::<DynamicSbsPushConstants>() as u32)];
        // SAFETY: layout & push_range live across pipeline_layout creation.
        let pipeline_layout = unsafe {
            dev.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default()
                    .set_layouts(&set_layouts)
                    .push_constant_ranges(&push_range),
                None,
            )
        }?;

        let compile_spv = |spv: &[u8]| -> Result<vk::Pipeline, GpuError> {
            let words: Vec<u32> = spv
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect();
            // SAFETY: embedded SPIR-V verified at compile time; aligned u32 slice.
            let shader = unsafe {
                dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
            }?;
            let entry = c"main";
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::COMPUTE)
                .module(shader)
                .name(entry);
            let cp_info = vk::ComputePipelineCreateInfo::default()
                .stage(stage)
                .layout(pipeline_layout);
            // SAFETY: shader, layout, and entry live during compute pipeline creation.
            let built = unsafe {
                dev.create_compute_pipelines(vk::PipelineCache::null(), &[cp_info], None)
            }
            .map_err(|(_, e)| GpuError::Vulkan(e))?[0];
            // SAFETY: shader module is no longer needed once compute pipeline is compiled.
            unsafe { dev.destroy_shader_module(shader, None) };
            Ok(built)
        };
        let pipeline = compile_spv(DYNAMIC_SBS_NV12_SPV)?;
        let pipeline_p010 = compile_spv(DYNAMIC_SBS_P010_SPV)?;

        // SAFETY: create resettable command pool, 1 primary command buffer, and 1 fence.
        let cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(gpu.0.queue_family),
                None,
            )
        }?;
        // SAFETY: cmd_pool is live.
        let cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }?[0];
        // SAFETY: create unsignaled fence.
        let fence = unsafe { dev.create_fence(&vk::FenceCreateInfo::default(), None) }?;
        let timestamp_pool = if gpu.0.timestamp_valid_bits > 0 && gpu.0.timestamp_period > 0.0 {
            let qp_info = vk::QueryPoolCreateInfo::default()
                .query_type(vk::QueryType::TIMESTAMP)
                .query_count(2);
            // SAFETY: timestamp query pool info is valid; fallback cleanly if driver rejects.
            unsafe { dev.create_query_pool(&qp_info, None) }.ok()
        } else {
            None
        };

        Ok(Self {
            gpu: gpu.clone(),
            images: ImageTable::new(),
            desktop_images: ImageTable::new(),
            fallback_rgba,
            fallback_view,
            uniform_buffer,
            uniform_memory,
            uniform_mapped,
            sampler,
            descriptor_layout,
            descriptor_pool,
            descriptor_set,
            pipeline_layout,
            pipeline,
            pipeline_p010,
            cmd_pool,
            cmd,
            fence,
            timestamp_pool,
            last_gpu_shader_ns: None,
            sampling_filter: SamplingFilter::Bypass,
            resample_quality: ResampleQuality::Lanczos2Cas,
            sharpness_mille: 0,
            explicit_sharpness_percent: 0,
            foveation: None,
            sampling_stats: SamplingStats::default(),
            chroma_mode: chroma_mode(std::env::var("SNAILXR_CHROMA").ok().as_deref()),
            hsaa: None,
            hsaa_status: HsaaStatus::Untried,
            hsaa_nv12: std::env::var("SNAIL_HSAA_NV12").is_ok_and(|v| v.trim() == "1"),
            hsaa_nv12_frames: 0,
            scene_without_hsaa: false,
            hsaa_idle: 0,
            last_hsaa_motion_seed: None,
            eye_readback: None,
        })
    }

    pub fn gpu(&self) -> &GpuDevice {
        &self.gpu
    }

    fn image_table(&self, image_id: u64) -> &ImageTable<ImportedDmaBufImage> {
        if (image_id & DESKTOP_IMAGE_ID_BIT) != 0 {
            &self.desktop_images
        } else {
            &self.images
        }
    }

    fn image_table_mut(&mut self, image_id: u64) -> &mut ImageTable<ImportedDmaBufImage> {
        if (image_id & DESKTOP_IMAGE_ID_BIT) != 0 {
            &mut self.desktop_images
        } else {
            &mut self.images
        }
    }

    pub fn registered_count(&self) -> usize {
        self.images.len() + self.desktop_images.len()
    }

    pub fn has_image(&self, image_id: u64) -> bool {
        self.image_table(image_id).get(image_id).is_some()
    }

    /// Configures real-time GPU spatial sampling filter and CAS sharpening strength.
    pub fn set_sampling(
        &mut self,
        filter: SamplingFilter,
        quality: ResampleQuality,
        sharpness_mille: u16,
    ) {
        self.sampling_filter = filter;
        self.resample_quality = quality;
        self.sharpness_mille = sharpness_mille.min(1_000);
    }

    /// Frees the HSAA state (the next HSAA frame starts over).
    fn drop_hsaa(&mut self) {
        self.last_hsaa_motion_seed = None;
        if self.hsaa.is_some() {
            // Only this pipeline's own submissions use the state and each is
            // waited for; idle the queue anyway before freeing.
            let _ = self.gpu.quiesce_lifecycle();
            self.hsaa = None;
        }
        if self.hsaa_status == HsaaStatus::FrameRejected {
            self.hsaa_status = HsaaStatus::Running;
        }
    }

    /// Prepares HSAA for this frame when it applies: quality
    /// [`ResampleQuality::Hsaa`], scene eyes (not desktop mode), and renders
    /// no larger than the stream's eye (`out`) on either axis. Returns the
    /// views the compositor samples instead of the eyes, at `out` size.
    /// Frames it does not take drop the history, so it never blends across
    /// a gap, and after [`HSAA_IDLE_FREE`] of them its memory.
    #[allow(clippy::too_many_arguments)]
    fn prepare_hsaa(
        &mut self,
        scene: bool,
        views: [vk::ImageView; 2],
        tex_sizes: [[u32; 2]; 2],
        bounds: [[f32; 4]; 2],
        linear: [bool; 2],
        jitter: [EyeJitter; 2],
        out: (u32, u32),
        params: &CompositorRenderParams,
    ) -> Option<[vk::ImageView; 2]> {
        let sources = (self.resample_quality == ResampleQuality::Hsaa && scene)
            .then(|| {
                let left = source_region(bounds[0], tex_sizes[0])?;
                let right = source_region(bounds[1], tex_sizes[1])?;
                let fits = |(w, h): (u32, u32)| w <= out.0 && h <= out.1;
                (fits(left.1) && fits(right.1)).then_some([
                    EyeSource {
                        view: views[0],
                        region: left.0,
                        size: left.1,
                        texture_size: (tex_sizes[0][0], tex_sizes[0][1]),
                    },
                    EyeSource {
                        view: views[1],
                        region: right.0,
                        size: right.1,
                        texture_size: (tex_sizes[1][0], tex_sizes[1][1]),
                    },
                ])
            })
            .flatten();
        let Some(sources) = sources else {
            if let Some(hsaa) = &mut self.hsaa {
                hsaa.reset();
                self.hsaa_idle += 1;
                if self.hsaa_idle >= HSAA_IDLE_FREE {
                    self.drop_hsaa();
                }
            }
            return None;
        };
        self.hsaa_idle = 0;
        if self.hsaa_status == HsaaStatus::Unavailable {
            return None;
        }
        if self.hsaa.as_ref().is_some_and(|h| h.output() != out) {
            self.drop_hsaa();
        }
        if self.hsaa.is_none() {
            match StereoHsaa::new(&self.gpu, out) {
                Ok(hsaa) => {
                    eprintln!("HSAA: reconstructing both eyes at {}x{}", out.0, out.1);
                    self.hsaa = Some(hsaa);
                    self.hsaa_status = HsaaStatus::Running;
                }
                Err(error) => {
                    eprintln!("HSAA unavailable ({error}); resampling with Lanczos instead");
                    self.hsaa_status = HsaaStatus::Unavailable;
                    return None;
                }
            }
        }
        let hsaa = self.hsaa.as_mut()?;
        match hsaa.prepare(
            sources,
            linear,
            [params.left_fov_tan, params.right_fov_tan],
            params.hmd_quat,
            jitter,
            params.hsaa_reset,
        ) {
            Ok(views) => Some(views),
            Err(error) => {
                if self.hsaa_status != HsaaStatus::FrameRejected {
                    eprintln!("HSAA: frame skipped ({error}); resampling with Lanczos");
                    self.hsaa_status = HsaaStatus::FrameRejected;
                }
                hsaa.reset();
                None
            }
        }
    }

    /// Sets explicit user CAS sharpening strength (`0..=100%`), active even at 1:1 scale.
    pub fn set_explicit_sharpness(&mut self, percent: u8) {
        self.explicit_sharpness_percent = percent.min(100);
    }

    /// Warp of the following frames (foveated encoding); `None` or invalid
    /// parameters write a linear image.
    pub fn set_foveation(&mut self, foveation: Option<FoveationParams>) {
        self.foveation = foveation.filter(FoveationParams::is_valid);
    }

    /// Lets HSAA write the NV12 planes on frames with nothing to composite
    /// (no sharpening, fade, grid, overlay, cursor or foveation).
    pub fn set_hsaa_fused_nv12(&mut self, on: bool) {
        self.hsaa_nv12 = on;
    }

    /// Whether the last composite showed the game's eyes without HSAA, which
    /// leaves any projection jitter visible.
    pub const fn scene_without_hsaa(&self) -> bool {
        self.scene_without_hsaa
    }

    /// Frames composed by the fused HSAA → NV12 kernel.
    pub const fn hsaa_fused_frames(&self) -> u64 {
        self.hsaa_nv12_frames
    }

    /// Returns bounded shader sampling & CAS sharpening counters.
    pub const fn sampling_stats(&self) -> SamplingStats {
        self.sampling_stats
    }

    /// Registers/caches a DMA-BUF image from [`RegisterImageMsg`] (`Contract 2.2` LRU cap = 32).
    /// Returns the `image_id` of any LRU-evicted entry after GPU wait-idle so no FD or VRAM leaks.
    pub fn register_image(
        &mut self,
        msg: &RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    ) -> Result<Option<u64>, GpuError> {
        let mut offsets = [0_u64; 4];
        let mut strides = [0_u64; 4];
        for i in 0..4 {
            offsets[i] = u64::from(msg.offsets[i]);
            strides[i] = u64::from(msg.strides[i]);
        }
        let desc = ExternalDmaBufPlaneDesc {
            width: msg.width,
            height: msg.height,
            vk_format: vk::Format::from_raw(msg.vk_format as i32),
            sample_count: vk::SampleCountFlags::from_raw(msg.sample_count),
            drm_modifier: msg.drm_modifier,
            plane_count: msg.plane_count,
            offsets,
            strides,
            mem_size: msg.mem_size,
        };
        let imported =
            import_dmabuf_image(&self.gpu, &desc, vk::ImageUsageFlags::SAMPLED, dmabuf_fd)?;
        if let Some((evicted_id, evicted_img)) = self
            .image_table_mut(msg.image_id)
            .insert_or_evict(msg.image_id, imported)
        {
            self.gpu.quiesce_lifecycle()?;
            drop(evicted_img);
            return Ok(Some(evicted_id));
        }
        Ok(None)
    }

    pub fn unregister_image(&mut self, image_id: u64) -> Result<bool, GpuError> {
        if let Some(removed) = self.image_table_mut(image_id).remove(image_id) {
            self.gpu.quiesce_lifecycle()?;
            drop(removed);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Unregisters a batch of image IDs with at most one GPU lifecycle wait.
    pub fn unregister_images_batch(&mut self, image_ids: &[u64]) -> Result<usize, GpuError> {
        let mut removed = Vec::with_capacity(image_ids.len());
        for &image_id in image_ids {
            if let Some(img) = self.image_table_mut(image_id).remove(image_id) {
                removed.push(img);
            }
        }
        let count = removed.len();
        if count > 0 {
            self.gpu.quiesce_lifecycle()?;
            drop(removed);
        }
        Ok(count)
    }

    /// Reads the raw rendered left/right game eye textures (cropped to `uv_bounds`
    /// and converted to sRGB RGB24) side by side into `out_sbs_rgb`, returning the
    /// cropped per-eye `(width, height)`. Diagnostic only (`--hsaa-record`).
    pub fn read_submitted_eyes_rgb(
        &mut self,
        left: &SubmitEyeMsg,
        right: &SubmitEyeMsg,
        out_sbs_rgb: &mut Vec<u8>,
    ) -> Result<(u32, u32), GpuError> {
        if left.eye != 0 || right.eye != 1 {
            return Err(GpuError::Invalid("SubmitEyeMsg left/right eye mismatch"));
        }
        let cropped = |w: u32, h: u32, b: [f32; 4]| -> Option<(u32, u32)> {
            if w == 0 || h == 0 || !b.iter().all(|v| v.is_finite()) {
                return None;
            }
            let cw = ((w as f32) * (b[2] - b[0]).abs()).round().max(1.0) as u32;
            let ch = ((h as f32) * (b[3] - b[1]).abs()).round().max(1.0) as u32;
            Some((cw, ch))
        };
        let (l_ext, l_src) = {
            let lmeta = self
                .images
                .touch_and_get(left.image_id)
                .ok_or(GpuError::Invalid("left eye image_id not registered"))?;
            let ext = cropped(lmeta.width, lmeta.height, left.uv_bounds)
                .ok_or(GpuError::Invalid("invalid left eye crop extent"))?;
            let src = crate::eye_readback::EyeReadbackSource {
                view: lmeta.view,
                tex_size: [lmeta.width, lmeta.height],
                uv_bounds: left.uv_bounds,
                linear_src: lmeta.needs_oetf(left.color_space),
            };
            (ext, src)
        };
        let (r_ext, r_src) = {
            let rmeta = self
                .images
                .touch_and_get(right.image_id)
                .ok_or(GpuError::Invalid("right eye image_id not registered"))?;
            let ext = cropped(rmeta.width, rmeta.height, right.uv_bounds)
                .ok_or(GpuError::Invalid("invalid right eye crop extent"))?;
            let src = crate::eye_readback::EyeReadbackSource {
                view: rmeta.view,
                tex_size: [rmeta.width, rmeta.height],
                uv_bounds: right.uv_bounds,
                linear_src: rmeta.needs_oetf(right.color_space),
            };
            (ext, src)
        };
        if l_ext != r_ext
            || l_ext.0 > crate::eye_readback::MAX_EYE_READBACK_DIM
            || l_ext.1 > crate::eye_readback::MAX_EYE_READBACK_DIM
        {
            return Err(GpuError::Invalid(
                "left/right eye crop dimensions do not match or exceed limit",
            ));
        }
        if self
            .eye_readback
            .as_ref()
            .is_none_or(|rb| rb.extent() != l_ext)
        {
            self.eye_readback = None;
            self.eye_readback = Some(crate::eye_readback::EyeReadback::new(
                &self.gpu, l_ext.0, l_ext.1,
            )?);
        }
        self.eye_readback
            .as_mut()
            .expect("created above")
            .read(&l_src, &r_src, out_sbs_rgb)?;
        Ok(l_ext)
    }

    /// Dispatches `dynamic_sbs_nv12.comp` writing into `(target.y_plane, target.uv_plane)`,
    /// optionally importing and GPU-waiting on `acquire_sync_fd` for each eye.
    pub fn dispatch_stereo(
        &mut self,
        left: &SubmitEyeMsg,
        right: &SubmitEyeMsg,
        target: &VaapiNv12Target,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
    ) -> Result<(), GpuError> {
        if left.eye != 0 || right.eye != 1 {
            return Err(GpuError::Invalid("SubmitEyeMsg left/right eye mismatch"));
        }
        self.dispatch_composited(
            Some(left),
            Some(right),
            target,
            left_sync_fd,
            right_sync_fd,
            &CompositorRenderParams::default(),
        )
    }

    /// Dispatches `dynamic_sbs_nv12.comp` with optional scene eyes plus compositor fades,
    /// floor grid, skybox override, and sorted 3D/HUD overlay quads.
    pub fn dispatch_composited(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        target: &VaapiNv12Target,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        params: &CompositorRenderParams,
    ) -> Result<(), GpuError> {
        self.dispatch_composited_to_planes(
            left,
            right,
            &target.y_plane,
            &target.uv_plane,
            (target.aligned_width, target.aligned_height),
            None,
            left_sync_fd,
            right_sync_fd,
            params,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dispatch_composited_to_planes(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        y_plane: &ImportedDmaBufImage,
        uv_plane: &ImportedDmaBufImage,
        aligned_extent: (u32, u32),
        nvenc_copy: Option<(vk::Buffer, u32)>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        params: &CompositorRenderParams,
    ) -> Result<(), GpuError> {
        let w = y_plane.width;
        let h = y_plane.height;
        // Buffers owned by another process (desktop capture), acquired and
        // released around the dispatch so their compression state is kept.
        let mut external_images: Vec<vk::Image> = Vec::with_capacity(2);
        let desktop_mode = params.desktop.is_some();
        if w < 4 || !w.is_multiple_of(4) || h < 2 || !h.is_multiple_of(2) {
            return Err(GpuError::Invalid(
                "stream extent must satisfy w%4==0 && h%2==0",
            ));
        }

        let (
            has_scene,
            left_view,
            right_view,
            left_linear,
            right_linear,
            left_tex_size,
            right_tex_size,
            bounds_left,
            bounds_right,
            eye_jitter,
        ) = if let Some(desktop) = params.desktop {
            let meta = self
                .image_table_mut(desktop.image_id)
                .touch_and_get(desktop.image_id)
                .ok_or(GpuError::Invalid("desktop image_id not registered"))?;
            if !external_images.contains(&meta.image) {
                external_images.push(meta.image);
            }
            let size = [meta.width, meta.height];
            let [u0, v0, u1, v1] = desktop.source_uv;
            let mid = 0.5 * (u0 + u1);
            (
                1_u32,
                meta.view,
                meta.view,
                meta.linear_sampling,
                meta.linear_sampling,
                size,
                size,
                [u0, v0, mid, v1],
                [mid, v0, u1, v1],
                [EyeJitter::None; 2],
            )
        } else if params.has_scene_eyes {
            let (Some(l), Some(r)) = (left, right) else {
                return Err(GpuError::Invalid(
                    "has_scene_eyes requires both left and right SubmitEyeMsg",
                ));
            };
            if l.eye != 0 || r.eye != 1 {
                return Err(GpuError::Invalid("SubmitEyeMsg left/right eye mismatch"));
            }
            // Touch both IDs first so neither triggers eviction confusion.
            let left_meta = self
                .images
                .touch_and_get(l.image_id)
                .ok_or(GpuError::Invalid("left eye image_id not registered"))?;
            let ll = left_meta.needs_oetf(l.color_space);
            let lsz = [left_meta.width, left_meta.height];
            let lv = left_meta.view;

            let right_meta = self
                .images
                .touch_and_get(r.image_id)
                .ok_or(GpuError::Invalid("right eye image_id not registered"))?;
            let rl = right_meta.needs_oetf(r.color_space);
            let rsz = [right_meta.width, right_meta.height];
            let rv = right_meta.view;
            (
                1_u32,
                lv,
                rv,
                ll,
                rl,
                lsz,
                rsz,
                l.uv_bounds,
                r.uv_bounds,
                [EyeJitter::from_submit(l), EyeJitter::from_submit(r)],
            )
        } else {
            (
                0_u32,
                self.fallback_view,
                self.fallback_view,
                false,
                false,
                [1, 1],
                [1, 1],
                [0.0, 0.0, 1.0, 1.0],
                [0.0, 0.0, 1.0, 1.0],
                [EyeJitter::None; 2],
            )
        };

        let mut extra_views = [self.fallback_view; 10];
        let mut extra_general = [false; 10];
        let mut skybox_linear_mask = 0_u32;
        let skybox_count = if !desktop_mode && matches!(params.skybox_count, 1 | 2 | 6) {
            let mut valid_faces = 0_u32;
            for (idx, &img_id) in params
                .skybox_image_ids
                .iter()
                .take(usize::from(params.skybox_count))
                .enumerate()
            {
                if img_id != 0 {
                    if let Some(meta) = self.images.touch_and_get(img_id) {
                        extra_views[idx] = meta.view;
                        if meta.linear_sampling {
                            skybox_linear_mask |= 1_u32 << idx;
                        }
                        valid_faces += 1;
                    }
                }
            }
            if valid_faces == u32::from(params.skybox_count) {
                valid_faces
            } else {
                0
            }
        } else {
            0
        };

        let mut gpu_overlays = [GpuOverlayQuad::default(); 4];
        let mut active_overlays = 0_u32;
        let mut cursor_rect = [0.0_f32; 4];
        let mut cursor_linear = false;
        let mut cursor_slot: u32 = 0;

        let overlays: &[OverlayRenderQuad] = if desktop_mode { &[] } else { &params.overlays };
        let reserve_cursor_slot = overlays.iter().any(|ov| ov.cursor.is_some());
        let max_overlay_slots = if reserve_cursor_slot { 3 } else { 4 };
        for ov in overlays.iter().take(max_overlay_slots) {
            if ov.image_id == 0 {
                continue;
            }
            let Some((ov_view, ov_image, ov_linear)) = self
                .image_table_mut(ov.image_id)
                .touch_and_get(ov.image_id)
                .map(|meta| (meta.view, meta.image, meta.linear_sampling))
            else {
                continue;
            };
            let slot = active_overlays as usize;
            extra_views[6 + slot] = ov_view;
            if ov.foreign_queue {
                extra_general[6 + slot] = true;
                if !external_images.contains(&ov_image) {
                    external_images.push(ov_image);
                }
            }
            let mut has_cursor = false;
            if cursor_slot == 0 {
                if let Some(cursor) = ov.cursor {
                    if let Some(cmeta) = self
                        .image_table_mut(cursor.image_id)
                        .touch_and_get(cursor.image_id)
                    {
                        extra_views[9] = cmeta.view;
                        extra_general[9] = true;
                        if !external_images.contains(&cmeta.image) {
                            external_images.push(cmeta.image);
                        }
                        cursor_rect = cursor.rect_uv;
                        cursor_linear = cmeta.linear_sampling;
                        cursor_slot = 10; // extra_textures[9]
                        has_cursor = true;
                    }
                }
            }
            gpu_overlays[slot] = GpuOverlayQuad {
                center: [ov.center[0], ov.center[1], ov.center[2], 1.0],
                u_axis: [
                    ov.u_axis[0],
                    ov.u_axis[1],
                    ov.u_axis[2],
                    if ov.opaque { 1.0 } else { 0.0 },
                ],
                v_axis: [
                    ov.v_axis[0],
                    ov.v_axis[1],
                    ov.v_axis[2],
                    if has_cursor { 1.0 } else { 0.0 },
                ],
                normal: [
                    ov.normal[0],
                    ov.normal[1],
                    ov.normal[2],
                    if ov_linear { 1.0 } else { 0.0 },
                ],
                color_rgba: ov.color_rgba,
                uv_bounds: ov.uv_bounds,
            };
            active_overlays += 1;
        }

        if desktop_mode {
            if let Some(cursor) = params.desktop.and_then(|desktop| desktop.cursor) {
                if let Some(meta) = self
                    .image_table_mut(cursor.image_id)
                    .touch_and_get(cursor.image_id)
                {
                    extra_views[6] = meta.view;
                    extra_general[6] = true;
                    if !external_images.contains(&meta.image) {
                        external_images.push(meta.image);
                    }
                    cursor_rect = cursor.rect_uv;
                    cursor_linear = meta.linear_sampling;
                    cursor_slot = 7; // extra_textures[6]
                }
            }
        }
        let (scene_fade, grid_alpha) = if desktop_mode {
            ([0.0; 4], 0.0)
        } else {
            (params.scene_fade_rgba, params.grid_alpha)
        };
        let uniforms = CompositorUniforms {
            scene_fade,
            bg_fade: params.bg_fade_rgba,
            left_fov: params.left_fov_tan,
            right_fov: params.right_fov_tan,
            hmd_pos_ipd: [
                params.hmd_pos[0],
                params.hmd_pos[1],
                params.hmd_pos[2],
                params.half_ipd,
            ],
            hmd_quat: params.hmd_quat,
            mode_counts: [has_scene, skybox_count, active_overlays, skybox_linear_mask],
            grid_params: [grid_alpha, 0.0, 0.0, 0.0],
            overlays: gpu_overlays,
        };

        let eye_out_w = w / 2;
        let cropped_extent = |tex: [u32; 2], bounds: [f32; 4]| -> Option<[u32; 2]> {
            if tex[0] == 0 || tex[1] == 0 || !bounds.iter().all(|v| v.is_finite()) {
                return None;
            }
            let sw = ((tex[0] as f32) * (bounds[2] - bounds[0]).abs())
                .round()
                .max(1.0) as u32;
            let sh = ((tex[1] as f32) * (bounds[3] - bounds[1]).abs())
                .round()
                .max(1.0) as u32;
            Some([sw, sh])
        };
        let src_extent = if has_scene != 0 && !desktop_mode {
            cropped_extent(left_tex_size, bounds_left)
                .or_else(|| cropped_extent(right_tex_size, bounds_right))
        } else {
            None
        };
        // HSAA reconstructs the scene eyes at the stream's eye size first; the
        // compositor then samples its output 1:1 with confidence-modulated CAS.
        let hsaa_views = self.prepare_hsaa(
            has_scene != 0 && !desktop_mode,
            [left_view, right_view],
            [left_tex_size, right_tex_size],
            [bounds_left, bounds_right],
            [left_linear, right_linear],
            eye_jitter,
            (eye_out_w, h),
            params,
        );
        let hsaa_active = hsaa_views.is_some();
        self.scene_without_hsaa = has_scene != 0 && !desktop_mode && !hsaa_active;
        let (filter_mode, sharpness) = if hsaa_active {
            resolve_hsaa_post_sampling(src_extent, [eye_out_w, h], self.explicit_sharpness_percent)
        } else {
            resolve_effective_shader_sampling(
                src_extent,
                [eye_out_w, h],
                self.sampling_filter,
                self.resample_quality,
                self.sharpness_mille,
                self.explicit_sharpness_percent,
            )
        };
        let upscaled = src_extent.is_some_and(|[sw, sh]| {
            (sw.saturating_add(1) < eye_out_w && sh <= h.saturating_add(1))
                || (sh.saturating_add(1) < h && sw <= eye_out_w.saturating_add(1))
        });
        let cas_active = has_scene != 0 && filter_mode > 0 && sharpness > 0.0;
        self.sampling_stats.frames_processed =
            self.sampling_stats.frames_processed.saturating_add(1);
        if upscaled {
            self.sampling_stats.upscaled_frames =
                self.sampling_stats.upscaled_frames.saturating_add(1);
        }
        if cas_active {
            self.sampling_stats.cas_applied_frames =
                self.sampling_stats.cas_applied_frames.saturating_add(1);
        }
        let [stat_src_w, stat_src_h] = src_extent.unwrap_or(left_tex_size);
        self.sampling_stats.last_src_width = stat_src_w;
        self.sampling_stats.last_src_height = stat_src_h;
        self.sampling_stats.last_dst_width = eye_out_w;
        self.sampling_stats.last_dst_height = h;
        self.sampling_stats.last_sharpness_mille = if cas_active {
            (sharpness * 1_000.0).round() as u16
        } else {
            0
        };
        self.sampling_stats.last_filter_mode = if hsaa_active {
            SamplingStats::HSAA_MODE
        } else if has_scene != 0 {
            filter_mode as u8
        } else {
            0
        };
        let (left_view, right_view, left_tex_size, right_tex_size, bounds_left, bounds_right) =
            match hsaa_views {
                Some([l, r]) => (
                    l,
                    r,
                    [eye_out_w, h],
                    [eye_out_w, h],
                    [0.0, 0.0, 1.0, 1.0],
                    [0.0, 0.0, 1.0, 1.0],
                ),
                None => (
                    left_view,
                    right_view,
                    left_tex_size,
                    right_tex_size,
                    bounds_left,
                    bounds_right,
                ),
            };

        let foveation = self.foveation.unwrap_or(FoveationParams {
            center_left: [0.5; 2],
            center_right: [0.5; 2],
            edge_ratio: [1.0; 2],
        });
        let push = DynamicSbsPushConstants {
            bounds_left,
            bounds_right,
            stream_size: [w, h],
            left_linear: u32::from(left_linear),
            right_linear: u32::from(right_linear),
            left_tex_size,
            right_tex_size,
            filter_mode,
            sharpness,
            chroma_mode: self.chroma_mode,
            _pad: 0,
            cursor_rect,
            cursor_enabled: cursor_slot,
            cursor_linear: u32::from(cursor_linear),
            fov_center_l: foveation.center_left,
            fov_center_r: foveation.center_right,
            fov_ratio: foveation.edge_ratio,
        };
        let is_p010 = y_plane.format == vk::Format::R16_UNORM;
        // Plan NQ-8a: with nothing but the 1:1 reconstruction to show, HSAA
        // writes the planes itself and the compositor pass is skipped.
        let fused = (!is_p010
            && self.hsaa_nv12
            && hsaa_active
            && filter_mode == 0
            && eye_out_w.is_multiple_of(2)
            && h.is_multiple_of(2)
            && has_scene != 0
            && skybox_count == 0
            && active_overlays == 0
            && scene_fade[3] <= 0.0001
            && grid_alpha <= 0.0001
            && cursor_slot == 0
            && foveation.edge_ratio.iter().all(|r| *r >= 1.0)
            && self.hsaa.as_ref().is_some_and(StereoHsaa::can_write_nv12))
        .then_some(Nv12Output {
            linear: [left_linear, right_linear],
            chroma_mode: self.chroma_mode,
        });
        let push_bytes = unsafe {
            // SAFETY: DynamicSbsPushConstants is #[repr(C)] POD with only f32/u32 fields; its
            // only padding is the explicit, initialized `_pad` field.
            std::slice::from_raw_parts(
                (&push as *const DynamicSbsPushConstants).cast::<u8>(),
                std::mem::size_of::<DynamicSbsPushConstants>(),
            )
        };

        let _queue_guard = self
            .gpu
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("queue lock poisoned"))?;
        let dev = &self.gpu.0.device;

        // SAFETY: the mapping covers one CompositorUniforms in coherent memory;
        // `&mut self` and the fence wait of the previous frame mean the GPU is
        // not reading it.
        unsafe {
            std::ptr::copy_nonoverlapping(
                &uniforms as *const CompositorUniforms,
                self.uniform_mapped.0.cast().as_ptr(),
                1,
            );
        }

        let mut imported_semaphores = Vec::with_capacity(2);
        let import_sync = |sync_fd: Option<OwnedFd>,
                           sems: &mut Vec<vk::Semaphore>|
         -> Result<(), GpuError> {
            let Some(fd) = sync_fd else {
                return Ok(());
            };
            // SAFETY: create semaphore for external sync_fd import.
            let sem = unsafe { dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }?;
            let ext_sem = ash::khr::external_semaphore_fd::Device::new(&self.gpu.0.instance, dev);
            let raw = fd.into_raw_fd();
            let import_info = vk::ImportSemaphoreFdInfoKHR::default()
                .semaphore(sem)
                .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD)
                .flags(vk::SemaphoreImportFlags::TEMPORARY)
                .fd(raw);
            // SAFETY: temporary sync_fd import takes ownership of `raw` on success; reclaim on failure.
            if let Err(err) = unsafe { ext_sem.import_semaphore_fd(&import_info) } {
                let _reclaimed = unsafe { OwnedFd::from_raw_fd(raw) };
                unsafe { dev.destroy_semaphore(sem, None) };
                return Err(err.into());
            }
            sems.push(sem);
            Ok(())
        };

        if let Err(err) = import_sync(left_sync_fd, &mut imported_semaphores)
            .and_then(|()| import_sync(right_sync_fd, &mut imported_semaphores))
        {
            for sem in imported_semaphores {
                // SAFETY: unwaited temporary semaphores destroyed cleanly.
                unsafe { dev.destroy_semaphore(sem, None) };
            }
            return Err(err);
        }

        let res = (|| -> Result<(), GpuError> {
            let scene_layout = if desktop_mode {
                vk::ImageLayout::GENERAL
            } else {
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            };
            let img_l = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(left_view)
                .image_layout(scene_layout)];
            let img_r = [vk::DescriptorImageInfo::default()
                .sampler(self.sampler)
                .image_view(right_view)
                .image_layout(scene_layout)];
            let img_y = [vk::DescriptorImageInfo::default()
                .image_view(y_plane.view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let img_uv = [vk::DescriptorImageInfo::default()
                .image_view(uv_plane.view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let ubo_info = [vk::DescriptorBufferInfo::default()
                .buffer(self.uniform_buffer)
                .offset(0)
                .range(std::mem::size_of::<CompositorUniforms>() as vk::DeviceSize)];
            let extra_infos: [vk::DescriptorImageInfo; 10] = std::array::from_fn(|idx| {
                let layout = if extra_general[idx] {
                    vk::ImageLayout::GENERAL
                } else {
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                };
                vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(extra_views[idx])
                    .image_layout(layout)
            });

            let writes = [
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(0)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_l),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(1)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&img_r),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(2)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&img_y),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(3)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&img_uv),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(4)
                    .descriptor_type(vk::DescriptorType::UNIFORM_BUFFER)
                    .buffer_info(&ubo_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(5)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&extra_infos),
            ];
            // SAFETY: all referenced views are live and queue is serialized by queue_lock.
            unsafe {
                dev.update_descriptor_sets(&writes, &[]);
                if let Some(hsaa) = self.hsaa.as_mut().filter(|_| fused.is_some()) {
                    // The previous submission was waited for, and the planes
                    // outlive this one.
                    hsaa.set_planes(y_plane.view, uv_plane.view);
                }
                dev.reset_command_buffer(self.cmd, vk::CommandBufferResetFlags::empty())?;
                dev.begin_command_buffer(
                    self.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                if let Some(pool) = self.timestamp_pool {
                    dev.cmd_reset_query_pool(self.cmd, pool, 0, 2);
                }

                let sub = vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(1);
                let pre_barriers = [
                    vk::ImageMemoryBarrier::default()
                        .image(y_plane.image)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                        .subresource_range(sub),
                    vk::ImageMemoryBarrier::default()
                        .image(uv_plane.image)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                        .subresource_range(sub),
                ];
                dev.cmd_pipeline_barrier(
                    self.cmd,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &pre_barriers,
                );
                // Acquire from the foreign KMS owner in GENERAL layout without
                // transitioning layouts so live scanout CCS metadata stays intact.
                let family = self.gpu.0.queue_family;
                let external_family = self.gpu.external_queue_family();
                let ownership = |image, acquire: bool| {
                    let (src, dst) = if acquire {
                        (external_family, family)
                    } else {
                        (family, external_family)
                    };
                    vk::ImageMemoryBarrier::default()
                        .image(image)
                        .old_layout(vk::ImageLayout::GENERAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_queue_family_index(src)
                        .dst_queue_family_index(dst)
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(if acquire {
                            vk::AccessFlags::SHADER_READ
                        } else {
                            vk::AccessFlags::empty()
                        })
                        .subresource_range(sub)
                };
                let acquires: Vec<_> = external_images
                    .iter()
                    .map(|&image| ownership(image, true))
                    .collect();
                if !acquires.is_empty() {
                    dev.cmd_pipeline_barrier(
                        self.cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &acquires,
                    );
                }
                if let Some(pool) = self.timestamp_pool {
                    dev.cmd_write_timestamp(
                        self.cmd,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        pool,
                        0,
                    );
                }

                if let Some(hsaa) = self.hsaa.as_ref().filter(|_| hsaa_active) {
                    // The eye images are in SHADER_READ_ONLY_OPTIMAL, and the
                    // game's sync fds are waited at the compute stage.
                    hsaa.record(self.cmd, fused);
                }
                if fused.is_none() {
                    let active_pipeline = if is_p010 {
                        self.pipeline_p010
                    } else {
                        self.pipeline
                    };
                    dev.cmd_bind_pipeline(
                        self.cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        active_pipeline,
                    );
                    dev.cmd_bind_descriptor_sets(
                        self.cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        self.pipeline_layout,
                        0,
                        &[self.descriptor_set],
                        &[],
                    );
                    dev.cmd_push_constants(
                        self.cmd,
                        self.pipeline_layout,
                        vk::ShaderStageFlags::COMPUTE,
                        0,
                        push_bytes,
                    );
                    let gx = (w / 2).div_ceil(8);
                    let gy = (h / 2).div_ceil(8);
                    dev.cmd_dispatch(self.cmd, gx, gy, 1);
                }

                if let Some((copy_buf, pitch)) = nvenc_copy {
                    let pre_copy = [
                        vk::ImageMemoryBarrier::default()
                            .image(y_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .subresource_range(sub),
                        vk::ImageMemoryBarrier::default()
                            .image(uv_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .subresource_range(sub),
                    ];
                    dev.cmd_pipeline_barrier(
                        self.cmd,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &pre_copy,
                    );
                    let layer = vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    };
                    let y_row_len = if is_p010 { pitch / 2 } else { pitch };
                    let uv_row_len = if is_p010 { pitch / 4 } else { pitch / 2 };
                    let y_copy = [vk::BufferImageCopy {
                        buffer_offset: 0,
                        buffer_row_length: y_row_len,
                        buffer_image_height: h,
                        image_subresource: layer,
                        image_offset: vk::Offset3D::default(),
                        image_extent: vk::Extent3D {
                            width: w,
                            height: h,
                            depth: 1,
                        },
                    }];
                    dev.cmd_copy_image_to_buffer(
                        self.cmd,
                        y_plane.image,
                        vk::ImageLayout::GENERAL,
                        copy_buf,
                        &y_copy,
                    );
                    let uv_copy = [vk::BufferImageCopy {
                        buffer_offset: u64::from(pitch) * u64::from(h),
                        buffer_row_length: uv_row_len,
                        buffer_image_height: h / 2,
                        image_subresource: layer,
                        image_offset: vk::Offset3D::default(),
                        image_extent: vk::Extent3D {
                            width: w / 2,
                            height: h / 2,
                            depth: 1,
                        },
                    }];
                    dev.cmd_copy_image_to_buffer(
                        self.cmd,
                        uv_plane.image,
                        vk::ImageLayout::GENERAL,
                        copy_buf,
                        &uv_copy,
                    );
                    let post_img = [
                        vk::ImageMemoryBarrier::default()
                            .image(y_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .dst_access_mask(vk::AccessFlags::MEMORY_READ)
                            .subresource_range(sub),
                        vk::ImageMemoryBarrier::default()
                            .image(uv_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .dst_access_mask(vk::AccessFlags::MEMORY_READ)
                            .subresource_range(sub),
                    ];
                    let post_buf = [vk::BufferMemoryBarrier::default()
                        .buffer(copy_buf)
                        .offset(0)
                        .size(vk::WHOLE_SIZE)
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::MEMORY_READ)];
                    dev.cmd_pipeline_barrier(
                        self.cmd,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &post_buf,
                        &post_img,
                    );
                } else {
                    // Replicate bottom/right visible edge into VA-API alignment padding
                    // (e.g. rows 1080..1088 on 1080p) so HEVC CBR never encodes uninitialized
                    // zero chroma into the bottom CTU row.
                    let (aligned_w, aligned_h) = aligned_extent;
                    let y_pad_copies = nv12_plane_padding_copies(w, h, aligned_w, aligned_h);
                    let uv_pad_copies =
                        nv12_plane_padding_copies(w / 2, h / 2, aligned_w / 2, aligned_h / 2);
                    let padded = !y_pad_copies.is_empty() || !uv_pad_copies.is_empty();
                    if padded {
                        let pre_pad_barriers = [
                            vk::ImageMemoryBarrier::default()
                                .image(y_plane.image)
                                .old_layout(vk::ImageLayout::GENERAL)
                                .new_layout(vk::ImageLayout::GENERAL)
                                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                                .dst_access_mask(
                                    vk::AccessFlags::TRANSFER_READ
                                        | vk::AccessFlags::TRANSFER_WRITE,
                                )
                                .subresource_range(sub),
                            vk::ImageMemoryBarrier::default()
                                .image(uv_plane.image)
                                .old_layout(vk::ImageLayout::GENERAL)
                                .new_layout(vk::ImageLayout::GENERAL)
                                .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                                .dst_access_mask(
                                    vk::AccessFlags::TRANSFER_READ
                                        | vk::AccessFlags::TRANSFER_WRITE,
                                )
                                .subresource_range(sub),
                        ];
                        dev.cmd_pipeline_barrier(
                            self.cmd,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::PipelineStageFlags::TRANSFER,
                            vk::DependencyFlags::empty(),
                            &[],
                            &[],
                            &pre_pad_barriers,
                        );
                        if !y_pad_copies.is_empty() {
                            dev.cmd_copy_image(
                                self.cmd,
                                y_plane.image,
                                vk::ImageLayout::GENERAL,
                                y_plane.image,
                                vk::ImageLayout::GENERAL,
                                &y_pad_copies,
                            );
                        }
                        if !uv_pad_copies.is_empty() {
                            dev.cmd_copy_image(
                                self.cmd,
                                uv_plane.image,
                                vk::ImageLayout::GENERAL,
                                uv_plane.image,
                                vk::ImageLayout::GENERAL,
                                &uv_pad_copies,
                            );
                        }
                    }

                    // Ensure VA-API media engine sees flushed writes in GENERAL layout.
                    let (post_src_stage, post_src_access) = if padded {
                        (
                            vk::PipelineStageFlags::COMPUTE_SHADER
                                | vk::PipelineStageFlags::TRANSFER,
                            vk::AccessFlags::SHADER_WRITE | vk::AccessFlags::TRANSFER_WRITE,
                        )
                    } else {
                        (
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::AccessFlags::SHADER_WRITE,
                        )
                    };
                    let post_barriers = [
                        vk::ImageMemoryBarrier::default()
                            .image(y_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(post_src_access)
                            .dst_access_mask(vk::AccessFlags::MEMORY_READ)
                            .subresource_range(sub),
                        vk::ImageMemoryBarrier::default()
                            .image(uv_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(post_src_access)
                            .dst_access_mask(vk::AccessFlags::MEMORY_READ)
                            .subresource_range(sub),
                    ];
                    dev.cmd_pipeline_barrier(
                        self.cmd,
                        post_src_stage,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &post_barriers,
                    );
                }
                let releases: Vec<_> = external_images
                    .iter()
                    .map(|&image| ownership(image, false))
                    .collect();
                if !releases.is_empty() {
                    dev.cmd_pipeline_barrier(
                        self.cmd,
                        vk::PipelineStageFlags::COMPUTE_SHADER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &releases,
                    );
                }
                if let Some(pool) = self.timestamp_pool {
                    dev.cmd_write_timestamp(
                        self.cmd,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        pool,
                        1,
                    );
                }
                dev.end_command_buffer(self.cmd)?;

                dev.reset_fences(&[self.fence])?;
                let wait_stages = [vk::PipelineStageFlags::COMPUTE_SHADER; 2];
                let cmds = [self.cmd];
                let submit = vk::SubmitInfo::default()
                    .wait_semaphores(&imported_semaphores)
                    .wait_dst_stage_mask(&wait_stages[..imported_semaphores.len()])
                    .command_buffers(&cmds);
                dev.queue_submit(self.gpu.0.queue, &[submit], self.fence)?;
                dev.wait_for_fences(&[self.fence], true, 2_000_000_000)?;
                self.last_gpu_shader_ns = self.timestamp_pool.and_then(|pool| {
                    let mut timestamps = [0_u64; 2];
                    dev.get_query_pool_results(
                        pool,
                        0,
                        &mut timestamps,
                        vk::QueryResultFlags::TYPE_64 | vk::QueryResultFlags::WAIT,
                    )
                    .ok()?;
                    let bits = self.gpu.0.timestamp_valid_bits.min(64);
                    let mask = if bits == 64 {
                        u64::MAX
                    } else {
                        (1_u64 << bits) - 1
                    };
                    let delta = (timestamps[1].wrapping_sub(timestamps[0])) & mask;
                    let ns = (delta as f64) * f64::from(self.gpu.0.timestamp_period);
                    (ns.is_finite() && ns >= 0.0).then_some(ns as u64)
                });
            }
            Ok(())
        })();

        for sem in imported_semaphores {
            // SAFETY: fence completed or submission errored before semaphore destroy.
            unsafe { dev.destroy_semaphore(sem, None) };
        }
        if let Some(hsaa) = self.hsaa.as_mut().filter(|_| hsaa_active) {
            if res.is_ok() {
                if fused.is_some() {
                    if self.hsaa_nv12_frames == 0 {
                        eprintln!("HSAA: writing the NV12 planes directly (SNAIL_HSAA_NV12)");
                    }
                    self.hsaa_nv12_frames += 1;
                }
                hsaa.commit();
                self.last_hsaa_motion_seed = hsaa.motion_seed();
            } else {
                hsaa.reset();
                self.last_hsaa_motion_seed = None;
            }
        } else {
            self.last_hsaa_motion_seed = None;
        }
        res
    }
}

/// Probes whether the zero-copy hardware pipeline on this host supports
/// `codec`, following the same Vulkan GPU + backend selection order as
/// [`ZeroCopyVideoSession::open_with_codec`].
pub fn supports_zero_copy_codec(render_node: impl AsRef<Path>, codec: crate::VaapiCodec) -> bool {
    supports_zero_copy_codec_with_format(render_node, codec, PixelFormat::Nv12)
}

/// Checks whether the active zero-copy encode backend supports `codec` with
/// `pixel_format` (e.g. `PixelFormat::P010` for HEVC Main10 or AV1 10-bit).
pub fn supports_zero_copy_codec_with_format(
    render_node: impl AsRef<Path>,
    codec: crate::VaapiCodec,
    pixel_format: PixelFormat,
) -> bool {
    if !pixel_format.supported_by_codec(codec) {
        return false;
    }
    let render_ref = render_node.as_ref();
    let pref = configured_encoder_preference();
    if pref == EncoderPreference::VkVideo {
        if let Ok(gpu) = GpuDevice::create_external() {
            if crate::supports_vk_video_codec_with_format(&gpu, codec, pixel_format) {
                return true;
            }
        }
    }
    if pref == EncoderPreference::Vaapi {
        return crate::supports_vaapi_codec_with_format(render_ref, codec, pixel_format);
    }
    #[cfg(not(snail_has_nvenc))]
    {
        crate::supports_vaapi_codec_with_format(render_ref, codec, pixel_format)
    }
    #[cfg(snail_has_nvenc)]
    {
        if pref == EncoderPreference::Nvenc {
            if let Ok(gpu) = GpuDevice::create_external() {
                return crate::supports_nvenc_codec_with_format(&gpu, codec, pixel_format);
            }
            return crate::supports_any_nvenc_codec_with_format(codec, pixel_format);
        }
        if let Ok(gpu) = GpuDevice::create_external() {
            if gpu.is_nvidia() {
                return crate::supports_nvenc_codec_with_format(&gpu, codec, pixel_format);
            }
            return crate::supports_vaapi_codec_with_format(render_ref, codec, pixel_format)
                || crate::supports_nvenc_codec_with_format(&gpu, codec, pixel_format);
        }
        crate::supports_vaapi_codec_with_format(render_ref, codec, pixel_format)
            || crate::supports_any_nvenc_codec_with_format(codec, pixel_format)
    }
}

enum VideoEncodeBackend {
    Vaapi {
        encoder: VaapiDmaBufEncoder,
        targets: Vec<VaapiNv12Target>,
    },
    Nvenc {
        encoder: NvencCudaEncoder,
        targets: Vec<NvencNv12Target>,
    },
    VkVideo {
        encoder: Box<crate::VkVideoEncoder>,
        targets: Vec<VkVideoNv12Target>,
    },
}

#[derive(Clone, Copy, Debug)]
struct SessionMeta {
    backend_kind: EncodeBackendKind,
    codec: crate::VaapiCodec,
    pixel_format: PixelFormat,
    extent: (u32, u32),
    fps_num: u32,
    bitrate_bps: u32,
    profile_name: &'static str,
}

/// Complete zero-copy Vulkan compute -> hardware encode (VA-API or NVENC) pipeline with live resize.
pub struct ZeroCopyVideoSession {
    pipeline: DynamicSbsNv12Pipeline,
    backend: Option<VideoEncodeBackend>,
    meta: SessionMeta,
    next_slot: usize,
    /// Target slot of the last successful composite, for [`Self::read_last_luma`].
    last_slot: Option<usize>,
    /// Created on the first [`Self::read_last_luma`] (recording only).
    luma_readback: Option<crate::luma_readback::LumaReadback>,
}

impl ZeroCopyVideoSession {
    pub fn open(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::open_with_codec(
            gpu,
            render_node,
            crate::VaapiCodec::H264,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    pub fn open_with_codec(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::open_with_codec_and_format(
            gpu,
            render_node,
            codec,
            PixelFormat::Nv12,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_with_codec_and_format(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let render_ref = render_node.as_ref();
        match configured_encoder_preference() {
            EncoderPreference::VkVideo => {
                if crate::supports_vk_video_codec_with_format(gpu, codec, pixel_format) {
                    return Self::open_vkvideo_with_format(
                        gpu,
                        codec,
                        pixel_format,
                        stream_width,
                        stream_height,
                        fps_num,
                        bitrate_bps,
                    );
                }
            }
            EncoderPreference::Vaapi => {
                return Self::open_vaapi_with_format(
                    gpu,
                    render_ref,
                    codec,
                    pixel_format,
                    stream_width,
                    stream_height,
                    fps_num,
                    bitrate_bps,
                );
            }
            EncoderPreference::Nvenc => {
                return Self::open_nvenc_with_format(
                    gpu,
                    codec,
                    pixel_format,
                    stream_width,
                    stream_height,
                    fps_num,
                    bitrate_bps,
                );
            }
            EncoderPreference::Auto => {}
        }
        if gpu.is_nvidia() && crate::supports_nvenc_codec_with_format(gpu, codec, pixel_format) {
            return Self::open_nvenc_with_format(
                gpu,
                codec,
                pixel_format,
                stream_width,
                stream_height,
                fps_num,
                bitrate_bps,
            );
        }
        if crate::supports_vaapi_codec_with_format(render_ref, codec, pixel_format) {
            return Self::open_vaapi_with_format(
                gpu,
                render_ref,
                codec,
                pixel_format,
                stream_width,
                stream_height,
                fps_num,
                bitrate_bps,
            );
        }
        if crate::supports_nvenc_codec_with_format(gpu, codec, pixel_format) {
            return Self::open_nvenc_with_format(
                gpu,
                codec,
                pixel_format,
                stream_width,
                stream_height,
                fps_num,
                bitrate_bps,
            );
        }
        Self::open_vaapi_with_format(
            gpu,
            render_ref,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    pub fn open_vaapi(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::open_vaapi_with_format(
            gpu,
            render_node,
            codec,
            PixelFormat::Nv12,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_vaapi_with_format(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::open_vaapi_tuned_with_format(
            gpu,
            render_node,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
            crate::VaapiTuning::from_env(),
        )
    }

    /// [`Self::open_vaapi`] with explicit encoder tuning.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn open_vaapi_tuned(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        tuning: crate::VaapiTuning,
    ) -> Result<Self, String> {
        Self::open_vaapi_tuned_with_format(
            gpu,
            render_node,
            codec,
            PixelFormat::Nv12,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
            tuning,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn open_vaapi_tuned_with_format(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        tuning: crate::VaapiTuning,
    ) -> Result<Self, String> {
        let pipeline = DynamicSbsNv12Pipeline::new(gpu).map_err(|e| e.to_string())?;
        let encoder = VaapiDmaBufEncoder::open_tuned_with_format(
            render_node,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
            2,
            tuning,
        )?;
        let targets = Self::import_vaapi_targets(gpu, &encoder).map_err(|e| e.to_string())?;
        let meta = SessionMeta {
            backend_kind: EncodeBackendKind::Vaapi,
            codec: encoder.codec(),
            pixel_format: encoder.pixel_format(),
            extent: (encoder.width(), encoder.height()),
            fps_num: encoder.fps_num(),
            bitrate_bps: encoder.bitrate_bps(),
            profile_name: encoder.profile_name(),
        };
        Ok(Self {
            pipeline,
            backend: Some(VideoEncodeBackend::Vaapi { encoder, targets }),
            meta,
            next_slot: 0,
            last_slot: None,
            luma_readback: None,
        })
    }

    pub fn open_nvenc(
        gpu: &GpuDevice,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::open_nvenc_with_format(
            gpu,
            codec,
            PixelFormat::Nv12,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_nvenc_with_format(
        gpu: &GpuDevice,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let pipeline = DynamicSbsNv12Pipeline::new(gpu).map_err(|e| e.to_string())?;
        let (encoder, targets) = Self::build_nvenc_backend(
            gpu,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )?;
        let meta = SessionMeta {
            backend_kind: EncodeBackendKind::Nvenc,
            codec: encoder.codec(),
            pixel_format: encoder.pixel_format(),
            extent: (encoder.width(), encoder.height()),
            fps_num: encoder.fps_num(),
            bitrate_bps: encoder.bitrate_bps(),
            profile_name: encoder.profile_name(),
        };
        Ok(Self {
            pipeline,
            backend: Some(VideoEncodeBackend::Nvenc { encoder, targets }),
            meta,
            next_slot: 0,
            last_slot: None,
            luma_readback: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_nvenc_backend(
        gpu: &GpuDevice,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(NvencCudaEncoder, Vec<NvencNv12Target>), String> {
        let ring_len = 2_u32;
        let mut encoder = NvencCudaEncoder::open_with_codec_and_format(
            gpu,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
            ring_len,
        )?;
        let mut targets = Vec::with_capacity(ring_len as usize);
        for slot in 0..ring_len {
            match NvencNv12Target::create_and_register(gpu, &mut encoder, slot) {
                Ok(target) => targets.push(target),
                Err(err) => {
                    // Unregister CUDA external memory handles before dropping Vulkan buffers.
                    encoder.clear_slots();
                    drop(targets);
                    return Err(err);
                }
            }
        }
        Ok((encoder, targets))
    }

    /// Opens an explicit opt-in Vulkan Video (`VK_KHR_video_encode_*`) zero-copy
    /// session (RFC-0012 Phase 1).
    #[allow(clippy::too_many_arguments)]
    pub fn open_vkvideo_with_format(
        gpu: &GpuDevice,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        let pipeline = DynamicSbsNv12Pipeline::new(gpu).map_err(|e| e.to_string())?;
        let (encoder, targets) = Self::build_vkvideo_backend(
            gpu,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )?;
        let meta = SessionMeta {
            backend_kind: EncodeBackendKind::VkVideo,
            codec: encoder.codec(),
            pixel_format: encoder.pixel_format(),
            extent: (encoder.width(), encoder.height()),
            fps_num: encoder.fps_num(),
            bitrate_bps: encoder.bitrate_bps(),
            profile_name: encoder.profile_name(),
        };
        Ok(Self {
            pipeline,
            backend: Some(VideoEncodeBackend::VkVideo {
                encoder: Box::new(encoder),
                targets,
            }),
            meta,
            next_slot: 0,
            last_slot: None,
            luma_readback: None,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn build_vkvideo_backend(
        gpu: &GpuDevice,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(crate::VkVideoEncoder, Vec<VkVideoNv12Target>), String> {
        let encoder = crate::VkVideoEncoder::open(
            gpu,
            codec,
            pixel_format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )?;
        let mut targets = Vec::with_capacity(encoder.slot_count());
        for _ in 0..encoder.slot_count() {
            targets.push(VkVideoNv12Target::create(gpu, stream_width, stream_height)?);
        }
        Ok((encoder, targets))
    }

    fn import_vaapi_targets(
        gpu: &GpuDevice,
        encoder: &VaapiDmaBufEncoder,
    ) -> Result<Vec<VaapiNv12Target>, GpuError> {
        let mut out = Vec::with_capacity(encoder.ring_len() as usize);
        for idx in 0..encoder.ring_len() {
            let va_desc = encoder
                .export_surface(idx)
                .map_err(|_| GpuError::Invalid("vaExportSurfaceHandle failed"))?;
            out.push(VaapiNv12Target::from_va_descriptor(gpu, va_desc)?);
        }
        Ok(out)
    }

    pub fn backend_kind(&self) -> EncodeBackendKind {
        self.meta.backend_kind
    }

    pub fn stream_extent(&self) -> (u32, u32) {
        self.meta.extent
    }

    pub fn fps_num(&self) -> u32 {
        self.meta.fps_num
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.meta.bitrate_bps
    }

    pub fn codec(&self) -> crate::VaapiCodec {
        self.meta.codec
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.meta.pixel_format
    }

    pub fn set_bitrate_bps(&mut self, bitrate_bps: u32) -> Result<(), String> {
        let Some(backend) = self.backend.as_mut() else {
            return Err("encode backend unavailable after failed reconfigure".into());
        };
        let res = match backend {
            VideoEncodeBackend::Vaapi { encoder, .. } => encoder.set_bitrate_bps(bitrate_bps),
            VideoEncodeBackend::Nvenc { encoder, .. } => encoder.set_bitrate_bps(bitrate_bps),
            VideoEncodeBackend::VkVideo { encoder, .. } => encoder.set_bitrate_bps(bitrate_bps),
        };
        if res.is_ok() {
            self.meta.bitrate_bps = bitrate_bps;
        }
        res
    }

    pub fn profile_name(&self) -> &'static str {
        self.meta.profile_name
    }

    pub fn registered_images(&self) -> usize {
        self.pipeline.registered_count()
    }

    pub fn has_image(&self, image_id: u64) -> bool {
        self.pipeline.has_image(image_id)
    }

    /// Uploads a CPU RGBA8 image into exportable GPU VRAM and registers it under `image_id`.
    pub fn upload_raw_rgba(
        &mut self,
        image_id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Option<u64>, GpuError> {
        let exported =
            ExportedDmaBufRgba::create_and_upload(self.pipeline.gpu(), width, height, rgba)?;
        let (reg, fd) = exported.export_dmabuf(image_id)?;
        let evicted = self.pipeline.register_image(&reg, fd)?;
        // Wait briefly for GPU lifecycle safety before freeing original staging allocation if needed.
        drop(exported);
        Ok(evicted)
    }

    /// Configures real-time GPU Lanczos-2 / Bilinear sampling and CAS sharpening
    /// on the fixed-canvas Vulkan compute shader without reallocating encoder surfaces.
    pub fn set_sampling(
        &mut self,
        filter: SamplingFilter,
        quality: ResampleQuality,
        sharpness_mille: u16,
    ) {
        self.pipeline.set_sampling(filter, quality, sharpness_mille);
    }

    pub fn set_explicit_sharpness(&mut self, percent: u8) {
        self.pipeline.set_explicit_sharpness(percent);
    }

    /// See [`DynamicSbsNv12Pipeline::set_foveation`].
    pub fn set_foveation(&mut self, foveation: Option<FoveationParams>) {
        self.pipeline.set_foveation(foveation);
    }

    /// See [`DynamicSbsNv12Pipeline::set_hsaa_fused_nv12`].
    pub fn set_hsaa_fused_nv12(&mut self, on: bool) {
        self.pipeline.set_hsaa_fused_nv12(on);
    }

    /// See [`DynamicSbsNv12Pipeline::scene_without_hsaa`].
    pub const fn scene_without_hsaa(&self) -> bool {
        self.pipeline.scene_without_hsaa()
    }

    /// See [`DynamicSbsNv12Pipeline::hsaa_fused_frames`].
    pub const fn hsaa_fused_frames(&self) -> u64 {
        self.pipeline.hsaa_fused_frames()
    }

    pub const fn sampling_stats(&self) -> SamplingStats {
        self.pipeline.sampling_stats()
    }

    pub fn register_image(
        &mut self,
        msg: &RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    ) -> Result<Option<u64>, GpuError> {
        self.pipeline.register_image(msg, dmabuf_fd)
    }

    pub fn unregister_image(&mut self, image_id: u64) -> Result<bool, GpuError> {
        self.pipeline.unregister_image(image_id)
    }

    pub fn unregister_images_batch(&mut self, image_ids: &[u64]) -> Result<usize, GpuError> {
        self.pipeline.unregister_images_batch(image_ids)
    }

    /// Copies the full-resolution **luma** (Y plane, SBS, limited range as
    /// encoded) of the last frame composited by
    /// [`Self::compose_and_encode_composited_gop`] into `out` and returns its
    /// `(width, height)`.
    ///
    /// Diagnostic only (SSW recorder): it adds one synchronous GPU copy and a
    /// CPU read of `width × height` bytes to the calling thread. It must run
    /// before the next composite, which may reuse the surface.
    pub fn read_last_luma(&mut self, out: &mut Vec<u8>) -> Result<(u32, u32), String> {
        let slot = self
            .last_slot
            .ok_or("no composited frame to read (none yet, or the stream was reconfigured)")?;
        let extent = {
            let Some(backend) = self.backend.as_ref() else {
                return Err("encode backend unavailable after failed reconfigure".into());
            };
            let plane = match backend {
                VideoEncodeBackend::Vaapi { targets, .. } => targets
                    .get(slot)
                    .map(|t| &t.y_plane)
                    .ok_or_else(|| "encode backend target slot unavailable".to_string())?,
                VideoEncodeBackend::Nvenc { targets, .. } => targets
                    .get(slot)
                    .map(|t| &t.y_plane)
                    .ok_or_else(|| "encode backend target slot unavailable".to_string())?,
                VideoEncodeBackend::VkVideo { targets, .. } => targets
                    .get(slot)
                    .map(|t| &t.y_plane)
                    .ok_or_else(|| "encode backend target slot unavailable".to_string())?,
            };
            (plane.width, plane.height, plane.format)
        };
        let (extent, plane_format) = ((extent.0, extent.1), extent.2);
        if self
            .luma_readback
            .as_ref()
            .is_none_or(|readback| readback.extent() != extent || readback.format() != plane_format)
        {
            self.luma_readback = None;
            self.luma_readback = Some(
                crate::luma_readback::LumaReadback::with_format(
                    self.pipeline.gpu(),
                    extent.0,
                    extent.1,
                    plane_format,
                )
                .map_err(|e| e.to_string())?,
            );
        }
        let readback = self.luma_readback.as_mut().expect("created above");
        let Some(backend) = self.backend.as_ref() else {
            return Err("encode backend unavailable after failed reconfigure".into());
        };
        let plane = match backend {
            VideoEncodeBackend::Vaapi { targets, .. } => &targets[slot].y_plane,
            VideoEncodeBackend::Nvenc { targets, .. } => &targets[slot].y_plane,
            VideoEncodeBackend::VkVideo { targets, .. } => &targets[slot].y_plane,
        };
        readback.read(plane, out).map_err(|e| e.to_string())?;
        Ok(extent)
    }

    /// The chroma plane of the last composited frame, for tests.
    #[cfg(test)]
    pub(crate) fn read_last_chroma(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        let slot = self.last_slot.ok_or("no composited frame to read")?;
        let plane = match self.backend.as_ref().ok_or("no encode backend")? {
            VideoEncodeBackend::Vaapi { targets, .. } => &targets[slot].uv_plane,
            VideoEncodeBackend::Nvenc { targets, .. } => &targets[slot].uv_plane,
            VideoEncodeBackend::VkVideo { targets, .. } => &targets[slot].uv_plane,
        };
        crate::luma_readback::LumaReadback::with_format(
            self.pipeline.gpu(),
            plane.width,
            plane.height,
            plane.format,
        )
        .and_then(|mut readback| readback.read(plane, out))
        .map_err(|e| e.to_string())
    }

    /// Reads the raw submitted stereo eye textures (cropped and converted to
    /// sRGB RGB24 side by side) into `out_sbs_rgb`, returning `(eye_width, eye_height)`.
    pub fn read_submitted_eyes_rgb(
        &mut self,
        left: &SubmitEyeMsg,
        right: &SubmitEyeMsg,
        out_sbs_rgb: &mut Vec<u8>,
    ) -> Result<(u32, u32), String> {
        self.pipeline
            .read_submitted_eyes_rgb(left, right, out_sbs_rgb)
            .map_err(|e| e.to_string())
    }

    /// Reallocates ONLY the NV12 target ring & encoder context in place, preserving all
    /// registered game `VkImage`s (`ImageTable`) for instant live resolution changes (`Contract 4`).
    pub fn reconfigure(
        &mut self,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        let codec = self.codec();
        self.reconfigure_with_codec(codec, stream_width, stream_height, fps_num, bitrate_bps)
    }

    /// Reallocates the NV12/P010 target ring & encoder context in place for a target codec.
    pub fn reconfigure_with_codec(
        &mut self,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        let format = if self.meta.pixel_format.supported_by_codec(codec) {
            self.meta.pixel_format
        } else {
            PixelFormat::Nv12
        };
        self.reconfigure_with_codec_and_format(
            codec,
            format,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    /// Reallocates the NV12/P010 target ring & encoder context in place for a
    /// target codec and pixel format.
    pub fn reconfigure_with_codec_and_format(
        &mut self,
        codec: crate::VaapiCodec,
        pixel_format: PixelFormat,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        if !pixel_format.supported_by_codec(codec) {
            return Err(format!(
                "pixel format {pixel_format:?} is not supported for {codec:?}"
            ));
        }
        if stream_width < 64
            || stream_height < 64
            || stream_width > 16_384
            || stream_height > 16_384
            || (stream_width & 1) != 0
            || (stream_height & 1) != 0
            || fps_num == 0
            || bitrate_bps == 0
        {
            return Err("invalid zero-copy reconfigure parameters".into());
        }
        let gpu = self.pipeline.gpu().clone();
        gpu.quiesce_lifecycle().map_err(|e| e.to_string())?;
        self.last_slot = None;
        self.luma_readback = None;
        if self.backend.is_none() {
            if self.meta.backend_kind == EncodeBackendKind::Nvenc {
                let (encoder, targets) = Self::build_nvenc_backend(
                    &gpu,
                    codec,
                    pixel_format,
                    stream_width,
                    stream_height,
                    fps_num,
                    bitrate_bps,
                )?;
                self.meta = SessionMeta {
                    backend_kind: EncodeBackendKind::Nvenc,
                    codec: encoder.codec(),
                    pixel_format: encoder.pixel_format(),
                    extent: (encoder.width(), encoder.height()),
                    fps_num: encoder.fps_num(),
                    bitrate_bps: encoder.bitrate_bps(),
                    profile_name: encoder.profile_name(),
                };
                self.backend = Some(VideoEncodeBackend::Nvenc { encoder, targets });
                self.next_slot = 0;
                return Ok(());
            }
            if self.meta.backend_kind == EncodeBackendKind::VkVideo {
                let (encoder, targets) = Self::build_vkvideo_backend(
                    &gpu,
                    codec,
                    pixel_format,
                    stream_width,
                    stream_height,
                    fps_num,
                    bitrate_bps,
                )?;
                self.meta = SessionMeta {
                    backend_kind: EncodeBackendKind::VkVideo,
                    codec: encoder.codec(),
                    pixel_format: encoder.pixel_format(),
                    extent: (encoder.width(), encoder.height()),
                    fps_num: encoder.fps_num(),
                    bitrate_bps: encoder.bitrate_bps(),
                    profile_name: encoder.profile_name(),
                };
                self.backend = Some(VideoEncodeBackend::VkVideo {
                    encoder: Box::new(encoder),
                    targets,
                });
                self.next_slot = 0;
                return Ok(());
            }
            return Err("encode backend unavailable after failed reconfigure".into());
        }
        match self.backend.as_mut().expect("checked is_some above") {
            VideoEncodeBackend::Vaapi { encoder, targets } => {
                if !stream_width.is_multiple_of(4) {
                    return Err("VA-API stream width must be a multiple of 4".into());
                }
                let prev = (
                    encoder.codec(),
                    encoder.pixel_format(),
                    encoder.width(),
                    encoder.height(),
                    encoder.fps_num(),
                    encoder.bitrate_bps(),
                );
                targets.clear();
                let reconf_result = encoder
                    .reconfigure_with_codec_and_format(
                        codec,
                        pixel_format,
                        stream_width,
                        stream_height,
                        fps_num,
                        bitrate_bps,
                    )
                    .and_then(|()| {
                        Self::import_vaapi_targets(&gpu, encoder).map_err(|e| e.to_string())
                    });
                match reconf_result {
                    Ok(new_targets) => {
                        *targets = new_targets;
                        self.meta = SessionMeta {
                            backend_kind: EncodeBackendKind::Vaapi,
                            codec: encoder.codec(),
                            pixel_format: encoder.pixel_format(),
                            extent: (encoder.width(), encoder.height()),
                            fps_num: encoder.fps_num(),
                            bitrate_bps: encoder.bitrate_bps(),
                            profile_name: encoder.profile_name(),
                        };
                    }
                    Err(err) => {
                        let restore = encoder
                            .reconfigure_with_codec_and_format(
                                prev.0, prev.1, prev.2, prev.3, prev.4, prev.5,
                            )
                            .and_then(|()| {
                                Self::import_vaapi_targets(&gpu, encoder).map_err(|e| e.to_string())
                            });
                        match restore {
                            Ok(restored) => {
                                *targets = restored;
                                return Err(err);
                            }
                            Err(restore_err) => {
                                self.backend = None;
                                return Err(format!(
                                    "{err} (and failed to restore previous VA-API session: {restore_err})"
                                ));
                            }
                        }
                    }
                }
            }
            VideoEncodeBackend::Nvenc { encoder, .. } => {
                if !encoder.supports_codec_with_format(codec, pixel_format) {
                    return Err("requested codec/format is not supported by NVENC".into());
                }
                let prev = (
                    encoder.codec(),
                    encoder.pixel_format(),
                    encoder.width(),
                    encoder.height(),
                    encoder.fps_num(),
                    encoder.bitrate_bps(),
                );
                if let Some(VideoEncodeBackend::Nvenc {
                    mut encoder,
                    mut targets,
                }) = self.backend.take()
                {
                    encoder.clear_slots();
                    targets.clear();
                    drop(encoder);
                }
                match Self::build_nvenc_backend(
                    &gpu,
                    codec,
                    pixel_format,
                    stream_width,
                    stream_height,
                    fps_num,
                    bitrate_bps,
                ) {
                    Ok((encoder, targets)) => {
                        self.meta = SessionMeta {
                            backend_kind: EncodeBackendKind::Nvenc,
                            codec: encoder.codec(),
                            pixel_format: encoder.pixel_format(),
                            extent: (encoder.width(), encoder.height()),
                            fps_num: encoder.fps_num(),
                            bitrate_bps: encoder.bitrate_bps(),
                            profile_name: encoder.profile_name(),
                        };
                        self.backend = Some(VideoEncodeBackend::Nvenc { encoder, targets });
                    }
                    Err(err) => {
                        match Self::build_nvenc_backend(
                            &gpu, prev.0, prev.1, prev.2, prev.3, prev.4, prev.5,
                        ) {
                            Ok((encoder, targets)) => {
                                self.backend = Some(VideoEncodeBackend::Nvenc { encoder, targets });
                                return Err(err);
                            }
                            Err(restore_err) => {
                                return Err(format!(
                                    "{err} (and failed to restore previous NVENC session: {restore_err})"
                                ));
                            }
                        }
                    }
                }
            }
            VideoEncodeBackend::VkVideo { encoder, .. } => {
                let prev = (
                    encoder.codec(),
                    encoder.pixel_format(),
                    encoder.width(),
                    encoder.height(),
                    encoder.fps_num(),
                    encoder.bitrate_bps(),
                );
                drop(self.backend.take());
                match Self::build_vkvideo_backend(
                    &gpu,
                    codec,
                    pixel_format,
                    stream_width,
                    stream_height,
                    fps_num,
                    bitrate_bps,
                ) {
                    Ok((encoder, targets)) => {
                        self.meta = SessionMeta {
                            backend_kind: EncodeBackendKind::VkVideo,
                            codec: encoder.codec(),
                            pixel_format: encoder.pixel_format(),
                            extent: (encoder.width(), encoder.height()),
                            fps_num: encoder.fps_num(),
                            bitrate_bps: encoder.bitrate_bps(),
                            profile_name: encoder.profile_name(),
                        };
                        self.backend = Some(VideoEncodeBackend::VkVideo {
                            encoder: Box::new(encoder),
                            targets,
                        });
                    }
                    Err(err) => {
                        match Self::build_vkvideo_backend(
                            &gpu, prev.0, prev.1, prev.2, prev.3, prev.4, prev.5,
                        ) {
                            Ok((encoder, targets)) => {
                                self.backend = Some(VideoEncodeBackend::VkVideo {
                                    encoder: Box::new(encoder),
                                    targets,
                                });
                                return Err(err);
                            }
                            Err(restore_err) => {
                                return Err(format!(
                                    "{err} (and failed to restore previous Vulkan Video session: {restore_err})"
                                ));
                            }
                        }
                    }
                }
            }
        }
        self.next_slot = 0;
        Ok(())
    }

    /// Zero-copy stereo composite + BT.709 convert + hardware encode on GPU VRAM.
    pub fn compose_and_encode(
        &mut self,
        left: &SubmitEyeMsg,
        right: &SubmitEyeMsg,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
    ) -> Result<EncodedAccessUnit, String> {
        self.compose_and_encode_composited(
            Some(left),
            Some(right),
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            &CompositorRenderParams::default(),
        )
    }

    /// Composites optional scene eyes plus fades, grid, skybox override, and 3D overlays
    /// into SBS NV12 VRAM, encodes one access unit (IDR or P-frame per GOP control),
    /// and reports per-stage timings.
    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_gop(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
        allow_p: bool,
        force_idr: bool,
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.compose_and_encode_composited_gop_with(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
            allow_p,
            force_idr,
            |_| {},
        )
    }

    /// [`Self::compose_and_encode_composited_gop`] that calls `after_compose`
    /// with the composited luma (Y plane, SBS, `GENERAL` layout) between
    /// composition and encoding: the SSW estimator (PR-6) submits its compute
    /// work there, so it runs on the GPU while the media engine encodes.
    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_gop_with(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
        allow_p: bool,
        force_idr: bool,
        after_compose: impl FnOnce(&ImportedDmaBufImage),
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.compose_and_encode_composited_gop_with_seed(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
            allow_p,
            force_idr,
            |luma, _| after_compose(luma),
        )
    }

    /// As [`Self::compose_and_encode_composited_gop_with`], also exposing any
    /// device-local [`HsaaMotionSeed`] just produced by HSAA for SSW reuse.
    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_gop_with_seed(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
        allow_p: bool,
        force_idr: bool,
        after_compose: impl FnOnce(&ImportedDmaBufImage, Option<HsaaMotionSeed>),
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        if source_time.domain() != ClockDomain::Pc {
            return Err("source_time must be in ClockDomain::Pc".into());
        }
        let Some(backend_ref) = self.backend.as_ref() else {
            return Err("encode backend unavailable after failed reconfigure".into());
        };
        let ring_len = match backend_ref {
            VideoEncodeBackend::Vaapi { targets, .. } => targets.len(),
            VideoEncodeBackend::Nvenc { targets, .. } => targets.len(),
            VideoEncodeBackend::VkVideo { targets, .. } => targets.len(),
        };
        if ring_len == 0 {
            return Err("encode backend has no active target surfaces".into());
        }
        let slot = self.next_slot % ring_len;
        self.next_slot = self.next_slot.wrapping_add(1);
        self.last_slot = None;
        let vk_started = std::time::Instant::now();
        let backend = self.backend.as_mut().expect("active encode backend");
        match backend {
            VideoEncodeBackend::Vaapi { targets, .. } => {
                let target = &targets[slot];
                self.pipeline
                    .dispatch_composited_to_planes(
                        left,
                        right,
                        &target.y_plane,
                        &target.uv_plane,
                        (target.aligned_width, target.aligned_height),
                        None,
                        left_sync_fd,
                        right_sync_fd,
                        params,
                    )
                    .map_err(|e| e.to_string())?;
            }
            VideoEncodeBackend::Nvenc { targets, .. } => {
                let target = &targets[slot];
                self.pipeline
                    .dispatch_composited_to_planes(
                        left,
                        right,
                        &target.y_plane,
                        &target.uv_plane,
                        (target.y_plane.width, target.y_plane.height),
                        Some((target.buffer, target.pitch)),
                        left_sync_fd,
                        right_sync_fd,
                        params,
                    )
                    .map_err(|e| e.to_string())?;
            }
            VideoEncodeBackend::VkVideo { targets, .. } => {
                let target = &targets[slot];
                self.pipeline
                    .dispatch_composited_to_planes(
                        left,
                        right,
                        &target.y_plane,
                        &target.uv_plane,
                        (target.y_plane.width, target.y_plane.height),
                        None,
                        left_sync_fd,
                        right_sync_fd,
                        params,
                    )
                    .map_err(|e| e.to_string())?;
            }
        }
        self.last_slot = Some(slot);
        let vk_compose_wall_ns = u64::try_from(vk_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let vk_shader_gpu_ns = self.pipeline.last_gpu_shader_ns;
        let backend_ref = self
            .backend
            .as_ref()
            .ok_or_else(|| "encode backend unavailable after failed reconfigure".to_string())?;
        let seed = self.pipeline.last_hsaa_motion_seed;
        match backend_ref {
            VideoEncodeBackend::Vaapi { targets, .. } => {
                after_compose(&targets[slot].y_plane, seed)
            }
            VideoEncodeBackend::Nvenc { targets, .. } => {
                after_compose(&targets[slot].y_plane, seed)
            }
            VideoEncodeBackend::VkVideo { targets, .. } => {
                after_compose(&targets[slot].y_plane, seed)
            }
        }
        let enc_started = std::time::Instant::now();
        let backend_mut = self
            .backend
            .as_mut()
            .ok_or_else(|| "encode backend unavailable after failed reconfigure".to_string())?;
        let au = match backend_mut {
            VideoEncodeBackend::Vaapi { encoder, .. } => encoder.encode_surface_gop(
                slot as u32,
                frame_id,
                source_time,
                allow_p,
                force_idr,
            )?,
            VideoEncodeBackend::Nvenc { encoder, .. } => {
                encoder.encode_slot_gop(slot as u32, frame_id, source_time, allow_p, force_idr)?
            }
            VideoEncodeBackend::VkVideo { encoder, targets } => encoder.encode_slot_gop(
                slot as u32,
                targets[slot].y_plane.image,
                targets[slot].uv_plane.image,
                frame_id,
                source_time,
                allow_p,
                force_idr,
            )?,
        };
        let vaapi_encode_ns = u64::try_from(enc_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        Ok((
            au,
            CompositedEncodeTimings {
                vk_compose_wall_ns,
                vk_shader_gpu_ns,
                vaapi_encode_ns,
            },
        ))
    }

    /// Composites optional scene eyes plus fades, grid, skybox override, and 3D overlays
    /// into SBS NV12 VRAM, encodes one access unit, and reports per-stage timings.
    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_timed(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.compose_and_encode_composited_gop(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
            false,
            true,
        )
    }

    /// Composites optional scene eyes plus fades, grid, skybox override, and 3D overlays
    /// into SBS NV12 VRAM and encodes one access unit.
    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
    ) -> Result<EncodedAccessUnit, String> {
        self.compose_and_encode_composited_timed(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
        )
        .map(|(au, _)| au)
    }
}

/// VA-API-specific wrapper over [`ZeroCopyVideoSession`] preserved for existing callers.
pub struct ZeroCopyVaapiSession {
    inner: ZeroCopyVideoSession,
}

impl ZeroCopyVaapiSession {
    pub fn open(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Self::open_with_codec(
            gpu,
            render_node,
            crate::VaapiCodec::H264,
            stream_width,
            stream_height,
            fps_num,
            bitrate_bps,
        )
    }

    pub fn open_with_codec(
        gpu: &GpuDevice,
        render_node: impl AsRef<Path>,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        Ok(Self {
            inner: ZeroCopyVideoSession::open_vaapi(
                gpu,
                render_node,
                codec,
                stream_width,
                stream_height,
                fps_num,
                bitrate_bps,
            )?,
        })
    }

    pub fn stream_extent(&self) -> (u32, u32) {
        self.inner.stream_extent()
    }

    pub fn fps_num(&self) -> u32 {
        self.inner.fps_num()
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.inner.bitrate_bps()
    }

    pub fn codec(&self) -> crate::VaapiCodec {
        self.inner.codec()
    }

    pub fn set_bitrate_bps(&mut self, bitrate_bps: u32) -> Result<(), String> {
        self.inner.set_bitrate_bps(bitrate_bps)
    }

    pub fn profile_name(&self) -> &'static str {
        self.inner.profile_name()
    }

    pub fn registered_images(&self) -> usize {
        self.inner.registered_images()
    }

    pub fn has_image(&self, image_id: u64) -> bool {
        self.inner.has_image(image_id)
    }

    pub fn upload_raw_rgba(
        &mut self,
        image_id: u64,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Option<u64>, GpuError> {
        self.inner.upload_raw_rgba(image_id, width, height, rgba)
    }

    pub fn set_sampling(
        &mut self,
        filter: SamplingFilter,
        quality: ResampleQuality,
        sharpness_mille: u16,
    ) {
        self.inner.set_sampling(filter, quality, sharpness_mille);
    }

    pub fn set_explicit_sharpness(&mut self, percent: u8) {
        self.inner.set_explicit_sharpness(percent);
    }

    pub fn set_foveation(&mut self, foveation: Option<FoveationParams>) {
        self.inner.set_foveation(foveation);
    }

    pub const fn sampling_stats(&self) -> SamplingStats {
        self.inner.sampling_stats()
    }

    pub fn register_image(
        &mut self,
        msg: &RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    ) -> Result<Option<u64>, GpuError> {
        self.inner.register_image(msg, dmabuf_fd)
    }

    pub fn unregister_image(&mut self, image_id: u64) -> Result<bool, GpuError> {
        self.inner.unregister_image(image_id)
    }

    pub fn read_last_luma(&mut self, out: &mut Vec<u8>) -> Result<(u32, u32), String> {
        self.inner.read_last_luma(out)
    }

    pub fn read_submitted_eyes_rgb(
        &mut self,
        left: &SubmitEyeMsg,
        right: &SubmitEyeMsg,
        out_sbs_rgb: &mut Vec<u8>,
    ) -> Result<(u32, u32), String> {
        self.inner.read_submitted_eyes_rgb(left, right, out_sbs_rgb)
    }

    pub fn reconfigure(
        &mut self,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        self.inner
            .reconfigure(stream_width, stream_height, fps_num, bitrate_bps)
    }

    pub fn reconfigure_with_codec(
        &mut self,
        codec: crate::VaapiCodec,
        stream_width: u32,
        stream_height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        self.inner
            .reconfigure_with_codec(codec, stream_width, stream_height, fps_num, bitrate_bps)
    }

    pub fn compose_and_encode(
        &mut self,
        left: &SubmitEyeMsg,
        right: &SubmitEyeMsg,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
    ) -> Result<EncodedAccessUnit, String> {
        self.inner.compose_and_encode(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_gop(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
        allow_p: bool,
        force_idr: bool,
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.inner.compose_and_encode_composited_gop(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
            allow_p,
            force_idr,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_gop_with(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
        allow_p: bool,
        force_idr: bool,
        after_compose: impl FnOnce(&ImportedDmaBufImage),
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.inner.compose_and_encode_composited_gop_with(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
            allow_p,
            force_idr,
            after_compose,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_gop_with_seed(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
        allow_p: bool,
        force_idr: bool,
        after_compose: impl FnOnce(&ImportedDmaBufImage, Option<HsaaMotionSeed>),
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.inner.compose_and_encode_composited_gop_with_seed(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
            allow_p,
            force_idr,
            after_compose,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited_timed(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
    ) -> Result<(EncodedAccessUnit, CompositedEncodeTimings), String> {
        self.inner.compose_and_encode_composited_timed(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn compose_and_encode_composited(
        &mut self,
        left: Option<&SubmitEyeMsg>,
        right: Option<&SubmitEyeMsg>,
        left_sync_fd: Option<OwnedFd>,
        right_sync_fd: Option<OwnedFd>,
        frame_id: FrameId,
        source_time: TimestampNs,
        params: &CompositorRenderParams,
    ) -> Result<EncodedAccessUnit, String> {
        self.inner.compose_and_encode_composited(
            left,
            right,
            left_sync_fd,
            right_sync_fd,
            frame_id,
            source_time,
            params,
        )
    }
}

/// Ensures GPU device access inside crate stays encapsulated through [`DeviceInner`].
pub(crate) fn _device_inner_marker(_: &Arc<DeviceInner>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoder::{
        verify_avc_bt709_vui, verify_finite_avc_decode, EncoderFrame, EncoderReport,
        HardwareAvcBackend,
    };
    use crate::staging::rgba_stereo_to_nv12;
    use snail_core::unwarp_axis;
    use std::path::PathBuf;
    use std::time::Duration;

    fn solid_rgba(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            out.extend_from_slice(&rgba);
        }
        out
    }

    #[test]
    fn zero_copy_vulkan_compute_and_vaapi_encode_resize_live() {
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 90, 4_000_000).unwrap();

        let left_rgba = solid_rgba(640, 360, [220, 40, 20, 255]);
        let right_rgba = solid_rgba(640, 360, [20, 120, 220, 255]);
        let left_tex = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &left_rgba).unwrap();
        let right_tex = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &right_rgba).unwrap();
        let (reg_l, fd_l) = left_tex.export_dmabuf(1).unwrap();
        let (reg_r, fd_r) = right_tex.export_dmabuf(2).unwrap();
        session.register_image(&reg_l, fd_l).unwrap();
        session.register_image(&reg_r, fd_r).unwrap();

        let sub_l = SubmitEyeMsg {
            frame_id: 1,
            eye: 0,
            image_id: 1,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 10,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let sub_r = SubmitEyeMsg {
            frame_id: 1,
            eye: 1,
            image_id: 2,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 10,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
        let au1 = session
            .compose_and_encode(&sub_l, &sub_r, None, None, FrameId::new(1), ts)
            .unwrap();
        assert_eq!(
            snail_codec::parse_annex_b_access_units::<1>(&au1.bytes)
                .unwrap()
                .len(),
            1
        );
        verify_avc_bt709_vui(&au1, Duration::from_secs(5)).unwrap();

        // Reference BT.709 NV12 check at 640x360 SBS (each eye 320x360)
        let ref_left = solid_rgba(320, 360, [220, 40, 20, 255]);
        let ref_right = solid_rgba(320, 360, [20, 120, 220, 255]);
        let ref_nv12 = rgba_stereo_to_nv12(&ref_left, &ref_right, 320, 360).unwrap();
        let max_err = verify_finite_avc_decode(
            &EncoderReport {
                backend: HardwareAvcBackend::Vaapi {
                    render_node: PathBuf::from(render_node),
                },
                access_units: vec![au1],
                input_bytes: ref_nv12.len(),
                encoded_bytes: 0,
                finite_batch_time: Duration::ZERO,
            },
            640,
            360,
            &[EncoderFrame {
                frame_id: FrameId::new(1),
                source_time: ts,
                nv12: ref_nv12,
            }],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(
            max_err <= 8,
            "BT.709 NV12 roundtrip max_err={max_err} too high"
        );

        // Hot resolution switch WITHOUT dropping game eye registrations (`640x360` -> `1280x720` -> `960x540`)!
        for (idx, (w, h)) in [(1280_u32, 720_u32), (960, 540)].into_iter().enumerate() {
            session.reconfigure(w, h, 90, 8_000_000).unwrap();
            assert_eq!(session.registered_images(), 2);
            let fid = FrameId::new((idx + 2) as u64);
            let au = session
                .compose_and_encode(&sub_l, &sub_r, None, None, fid, ts)
                .unwrap();
            assert_eq!(
                snail_codec::parse_annex_b_access_units::<1>(&au.bytes)
                    .unwrap()
                    .len(),
                1
            );
            verify_avc_bt709_vui(&au, Duration::from_secs(5)).unwrap();

            let ew = w / 2;
            let ref_l2 = solid_rgba(ew, h, [220, 40, 20, 255]);
            let ref_r2 = solid_rgba(ew, h, [20, 120, 220, 255]);
            let ref_nv12_2 = rgba_stereo_to_nv12(&ref_l2, &ref_r2, ew, h).unwrap();
            let err2 = verify_finite_avc_decode(
                &EncoderReport {
                    backend: HardwareAvcBackend::Vaapi {
                        render_node: PathBuf::from(render_node),
                    },
                    access_units: vec![au],
                    input_bytes: ref_nv12_2.len(),
                    encoded_bytes: 0,
                    finite_batch_time: Duration::ZERO,
                },
                w,
                h,
                &[EncoderFrame {
                    frame_id: fid,
                    source_time: ts,
                    nv12: ref_nv12_2,
                }],
                Duration::from_secs(5),
            )
            .unwrap();
            assert!(err2 <= 8, "resized {w}x{h} max_err={err2} too high");
        }

        // Auto-DRS Level 2 upscale + Lanczos2+CAS inside fixed VA-API encoder canvas:
        // lower-res game eyes (448x252 -> 640x540 SBS, i.e. ~480x540 eye) should upscale+sharpen cleanly!
        let scaled_l_rgba = solid_rgba(448, 252, [180, 70, 50, 255]);
        let scaled_r_rgba = solid_rgba(448, 252, [40, 140, 200, 255]);
        let scaled_l =
            ExportedDmaBufRgba::create_and_upload(&gpu, 448, 252, &scaled_l_rgba).unwrap();
        let scaled_r =
            ExportedDmaBufRgba::create_and_upload(&gpu, 448, 252, &scaled_r_rgba).unwrap();
        let (reg_sl, fd_sl) = scaled_l.export_dmabuf(10).unwrap();
        let (reg_sr, fd_sr) = scaled_r.export_dmabuf(11).unwrap();
        session.register_image(&reg_sl, fd_sl).unwrap();
        session.register_image(&reg_sr, fd_sr).unwrap();
        session.set_sampling(
            SamplingFilter::Lanczos2Cas,
            ResampleQuality::Lanczos2Cas,
            450,
        );

        let sub_sl = SubmitEyeMsg {
            image_id: 10,
            ..sub_l
        };
        let sub_sr = SubmitEyeMsg {
            image_id: 11,
            ..sub_r
        };
        let au_scaled = session
            .compose_and_encode(&sub_sl, &sub_sr, None, None, FrameId::new(10), ts)
            .unwrap();
        verify_avc_bt709_vui(&au_scaled, Duration::from_secs(5)).unwrap();
        let stats = session.sampling_stats();
        assert_eq!(stats.frames_processed, 4);
        // Frame 1 is 1:1/downscaled (640x360 -> 320x360) and frame 3 is mixed-axis
        // (640x360 -> 480x540), so only frames 2 and 4 count as pure upscales.
        assert_eq!(stats.upscaled_frames, 2);
        assert_eq!(stats.cas_applied_frames, 2);
        assert_eq!(stats.last_src_width, 448);
        assert_eq!(stats.last_dst_width, 480);
        assert_eq!(stats.last_sharpness_mille, 450);
    }

    /// Intel DG2 scanout modifier (`I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC`).
    const DG2_RC_CCS_CC: u64 = 0x0100_0000_0000_000c;

    /// A `B8G8R8A8` (DRM `XRGB8888`) buffer like a compositor's scanout
    /// buffer: optimal tiling with `modifier`, fast-cleared to `clear` and
    /// with `block` copied over its left half, released to the external
    /// queue in `GENERAL`. `None` when the driver cannot make one.
    fn scanout_like_buffer(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        modifier: u64,
        clear: [u8; 4],
        block: [u8; 4],
    ) -> Option<(vk::Image, vk::DeviceMemory, RegisterImageMsg, OwnedFd)> {
        let planes = gpu.sampled_modifier_planes(vk::Format::B8G8R8A8_UNORM, modifier)?;
        let dev = &gpu.0.device;
        let modifiers = [modifier];
        let mut list =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
        let mut external = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::B8G8R8A8_UNORM)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut external)
            .push_next(&mut list);
        // SAFETY: every struct in the chain lives across the call.
        let image = unsafe { dev.create_image(&info, None) }.ok()?;
        // SAFETY: the image belongs to `dev`.
        let req = unsafe { dev.get_image_memory_requirements(image) };
        let memory_type = gpu
            .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
            .ok()?;
        let mut export = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(memory_type)
            .push_next(&mut export)
            .push_next(&mut dedicated);
        // SAFETY: test-only resources, destroyed by the caller after the GPU idles.
        let memory = unsafe { dev.allocate_memory(&alloc, None) }.ok()?;
        unsafe { dev.bind_image_memory(image, memory, 0) }.ok()?;

        let mut offsets = [0_u32; 4];
        let mut strides = [0_u32; 4];
        let plane_aspects = [
            vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
            vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
        ];
        for plane in 0..planes as usize {
            // SAFETY: the image uses a modifier with `planes` memory planes.
            let layout = unsafe {
                dev.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource {
                        aspect_mask: plane_aspects[plane],
                        mip_level: 0,
                        array_layer: 0,
                    },
                )
            };
            offsets[plane] = layout.offset as u32;
            strides[plane] = layout.row_pitch as u32;
        }

        // Fast clear (exercises the clear-color plane), then real pixels.
        let block_w = width / 2;
        // Memory order of B8G8R8A8 (DRM XRGB8888 little-endian).
        let bgra = [block[2], block[1], block[0], block[3]];
        let block_bytes: Vec<u8> = (0..block_w * height).flat_map(|_| bgra).collect();
        let buffer_info = vk::BufferCreateInfo::default()
            .size(block_bytes.len() as u64)
            .usage(vk::BufferUsageFlags::TRANSFER_SRC);
        // SAFETY: test-only staging buffer in host-visible memory, freed below.
        let (buffer, buffer_memory) = unsafe {
            let buffer = dev.create_buffer(&buffer_info, None).ok()?;
            let req = dev.get_buffer_memory_requirements(buffer);
            let host = gpu
                .memory_type(
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
                .ok()?;
            let memory = dev
                .allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(host),
                    None,
                )
                .ok()?;
            dev.bind_buffer_memory(buffer, memory, 0).ok()?;
            let mapped = dev
                .map_memory(memory, 0, req.size, vk::MemoryMapFlags::empty())
                .ok()?;
            std::ptr::copy_nonoverlapping(
                block_bytes.as_ptr(),
                mapped.cast::<u8>(),
                block_bytes.len(),
            );
            dev.unmap_memory(memory);
            (buffer, memory)
        };
        let range = vk::ImageSubresourceRange::default()
            .aspect_mask(vk::ImageAspectFlags::COLOR)
            .level_count(1)
            .layer_count(1);
        let unorm = |c: [u8; 4]| c.map(|v| f32::from(v) / 255.0);
        // SAFETY: one-shot command buffer waited on before returning.
        unsafe {
            let pool = dev
                .create_command_pool(
                    &vk::CommandPoolCreateInfo::default().queue_family_index(gpu.0.queue_family),
                    None,
                )
                .ok()?;
            let cmd = dev
                .allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .command_buffer_count(1),
                )
                .ok()?[0];
            dev.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
                .ok()?;
            let to_dst = vk::ImageMemoryBarrier::default()
                .image(image)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(range);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TOP_OF_PIPE,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[to_dst],
            );
            dev.cmd_clear_color_image(
                cmd,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &vk::ClearColorValue {
                    float32: unorm(clear),
                },
                &[range],
            );
            let between = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[between],
                &[],
                &[],
            );
            dev.cmd_copy_buffer_to_image(
                cmd,
                buffer,
                image,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &[vk::BufferImageCopy::default()
                    .image_subresource(vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    })
                    .image_extent(vk::Extent3D {
                        width: block_w,
                        height,
                        depth: 1,
                    })],
            );
            // Hand it over like a compositor whose buffer reached scanout.
            let release = vk::ImageMemoryBarrier::default()
                .image(image)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::GENERAL)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .src_queue_family_index(gpu.0.queue_family)
                .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
                .subresource_range(range);
            dev.cmd_pipeline_barrier(
                cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[release],
            );
            dev.end_command_buffer(cmd).ok()?;
            let cmds = [cmd];
            {
                let _queue = gpu.0.queue_lock.lock().ok()?;
                dev.queue_submit(
                    gpu.0.queue,
                    &[vk::SubmitInfo::default().command_buffers(&cmds)],
                    vk::Fence::null(),
                )
                .ok()?;
                dev.queue_wait_idle(gpu.0.queue).ok()?;
            }
            dev.destroy_command_pool(pool, None);
            dev.destroy_buffer(buffer, None);
            dev.free_memory(buffer_memory, None);
        }

        let ext_fd = ash::khr::external_memory_fd::Device::new(&gpu.0.instance, dev);
        let info = vk::MemoryGetFdInfoKHR::default()
            .memory(memory)
            .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        // SAFETY: exportable memory; the returned fd is ours.
        let fd = unsafe { OwnedFd::from_raw_fd(ext_fd.get_memory_fd(&info).ok()?) };
        let msg = RegisterImageMsg {
            image_id: 0,
            width,
            height,
            vk_format: vk::Format::B8G8R8A8_UNORM.as_raw() as u32,
            sample_count: 1,
            drm_modifier: modifier,
            plane_count: planes as u8,
            offsets,
            strides,
            mem_size: req.size,
        };
        Some((image, memory, msg, fd))
    }

    /// Encodes one desktop frame of `desktop` and compares the decode with
    /// the expected pixels (`expected` is `width x height` RGBA).
    fn assert_desktop_frame(
        session: &mut ZeroCopyVideoSession,
        params: &CompositorRenderParams,
        expected: &[u8],
        width: u32,
        height: u32,
        frame: u64,
    ) {
        let render_node = Path::new("/dev/dri/renderD128");
        let ts = TimestampNs::new(ClockDomain::Pc, 3_000_000);
        let (au, timings) = session
            .compose_and_encode_composited_gop(
                None,
                None,
                None,
                None,
                FrameId::new(frame),
                ts,
                params,
                false,
                true,
            )
            .unwrap();
        assert!(timings.vk_compose_wall_ns > 0);
        // The stream is the desktop itself: its halves are the "eyes".
        let half = (width / 2) as usize;
        let (mut left, mut right) = (Vec::new(), Vec::new());
        for row in expected.chunks_exact(width as usize * 4) {
            left.extend_from_slice(&row[..half * 4]);
            right.extend_from_slice(&row[half * 4..]);
        }
        let nv12 = rgba_stereo_to_nv12(&left, &right, width / 2, height).unwrap();
        let max_err = verify_finite_avc_decode(
            &EncoderReport {
                backend: HardwareAvcBackend::Vaapi {
                    render_node: PathBuf::from(render_node),
                },
                access_units: vec![au],
                input_bytes: nv12.len(),
                encoded_bytes: 0,
                finite_batch_time: Duration::ZERO,
            },
            width,
            height,
            &[EncoderFrame {
                frame_id: FrameId::new(frame),
                source_time: ts,
                nv12,
            }],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(max_err <= 8, "desktop frame {frame}: max_err={max_err}");
    }

    /// Intra refresh, frame cap, quality level, CBR and slices together: one IDR,
    /// three slices in every picture, and a stream the headset's validator takes.
    /// With `SNAILXR_TEST_DUMP=<dir>` the streams are written out for ffmpeg.
    #[test]
    fn tuned_vaapi_streams_stay_valid_with_one_idr_and_three_slices() {
        let node = Path::new("/dev/dri/renderD128");
        if !node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if gpu.is_nvidia() {
            return;
        }
        let (w, h) = (640_u32, 360_u32);
        // Blocks of pseudo-random colour: enough detail for every slice to code.
        let mut state = 0x2545_f491_u32;
        let blocks: Vec<[u8; 4]> = (0..(w / 2 / 8) * (h / 8))
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let [r, g, b, _] = state.to_le_bytes();
                [r, g, b, 255]
            })
            .collect();
        let eye: Vec<u8> = (0..h)
            .flat_map(|y| (0..w / 2).map(move |x| (x, y)))
            .flat_map(|(x, y)| blocks[((y / 8) * (w / 2 / 8) + x / 8) as usize])
            .collect();
        for (codec, video_codec) in [
            (crate::VaapiCodec::H264, snail_codec::VideoCodec::Avc),
            (crate::VaapiCodec::Hevc, snail_codec::VideoCodec::Hevc),
            (crate::VaapiCodec::Av1, snail_codec::VideoCodec::Av1),
        ] {
            if !crate::supports_vaapi_codec(node, codec) {
                continue;
            }
            let tuning = crate::VaapiTuning {
                intra_refresh_frames: 16,
                rate_control: 1,
                rc_window_ms: 150,
                max_frame_percent: 200,
                quality_level: 4,
                slices: 3,
            };
            let mut session = ZeroCopyVideoSession::open_vaapi_tuned(
                &gpu, node, codec, w, h, 72, 8_000_000, tuning,
            )
            .unwrap();
            let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &eye).unwrap();
            let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &eye).unwrap();
            let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
            let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
            session.register_image(&reg_l, fd_l).unwrap();
            session.register_image(&reg_r, fd_r).unwrap();
            let params = CompositorRenderParams {
                has_scene_eyes: true,
                ..CompositorRenderParams::default()
            };
            let mut annexb = Vec::new();
            // Past one H.264 frame_num / POC wrap, well beyond the old 240 GOP.
            for seq in 1..=300_u64 {
                let sub_l = SubmitEyeMsg {
                    frame_id: seq,
                    eye: 0,
                    image_id: 1,
                    uv_bounds: [0.0, 0.0, 1.0, 1.0],
                    pose_sequence: 1,
                    submitted_at_pc_ns: 1_000_000,
                    has_acquire_sync_fd: false,
                    render_work_ns: 0,
                    deadline_missed: false,
                    jitter_mode: snail_local_ipc::JitterMode::Off,
                    jitter_data: [0.0; 4],
                    color_space: snail_local_ipc::ColorSpace::Auto,
                };
                let sub_r = SubmitEyeMsg {
                    eye: 1,
                    image_id: 2,
                    ..sub_l
                };
                let (au, _) = session
                    .compose_and_encode_composited_gop(
                        Some(&sub_l),
                        Some(&sub_r),
                        None,
                        None,
                        FrameId::new(seq),
                        TimestampNs::new(ClockDomain::Pc, seq * 13_888_888),
                        &params,
                        true,
                        false,
                    )
                    .unwrap();
                let keyframe = au.dependency == snail_codec::AccessUnitDependency::Independent;
                assert_eq!(keyframe, seq == 1, "{codec:?} frame {seq}");
                snail_codec::validate_access_unit(video_codec, keyframe, &au.bytes)
                    .unwrap_or_else(|error| panic!("{codec:?} frame {seq}: {error}"));
                let slices = au
                    .bytes
                    .windows(4)
                    .filter(|w| {
                        w[..3] == [0, 0, 1]
                            && match video_codec {
                                snail_codec::VideoCodec::Avc => matches!(w[3] & 0x1f, 1 | 5),
                                _ => matches!((w[3] >> 1) & 0x3f, 1 | 19 | 20),
                            }
                    })
                    .count();
                // AV1 has its own tiling and ignores the slice count.
                if codec != crate::VaapiCodec::Av1 {
                    assert_eq!(slices, 3, "{codec:?} frame {seq}");
                }
                annexb.extend_from_slice(&au.bytes);
            }
            if let Ok(dir) = std::env::var("SNAILXR_TEST_DUMP") {
                let ext = match codec {
                    crate::VaapiCodec::H264 => "h264",
                    crate::VaapiCodec::Hevc => "hevc",
                    crate::VaapiCodec::Av1 => "obu",
                };
                std::fs::write(Path::new(&dir).join(format!("tuned.{ext}")), &annexb).unwrap();
            }
        }
    }

    #[test]
    fn desktop_scanout_buffers_encode_one_to_one_with_the_cursor_on_top() {
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let (w, h) = (640_u32, 360_u32);
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, w, h, 60, 8_000_000).unwrap();
        let red = [220, 40, 20, 255];
        let blue = [20, 120, 220, 255];

        // A linear desktop: left half red, right half blue.
        let desktop: Vec<u8> = (0..h)
            .flat_map(|_| (0..w).flat_map(move |x| if x < w / 2 { red } else { blue }))
            .collect();
        let linear = ExportedDmaBufRgba::create_and_upload(&gpu, w, h, &desktop).unwrap();
        let (msg, fd) = linear.export_dmabuf(0x4000_0000_0000_0001).unwrap();
        session.register_image(&msg, fd).unwrap();
        // A 32x32 opaque white cursor (premultiplied) at (100, 64).
        let cursor_id = 0x4000_0000_0000_0002;
        session
            .upload_raw_rgba(cursor_id, 32, 32, &solid_rgba(32, 32, [255; 4]))
            .unwrap();
        let mut params = CompositorRenderParams {
            desktop: Some(DesktopCompose::whole(msg.image_id)),
            // Ignored in desktop mode.
            scene_fade_rgba: [0.0, 0.0, 0.0, 1.0],
            grid_alpha: 1.0,
            ..CompositorRenderParams::default()
        };
        assert_desktop_frame(&mut session, &params, &desktop, w, h, 1);

        params.desktop = Some(DesktopCompose {
            cursor: Some(DesktopCursor::at(cursor_id, [100, 64], [32, 32], [w, h])),
            ..DesktopCompose::whole(msg.image_id)
        });
        let mut with_cursor = desktop.clone();
        for y in 64..96 {
            for x in 100..132 {
                let at = ((y * w + x) * 4) as usize;
                with_cursor[at..at + 4].copy_from_slice(&[255; 4]);
            }
        }
        assert_desktop_frame(&mut session, &params, &with_cursor, w, h, 2);

        // The Arc A750 scanout modifier, when this GPU has it.
        let Some((image, memory, mut ccs, ccs_fd)) =
            scanout_like_buffer(&gpu, w, h, DG2_RC_CCS_CC, blue, red)
        else {
            eprintln!("skipping the CCS buffer: this GPU cannot sample {DG2_RC_CCS_CC:#x}");
            return;
        };
        ccs.image_id = 0x4000_0000_0000_0003;
        session.register_image(&ccs, ccs_fd).unwrap();
        params.desktop = Some(DesktopCompose::whole(ccs.image_id));
        // Two frames: the buffer must survive the release/acquire round trip.
        assert_desktop_frame(&mut session, &params, &desktop, w, h, 3);
        assert_desktop_frame(&mut session, &params, &desktop, w, h, 4);
        session.unregister_image(ccs.image_id).unwrap();
        gpu.quiesce_lifecycle().unwrap();
        // SAFETY: the GPU is idle and nothing references the test buffer.
        unsafe {
            gpu.0.device.destroy_image(image, None);
            gpu.0.device.free_memory(memory, None);
        }
    }

    #[test]
    fn compositor_uniforms_std140_layout_and_fade_overlay_render_cleanly() {
        assert_eq!(std::mem::size_of::<GpuOverlayQuad>(), 96);
        assert_eq!(std::mem::size_of::<CompositorUniforms>(), 512);

        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();

        let ov_rgba = solid_rgba(64, 64, [240, 220, 40, 255]);
        let ov_id = 0x8000_0000_0000_0001_u64;
        session.upload_raw_rgba(ov_id, 64, 64, &ov_rgba).unwrap();
        assert!(session.has_image(ov_id));

        let sky_rgba = solid_rgba(64, 64, [20, 50, 140, 255]);
        let sky_id = 0x8000_0000_0000_0002_u64;
        session.upload_raw_rgba(sky_id, 64, 64, &sky_rgba).unwrap();

        let params = CompositorRenderParams {
            has_scene_eyes: false,
            scene_fade_rgba: [0.0, 0.0, 0.0, 0.5],
            bg_fade_rgba: [0.0; 4],
            grid_alpha: 0.6,
            skybox_image_ids: [sky_id, 0, 0, 0, 0, 0],
            skybox_count: 1,
            overlays: vec![OverlayRenderQuad {
                image_id: ov_id,
                center: [0.0, 1.6, -1.5],
                u_axis: [1.0 / 0.6, 0.0, 0.0],
                v_axis: [0.0, 1.0 / 0.6, 0.0],
                normal: [0.0, 0.0, 1.0],
                color_rgba: [1.0, 1.0, 1.0, 1.0],
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                opaque: false,
                foreign_queue: false,
                cursor: None,
            }],
            ..CompositorRenderParams::default()
        };
        let ts = TimestampNs::new(ClockDomain::Pc, 2_000_000);
        let (au, timings) = session
            .compose_and_encode_composited_timed(
                None,
                None,
                None,
                None,
                FrameId::new(1),
                ts,
                &params,
            )
            .unwrap();
        verify_avc_bt709_vui(&au, Duration::from_secs(5)).unwrap();
        assert!(!au.bytes.is_empty());
        assert!(timings.vk_compose_wall_ns > 0);
        assert!(timings.vaapi_encode_ns > 0);
        if session.pipeline.timestamp_pool.is_some() {
            assert!(timings.vk_shader_gpu_ns.is_some());
        }
    }

    /// Composites one texture shared by both eyes (left half, right half) and
    /// returns the left eye's luma.
    fn left_eye_luma(
        session: &mut ZeroCopyVideoSession,
        image_id: u64,
        left_bounds: [f32; 4],
        quality: ResampleQuality,
        frame: u64,
    ) -> (Vec<u8>, Option<u64>) {
        session.set_sampling(SamplingFilter::Lanczos2Cas, quality, 450);
        let eye = |eye, uv_bounds| SubmitEyeMsg {
            frame_id: frame,
            eye,
            image_id,
            uv_bounds,
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let (_, timings) = session
            .compose_and_encode_composited_timed(
                Some(&eye(0, left_bounds)),
                Some(&eye(1, [0.5, 0.0, 1.0, 1.0])),
                None,
                None,
                FrameId::new(frame),
                TimestampNs::new(ClockDomain::Pc, 4_000_000),
                &CompositorRenderParams::default(),
            )
            .unwrap();
        let mut luma = Vec::new();
        let (w, h) = session.read_last_luma(&mut luma).unwrap();
        let left = luma
            .chunks_exact(w as usize)
            .take(h as usize)
            .flat_map(|row| row[..w as usize / 2].iter().copied())
            .collect();
        (left, timings.vk_shader_gpu_ns)
    }

    /// Uploads a gray image and registers it as `format` (`R8G8B8A8_SRGB` reads
    /// the same bytes through the sampler's sRGB decode, as game textures do).
    fn register_gray(
        gpu: &GpuDevice,
        session: &mut ZeroCopyVideoSession,
        image_id: u64,
        (width, height): (u32, u32),
        format: vk::Format,
        gray: impl Fn(u32, u32) -> u8,
    ) -> ExportedDmaBufRgba {
        let pixels: Vec<u8> = (0..height)
            .flat_map(|y| (0..width).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let v = gray(x, y);
                [v, v, v, 255]
            })
            .collect();
        let image = ExportedDmaBufRgba::create_and_upload(gpu, width, height, &pixels).unwrap();
        let (mut msg, fd) = image.export_dmabuf(image_id).unwrap();
        msg.vk_format = format.as_raw() as u32;
        session.register_image(&msg, fd).unwrap();
        image
    }

    #[test]
    fn hsaa_fused_nv12_writes_the_same_planes_as_the_compositor() {
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !gpu.has_vulkan_memory_model()
            || (!crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
                && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264))
        {
            return;
        }
        // Coloured eyes of 320×360, the stream's eye size, so HSAA is 1:1.
        let size = (640, 360);
        let pixels: Vec<u8> = (0..size.1)
            .flat_map(|y| (0..size.0).map(move |x| (x, y)))
            .flat_map(|(x, y): (u32, u32)| {
                let check = ((x / 3 + y / 5) % 2) as u8 * 160;
                [(x % 256) as u8, (y % 256) as u8, check, 255]
            })
            .collect();
        // A UNORM texture is shown as is; an sRGB one is decoded on the way
        // and re-encoded by whoever writes the planes.
        for format in [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB] {
            for chroma in [0, 1] {
                let planes = |fused: bool| {
                    let mut session =
                        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000)
                            .unwrap();
                    session.pipeline.chroma_mode = chroma;
                    session.set_hsaa_fused_nv12(fused);
                    let image =
                        ExportedDmaBufRgba::create_and_upload(&gpu, size.0, size.1, &pixels)
                            .unwrap();
                    let (mut msg, fd) = image.export_dmabuf(1).unwrap();
                    msg.vk_format = format.as_raw() as u32;
                    session.register_image(&msg, fd).unwrap();
                    let mut planes = Vec::new();
                    for frame in 1..=3 {
                        left_eye_luma(
                            &mut session,
                            1,
                            [0.0, 0.0, 0.5, 1.0],
                            ResampleQuality::Hsaa,
                            frame,
                        );
                        let (mut y, mut uv) = (Vec::new(), Vec::new());
                        session.read_last_luma(&mut y).unwrap();
                        session.read_last_chroma(&mut uv).unwrap();
                        planes.push((y, uv));
                    }
                    assert_eq!(session.hsaa_fused_frames(), if fused { 3 } else { 0 });
                    assert_eq!(session.sampling_stats().last_sharpness_mille, 0);
                    planes
                };
                for (frame, (usual, fused)) in planes(false).iter().zip(planes(true)).enumerate() {
                    let worst = |a: &[u8], b: &[u8]| {
                        assert_eq!(a.len(), b.len());
                        a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
                    };
                    let (y, uv) = (worst(&usual.0, &fused.0), worst(&usual.1, &fused.1));
                    assert!(
                        y <= 1 && uv <= 1,
                        "{format:?} chroma {chroma} frame {frame}: Y {y}, UV {uv}"
                    );
                }
            }
        }
        // An upscaled eye is sharpened after HSAA, which needs the compositor.
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
        session.set_hsaa_fused_nv12(true);
        let image = ExportedDmaBufRgba::create_and_upload(&gpu, 448, 252, &pixels[..448 * 252 * 4])
            .unwrap();
        let (msg, fd) = image.export_dmabuf(1).unwrap();
        session.register_image(&msg, fd).unwrap();
        left_eye_luma(
            &mut session,
            1,
            [0.0, 0.0, 0.5, 1.0],
            ResampleQuality::Hsaa,
            1,
        );
        assert_eq!(session.hsaa_fused_frames(), 0);
        assert!(session.sampling_stats().last_sharpness_mille > 0);
    }

    #[test]
    fn sgsr_upscale_stays_in_its_eye_and_treats_srgb_textures_alike() {
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
        let size = (256, 96);
        let unorm = vk::Format::R8G8B8A8_UNORM;

        // Flat eyes of different brightness: a read across the boundary would
        // show up as a seam, with the bounds either way up.
        let halves = |x, _| if x < 128 { 100 } else { 230 };
        let _flat = register_gray(&gpu, &mut session, 1, size, unorm, halves);
        for (frame, bounds) in [(1, [0.0, 0.0, 0.5, 1.0]), (2, [0.0, 1.0, 0.5, 0.0])] {
            let (luma, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Sgsr, frame);
            let (min, max) = (luma.iter().min().unwrap(), luma.iter().max().unwrap());
            assert!(max - min <= 1, "bounds {bounds:?}: luma {min}..{max}");
        }
        assert_eq!(
            session.sampling_stats().cas_applied_frames,
            0,
            "SGSR must not count toward CAS telemetry"
        );
        assert_eq!(session.sampling_stats().last_sharpness_mille, 0);

        // Dark diagonal stripes, where sRGB and linear values differ the most.
        let stripes = |x: u32, y: u32| {
            if ((x + 2 * y) / 7).is_multiple_of(2) {
                20
            } else {
                45
            }
        };
        let _plain = register_gray(&gpu, &mut session, 2, size, unorm, stripes);
        let _srgb = register_gray(
            &gpu,
            &mut session,
            3,
            size,
            vk::Format::R8G8B8A8_SRGB,
            stripes,
        );
        let bounds = [0.0, 0.0, 0.5, 1.0];
        let (bilinear, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Bilinear, 3);
        let (sgsr, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Sgsr, 4);
        let (sgsr_srgb, _) = left_eye_luma(&mut session, 3, bounds, ResampleQuality::Sgsr, 5);
        let changed = sgsr
            .iter()
            .zip(&bilinear)
            .filter(|(a, b)| a.abs_diff(**b) >= 2)
            .count();
        assert!(changed > sgsr.len() / 20, "SGSR changed {changed} pixels");
        // The sampler filters sRGB textures in linear light, so even bilinear
        // differs a little; SGSR must not add much on top of that.
        let (bilinear_srgb, _) =
            left_eye_luma(&mut session, 3, bounds, ResampleQuality::Bilinear, 6);
        let diff = |a: &[u8], b: &[u8]| {
            let d: Vec<u8> = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).collect();
            let mean = d.iter().map(|&v| f64::from(v)).sum::<f64>() / d.len() as f64;
            (*d.iter().max().unwrap(), mean)
        };
        let reference = diff(&bilinear, &bilinear_srgb);
        let measured = diff(&sgsr, &sgsr_srgb);
        println!("sRGB vs UNORM (max, mean): bilinear {reference:?}, sgsr {measured:?}");
        let report = format!("{measured:?} vs {reference:?}");
        assert!(measured.0 <= reference.0 + 2, "{report}");
        assert!(measured.1 <= reference.1 + 0.5, "{report}");

        // High-contrast 2-texel stripe at the right edge of the left eye (x=126..128)
        // adjacent to a dark right eye (x>=128): SGSR must not shift inward or bleed.
        let edge_stripe = |x: u32, _| {
            if x < 126 {
                100
            } else if x < 128 {
                220
            } else {
                20
            }
        };
        let _edge = register_gray(&gpu, &mut session, 4, size, unorm, edge_stripe);
        let (edge_bilin, _) = left_eye_luma(&mut session, 4, bounds, ResampleQuality::Bilinear, 7);
        let (edge_sgsr, _) = left_eye_luma(&mut session, 4, bounds, ResampleQuality::Sgsr, 8);
        let out_eye_w = 320_usize;
        for row in 0..360_usize {
            let col = row * out_eye_w + (out_eye_w - 1);
            assert!(
                edge_sgsr[col].abs_diff(edge_bilin[col]) <= 2,
                "boundary row {row}: sgsr={} bilinear={}",
                edge_sgsr[col],
                edge_bilin[col]
            );
        }

        // HDR linear SFLOAT texture with out-of-range values (2.5 and -0.5):
        // sgsr_gather must clamp to [0, 1] before OETF and avoid div-by-zero NaN.
        let mut hdr_pixels = Vec::with_capacity((size.0 * size.1) as usize);
        for _y in 0..size.1 {
            for x in 0..size.0 {
                let c = if x < 64 {
                    0x4100_u16 // +2.5
                } else if x < 128 {
                    0xb800_u16 // -0.5
                } else {
                    0x3400_u16 // +0.25
                };
                hdr_pixels.push([c, c, c, 0x3c00]);
            }
        }
        let hdr = ExportedDmaBufRgba::create_and_upload_rgba16f(&gpu, size.0, size.1, &hdr_pixels)
            .expect("R16G16B16A16_SFLOAT linear DMA-BUF");
        let (msg, fd) = hdr.export_dmabuf(5).unwrap();
        session.register_image(&msg, fd).unwrap();
        let (hdr_luma, _) = left_eye_luma(&mut session, 5, bounds, ResampleQuality::Sgsr, 9);
        for row in 0..360_usize {
            for x in 10..140_usize {
                let y_val = hdr_luma[row * out_eye_w + x];
                assert!(y_val >= 233, "HDR +2.5 pixel ({x},{row}) got luma {y_val}");
            }
            for x in 180..310_usize {
                let y_val = hdr_luma[row * out_eye_w + x];
                assert!(y_val <= 18, "HDR -0.5 pixel ({x},{row}) got luma {y_val}");
            }
        }
        assert_eq!(session.sampling_stats().cas_applied_frames, 0);
    }

    #[test]
    fn sharp_chroma_keeps_greys_and_restores_the_luminance_of_coloured_edges() {
        assert_eq!(chroma_mode(None), 0);
        assert_eq!(chroma_mode(Some("box")), 0);
        assert_eq!(chroma_mode(Some("Sharp")), 1);
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
        // Left eye: flat grey above, one-pixel red and grey columns below.
        let pixels: Vec<u8> = (0..360_u32)
            .flat_map(|y| (0..640_u32).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                if y >= 180 && x % 2 == 0 {
                    [230, 20, 20, 255]
                } else {
                    [60, 60, 60, 255]
                }
            })
            .collect();
        let image = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &pixels).unwrap();
        let (mut msg, fd) = image.export_dmabuf(1).unwrap();
        msg.vk_format = vk::Format::R8G8B8A8_UNORM.as_raw() as u32;
        session.register_image(&msg, fd).unwrap();
        let bounds = [0.0, 0.0, 0.5, 1.0];
        session.pipeline.chroma_mode = 0;
        let (plain, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Bilinear, 1);
        session.pipeline.chroma_mode = 1;
        let (sharp, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Bilinear, 2);
        let width = 320;
        let row = |image: &[u8], y: usize| image[y * width..(y + 1) * width].to_vec();
        for (a, b) in row(&plain, 90).iter().zip(row(&sharp, 90)) {
            assert!(a.abs_diff(b) <= 1, "grey changed: {a} -> {b}");
        }
        // Sharing one chroma value leaves the grey column too bright and the red
        // one too dark: the correction moves them in opposite directions.
        let (plain, sharp) = (row(&plain, 270), row(&sharp, 270));
        assert!(
            i16::from(sharp[100]) - i16::from(plain[100]) >= 4,
            "red column luma {} -> {}",
            plain[100],
            sharp[100]
        );
        assert!(
            i16::from(plain[101]) - i16::from(sharp[101]) >= 4,
            "grey column luma {} -> {}",
            plain[101],
            sharp[101]
        );
    }

    /// The compute shader and `snail-core` have to agree on the curve: the
    /// headset unwarps with the Rust numbers.
    #[test]
    fn foveated_output_follows_the_shared_unwarp_curve() {
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
        let unorm = vk::Format::R8G8B8A8_UNORM;
        let size = (640, 360);
        // Ramps across the left eye and down both.
        let _across = register_gray(&gpu, &mut session, 1, size, unorm, |x, _| {
            (x.min(319) * 255 / 319) as u8
        });
        let _down = register_gray(&gpu, &mut session, 2, size, unorm, |_, y| {
            (y * 255 / 359) as u8
        });
        let params = FoveationParams {
            center_left: [0.54, 0.48],
            center_right: [0.46, 0.48],
            edge_ratio: [0.42, 0.55],
        };
        let bounds = [0.0, 0.0, 0.5, 1.0];
        let quality = ResampleQuality::Bilinear;
        let (linear, _) = left_eye_luma(&mut session, 1, bounds, quality, 1);
        session.set_foveation(Some(params));
        let (across, _) = left_eye_luma(&mut session, 1, bounds, quality, 2);
        let (down, _) = left_eye_luma(&mut session, 2, bounds, quality, 3);
        session.set_foveation(None);
        let (off, _) = left_eye_luma(&mut session, 1, bounds, quality, 4);
        assert_eq!(off, linear, "no parameters must leave the image linear");

        let luma = |v: f32| 16.0 + 219.0 * v.clamp(0.0, 1.0);
        // Source position of an encoded pixel, as a value of the ramp texture.
        let ramp = |e: f32, center: f32, ratio: f32, texels: f32| {
            (unwarp_axis(e, center, ratio) * texels - 0.5) / (texels - 1.0)
        };
        for x in 2..318_usize {
            let e = (x as f32 + 0.5) / 320.0;
            let want = luma(ramp(e, 0.54, 0.42, 320.0));
            let got = f32::from(across[100 * 320 + x]);
            assert!((got - want).abs() <= 2.0, "column {x}: {got} vs {want}");
        }
        for y in 2..358_usize {
            let e = (y as f32 + 0.5) / 360.0;
            let want = luma(ramp(e, 0.48, 0.55, 360.0));
            let got = f32::from(down[y * 320 + 100]);
            assert!((got - want).abs() <= 2.0, "row {y}: {got} vs {want}");
        }
    }

    #[test]
    fn hsaa_upscale_stays_in_its_eye_and_settles_on_a_still_scene() {
        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !gpu.has_vulkan_memory_model() {
            eprintln!("SKIP: {} lacks VK_KHR_vulkan_memory_model", gpu.name());
            return;
        }
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
        // Eyes of 128×96 in one texture, shown at 320×360 each.
        let size = (256, 96);
        let unorm = vk::Format::R8G8B8A8_UNORM;
        let mut frame = 0;
        let mut next = || {
            frame += 1;
            frame
        };

        // Flat eyes of different brightness: a read across the boundary would
        // show up as a seam, with the bounds either way up.
        let halves = |x, _| if x < 128 { 100 } else { 230 };
        let _flat = register_gray(&gpu, &mut session, 1, size, unorm, halves);
        for bounds in [[0.0, 0.0, 0.5, 1.0], [0.0, 1.0, 0.5, 0.0]] {
            for _ in 0..3 {
                let (luma, _) =
                    left_eye_luma(&mut session, 1, bounds, ResampleQuality::Hsaa, next());
                let (min, max) = (luma.iter().min().unwrap(), luma.iter().max().unwrap());
                assert!(max - min <= 1, "bounds {bounds:?}: luma {min}..{max}");
            }
        }
        let stats = session.sampling_stats();
        assert_eq!(stats.last_filter_mode, SamplingStats::HSAA_MODE);
        assert_eq!(
            stats.cas_applied_frames, 6,
            "confidence-modulated gentle CAS runs on HSAA output"
        );
        assert!(
            (150..=300).contains(&stats.last_sharpness_mille),
            "unexpected auto CAS sharpness mille: {}",
            stats.last_sharpness_mille
        );

        // Slanted stripes, still: HSAA must land where the scaler does (no
        // shift, so the geometry is right) and settle frame after frame.
        let stripes = |x: u32, y: u32| {
            if ((x + 2 * y) / 5).is_multiple_of(2) {
                60
            } else {
                190
            }
        };
        let _stripes = register_gray(&gpu, &mut session, 2, size, unorm, stripes);
        let bounds = [0.0, 0.0, 0.5, 1.0];
        let (bilinear, _) =
            left_eye_luma(&mut session, 2, bounds, ResampleQuality::Bilinear, next());
        let mut frames = Vec::new();
        for _ in 0..8 {
            let (luma, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Hsaa, next());
            frames.push(luma);
        }
        let mean_diff = |a: &[u8], b: &[u8]| {
            a.iter()
                .zip(b)
                .map(|(a, b)| f64::from(a.abs_diff(*b)))
                .sum::<f64>()
                / a.len() as f64
        };
        let to_bilinear = mean_diff(frames.last().unwrap(), &bilinear);
        let first_step = mean_diff(&frames[1], &frames[0]);
        let last_step = mean_diff(&frames[7], &frames[6]);
        println!(
            "HSAA vs bilinear {to_bilinear:.2}, frame-to-frame {first_step:.3} → {last_step:.3}"
        );
        assert!(
            to_bilinear < 12.0,
            "HSAA strays from the image: {to_bilinear}"
        );
        assert!(last_step <= first_step + 0.01, "{first_step} → {last_step}");
        assert!(last_step < 0.5, "a still scene must settle: {last_step}");
        assert_eq!(
            session.sampling_stats().last_filter_mode,
            SamplingStats::HSAA_MODE
        );

        // Desktop-sized renders are not upscaled: back to Lanczos.
        let big = register_gray(&gpu, &mut session, 3, (800, 400), unorm, stripes);
        let _ = big;
        let (_, _) = left_eye_luma(&mut session, 3, bounds, ResampleQuality::Hsaa, next());
        assert_ne!(
            session.sampling_stats().last_filter_mode,
            SamplingStats::HSAA_MODE,
            "a 400×400 eye shown at 320×360 is downscaled, not HSAA's job"
        );
    }

    #[test]
    #[ignore = "GPU timing; run with --release --ignored --nocapture"]
    fn resample_gpu_time() {
        let gpu = GpuDevice::create_external().unwrap();
        let mut session = ZeroCopyVideoSession::open(
            &gpu,
            Path::new("/dev/dri/renderD128"),
            3_200,
            1_792,
            90,
            50_000_000,
        )
        .unwrap();
        // Both eyes at 70 % render scale, full of slanted edges (SGSR skips flat areas).
        let size = (2_240, 1_256);
        let pattern = |x: u32, y: u32| {
            let band = ((x + 3 * y) / 9 + (3 * x).saturating_sub(y) / 23) % 3;
            40 + 80 * band as u8
        };
        let formats = [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB];
        let _images: Vec<_> = formats
            .iter()
            .zip(1..)
            .map(|(format, id)| register_gray(&gpu, &mut session, id, size, *format, pattern))
            .collect();
        let qualities = [
            ResampleQuality::Bilinear,
            ResampleQuality::BilinearCas,
            ResampleQuality::Lanczos2Cas,
            ResampleQuality::Sgsr,
        ];
        let median = |samples: &mut Vec<u64>| {
            samples.sort_unstable();
            samples[samples.len() / 2] as f64 / 1e6
        };
        // Interleaved, so GPU clock changes hit every filter alike.
        let mut ns = vec![Vec::new(); formats.len() * qualities.len()];
        let mut frame = 0;
        for round in 0..120 {
            for (index, samples) in ns.iter_mut().enumerate() {
                frame += 1;
                let image_id = (index / qualities.len()) as u64 + 1;
                let quality = qualities[index % qualities.len()];
                let bounds = [0.0, 0.0, 0.5, 1.0];
                let (_, time) = left_eye_luma(&mut session, image_id, bounds, quality, frame);
                // The first rounds only warm the GPU up.
                if round >= 20 {
                    samples.extend(time);
                }
            }
        }
        for (index, samples) in ns.iter_mut().enumerate() {
            println!(
                "{:?} {:12} median {:.3} ms",
                formats[index / qualities.len()],
                qualities[index % qualities.len()].as_str(),
                median(samples)
            );
        }
        // HSAA keeps a history, so it runs in blocks of its own (every frame
        // after the first reads the last one), each followed by a block of
        // Lanczos for a like-for-like comparison. Both include the compositor.
        let bounds = [0.0, 0.0, 0.5, 1.0];
        for (index, format) in formats.iter().enumerate() {
            let image_id = index as u64 + 1;
            for quality in [ResampleQuality::Hsaa, ResampleQuality::Lanczos2Cas] {
                let mut samples = Vec::new();
                for round in 0..120 {
                    frame += 1;
                    let (_, time) = left_eye_luma(&mut session, image_id, bounds, quality, frame);
                    if round >= 20 {
                        samples.extend(time);
                    }
                }
                println!(
                    "{format:?} {:12} median {:.3} ms (block)",
                    quality.as_str(),
                    median(&mut samples)
                );
            }
        }
    }

    #[test]
    fn zero_copy_high_profile_cabac_gop_p_frames_decode_cleanly() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let render_node = Path::new("/dev/dri/renderD128");
        if !render_node.exists() {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
        {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 20_000_000).unwrap();
        assert!(matches!(
            session.profile_name(),
            "H264High+CABAC" | "nvenc-h264-high"
        ));

        let mut checkerboard = Vec::with_capacity(320 * 360 * 4);
        for y in 0..360_u32 {
            for x in 0..320_u32 {
                let c = if ((x / 16) + (y / 16)) % 2 == 0 {
                    [220_u8, 60, 40, 255]
                } else {
                    [30, 170, 230, 255]
                };
                checkerboard.extend_from_slice(&c);
            }
        }
        let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
        let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
        let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
        let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
        session.register_image(&reg_l, fd_l).unwrap();
        session.register_image(&reg_r, fd_r).unwrap();

        let params = CompositorRenderParams {
            has_scene_eyes: true,
            ..CompositorRenderParams::default()
        };

        let mut annexb = Vec::new();
        let mut idr_len = 0_usize;
        let mut p_lens = Vec::new();
        for seq in 1..=12_u64 {
            // Subtle UV pan on frames 2..=6 and 9..=12 to exercise P-frame motion vectors + recon ping-pong.
            let shift = (seq % 4) as f32 * 0.02;
            let sub_l = SubmitEyeMsg {
                frame_id: seq,
                eye: 0,
                image_id: 1,
                uv_bounds: [shift, 0.0, 1.0 - shift, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let sub_r = SubmitEyeMsg {
                eye: 1,
                image_id: 2,
                ..sub_l
            };
            let ts = TimestampNs::new(ClockDomain::Pc, seq * 13_888_888);
            let force_idr = seq == 8;
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new(seq),
                    ts,
                    &params,
                    true,
                    force_idr,
                )
                .unwrap();
            let has_nal = |nal: u8| {
                au.bytes
                    .windows(4)
                    .any(|w| w[..3] == [0, 0, 1] && (w[3] & 0x1f) == nal)
            };
            if seq == 1 || seq == 8 {
                assert_eq!(
                    au.dependency,
                    snail_codec::AccessUnitDependency::Independent
                );
                assert!(has_nal(5) && has_nal(7) && has_nal(8) && !has_nal(1));
                if seq == 1 {
                    idr_len = au.bytes.len();
                }
            } else {
                assert_eq!(au.dependency, snail_codec::AccessUnitDependency::Reference);
                assert!(has_nal(1) && !has_nal(5) && !has_nal(7) && !has_nal(8));
                p_lens.push(au.bytes.len());
            }
            annexb.extend_from_slice(&au.bytes);
        }
        let avg_p = p_lens.iter().sum::<usize>() / p_lens.len();
        eprintln!(
            "Arc A750 H264High+CABAC test: idr_len={}B avg_p_len={}B ratio={:.1}%",
            idr_len,
            avg_p,
            (avg_p as f64 / idr_len as f64) * 100.0
        );
        assert!(
            avg_p < idr_len,
            "expected P-frames smaller than IDR: idr={idr_len} avg_p={avg_p}"
        );

        let mut child = Command::new("ffmpeg")
            .args([
                "-v", "error", "-xerror", "-f", "h264", "-i", "pipe:0", "-f", "null", "-",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ffmpeg must run");
        child.stdin.take().unwrap().write_all(&annexb).unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() || !output.stderr.is_empty() {
            let mut trace = Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-f",
                    "h264",
                    "-i",
                    "pipe:0",
                    "-c",
                    "copy",
                    "-bsf:v",
                    "trace_headers",
                    "-f",
                    "null",
                    "-",
                ])
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            trace.stdin.take().unwrap().write_all(&annexb).unwrap();
            let trace_out = trace.wait_with_output().unwrap();
            panic!(
                "ffmpeg rejected High+CABAC GOP bitstream:\n{}\n--- TRACE HEADERS ---\n{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&trace_out.stderr)
            );
        }
    }

    #[test]
    fn zero_copy_hevc_main_gop_p_frames_decode_cleanly() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        let node = "/dev/dri/renderD128";
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_vaapi_codec(node, crate::VaapiCodec::Hevc)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::Hevc)
        {
            return;
        }
        let mut session = ZeroCopyVideoSession::open_with_codec(
            &gpu,
            node,
            crate::VaapiCodec::Hevc,
            640,
            360,
            72,
            12_000_000,
        )
        .expect("HEVC Main hardware session opens");
        assert!(matches!(
            session.profile_name(),
            "HEVCMain" | "nvenc-hevc-main"
        ));
        assert_eq!(session.codec(), crate::VaapiCodec::Hevc);

        let mut checkerboard = Vec::with_capacity(320 * 360 * 4);
        for y in 0..360 {
            for x in 0..320 {
                let bx = (x / 16) + (y / 16);
                let c = if (bx & 1) == 0 {
                    [200, 70, 50, 255]
                } else {
                    [45, 190, 210, 255]
                };
                checkerboard.extend_from_slice(&c);
            }
        }
        let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
        let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
        let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
        let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
        session.register_image(&reg_l, fd_l).unwrap();
        session.register_image(&reg_r, fd_r).unwrap();

        let params = CompositorRenderParams {
            has_scene_eyes: true,
            ..CompositorRenderParams::default()
        };

        let mut annexb = Vec::new();
        let mut idr_len = 0_usize;
        let mut p_lens = Vec::new();
        for seq in 1..=12_u64 {
            if seq == 5 {
                session.set_bitrate_bps(8_000_000).unwrap();
                assert_eq!(session.bitrate_bps(), 8_000_000);
            }
            let shift = (seq % 4) as f32 * 0.02;
            let sub_l = SubmitEyeMsg {
                frame_id: seq,
                eye: 0,
                image_id: 1,
                uv_bounds: [shift, 0.0, 1.0 - shift, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let sub_r = SubmitEyeMsg {
                eye: 1,
                image_id: 2,
                ..sub_l
            };
            let ts = TimestampNs::new(ClockDomain::Pc, seq * 13_888_888);
            let force_idr = seq == 8;
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new(seq),
                    ts,
                    &params,
                    true,
                    force_idr,
                )
                .unwrap();
            snail_codec::parse_annex_b_access_units_for_codec::<1>(
                snail_codec::VideoCodec::Hevc,
                &au.bytes,
            )
            .expect("HEVC AU must start with AUD(35) and contain VCL slice");
            let has_hevc_nal = |nal: u8| {
                au.bytes
                    .windows(4)
                    .any(|w| w[..3] == [0, 0, 1] && ((w[3] >> 1) & 0x3f) == nal)
            };
            if seq == 1 || seq == 8 {
                assert_eq!(
                    au.dependency,
                    snail_codec::AccessUnitDependency::Independent
                );
                assert!(has_hevc_nal(32) && has_hevc_nal(33) && has_hevc_nal(34));
                assert!((has_hevc_nal(19) || has_hevc_nal(20)) && !has_hevc_nal(1));
                if seq == 1 {
                    idr_len = au.bytes.len();
                }
            } else {
                assert_eq!(au.dependency, snail_codec::AccessUnitDependency::Reference);
                assert!(
                    has_hevc_nal(1)
                        && !has_hevc_nal(19)
                        && !has_hevc_nal(20)
                        && !has_hevc_nal(32)
                        && !has_hevc_nal(33)
                        && !has_hevc_nal(34)
                );
                p_lens.push(au.bytes.len());
            }
            annexb.extend_from_slice(&au.bytes);
        }
        let avg_p = p_lens.iter().sum::<usize>() / p_lens.len();
        eprintln!(
            "Arc A750 HEVCMain test: idr_len={}B avg_p_len={}B ratio={:.1}%",
            idr_len,
            avg_p,
            (avg_p as f64 / idr_len as f64) * 100.0
        );
        assert!(
            avg_p < idr_len,
            "expected HEVC P-frames smaller than IDR: idr={idr_len} avg_p={avg_p}"
        );

        let mut child = Command::new("ffmpeg")
            .args([
                "-v", "error", "-xerror", "-f", "hevc", "-i", "pipe:0", "-f", "null", "-",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("ffmpeg must run");
        child.stdin.take().unwrap().write_all(&annexb).unwrap();
        let output = child.wait_with_output().unwrap();
        if !output.status.success() || !output.stderr.is_empty() {
            let mut trace = Command::new("ffmpeg")
                .args([
                    "-hide_banner",
                    "-f",
                    "hevc",
                    "-i",
                    "pipe:0",
                    "-c",
                    "copy",
                    "-bsf:v",
                    "trace_headers",
                    "-f",
                    "null",
                    "-",
                ])
                .stdin(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            trace.stdin.take().unwrap().write_all(&annexb).unwrap();
            let trace_out = trace.wait_with_output().unwrap();
            panic!(
                "ffmpeg rejected HEVC Main GOP bitstream:\n{}\n--- TRACE HEADERS ---\n{}",
                String::from_utf8_lossy(&output.stderr),
                String::from_utf8_lossy(&trace_out.stderr)
            );
        }
    }

    #[test]
    fn zero_copy_nvenc_h264_and_hevc_read_last_luma_and_live_codec_switch() {
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264) {
            return;
        }
        let mut session = ZeroCopyVideoSession::open_nvenc(
            &gpu,
            crate::VaapiCodec::H264,
            640,
            360,
            90,
            8_000_000,
        )
        .expect("NVENC H264 session opens");
        assert_eq!(session.backend_kind(), EncodeBackendKind::Nvenc);
        assert_eq!(session.profile_name(), "nvenc-h264-high");

        let left_rgba = solid_rgba(320, 360, [210, 40, 30, 255]);
        let right_rgba = solid_rgba(320, 360, [30, 120, 210, 255]);
        let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &left_rgba).unwrap();
        let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &right_rgba).unwrap();
        let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
        let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
        session.register_image(&reg_l, fd_l).unwrap();
        session.register_image(&reg_r, fd_r).unwrap();

        let sub_l = SubmitEyeMsg {
            frame_id: 1,
            eye: 0,
            image_id: 1,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let sub_r = SubmitEyeMsg {
            eye: 1,
            image_id: 2,
            ..sub_l
        };
        let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
        let au1 = session
            .compose_and_encode(&sub_l, &sub_r, None, None, FrameId::new(1), ts)
            .unwrap();
        verify_avc_bt709_vui(&au1, Duration::from_secs(5)).unwrap();

        // Luma readback used by SSW recorder must still return exact 640x360 Y bytes.
        let mut luma = Vec::new();
        assert_eq!(session.read_last_luma(&mut luma).unwrap(), (640, 360));
        assert_eq!(luma.len(), 640 * 360);

        // Live bitrate update without tearing down the session.
        session.set_bitrate_bps(12_000_000).unwrap();
        assert_eq!(session.bitrate_bps(), 12_000_000);
        let (au2, _) = session
            .compose_and_encode_composited_gop(
                Some(&sub_l),
                Some(&sub_r),
                None,
                None,
                FrameId::new(2),
                TimestampNs::new(ClockDomain::Pc, 2_000_000),
                &CompositorRenderParams {
                    has_scene_eyes: true,
                    ..CompositorRenderParams::default()
                },
                true,
                false,
            )
            .unwrap();
        assert_eq!(au2.dependency, snail_codec::AccessUnitDependency::Reference);

        // Live codec switch H.264 -> HEVC Main preserving registered eyes.
        if crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::Hevc) {
            session
                .reconfigure_with_codec(crate::VaapiCodec::Hevc, 960, 540, 72, 10_000_000)
                .unwrap();
            assert_eq!(session.codec(), crate::VaapiCodec::Hevc);
            assert_eq!(session.profile_name(), "nvenc-hevc-main");
            assert_eq!(session.registered_images(), 2);
            let au3 = session
                .compose_and_encode(
                    &sub_l,
                    &sub_r,
                    None,
                    None,
                    FrameId::new(3),
                    TimestampNs::new(ClockDomain::Pc, 3_000_000),
                )
                .unwrap();
            snail_codec::parse_annex_b_access_units_for_codec::<1>(
                snail_codec::VideoCodec::Hevc,
                &au3.bytes,
            )
            .expect("NVENC HEVC IDR must be AUD-delimited");
        }
    }

    #[test]
    fn two_concurrent_nvenc_sessions_encode_shared_dmabuf_desktop() {
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !gpu.is_nvidia() || !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264) {
            return;
        }
        let mut main = ZeroCopyVideoSession::open_nvenc(
            &gpu,
            crate::VaapiCodec::H264,
            1280,
            720,
            90,
            20_000_000,
        )
        .expect("main NVENC session opens");

        let gpu_layer = gpu.clone();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        std::thread::spawn(move || {
            let res = ZeroCopyVideoSession::open_nvenc(
                &gpu_layer,
                crate::VaapiCodec::H264,
                640,
                360,
                45,
                30_000_000,
            );
            let _ = tx.send(res);
        });
        let mut layer = rx
            .recv()
            .expect("layer opener thread replies")
            .expect("second concurrent NVENC session opens on RTX 3060 Ti");

        let rgba = solid_rgba(640, 360, [40, 180, 240, 255]);
        let tex = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &rgba).unwrap();
        let (reg, fd_main) = tex.export_dmabuf(10).unwrap();
        let fd_layer = fd_main.try_clone().unwrap();
        main.register_image(&reg, fd_main).unwrap();
        layer.register_image(&reg, fd_layer).unwrap();

        let params = CompositorRenderParams {
            desktop: Some(DesktopCompose {
                image_id: 10,
                source_uv: [0.0, 0.0, 1.0, 1.0],
                cursor: None,
            }),
            ..CompositorRenderParams::default()
        };
        let (au, _) = layer
            .compose_and_encode_composited_gop(
                None,
                None,
                None,
                None,
                FrameId::new(1),
                TimestampNs::new(ClockDomain::Pc, 3_000_000),
                &params,
                true,
                true,
            )
            .expect("layer NVENC session encodes shared DMA-BUF IDR");
        assert_eq!(
            au.dependency,
            snail_codec::AccessUnitDependency::Independent
        );
        verify_avc_bt709_vui(&au, Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn nv12_padding_copies_replicate_bottom_and_right_edges_without_overlap() {
        // Exact multiple of 16 needs zero padding copies.
        assert!(nv12_plane_padding_copies(1920, 1088, 1920, 1088).is_empty());

        // 1920x1080 -> 1920x1088 Y plane: 8 bottom rows replicated from row 1079.
        let y_1080 = nv12_plane_padding_copies(1920, 1080, 1920, 1088);
        assert_eq!(y_1080.len(), 8);
        for (i, copy) in y_1080.iter().enumerate() {
            assert_eq!(
                copy.src_offset,
                vk::Offset3D {
                    x: 0,
                    y: 1079,
                    z: 0
                }
            );
            assert_eq!(
                copy.dst_offset,
                vk::Offset3D {
                    x: 0,
                    y: 1080 + i as i32,
                    z: 0,
                }
            );
            assert_eq!(
                copy.extent,
                vk::Extent3D {
                    width: 1920,
                    height: 1,
                    depth: 1,
                }
            );
        }

        // 960x540 -> 960x544 UV plane: 4 bottom rows replicated from row 539.
        let uv_1080 = nv12_plane_padding_copies(960, 540, 960, 544);
        assert_eq!(uv_1080.len(), 4);
        assert_eq!(uv_1080[0].src_offset.y, 539);
        assert_eq!(uv_1080[3].dst_offset.y, 543);

        // Both width and height padding (e.g. 100x50 -> 102x52): 2 rows + 2 cols + 4 corner px.
        let both = nv12_plane_padding_copies(100, 50, 102, 52);
        assert_eq!(both.len(), 2 + 2 + 4);
        for copy in &both {
            assert!(copy.src_offset.x < 100 && copy.src_offset.y < 50);
            assert!(copy.dst_offset.x >= 100 || copy.dst_offset.y >= 50);
        }
    }

    #[test]
    fn zero_copy_hevc_1080p_30mbps_cbr_greyscale_has_no_chroma_drift() {
        let node = std::path::Path::new("/dev/dri/renderD128");
        if !node.exists() || !crate::supports_vaapi_codec(node, crate::VaapiCodec::Hevc) {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        let Ok(mut session) = ZeroCopyVideoSession::open_with_codec(
            &gpu,
            node,
            crate::VaapiCodec::Hevc,
            1920,
            1080,
            90,
            30_000_000,
        ) else {
            return;
        };
        let eye_w = 960u32;
        let h = 1080u32;
        let w = eye_w * 2;
        let mut grey = vec![0u8; (eye_w * h * 4) as usize];
        let mut seed = 0x1234_5678u32;
        for px in grey.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let v = 32u8.wrapping_add(((seed >> 24) & 63) as u8);
            px[0] = v;
            px[1] = v;
            px[2] = v;
            px[3] = 255;
        }
        let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, eye_w, h, &grey).unwrap();
        let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, eye_w, h, &grey).unwrap();
        let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
        let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
        session.register_image(&reg_l, fd_l).unwrap();
        session.register_image(&reg_r, fd_r).unwrap();
        let sub_l = SubmitEyeMsg {
            frame_id: 1,
            eye: 0,
            image_id: 1,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let sub_r = SubmitEyeMsg {
            eye: 1,
            image_id: 2,
            ..sub_l
        };
        let params = CompositorRenderParams {
            has_scene_eyes: true,
            ..CompositorRenderParams::default()
        };
        let mut bitstream = Vec::new();
        for f in 0u64..15 {
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new(f + 1),
                    TimestampNs::new(ClockDomain::Pc, (f + 1) * 11_111_111),
                    &params,
                    true,
                    f == 0,
                )
                .unwrap();
            bitstream.extend_from_slice(&au.bytes);
        }
        let h265_path =
            std::env::temp_dir().join(format!("snailxr_hevc_pad_test_{}.h265", std::process::id()));
        let yuv_path =
            std::env::temp_dir().join(format!("snailxr_hevc_pad_test_{}.yuv", std::process::id()));
        std::fs::write(&h265_path, &bitstream).unwrap();
        let decode = std::process::Command::new("ffmpeg")
            .args([
                "-y",
                "-v",
                "error",
                "-f",
                "hevc",
                "-i",
                h265_path.to_str().unwrap(),
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p",
                yuv_path.to_str().unwrap(),
            ])
            .output();
        let _ = std::fs::remove_file(&h265_path);
        let Ok(decode) = decode else {
            let _ = std::fs::remove_file(&yuv_path);
            return;
        };
        assert!(
            decode.status.success() && decode.stderr.is_empty(),
            "ffmpeg HEVC decode errors: {}",
            String::from_utf8_lossy(&decode.stderr)
        );
        let yuv = std::fs::read(&yuv_path).unwrap();
        let _ = std::fs::remove_file(&yuv_path);
        let y_bytes = (w * h) as usize;
        let uv_bytes = ((w / 2) * (h / 2)) as usize;
        let frame_bytes = y_bytes + 2 * uv_bytes;
        assert_eq!(yuv.len(), 15 * frame_bytes);
        for f in 0..15 {
            let base = f * frame_bytes;
            let u = &yuv[base + y_bytes..base + y_bytes + uv_bytes];
            let v = &yuv[base + y_bytes + uv_bytes..base + frame_bytes];
            let (u_min, u_max) = u
                .iter()
                .fold((255u8, 0u8), |(lo, hi), &b| (lo.min(b), hi.max(b)));
            let (v_min, v_max) = v
                .iter()
                .fold((255u8, 0u8), |(lo, hi), &b| (lo.min(b), hi.max(b)));
            assert!(
                u_min >= 126 && u_max <= 130 && v_min >= 126 && v_max <= 130,
                "frame {f} chroma drifted from neutral 128: U=[{u_min}..{u_max}] V=[{v_min}..{v_max}]"
            );
        }
    }

    /// P frames inherit the previous frame's entropy contexts, so decoding must
    /// work both across the whole GOP and starting at a forced keyframe.
    #[test]
    fn zero_copy_av1_inherited_contexts_decode_and_recover_at_a_keyframe() {
        const FRAMES: u64 = 24;
        const RECOVERY: u64 = 12;
        let node = std::path::Path::new("/dev/dri/renderD128");
        if !node.exists() || !crate::supports_vaapi_codec(node, crate::VaapiCodec::Av1) {
            return;
        }
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        let (eye_w, h) = (640_u32, 720_u32);
        let Ok(mut session) = ZeroCopyVideoSession::open_with_codec(
            &gpu,
            node,
            crate::VaapiCodec::Av1,
            eye_w * 2,
            h,
            90,
            8_000_000,
        ) else {
            return;
        };
        // Two textured pictures, so that P frames carry real residuals.
        let texture = |shift: u32| {
            let mut rgba = vec![0_u8; (eye_w * h * 4) as usize];
            for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (x, y) = (i as u32 % eye_w + shift, i as u32 / eye_w);
                let grain = (x.wrapping_mul(7_919) ^ y.wrapping_mul(104_729)) >> 3 & 31;
                *px = [
                    (x / 4 + grain) as u8,
                    (y / 4 + grain) as u8,
                    ((x + y) / 8 + grain) as u8,
                    255,
                ];
            }
            ExportedDmaBufRgba::create_and_upload(&gpu, eye_w, h, &rgba).unwrap()
        };
        let textures = [texture(0), texture(6)];
        for (image_id, tex) in (1_u64..).zip(&textures) {
            let (reg, fd) = tex.export_dmabuf(image_id).unwrap();
            session.register_image(&reg, fd).unwrap();
        }
        let params = CompositorRenderParams {
            has_scene_eyes: true,
            ..CompositorRenderParams::default()
        };
        let mut units = Vec::new();
        for f in 0..FRAMES {
            let image_id = 1 + f % 2;
            let sub_l = SubmitEyeMsg {
                frame_id: f + 1,
                eye: 0,
                image_id,
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let sub_r = SubmitEyeMsg { eye: 1, ..sub_l };
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new(f + 1),
                    TimestampNs::new(ClockDomain::Pc, (f + 1) * 11_111_111),
                    &params,
                    true,
                    f == 0 || f == RECOVERY,
                )
                .unwrap();
            units.push(au.bytes);
        }
        let p_sizes: Vec<usize> = units
            .iter()
            .enumerate()
            .filter(|(f, _)| *f != 0 && *f != RECOVERY as usize)
            .map(|(_, au)| au.len())
            .collect();
        eprintln!(
            "AV1 average P frame: {} bytes",
            p_sizes.iter().sum::<usize>() / p_sizes.len()
        );

        for (label, first) in [("whole", 0), ("recovered", RECOVERY as usize)] {
            let path = std::env::temp_dir().join(format!(
                "snailxr_av1_ref_{label}_{}.obu",
                std::process::id()
            ));
            // The stream carries no temporal delimiters; ffmpeg needs one per unit.
            let stream: Vec<u8> = units[first..]
                .iter()
                .flat_map(|au| [0x12_u8, 0x00].iter().chain(au.iter()).copied())
                .collect();
            std::fs::write(&path, stream).unwrap();
            let decode = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-f", "obu", "-i"])
                .arg(&path)
                .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
                .output();
            let _ = std::fs::remove_file(&path);
            let Ok(decode) = decode else {
                return;
            };
            assert!(
                decode.status.success() && decode.stderr.is_empty(),
                "ffmpeg rejected the {label} AV1 stream: {}",
                String::from_utf8_lossy(&decode.stderr)
            );
            let frame_bytes = (eye_w * 2 * h * 3 / 2) as usize;
            assert_eq!(
                decode.stdout.len(),
                (FRAMES as usize - first) * frame_bytes,
                "{label} stream lost frames"
            );
        }
    }

    #[test]
    fn zero_copy_failed_reconfigure_keeps_session_usable() {
        let render_node = "/dev/dri/renderD128";
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !supports_zero_copy_codec(render_node, crate::VaapiCodec::H264) {
            return;
        }
        let mut session =
            ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 8_000_000).unwrap();
        if gpu.is_nvidia() && crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264) {
            assert_eq!(session.backend_kind(), EncodeBackendKind::Nvenc);
        }

        // Invalid 0x0, unaligned, and out-of-range dimensions must return Err without poisoning the session.
        assert!(session.reconfigure(0, 0, 72, 8_000_000).is_err());
        assert!(session.reconfigure(66, 64, 72, 8_000_000).is_err());
        assert!(session.reconfigure(65_534, 65_534, 72, 8_000_000).is_err());
        // 4-aligned huge extent exercises driver surface rejection & rollback on VA-API/NVENC.
        assert!(session.reconfigure(16_384, 16_384, 72, 8_000_000).is_err());
        assert_eq!(session.stream_extent(), (640, 360));

        let (au, _) = session
            .compose_and_encode_composited_timed(
                None,
                None,
                None,
                None,
                FrameId::new(1),
                TimestampNs::new(ClockDomain::Pc, 1_000_000),
                &CompositorRenderParams {
                    has_scene_eyes: false,
                    ..CompositorRenderParams::default()
                },
            )
            .expect("session must remain usable after failed reconfigure");
        assert!(!au.bytes.is_empty());
    }

    #[test]
    fn only_a_unorm_texture_declared_linear_changes_its_transfer_curve() {
        for format in [
            vk::Format::R8G8B8A8_UNORM,
            vk::Format::B8G8R8A8_UNORM,
            vk::Format::A2B10G10R10_UNORM_PACK32,
            vk::Format::R8G8B8A8_SRGB,
            vk::Format::R16G16B16A16_SFLOAT,
        ] {
            let from_format = is_linear_format(format);
            assert_eq!(needs_oetf(format, ColorSpace::Auto), from_format);
            assert_eq!(needs_oetf(format, ColorSpace::Gamma), from_format);
            assert!(needs_oetf(format, ColorSpace::Linear));
        }
    }

    #[test]
    fn eye_readback_roundtrips_srgb_crop_and_vflip() {
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        let mut pipeline = DynamicSbsNv12Pipeline::new(&gpu).unwrap();
        let w = 16_u32;
        let h = 16_u32;
        let mut left_px = vec![0_u8; (w * h * 4) as usize];
        let mut right_px = vec![0_u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                // Distinct left/right colors and top (y < 8) vs bottom (y >= 8) bands.
                left_px[idx..idx + 4].copy_from_slice(if y < 8 {
                    &[220, 40, 20, 255]
                } else {
                    &[30, 210, 40, 255]
                });
                right_px[idx..idx + 4].copy_from_slice(if y < 8 {
                    &[20, 60, 230, 255]
                } else {
                    &[200, 190, 30, 255]
                });
            }
        }
        let l_img = ExportedDmaBufRgba::create_and_upload_srgb(&gpu, w, h, &left_px).unwrap();
        let r_img = ExportedDmaBufRgba::create_and_upload_srgb(&gpu, w, h, &right_px).unwrap();
        let (l_reg, l_fd) = l_img.export_dmabuf(1).unwrap();
        let (r_reg, r_fd) = r_img.export_dmabuf(2).unwrap();
        pipeline.register_image(&l_reg, l_fd).unwrap();
        pipeline.register_image(&r_reg, r_fd).unwrap();

        // Dispatch a dummy composited encode? No: transition eye textures to GENERAL/SHADER_READ_ONLY
        // is already done by `ExportedDmaBufRgba::create_and_upload_srgb`.
        // Crop to central 8x8 and V-flip (`v0 = 0.75, v1 = 0.25`) so row 0 reads y > 8 (green/yellow).
        let mk_submit = |eye: u8, image_id: u64| SubmitEyeMsg {
            frame_id: 1,
            eye,
            image_id,
            uv_bounds: [0.25, 0.75, 0.75, 0.25],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let l_sub = mk_submit(0, 1);
        let r_sub = mk_submit(1, 2);
        let mut sbs = Vec::new();
        let (ew, eh) = pipeline
            .read_submitted_eyes_rgb(&l_sub, &r_sub, &mut sbs)
            .unwrap();
        assert_eq!((ew, eh), (8, 8));
        assert_eq!(sbs.len(), 2 * 8 * 8 * 3);

        // Top row (y = 0) sampled near v = 0.75 (bottom half of source -> green left, yellow right).
        let row0_left = &sbs[0..3];
        let row0_right = &sbs[8 * 3..8 * 3 + 3];
        assert!(
            (i16::from(row0_left[0]) - 30).abs() <= 2
                && (i16::from(row0_left[1]) - 210).abs() <= 2
                && (i16::from(row0_left[2]) - 40).abs() <= 2,
            "unexpected V-flipped left top row: {row0_left:?}"
        );
        assert!(
            (i16::from(row0_right[0]) - 200).abs() <= 2
                && (i16::from(row0_right[1]) - 190).abs() <= 2
                && (i16::from(row0_right[2]) - 30).abs() <= 2,
            "unexpected V-flipped right top row: {row0_right:?}"
        );

        // Bottom row (y = 7) sampled near v = 0.25 (top half of source -> red left, blue right).
        let row7_off = 7 * 2 * 8 * 3;
        let row7_left = &sbs[row7_off..row7_off + 3];
        let row7_right = &sbs[row7_off + 8 * 3..row7_off + 8 * 3 + 3];
        assert!(
            (i16::from(row7_left[0]) - 220).abs() <= 2
                && (i16::from(row7_left[1]) - 40).abs() <= 2
                && (i16::from(row7_left[2]) - 20).abs() <= 2,
            "unexpected V-flipped left bottom row: {row7_left:?}"
        );
        assert!(
            (i16::from(row7_right[0]) - 20).abs() <= 2
                && (i16::from(row7_right[1]) - 60).abs() <= 2
                && (i16::from(row7_right[2]) - 230).abs() <= 2,
            "unexpected V-flipped right bottom row: {row7_right:?}"
        );
    }
}
