//! Shared GPU-to-GPU Vulkan DMA-BUF + `SYNC_FD` export primitives and LRU copy/resolve
//! slot pool used by both native PCVR runtimes (`snail-vrclient` for OpenVR and
//! `snail-openxr-provider` for OpenXR).
//!
//! All handles (`VkInstance`, `VkPhysicalDevice`, `VkDevice`, `VkQueue`) are borrowed
//! from the hosting VR application; this crate never owns or destroys the app's Vulkan
//! device and never reads pixels back to CPU memory.

use std::ffi::CStr;
use std::os::fd::{FromRawFd, OwnedFd};

use ash::{vk, vk::Handle};
use snail_local_ipc::{RegisterImageMsg, UnregisterImageMsg};

pub const DRM_FORMAT_MOD_LINEAR: u64 = 0;
pub const DRM_FORMAT_MOD_INVALID: u64 = u64::MAX;

const MAX_MAIN_EXPORT_SLOTS: usize = 8;
/// A loading screen holds a six-face sky plus its panels (VRChat: four) at the same time. The
/// server keeps 32 images, eyes included.
pub const MAX_AUX_EXPORT_SLOTS: usize = 16;
/// Auxiliary `owner_key` threshold separating protected skybox faces (`< 100`) from overlays.
pub const AUX_OWNER_OVERLAY_BASE: u64 = 100;

/// Slot to drop from a full pool, given `(owner_key, last_used_tick)` of each. Losing one sky
/// face loses the whole sky, so auxiliary slots go in this order: copies their owner has already
/// replaced, then overlays, then sky faces; the least recently used first.
fn eviction_victim(slots: &[(u64, u64)], aux: bool) -> usize {
    let rank = |&(owner, tick): &(u64, u64)| {
        if !aux || slots.iter().any(|&(o, t)| o == owner && t > tick) {
            0
        } else if owner >= AUX_OWNER_OVERLAY_BASE {
            1
        } else {
            2
        }
    };
    slots
        .iter()
        .enumerate()
        .min_by_key(|(_, s)| (rank(s), s.1))
        .map_or(0, |(i, _)| i)
}

/// Required Vulkan instance extensions advertised to both OpenVR and OpenXR applications.
/// Must be non-empty because Proton/DXVK splits the instance extension registry string.
pub const REQUIRED_INSTANCE_EXTENSIONS: &str =
    "VK_KHR_get_physical_device_properties2 VK_KHR_external_memory_capabilities VK_KHR_external_semaphore_capabilities";

/// Required Vulkan device extensions on native Linux (zero-copy DMA-BUF + DRM modifiers + sync_fd).
/// `VK_EXT_image_drm_format_modifier` requires `VK_KHR_image_format_list` on Vulkan 1.1.
pub const REQUIRED_DEVICE_EXTENSIONS_NATIVE: &str =
    "VK_KHR_external_memory_fd VK_EXT_external_memory_dma_buf VK_KHR_image_format_list VK_EXT_image_drm_format_modifier VK_KHR_external_semaphore_fd";

/// Proton/Wine-safe device extensions (`winevulkan.dll` rejects Linux-only DMA-BUF/DRM names).
pub const REQUIRED_DEVICE_EXTENSIONS_PROTON: &str =
    "VK_KHR_external_memory_fd VK_KHR_external_semaphore_fd";

/// Detects whether the current game process is running under Proton / Wine.
pub fn is_proton_environment() -> bool {
    std::env::var_os("PROTON_VR_RUNTIME").is_some()
        || std::env::var_os("WINELOADERNOEXEC").is_some()
        || std::env::var_os("WINEPREFIX").is_some()
}

/// Returns the appropriate space-separated Vulkan device extension list for native Linux vs Proton.
pub fn required_device_extensions() -> &'static str {
    if is_proton_environment() {
        REQUIRED_DEVICE_EXTENSIONS_PROTON
    } else {
        REQUIRED_DEVICE_EXTENSIONS_NATIVE
    }
}

/// Bytes per pixel for color formats accepted by the SnailXR compositor pipeline.
pub fn bytes_per_pixel(fmt: vk::Format) -> u32 {
    match fmt {
        vk::Format::R16G16B16A16_SFLOAT => 8,
        _ => 4,
    }
}

