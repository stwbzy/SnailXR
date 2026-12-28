use std::ffi::{CStr, CString};
use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use ash::{vk, Entry};

use crate::MAX_RGBA_BYTES;

#[derive(Debug)]
pub enum GpuError {
    Invalid(&'static str),
    Vulkan(vk::Result),
    Loader(String),
}
impl fmt::Display for GpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::Vulkan(result) => write!(f, "Vulkan: {result:?}"),
            Self::Loader(message) => write!(f, "Vulkan loader: {message}"),
        }
    }
}
impl std::error::Error for GpuError {}
impl From<vk::Result> for GpuError {
    fn from(value: vk::Result) -> Self {
        Self::Vulkan(value)
    }
}

/// Fallback DRM render node when Vulkan/sysfs auto-discovery finds none.
pub const DEFAULT_RENDER_NODE: &str = "/dev/dri/renderD128";

/// PCI bus address reported by `VK_EXT_pci_bus_info`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PciBusInfo {
    pub domain: u32,
    pub bus: u32,
    pub device: u32,
    pub function: u32,
}

impl PciBusInfo {
    /// Formats the address as sysfs `PCI_SLOT_NAME` (`DDDD:BB:DD.F`).
    pub fn slot_name(self) -> String {
        format!(
            "{:04x}:{:02x}:{:02x}.{:x}",
            self.domain, self.bus, self.device, self.function
        )
    }
}

/// Vulkan device metadata correlated with a Linux DRM render node.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DiscoveredRenderNode {
    pub device_name: String,
    pub vendor_id: u32,
    pub drm_render_major: Option<i64>,
    pub drm_render_minor: Option<i64>,
    pub pci_bus_info: Option<PciBusInfo>,
    pub render_node: Option<PathBuf>,
}

pub(crate) struct DeviceInner {
    pub _entry: Entry,
    pub instance: ash::Instance,
    pub physical: vk::PhysicalDevice,
    pub device: ash::Device,
    pub queue: vk::Queue,
    pub queue_family: u32,
    pub queue_lock: Mutex<()>,
    pub timestamp_period: f32,
    pub timestamp_valid_bits: u32,
    pub vendor_id: u32,
    #[cfg_attr(not(snail_has_nvenc), allow(dead_code))]
    pub device_uuid: [u8; 16],
    pub buffer_copy_row_pitch_alignment: u64,
    pub has_queue_family_foreign: bool,
    /// `VK_KHR_vulkan_memory_model` is enabled: shaders compiled with
    /// rust-gpu (HSAA) declare the Vulkan memory model and need it.
    pub has_vulkan_memory_model: bool,
    /// `VkPhysicalDeviceFeatures::shaderStorageImageExtendedFormats` is enabled:
    /// required by SPIR-V `StorageImageExtendedFormats` (`r8`/`rg8`/`r16`/`rg16`
    /// storage images in the compositor, SSW, fine chroma, and fused HSAA).
    pub has_storage_image_extended_formats: bool,
    /// Dedicated `VK_QUEUE_VIDEO_ENCODE_BIT_KHR` queue & extensions (RFC-0012).
    pub(crate) video_encode_queue: Option<vk::Queue>,
    pub(crate) video_encode_queue_family: Option<u32>,
    pub(crate) video_encode_queue_lock: Mutex<()>,
    pub has_video_encode_queue: bool,
    pub has_video_encode_h264: bool,
    pub has_video_encode_h265: bool,
    pub has_video_maintenance1: bool,
    render_node: Option<PathBuf>,
    drm_render_dev: Option<(i64, i64)>,
    pci_bus_info: Option<PciBusInfo>,
    pub(crate) memory: vk::PhysicalDeviceMemoryProperties,
    name: String,
    owns_device: bool,
}
impl Drop for DeviceInner {
    fn drop(&mut self) {
        if self.owns_device {
            // SAFETY: this owner destroys only its own device/instance, after
            // all Arc-owned images and jobs are gone. GPU quiescence is teardown,
            // not a frame callback; a hung native driver is not a bounded guarantee.
            unsafe {
                let _ = self.device.device_wait_idle();
                self.device.destroy_device(None);
                self.instance.destroy_instance(None);
            }
        }
    }
}

#[derive(Clone)]
pub struct GpuDevice(pub(crate) Arc<DeviceInner>);

/// `SNAILXR_GPU_PRIORITY=high` asks the driver to run our work before the
/// game's. Off by default: its effect with a game has not been measured.
fn high_priority_requested() -> bool {
    std::env::var("SNAILXR_GPU_PRIORITY").is_ok_and(|value| value.trim() == "high")
}

impl GpuDevice {
    /// Creates a hardware Vulkan context for an explicitly requested local lab.
    /// Software/CPU Vulkan devices are rejected, never silently substituted.
    pub fn create_lab() -> Result<Self, GpuError> {
        Self::create_lab_with_extensions(&[])
    }

    /// Creates a hardware Vulkan 1.1 context with Linux DMA-BUF external memory and
    /// sync_fd external semaphore extensions enabled for zero-copy IPC.
    pub fn create_external() -> Result<Self, GpuError> {
        let exts = [
            ash::khr::external_memory_fd::NAME.as_ptr(),
            ash::ext::external_memory_dma_buf::NAME.as_ptr(),
            ash::khr::image_format_list::NAME.as_ptr(),
            ash::ext::image_drm_format_modifier::NAME.as_ptr(),
            ash::khr::external_semaphore_fd::NAME.as_ptr(),
        ];
        Self::create_lab_with_extensions(&exts)
    }

    /// Compute-only context for GPU tests that compare with a CPU reference.
    /// A hardware device is preferred; a software one (Mesa lavapipe) is
    /// used only when `allow_software` is true, which callers set from an
    /// explicit opt-in (`SNAILXR_GPU_TEST_SOFTWARE=1`), never by default.
    pub fn create_compute_test(allow_software: bool) -> Result<Self, GpuError> {
        Self::create_with(&[], allow_software)
    }

    fn create_lab_with_extensions(
        device_extensions: &[*const std::ffi::c_char],
    ) -> Result<Self, GpuError> {
        Self::create_with(device_extensions, false)
    }

