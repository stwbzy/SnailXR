//! Vulkan graphics enablement (`XR_KHR_vulkan_enable` + `XR_KHR_vulkan_enable2`),
//! swapchain allocation (direct DMA-BUF zero-copy, multiview/MSAA copy pool,
//! borrowed lab GPU fallback, and virtual `memfd` headless test swapchains).

use std::ffi::{c_char, CStr, CString};
use std::os::fd::{FromRawFd, OwnedFd};

use ash::vk;
use snail_local_ipc::{RegisterImageMsg, UnregisterImageMsg};

use super::*;

const DRM_FORMAT_MOD_LINEAR: u64 = 0;
const DRM_FORMAT_MOD_INVALID: u64 = u64::MAX;
const MAX_COPY_EXPORT_SLOTS: usize = 8;

/// Required Vulkan instance extensions advertised via `XR_KHR_vulkan_enable` / `enable2`.
pub(crate) const REQUIRED_INSTANCE_EXTENSIONS: &str =
    "VK_KHR_get_physical_device_properties2 VK_KHR_external_memory_capabilities VK_KHR_external_semaphore_capabilities";

/// Required Vulkan device extensions on native Linux (zero-copy DMA-BUF + DRM modifiers + sync_fd).
/// `VK_EXT_image_drm_format_modifier` requires `VK_KHR_image_format_list` on Vulkan 1.1.
pub(crate) const REQUIRED_DEVICE_EXTENSIONS_NATIVE: &str =
    "VK_KHR_external_memory_fd VK_EXT_external_memory_dma_buf VK_KHR_image_format_list VK_EXT_image_drm_format_modifier VK_KHR_external_semaphore_fd";

/// Proton/Wine-safe device extensions (`winevulkan.dll` rejects Linux-only DMA-BUF/DRM names).
pub(crate) const REQUIRED_DEVICE_EXTENSIONS_PROTON: &str =
    "VK_KHR_external_memory_fd VK_KHR_external_semaphore_fd";

pub(crate) const SUPPORTED_SWAPCHAIN_FORMATS: [i64; 8] = [
    vk::Format::R8G8B8A8_SRGB.as_raw() as i64,
    vk::Format::B8G8R8A8_SRGB.as_raw() as i64,
    vk::Format::R8G8B8A8_UNORM.as_raw() as i64,
    vk::Format::B8G8R8A8_UNORM.as_raw() as i64,
    vk::Format::R16G16B16A16_SFLOAT.as_raw() as i64,
    vk::Format::D32_SFLOAT.as_raw() as i64,
    vk::Format::D24_UNORM_S8_UINT.as_raw() as i64,
    vk::Format::D32_SFLOAT_S8_UINT.as_raw() as i64,
];

fn is_proton_environment() -> bool {
    std::env::var_os("PROTON_VR_RUNTIME").is_some()
        || std::env::var_os("WINELOADERNOEXEC").is_some()
        || std::env::var_os("WINEPREFIX").is_some()
}

pub(crate) fn required_device_extensions() -> &'static str {
    if is_proton_environment() {
        REQUIRED_DEVICE_EXTENSIONS_PROTON
    } else {
        REQUIRED_DEVICE_EXTENSIONS_NATIVE
    }
}

fn is_depth_format(fmt: vk::Format) -> bool {
    matches!(
        fmt,
        vk::Format::D32_SFLOAT | vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT
    )
}

fn bytes_per_pixel(fmt: vk::Format) -> u32 {
    match fmt {
        vk::Format::R16G16B16A16_SFLOAT => 8,
        _ => 4,
    }
}

fn vk_sample_count(count: u32) -> Option<vk::SampleCountFlags> {
    match count {
        1 => Some(vk::SampleCountFlags::TYPE_1),
        2 => Some(vk::SampleCountFlags::TYPE_2),
        4 => Some(vk::SampleCountFlags::TYPE_4),
        _ => None,
    }
}

pub(crate) struct DmabufSwapchainImage {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub image_id: u64,
    pub cmd: vk::CommandBuffer,
    pub fence: vk::Fence,
    pub sync_sem: vk::Semaphore,
}

pub(crate) struct VirtualSwapchainImage {
    pub handle: u64,
    pub image_id: u64,
}

pub(crate) struct OpenGlSwapchainImage {
    pub gl_texture: u32,
    pub image_id: u64,
}

/// Supported OpenGL internal formats for `XR_KHR_opengl_enable` swapchains.
const GL_RGBA8: i64 = 0x8058;
const GL_SRGB8_ALPHA8: i64 = 0x8C43;
const GL_RGBA16F: i64 = 0x881A;
const GL_DEPTH_COMPONENT32F: i64 = 0x8CAC;
const GL_DEPTH24_STENCIL8: i64 = 0x88F0;

const SUPPORTED_OPENGL_SWAPCHAIN_FORMATS: [i64; 5] = [
    GL_SRGB8_ALPHA8,
    GL_RGBA8,
    GL_RGBA16F,
    GL_DEPTH_COMPONENT32F,
    GL_DEPTH24_STENCIL8,
];

fn is_opengl_depth_format(gl_format: i64) -> bool {
    matches!(gl_format, GL_DEPTH_COMPONENT32F | GL_DEPTH24_STENCIL8)
}

fn opengl_to_vk_format(gl_format: i64) -> vk::Format {
    match gl_format {
        GL_SRGB8_ALPHA8 => vk::Format::R8G8B8A8_SRGB,
        GL_RGBA8 => vk::Format::R8G8B8A8_UNORM,
        GL_RGBA16F => vk::Format::R16G16B16A16_SFLOAT,
        GL_DEPTH_COMPONENT32F => vk::Format::D32_SFLOAT,
        GL_DEPTH24_STENCIL8 => vk::Format::D24_UNORM_S8_UINT,
        _ => vk::Format::R8G8B8A8_SRGB,
    }
}

pub(crate) enum SwapchainBacking {
    /// Direct DMA-BUF zero-copy Vulkan swapchain (`array_size == 1, sample_count == 1`).
    DirectDmabuf { images: [DmabufSwapchainImage; 3] },
    /// Standard Vulkan swapchain (`array_size == 2` multiview, MSAA, depth, or non-DMA-BUF).
    VulkanStandard {
        images: [(vk::Image, vk::DeviceMemory); 3],
    },
    /// Borrowed `snail_gpu::GpuImage` swapchain for `CapturePool` lab fallback.
    LabGpu { images: [Arc<GpuImage>; 3] },
    /// OpenGL swapchain backing for `XR_KHR_opengl_enable` sessions.
    OpenGl { images: [OpenGlSwapchainImage; 3] },
    /// Headless software virtual swapchain backed by `memfd` for end-to-end IPC testing.
    Virtual { images: [VirtualSwapchainImage; 3] },
}

pub(crate) struct SwapchainData {
    pub handle: u64,
    pub width: u32,
    pub height: u32,
    pub array_size: u32,
    pub sample_count: u32,
    pub vk_format: vk::Format,
    pub is_depth: bool,
    pub backing: SwapchainBacking,
    pub order: ImageOrder,
}

struct CopyExportSlot {
    image_id: u64,
    width: u32,
    height: u32,
    format: vk::Format,
    last_used_tick: u64,
    owner_eye: u8,
    image: vk::Image,
    memory: vk::DeviceMemory,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    sync_sem: vk::Semaphore,
}

pub(crate) struct CopyExportOutcome {
    pub image_id: u64,
    pub register: Option<(RegisterImageMsg, OwnedFd)>,
    pub unregisters: Vec<UnregisterImageMsg>,
    pub sync_fd: Option<OwnedFd>,
}

/// Session-scoped borrowed Vulkan context for DMA-BUF swapchain allocation,
/// `SYNC_FD` handoff, and multiview/MSAA copy-resolve export to `frame.sock`.
pub(crate) struct VulkanSwapchainContext {
    _entry: ash::Entry,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    device: ash::Device,
    queue: vk::Queue,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    ext_mod: ash::ext::image_drm_format_modifier::Device,
    has_dmabuf_ext: bool,
    has_drm_mod_ext: bool,
    has_sync_fd_ext: bool,
    cmd_pool: vk::CommandPool,
    copy_slots: Vec<CopyExportSlot>,
    copy_tick: u64,
}

