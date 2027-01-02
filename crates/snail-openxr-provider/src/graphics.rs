//! Vulkan graphics enablement (`XR_KHR_vulkan_enable` + `XR_KHR_vulkan_enable2`),
//! swapchain allocation (direct DMA-BUF zero-copy, multiview/MSAA copy pool,
//! borrowed lab GPU fallback, and virtual `memfd` headless test swapchains).

use std::ffi::{c_char, CStr, CString};
use std::os::fd::OwnedFd;

use ash::vk;
use snail_local_ipc::{RegisterImageMsg, UnregisterImageMsg};
use snail_vk_export::{
    bytes_per_pixel, enumerate_device_extensions, required_device_extensions, CopyExportRequest,
    DmabufImage, ExportOutcome, ExportPoolKind, SrcLayoutMode, VulkanExportContext,
    DRM_FORMAT_MOD_LINEAR, REQUIRED_INSTANCE_EXTENSIONS,
};

use super::*;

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

fn is_depth_format(fmt: vk::Format) -> bool {
    matches!(
        fmt,
        vk::Format::D32_SFLOAT | vk::Format::D24_UNORM_S8_UINT | vk::Format::D32_SFLOAT_S8_UINT
    )
}

fn vk_sample_count(count: u32) -> Option<vk::SampleCountFlags> {
    match count {
        1 => Some(vk::SampleCountFlags::TYPE_1),
        2 => Some(vk::SampleCountFlags::TYPE_2),
        4 => Some(vk::SampleCountFlags::TYPE_4),
        _ => None,
    }
}

pub(crate) type DmabufSwapchainImage = DmabufImage;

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

pub(crate) type CopyExportOutcome = ExportOutcome;

/// Session-scoped borrowed Vulkan context for DMA-BUF swapchain allocation,
/// `SYNC_FD` handoff, and multiview/MSAA/overlay copy-resolve export to `frame.sock`,
/// backed by the shared `snail-vk-export` pool.
pub(crate) struct VulkanSwapchainContext {
    inner: VulkanExportContext,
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
        let inner = unsafe {
            VulkanExportContext::from_queue_index(
                vk_instance,
                physical,
                vk_device,
                queue_family_index,
                queue_index,
            )
        }?;
        Ok(Self { inner })
    }

    pub(crate) fn has_dmabuf_ext(&self) -> bool {
        self.inner.has_dmabuf_ext()
    }

    pub(crate) fn registered_pool_image_ids(&self) -> Vec<u64> {
        self.inner.registered_slot_image_ids()
    }

    pub(crate) fn is_fence_busy(&self, fence: vk::Fence) -> bool {
        self.inner.is_fence_busy(fence)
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
        let usage = vk_usage
            | vk::ImageUsageFlags::COLOR_ATTACHMENT
            | vk::ImageUsageFlags::SAMPLED
            | vk::ImageUsageFlags::TRANSFER_SRC
            | vk::ImageUsageFlags::TRANSFER_DST;
        let wanted_features =
            vk::FormatFeatureFlags::COLOR_ATTACHMENT | vk::FormatFeatureFlags::SAMPLED_IMAGE;
        self.inner
            .create_dmabuf_image(image_id, width, height, format, usage, wanted_features)
    }

    /// Allocates a standard Vulkan swapchain image (for multiview `array_size == 2`,
    /// MSAA `sample_count > 1`, depth formats, mutable formats, or non-DMA-BUF fallback).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn create_standard_vk_image(
        &self,
        width: u32,
        height: u32,
        array_size: u32,
        sample_count: vk::SampleCountFlags,
        format: vk::Format,
        vk_usage: vk::ImageUsageFlags,
        mutable_format: bool,
    ) -> Result<(vk::Image, vk::DeviceMemory), String> {
        self.inner.create_standard_image(
            width,
            height,
            array_size,
            sample_count,
            format,
            vk_usage,
            mutable_format,
        )
    }

    pub(crate) fn destroy_dmabuf_image(&self, img: DmabufSwapchainImage) {
        self.inner.destroy_dmabuf_image(img);
    }

    pub(crate) fn destroy_standard_image(&self, image: vk::Image, memory: vk::DeviceMemory) {
        self.inner.destroy_standard_image(image, memory);
    }

    /// Zero-copy handoff for a released `DirectDmabuf` swapchain image:
    /// transitions `COLOR_ATTACHMENT_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` and
    /// exports a `SYNC_FD` semaphore for `snail-server` to wait on GPU-side.
    pub(crate) fn export_direct_dmabuf_sync(
        &self,
        img: &DmabufSwapchainImage,
    ) -> Result<Option<OwnedFd>, String> {
        self.inner.export_direct_dmabuf_sync(img)
    }

    /// Copies or resolves one eye or quad overlay layer from a standard Vulkan swapchain
    /// image into a single-layer DMA-BUF export pool slot.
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
        let is_overlay = eye >= 2;
        self.inner.export_copy(
            CopyExportRequest {
                pool: if is_overlay {
                    ExportPoolKind::Aux
                } else {
                    ExportPoolKind::Main
                },
                owner_key: u64::from(eye),
                src_image,
                src_array_layer,
                src_layout: SrcLayoutMode::ColorAttachment,
                width,
                height,
                sample_count,
                format,
                wait_sync: is_overlay,
            },
            alloc_id,
        )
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

fn select_physical_device(
    vk_instance: xr::platform::VkInstance,
) -> Result<vk::PhysicalDevice, xr::Result> {
    let raw_inst = vk::Instance::from_raw(vk_instance as u64);
    // SAFETY: Khronos contract guarantees `vk_instance` is a live `VkInstance`.
    if let Some(pd) = unsafe { snail_vk_export::select_physical_device(raw_inst) } {
        return Ok(pd);
    }
    // Fallback for software/CPU Vulkan adapters (e.g. Lavapipe in headless CI).
    let entry = unsafe { ash::Entry::load() }.map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)?;
    let loaded = unsafe { ash::Instance::load(entry.static_fn(), raw_inst) };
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
    if output.ty != xr::GraphicsRequirementsVulkanKHR::TYPE {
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
    if get_info.ty != xr::VulkanGraphicsDeviceGetInfoKHR::TYPE || get_info.vulkan_instance.is_null()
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
    if info.ty != xr::SwapchainCreateInfo::TYPE {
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
    let mutable_format = info
        .usage_flags
        .contains(xr::SwapchainUsageFlags::MUTABLE_FORMAT);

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
                    && !mutable_format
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
                            mutable_format,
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
            if target.ty != xr::SwapchainImageOpenGLKHR::TYPE {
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
        if target.ty != xr::SwapchainImageVulkanKHR::TYPE {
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
        if info.ty != xr::SwapchainImageAcquireInfo::TYPE {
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
    if info.ty != xr::SwapchainImageWaitInfo::TYPE || info.timeout.as_nanos() < 0 {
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
        if info.ty != xr::SwapchainImageReleaseInfo::TYPE {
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