    fn create_with(
        device_extensions: &[*const std::ffi::c_char],
        allow_software: bool,
    ) -> Result<Self, GpuError> {
        // SAFETY: loading the standard Vulkan loader performs no instance call;
        // Entry keeps its dynamic library alive with the resulting context.
        let entry =
            unsafe { Entry::load() }.map_err(|error| GpuError::Loader(error.to_string()))?;
        let name =
            CString::new("SnailXR GPU lab").map_err(|_| GpuError::Invalid("application name"))?;
        let app = vk::ApplicationInfo::default()
            .application_name(&name)
            .api_version(vk::API_VERSION_1_1);
        // SAFETY: initialized instance info has no dangling extension pointers.
        let instance = unsafe {
            entry.create_instance(
                &vk::InstanceCreateInfo::default().application_info(&app),
                None,
            )
        }?;
        let result = (|| {
            let physical = match select_hardware(&instance) {
                Err(_) if allow_software => select_software(&instance)?,
                other => other?,
            };
            // SAFETY: physical belongs to this live instance.
            let families =
                unsafe { instance.get_physical_device_queue_family_properties(physical) };
            let family = families
                .iter()
                .position(|family| {
                    family.queue_count > 0
                        && family
                            .queue_flags
                            .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
                })
                .or_else(|| {
                    families.iter().position(|family| {
                        family.queue_count > 0
                            && family.queue_flags.contains(vk::QueueFlags::GRAPHICS)
                    })
                })
                .ok_or(GpuError::Invalid("no hardware graphics queue"))?
                as u32;
            let priorities = [1.0];
            // SAFETY: physical belongs to this live instance.
            let available_exts =
                unsafe { instance.enumerate_device_extension_properties(physical) }
                    .unwrap_or_default();
            let has_ext = |target: &CStr| -> bool {
                available_exts.iter().any(|prop| {
                    // SAFETY: Vulkan guarantees extension_name is NUL-terminated.
                    let name = unsafe { CStr::from_ptr(prop.extension_name.as_ptr()) };
                    name == target
                })
            };

            let mut enabled_exts = device_extensions.to_vec();
            // SAFETY: physical belongs to this live instance.
            let phys_props = unsafe { instance.get_physical_device_properties(physical) };
            for &ext_ptr in device_extensions {
                // SAFETY: caller supplies NUL-terminated extension names.
                let wanted = unsafe { CStr::from_ptr(ext_ptr) };
                if !has_ext(wanted) {
                    if wanted == ash::ext::image_drm_format_modifier::NAME
                        && phys_props.vendor_id == 0x10DE
                    {
                        eprintln!(
                            "GPU: NVIDIA device lacks VK_EXT_image_drm_format_modifier; \
                             enable kernel parameter nvidia-drm.modeset=1"
                        );
                        return Err(GpuError::Invalid(
                            "NVIDIA GPU lacks VK_EXT_image_drm_format_modifier (enable nvidia-drm.modeset=1)",
                        ));
                    }
                    return Err(GpuError::Vulkan(vk::Result::ERROR_EXTENSION_NOT_PRESENT));
                }
            }
            let mut has_queue_family_foreign = false;
            if !device_extensions.is_empty() && has_ext(ash::ext::queue_family_foreign::NAME) {
                enabled_exts.push(ash::ext::queue_family_foreign::NAME.as_ptr());
                has_queue_family_foreign = true;
            }
            // SAFETY: physical belongs to this live instance.
            let supported_features = unsafe { instance.get_physical_device_features(physical) };
            let has_storage_image_extended_formats =
                supported_features.shader_storage_image_extended_formats == vk::TRUE;
            let enabled_features = vk::PhysicalDeviceFeatures::default()
                .shader_storage_image_extended_formats(has_storage_image_extended_formats);
            // Enabled whenever supported (with Device scope too so GLSL atomics
            // in SSW stay spec-valid): rust-gpu kernels (HSAA) need it.
            let has_vulkan_memory_model = supports_vulkan_memory_model(&instance, physical);
            if has_vulkan_memory_model {
                enabled_exts.push(ash::khr::vulkan_memory_model::NAME.as_ptr());
            }

            let wants_priority = !device_extensions.is_empty()
                && high_priority_requested()
                && has_ext(ash::khr::global_priority::NAME);
            if wants_priority {
                enabled_exts.push(ash::khr::global_priority::NAME.as_ptr());
            }

            // Optional Vulkan Video encode queue & extensions (RFC-0012).
            let video_encode_family = families
                .iter()
                .position(|f| {
                    f.queue_count > 0 && f.queue_flags.contains(vk::QueueFlags::VIDEO_ENCODE_KHR)
                })
                .map(|i| i as u32);
            let can_sync2 = has_ext(ash::khr::synchronization2::NAME);
            let can_video_h264 = has_ext(ash::khr::video_encode_h264::NAME);
            let can_video_h265 = has_ext(ash::khr::video_encode_h265::NAME);
            let enable_vk_video = video_encode_family.is_some()
                && can_sync2
                && has_ext(ash::khr::video_queue::NAME)
                && has_ext(ash::khr::video_encode_queue::NAME)
                && (can_video_h264 || can_video_h265);
            let mut has_video_encode_h264 = false;
            let mut has_video_encode_h265 = false;
            let mut has_video_maintenance1 = false;
            let active_video_family = if enable_vk_video {
                enabled_exts.push(ash::khr::synchronization2::NAME.as_ptr());
                enabled_exts.push(ash::khr::video_queue::NAME.as_ptr());
                enabled_exts.push(ash::khr::video_encode_queue::NAME.as_ptr());
                if can_video_h264 {
                    enabled_exts.push(ash::khr::video_encode_h264::NAME.as_ptr());
                    has_video_encode_h264 = true;
                }
                if can_video_h265 {
                    enabled_exts.push(ash::khr::video_encode_h265::NAME.as_ptr());
                    has_video_encode_h265 = true;
                }
                if has_ext(ash::khr::video_maintenance1::NAME) {
                    enabled_exts.push(ash::khr::video_maintenance1::NAME.as_ptr());
                    has_video_maintenance1 = true;
                }
                video_encode_family
            } else {
                None
            };

            let mut queues = vec![vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family)
                .queue_priorities(&priorities)];
            if let Some(vf) = active_video_family {
                if vf != family {
                    queues.push(
                        vk::DeviceQueueCreateInfo::default()
                            .queue_family_index(vf)
                            .queue_priorities(&priorities),
                    );
                }
            }

            let global_priority = vk::DeviceQueueGlobalPriorityCreateInfoKHR::default()
                .global_priority(vk::QueueGlobalPriorityKHR::HIGH);

            let mut memory_model = vk::PhysicalDeviceVulkanMemoryModelFeatures::default()
                .vulkan_memory_model(true)
                .vulkan_memory_model_device_scope(true);
            let mut sync2_features =
                vk::PhysicalDeviceSynchronization2Features::default().synchronization2(true);
            let mut create_info = vk::DeviceCreateInfo::default()
                .enabled_extension_names(&enabled_exts)
                .enabled_features(&enabled_features);
            if has_vulkan_memory_model {
                create_info = create_info.push_next(&mut memory_model);
            }
            if enable_vk_video {
                create_info = create_info.push_next(&mut sync2_features);
            }
            let mut device = None;
            if wants_priority {
                let mut urgent = queues.clone();
                urgent[0].p_next = std::ptr::from_ref(&global_priority).cast();
                // SAFETY: as below; `global_priority` outlives the call and its
                // extension is enabled.
                match unsafe {
                    instance.create_device(physical, &create_info.queue_create_infos(&urgent), None)
                } {
                    Ok(created) => {
                        eprintln!("GPU: high priority queue (SNAILXR_GPU_PRIORITY)");
                        device = Some(created);
                    }
                    // Usually NOT_PERMITTED: the driver wants CAP_SYS_NICE.
                    Err(error) => {
                        eprintln!("GPU: no high priority queue ({error}); using a normal one");
                    }
                }
            }
            let device = match device {
                Some(device) => device,
                // SAFETY: selected families expose queue zero; priorities & extensions live during creation.
                None => unsafe {
                    instance.create_device(physical, &create_info.queue_create_infos(&queues), None)
                }?,
            };
            Ok((
                physical,
                family,
                device,
                has_queue_family_foreign,
                has_vulkan_memory_model,
                has_storage_image_extended_formats,
                active_video_family,
                has_video_encode_h264,
                has_video_encode_h265,
                has_video_maintenance1,
            ))
        })();
        let (
            physical,
            family,
            device,
            has_queue_family_foreign,
            has_vulkan_memory_model,
            has_storage_image_extended_formats,
            video_encode_family,
            has_video_encode_h264,
            has_video_encode_h265,
            has_video_maintenance1,
        ) = match result {
            Ok(value) => value,
            Err(error) => {
                // SAFETY: no device was created successfully; this call owns the instance.
                unsafe {
                    instance.destroy_instance(None);
                }
                return Err(error);
            }
        };
        Self::assemble(
            entry,
            instance,
            physical,
            device,
            family,
            0,
            true,
            allow_software,
            has_queue_family_foreign,
            has_vulkan_memory_model,
            has_storage_image_extended_formats,
            video_encode_family,
            has_video_encode_h264,
            has_video_encode_h265,
            has_video_maintenance1,
        )
    }

    /// Borrows app-owned graphics objects for the provider's session lifetime.
    ///
    /// # Safety
    /// All handles must be live, compatible Vulkan objects. Queue index must
    /// have been created. The app must serialize its use of this queue with
    /// provider graphics calls and keep instance/device alive until all provider
    /// sessions/resources/jobs are destroyed. This wrapper never destroys them.
    pub unsafe fn borrow_vulkan(
        instance: vk::Instance,
        physical: vk::PhysicalDevice,
        device: vk::Device,
        family: u32,
        index: u32,
    ) -> Result<Self, GpuError> {
        if instance == vk::Instance::null()
            || physical == vk::PhysicalDevice::null()
            || device == vk::Device::null()
        {
            return Err(GpuError::Invalid("null Vulkan binding"));
        }
        // SAFETY: loader ownership retained; caller guarantees a compatible live instance/device.
        let entry =
            unsafe { Entry::load() }.map_err(|error| GpuError::Loader(error.to_string()))?;
        // SAFETY: caller guarantees that instance belongs to this Vulkan loader.
        let loaded_instance = unsafe { ash::Instance::load(entry.static_fn(), instance) };
        // SAFETY: caller guarantees the device belongs to this live instance.
        let loaded_device = unsafe { ash::Device::load(loaded_instance.fp_v1_0(), device) };
        Self::assemble(
            entry,
            loaded_instance,
            physical,
            loaded_device,
            family,
            index,
            false,
            false,
            false,
            false,
            false,
            None,
            false,
            false,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn assemble(
        entry: Entry,
        instance: ash::Instance,
        physical: vk::PhysicalDevice,
        device: ash::Device,
        family: u32,
        index: u32,
        owns_device: bool,
        allow_software: bool,
        has_queue_family_foreign: bool,
        has_vulkan_memory_model: bool,
        has_storage_image_extended_formats: bool,
        video_encode_queue_family: Option<u32>,
        has_video_encode_h264: bool,
        has_video_encode_h265: bool,
        has_video_maintenance1: bool,
    ) -> Result<Self, GpuError> {
        // SAFETY: callers above created or borrowed compatible live graphics handles.
        let (properties, has_props2, device_uuid, memory, families) = unsafe {
            let properties = instance.get_physical_device_properties(physical);
            // Borrowed instances or physical devices may be Vulkan 1.0 where
            // vkGetPhysicalDeviceProperties2 is unavailable; query UUID only
            // when both the physical device supports 1.1+ and the proc exists.
            let has_props2 = properties.api_version >= vk::API_VERSION_1_1
                && (owns_device
                    || entry
                        .get_instance_proc_addr(
                            instance.handle(),
                            c"vkGetPhysicalDeviceProperties2".as_ptr(),
                        )
                        .is_some());
            let device_uuid = if has_props2 {
                let mut id_props = vk::PhysicalDeviceIDProperties::default();
                let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut id_props);
                instance.get_physical_device_properties2(physical, &mut props2);
                id_props.device_uuid
            } else {
                [0_u8; 16]
            };
            (
                properties,
                has_props2,
                device_uuid,
                instance.get_physical_device_memory_properties(physical),
                instance.get_physical_device_queue_family_properties(physical),
            )
        };
        let (drm_render_dev, pci_bus_info) =
            query_physical_device_bus_info(&instance, physical, has_props2);
        let render_node = resolve_render_node_sysfs(
            Path::new("/sys"),
            Path::new("/dev"),
            drm_render_dev,
            pci_bus_info,
        );
        let supported = matches!(
            properties.device_type,
            vk::PhysicalDeviceType::DISCRETE_GPU | vk::PhysicalDeviceType::INTEGRATED_GPU
        ) || (allow_software
            && properties.device_type == vk::PhysicalDeviceType::CPU);
        if !supported
            || families.get(family as usize).is_none_or(|value| {
                index >= value.queue_count || !value.queue_flags.contains(vk::QueueFlags::GRAPHICS)
            })
        {
            if owns_device {
                // SAFETY: this unsuccessful lab initialization owns these unused objects.
                unsafe {
                    device.destroy_device(None);
                    instance.destroy_instance(None);
                }
            }
            return Err(GpuError::Invalid(
                "unsupported hardware device/graphics queue",
            ));
        }
        // SAFETY: Vulkan's fixed device_name is NUL-terminated by its ABI contract.
        let name = unsafe { CStr::from_ptr(properties.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        // SAFETY: queue index was checked and caller guarantees it was created.
        let queue = unsafe { device.get_device_queue(family, index) };
        let video_encode_queue = video_encode_queue_family.map(|vf| {
            // SAFETY: `vf` was requested in `DeviceCreateInfo` with queue index 0.
            unsafe { device.get_device_queue(vf, 0) }
        });
        let has_video_encode_queue = video_encode_queue.is_some();
        let timestamp_valid_bits = families
            .get(family as usize)
            .map_or(0, |f| f.timestamp_valid_bits);
        let timestamp_period = properties.limits.timestamp_period;
        let buffer_copy_row_pitch_alignment = properties
            .limits
            .optimal_buffer_copy_row_pitch_alignment
            .max(1);
        Ok(Self(Arc::new(DeviceInner {
            _entry: entry,
            instance,
            physical,
            device,
            queue,
            queue_family: family,
            queue_lock: Mutex::new(()),
            timestamp_period,
            timestamp_valid_bits,
            vendor_id: properties.vendor_id,
            device_uuid,
            buffer_copy_row_pitch_alignment,
            has_queue_family_foreign,
            has_vulkan_memory_model,
            has_storage_image_extended_formats,
            video_encode_queue,
            video_encode_queue_family,
            video_encode_queue_lock: Mutex::new(()),
            has_video_encode_queue,
            has_video_encode_h264,
            has_video_encode_h265,
            has_video_maintenance1,
            render_node,
            drm_render_dev,
            pci_bus_info,
            memory,
            name,
            owns_device,
        })))
    }

    /// Whether shaders using the Vulkan memory model (rust-gpu, HSAA) can
    /// run on this device.
    pub fn has_vulkan_memory_model(&self) -> bool {
        self.0.has_vulkan_memory_model
    }

    /// Whether `shaderStorageImageExtendedFormats` was enabled on this device
    /// (needed for `r8`/`rg8`/`r16`/`rg16` storage images).
    pub fn has_storage_image_extended_formats(&self) -> bool {
        self.0.has_storage_image_extended_formats
    }

    /// Whether this physical device supports `STORAGE_IMAGE` on `format` with
    /// optimal tiling.
    pub fn supports_storage_image_format(&self, format: vk::Format) -> bool {
        // SAFETY: physical device belongs to this live instance.
        let props = unsafe {
            self.0
                .instance
                .get_physical_device_format_properties(self.0.physical, format)
        };
        props
            .optimal_tiling_features
            .contains(vk::FormatFeatureFlags::STORAGE_IMAGE)
    }

    /// Whether `VK_KHR_video_encode_queue` + a dedicated video encode queue
    /// family were enabled on this device.
    pub fn has_vk_video_encode(&self) -> bool {
        self.0.has_video_encode_queue
    }

    /// Whether `VK_KHR_video_encode_h264` is enabled on this device.
    pub fn has_vk_video_h264(&self) -> bool {
        self.0.has_video_encode_queue && self.0.has_video_encode_h264
    }

    /// Whether `VK_KHR_video_encode_h265` is enabled on this device.
    pub fn has_vk_video_h265(&self) -> bool {
        self.0.has_video_encode_queue && self.0.has_video_encode_h265
    }

    /// Whether `VK_KHR_video_maintenance1` is enabled on this device.
    pub fn has_vk_video_maintenance1(&self) -> bool {
        self.0.has_video_encode_queue && self.0.has_video_maintenance1
    }

    pub(crate) fn entry(&self) -> &Entry {
        &self.0._entry
    }

    pub(crate) fn video_encode_queue(&self) -> Option<(u32, vk::Queue)> {
        Some((
            self.0.video_encode_queue_family?,
            self.0.video_encode_queue?,
        ))
    }

    pub fn name(&self) -> &str {
        &self.0.name
    }
    /// Name reported by the selected Vulkan physical device.
    pub fn device_name(&self) -> &str {
        &self.0.name
    }
    /// Linux DRM render node (`/dev/dri/renderD*`) matched to this Vulkan GPU, if discovered.
    pub fn render_node(&self) -> Option<&Path> {
        self.0.render_node.as_deref()
    }
    /// DRM render node major/minor pair reported by `VK_EXT_physical_device_drm`, if available.
    pub fn drm_render_dev(&self) -> Option<(i64, i64)> {
        self.0.drm_render_dev
    }
    /// PCI bus address reported by `VK_EXT_pci_bus_info`, if available.
    pub fn pci_bus_info(&self) -> Option<PciBusInfo> {
        self.0.pci_bus_info
    }
    pub fn vendor_id(&self) -> u32 {
        self.0.vendor_id
    }
    pub fn is_nvidia(&self) -> bool {
        self.0.vendor_id == 0x10DE
    }
    pub fn instance_handle(&self) -> vk::Instance {
        self.0.instance.handle()
    }
    pub fn physical_handle(&self) -> vk::PhysicalDevice {
        self.0.physical
    }
    pub fn device_handle(&self) -> vk::Device {
        self.0.device.handle()
    }
    pub fn queue_family(&self) -> u32 {
        self.0.queue_family
    }

    pub(crate) fn external_queue_family(&self) -> u32 {
        if self.0.has_queue_family_foreign {
            vk::QUEUE_FAMILY_FOREIGN_EXT
        } else {
            vk::QUEUE_FAMILY_EXTERNAL
        }
    }

    /// Raw `VkFormat` to import a scanout buffer with DRM fourcc
    /// `drm_format` and `modifier` in `plane_count` memory planes, when this
    /// GPU can sample it.
    pub fn scanout_import_format(
        &self,
        drm_format: u32,
        modifier: u64,
        plane_count: u8,
    ) -> Option<u32> {
        let format = scanout_vk_format(drm_format)?;
        (self.sampled_modifier_planes(format, modifier) == Some(u32::from(plane_count)))
            .then_some(format.as_raw() as u32)
    }

    /// DRM modifiers this GPU can import and sample for `drm_format`
    /// (`SAMPLED_IMAGE` capable), suitable for PipeWire format negotiation.
    pub fn sampled_scanout_modifiers(&self, drm_format: u32) -> Vec<u64> {
        let Some(format) = scanout_vk_format(drm_format) else {
            return Vec::new();
        };
        let instance = &self.0.instance;
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: the physical device belongs to this live instance and the
        // chained struct asks only for the modifier count.
        unsafe {
            instance.get_physical_device_format_properties2(
                self.0.physical,
                format,
                &mut properties,
            );
        }
        let count = list.drm_format_modifier_count as usize;
        if count == 0 {
            return Vec::new();
        }
        let mut modifiers = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut modifiers);
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: as above; `modifiers` has room for `count` entries.
        unsafe {
            instance.get_physical_device_format_properties2(
                self.0.physical,
                format,
                &mut properties,
            );
        }
        let filled = list.drm_format_modifier_count as usize;
        let mut out = Vec::new();
        for entry in &modifiers[..filled.min(count)] {
            if entry
                .drm_format_modifier_tiling_features
                .contains(vk::FormatFeatureFlags::SAMPLED_IMAGE)
                && !out.contains(&entry.drm_format_modifier)
            {
                out.push(entry.drm_format_modifier);
            }
        }
        out
    }

    /// Memory planes Vulkan expects for `format` with this DRM `modifier`,
    /// when it can import and sample such an image; `None` otherwise.
    ///
    /// Scanout buffers of Intel DG2 use CCS modifiers that some drivers only
    /// scan out, so the desktop capture asks before importing one.
    pub fn sampled_modifier_planes(&self, format: vk::Format, modifier: u64) -> Option<u32> {
        self.modifier_planes_with_features(format, modifier, vk::FormatFeatureFlags::SAMPLED_IMAGE)
    }

    /// Memory planes Vulkan expects for `format` with this DRM `modifier` when
    /// it can import and bind such an image as a `STORAGE_IMAGE`; `None` otherwise.
    pub fn storage_modifier_planes(&self, format: vk::Format, modifier: u64) -> Option<u32> {
        self.modifier_planes_with_features(format, modifier, vk::FormatFeatureFlags::STORAGE_IMAGE)
    }

    fn modifier_planes_with_features(
        &self,
        format: vk::Format,
        modifier: u64,
        required: vk::FormatFeatureFlags,
    ) -> Option<u32> {
        let instance = &self.0.instance;
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default();
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: the physical device belongs to this live instance and the
        // chained struct asks only for the modifier count.
        unsafe {
            instance.get_physical_device_format_properties2(
                self.0.physical,
                format,
                &mut properties,
            );
        }
        let count = list.drm_format_modifier_count as usize;
        if count == 0 {
            return None;
        }
        let mut modifiers = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
        let mut list = vk::DrmFormatModifierPropertiesListEXT::default()
            .drm_format_modifier_properties(&mut modifiers);
        let mut properties = vk::FormatProperties2::default().push_next(&mut list);
        // SAFETY: as above; `modifiers` has room for `count` entries.
        unsafe {
            instance.get_physical_device_format_properties2(
                self.0.physical,
                format,
                &mut properties,
            );
        }
        let filled = list.drm_format_modifier_count as usize;
        modifiers[..filled.min(count)]
            .iter()
            .find(|entry| {
                entry.drm_format_modifier == modifier
                    && entry.drm_format_modifier_tiling_features.contains(required)
            })
            .map(|entry| entry.drm_format_modifier_plane_count)
    }

    /// Lifecycle-only native quiescence, including app producer work that was
    /// never captured. Never call in a frame callback. A hung GPU driver is not
    /// made bounded by the laboratory's CPU queue/deadline rules.
    pub fn quiesce_lifecycle(&self) -> Result<(), GpuError> {
        let _guard = self
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("GPU queue lock poisoned"))?;
        // SAFETY: caller serializes teardown with app/provider queue usage; this
        // live device owns or borrows all resources that are about to be dropped.
        unsafe { self.0.device.device_wait_idle() }.map_err(Into::into)
    }

    /// Property flags of memory type `index` (empty when out of range).
    pub(crate) fn memory_type_flags(&self, index: u32) -> vk::MemoryPropertyFlags {
        if index < self.0.memory.memory_type_count {
            self.0.memory.memory_types[index as usize].property_flags
        } else {
            vk::MemoryPropertyFlags::empty()
        }
    }

    pub(crate) fn memory_type(
        &self,
        mask: u32,
        flags: vk::MemoryPropertyFlags,
    ) -> Result<u32, GpuError> {
        (0..self.0.memory.memory_type_count)
            .find(|index| {
                mask & (1 << index) != 0
                    && self.0.memory.memory_types[*index as usize]
                        .property_flags
                        .contains(flags)
            })
            .ok_or(GpuError::Invalid("required GPU memory type unavailable"))
    }

    pub fn create_rgba_image(
        &self,
        width: u32,
        height: u32,
        layers: u32,
    ) -> Result<Arc<GpuImage>, GpuError> {
        self.create_rgba_image_usage(width, height, layers, vk::ImageUsageFlags::empty())
    }

    pub(crate) fn create_rgba_image_usage(
        &self,
        width: u32,
        height: u32,
        layers: u32,
        extra_usage: vk::ImageUsageFlags,
    ) -> Result<Arc<GpuImage>, GpuError> {
        let bytes = rgba_bytes(width, height, layers)?;
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(vk::Format::R8G8B8A8_UNORM)
            .extent(vk::Extent3D {
                width,
                height,
                depth: 1,
            })
            .mip_levels(1)
            .array_layers(layers)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(
                vk::ImageUsageFlags::COLOR_ATTACHMENT
                    | vk::ImageUsageFlags::TRANSFER_SRC
                    | vk::ImageUsageFlags::TRANSFER_DST
                    | extra_usage,
            )
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        // SAFETY: image description is bounded and initialized; this context owns its allocation.
        let image = unsafe { self.0.device.create_image(&info, None) }?;
        // SAFETY: image was created on this live device.
        let requirements = unsafe { self.0.device.get_image_memory_requirements(image) };
        let memory = match self
            .memory_type(
                requirements.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .and_then(|kind| {
                // SAFETY: requirements came from this image; selected memory type matches its mask.
                unsafe {
                    self.0.device.allocate_memory(
                        &vk::MemoryAllocateInfo::default()
                            .allocation_size(requirements.size)
                            .memory_type_index(kind),
                        None,
                    )
                }
                .map_err(Into::into)
            }) {
            Ok(memory) => memory,
            Err(error) => {
                // SAFETY: unbound image has never been submitted.
                unsafe {
                    self.0.device.destroy_image(image, None);
                }
                return Err(error);
            }
        };
        let result = Arc::new(GpuImage {
            device: self.clone(),
            image,
            memory,
            width,
            height,
            layers,
            bytes,
            initialized: AtomicU8::new(0),
        });
        // SAFETY: compatible owned allocation is large enough at aligned offset zero.
        unsafe { self.0.device.bind_image_memory(image, memory, 0) }?;
        Ok(result)
    }

    /// Initializes an owned source image. Lifecycle/lab operation, never capture hot path.
    pub fn initialize_source(&self, image: &GpuImage, colors: &[[f32; 4]]) -> Result<(), GpuError> {
        if !Arc::ptr_eq(&self.0, &image.device.0)
            || colors.len() != image.layers as usize
            || colors.iter().flatten().any(|x| !x.is_finite())
        {
            return Err(GpuError::Invalid("source initialization mismatch"));
        }
        if image
            .initialized
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(GpuError::Invalid("source image already initialized/in use"));
        }
        let _queue_guard = self
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("GPU queue lock poisoned"))?;
        // SAFETY: one-shot work owns its pool/fence and initializes this previously
        // unused source before exposing it to a session/app. A bounded wait is
        // allowed here, not in capture submission or normal frame callbacks.
        unsafe {
            let pool = self.0.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(self.0.queue_family),
                None,
            )?;
            let work = (|| {
                let command = self.0.device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .level(vk::CommandBufferLevel::PRIMARY)
                        .command_buffer_count(1),
                )?[0];
                self.0.device.begin_command_buffer(
                    command,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let range = vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(image.layers);
                let barrier = vk::ImageMemoryBarrier::default()
                    .image(image.image)
                    .subresource_range(range)
                    .old_layout(vk::ImageLayout::UNDEFINED)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
                self.0.device.cmd_pipeline_barrier(
                    command,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                for (layer, color) in colors.iter().enumerate() {
                    let range = range.base_array_layer(layer as u32).layer_count(1);
                    self.0.device.cmd_clear_color_image(
                        command,
                        image.image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &vk::ClearColorValue { float32: *color },
                        &[range],
                    );
                }
                let barrier = barrier
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    );
                self.0.device.cmd_pipeline_barrier(
                    command,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                self.0.device.end_command_buffer(command)?;
                let fence = self
                    .0
                    .device
                    .create_fence(&vk::FenceCreateInfo::default(), None)?;
                let commands = [command];
                let result = self
                    .0
                    .device
                    .queue_submit(
                        self.0.queue,
                        &[vk::SubmitInfo::default().command_buffers(&commands)],
                        fence,
                    )
                    .and_then(|()| self.0.device.wait_for_fences(&[fence], true, 5_000_000_000));
                if result.is_err() {
                    let _ = self.0.device.device_wait_idle();
                }
                self.0.device.destroy_fence(fence, None);
                result
            })();
            self.0.device.destroy_command_pool(pool, None);
            work?;
        }
        image.initialized.store(2, Ordering::Release);
        Ok(())
    }

    /// Paints a lab application's acquired/waited Vulkan color image. This is
    /// finite test rendering with a fence wait, not a runtime capture operation.
    ///
    /// # Safety
    /// Image must be live on this device, RGBA8 UNORM with transfer-destination
    /// usage, exactly colors.len() layers, and in COLOR_ATTACHMENT_OPTIMAL.
    /// The caller owns the image lease, serializes queue use, and keeps it alive
    /// until this call finishes. Never use a released foreign runtime image.
    pub unsafe fn paint_lab_swapchain(
        &self,
        image: vk::Image,
        colors: &[[f32; 4]],
    ) -> Result<(), GpuError> {
        if image == vk::Image::null()
            || !(1..=2).contains(&colors.len())
            || colors.iter().flatten().any(|value| !value.is_finite())
        {
            return Err(GpuError::Invalid("unsupported lab paint request"));
        }
        let _guard = self
            .0
            .queue_lock
            .lock()
            .map_err(|_| GpuError::Invalid("GPU queue lock poisoned"))?;
        // SAFETY: caller holds the image lease and supplies the documented native
        // layout/usage. Only this finite lab command touches the serialized queue.
        unsafe {
            let pool = self.0.device.create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(self.0.queue_family),
                None,
            )?;
            let work = (|| {
                let command = self.0.device.allocate_command_buffers(
                    &vk::CommandBufferAllocateInfo::default()
                        .command_pool(pool)
                        .command_buffer_count(1)
                        .level(vk::CommandBufferLevel::PRIMARY),
                )?[0];
                self.0.device.begin_command_buffer(
                    command,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )?;
                let range = vk::ImageSubresourceRange::default()
                    .aspect_mask(vk::ImageAspectFlags::COLOR)
                    .level_count(1)
                    .layer_count(colors.len() as u32);
                let barrier = vk::ImageMemoryBarrier::default()
                    .image(image)
                    .subresource_range(range)
                    .old_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE)
                    .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
                    .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED);
                self.0.device.cmd_pipeline_barrier(
                    command,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[barrier],
                );
                for (layer, color) in colors.iter().enumerate() {
                    self.0.device.cmd_clear_color_image(
                        command,
                        image,
                        vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        &vk::ClearColorValue { float32: *color },
                        &[range.base_array_layer(layer as u32).layer_count(1)],
                    );
                }
                let restore = barrier
                    .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                    .new_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL)
                    .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
                    .dst_access_mask(
                        vk::AccessFlags::COLOR_ATTACHMENT_READ
                            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    );
                self.0.device.cmd_pipeline_barrier(
                    command,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[restore],
                );
                self.0.device.end_command_buffer(command)?;
                let fence = self
                    .0
                    .device
                    .create_fence(&vk::FenceCreateInfo::default(), None)?;
                let commands = [command];
                let result = self
                    .0
                    .device
                    .queue_submit(
                        self.0.queue,
                        &[vk::SubmitInfo::default().command_buffers(&commands)],
                        fence,
                    )
                    .and_then(|()| self.0.device.wait_for_fences(&[fence], true, 5_000_000_000));
                if result.is_err() {
                    let _ = self.0.device.device_wait_idle();
                }
                self.0.device.destroy_fence(fence, None);
                result
            })();
            self.0.device.destroy_command_pool(pool, None);
            work?;
        }
        Ok(())
    }
}