/// Enumerates Vulkan device extension names supported by `physical`.
pub fn enumerate_device_extensions(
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

/// Pure physical-device selection policy aligned with `snail_gpu::select_hardware`.
/// Filters to hardware (`DISCRETE_GPU` / `INTEGRATED_GPU`), honors `SNAILXR_GPU_INDEX`
/// (into the hardware list) and `SNAILXR_GPU_VENDOR` (hex vendor ID), and otherwise
/// prefers discrete GPUs over integrated ones so games and `snail-server` agree on
/// the same GPU on hybrid laptops.
pub fn pick_physical_device_index(
    devices: &[(vk::PhysicalDeviceType, u32)],
    gpu_index_env: Option<&str>,
    gpu_vendor_env: Option<&str>,
) -> Option<usize> {
    let mut hw: Vec<(usize, vk::PhysicalDeviceType, u32)> = devices
        .iter()
        .enumerate()
        .filter_map(|(orig_idx, &(device_type, vendor_id))| {
            matches!(
                device_type,
                vk::PhysicalDeviceType::DISCRETE_GPU | vk::PhysicalDeviceType::INTEGRATED_GPU
            )
            .then_some((orig_idx, device_type, vendor_id))
        })
        .collect();
    if let Some(idx) = gpu_index_env.and_then(|v| v.trim().parse::<usize>().ok()) {
        if let Some(&(orig_idx, _, _)) = hw.get(idx) {
            return Some(orig_idx);
        }
    }
    if let Some(vendor_str) = gpu_vendor_env {
        let trimmed = vendor_str
            .trim()
            .trim_start_matches("0x")
            .trim_start_matches("0X");
        if let Ok(vendor_id) = u32::from_str_radix(trimmed, 16) {
            if let Some(&(orig_idx, _, _)) = hw.iter().find(|&&(_, _, v)| v == vendor_id) {
                return Some(orig_idx);
            }
        }
    }
    hw.sort_by_key(|&(_, device_type, _)| match device_type {
        vk::PhysicalDeviceType::DISCRETE_GPU => 0_u8,
        vk::PhysicalDeviceType::INTEGRATED_GPU => 1_u8,
        _ => 2_u8,
    });
    hw.into_iter().map(|(orig_idx, _, _)| orig_idx).next()
}

/// Selects the preferred hardware `VkPhysicalDevice` on a borrowed `VkInstance`.
///
/// # Safety
/// Caller guarantees `vk_instance` is a valid, live `VkInstance` handle.
pub unsafe fn select_physical_device(vk_instance: vk::Instance) -> Option<vk::PhysicalDevice> {
    if vk_instance == vk::Instance::null() {
        return None;
    }
    let entry = unsafe { ash::Entry::load() }.ok()?;
    let instance = unsafe { ash::Instance::load(entry.static_fn(), vk_instance) };
    let devices = unsafe { instance.enumerate_physical_devices() }.ok()?;
    let meta: Vec<(vk::PhysicalDeviceType, u32)> = devices
        .iter()
        .map(|&pd| {
            let props = unsafe { instance.get_physical_device_properties(pd) };
            (props.device_type, props.vendor_id)
        })
        .collect();
    let idx_env = std::env::var("SNAILXR_GPU_INDEX").ok();
    let vendor_env = std::env::var("SNAILXR_GPU_VENDOR").ok();
    pick_physical_device_index(&meta, idx_env.as_deref(), vendor_env.as_deref()).map(|i| devices[i])
}

/// One DMA-BUF-exportable color `VkImage` along with its per-image submission
/// and `SYNC_FD` handoff primitives.
pub struct DmabufImage {
    pub image: vk::Image,
    pub memory: vk::DeviceMemory,
    pub image_id: u64,
    pub cmd: vk::CommandBuffer,
    pub fence: vk::Fence,
    pub sync_sem: vk::Semaphore,
}

/// Selects which LRU slot pool a copy/resolve export draws from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExportPoolKind {
    /// Primary stereo eye export pool (clears fresh slots to opaque black).
    Main,
    /// Auxiliary overlay / quad / skybox export pool (pinned by `owner_key`,
    /// clears fresh slots to transparent black).
    Aux,
}

/// Expected layout of `CopyExportRequest::src_image` on entry and exit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SrcLayoutMode {
    /// OpenVR `IVRCompositor::Submit` contract: source is already in `TRANSFER_SRC_OPTIMAL`.
    TransferSrc,
    /// OpenXR §10.1 contract: released swapchain image is in `COLOR_ATTACHMENT_OPTIMAL`,
    /// transitioned to `TRANSFER_SRC_OPTIMAL` for the copy/resolve and restored afterward.
    ColorAttachment,
}

/// Parameters for one GPU-to-GPU copy or MSAA resolve into a DMA-BUF export slot.
#[derive(Clone, Copy, Debug)]
pub struct CopyExportRequest {
    pub pool: ExportPoolKind,
    pub owner_key: u64,
    pub src_image: vk::Image,
    pub src_array_layer: u32,
    pub src_layout: SrcLayoutMode,
    pub width: u32,
    pub height: u32,
    pub sample_count: u32,
    pub format: vk::Format,
    /// When `true`, waits on the copy fence synchronously instead of exporting a `SYNC_FD`.
    pub wait_sync: bool,
}

/// Result of exporting a single layer into `frame.sock` IPC terms.
pub struct ExportOutcome {
    pub image_id: u64,
    pub register: Option<(RegisterImageMsg, OwnedFd)>,
    pub unregisters: Vec<UnregisterImageMsg>,
    pub sync_fd: Option<OwnedFd>,
}

struct ExportSlot {
    image_id: u64,
    width: u32,
    height: u32,
    format: vk::Format,
    last_used_tick: u64,
    owner_key: u64,
    image: vk::Image,
    memory: vk::DeviceMemory,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
    sync_sem: vk::Semaphore,
}

type AcquiredSlot = (
    usize,
    Option<(RegisterImageMsg, OwnedFd)>,
    Vec<UnregisterImageMsg>,
);

struct StagingReadback {
    buffer: vk::Buffer,
    memory: vk::DeviceMemory,
    capacity: u64,
    cmd: vk::CommandBuffer,
    fence: vk::Fence,
}

