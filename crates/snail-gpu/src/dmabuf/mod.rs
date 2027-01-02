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

mod fine_chroma;
use fine_chroma::FineChroma;
mod padding;
use padding::nv12_plane_padding_copies;
pub use padding::{
    configured_encoder_preference, parse_encoder_preference, CompositedEncodeTimings,
    EncodeBackendKind, EncoderPreference, ExternalDmaBufPlaneDesc,
};

const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = u64::MAX;
const DYNAMIC_SBS_NV12_SPV: &[u8] = include_bytes!("../../assets/dynamic_sbs_nv12.spv");
/// `dynamic_sbs_nv12.comp` with `FINE_CHROMA`: feeds [`FineChroma`].
const DYNAMIC_SBS_FINE_SPV: &[u8] = include_bytes!("../../assets/dynamic_sbs_fine.spv");
/// Runs before the compositor on foveated frames; same descriptor set.
const SHRINK_EYES_SPV: &[u8] = include_bytes!("../../assets/shrink_eyes.spv");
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
        Self::create_and_upload_raw(
            gpu,
            width,
            height,
            vk::Format::R8G8B8A8_UNORM,
            4,
            rgba,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )
    }

    /// Creates an exportable DMA-BUF `R8G8B8A8_SRGB` image (`DRM_FORMAT_MOD_LINEAR`),
    /// uploads `rgba` pixels synchronously, and prepares it for `FrameIpc` submission.
    pub fn create_and_upload_srgb(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> Result<Self, GpuError> {
        Self::create_and_upload_raw(
            gpu,
            width,
            height,
            vk::Format::R8G8B8A8_SRGB,
            4,
            rgba,
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )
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
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
        )
    }

    fn create_and_upload_raw(
        gpu: &GpuDevice,
        width: u32,
        height: u32,
        vk_format: vk::Format,
        bytes_per_pixel: usize,
        pixels: &[u8],
        final_layout: vk::ImageLayout,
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
            // Vulkan requires UNDEFINED when VkExternalMemoryImageCreateInfo.handleTypes != 0
            // (VUID-VkImageCreateInfo-pNext-01443).
            .initial_layout(vk::ImageLayout::UNDEFINED)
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
        // Transition UNDEFINED -> GENERAL before host linear writes so the GPU
        // never discards host-written texels on a subsequent layout transition.
        out.transition_layout(
            vk::ImageLayout::UNDEFINED,
            vk::ImageLayout::GENERAL,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::HOST,
            vk::AccessFlags::empty(),
            vk::AccessFlags::HOST_WRITE,
        )?;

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

        if final_layout != vk::ImageLayout::GENERAL {
            out.transition_layout(
                vk::ImageLayout::GENERAL,
                final_layout,
                vk::PipelineStageFlags::HOST,
                vk::PipelineStageFlags::COMPUTE_SHADER,
                vk::AccessFlags::HOST_WRITE,
                vk::AccessFlags::SHADER_READ,
            )?;
        }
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
        let img = Self::create_and_upload_raw(
            gpu,
            width,
            height,
            vk_format,
            4,
            &blank,
            vk::ImageLayout::GENERAL,
        )?;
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

    fn transition_layout(
        &self,
        old_layout: vk::ImageLayout,
        new_layout: vk::ImageLayout,
        src_stage: vk::PipelineStageFlags,
        dst_stage: vk::PipelineStageFlags,
        src_access: vk::AccessFlags,
        dst_access: vk::AccessFlags,
    ) -> Result<(), GpuError> {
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
                    .old_layout(old_layout)
                    .new_layout(new_layout)
                    .src_access_mask(src_access)
                    .dst_access_mask(dst_access)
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
                    src_stage,
                    dst_stage,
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
        let aligned_width = va.aligned_width.max(va.width);
        let aligned_height = va.aligned_height.max(va.height);
        let (y_vk_format, uv_vk_format) = match va.pixel_format {
            PixelFormat::Nv12 => (vk::Format::R8_UNORM, vk::Format::R8G8_UNORM),
            PixelFormat::P010 => (vk::Format::R16_UNORM, vk::Format::R16G16_UNORM),
        };
        let check_plane_mod = |format: vk::Format, modifier: u64| -> Result<(), GpuError> {
            if modifier == DRM_FORMAT_MOD_INVALID {
                return Ok(());
            }
            match gpu.storage_modifier_planes(format, modifier) {
                Some(1) => Ok(()),
                Some(_) => Err(GpuError::Invalid(
                    "VA-API DRM format modifier requires multi-plane Vulkan storage import",
                )),
                None => Err(GpuError::Invalid(
                    "VA-API DRM format modifier does not support Vulkan STORAGE_IMAGE",
                )),
            }
        };
        check_plane_mod(y_vk_format, va.drm_modifier)?;
        check_plane_mod(uv_vk_format, va.uv_drm_modifier)?;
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
            drm_modifier: va.uv_drm_modifier,
            plane_count: 1,
            offsets: [u64::from(va.uv_offset), 0, 0, 0],
            strides: [u64::from(va.uv_pitch), 0, 0, 0],
            mem_size: u64::from(va.uv_object_size),
        };
        let usage = vk::ImageUsageFlags::STORAGE
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        let mut y_plane = import_dmabuf_image(gpu, &y_desc, usage, va.dmabuf_fd)?;
        let mut uv_plane = import_dmabuf_image(gpu, &uv_desc, usage, va.uv_dmabuf_fd)?;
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
    let usage = vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::TRANSFER_SRC;
    create_device_local_image(gpu, width, height, vk_format, usage)
}