pub(crate) fn rgba_bytes(width: u32, height: u32, layers: u32) -> Result<usize, GpuError> {
    if width == 0 || height == 0 || !(1..=2).contains(&layers) {
        return Err(GpuError::Invalid("invalid RGBA extent/layers"));
    }
    let bytes = (width as usize)
        .checked_mul(height as usize)
        .and_then(|x| x.checked_mul(layers as usize))
        .and_then(|x| x.checked_mul(4))
        .filter(|bytes| *bytes <= MAX_RGBA_BYTES)
        .ok_or(GpuError::Invalid("RGBA storage exceeds bound"))?;
    Ok(bytes)
}

pub struct GpuImage {
    pub(crate) device: GpuDevice,
    pub(crate) image: vk::Image,
    memory: vk::DeviceMemory,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) layers: u32,
    bytes: usize,
    pub(crate) initialized: AtomicU8,
}
impl GpuImage {
    pub fn handle(&self) -> vk::Image {
        self.image
    }
    pub fn width(&self) -> u32 {
        self.width
    }
    pub fn height(&self) -> u32 {
        self.height
    }
    pub fn layers(&self) -> u32 {
        self.layers
    }
    pub fn storage_bytes(&self) -> usize {
        self.bytes
    }
}
impl Drop for GpuImage {
    fn drop(&mut self) {
        // SAFETY: outstanding capture jobs retain Arc<GpuImage> through fence
        // completion. Borrowed app work must be quiesced by the provider's
        // lifecycle contract before releasing its final image owner.
        unsafe {
            self.device.0.device.destroy_image(self.image, None);
            self.device.0.device.free_memory(self.memory, None);
        }
    }
}