impl Drop for VulkanSwapchainContext {
    fn drop(&mut self) {
        for slot in self.copy_slots.drain(..) {
            // SAFETY: session teardown waits each owned fence before freeing GPU objects.
            unsafe {
                let _ = self
                    .device
                    .wait_for_fences(&[slot.fence], true, 500_000_000);
                self.device.destroy_fence(slot.fence, None);
                self.device.destroy_semaphore(slot.sync_sem, None);
                self.device.destroy_image(slot.image, None);
                self.device.free_memory(slot.memory, None);
            }
        }
        // SAFETY: `cmd_pool` was created by this context on borrowed `self.device`.
        unsafe {
            self.device.destroy_command_pool(self.cmd_pool, None);
        }
    }
}

impl VulkanSwapchainContext {
    /// # Safety
    /// Borrowed Vulkan handles must be valid and outlive this session.
    pub(crate) unsafe fn new(
        vk_instance: vk::Instance,
        physical: vk::PhysicalDevice,
        vk_device: vk::Device,
        queue_family_index: u32,
        queue_index: u32,
    ) -> Result<Self, String> {
        let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("Vulkan loader: {e}"))?;
        let instance = unsafe { ash::Instance::load(entry.static_fn(), vk_instance) };
        let device = unsafe { ash::Device::load(instance.fp_v1_0(), vk_device) };
        let queue = unsafe { device.get_device_queue(queue_family_index, queue_index) };
        let mem_props = unsafe { instance.get_physical_device_memory_properties(physical) };

        let exts = enumerate_device_extensions(&instance, physical);
        let has_dmabuf_ext = exts.iter().any(|e| e == "VK_EXT_external_memory_dma_buf")
            && unsafe {
                instance
                    .get_device_proc_addr(device.handle(), c"vkGetMemoryFdKHR".as_ptr())
                    .is_some()
            };
        let has_drm_mod_ext = exts.iter().any(|e| e == "VK_EXT_image_drm_format_modifier")
            && unsafe {
                instance
                    .get_device_proc_addr(
                        device.handle(),
                        c"vkGetImageDrmFormatModifierPropertiesEXT".as_ptr(),
                    )
                    .is_some()
            };
        let has_sync_fd_ext = exts.iter().any(|e| e == "VK_KHR_external_semaphore_fd")
            && unsafe {
                instance
                    .get_device_proc_addr(device.handle(), c"vkGetSemaphoreFdKHR".as_ptr())
                    .is_some()
            };

        let ext_mem_fd = ash::khr::external_memory_fd::Device::new(&instance, &device);
        let ext_sem_fd = ash::khr::external_semaphore_fd::Device::new(&instance, &device);
        let ext_mod = ash::ext::image_drm_format_modifier::Device::new(&instance, &device);

