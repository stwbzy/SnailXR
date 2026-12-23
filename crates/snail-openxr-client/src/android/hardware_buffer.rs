//! Import of a decoder's `AHardwareBuffer` as a Vulkan image, and the YCbCr
//! conversion that reads it. Shared by the PC picture and the monitor's layer.

use std::ffi::c_void;
use std::ptr::NonNull;

use ash::vk;

use super::{AndroidHardwareBufferFormatReport, BootstrapError, VulkanContext};

impl VulkanContext {
    /// The Vulkan interpretation of `buffer`.
    ///
    /// # Safety
    /// `buffer` is a live `AHardwareBuffer` for the complete call.
    pub(super) unsafe fn hardware_buffer_format(
        &self,
        buffer: NonNull<c_void>,
    ) -> Result<AndroidHardwareBufferFormatReport, BootstrapError> {
        let loader = ash::android::external_memory_android_hardware_buffer::Device::new(
            &self.instance,
            self.device(),
        );
        let mut format = vk::AndroidHardwareBufferFormatPropertiesANDROID::default();
        let mut properties =
            vk::AndroidHardwareBufferPropertiesANDROID::default().push_next(&mut format);
        // SAFETY: guaranteed by the caller; the extension was enabled when the
        // OpenXR-selected device was created.
        unsafe {
            loader.get_android_hardware_buffer_properties(
                buffer.as_ptr().cast::<vk::AHardwareBuffer>(),
                &mut properties,
            )
        }
        .map_err(|error| BootstrapError::new("query Vulkan Android hardware buffer", error))?;

        Ok(AndroidHardwareBufferFormatReport {
            allocation_size: properties.allocation_size,
            memory_type_bits: properties.memory_type_bits,
            format: format.format.as_raw(),
            external_format: format.external_format,
            format_features: format.format_features.as_raw(),
            component_r: format.sampler_ycbcr_conversion_components.r.as_raw(),
            component_g: format.sampler_ycbcr_conversion_components.g.as_raw(),
            component_b: format.sampler_ycbcr_conversion_components.b.as_raw(),
            component_a: format.sampler_ycbcr_conversion_components.a.as_raw(),
            suggested_ycbcr_model: format.suggested_ycbcr_model.as_raw(),
            suggested_ycbcr_range: format.suggested_ycbcr_range.as_raw(),
            suggested_x_chroma_offset: format.suggested_x_chroma_offset.as_raw(),
            suggested_y_chroma_offset: format.suggested_y_chroma_offset.as_raw(),
        })
    }
}

/// Imports `buffer` as a sampled one-layer image. `image` and `memory` are
/// filled as they are created, so the caller owns them on error too. Returns
/// the image's requirements and the memory type it took.
///
/// # Safety
/// `buffer` is a live `AHardwareBuffer` of `extent` (its whole, physical size)
/// and one layer, `format` is what [`VulkanContext::hardware_buffer_format`]
/// said about it, and `device` is that context's device.
pub(super) unsafe fn import_hardware_buffer(
    device: &ash::Device,
    buffer: NonNull<c_void>,
    format: &AndroidHardwareBufferFormatReport,
    extent: (u32, u32),
    image: &mut vk::Image,
    memory: &mut vk::DeviceMemory,
) -> Result<(vk::MemoryRequirements, u32), BootstrapError> {
    let handle_type = vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID;
    let mut external_memory =
        vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_type);
    let mut external_format =
        vk::ExternalFormatANDROID::default().external_format(format.external_format);
    let image_info = vk::ImageCreateInfo::default()
        .push_next(&mut external_memory)
        .push_next(&mut external_format)
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::UNDEFINED)
        .extent(vk::Extent3D {
            width: extent.0,
            height: extent.1,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(vk::ImageUsageFlags::SAMPLED)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED);
    // SAFETY: pNext values and create info remain live for the call.
    *image = unsafe { device.create_image(&image_info, None) }
        .map_err(|error| BootstrapError::new("create imported Vulkan image", error))?;

    // SAFETY: the image belongs to this device and is not yet bound.
    let requirements = unsafe { device.get_image_memory_requirements(*image) };
    let compatible_memory_types = format.memory_type_bits & requirements.memory_type_bits;
    if compatible_memory_types == 0 {
        return Err(BootstrapError::new(
            "select imported Vulkan image memory",
            format!(
                "AHB bits {:#x} and image bits {:#x} do not intersect",
                format.memory_type_bits, requirements.memory_type_bits
            ),
        ));
    }
    let memory_type_index = compatible_memory_types.trailing_zeros();
    let mut import_info = vk::ImportAndroidHardwareBufferInfoANDROID::default()
        .buffer(buffer.as_ptr().cast::<vk::AHardwareBuffer>());
    let mut dedicated_info = vk::MemoryDedicatedAllocateInfo::default().image(*image);
    let allocation_info = vk::MemoryAllocateInfo::default()
        .push_next(&mut import_info)
        .push_next(&mut dedicated_info)
        .allocation_size(format.allocation_size)
        .memory_type_index(memory_type_index);
    // SAFETY: the AHB remains live and the allocation is dedicated to the
    // just-created image as required by the Android external-memory spec.
    *memory = unsafe { device.allocate_memory(&allocation_info, None) }
        .map_err(|error| BootstrapError::new("import Android Vulkan memory", error))?;
    // SAFETY: the imported allocation and image belong to this device and
    // have not previously been bound.
    unsafe { device.bind_image_memory(*image, *memory, 0) }
        .map_err(|error| BootstrapError::new("bind imported Vulkan image", error))?;
    Ok((requirements, memory_type_index))
}

