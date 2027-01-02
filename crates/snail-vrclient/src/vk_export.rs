//! OpenVR `IVRCompositor::Submit` / `IVROverlay` adapter over the shared
//! `snail-vk-export` GPU-to-GPU Vulkan DMA-BUF + `SYNC_FD` export pool.

use ash::{vk, vk::Handle};
use snail_local_ipc::UnregisterImageMsg;
pub use snail_vk_export::{
    required_device_extensions, ExportOutcome,
    REQUIRED_DEVICE_EXTENSIONS_NATIVE as REQUIRED_DEVICE_EXTENSIONS,
    REQUIRED_DEVICE_EXTENSIONS_PROTON, REQUIRED_INSTANCE_EXTENSIONS,
};
use snail_vk_export::{CopyExportRequest, ExportPoolKind, SrcLayoutMode, VulkanExportContext};

use crate::abi::VRVulkanTextureData_t;

pub fn select_vulkan_physical_device(instance_raw: usize) -> Option<u64> {
    if instance_raw == 0 {
        return None;
    }
    // SAFETY: Caller guarantees `instance_raw` is a live `VkInstance` handle created by app.
    unsafe { snail_vk_export::select_physical_device(vk::Instance::from_raw(instance_raw as u64)) }
        .map(|pd| pd.as_raw())
}

pub struct VulkanExportBridge {
    inner: VulkanExportContext,
    next_image_id: u64,
}

impl VulkanExportBridge {
    /// Borrows the game's Vulkan handles from `VRVulkanTextureData_t` without taking ownership
    /// of `VkInstance`/`VkDevice`/`VkQueue`.
    pub fn for_texture(tex: &VRVulkanTextureData_t) -> Result<Self, String> {
        let bridge = Self::for_overlay_texture(tex)?;
        if !bridge.has_mem_fd_ext() {
            return Err("vkGetMemoryFdKHR unavailable on VkDevice".into());
        }
        Ok(bridge)
    }

    /// Borrows Vulkan handles for an auxiliary/dashboard overlay texture, allowing a safe
    /// staging-buffer readback fallback when `vkGetMemoryFdKHR` is absent on the app's device.
    pub fn for_overlay_texture(tex: &VRVulkanTextureData_t) -> Result<Self, String> {
        if tex.m_pInstance.is_null()
            || tex.m_pPhysicalDevice.is_null()
            || tex.m_pDevice.is_null()
            || tex.m_pQueue.is_null()
        {
            return Err("null Vulkan handle in VRVulkanTextureData_t".into());
        }
        // SAFETY: app guarantees handles in VRVulkanTextureData_t stay live during submission.
        let inner = unsafe {
            VulkanExportContext::from_raw_handles(
                vk::Instance::from_raw(tex.m_pInstance as u64),
                vk::PhysicalDevice::from_raw(tex.m_pPhysicalDevice as u64),
                vk::Device::from_raw(tex.m_pDevice as u64),
                vk::Queue::from_raw(tex.m_pQueue as u64),
                tex.m_nQueueFamilyIndex,
            )
        }?;
        Ok(Self {
            inner,
            next_image_id: 1,
        })
    }

    pub fn has_mem_fd_ext(&self) -> bool {
        self.inner.has_mem_fd_ext()
    }

    pub fn readback_rgba(
        &mut self,
        tex: &VRVulkanTextureData_t,
        src_array_layer: u32,
    ) -> Result<Vec<u8>, String> {
        self.inner.readback_rgba(
            vk::Image::from_raw(tex.m_nImage),
            src_array_layer,
            tex.m_nWidth,
            tex.m_nHeight,
            vk::Format::from_raw(tex.m_nFormat as i32),
        )
    }

    pub fn matches_device(&self, tex: &VRVulkanTextureData_t) -> bool {
        self.inner.matches_device(
            vk::Device::from_raw(tex.m_pDevice as u64),
            tex.m_nQueueFamilyIndex,
        )
    }

    pub fn submit_copy(
        &mut self,
        eye: u8,
        tex: &VRVulkanTextureData_t,
        src_array_layer: u32,
    ) -> Result<ExportOutcome, String> {
        self.submit_copy_into(
            ExportPoolKind::Main,
            u64::from(eye),
            tex,
            src_array_layer,
            false,
        )
    }

    /// Exports an auxiliary texture (overlay or skybox override) using a separate slot pool
    /// and waits cleanly on its copy fence so `RegisterImage` completes before use.
    pub fn submit_aux_copy(
        &mut self,
        owner_key: u64,
        tex: &VRVulkanTextureData_t,
        src_array_layer: u32,
    ) -> Result<ExportOutcome, String> {
        self.submit_copy_into(ExportPoolKind::Aux, owner_key, tex, src_array_layer, true)
    }

    /// Releases any auxiliary export slot pinned by `owner_key` and returns `UnregisterImageMsg`.
    pub fn clear_aux_owner(&mut self, owner_key: u64) -> Option<UnregisterImageMsg> {
        self.inner.clear_aux_owner(owner_key)
    }

    fn submit_copy_into(
        &mut self,
        pool: ExportPoolKind,
        owner_key: u64,
        tex: &VRVulkanTextureData_t,
        src_array_layer: u32,
        wait_sync: bool,
    ) -> Result<ExportOutcome, String> {
        let next_id = &mut self.next_image_id;
        self.inner.export_copy(
            CopyExportRequest {
                pool,
                owner_key,
                src_image: vk::Image::from_raw(tex.m_nImage),
                src_array_layer,
                src_layout: SrcLayoutMode::TransferSrc,
                width: tex.m_nWidth,
                height: tex.m_nHeight,
                sample_count: tex.m_nSampleCount,
                format: vk::Format::from_raw(tex.m_nFormat as i32),
                wait_sync,
            },
            || {
                let id = *next_id;
                *next_id = id.checked_add(1).unwrap_or(1);
                id
            },
        )
    }
}