        let cmd_pool = unsafe {
            device.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(queue_family_index),
                None,
            )
        }
        .map_err(|e| format!("create Vulkan cmd pool: {e:?}"))?;

        Ok(Self {
            _entry: entry,
            instance,
            physical,
            device,
            queue,
            mem_props,
            ext_mem_fd,
            ext_sem_fd,
            ext_mod,
            has_dmabuf_ext,
            has_drm_mod_ext,
            has_sync_fd_ext,
            cmd_pool,
            copy_slots: Vec::with_capacity(MAX_COPY_EXPORT_SLOTS),
            copy_tick: 0,
        })
    }

    pub(crate) fn has_dmabuf_ext(&self) -> bool {
        self.has_dmabuf_ext
    }

    pub(crate) fn registered_pool_image_ids(&self) -> Vec<u64> {
        self.copy_slots.iter().map(|s| s.image_id).collect()
    }

    pub(crate) fn is_fence_busy(&self, fence: vk::Fence) -> bool {
        // SAFETY: `fence` belongs to a live swapchain image created on `self.device`.
        !unsafe { self.device.get_fence_status(fence) }.unwrap_or(true)
    }

    fn find_memory_type(&self, type_bits: u32) -> Option<u32> {
        (0..self.mem_props.memory_type_count)
            .find(|&idx| {
                type_bits & (1 << idx) != 0
                    && self.mem_props.memory_types[idx as usize]
                        .property_flags
                        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            })
            .or_else(|| {
                (0..self.mem_props.memory_type_count).find(|&idx| type_bits & (1 << idx) != 0)
            })
    }

    fn candidate_single_plane_modifiers(
        &self,
        format: vk::Format,
        wanted_features: vk::FormatFeatureFlags,
    ) -> Vec<u64> {
        if !self.has_drm_mod_ext {
            return Vec::new();
        }
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut props2 = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: first call queries `drm_format_modifier_count`.
        unsafe {
            self.instance.get_physical_device_format_properties2(
                self.physical,
                format,
                &mut props2,
            );
        }
        let count = mod_list.drm_format_modifier_count as usize;
        if count == 0 {
            return Vec::new();
        }
        let mut entries = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        let mut mod_list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut entries);
        let mut props2 = vk::FormatProperties2::default().push_next(&mut mod_list);
        // SAFETY: `entries` matches queried modifier count.
        unsafe {
            self.instance.get_physical_device_format_properties2(
                self.physical,
                format,
                &mut props2,
            );
        }
        let mut out: Vec<u64> = entries
            .into_iter()
            .filter(|m| {
                m.drm_format_modifier_plane_count == 1
                    && m.drm_format_modifier_tiling_features
                        .contains(wanted_features)
            })
            .map(|m| m.drm_format_modifier)
            .collect();
        // Prefer tiled modifiers over LINEAR (0) for GPU bandwidth, keeping LINEAR fallback.
        out.sort_by_key(|&m| u8::from(m == DRM_FORMAT_MOD_LINEAR));
        out
    }

    fn alloc_sync_primitives(
        &self,
    ) -> Result<(vk::CommandBuffer, vk::Fence, vk::Semaphore), String> {
        // SAFETY: allocating per-image command buffer, signaled fence, and exportable semaphore.
        let cmd = unsafe {
            self.device.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(self.cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }
        .map_err(|e| format!("alloc cmd buffer: {e:?}"))?[0];

        let fence = match unsafe {
            self.device.create_fence(
                &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                None,
            )
        } {
            Ok(f) => f,
            Err(e) => {
                unsafe { self.device.free_command_buffers(self.cmd_pool, &[cmd]) };
                return Err(format!("create fence: {e:?}"));
            }
        };

        let mut export_sem = vk::ExportSemaphoreCreateInfo::default()
            .handle_types(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
        let mut sem_info = vk::SemaphoreCreateInfo::default();
        if self.has_sync_fd_ext {
            sem_info = sem_info.push_next(&mut export_sem);
        }
        let sync_sem = match unsafe { self.device.create_semaphore(&sem_info, None) } {
            Ok(s) => s,
            Err(e) => {
                unsafe {
                    self.device.destroy_fence(fence, None);
                    self.device.free_command_buffers(self.cmd_pool, &[cmd]);
                }
                return Err(format!("create semaphore: {e:?}"));
            }
        };
        Ok((cmd, fence, sync_sem))
    }

    /// Allocates a single-layer, single-sample DMA-BUF-exportable color `VkImage`
    /// directly handed to the OpenXR application (zero extra VRAM copy on `xrEndFrame`).
    pub(crate) fn create_dmabuf_swapchain_image(
        &self,
        image_id: u64,
        width: u32,
        height: u32,
        format: vk::Format,
        vk_usage: vk::ImageUsageFlags,
    ) -> Result<(DmabufSwapchainImage, RegisterImageMsg, OwnedFd), String> {
        let wanted_features =
            vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::SAMPLED_IMAGE;
        let mods = self.candidate_single_plane_modifiers(format, wanted_features);
        let use_mod_list = !mods.is_empty();

        let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut mod_list_info =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&mods);

        let usage = vk_usage
            | vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        let mut info = vk::ImageCreateInfo::default()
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
            .tiling(if use_mod_list {
                vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
            } else {
                vk::ImageTiling::OPTIMAL
            })
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED)
            .push_next(&mut ext_mem);
        if use_mod_list {
            info = info.push_next(&mut mod_list_info);
        }

        // SAFETY: `info` and chained structs stay alive during `create_image`.
        let image = unsafe { self.device.create_image(&info, None) }
            .map_err(|e| format!("create DMA-BUF swapchain VkImage: {e:?}"))?;
        let req = unsafe { self.device.get_image_memory_requirements(image) };
        let Some(mem_type) = self.find_memory_type(req.memory_type_bits) else {
            unsafe { self.device.destroy_image(image, None) };
            return Err("no suitable Vulkan memory type for DMA-BUF swapchain".into());
        };

        let mut export_alloc = vk::ExportMemoryAllocateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type)
            .push_next(&mut export_alloc)
            .push_next(&mut dedicated);

        let memory = match unsafe { self.device.allocate_memory(&alloc_info, None) } {
            Ok(mem) => mem,
            Err(e) => {
                unsafe { self.device.destroy_image(image, None) };
                return Err(format!("allocate DMA-BUF swapchain memory: {e:?}"));
            }
        };

        if let Err(e) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("bind DMA-BUF swapchain image: {e:?}"));
        }

        let free_img_mem = || unsafe {
            self.device.destroy_image(image, None);
            self.device.free_memory(memory, None);
        };

        let drm_modifier = if use_mod_list {
            let mut mod_props = vk::ImageDrmFormatModifierPropertiesEXT::default();
            if let Err(e) = unsafe {
                self.ext_mod
                    .get_image_drm_format_modifier_properties(image, &mut mod_props)
            } {
                free_img_mem();
                return Err(format!("query drm modifier: {e:?}"));
            }
            mod_props.drm_format_modifier
        } else {
            DRM_FORMAT_MOD_INVALID
        };

        let bpp = bytes_per_pixel(format);
        let layout = if use_mod_list {
            unsafe {
                self.device.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource {
                        aspect_mask: vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
                        mip_level: 0,
                        array_layer: 0,
                    },
                )
            }
        } else {
            vk::SubresourceLayout {
                offset: 0,
                size: req.size,
                row_pitch: u64::from(width) * u64::from(bpp),
                array_pitch: 0,
                depth_pitch: 0,
            }
        };

        let raw_fd = match unsafe {
            self.ext_mem_fd.get_memory_fd(
                &vk::MemoryGetFdInfoKHR::default()
                    .memory(memory)
                    .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
            )
        } {
            Ok(fd) if fd >= 0 => fd,
            Ok(_) => {
                free_img_mem();
                return Err("get_memory_fd returned negative fd".into());
            }
            Err(e) => {
                free_img_mem();
                return Err(format!("get_memory_fd DMA_BUF: {e:?}"));
            }
        };
        // SAFETY: Vulkan returned a fresh caller-owned DMA-BUF fd.
        let dmabuf_fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };

        let (cmd, fence, sync_sem) = match self.alloc_sync_primitives() {
            Ok(p) => p,
            Err(e) => {
                free_img_mem();
                return Err(e);
            }
        };

        let reg = RegisterImageMsg {
            image_id,
            width,
            height,
            vk_format: format.as_raw() as u32,
            sample_count: 1,
            drm_modifier,
            plane_count: 1,
            offsets: [layout.offset as u32, 0, 0, 0],
            strides: [(layout.row_pitch as u32).max(width * bpp), 0, 0, 0],
            mem_size: req.size,
        };

        Ok((
            DmabufSwapchainImage {
                image,
                memory,
                image_id,
                cmd,
                fence,
                sync_sem,
            },
            reg,
            dmabuf_fd,
        ))
    }

    /// Allocates a standard Vulkan swapchain image (for multiview `array_size == 2`,
    /// MSAA `sample_count > 1`, depth formats, or non-DMA-BUF fallback).
    pub(crate) fn create_standard_vk_image(
        &self,
        width: u32,
        height: u32,
        array_size: u32,
        sample_count: vk::SampleCountFlags,
        format: vk::Format,
        vk_usage: vk::ImageUsageFlags,
    ) -> Result<(vk::Image, vk::DeviceMemory), String> {
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(format)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(array_size)
            .samples(sample_count)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk_usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: valid `vk::ImageCreateInfo` on borrowed `self.device`.
        let image = unsafe { self.device.create_image(&info, None) }
            .map_err(|e| format!("create standard swapchain VkImage: {e:?}"))?;
        let req = unsafe { self.device.get_image_memory_requirements(image) };
        let Some(mem_type) = self.find_memory_type(req.memory_type_bits) else {
            unsafe { self.device.destroy_image(image, None) };
            return Err("no suitable Vulkan memory type".into());
        };
        let alloc_info = vk::MemoryAllocateInfo::default()
            .allocation_size(req.size)
            .memory_type_index(mem_type);
        let memory = match unsafe { self.device.allocate_memory(&alloc_info, None) } {
            Ok(mem) => mem,
            Err(e) => {
                unsafe { self.device.destroy_image(image, None) };
                return Err(format!("allocate standard swapchain memory: {e:?}"));
            }
        };
        if let Err(e) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("bind standard swapchain image: {e:?}"));
        }
        Ok((image, memory))
    }

    pub(crate) fn destroy_dmabuf_image(&self, img: DmabufSwapchainImage) {
        // SAFETY: wait owned fence cleanly before destroying GPU objects.
        unsafe {
            let _ = self.device.wait_for_fences(&[img.fence], true, 500_000_000);
            self.device.destroy_fence(img.fence, None);
            self.device.destroy_semaphore(img.sync_sem, None);
            self.device.free_command_buffers(self.cmd_pool, &[img.cmd]);
            self.device.destroy_image(img.image, None);
            self.device.free_memory(img.memory, None);
        }
    }

    pub(crate) fn destroy_standard_image(&self, image: vk::Image, memory: vk::DeviceMemory) {
        // SAFETY: app guarantees no active GPU work after releasing swapchain leases.
        unsafe {
            self.device.destroy_image(image, None);
            self.device.free_memory(memory, None);
        }
    }

    /// Zero-copy handoff for a released `DirectDmabuf` swapchain image:
    /// transitions `COLOR_ATTACHMENT_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` and
    /// exports a `SYNC_FD` semaphore for `snail-server` to wait on GPU-side.
    pub(crate) fn export_direct_dmabuf_sync(
        &self,
        img: &DmabufSwapchainImage,
    ) -> Result<Option<OwnedFd>, String> {
        // SAFETY: app released the swapchain image and owns queue synchronization during `xrEndFrame`.
        unsafe {
            self.device
                .wait_for_fences(&[img.fence], true, 500_000_000)
                .map_err(|e| format!("wait direct fence: {e:?}"))?;
            self.device
                .reset_fences(&[img.fence])
                .map_err(|e| format!("reset direct fence: {e:?}"))?;
            self.device
                .reset_command_buffer(img.cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| format!("reset direct cmd: {e:?}"))?;
            self.device
                .begin_command_buffer(
                    img.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin direct cmd: {e:?}"))?;

            let sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let barrier = vk::ImageMemoryBarrier::default()
                .image(img.image)
                .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_access_mask(
                    vk::AccessFlags::COLOR_ATTACHMENT_WRITE | vk::AccessFlags::TRANSFER_WRITE,
                )
                .dst_access_mask(vk::AccessFlags::empty())
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(sub);
            self.device.cmd_pipeline_barrier(
                img.cmd,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT | vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[barrier],
            );
            self.device
                .end_command_buffer(img.cmd)
                .map_err(|e| format!("end direct cmd: {e:?}"))?;

            let cmds = [img.cmd];
            let sems = [img.sync_sem];
            let mut submit = vk::SubmitInfo::default().command_buffers(&cmds);
            if self.has_sync_fd_ext {
                submit = submit.signal_semaphores(&sems);
            }
            self.device
                .queue_submit(self.queue, &[submit], img.fence)
                .map_err(|e| format!("submit direct barrier: {e:?}"))?;

            if self.has_sync_fd_ext {
                let fd_info = vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(img.sync_sem)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
                let raw = self
                    .ext_sem_fd
                    .get_semaphore_fd(&fd_info)
                    .map_err(|e| format!("get direct sync_fd: {e:?}"))?;
                if raw >= 0 {
                    return Ok(Some(OwnedFd::from_raw_fd(raw)));
                }
            }
            self.device
                .wait_for_fences(&[img.fence], true, 500_000_000)
                .map_err(|e| format!("wait direct fence fallback: {e:?}"))?;
            Ok(None)
        }
    }

    /// Copies or resolves one eye layer from a multiview (`array_size == 2`) or MSAA
    /// (`sample_count > 1`) swapchain image into a single-layer DMA-BUF export pool slot.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn export_copy_layer(
        &mut self,
        eye: u8,
        src_image: vk::Image,
        src_array_layer: u32,
        width: u32,
        height: u32,
        sample_count: u32,
        format: vk::Format,
        alloc_id: impl FnOnce() -> u64,
    ) -> Result<CopyExportOutcome, String> {
        self.copy_tick = self.copy_tick.wrapping_add(1).max(1);
        let tick = self.copy_tick;

        let mut best: Option<(usize, u64)> = None;
        for (idx, s) in self.copy_slots.iter().enumerate() {
            if s.width == width && s.height == height && s.format == format {
                let signaled = unsafe { self.device.get_fence_status(s.fence) }.unwrap_or(false);
                if signaled && s.owner_eye == eye {
                    best = Some((idx, s.last_used_tick));
                    break;
                }
                if best.is_none_or(|(_, old_t)| s.last_used_tick < old_t)
                    && s.owner_eye != (eye ^ 1)
                {
                    best = Some((idx, s.last_used_tick));
                }
            }
        }

        let (slot_idx, register, unregisters) = if let Some((idx, _)) = best {
            let slot = &mut self.copy_slots[idx];
            unsafe {
                self.device
                    .wait_for_fences(&[slot.fence], true, 500_000_000)
                    .map_err(|e| format!("wait copy slot fence: {e:?}"))?;
            }
            slot.last_used_tick = tick;
            slot.owner_eye = eye;
            (idx, None, Vec::new())
        } else {
            let mut unregisters = Vec::new();
            if self.copy_slots.len() >= MAX_COPY_EXPORT_SLOTS {
                let lru = self
                    .copy_slots
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, s)| s.last_used_tick)
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                let old = self.copy_slots.swap_remove(lru);
                unregisters.push(UnregisterImageMsg {
                    image_id: old.image_id,
                });
                unsafe {
                    let _ = self.device.wait_for_fences(&[old.fence], true, 500_000_000);
                    self.device.destroy_fence(old.fence, None);
                    self.device.destroy_semaphore(old.sync_sem, None);
                    self.device.free_command_buffers(self.cmd_pool, &[old.cmd]);
                    self.device.destroy_image(old.image, None);
                    self.device.free_memory(old.memory, None);
                }
            }
            let image_id = alloc_id();
            let (dmabuf_img, reg, fd) = self.create_dmabuf_swapchain_image(
                image_id,
                width,
                height,
                format,
                vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
            )?;
            let idx = self.copy_slots.len();
            self.copy_slots.push(CopyExportSlot {
                image_id,
                width,
                height,
                format,
                last_used_tick: tick,
                owner_eye: eye,
                image: dmabuf_img.image,
                memory: dmabuf_img.memory,
                cmd: dmabuf_img.cmd,
                fence: dmabuf_img.fence,
                sync_sem: dmabuf_img.sync_sem,
            });
            (idx, Some((reg, fd)), unregisters)
        };

        let slot = &self.copy_slots[slot_idx];
        // SAFETY: `slot.fence` was waited above; recording single-eye GPU copy/resolve.
        unsafe {
            self.device
                .reset_fences(&[slot.fence])
                .map_err(|e| format!("reset copy fence: {e:?}"))?;
            self.device
                .reset_command_buffer(slot.cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| format!("reset copy cmd: {e:?}"))?;
            self.device
                .begin_command_buffer(
                    slot.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin copy cmd: {e:?}"))?;

            let dst_sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let src_sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .base_array_layer(src_array_layer)
                .layer_count(1);
            let pre_barriers = [
                vk::ImageMemoryBarrier::default()
                    .image(src_image)
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(src_sub),
                vk::ImageMemoryBarrier::default()
                    .image(slot.image)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::empty())
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .subresource_range(dst_sub),
            ];
            self.device.cmd_pipeline_barrier(
                slot.cmd,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::PipelineStageFlags::TRANSFER,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &pre_barriers,
            );

            let src_layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(0)
                .base_array_layer(src_array_layer)
                .layer_count(1);
            let dst_layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(0)
                .base_array_layer(0)
                .layer_count(1);
            let extent = vk::Extent3D {
                width,
                height,
                depth: 1,
            };
            if sample_count > 1 {
                let region = vk::ImageResolve::default()
                    .src_subresource(src_layers)
                    .dst_subresource(dst_layers)
                    .extent(extent);
                self.device.cmd_resolve_image(
                    slot.cmd,
                    src_image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    slot.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            } else {
                let region = vk::ImageCopy::default()
                    .src_subresource(src_layers)
                    .dst_subresource(dst_layers)
                    .extent(extent);
                self.device.cmd_copy_image(
                    slot.cmd,
                    src_image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    slot.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            }

            let src_restore = vk::ImageMemoryBarrier::default()
                .image(src_image)
                .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                .src_access_mask(vk::AccessFlags::TRANSFER_READ)
                .dst_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(src_sub);
            self.device.cmd_pipeline_barrier(
                slot.cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[src_restore],
            );
            let dst_ready = vk::ImageMemoryBarrier::default()
                .image(slot.image)
                .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::empty())
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(dst_sub);
            self.device.cmd_pipeline_barrier(
                slot.cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                vk::DependencyFlags::empty(),
                &[],
                &[],
                &[dst_ready],
            );
            self.device
                .end_command_buffer(slot.cmd)
                .map_err(|e| format!("end copy cmd: {e:?}"))?;

            let cmds = [slot.cmd];
            let sems = [slot.sync_sem];
            let mut submit = vk::SubmitInfo::default().command_buffers(&cmds);
            if self.has_sync_fd_ext {
                submit = submit.signal_semaphores(&sems);
            }
            self.device
                .queue_submit(self.queue, &[submit], slot.fence)
                .map_err(|e| format!("submit copy cmd: {e:?}"))?;

            let sync_fd = if self.has_sync_fd_ext {
                let fd_info = vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(slot.sync_sem)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
                let raw = self
                    .ext_sem_fd
                    .get_semaphore_fd(&fd_info)
                    .map_err(|e| format!("get copy sync_fd: {e:?}"))?;
                if raw >= 0 {
                    Some(OwnedFd::from_raw_fd(raw))
                } else {
                    None
                }
            } else {
                None
            };
            if sync_fd.is_none() {
                self.device
                    .wait_for_fences(&[slot.fence], true, 500_000_000)
                    .map_err(|e| format!("wait copy fence fallback: {e:?}"))?;
            }

            Ok(CopyExportOutcome {
                image_id: slot.image_id,
                register,
                unregisters,
                sync_fd,
            })
        }
    }
}