/// Borrowed app-owned Vulkan device context providing zero-copy DMA-BUF image
/// allocation, direct `SYNC_FD` handoff, and bounded LRU copy/resolve export pools.
pub struct VulkanExportContext {
    _entry: ash::Entry,
    instance: ash::Instance,
    physical: vk::PhysicalDevice,
    device: ash::Device,
    device_raw: u64,
    queue: vk::Queue,
    queue_family: u32,
    mem_props: vk::PhysicalDeviceMemoryProperties,
    ext_mem_fd: ash::khr::external_memory_fd::Device,
    ext_sem_fd: ash::khr::external_semaphore_fd::Device,
    ext_mod: ash::ext::image_drm_format_modifier::Device,
    has_mem_fd_ext: bool,
    has_dmabuf_ext: bool,
    has_drm_mod_ext: bool,
    has_sync_fd_ext: bool,
    cmd_pool: vk::CommandPool,
    main_slots: Vec<ExportSlot>,
    aux_slots: Vec<ExportSlot>,
    staging: Option<StagingReadback>,
    tick: u64,
}

impl Drop for VulkanExportContext {
    fn drop(&mut self) {
        if let Some(st) = self.staging.take() {
            // SAFETY: staging resources belong to this context on borrowed `self.device`.
            unsafe {
                let _ = self.device.wait_for_fences(&[st.fence], true, 500_000_000);
                self.device.destroy_fence(st.fence, None);
                self.device.destroy_buffer(st.buffer, None);
                self.device.free_memory(st.memory, None);
            }
        }
        for slot in self.main_slots.drain(..).chain(self.aux_slots.drain(..)) {
            // SAFETY: caller drops context after stopping submissions; wait each slot fence
            // cleanly rather than calling `device_wait_idle` on a shared app `VkDevice`.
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
        // SAFETY: `cmd_pool` was created by this context on borrowed `self.device`
        // and freeing it implicitly releases all command buffers allocated from it.
        unsafe {
            self.device.destroy_command_pool(self.cmd_pool, None);
        }
    }
}

impl VulkanExportContext {
    /// Constructs a borrowed export context from explicit Vulkan handles (including `VkQueue`).
    ///
    /// # Safety
    /// All borrowed Vulkan handles must be valid and outlive this context.
    pub unsafe fn from_raw_handles(
        vk_instance: vk::Instance,
        physical: vk::PhysicalDevice,
        vk_device: vk::Device,
        queue: vk::Queue,
        queue_family_index: u32,
    ) -> Result<Self, String> {
        if vk_instance == vk::Instance::null()
            || physical == vk::PhysicalDevice::null()
            || vk_device == vk::Device::null()
            || queue == vk::Queue::null()
        {
            return Err("null Vulkan handle".into());
        }
        let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("Vulkan loader: {e}"))?;
        let instance = unsafe { ash::Instance::load(entry.static_fn(), vk_instance) };
        let device = unsafe { ash::Device::load(instance.fp_v1_0(), vk_device) };
        let mem_props = unsafe { instance.get_physical_device_memory_properties(physical) };
        let exts = enumerate_device_extensions(&instance, physical);