/// Vulkan format of a scanout buffer with DRM fourcc `drm_format`, for the
/// formats compositors scan out. The alpha of `X` formats is never read.
pub fn scanout_vk_format(drm_format: u32) -> Option<vk::Format> {
    Some(match &drm_format.to_le_bytes() {
        b"XR24" | b"AR24" => vk::Format::B8G8R8A8_UNORM,
        b"XB24" | b"AB24" => vk::Format::R8G8B8A8_UNORM,
        b"XR30" | b"AR30" => vk::Format::A2R10G10B10_UNORM_PACK32,
        b"XB30" | b"AB30" => vk::Format::A2B10G10R10_UNORM_PACK32,
        _ => return None,
    })
}

fn select_software(instance: &ash::Instance) -> Result<vk::PhysicalDevice, GpuError> {
    // SAFETY: caller supplies a live instance (ash's enumeration ABI).
    unsafe { instance.enumerate_physical_devices() }?
        .into_iter()
        .find(|device| {
            // SAFETY: enumerated devices belong to the live supplied instance.
            unsafe { instance.get_physical_device_properties(*device) }.device_type
                == vk::PhysicalDeviceType::CPU
        })
        .ok_or(GpuError::Invalid(
            "no Vulkan device, not even a software one",
        ))
}

/// `VK_KHR_vulkan_memory_model` with both `vulkanMemoryModel` and
/// `vulkanMemoryModelDeviceScope` (enabling the memory model without device
/// scope makes Device-scope GLSL atomics in SSW invalid: VUID 06265).
fn supports_vulkan_memory_model(instance: &ash::Instance, physical: vk::PhysicalDevice) -> bool {
    // SAFETY: physical belongs to this live instance.
    let Ok(available) = (unsafe { instance.enumerate_device_extension_properties(physical) })
    else {
        return false;
    };
    let wanted = ash::khr::vulkan_memory_model::NAME;
    let listed = available.iter().any(|prop| {
        // SAFETY: Vulkan guarantees extension_name is NUL-terminated.
        unsafe { CStr::from_ptr(prop.extension_name.as_ptr()) == wanted }
    });
    if !listed {
        return false;
    }
    let mut features = vk::PhysicalDeviceVulkanMemoryModelFeatures::default();
    let mut features2 = vk::PhysicalDeviceFeatures2::default().push_next(&mut features);
    // SAFETY: the instance is Vulkan 1.1, which has vkGetPhysicalDeviceFeatures2.
    unsafe { instance.get_physical_device_features2(physical, &mut features2) };
    features.vulkan_memory_model == vk::TRUE
        && features.vulkan_memory_model_device_scope == vk::TRUE
}