pub(crate) fn release_swapchain_resources(
    chain: SwapchainData,
    vk_export: Option<&VulkanSwapchainContext>,
    ipc: &IpcBridge,
) {
    match chain.backing {
        SwapchainBacking::DirectDmabuf { images } => {
            for img in images {
                if img.image_id != 0 {
                    ipc.enqueue_frame(FrameWorkItem::UnregisterImage(UnregisterImageMsg {
                        image_id: img.image_id,
                    }));
                }
                if let Some(ctx) = vk_export {
                    ctx.destroy_dmabuf_image(img);
                }
            }
        }
        SwapchainBacking::VulkanStandard { images } => {
            if let Some(ctx) = vk_export {
                for (image, memory) in images {
                    ctx.destroy_standard_image(image, memory);
                }
            }
        }
        SwapchainBacking::LabGpu { images } => {
            drop(images);
        }
        SwapchainBacking::OpenGl { images } => {
            for img in images {
                if img.image_id != 0 {
                    ipc.enqueue_frame(FrameWorkItem::UnregisterImage(UnregisterImageMsg {
                        image_id: img.image_id,
                    }));
                }
            }
        }
        SwapchainBacking::Virtual { images } => {
            for img in images {
                if img.image_id != 0 {
                    ipc.enqueue_frame(FrameWorkItem::UnregisterImage(UnregisterImageMsg {
                        image_id: img.image_id,
                    }));
                }
            }
        }
    }
}

fn enumerate_device_extensions(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> Vec<String> {
    // SAFETY: `physical` belongs to live `instance`.
    unsafe { instance.enumerate_device_extension_properties(physical) }
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| {
            // SAFETY: Vulkan guarantees NUL-terminated ASCII extension names.
            unsafe { CStr::from_ptr(p.extension_name.as_ptr()) }
                .to_str()
                .ok()
                .map(str::to_owned)
        })
        .collect()
}