/// The conversion of images of `format`, for their views and their sampler.
///
/// # Safety
/// `format` describes an external format `device` reported.
pub(super) unsafe fn create_ycbcr_conversion(
    device: &ash::Device,
    format: &AndroidHardwareBufferFormatReport,
) -> Result<vk::SamplerYcbcrConversion, BootstrapError> {
    // The PC NV12 compute shader averages each 2x2 RGB block (midpoint
    // chroma siting). Match it with MIDPOINT when the external format
    // supports it so colored text edges don't shift by 0.5 px.
    let (x_chroma_offset, y_chroma_offset) =
        if vk::FormatFeatureFlags::from_raw(format.format_features)
            .contains(vk::FormatFeatureFlags::MIDPOINT_CHROMA_SAMPLES)
        {
            (vk::ChromaLocation::MIDPOINT, vk::ChromaLocation::MIDPOINT)
        } else {
            (
                vk::ChromaLocation::from_raw(format.suggested_x_chroma_offset),
                vk::ChromaLocation::from_raw(format.suggested_y_chroma_offset),
            )
        };
    log::info!(
        "Vulkan YCbCr chroma siting: suggested=({}, {}) using=({}, {})",
        format.suggested_x_chroma_offset,
        format.suggested_y_chroma_offset,
        x_chroma_offset.as_raw(),
        y_chroma_offset.as_raw(),
    );
    let mut external_format =
        vk::ExternalFormatANDROID::default().external_format(format.external_format);
    let info = vk::SamplerYcbcrConversionCreateInfo::default()
        .push_next(&mut external_format)
        .format(vk::Format::UNDEFINED)
        .ycbcr_model(vk::SamplerYcbcrModelConversion::from_raw(
            format.suggested_ycbcr_model,
        ))
        .ycbcr_range(vk::SamplerYcbcrRange::from_raw(
            format.suggested_ycbcr_range,
        ))
        .components(vk::ComponentMapping {
            r: vk::ComponentSwizzle::from_raw(format.component_r),
            g: vk::ComponentSwizzle::from_raw(format.component_g),
            b: vk::ComponentSwizzle::from_raw(format.component_b),
            a: vk::ComponentSwizzle::from_raw(format.component_a),
        })
        .x_chroma_offset(x_chroma_offset)
        .y_chroma_offset(y_chroma_offset)
        .chroma_filter(vk::Filter::LINEAR)
        .force_explicit_reconstruction(false);
    // SAFETY: the properties came from a buffer of this format.
    unsafe { device.create_sampler_ycbcr_conversion(&info, None) }
        .map_err(|error| BootstrapError::new("create Vulkan YCbCr conversion", error))
}

/// A view of an imported image through `conversion`.
///
/// # Safety
/// `image` is a bound one-layer image of the format `conversion` was made for,
/// both on `device`.
pub(super) unsafe fn create_ycbcr_view(
    device: &ash::Device,
    image: vk::Image,
    conversion: vk::SamplerYcbcrConversion,
) -> Result<vk::ImageView, BootstrapError> {
    let mut view_conversion = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
    // Vulkan VUID-VkImageViewCreateInfo-pNext-01970: when SamplerYcbcrConversionInfo
    // is attached, view `components` must be IDENTITY because the conversion owns swizzle.
    let info = vk::ImageViewCreateInfo::default()
        .push_next(&mut view_conversion)
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk::Format::UNDEFINED)
        .components(vk::ComponentMapping::default())
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    // SAFETY: see the function contract.
    unsafe { device.create_image_view(&info, None) }
        .map_err(|error| BootstrapError::new("create imported Vulkan image view", error))
}

/// The sampler of `conversion`.
///
/// # Safety
/// `conversion` belongs to `device`.
pub(super) unsafe fn create_ycbcr_sampler(
    device: &ash::Device,
    conversion: vk::SamplerYcbcrConversion,
) -> Result<vk::Sampler, BootstrapError> {
    let mut sampler_conversion = vk::SamplerYcbcrConversionInfo::default().conversion(conversion);
    let info = vk::SamplerCreateInfo::default()
        .push_next(&mut sampler_conversion)
        .mag_filter(vk::Filter::LINEAR)
        .min_filter(vk::Filter::LINEAR)
        .mipmap_mode(vk::SamplerMipmapMode::NEAREST)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .min_lod(0.0)
        .max_lod(0.0);
    // SAFETY: see the function contract.
    unsafe { device.create_sampler(&info, None) }
        .map_err(|error| BootstrapError::new("create imported Vulkan sampler", error))
}