        let has_mem_fd_ext = unsafe {
            instance
                .get_device_proc_addr(device.handle(), c"vkGetMemoryFdKHR".as_ptr())
                .is_some()
        };
        let has_dmabuf_ext =
            has_mem_fd_ext && exts.iter().any(|e| e == "VK_EXT_external_memory_dma_buf");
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
            device_raw: vk_device.as_raw(),
            queue,
            queue_family: queue_family_index,
            mem_props,
            ext_mem_fd,
            ext_sem_fd,
            ext_mod,
            has_mem_fd_ext,
            has_dmabuf_ext,
            has_drm_mod_ext,
            has_sync_fd_ext,
            cmd_pool,
            main_slots: Vec::with_capacity(MAX_MAIN_EXPORT_SLOTS),
            aux_slots: Vec::with_capacity(MAX_AUX_EXPORT_SLOTS),
            staging: None,
            tick: 0,
        })
    }

    /// Constructs a borrowed export context by looking up `vkGetDeviceQueue(queue_family_index, queue_index)`.
    ///
    /// # Safety
    /// Borrowed Vulkan handles must be valid and outlive this context.
    pub unsafe fn from_queue_index(
        vk_instance: vk::Instance,
        physical: vk::PhysicalDevice,
        vk_device: vk::Device,
        queue_family_index: u32,
        queue_index: u32,
    ) -> Result<Self, String> {
        if vk_instance == vk::Instance::null()
            || physical == vk::PhysicalDevice::null()
            || vk_device == vk::Device::null()
        {
            return Err("null Vulkan handle".into());
        }
        let entry = unsafe { ash::Entry::load() }.map_err(|e| format!("Vulkan loader: {e}"))?;
        let instance = unsafe { ash::Instance::load(entry.static_fn(), vk_instance) };
        let device = unsafe { ash::Device::load(instance.fp_v1_0(), vk_device) };
        let queue = unsafe { device.get_device_queue(queue_family_index, queue_index) };
        unsafe {
            Self::from_raw_handles(vk_instance, physical, vk_device, queue, queue_family_index)
        }
    }

    /// Whether `vkGetMemoryFdKHR` is available on the borrowed `VkDevice`.
    pub fn has_mem_fd_ext(&self) -> bool {
        self.has_mem_fd_ext
    }

    /// Whether both `VK_EXT_external_memory_dma_buf` and `vkGetMemoryFdKHR` are available.
    pub fn has_dmabuf_ext(&self) -> bool {
        self.has_dmabuf_ext
    }

    /// Returns whether this context wraps the same `VkDevice` and queue family.
    pub fn matches_device(&self, vk_device: vk::Device, queue_family: u32) -> bool {
        self.device_raw == vk_device.as_raw() && self.queue_family == queue_family
    }

    /// Returns `true` while `fence` has not yet signaled on the GPU.
    pub fn is_fence_busy(&self, fence: vk::Fence) -> bool {
        // SAFETY: `fence` belongs to a live image created on `self.device`.
        !unsafe { self.device.get_fence_status(fence) }.unwrap_or(true)
    }

    /// Returns all currently registered `image_id`s across the main and auxiliary copy pools.
    pub fn registered_slot_image_ids(&self) -> Vec<u64> {
        self.main_slots
            .iter()
            .chain(self.aux_slots.iter())
            .map(|s| s.image_id)
            .collect()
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

    fn find_host_visible_memory_type(&self, type_bits: u32) -> Option<u32> {
        let wanted = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        (0..self.mem_props.memory_type_count)
            .find(|&idx| {
                type_bits & (1 << idx) != 0
                    && self.mem_props.memory_types[idx as usize]
                        .property_flags
                        .contains(wanted | vk::MemoryPropertyFlags::HOST_CACHED)
            })
            .or_else(|| {
                (0..self.mem_props.memory_type_count).find(|&idx| {
                    type_bits & (1 << idx) != 0
                        && self.mem_props.memory_types[idx as usize]
                            .property_flags
                            .contains(wanted)
                })
            })
    }

    /// Reads back a 4-byte-per-pixel overlay image (`TRANSFER_SRC_OPTIMAL`) into a tightly
    /// packed top-down RGBA8 buffer via a cached host-visible staging `VkBuffer`.
    ///
    /// Used as a safe fallback for background OpenVR dashboard apps (e.g. D3D11/DXVK apps
    /// that created their `VkDevice` before `VR_Init`) when `vkGetMemoryFdKHR` is absent.
    pub fn readback_rgba(
        &mut self,
        src_image: vk::Image,
        src_array_layer: u32,
        width: u32,
        height: u32,
        format: vk::Format,
    ) -> Result<Vec<u8>, String> {
        if src_image == vk::Image::null() || width == 0 || height == 0 {
            return Err("invalid source image or zero extent".into());
        }
        let swizzle_bgra = match format {
            vk::Format::R8G8B8A8_UNORM | vk::Format::R8G8B8A8_SRGB => false,
            vk::Format::B8G8R8A8_UNORM | vk::Format::B8G8R8A8_SRGB => true,
            other => return Err(format!("unsupported readback VkFormat: {other:?}")),
        };
        let byte_len = u64::from(width)
            .checked_mul(u64::from(height))
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "readback size overflow".to_string())?;
        if byte_len > snail_local_ipc::MAX_RAW_UPLOAD_BYTES {
            return Err("readback image exceeds raw upload limit".into());
        }

        let need_alloc = self
            .staging
            .as_ref()
            .is_none_or(|st| st.capacity < byte_len);
        if need_alloc {
            if let Some(old) = self.staging.take() {
                // SAFETY: wait fence before releasing old staging buffer.
                unsafe {
                    let _ = self.device.wait_for_fences(&[old.fence], true, 500_000_000);
                    self.device.destroy_fence(old.fence, None);
                    self.device.free_command_buffers(self.cmd_pool, &[old.cmd]);
                    self.device.destroy_buffer(old.buffer, None);
                    self.device.free_memory(old.memory, None);
                }
            }
            let buf_info = vk::BufferCreateInfo::default()
                .size(byte_len)
                .usage(vk::BufferUsageFlags::TRANSFER_DST)
                .sharing_mode(vk::SharingMode::EXCLUSIVE);
            // SAFETY: valid buffer creation on borrowed `self.device`.
            let buffer = unsafe { self.device.create_buffer(&buf_info, None) }
                .map_err(|e| format!("create staging buffer: {e:?}"))?;
            let req = unsafe { self.device.get_buffer_memory_requirements(buffer) };
            let Some(mem_type) = self.find_host_visible_memory_type(req.memory_type_bits) else {
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err("no host-visible coherent Vulkan memory type".into());
            };
            let alloc_info = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_type);
            let memory = match unsafe { self.device.allocate_memory(&alloc_info, None) } {
                Ok(m) => m,
                Err(e) => {
                    unsafe { self.device.destroy_buffer(buffer, None) };
                    return Err(format!("allocate staging memory: {e:?}"));
                }
            };
            if let Err(e) = unsafe { self.device.bind_buffer_memory(buffer, memory, 0) } {
                unsafe {
                    self.device.destroy_buffer(buffer, None);
                    self.device.free_memory(memory, None);
                }
                return Err(format!("bind staging buffer: {e:?}"));
            }
            let cmd = match unsafe {
                self.device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(self.cmd_pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )
            } {
                Ok(mut v) => match v.pop() {
                    Some(cb) => cb,
                    None => {
                        unsafe {
                            self.device.destroy_buffer(buffer, None);
                            self.device.free_memory(memory, None);
                        }
                        return Err("alloc staging cmd: empty result".into());
                    }
                },
                Err(e) => {
                    unsafe {
                        self.device.destroy_buffer(buffer, None);
                        self.device.free_memory(memory, None);
                    }
                    return Err(format!("alloc staging cmd: {e:?}"));
                }
            };
            let fence = match unsafe {
                self.device.create_fence(
                    &vk::FenceCreateInfo::default().flags(vk::FenceCreateFlags::SIGNALED),
                    None,
                )
            } {
                Ok(f) => f,
                Err(e) => {
                    unsafe {
                        self.device.free_command_buffers(self.cmd_pool, &[cmd]);
                        self.device.destroy_buffer(buffer, None);
                        self.device.free_memory(memory, None);
                    }
                    return Err(format!("create staging fence: {e:?}"));
                }
            };
            self.staging = Some(StagingReadback {
                buffer,
                memory,
                capacity: byte_len,
                cmd,
                fence,
            });
        }

        let Some(st) = self.staging.as_ref() else {
            return Err("staging readback buffer unavailable".into());
        };
        // SAFETY: staging buffer & sync objects are owned by `self` and waited synchronously below.
        unsafe {
            self.device
                .wait_for_fences(&[st.fence], true, 500_000_000)
                .map_err(|e| format!("wait staging fence: {e:?}"))?;
            self.device
                .reset_fences(&[st.fence])
                .map_err(|e| format!("reset staging fence: {e:?}"))?;
            self.device
                .reset_command_buffer(st.cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| format!("reset staging cmd: {e:?}"))?;
            self.device
                .begin_command_buffer(
                    st.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin staging cmd: {e:?}"))?;
            let region = vk::BufferImageCopy::default()
                .buffer_offset(0)
                .buffer_row_length(0)
                .buffer_image_height(0)
                .image_subresource(
                    vk::ImageSubresourceLayers::default()
                        .aspect_mask(vk::ImageAspectFlags::COLOR)
                        .mip_level(0)
                        .base_array_layer(src_array_layer)
                        .layer_count(1),
                )
                .image_offset(vk::Offset3D { x: 0, y: 0, z: 0 })
                .image_extent(vk::Extent3D {
                    width,
                    height,
                    depth: 1,
                });
            self.device.cmd_copy_image_to_buffer(
                st.cmd,
                src_image,
                vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                st.buffer,
                &[region],
            );
            let mem_barrier = vk::MemoryBarrier::default()
                .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .dst_access_mask(vk::AccessFlags::HOST_READ);
            self.device.cmd_pipeline_barrier(
                st.cmd,
                vk::PipelineStageFlags::TRANSFER,
                vk::PipelineStageFlags::HOST,
                vk::DependencyFlags::empty(),
                &[mem_barrier],
                &[],
                &[],
            );
            self.device
                .end_command_buffer(st.cmd)
                .map_err(|e| format!("end staging cmd: {e:?}"))?;
            let cmds = [st.cmd];
            let submit = vk::SubmitInfo::default().command_buffers(&cmds);
            self.device
                .queue_submit(self.queue, &[submit], st.fence)
                .map_err(|e| format!("submit staging readback: {e:?}"))?;
            self.device
                .wait_for_fences(&[st.fence], true, 1_000_000_000)
                .map_err(|e| format!("wait staging readback: {e:?}"))?;
            let ptr = self
                .device
                .map_memory(st.memory, 0, byte_len, vk::MemoryMapFlags::empty())
                .map_err(|e| format!("map staging memory: {e:?}"))?;
            let src = std::slice::from_raw_parts(ptr.cast::<u8>(), byte_len as usize);
            let mut out = vec![0_u8; byte_len as usize];
            if swizzle_bgra {
                for i in (0..out.len()).step_by(4) {
                    out[i] = src[i + 2];
                    out[i + 1] = src[i + 1];
                    out[i + 2] = src[i];
                    out[i + 3] = src[i + 3];
                }
            } else {
                out.copy_from_slice(src);
            }
            self.device.unmap_memory(st.memory);
            Ok(out)
        }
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
        // SAFETY: first query fills `drm_format_modifier_count`.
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
        // Prefer tiled modifiers over LINEAR (0) first for GPU bandwidth, keeping LINEAR fallback.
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

    /// Allocates a single-layer, single-sample DMA-BUF-exportable color `VkImage`,
    /// binds dedicated `DEVICE_LOCAL` memory, exports its DMA-BUF FD, and allocates
    /// per-image sync primitives.
    pub fn create_dmabuf_image(
        &self,
        image_id: u64,
        width: u32,
        height: u32,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        wanted_modifier_features: vk::FormatFeatureFlags,
    ) -> Result<(DmabufImage, RegisterImageMsg, OwnedFd), String> {
        if !self.has_mem_fd_ext {
            return Err("vkGetMemoryFdKHR unavailable on VkDevice".into());
        }
        let mods = self.candidate_single_plane_modifiers(format, wanted_modifier_features);
        let use_mod_list = !mods.is_empty();

        let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
            .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
        let mut mod_list_info =
            vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&mods);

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

        // SAFETY: `info` and chained stack structs remain valid across `create_image`.
        let image = unsafe { self.device.create_image(&info, None) }
            .map_err(|e| format!("create DMA-BUF VkImage: {e:?}"))?;
        let req = unsafe { self.device.get_image_memory_requirements(image) };
        let Some(mem_type) = self.find_memory_type(req.memory_type_bits) else {
            unsafe { self.device.destroy_image(image, None) };
            return Err("no suitable Vulkan memory type for DMA-BUF image".into());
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
                return Err(format!("allocate DMA-BUF memory: {e:?}"));
            }
        };

        if let Err(e) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("bind DMA-BUF image: {e:?}"));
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
            DmabufImage {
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

    /// Destroys a `DmabufImage` and cleanly returns its command buffer to `self.cmd_pool`.
    pub fn destroy_dmabuf_image(&self, img: DmabufImage) {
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

    fn destroy_slot(&self, slot: ExportSlot) {
        self.destroy_dmabuf_image(DmabufImage {
            image: slot.image,
            memory: slot.memory,
            image_id: slot.image_id,
            cmd: slot.cmd,
            fence: slot.fence,
            sync_sem: slot.sync_sem,
        });
    }

    /// Allocates a standard non-exportable Vulkan image (for multiview, MSAA, depth,
    /// mutable formats, or non-DMA-BUF fallback swapchains).
    #[allow(clippy::too_many_arguments)]
    pub fn create_standard_image(
        &self,
        width: u32,
        height: u32,
        array_size: u32,
        sample_count: vk::SampleCountFlags,
        format: vk::Format,
        usage: vk::ImageUsageFlags,
        mutable_format: bool,
    ) -> Result<(vk::Image, vk::DeviceMemory), String> {
        let mut flags = vk::ImageCreateFlags::empty();
        if mutable_format {
            flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
        }
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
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
            .usage(usage)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: valid `vk::ImageCreateInfo` on borrowed `self.device`.
        let image = unsafe { self.device.create_image(&info, None) }
            .map_err(|e| format!("create standard VkImage: {e:?}"))?;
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
                return Err(format!("allocate standard memory: {e:?}"));
            }
        };
        if let Err(e) = unsafe { self.device.bind_image_memory(image, memory, 0) } {
            unsafe {
                self.device.destroy_image(image, None);
                self.device.free_memory(memory, None);
            }
            return Err(format!("bind standard image: {e:?}"));
        }
        Ok((image, memory))
    }

    /// Destroys a standard non-exportable image and frees its device memory.
    pub fn destroy_standard_image(&self, image: vk::Image, memory: vk::DeviceMemory) {
        // SAFETY: app guarantees no active GPU work after releasing swapchain leases.
        unsafe {
            self.device.destroy_image(image, None);
            self.device.free_memory(memory, None);
        }
    }

    /// Zero-copy handoff for a released direct DMA-BUF swapchain image:
    /// transitions `COLOR_ATTACHMENT_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` and
    /// exports a `SYNC_FD` semaphore for `snail-server` to wait on GPU-side.
    pub fn export_direct_dmabuf_sync(&self, img: &DmabufImage) -> Result<Option<OwnedFd>, String> {
        // SAFETY: app released the swapchain image and owns queue synchronization during submission.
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

    /// Releases any auxiliary export slot pinned by `owner_key` and returns `UnregisterImageMsg`.
    pub fn clear_aux_owner(&mut self, owner_key: u64) -> Option<UnregisterImageMsg> {
        let pos = self
            .aux_slots
            .iter()
            .position(|s| s.owner_key == owner_key)?;
        let old = self.aux_slots.swap_remove(pos);
        let id = old.image_id;
        self.destroy_slot(old);
        Some(UnregisterImageMsg { image_id: id })
    }

    /// Copies or resolves one source image layer into a DMA-BUF export slot from
    /// `req.pool`, recording GPU layout transitions and exporting a `SYNC_FD`
    /// semaphore (or waiting on the copy fence when `req.wait_sync` is set or
    /// `VK_KHR_external_semaphore_fd` is unavailable).
    pub fn export_copy(
        &mut self,
        req: CopyExportRequest,
        alloc_id: impl FnOnce() -> u64,
    ) -> Result<ExportOutcome, String> {
        if req.src_image == vk::Image::null() || req.width == 0 || req.height == 0 {
            return Err("invalid Vulkan source image or zero extent".into());
        }
        let into_aux = req.pool == ExportPoolKind::Aux;
        let (slot_idx, reg, unregisters) = self.acquire_slot(
            into_aux,
            req.owner_key,
            req.width,
            req.height,
            req.format,
            alloc_id,
        )?;
        let slot = if into_aux {
            &self.aux_slots[slot_idx]
        } else {
            &self.main_slots[slot_idx]
        };

        // SAFETY: `slot.fence` was waited during `acquire_slot`; queue execution belongs
        // to the render thread submitting this frame or overlay.
        unsafe {
            self.device
                .reset_fences(&[slot.fence])
                .map_err(|e| format!("reset fence: {e:?}"))?;
            self.device
                .reset_command_buffer(slot.cmd, vk::CommandBufferResetFlags::empty())
                .map_err(|e| format!("reset cmd: {e:?}"))?;
            self.device
                .begin_command_buffer(
                    slot.cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin cmd: {e:?}"))?;

            let dst_sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .layer_count(1);
            let src_sub = vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(1)
                .base_array_layer(req.src_array_layer)
                .layer_count(1);
            let dst_to_transfer = vk::ImageMemoryBarrier::default()
                .image(slot.image)
                .old_layout(vk::ImageLayout::UNDEFINED)
                .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                .src_access_mask(vk::AccessFlags::empty())
                .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                .subresource_range(dst_sub);

            match req.src_layout {
                SrcLayoutMode::TransferSrc => {
                    self.device.cmd_pipeline_barrier(
                        slot.cmd,
                        vk::PipelineStageFlags::TOP_OF_PIPE,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[dst_to_transfer],
                    );
                }
                SrcLayoutMode::ColorAttachment => {
                    let src_to_transfer = vk::ImageMemoryBarrier::default()
                        .image(req.src_image)
                        .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .src_access_mask(vk::AccessFlags::COLOR_ATTACHMENT_WRITE)
                        .dst_access_mask(vk::AccessFlags::TRANSFER_READ)
                        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                        .subresource_range(src_sub);
                    self.device.cmd_pipeline_barrier(
                        slot.cmd,
                        vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[src_to_transfer, dst_to_transfer],
                    );
                }
            }

            // A freshly created export slot starts as uninitialised VRAM (grey on screen).
            // Clear it before the first copy so uncovered regions or partial copies are
            // clean black (opaque for main eyes, transparent for aux overlays, MB-3).
            if reg.is_some() {
                let clear_color = vk::ClearColorValue {
                    float32: [0.0, 0.0, 0.0, if into_aux { 0.0 } else { 1.0 }],
                };
                self.device.cmd_clear_color_image(
                    slot.cmd,
                    slot.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &clear_color,
                    &[dst_sub],
                );
                let clear_to_copy = vk::MemoryBarrier::default()
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
                self.device.cmd_pipeline_barrier(
                    slot.cmd,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[clear_to_copy],
                    &[],
                    &[],
                );
            }

            let src_layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(0)
                .base_array_layer(req.src_array_layer)
                .layer_count(1);
            let dst_layers = vk::ImageSubresourceLayers::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .mip_level(0)
                .base_array_layer(0)
                .layer_count(1);
            let extent = vk::Extent3D {
                width: req.width,
                height: req.height,
                depth: 1,
            };
            if req.sample_count > 1 {
                let region = vk::ImageResolve::default()
                    .src_subresource(src_layers)
                    .dst_subresource(dst_layers)
                    .extent(extent);
                self.device.cmd_resolve_image(
                    slot.cmd,
                    req.src_image,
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
                    req.src_image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    slot.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[region],
                );
            }

            if req.src_layout == SrcLayoutMode::ColorAttachment {
                let src_restore = vk::ImageMemoryBarrier::default()
                    .image(req.src_image)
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
            }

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
                .map_err(|e| format!("end cmd: {e:?}"))?;

            let cmds = [slot.cmd];
            let sems = [slot.sync_sem];
            let mut submit = vk::SubmitInfo::default().command_buffers(&cmds);
            if self.has_sync_fd_ext && !req.wait_sync {
                submit = submit.signal_semaphores(&sems);
            }
            self.device
                .queue_submit(self.queue, &[submit], slot.fence)
                .map_err(|e| format!("queue submit: {e:?}"))?;

            let sync_fd = if self.has_sync_fd_ext && !req.wait_sync {
                let fd_info = vk::SemaphoreGetFdInfoKHR::default()
                    .semaphore(slot.sync_sem)
                    .handle_type(vk::ExternalSemaphoreHandleTypeFlags::SYNC_FD);
                let raw = self
                    .ext_sem_fd
                    .get_semaphore_fd(&fd_info)
                    .map_err(|e| format!("get semaphore sync_fd: {e:?}"))?;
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
                    .map_err(|e| format!("wait slot fence without sync_fd: {e:?}"))?;
            }

            Ok(ExportOutcome {
                image_id: slot.image_id,
                register: reg,
                unregisters,
                sync_fd,
            })
        }
    }

    fn acquire_slot(
        &mut self,
        into_aux: bool,
        owner_key: u64,
        width: u32,
        height: u32,
        format: vk::Format,
        alloc_id: impl FnOnce() -> u64,
    ) -> Result<AcquiredSlot, String> {
        self.tick = self.tick.wrapping_add(1).max(1);
        let tick = self.tick;
        let cap = if into_aux {
            MAX_AUX_EXPORT_SLOTS
        } else {
            MAX_MAIN_EXPORT_SLOTS
        };

        let mut best: Option<(usize, u64)> = None;
        {
            let pool = if into_aux {
                &self.aux_slots
            } else {
                &self.main_slots
            };
            for (idx, s) in pool.iter().enumerate() {
                if s.width == width && s.height == height && s.format == format {
                    if into_aux && s.owner_key != owner_key {
                        continue;
                    }
                    // SAFETY: fence belongs to live slot.
                    let signaled =
                        unsafe { self.device.get_fence_status(s.fence) }.unwrap_or(false);
                    if signaled
                        && (s.owner_key == owner_key || (!into_aux && s.owner_key == u64::MAX))
                    {
                        best = Some((idx, s.last_used_tick));
                        break;
                    }
                    if !into_aux
                        && best.is_none_or(|(_, old_t)| s.last_used_tick < old_t)
                        && s.owner_key != (owner_key ^ 1)
                    {
                        best = Some((idx, s.last_used_tick));
                    }
                }
            }
        }

        if let Some((idx, _)) = best {
            let fence = if into_aux {
                self.aux_slots[idx].fence
            } else {
                self.main_slots[idx].fence
            };
            // SAFETY: ensure prior GPU copy on this pool slot finished before reuse.
            unsafe {
                self.device
                    .wait_for_fences(&[fence], true, 1_000_000_000)
                    .map_err(|e| format!("wait slot fence: {e:?}"))?;
            }
            let slot = if into_aux {
                &mut self.aux_slots[idx]
            } else {
                &mut self.main_slots[idx]
            };
            slot.last_used_tick = tick;
            slot.owner_key = owner_key;
            return Ok((idx, None, Vec::new()));
        }

        let mut unregisters = Vec::new();
        let evicted = {
            let pool = if into_aux {
                &mut self.aux_slots
            } else {
                &mut self.main_slots
            };
            if pool.len() >= cap {
                let used: Vec<_> = pool
                    .iter()
                    .map(|s| (s.owner_key, s.last_used_tick))
                    .collect();
                Some(pool.swap_remove(eviction_victim(&used, into_aux)))
            } else {
                None
            }
        };
        if let Some(old) = evicted {
            unregisters.push(UnregisterImageMsg {
                image_id: old.image_id,
            });
            self.destroy_slot(old);
        }

        let image_id = alloc_id();
        let (dmabuf_img, msg, dmabuf_fd) = self.create_dmabuf_image(
            image_id,
            width,
            height,
            format,
            vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED,
            vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::TRANSFER_DST,
        )?;
        let slot = ExportSlot {
            image_id,
            width,
            height,
            format,
            last_used_tick: tick,
            owner_key,
            image: dmabuf_img.image,
            memory: dmabuf_img.memory,
            cmd: dmabuf_img.cmd,
            fence: dmabuf_img.fence,
            sync_sem: dmabuf_img.sync_sem,
        };
        let pool = if into_aux {
            &mut self.aux_slots
        } else {
            &mut self.main_slots
        };
        let idx = pool.len();
        pool.push(slot);
        Ok((idx, Some((msg, dmabuf_fd)), unregisters))
    }
}

#[cfg(test)]
mod tests {
    use ash::vk::{self, PhysicalDeviceType as T};

    use super::{
        bytes_per_pixel, eviction_victim, pick_physical_device_index, AUX_OWNER_OVERLAY_BASE,
        MAX_AUX_EXPORT_SLOTS, REQUIRED_DEVICE_EXTENSIONS_NATIVE, REQUIRED_DEVICE_EXTENSIONS_PROTON,
    };

    #[test]
    fn overlays_never_push_out_a_sky_face() {
        const SKY: u64 = 10;
        const OV: u64 = AUX_OWNER_OVERLAY_BASE;
        let mut slots: Vec<(u64, u64)> = (0..6).map(|i| (SKY + i, 1 + i)).collect();
        slots.extend([(OV + 1, 10), (OV + 2, 11)]);
        assert_eq!(
            eviction_victim(&slots, true),
            6,
            "oldest overlay, not the older sky"
        );
        slots.push((OV + 2, 12));
        assert_eq!(
            eviction_victim(&slots, true),
            7,
            "a replaced copy goes first"
        );
        assert_eq!(eviction_victim(&slots[..6], true), 0);
        assert_eq!(
            eviction_victim(&[(1, 5), (0, 4)], false),
            1,
            "eyes: plain LRU"
        );
        // VRChat's loading screen fits whole: six faces and four panels, one of each replaced.
        const { assert!(MAX_AUX_EXPORT_SLOTS >= 6 + 4 * 2) };
    }

    #[test]
    fn physical_device_selection_matches_snail_server_policy() {
        let hybrid = [
            (T::CPU, 0x10005),
            (T::INTEGRATED_GPU, 0x8086),
            (T::DISCRETE_GPU, 0x10DE),
        ];
        assert_eq!(pick_physical_device_index(&hybrid, None, None), Some(2));
        assert_eq!(
            pick_physical_device_index(&hybrid, Some("0"), None),
            Some(1)
        );
        assert_eq!(
            pick_physical_device_index(&hybrid, Some("1"), None),
            Some(2)
        );
        assert_eq!(
            pick_physical_device_index(&hybrid, None, Some("0x8086")),
            Some(1)
        );
        assert_eq!(
            pick_physical_device_index(&hybrid, None, Some("10de")),
            Some(2)
        );
        assert_eq!(
            pick_physical_device_index(&[(T::CPU, 0x10005)], None, None),
            None
        );
    }

    #[test]
    fn native_device_extensions_include_image_format_list_but_proton_does_not() {
        assert!(REQUIRED_DEVICE_EXTENSIONS_NATIVE.contains("VK_KHR_image_format_list"));
        assert!(REQUIRED_DEVICE_EXTENSIONS_NATIVE.contains("VK_EXT_image_drm_format_modifier"));
        assert!(!REQUIRED_DEVICE_EXTENSIONS_PROTON.contains("VK_EXT_image_drm_format_modifier"));
        assert!(!REQUIRED_DEVICE_EXTENSIONS_PROTON.contains("VK_KHR_image_format_list"));
    }

    #[test]
    fn bytes_per_pixel_handles_hdr_and_rgba8() {
        assert_eq!(bytes_per_pixel(vk::Format::R16G16B16A16_SFLOAT), 8);
        assert_eq!(bytes_per_pixel(vk::Format::R8G8B8A8_SRGB), 4);
        assert_eq!(bytes_per_pixel(vk::Format::B8G8R8A8_UNORM), 4);
    }
}