fn select_physical_device(
    vk_instance: xr::platform::VkInstance,
) -> Result<vk::PhysicalDevice, xr::Result> {
    // SAFETY: keep dynamically loaded Vulkan loader live for this call.
    let entry = unsafe { ash::Entry::load() }.map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)?;
    // SAFETY: Khronos contract guarantees `vk_instance` is a live `VkInstance`.
    let loaded = unsafe {
        ash::Instance::load(
            entry.static_fn(),
            vk::Instance::from_raw(vk_instance as u64),
        )
    };
    if let Ok(pd) = snail_gpu::select_hardware(&loaded) {
        return Ok(pd);
    }
    let devices = unsafe { loaded.enumerate_physical_devices() }
        .map_err(|_| xr::Result::ERROR_GRAPHICS_DEVICE_INVALID)?;
    devices
        .into_iter()
        .next()
        .ok_or(xr::Result::ERROR_GRAPHICS_DEVICE_INVALID)
}

fn check_vulkan1(
    state: &State,
    instance: xr::Instance,
    id: xr::SystemId,
) -> Result<(), xr::Result> {
    system(state, instance, id)?;
    if state.instance(instance)?.vulkan {
        Ok(())
    } else {
        Err(xr::Result::ERROR_FUNCTION_UNSUPPORTED)
    }
}

fn check_vulkan2(
    state: &State,
    instance: xr::Instance,
    id: xr::SystemId,
) -> Result<(), xr::Result> {
    system(state, instance, id)?;
    if state.instance(instance)?.vulkan2 {
        Ok(())
    } else {
        Err(xr::Result::ERROR_FUNCTION_UNSUPPORTED)
    }
}

fn fill_graphics_requirements(
    output: *mut xr::GraphicsRequirementsVulkanKHR,
) -> Result<(), xr::Result> {
    if output.is_null() {
        return Err(xr::Result::ERROR_VALIDATION_FAILURE);
    }
    // SAFETY: writable, initialized graphics requirements output follows valid usage.
    let output = unsafe { &mut *output };
    if output.ty != xr::GraphicsRequirementsVulkanKHR::TYPE || !output.next.is_null() {
        return Err(xr::Result::ERROR_VALIDATION_FAILURE);
    }
    output.min_api_version_supported = xr::Version::new(1, 1, 0);
    output.max_api_version_supported = xr::Version::new(1, 4, 0);
    Ok(())
}

pub(super) unsafe extern "system" fn graphics_requirements(
    instance: xr::Instance,
    id: xr::SystemId,
    output: *mut xr::GraphicsRequirementsVulkanKHR,
) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(check_vulkan1(&state, instance, id));
    xr_try!(fill_graphics_requirements(output));
    if let Some(data) = &mut state.instance {
        data.graphics_requirements = true;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn graphics_requirements2(
    instance: xr::Instance,
    id: xr::SystemId,
    output: *mut xr::GraphicsRequirementsVulkanKHR,
) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(check_vulkan2(&state, instance, id));
    xr_try!(fill_graphics_requirements(output));
    if let Some(data) = &mut state.instance {
        data.graphics_requirements = true;
    }
    xr::Result::SUCCESS
}

unsafe fn write_ext_string(
    text: &str,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    let mut bytes: Vec<c_char> = text.bytes().map(|b| b as c_char).collect();
    bytes.push(0);
    // SAFETY: `enumerate` checks count and output capacity before copying.
    unsafe { enumerate(&bytes, capacity, count, buffer) }
}

pub(super) unsafe extern "system" fn vulkan_instance_extensions(
    instance: xr::Instance,
    id: xr::SystemId,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(check_vulkan1(&state, instance, id));
    // SAFETY: delegates to validated `enumerate`.
    unsafe { write_ext_string(REQUIRED_INSTANCE_EXTENSIONS, capacity, count, buffer) }
}

pub(super) unsafe extern "system" fn vulkan_device_extensions(
    instance: xr::Instance,
    id: xr::SystemId,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(check_vulkan1(&state, instance, id));
    // SAFETY: delegates to validated `enumerate`.
    unsafe { write_ext_string(required_device_extensions(), capacity, count, buffer) }
}