/// Pure GPU selection policy shared by hardware enumeration and unit tests.
/// Filters to hardware (`DISCRETE_GPU` / `INTEGRATED_GPU`), honors
/// `SNAILXR_GPU_INDEX` (into the hardware list), then `SNAILXR_GPU_VENDOR`
/// (hex vendor ID), and otherwise prefers discrete GPUs over integrated ones.
pub(crate) fn select_hardware_index(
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
    // Prefer discrete GPUs over integrated GPUs on hybrid-graphics laptops so
    // alphabetical ICD order does not accidentally pick the iGPU.
    hw.sort_by_key(|&(_, device_type, _)| match device_type {
        vk::PhysicalDeviceType::DISCRETE_GPU => 0_u8,
        vk::PhysicalDeviceType::INTEGRATED_GPU => 1_u8,
        _ => 2_u8,
    });
    hw.into_iter().map(|(orig_idx, _, _)| orig_idx).next()
}

pub fn select_hardware(instance: &ash::Instance) -> Result<vk::PhysicalDevice, GpuError> {
    // SAFETY: caller supplies a live instance (ash's enumeration ABI).
    let devices = unsafe { instance.enumerate_physical_devices() }?;
    let meta: Vec<(vk::PhysicalDeviceType, u32)> = devices
        .iter()
        .map(|&device| {
            // SAFETY: enumerated devices belong to the live supplied instance.
            let props = unsafe { instance.get_physical_device_properties(device) };
            (props.device_type, props.vendor_id)
        })
        .collect();
    let idx_env = std::env::var("SNAILXR_GPU_INDEX").ok();
    let vendor_env = std::env::var("SNAILXR_GPU_VENDOR").ok();
    select_hardware_index(&meta, idx_env.as_deref(), vendor_env.as_deref())
        .map(|i| devices[i])
        .ok_or(GpuError::Invalid(
            "no hardware Vulkan device; software fallback disabled",
        ))
}