fn create_device_local_image(
    gpu: &GpuDevice,
    width: u32,
    height: u32,
    vk_format: vk::Format,
    usage: vk::ImageUsageFlags,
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
        .usage(usage)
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

/// The 2x2 mean of sRGB values.
const CHROMA_MEAN: u32 = 0;
/// Averaged in linear light, with the luma corrected to match.
const CHROMA_SHARP: u32 = 1;
/// Sharpened for the headset's interpolation in a second pass, [`FineChroma`].
const CHROMA_FINE: u32 = 2;

/// `SNAILXR_CHROMA=sharp|fine` picks how colour is reduced to 4:2:0; anything
/// else keeps the plain mean. Off by default until compared in the headset.
fn chroma_mode(value: Option<&str>) -> u32 {
    match value
        .map(|value| value.trim().to_ascii_lowercase())
        .as_deref()
    {
        Some("sharp") => CHROMA_SHARP,
        Some("fine") => CHROMA_FINE,
        _ => CHROMA_MEAN,
    }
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
    /// [`CHROMA_MEAN`] or [`CHROMA_SHARP`]; the fine pipeline ignores it.
    chroma_mode: u32,
    /// 1 if `sharpness` was not asked for with the slider: it then leaves
    /// colours alone and makes no halos (`cas_automatic` in `cas.glsl`).
    automatic_sharpness: u32,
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
    pipeline_fine: vk::Pipeline,
    pipeline_shrink: vk::Pipeline,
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
    /// `CHROMA_*`, from `SNAILXR_CHROMA` at start.
    chroma_mode: u32,
    /// Second pass of [`CHROMA_FINE`], created by the first frame that uses it.
    fine_chroma: Option<FineChroma>,
    /// Both eyes at a quarter each way while frames are foveated, what the
    /// blurred edges are read from.
    shrunk_eyes: Option<ImportedDmaBufImage>,
    /// The game's loading sky lacks some texture; logged when it changes.
    sky_incomplete: bool,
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
        self.fine_chroma = None;
        self.shrunk_eyes = None;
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
            self.gpu.0.device.destroy_pipeline(self.pipeline_fine, None);
            self.gpu
                .0
                .device
                .destroy_pipeline(self.pipeline_shrink, None);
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
        if !gpu.has_storage_image_extended_formats()
            || !gpu.supports_storage_image_format(vk::Format::R8_UNORM)
            || !gpu.supports_storage_image_format(vk::Format::R8G8_UNORM)
        {
            return Err(GpuError::Invalid(
                "compositor: GPU lacks R8_UNORM/R8G8_UNORM storage image support",
            ));
        }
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
            vk::DescriptorSetLayoutBinding::default()
                .binding(6)
                .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                .descriptor_count(1)
                .stage_flags(vk::ShaderStageFlags::COMPUTE),
            vk::DescriptorSetLayoutBinding::default()
                .binding(7)
                .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(1)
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
                .descriptor_count(13),
            vk::DescriptorPoolSize::default()
                .ty(vk::DescriptorType::STORAGE_IMAGE)
                .descriptor_count(3),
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
        let pipeline_p010 = if gpu.supports_storage_image_format(vk::Format::R16_UNORM)
            && gpu.supports_storage_image_format(vk::Format::R16G16_UNORM)
        {
            compile_spv(DYNAMIC_SBS_P010_SPV)?
        } else {
            vk::Pipeline::null()
        };
        let pipeline_fine = compile_spv(DYNAMIC_SBS_FINE_SPV)?;
        let pipeline_shrink = compile_spv(SHRINK_EYES_SPV)?;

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
            pipeline_fine,
            pipeline_shrink,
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
            fine_chroma: None,
            shrunk_eyes: None,
            sky_incomplete: false,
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

    /// Turns the fine chroma pass on, or goes back to the plain 2x2 mean.
    pub fn set_fine_chroma(&mut self, on: bool) {
        self.chroma_mode = if on { CHROMA_FINE } else { CHROMA_MEAN };
        if !on {
            self.drop_fine_chroma();
        }
    }

    fn drop_fine_chroma(&mut self) {
        if self.fine_chroma.is_some() {
            // Every submission is waited for; idle the queue anyway.
            let _ = self.gpu.quiesce_lifecycle();
            self.fine_chroma = None;
        }
    }

    /// Has the second pass ready for this stream if the mode asks for it. A
    /// device that cannot run it goes back to the plain mean.
    fn prepare_fine_chroma(&mut self, extent: (u32, u32), p010: bool) {
        if self.chroma_mode != CHROMA_FINE
            || self
                .fine_chroma
                .as_ref()
                .is_some_and(|fine| fine.fits(extent, p010))
        {
            return;
        }
        self.drop_fine_chroma();
        match FineChroma::new(&self.gpu, extent, p010) {
            Ok(fine) => self.fine_chroma = Some(fine),
            Err(error) => {
                eprintln!("fine chroma unavailable: {error}");
                self.chroma_mode = CHROMA_MEAN;
            }
        }
    }

    /// Has the image for the shrunk eyes ready, or none if `eye` is `None` or it
    /// cannot be made: the blur then reads the full eyes, as wide but rougher.
    fn prepare_shrunk_eyes(&mut self, eye: Option<[u32; 2]>) {
        let size = eye.map(|[w, h]| (w.div_ceil(4).max(1) * 2, h.div_ceil(4).max(1)));
        if self.shrunk_eyes.as_ref().map(|i| (i.width, i.height)) == size {
            return;
        }
        if self.shrunk_eyes.is_some() {
            // Every submission is waited for; idle the queue anyway.
            let _ = self.gpu.quiesce_lifecycle();
            self.shrunk_eyes = None;
        }
        self.shrunk_eyes = size.and_then(|(width, height)| {
            create_device_local_image(
                &self.gpu,
                width,
                height,
                vk::Format::R16G16B16A16_SFLOAT,
                vk::ImageUsageFlags::STORAGE | vk::ImageUsageFlags::SAMPLED,
            )
            .ok()
        });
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
            let complete = valid_faces == u32::from(params.skybox_count);
            if complete == self.sky_incomplete {
                self.sky_incomplete = !complete;
                if !complete {
                    eprintln!(
                        "loading sky not drawn: only {valid_faces} of {} textures arrived",
                        params.skybox_count
                    );
                }
            }
            if complete {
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
        let mut uniforms = CompositorUniforms {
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
            chroma_mode: self.chroma_mode.min(CHROMA_SHARP),
            automatic_sharpness: u32::from(self.explicit_sharpness_percent == 0),
            cursor_rect,
            cursor_enabled: cursor_slot,
            cursor_linear: u32::from(cursor_linear),
            fov_center_l: foveation.center_left,
            fov_center_r: foveation.center_right,
            fov_ratio: foveation.edge_ratio,
        };
        let is_p010 = y_plane.format == vk::Format::R16_UNORM;
        self.prepare_fine_chroma((w, h), is_p010);
        if is_p010 && self.fine_chroma.is_none() && self.pipeline_p010 == vk::Pipeline::null() {
            return Err(GpuError::Invalid(
                "compositor: GPU lacks R16_UNORM/R16G16_UNORM storage image support for P010",
            ));
        }
        let foveated = has_scene != 0 && foveation.edge_ratio.iter().any(|r| *r < 1.0);
        self.prepare_shrunk_eyes(foveated.then(|| {
            let [u0, v0, u1, v1] = bounds_left;
            let texels = |span: f32, size: u32| (span.abs() * size as f32).round() as u32;
            [
                texels(u1 - u0, left_tex_size[0]),
                texels(v1 - v0, left_tex_size[1]),
            ]
        }));
        uniforms.grid_params[1] = f32::from(u8::from(self.shrunk_eyes.is_some()));
        // Plan NQ-8a: with nothing but the 1:1 reconstruction to show, HSAA
        // writes the planes itself and the compositor pass is skipped.
        let fused = (!is_p010
            && self.fine_chroma.is_none()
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
            // SAFETY: DynamicSbsPushConstants is #[repr(C)] POD with only f32/u32 fields and
            // no padding.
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
            let fine = self.fine_chroma.as_ref();
            let [luma_view, chroma_view] =
                fine.map_or([y_plane.view, uv_plane.view], FineChroma::targets);
            if let Some(fine) = fine {
                fine.set_planes(y_plane.view, uv_plane.view);
            }
            let img_y = [vk::DescriptorImageInfo::default()
                .image_view(luma_view)
                .image_layout(vk::ImageLayout::GENERAL)];
            let img_uv = [vk::DescriptorImageInfo::default()
                .image_view(chroma_view)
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

            let shrunk = self.shrunk_eyes.as_ref();
            let shrunk_info = [shrunk.map_or(
                vk::DescriptorImageInfo::default()
                    .sampler(self.sampler)
                    .image_view(self.fallback_view)
                    .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
                |image| {
                    vk::DescriptorImageInfo::default()
                        .sampler(self.sampler)
                        .image_view(image.view)
                        .image_layout(vk::ImageLayout::GENERAL)
                },
            )];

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
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(6)
                    .descriptor_type(vk::DescriptorType::COMBINED_IMAGE_SAMPLER)
                    .image_info(&shrunk_info),
                vk::WriteDescriptorSet::default()
                    .dst_set(self.descriptor_set)
                    .dst_binding(7)
                    .descriptor_type(vk::DescriptorType::STORAGE_IMAGE)
                    .image_info(&shrunk_info),
            ];
            // Only the pass that fills the shrunk eyes uses the storage image.
            let writes = &writes[..if shrunk.is_some() { 8 } else { 7 }];
            // SAFETY: all referenced views are live and queue is serialized by queue_lock.
            unsafe {
                dev.update_descriptor_sets(writes, &[]);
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
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .subresource_range(sub),
                    vk::ImageMemoryBarrier::default()
                        .image(uv_plane.image)
                        .old_layout(vk::ImageLayout::UNDEFINED)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .src_access_mask(vk::AccessFlags::empty())
                        .dst_access_mask(vk::AccessFlags::SHADER_WRITE)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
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
                    if let Some(fine) = fine {
                        fine.begin(self.cmd);
                    }
                    let active_pipeline = if fine.is_some() {
                        self.pipeline_fine
                    } else if is_p010 {
                        self.pipeline_p010
                    } else {
                        self.pipeline
                    };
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
                    if let Some(shrunk) = shrunk {
                        let barrier = |from, stage, src, dst| {
                            dev.cmd_pipeline_barrier(
                                self.cmd,
                                stage,
                                vk::PipelineStageFlags::COMPUTE_SHADER,
                                vk::DependencyFlags::empty(),
                                &[],
                                &[],
                                &[vk::ImageMemoryBarrier::default()
                                    .image(shrunk.image)
                                    .old_layout(from)
                                    .new_layout(vk::ImageLayout::GENERAL)
                                    .src_access_mask(src)
                                    .dst_access_mask(dst)
                                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                                    .subresource_range(sub)],
                            );
                        };
                        barrier(
                            vk::ImageLayout::UNDEFINED,
                            vk::PipelineStageFlags::TOP_OF_PIPE,
                            vk::AccessFlags::empty(),
                            vk::AccessFlags::SHADER_WRITE,
                        );
                        dev.cmd_bind_pipeline(
                            self.cmd,
                            vk::PipelineBindPoint::COMPUTE,
                            self.pipeline_shrink,
                        );
                        dev.cmd_dispatch(
                            self.cmd,
                            shrunk.width.div_ceil(8),
                            shrunk.height.div_ceil(8),
                            1,
                        );
                        barrier(
                            vk::ImageLayout::GENERAL,
                            vk::PipelineStageFlags::COMPUTE_SHADER,
                            vk::AccessFlags::SHADER_WRITE,
                            vk::AccessFlags::SHADER_READ,
                        );
                    }
                    dev.cmd_bind_pipeline(
                        self.cmd,
                        vk::PipelineBindPoint::COMPUTE,
                        active_pipeline,
                    );
                    let gx = (w / 2).div_ceil(8);
                    let gy = (h / 2).div_ceil(8);
                    dev.cmd_dispatch(self.cmd, gx, gy, 1);
                    if let Some(fine) = fine {
                        fine.record(self.cmd);
                    }
                }

                if let Some((copy_buf, pitch)) = nvenc_copy {
                    let pre_copy = [
                        vk::ImageMemoryBarrier::default()
                            .image(y_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .subresource_range(sub),
                        vk::ImageMemoryBarrier::default()
                            .image(uv_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(vk::AccessFlags::SHADER_WRITE)
                            .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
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
                    let post_buf = [vk::BufferMemoryBarrier::default()
                        .buffer(copy_buf)
                        .offset(0)
                        .size(vk::WHOLE_SIZE)
                        .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                        .dst_access_mask(vk::AccessFlags::empty())
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)];
                    dev.cmd_pipeline_barrier(
                        self.cmd,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        vk::DependencyFlags::empty(),
                        &[],
                        &post_buf,
                        &[],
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
                                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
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
                                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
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
                            .dst_access_mask(vk::AccessFlags::empty())
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .subresource_range(sub),
                        vk::ImageMemoryBarrier::default()
                            .image(uv_plane.image)
                            .old_layout(vk::ImageLayout::GENERAL)
                            .new_layout(vk::ImageLayout::GENERAL)
                            .src_access_mask(post_src_access)
                            .dst_access_mask(vk::AccessFlags::empty())
                            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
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
    /// See [`ZeroCopyVideoSession::set_rc_bitrate_bps`].
    rc_bitrate_bps: u32,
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
            rc_bitrate_bps: encoder.bitrate_bps(),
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
            rc_bitrate_bps: encoder.bitrate_bps(),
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
            rc_bitrate_bps: encoder.bitrate_bps(),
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
            self.meta.rc_bitrate_bps = bitrate_bps;
        }
        res
    }

    /// Whether [`Self::set_rc_bitrate_bps`] works on this backend (VA-API only).
    pub fn supports_rc_bitrate(&self) -> bool {
        matches!(self.backend, Some(VideoEncodeBackend::Vaapi { .. }))
    }

    /// Rate the encoder's rate control works to. Every reconfigure and bitrate
    /// change sets it back to [`Self::bitrate_bps`].
    pub fn rc_bitrate_bps(&self) -> u32 {
        self.meta.rc_bitrate_bps
    }

    /// Gives each frame `rc_bitrate_bps / fps_num` instead of its share of the
    /// nominal bitrate, which stays as it is. VA-API only.
    pub fn set_rc_bitrate_bps(&mut self, rc_bitrate_bps: u32) -> Result<(), String> {
        let Some(VideoEncodeBackend::Vaapi { encoder, .. }) = self.backend.as_mut() else {
            return Err("this encoder has no separate rate control bitrate".into());
        };
        encoder.set_rc_bitrate_bps(rc_bitrate_bps)?;
        self.meta.rc_bitrate_bps = rc_bitrate_bps;
        Ok(())
    }

    /// See [`crate::VaapiDmaBufEncoder::set_narrow`]. VA-API only.
    pub fn set_narrow(&mut self, narrow: bool) {
        if let Some(VideoEncodeBackend::Vaapi { encoder, .. }) = self.backend.as_mut() {
            encoder.set_narrow(narrow);
        }
    }

    /// See [`crate::VaapiDmaBufEncoder::recover_from`]. VA-API only.
    pub fn recover_from(&mut self, last_good: FrameId) -> bool {
        match self.backend.as_mut() {
            Some(VideoEncodeBackend::Vaapi { encoder, .. }) => encoder.recover_from(last_good),
            _ => false,
        }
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

    /// Turns fine colour (VQ-2) on or off: chroma prepared for the headset's
    /// interpolation and, with VA-API, quantised finer than luma. Takes effect
    /// on the next frame, which is a keyframe with VA-API.
    pub fn set_fine_chroma(&mut self, on: bool) {
        self.pipeline.set_fine_chroma(on);
        if let Some(VideoEncodeBackend::Vaapi { encoder, .. }) = self.backend.as_mut() {
            encoder.set_chroma_qp_boost(if on { crate::FINE_CHROMA_QP_BOOST } else { 0 });
        }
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
                    rc_bitrate_bps: encoder.bitrate_bps(),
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
                    rc_bitrate_bps: encoder.bitrate_bps(),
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
                            rc_bitrate_bps: encoder.bitrate_bps(),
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
                            rc_bitrate_bps: encoder.bitrate_bps(),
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
                            rc_bitrate_bps: encoder.bitrate_bps(),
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
mod tests;