pub(super) unsafe extern "system" fn graphics_device(
    instance: xr::Instance,
    id: xr::SystemId,
    vk_instance: xr::platform::VkInstance,
    output: *mut xr::platform::VkPhysicalDevice,
) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(check_vulkan1(&state, instance, id));
    if vk_instance.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let physical = xr_try!(select_physical_device(vk_instance));
    if let Some(data) = &mut state.instance {
        data.vk_instance = Some(vk_instance as u64);
        data.physical = Some(physical.as_raw());
    }
    // SAFETY: output points to writable native physical-device handle storage.
    unsafe {
        *output = physical.as_raw() as xr::platform::VkPhysicalDevice;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn graphics_device2(
    instance: xr::Instance,
    get_info: *const xr::VulkanGraphicsDeviceGetInfoKHR,
    output: *mut xr::platform::VkPhysicalDevice,
) -> xr::Result {
    if get_info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides initialized `XrVulkanGraphicsDeviceGetInfoKHR`.
    let get_info = unsafe { &*get_info };
    if get_info.ty != xr::VulkanGraphicsDeviceGetInfoKHR::TYPE
        || !get_info.next.is_null()
        || get_info.vulkan_instance.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    xr_try!(check_vulkan2(&state, instance, get_info.system_id));
    let physical = xr_try!(select_physical_device(get_info.vulkan_instance));
    if let Some(data) = &mut state.instance {
        data.vk_instance = Some(get_info.vulkan_instance as u64);
        data.physical = Some(physical.as_raw());
    }
    // SAFETY: output points to writable native physical-device handle storage.
    unsafe {
        *output = physical.as_raw() as xr::platform::VkPhysicalDevice;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn create_vulkan_instance(
    instance: xr::Instance,
    create_info: *const xr::VulkanInstanceCreateInfoKHR,
    vulkan_instance: *mut xr::platform::VkInstance,
    vulkan_result: *mut xr::platform::VkResult,
) -> xr::Result {
    if create_info.is_null() || vulkan_instance.is_null() || vulkan_result.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrVulkanInstanceCreateInfoKHR`.
    let info = unsafe { &*create_info };
    if info.ty != xr::VulkanInstanceCreateInfoKHR::TYPE
        || !info.next.is_null()
        || !info.create_flags.is_empty()
        || info.vulkan_create_info.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let Some(get_inst_proc) = info.pfn_get_instance_proc_addr else {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    };
    let mut state = xr_try!(locked());
    xr_try!(check_vulkan2(&state, instance, info.system_id));

    // SAFETY: `vulkan_create_info` points to caller's `VkInstanceCreateInfo`.
    let app_ci = unsafe { &*info.vulkan_create_info.cast::<vk::InstanceCreateInfo<'_>>() };
    let mut owned_names: Vec<CString> = Vec::new();
    let mut merged_ptrs: Vec<*const c_char> = Vec::new();

    if app_ci.enabled_extension_count > 0 && !app_ci.pp_enabled_extension_names.is_null() {
        for i in 0..app_ci.enabled_extension_count as usize {
            // SAFETY: bounded by `enabled_extension_count`.
            let ptr = unsafe { *app_ci.pp_enabled_extension_names.add(i) };
            if !ptr.is_null() {
                merged_ptrs.push(ptr);
            }
        }
    }

    // Filter runtime extensions against available Vulkan instance extensions when possible.
    let available: Option<Vec<String>> = unsafe { ash::Entry::load() }
        .ok()
        .and_then(|e| unsafe { e.enumerate_instance_extension_properties(None) }.ok())
        .map(|props| {
            props
                .into_iter()
                .filter_map(|p| {
                    unsafe { CStr::from_ptr(p.extension_name.as_ptr()) }
                        .to_str()
                        .ok()
                        .map(str::to_owned)
                })
                .collect()
        });

    for req in REQUIRED_INSTANCE_EXTENSIONS.split_whitespace() {
        if available
            .as_ref()
            .is_some_and(|avail| !avail.iter().any(|e| e == req))
        {
            continue;
        }
        let already = merged_ptrs.iter().any(|&p| {
            unsafe { CStr::from_ptr(p) }
                .to_str()
                .is_ok_and(|s| s == req)
        });
        if !already {
            if let Ok(cstr) = CString::new(req) {
                owned_names.push(cstr);
            }
        }
    }
    for cstr in &owned_names {
        merged_ptrs.push(cstr.as_ptr());
    }

    let mut patched_ci = *app_ci;
    patched_ci.enabled_extension_count = merged_ptrs.len() as u32;
    patched_ci.pp_enabled_extension_names = if merged_ptrs.is_empty() {
        ptr::null()
    } else {
        merged_ptrs.as_ptr()
    };

    // SAFETY: invoke app's `vkGetInstanceProcAddr(NULL, "vkCreateInstance")`.
    let Some(raw_fn) = (unsafe { get_inst_proc(ptr::null(), c"vkCreateInstance".as_ptr()) }) else {
        return xr::Result::ERROR_RUNTIME_FAILURE;
    };
    type PfnCreateInstance = unsafe extern "system" fn(
        *const vk::InstanceCreateInfo<'_>,
        *const vk::AllocationCallbacks<'_>,
        *mut vk::Instance,
    ) -> vk::Result;
    // SAFETY: Vulkan guarantees `"vkCreateInstance"` matches `PFN_vkCreateInstance`.
    let vk_create_instance: PfnCreateInstance = unsafe { std::mem::transmute(raw_fn) };
    let mut created = vk::Instance::null();
    let vk_res = unsafe {
        vk_create_instance(
            &patched_ci,
            info.vulkan_allocator.cast::<vk::AllocationCallbacks<'_>>(),
            &mut created,
        )
    };
    // SAFETY: caller owns writable `vulkan_instance` and `vulkan_result`.
    unsafe {
        *vulkan_result = vk_res.as_raw();
        *vulkan_instance = created.as_raw() as xr::platform::VkInstance;
    }
    if vk_res == vk::Result::SUCCESS {
        if let Some(data) = &mut state.instance {
            data.vk_instance = Some(created.as_raw());
        }
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn create_vulkan_device(
    instance: xr::Instance,
    create_info: *const xr::VulkanDeviceCreateInfoKHR,
    vulkan_device: *mut xr::platform::VkDevice,
    vulkan_result: *mut xr::platform::VkResult,
) -> xr::Result {
    if create_info.is_null() || vulkan_device.is_null() || vulkan_result.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrVulkanDeviceCreateInfoKHR`.
    let info = unsafe { &*create_info };
    if info.ty != xr::VulkanDeviceCreateInfoKHR::TYPE
        || !info.next.is_null()
        || !info.create_flags.is_empty()
        || info.vulkan_physical_device.is_null()
        || info.vulkan_create_info.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let Some(get_inst_proc) = info.pfn_get_instance_proc_addr else {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    };
    let state = xr_try!(locked());
    xr_try!(check_vulkan2(&state, instance, info.system_id));
    let saved_vk_inst = state.instance(instance).ok().and_then(|d| d.vk_instance);

    // SAFETY: `vulkan_create_info` points to caller's `VkDeviceCreateInfo`.
    let app_ci = unsafe { &*info.vulkan_create_info.cast::<vk::DeviceCreateInfo<'_>>() };
    let mut owned_names: Vec<CString> = Vec::new();
    let mut merged_ptrs: Vec<*const c_char> = Vec::new();

    if app_ci.enabled_extension_count > 0 && !app_ci.pp_enabled_extension_names.is_null() {
        for i in 0..app_ci.enabled_extension_count as usize {
            // SAFETY: bounded by `enabled_extension_count`.
            let ptr = unsafe { *app_ci.pp_enabled_extension_names.add(i) };
            if !ptr.is_null() {
                merged_ptrs.push(ptr);
            }
        }
    }

    // Filter optional DMA-BUF / DRM modifier extensions against the physical device's actual list.
    let available: Option<Vec<String>> = saved_vk_inst.and_then(|inst_raw| {
        let entry = unsafe { ash::Entry::load() }.ok()?;
        let loaded =
            unsafe { ash::Instance::load(entry.static_fn(), vk::Instance::from_raw(inst_raw)) };
        let pd = vk::PhysicalDevice::from_raw(info.vulkan_physical_device as u64);
        Some(enumerate_device_extensions(&loaded, pd))
    });

    for req in required_device_extensions().split_whitespace() {
        if available
            .as_ref()
            .is_some_and(|avail| !avail.iter().any(|e| e == req))
        {
            continue;
        }
        let already = merged_ptrs.iter().any(|&p| {
            unsafe { CStr::from_ptr(p) }
                .to_str()
                .is_ok_and(|s| s == req)
        });
        if !already {
            if let Ok(cstr) = CString::new(req) {
                owned_names.push(cstr);
            }
        }
    }
    for cstr in &owned_names {
        merged_ptrs.push(cstr.as_ptr());
    }

    let mut patched_ci = *app_ci;
    patched_ci.enabled_extension_count = merged_ptrs.len() as u32;
    patched_ci.pp_enabled_extension_names = if merged_ptrs.is_empty() {
        ptr::null()
    } else {
        merged_ptrs.as_ptr()
    };

    let inst_ptr = saved_vk_inst
        .map(|raw| raw as xr::platform::VkInstance)
        .unwrap_or(ptr::null());
    // SAFETY: invoke app's `vkGetInstanceProcAddr(vk_inst, "vkCreateDevice")`.
    let Some(raw_fn) = (unsafe { get_inst_proc(inst_ptr, c"vkCreateDevice".as_ptr()) }) else {
        return xr::Result::ERROR_RUNTIME_FAILURE;
    };
    type PfnCreateDevice = unsafe extern "system" fn(
        vk::PhysicalDevice,
        *const vk::DeviceCreateInfo<'_>,
        *const vk::AllocationCallbacks<'_>,
        *mut vk::Device,
    ) -> vk::Result;
    // SAFETY: Vulkan guarantees `"vkCreateDevice"` matches `PFN_vkCreateDevice`.
    let vk_create_device: PfnCreateDevice = unsafe { std::mem::transmute(raw_fn) };
    let mut created = vk::Device::null();
    let vk_res = unsafe {
        vk_create_device(
            vk::PhysicalDevice::from_raw(info.vulkan_physical_device as u64),
            &patched_ci,
            info.vulkan_allocator.cast::<vk::AllocationCallbacks<'_>>(),
            &mut created,
        )
    };
    // SAFETY: caller owns writable `vulkan_device` and `vulkan_result`.
    unsafe {
        *vulkan_result = vk_res.as_raw();
        *vulkan_device = created.as_raw() as xr::platform::VkDevice;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn swapchain_formats(
    handle: xr::Session,
    capacity: u32,
    count: *mut u32,
    values: *mut i64,
) -> xr::Result {
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    let formats: &[i64] = if session.opengl_session {
        &SUPPORTED_OPENGL_SWAPCHAIN_FORMATS
    } else if session.has_render_backing() {
        &SUPPORTED_SWAPCHAIN_FORMATS
    } else {
        &[]
    };
    // SAFETY: forwarded array/count storage is checked by enumerate.
    unsafe { enumerate(formats, capacity, count, values) }
}

fn map_vk_usage(usage: xr::SwapchainUsageFlags, is_depth: bool) -> vk::ImageUsageFlags {
    let mut out = vk::ImageUsageFlags::empty();
    if usage.contains(xr::SwapchainUsageFlags::COLOR_ATTACHMENT) {
        out |= vk::ImageUsageFlags::COLOR_ATTACHMENT;
    }
    if usage.contains(xr::SwapchainUsageFlags::DEPTH_STENCIL_ATTACHMENT) {
        out |= vk::ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
    }
    if usage.contains(xr::SwapchainUsageFlags::UNORDERED_ACCESS) {
        out |= vk::ImageUsageFlags::STORAGE;
    }
    if usage.contains(xr::SwapchainUsageFlags::TRANSFER_SRC) {
        out |= vk::ImageUsageFlags::TRANSFER_SRC;
    }
    if usage.contains(xr::SwapchainUsageFlags::TRANSFER_DST) {
        out |= vk::ImageUsageFlags::TRANSFER_DST;
    }
    if usage.contains(xr::SwapchainUsageFlags::SAMPLED) {
        out |= vk::ImageUsageFlags::SAMPLED;
    }
    if !is_depth {
        out |= vk::ImageUsageFlags::TRANSFER_SRC | vk::ImageUsageFlags::SAMPLED;
    }
    out
}

pub(super) unsafe extern "system" fn create_swapchain(
    handle: xr::Session,
    info: *const xr::SwapchainCreateInfo,
    output: *mut xr::Swapchain,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides initialized readable creation input.
    let info = unsafe { &*info };
    if info.ty != xr::SwapchainCreateInfo::TYPE || !info.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let Some(vk_samples) = vk_sample_count(info.sample_count) else {
        return xr::Result::ERROR_FEATURE_UNSUPPORTED;
    };
    let allowed_create = xr::SwapchainCreateFlags::STATIC_IMAGE;
    if !allowed_create.contains(info.create_flags)
        || info.usage_flags.is_empty()
        || info.mip_count != 1
        || info.face_count != 1
        || !(1..=2).contains(&info.array_size)
        || info.width == 0
        || info.height == 0
        || info.width > 4096
        || info.height > 4096
    {
        return xr::Result::ERROR_FEATURE_UNSUPPORTED;
    }

    let mut state = xr_try!(locked());
    let (index, is_opengl) = {
        let session = xr_try!(state.session(handle));
        if !session.has_render_backing() {
            return xr::Result::ERROR_FEATURE_UNSUPPORTED;
        }
        let Some(index) = session.swapchains.iter().position(Option::is_none) else {
            return xr::Result::ERROR_LIMIT_REACHED;
        };
        (index, session.opengl_session)
    };

    let (vk_format, is_depth) = if is_opengl {
        if !SUPPORTED_OPENGL_SWAPCHAIN_FORMATS.contains(&info.format) {
            return xr::Result::ERROR_SWAPCHAIN_FORMAT_UNSUPPORTED;
        }
        (
            opengl_to_vk_format(info.format),
            is_opengl_depth_format(info.format),
        )
    } else {
        if !SUPPORTED_SWAPCHAIN_FORMATS.contains(&info.format) {
            return xr::Result::ERROR_SWAPCHAIN_FORMAT_UNSUPPORTED;
        }
        let fmt = vk::Format::from_raw(info.format as i32);
        (fmt, is_depth_format(fmt))
    };

    let vk_usage = map_vk_usage(info.usage_flags, is_depth);

    // Choose backing strategy:
    // 1. OpenGL (`XR_KHR_opengl_enable`)
    // 2. Virtual software swapchains (headless IPC integration test mode)
    // 3. Real Vulkan DMA-BUF direct zero-copy (`array_size == 1 && sample_count == 1 && color && frame.sock`),
    //    falling back cleanly to `VulkanStandard` if DMA-BUF allocation is rejected (e.g. Proton `winevulkan`).
    // 4. Borrowed `snail_gpu::GpuDevice` + `CapturePool` (lab `R8G8B8A8_UNORM` fallback without `frame.sock`)
    // 5. Real Vulkan standard (`array_size == 2` multiview, MSAA, depth, or non-DMA-BUF)
    let backing =
        {
            let session = xr_try!(state.session(handle));
            if session.opengl_session {
                let mut imgs = Vec::with_capacity(3);
                let bpp = bytes_per_pixel(vk_format);
                for slot_i in 0..3_u32 {
                    let image_id = if !is_depth && session.ipc.has_frame_sink() {
                        let id = session.alloc_ipc_image_id();
                        let fd = xr_try!(create_virtual_image_fd()
                            .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
                        let reg = RegisterImageMsg {
                            image_id: id,
                            width: info.width,
                            height: info.height,
                            vk_format: vk_format.as_raw() as u32,
                            sample_count: 1,
                            drm_modifier: DRM_FORMAT_MOD_LINEAR,
                            plane_count: 1,
                            offsets: [0; 4],
                            strides: [info.width.saturating_mul(bpp), 0, 0, 0],
                            mem_size: u64::from(info.width)
                                .saturating_mul(u64::from(info.height))
                                .saturating_mul(u64::from(bpp)),
                        };
                        session.ipc.enqueue_frame(FrameWorkItem::RegisterImage {
                            msg: reg,
                            dmabuf_fd: fd,
                        });
                        id
                    } else {
                        0
                    };
                    imgs.push(OpenGlSwapchainImage {
                        gl_texture: 0x0001_0000_u32 + (index as u32) * 16 + slot_i + 1,
                        image_id,
                    });
                }
                let Ok(images) = <[OpenGlSwapchainImage; 3]>::try_from(imgs) else {
                    return xr::Result::ERROR_RUNTIME_FAILURE;
                };
                SwapchainBacking::OpenGl { images }
            } else if session.virtual_swapchains {
                let mut imgs = Vec::with_capacity(3);
                let bpp = bytes_per_pixel(vk_format);
                for slot_i in 0..3_u64 {
                    let image_id = if !is_depth && session.ipc.has_frame_sink() {
                        let id = session.alloc_ipc_image_id();
                        let fd = xr_try!(create_virtual_image_fd()
                            .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
                        let reg = RegisterImageMsg {
                            image_id: id,
                            width: info.width,
                            height: info.height,
                            vk_format: vk_format.as_raw() as u32,
                            sample_count: 1,
                            drm_modifier: DRM_FORMAT_MOD_LINEAR,
                            plane_count: 1,
                            offsets: [0; 4],
                            strides: [info.width.saturating_mul(bpp), 0, 0, 0],
                            mem_size: u64::from(info.width)
                                .saturating_mul(u64::from(info.height))
                                .saturating_mul(u64::from(bpp)),
                        };
                        session.ipc.enqueue_frame(FrameWorkItem::RegisterImage {
                            msg: reg,
                            dmabuf_fd: fd,
                        });
                        id
                    } else {
                        0
                    };
                    imgs.push(VirtualSwapchainImage {
                        handle: 0x1000_0000_u64 + (index as u64) * 16 + slot_i + 1,
                        image_id,
                    });
                }
                let Ok(images) = <[VirtualSwapchainImage; 3]>::try_from(imgs) else {
                    return xr::Result::ERROR_RUNTIME_FAILURE;
                };
                SwapchainBacking::Virtual { images }
            } else {
                let mut direct_dmabuf: Option<SwapchainBacking> = None;
                if !is_depth
                    && session.ipc.has_frame_sink()
                    && info.array_size == 1
                    && info.sample_count == 1
                    && session
                        .vk_export
                        .as_ref()
                        .is_some_and(VulkanSwapchainContext::has_dmabuf_ext)
                {
                    let ids = [
                        session.alloc_ipc_image_id(),
                        session.alloc_ipc_image_id(),
                        session.alloc_ipc_image_id(),
                    ];
                    if let Some(vk_ctx) = session.vk_export.as_ref() {
                        let mut created: Vec<DmabufSwapchainImage> = Vec::with_capacity(3);
                        let mut regs: Vec<(RegisterImageMsg, OwnedFd)> = Vec::with_capacity(3);
                        let mut all_ok = true;
                        for id in ids {
                            match vk_ctx.create_dmabuf_swapchain_image(
                                id,
                                info.width,
                                info.height,
                                vk_format,
                                vk_usage,
                            ) {
                                Ok((img, reg, fd)) => {
                                    created.push(img);
                                    regs.push((reg, fd));
                                }
                                Err(_) => {
                                    for img in created.drain(..) {
                                        vk_ctx.destroy_dmabuf_image(img);
                                    }
                                    regs.clear();
                                    all_ok = false;
                                    break;
                                }
                            }
                        }
                        if all_ok {
                            for (msg, dmabuf_fd) in regs {
                                session
                                    .ipc
                                    .enqueue_frame(FrameWorkItem::RegisterImage { msg, dmabuf_fd });
                            }
                            if let Ok(images) = <[DmabufSwapchainImage; 3]>::try_from(created) {
                                direct_dmabuf = Some(SwapchainBacking::DirectDmabuf { images });
                            }
                        }
                    }
                }

                if let Some(backing) = direct_dmabuf {
                    backing
                } else if !is_depth
                    && !session.ipc.has_frame_sink()
                    && info.format == vk::Format::R8G8B8A8_UNORM.as_raw() as i64
                    && info.sample_count == 1
                    && session.graphics.is_some()
                {
                    let Some(device) = session.graphics.clone() else {
                        return xr::Result::ERROR_RUNTIME_FAILURE;
                    };
                    let images = xr_try!((|| {
                        let images = [
                            device.create_rgba_image(info.width, info.height, info.array_size)?,
                            device.create_rgba_image(info.width, info.height, info.array_size)?,
                            device.create_rgba_image(info.width, info.height, info.array_size)?,
                        ];
                        for image in &images {
                            device.initialize_source(
                                image,
                                &[[0.0, 0.0, 0.0, 1.0]; 2][..info.array_size as usize],
                            )?;
                        }
                        Ok::<_, snail_gpu::GpuError>(images)
                    })()
                    .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
                    if session.capture.is_none() {
                        session.capture = Some(Arc::new(Mutex::new(xr_try!(CapturePool::new(
                            &device,
                            info.width,
                            info.height
                        )
                        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)))));
                    }
                    SwapchainBacking::LabGpu { images }
                } else if let Some(vk_ctx) = session.vk_export.as_ref() {
                    let mut created: Vec<(vk::Image, vk::DeviceMemory)> = Vec::with_capacity(3);
                    for _ in 0..3 {
                        match vk_ctx.create_standard_vk_image(
                            info.width,
                            info.height,
                            info.array_size,
                            vk_samples,
                            vk_format,
                            vk_usage,
                        ) {
                            Ok(pair) => created.push(pair),
                            Err(_) => {
                                for (img, mem) in created {
                                    vk_ctx.destroy_standard_image(img, mem);
                                }
                                return xr::Result::ERROR_RUNTIME_FAILURE;
                            }
                        }
                    }
                    let Ok(images) = <[(vk::Image, vk::DeviceMemory); 3]>::try_from(created) else {
                        return xr::Result::ERROR_RUNTIME_FAILURE;
                    };
                    SwapchainBacking::VulkanStandard { images }
                } else {
                    return xr::Result::ERROR_FEATURE_UNSUPPORTED;
                }
            }
        };

    let id = xr_try!(state.handle());
    xr_try!(state.session(handle)).swapchains[index] = Some(SwapchainData {
        handle: id,
        width: info.width,
        height: info.height,
        array_size: info.array_size,
        sample_count: info.sample_count,
        vk_format,
        is_depth,
        backing,
        order: ImageOrder::default(),
    });
    // SAFETY: output belongs to caller; ID is not a dereferenceable native pointer.
    unsafe {
        *output = xr::Swapchain::from_raw(id);
    }
    xr::Result::SUCCESS
}

pub(crate) fn chain(
    session: &mut SessionData,
    handle: xr::Swapchain,
) -> Result<&mut SwapchainData, xr::Result> {
    session
        .swapchains
        .iter_mut()
        .flatten()
        .find(|chain| chain.handle == handle.into_raw())
        .ok_or(xr::Result::ERROR_HANDLE_INVALID)
}

pub(super) unsafe extern "system" fn destroy_swapchain(handle: xr::Swapchain) -> xr::Result {
    let mut state = xr_try!(locked());
    let Some(session) = state.session.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let Some(index) = session.swapchains.iter().position(|value| {
        value
            .as_ref()
            .is_some_and(|chain| chain.handle == handle.into_raw())
    }) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.swapchains[index]
        .as_ref()
        .is_some_and(|chain| chain.order.has_app_leases())
    {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    if let Some(graphics) = &session.graphics {
        xr_try!(graphics
            .quiesce_lifecycle()
            .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
    }
    if let Some(removed) = session.swapchains[index].take() {
        release_swapchain_resources(removed, session.vk_export.as_ref(), &session.ipc);
    }
    if session.swapchains.iter().all(Option::is_none) {
        session.capture = None;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn swapchain_images(
    handle: xr::Swapchain,
    capacity: u32,
    count: *mut u32,
    output: *mut xr::SwapchainImageBaseHeader,
) -> xr::Result {
    let mut state = xr_try!(locked());
    let Some(session) = state.session.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let chain = xr_try!(chain(session, handle));
    if count.is_null() || capacity > 0 && output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: count is writable; Vulkan output array has caller-initialized tags.
    unsafe {
        *count = 3;
    }
    if capacity == 0 {
        return xr::Result::SUCCESS;
    }
    if capacity < 3 {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }
    if let SwapchainBacking::OpenGl { images } = &chain.backing {
        for (index, img) in images.iter().enumerate() {
            // SAFETY: OpenGL binding requires `XrSwapchainImageOpenGLKHR`.
            let target = unsafe { &mut *output.cast::<xr::SwapchainImageOpenGLKHR>().add(index) };
            if target.ty != xr::SwapchainImageOpenGLKHR::TYPE || !target.next.is_null() {
                return xr::Result::ERROR_VALIDATION_FAILURE;
            }
            target.image = img.gl_texture;
        }
        return xr::Result::SUCCESS;
    }
    let raw_handles: [u64; 3] = match &chain.backing {
        SwapchainBacking::DirectDmabuf { images } => {
            std::array::from_fn(|i| images[i].image.as_raw())
        }
        SwapchainBacking::VulkanStandard { images } => {
            std::array::from_fn(|i| images[i].0.as_raw())
        }
        SwapchainBacking::LabGpu { images } => std::array::from_fn(|i| images[i].handle().as_raw()),
        SwapchainBacking::Virtual { images } => std::array::from_fn(|i| images[i].handle),
        SwapchainBacking::OpenGl { .. } => unreachable!(),
    };
    for (index, raw_image) in raw_handles.into_iter().enumerate() {
        // SAFETY: Vulkan binding requires `XrSwapchainImageVulkanKHR` (alias of `Vulkan2KHR`).
        let target = unsafe { &mut *output.cast::<xr::SwapchainImageVulkanKHR>().add(index) };
        if target.ty != xr::SwapchainImageVulkanKHR::TYPE || !target.next.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        target.image = raw_image;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn acquire_image(
    handle: xr::Swapchain,
    info: *const xr::SwapchainImageAcquireInfo,
    output: *mut u32,
) -> xr::Result {
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if !info.is_null() {
        // SAFETY: nonnull optional acquire input is readable.
        let info = unsafe { &*info };
        if info.ty != xr::SwapchainImageAcquireInfo::TYPE || !info.next.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
    }
    let mut state = xr_try!(locked());
    let Some(session) = state.session.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let Some(index) = session.swapchains.iter().position(|value| {
        value
            .as_ref()
            .is_some_and(|chain| chain.handle == handle.into_raw())
    }) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };

    let mut busy = [false; 3];
    if let Some(chain) = session.swapchains[index].as_ref() {
        match &chain.backing {
            SwapchainBacking::DirectDmabuf { images } => {
                if let Some(vk_ctx) = session.vk_export.as_ref() {
                    for (i, img) in images.iter().enumerate() {
                        busy[i] = vk_ctx.is_fence_busy(img.fence);
                    }
                }
            }
            SwapchainBacking::LabGpu { images } => {
                if let Some(capture) = session.capture.as_ref() {
                    let mut capture = xr_try!(capture
                        .try_lock()
                        .map_err(|_| xr::Result::ERROR_LIMIT_REACHED));
                    for (i, image) in images.iter().enumerate() {
                        busy[i] = xr_try!(capture
                            .source_busy(image)
                            .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
                    }
                }
            }
            SwapchainBacking::VulkanStandard { .. }
            | SwapchainBacking::OpenGl { .. }
            | SwapchainBacking::Virtual { .. } => {}
        }
    }

    let Some(chain) = session.swapchains[index].as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let Some(acquired) = chain.order.acquire(busy) else {
        return xr::Result::ERROR_LIMIT_REACHED;
    };
    // SAFETY: caller's index output is valid; source is not runtime GPU-owned.
    unsafe {
        *output = acquired as u32;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn wait_image(
    handle: xr::Swapchain,
    info: *const xr::SwapchainImageWaitInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides readable wait parameters.
    let info = unsafe { &*info };
    if info.ty != xr::SwapchainImageWaitInfo::TYPE
        || !info.next.is_null()
        || info.timeout.as_nanos() < 0
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    let Some(session) = state.session.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if xr_try!(chain(session, handle)).order.wait().is_none() {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn release_image(
    handle: xr::Swapchain,
    info: *const xr::SwapchainImageReleaseInfo,
) -> xr::Result {
    if !info.is_null() {
        // SAFETY: nonnull optional release input is readable.
        let info = unsafe { &*info };
        if info.ty != xr::SwapchainImageReleaseInfo::TYPE || !info.next.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
    }
    let mut state = xr_try!(locked());
    let Some(session) = state.session.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if xr_try!(chain(session, handle)).order.release().is_none() {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    xr::Result::SUCCESS
}