/// Discovers the DRM render node matched to the hardware Vulkan GPU that
/// [`select_hardware`] chooses, without creating a logical Vulkan device.
pub fn discover_render_node() -> Result<DiscoveredRenderNode, GpuError> {
    // SAFETY: loading the standard Vulkan loader performs no instance call.
    let entry = unsafe { Entry::load() }.map_err(|error| GpuError::Loader(error.to_string()))?;
    let name =
        CString::new("SnailXR DRM discovery").map_err(|_| GpuError::Invalid("application name"))?;
    let app = vk::ApplicationInfo::default()
        .application_name(&name)
        .api_version(vk::API_VERSION_1_1);
    // SAFETY: initialized instance info has no dangling extension pointers.
    let instance = unsafe {
        entry.create_instance(
            &vk::InstanceCreateInfo::default().application_info(&app),
            None,
        )
    }?;
    let result = (|| {
        let physical = select_hardware(&instance)?;
        // SAFETY: physical belongs to this live instance.
        let properties = unsafe { instance.get_physical_device_properties(physical) };
        let has_props2 = properties.api_version >= vk::API_VERSION_1_1;
        // SAFETY: Vulkan's fixed device_name is NUL-terminated by its ABI contract.
        let device_name = unsafe { CStr::from_ptr(properties.device_name.as_ptr()) }
            .to_string_lossy()
            .into_owned();
        let (drm_render_dev, pci_bus_info) =
            query_physical_device_bus_info(&instance, physical, has_props2);
        let render_node = resolve_render_node_sysfs(
            Path::new("/sys"),
            Path::new("/dev"),
            drm_render_dev,
            pci_bus_info,
        );
        Ok(DiscoveredRenderNode {
            device_name,
            vendor_id: properties.vendor_id,
            drm_render_major: drm_render_dev.map(|(maj, _)| maj),
            drm_render_minor: drm_render_dev.map(|(_, min)| min),
            pci_bus_info,
            render_node,
        })
    })();
    // SAFETY: no logical device was created; this call owns the instance.
    unsafe {
        instance.destroy_instance(None);
    }
    result
}

/// Queries `VK_EXT_physical_device_drm` (preferred) and `VK_EXT_pci_bus_info`
/// (fallback) on a live physical device when supported.
fn query_physical_device_bus_info(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    has_props2: bool,
) -> (Option<(i64, i64)>, Option<PciBusInfo>) {
    if !has_props2 {
        return (None, None);
    }
    // SAFETY: physical belongs to this live instance.
    let Ok(available) = (unsafe { instance.enumerate_device_extension_properties(physical) })
    else {
        return (None, None);
    };
    let has_ext = |wanted: &CStr| {
        available.iter().any(|prop| {
            // SAFETY: Vulkan guarantees extension_name is NUL-terminated.
            unsafe { CStr::from_ptr(prop.extension_name.as_ptr()) == wanted }
        })
    };
    let drm_render = if has_ext(ash::ext::physical_device_drm::NAME) {
        let mut drm_props = vk::PhysicalDeviceDrmPropertiesEXT::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut drm_props);
        // SAFETY: physical belongs to this live instance, has_props2 is true,
        // and VK_EXT_physical_device_drm is advertised by this physical device.
        unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
        (drm_props.has_render == vk::TRUE)
            .then_some((drm_props.render_major, drm_props.render_minor))
    } else {
        None
    };
    let pci_bus = if has_ext(ash::ext::pci_bus_info::NAME) {
        let mut pci_props = vk::PhysicalDevicePCIBusInfoPropertiesEXT::default();
        let mut props2 = vk::PhysicalDeviceProperties2::default().push_next(&mut pci_props);
        // SAFETY: physical belongs to this live instance, has_props2 is true,
        // and VK_EXT_pci_bus_info is advertised by this physical device.
        unsafe { instance.get_physical_device_properties2(physical, &mut props2) };
        Some(PciBusInfo {
            domain: pci_props.pci_domain,
            bus: pci_props.pci_bus,
            device: pci_props.pci_device,
            function: pci_props.pci_function,
        })
    } else {
        None
    };
    (drm_render, pci_bus)
}

fn is_valid_render_node_name(name: &str) -> bool {
    name.strip_prefix("renderD")
        .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_uevent_value<'a>(contents: &'a str, key: &str) -> Option<&'a str> {
    contents.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        if k.trim() == key {
            let trimmed = v.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        } else {
            None
        }
    })
}

fn validate_devname_render_node(devname: &str) -> Option<&str> {
    let mut parts = Path::new(devname).components();
    match (parts.next(), parts.next(), parts.next()) {
        (Some(Component::Normal(dir)), Some(Component::Normal(node)), None) if dir == "dri" => {
            let node_str = node.to_str()?;
            is_valid_render_node_name(node_str).then_some(node_str)
        }
        _ => None,
    }
}

/// Resolves a Linux DRM render node from its char device major/minor pair via
/// `<sys_root>/dev/char/<major>:<minor>/uevent` (`DEVNAME=dri/renderD...`),
/// falling back to the symlink basename if `DEVNAME` is absent or unusable.
pub(crate) fn resolve_render_node_from_dev(
    sys_root: &Path,
    dev_root: &Path,
    major: i64,
    minor: i64,
) -> Option<PathBuf> {
    if major < 0 || minor < 0 {
        return None;
    }
    let char_dir = sys_root.join("dev/char").join(format!("{major}:{minor}"));
    if let Ok(uevent) = std::fs::read_to_string(char_dir.join("uevent")) {
        if let Some(devname) = parse_uevent_value(&uevent, "DEVNAME") {
            if let Some(node_name) = validate_devname_render_node(devname) {
                let candidate = dev_root.join("dri").join(node_name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    let target = std::fs::read_link(&char_dir).ok()?;
    let node_name = target.file_name()?.to_str()?;
    if !is_valid_render_node_name(node_name) {
        return None;
    }
    let candidate = dev_root.join("dri").join(node_name);
    candidate.exists().then_some(candidate)
}

/// Resolves a Linux DRM render node by scanning `<sys_root>/class/drm/renderD*/device/uevent`
/// for a matching `PCI_SLOT_NAME=<domain:bus:device.function>` (case-insensitive).
pub(crate) fn resolve_render_node_from_pci(
    sys_root: &Path,
    dev_root: &Path,
    pci: PciBusInfo,
) -> Option<PathBuf> {
    let wanted_slot = pci.slot_name();
    let drm_dir = sys_root.join("class/drm");
    let mut entries: Vec<String> = std::fs::read_dir(&drm_dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            is_valid_render_node_name(&name).then_some(name)
        })
        .collect();
    entries.sort();
    for name in entries {
        let uevent_path = drm_dir.join(&name).join("device/uevent");
        let Ok(uevent) = std::fs::read_to_string(&uevent_path) else {
            continue;
        };
        if let Some(slot) = parse_uevent_value(&uevent, "PCI_SLOT_NAME") {
            if slot.eq_ignore_ascii_case(&wanted_slot) {
                let candidate = dev_root.join("dri").join(&name);
                if candidate.exists() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

/// Resolves a DRM render node from DRM major/minor first, falling back to PCI bus info.
pub(crate) fn resolve_render_node_sysfs(
    sys_root: &Path,
    dev_root: &Path,
    drm_render: Option<(i64, i64)>,
    pci_bus: Option<PciBusInfo>,
) -> Option<PathBuf> {
    if let Some((major, minor)) = drm_render {
        if let Some(node) = resolve_render_node_from_dev(sys_root, dev_root, major, minor) {
            return Some(node);
        }
    }
    if let Some(pci) = pci_bus {
        return resolve_render_node_from_pci(sys_root, dev_root, pci);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn mock_roots(label: &str) -> (PathBuf, PathBuf, PathBuf) {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("snail-gpu-drm-{label}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sys = base.join("sys");
        let dev = base.join("dev");
        std::fs::create_dir_all(sys.join("dev/char")).unwrap();
        std::fs::create_dir_all(sys.join("class/drm")).unwrap();
        std::fs::create_dir_all(dev.join("dri")).unwrap();
        (base, sys, dev)
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    #[test]
    fn scanout_formats_map_to_vulkan() {
        use ash::vk;
        let fourcc = |code: &[u8; 4]| u32::from_le_bytes(*code);
        let format = |code| super::scanout_vk_format(fourcc(code));
        assert_eq!(format(b"XR24"), Some(vk::Format::B8G8R8A8_UNORM));
        assert_eq!(format(b"AR24"), Some(vk::Format::B8G8R8A8_UNORM));
        assert_eq!(format(b"AB24"), Some(vk::Format::R8G8B8A8_UNORM));
        assert_eq!(format(b"XR30"), Some(vk::Format::A2R10G10B10_UNORM_PACK32));
        assert_eq!(format(b"NV12"), None);
    }

    #[test]
    fn allocation_bounds_precede_native_calls() {
        assert_eq!(super::rgba_bytes(64, 64, 2).unwrap(), 32768);
        for (w, h, layers) in [
            (0, 64, 1),
            (64, 0, 1),
            (64, 64, 0),
            (64, 64, 3),
            (u32::MAX, u32::MAX, 2),
        ] {
            assert!(super::rgba_bytes(w, h, layers).is_err());
        }
    }

    #[test]
    fn resolves_render_node_from_char_uevent_devname() {
        let (base, sys, dev) = mock_roots("uevent");
        touch(&dev.join("dri/renderD129"));
        let char_dir = sys.join("dev/char/226:129");
        std::fs::create_dir_all(&char_dir).unwrap();
        std::fs::write(
            char_dir.join("uevent"),
            "MAJOR=226\nMINOR=129\nDEVNAME=dri/renderD129\nDEVTYPE=drm_minor\n",
        )
        .unwrap();

        let got = super::resolve_render_node_from_dev(&sys, &dev, 226, 129);
        assert_eq!(got, Some(dev.join("dri/renderD129")));
        // Negative major/minor rejected.
        assert_eq!(
            super::resolve_render_node_from_dev(&sys, &dev, -1, 129),
            None
        );
        // Unknown node returns None.
        assert_eq!(
            super::resolve_render_node_from_dev(&sys, &dev, 226, 130),
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_render_node_from_uevent_rejects_invalid_devname() {
        let (base, sys, dev) = mock_roots("bad-devname");
        touch(&dev.join("dri/card0"));
        touch(&dev.join("dri/renderD128"));
        let char_dir = sys.join("dev/char/226:0");
        std::fs::create_dir_all(&char_dir).unwrap();
        std::fs::write(char_dir.join("uevent"), "DEVNAME=dri/card0\n").unwrap();
        assert_eq!(
            super::resolve_render_node_from_dev(&sys, &dev, 226, 0),
            None
        );

        let traversal = sys.join("dev/char/226:128");
        std::fs::create_dir_all(&traversal).unwrap();
        std::fs::write(traversal.join("uevent"), "DEVNAME=../dri/renderD128\n").unwrap();
        assert_eq!(
            super::resolve_render_node_from_dev(&sys, &dev, 226, 128),
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_render_node_from_char_symlink_fallback() {
        let (base, sys, dev) = mock_roots("symlink");
        touch(&dev.join("dri/renderD129"));
        let real_target = base.join("sys/devices/pci0000:00/0000:03:00.0/drm/renderD129");
        std::fs::create_dir_all(&real_target).unwrap();
        // No uevent file inside real_target: must fall back to symlink basename.
        std::os::unix::fs::symlink(&real_target, sys.join("dev/char/226:129")).unwrap();

        let got = super::resolve_render_node_from_dev(&sys, &dev, 226, 129);
        assert_eq!(got, Some(dev.join("dri/renderD129")));
        // Symlink to a non-render node (card1) is ignored.
        let card_target = base.join("sys/devices/pci0000:00/0000:03:00.0/drm/card1");
        std::fs::create_dir_all(&card_target).unwrap();
        touch(&dev.join("dri/card1"));
        std::os::unix::fs::symlink(&card_target, sys.join("dev/char/226:1")).unwrap();
        assert_eq!(
            super::resolve_render_node_from_dev(&sys, &dev, 226, 1),
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_render_node_from_pci_bus_info_in_hybrid_gpu_sysfs() {
        let (base, sys, dev) = mock_roots("hybrid-pci");
        touch(&dev.join("dri/renderD128"));
        touch(&dev.join("dri/renderD129"));
        // iGPU on renderD128
        let igpu = sys.join("class/drm/renderD128/device");
        std::fs::create_dir_all(&igpu).unwrap();
        std::fs::write(
            igpu.join("uevent"),
            "DRIVER=i915\nPCI_SLOT_NAME=0000:00:02.0\n",
        )
        .unwrap();
        // dGPU on renderD129 (uppercase hex to test case-insensitive matching)
        let dgpu = sys.join("class/drm/renderD129/device");
        std::fs::create_dir_all(&dgpu).unwrap();
        std::fs::write(
            dgpu.join("uevent"),
            "DRIVER=amdgpu\nPCI_SLOT_NAME=0000:0A:00.1\n",
        )
        .unwrap();
        // Non-render entry ignored
        let card = sys.join("class/drm/card0/device");
        std::fs::create_dir_all(&card).unwrap();
        std::fs::write(card.join("uevent"), "PCI_SLOT_NAME=0000:0a:00.1\n").unwrap();

        let dgpu_pci = super::PciBusInfo {
            domain: 0,
            bus: 0x0a,
            device: 0,
            function: 1,
        };
        assert_eq!(dgpu_pci.slot_name(), "0000:0a:00.1");
        assert_eq!(
            super::resolve_render_node_from_pci(&sys, &dev, dgpu_pci),
            Some(dev.join("dri/renderD129"))
        );

        let igpu_pci = super::PciBusInfo {
            domain: 0,
            bus: 0,
            device: 2,
            function: 0,
        };
        assert_eq!(
            super::resolve_render_node_from_pci(&sys, &dev, igpu_pci),
            Some(dev.join("dri/renderD128"))
        );

        let missing_pci = super::PciBusInfo {
            domain: 0,
            bus: 0xff,
            device: 0,
            function: 0,
        };
        assert_eq!(
            super::resolve_render_node_from_pci(&sys, &dev, missing_pci),
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_sysfs_prefers_drm_major_minor_and_falls_back_to_pci() {
        let (base, sys, dev) = mock_roots("fallback");
        touch(&dev.join("dri/renderD128"));
        touch(&dev.join("dri/renderD129"));
        let char_dir = sys.join("dev/char/226:128");
        std::fs::create_dir_all(&char_dir).unwrap();
        std::fs::write(char_dir.join("uevent"), "DEVNAME=dri/renderD128\n").unwrap();
        let dgpu = sys.join("class/drm/renderD129/device");
        std::fs::create_dir_all(&dgpu).unwrap();
        std::fs::write(dgpu.join("uevent"), "PCI_SLOT_NAME=0000:03:00.0\n").unwrap();

        let pci_129 = super::PciBusInfo {
            domain: 0,
            bus: 3,
            device: 0,
            function: 0,
        };
        // DRM major/minor wins when present and valid.
        assert_eq!(
            super::resolve_render_node_sysfs(&sys, &dev, Some((226, 128)), Some(pci_129)),
            Some(dev.join("dri/renderD128"))
        );
        // Falls back to PCI when DRM major/minor is missing or unresolved.
        assert_eq!(
            super::resolve_render_node_sysfs(&sys, &dev, None, Some(pci_129)),
            Some(dev.join("dri/renderD129"))
        );
        assert_eq!(
            super::resolve_render_node_sysfs(&sys, &dev, Some((226, 199)), Some(pci_129)),
            Some(dev.join("dri/renderD129"))
        );
        // Returns None when /dev/dri/renderD* node is absent even if sysfs has metadata.
        std::fs::remove_file(dev.join("dri/renderD129")).unwrap();
        assert_eq!(
            super::resolve_render_node_sysfs(&sys, &dev, None, Some(pci_129)),
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn select_hardware_prefers_discrete_and_honors_env_overrides() {
        use ash::vk::PhysicalDeviceType as T;
        // Hybrid laptop: CPU (lavapipe), Intel iGPU, NVIDIA dGPU.
        let hybrid = [
            (T::CPU, 0x10005),
            (T::INTEGRATED_GPU, 0x8086),
            (T::DISCRETE_GPU, 0x10DE),
        ];
        // Default skips CPU and prefers discrete over integrated regardless of ICD order.
        assert_eq!(super::select_hardware_index(&hybrid, None, None), Some(2));
        // SNAILXR_GPU_INDEX indexes into the hardware-only list (0=Intel iGPU, 1=NVIDIA dGPU).
        assert_eq!(
            super::select_hardware_index(&hybrid, Some("0"), None),
            Some(1)
        );
        assert_eq!(
            super::select_hardware_index(&hybrid, Some("1"), None),
            Some(2)
        );
        // Out-of-range index falls back to vendor / discrete preference.
        assert_eq!(
            super::select_hardware_index(&hybrid, Some("9"), Some("0x8086")),
            Some(1)
        );
        // SNAILXR_GPU_VENDOR accepts hex with or without 0x, any case.
        assert_eq!(
            super::select_hardware_index(&hybrid, None, Some("8086")),
            Some(1)
        );
        assert_eq!(
            super::select_hardware_index(&hybrid, None, Some("0X10de")),
            Some(2)
        );
        // AMD APU + discrete AMD dGPU.
        let amd_hybrid = [(T::INTEGRATED_GPU, 0x1002), (T::DISCRETE_GPU, 0x1002)];
        assert_eq!(
            super::select_hardware_index(&amd_hybrid, None, None),
            Some(1)
        );
        // Software-only system returns None (never silently picks CPU).
        let cpu_only = [(T::CPU, 0x10005)];
        assert_eq!(super::select_hardware_index(&cpu_only, None, None), None);
    }
}
