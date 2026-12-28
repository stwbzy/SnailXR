//! Headless Vulkan compute smoke tests compatible with Mesa Lavapipe.
//!
//! When `SNAILXR_GPU_TEST_SOFTWARE=1` is set (as in `.github/workflows/gpu-lavapipe.yml`),
//! these tests run on Mesa Lavapipe without requiring a physical GPU or DMA-BUF extensions.

#[cfg(test)]
mod tests {
    use ash::vk;

    use crate::device::{GpuDevice, GpuError};
    use crate::dmabuf::{DynamicSbsNv12Pipeline, VaapiNv12Target};
    use crate::vaapi_encoder::{PixelFormat, VaapiSurfaceDescriptor};

    const CORE_SHADERS: &[(&str, &[u8])] = &[
        (
            "calibration_scene",
            include_bytes!("../assets/calibration_scene.spv"),
        ),
        (
            "dynamic_sbs_fine",
            include_bytes!("../assets/dynamic_sbs_fine.spv"),
        ),
        (
            "dynamic_sbs_nv12",
            include_bytes!("../assets/dynamic_sbs_nv12.spv"),
        ),
        (
            "dynamic_sbs_p010",
            include_bytes!("../assets/dynamic_sbs_p010.spv"),
        ),
        (
            "fine_chroma_nv12",
            include_bytes!("../assets/fine_chroma_nv12.spv"),
        ),
        (
            "fine_chroma_p010",
            include_bytes!("../assets/fine_chroma_p010.spv"),
        ),
        ("shrink_eyes", include_bytes!("../assets/shrink_eyes.spv")),
        (
            "spectator_rgba",
            include_bytes!("../assets/spectator_rgba.spv"),
        ),
        ("ssw_depth", include_bytes!("../assets/ssw_depth.spv")),
        ("ssw_halve", include_bytes!("../assets/ssw_halve.spv")),
        (
            "ssw_halve_r16",
            include_bytes!("../assets/ssw_halve_r16.spv"),
        ),
        ("ssw_motion", include_bytes!("../assets/ssw_motion.spv")),
    ];

    const HSAA_SPV: &[u8] = include_bytes!("../assets/hsaa.spv");

    /// Parses SPIR-V capability IDs (`OpCapability = 17`) and extension names
    /// (`OpExtension = 10`) directly from a compiled `.spv` word stream.
    fn inspect_spirv(words: &[u32]) -> (Vec<u32>, Vec<String>) {
        assert!(words.len() >= 5 && words[0] == 0x0723_0203);
        let mut caps = Vec::new();
        let mut exts = Vec::new();
        let mut idx = 5;
        while idx < words.len() {
            let header = words[idx];
            let word_count = (header >> 16) as usize;
            let opcode = header & 0xFFFF;
            assert!(
                word_count >= 1 && idx + word_count <= words.len(),
                "corrupt SPIR-V instruction at word {idx}"
            );
            if opcode == 17 && word_count >= 2 {
                caps.push(words[idx + 1]);
            } else if opcode == 10 && word_count >= 2 {
                let mut bytes = Vec::new();
                for &w in &words[idx + 1..idx + word_count] {
                    bytes.extend_from_slice(&w.to_le_bytes());
                }
                if let Some(nul) = bytes.iter().position(|&b| b == 0) {
                    bytes.truncate(nul);
                }
                if let Ok(s) = String::from_utf8(bytes) {
                    exts.push(s);
                }
            }
            idx += word_count;
        }
        (caps, exts)
    }

    fn smoke_device() -> Option<GpuDevice> {
        let software = std::env::var("SNAILXR_GPU_TEST_SOFTWARE").is_ok_and(|v| v == "1");
        match GpuDevice::create_compute_test(software) {
            Ok(gpu) => Some(gpu),
            Err(error) => {
                if software {
                    panic!(
                        "SNAILXR_GPU_TEST_SOFTWARE=1 requested Lavapipe but Vulkan init failed: {error}"
                    );
                }
                eprintln!(
                    "SKIP: no Vulkan device ({error}); set SNAILXR_GPU_TEST_SOFTWARE=1 for Lavapipe"
                );
                None
            }
        }
    }

    /// Synthetic portability gate: every shipped compute shader uses only
    /// vendor-neutral Vulkan 1.1 SPIR-V capabilities (no Intel XMX/DPAS, no
    /// cooperative matrix, no vendor extensions, no subgroup assumptions).
    #[test]
    fn all_compute_spirv_shaders_are_vendor_neutral_vulkan_1_1() {
        // Allowed SPIR-V Capability IDs:
        // 1 = Shader, 49 = StorageImageExtendedFormats, 50 = ImageQuery,
        // 5345 = VulkanMemoryModel (only HSAA).
        const ALLOWED_CORE: &[u32] = &[1, 49, 50];
        const ALLOWED_HSAA: &[u32] = &[1, 49, 50, 5345];

        for &(name, spv) in CORE_SHADERS {
            let words: Vec<u32> = spv
                .as_chunks::<4>()
                .0
                .iter()
                .map(|c| u32::from_le_bytes(*c))
                .collect();
            let (caps, exts) = inspect_spirv(&words);
            for cap in caps {
                assert!(
                    ALLOWED_CORE.contains(&cap),
                    "{name}: unexpected non-portable SPIR-V capability {cap}"
                );
            }
            assert!(
                exts.is_empty(),
                "{name}: unexpected SPIR-V extensions {exts:?}"
            );
        }

        let hsaa_words: Vec<u32> = HSAA_SPV
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let (caps, exts) = inspect_spirv(&hsaa_words);
        for cap in caps {
            assert!(
                ALLOWED_HSAA.contains(&cap),
                "hsaa: unexpected non-portable SPIR-V capability {cap}"
            );
        }
        for ext in exts {
            assert_eq!(
                ext, "SPV_KHR_vulkan_memory_model",
                "hsaa: unexpected SPIR-V extension {ext}"
            );
        }
    }

    #[test]
    fn lavapipe_smoke_all_core_compute_spirv_modules_load() {
        let Some(gpu) = smoke_device() else {
            return;
        };
        assert!(
            gpu.has_storage_image_extended_formats(),
            "device should enable shaderStorageImageExtendedFormats when supported"
        );
        let dev = &gpu.0.device;
        let mut shaders: Vec<(&str, &[u8])> = CORE_SHADERS.to_vec();
        if gpu.has_vulkan_memory_model() {
            shaders.push(("hsaa", HSAA_SPV));
        }
        for (name, spv) in shaders {
            assert!(
                spv.len() >= 20 && spv.len().is_multiple_of(4),
                "{name}: invalid SPIR-V byte length {}",
                spv.len()
            );
            let words: Vec<u32> = spv
                .as_chunks::<4>()
                .0
                .iter()
                .map(|chunk| u32::from_le_bytes(*chunk))
                .collect();
            assert_eq!(words[0], 0x0723_0203, "{name}: bad SPIR-V magic");
            // SAFETY: aligned SPIR-V words verified above; module is destroyed immediately.
            let module = unsafe {
                dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&words), None)
            }
            .unwrap_or_else(|e| panic!("{name}: vkCreateShaderModule failed: {e:?}"));
            // SAFETY: `module` was just created on `dev`.
            unsafe { dev.destroy_shader_module(module, None) };
        }
    }

    /// Simulates an AMD `radeonsi` 2-object VA-API DMA-BUF layout (separate BOs
    /// for Y and UV planes) and verifies both clean import + compute composition
    /// and clean rejection of an unsupported DRM format modifier.
    #[test]
    fn synthetic_amd_two_object_vaapi_dmabuf_and_modifier_validation() {
        use std::os::fd::{FromRawFd, OwnedFd};

        let Ok(gpu) = GpuDevice::create_external() else {
            eprintln!("SKIP: external DMA-BUF Vulkan device unavailable");
            return;
        };

        let alloc_linear_plane = |width: u32,
                                  height: u32,
                                  format: vk::Format|
         -> Result<
            (OwnedFd, u32, u32, u32, vk::Image, vk::DeviceMemory),
            GpuError,
        > {
            let dev = &gpu.0.device;
            let mut ext_mem = vk::ExternalMemoryImageCreateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let info = vk::ImageCreateInfo::default()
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
                .tiling(vk::ImageTiling::LINEAR)
                .usage(
                    vk::ImageUsageFlags::STORAGE
                        | vk::ImageUsageFlags::TRANSFER_SRC
                        | vk::ImageUsageFlags::TRANSFER_DST,
                )
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .initial_layout(vk::ImageLayout::UNDEFINED)
                .push_next(&mut ext_mem);
            // SAFETY: valid POD create info.
            let image = unsafe { dev.create_image(&info, None) }?;
            let req = unsafe { dev.get_image_memory_requirements(image) };
            let mem_type = gpu
                .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
                .or_else(|_| {
                    gpu.memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::empty())
                })?;
            let mut export_info = vk::ExportMemoryAllocateInfo::default()
                .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
            let mut ded = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_type)
                .push_next(&mut export_info)
                .push_next(&mut ded);
            let memory = unsafe { dev.allocate_memory(&alloc, None) }?;
            unsafe { dev.bind_image_memory(image, memory, 0) }?;
            let layout = unsafe {
                dev.get_image_subresource_layout(
                    image,
                    vk::ImageSubresource {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        array_layer: 0,
                    },
                )
            };
            let ext_fd = ash::khr::external_memory_fd::Device::new(&gpu.0.instance, dev);
            let raw = unsafe {
                ext_fd.get_memory_fd(
                    &vk::MemoryGetFdInfoKHR::default()
                        .memory(memory)
                        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT),
                )
            }?;
            let fd = unsafe { OwnedFd::from_raw_fd(raw) };
            Ok((
                fd,
                req.size as u32,
                layout.offset as u32,
                layout.row_pitch as u32,
                image,
                memory,
            ))
        };

        let (w, h) = (128, 64);
        let (y_fd, y_size, y_off, y_pitch, y_src_img, y_src_mem) =
            alloc_linear_plane(w, h, vk::Format::R8_UNORM).expect("alloc Y linear DMA-BUF");
        let (uv_fd, uv_size, uv_off, uv_pitch, uv_src_img, uv_src_mem) =
            alloc_linear_plane(w / 2, h / 2, vk::Format::R8G8_UNORM)
                .expect("alloc UV linear DMA-BUF");

        // 1. Bogus unsupported DRM modifier must be rejected cleanly before vkCreateImage.
        let bad_desc = VaapiSurfaceDescriptor {
            dmabuf_fd: y_fd.try_clone().unwrap(),
            uv_dmabuf_fd: uv_fd.try_clone().unwrap(),
            width: w,
            height: h,
            aligned_width: w,
            aligned_height: h,
            object_size: y_size,
            uv_object_size: uv_size,
            drm_modifier: 0x0100_0000_0000_BEEF,
            uv_drm_modifier: 0,
            y_offset: y_off,
            y_pitch,
            uv_offset: uv_off,
            uv_pitch,
            pixel_format: PixelFormat::Nv12,
        };
        assert!(
            matches!(
                VaapiNv12Target::from_va_descriptor(&gpu, bad_desc),
                Err(GpuError::Invalid(_))
            ),
            "unsupported DRM modifier must fail cleanly with GpuError::Invalid"
        );

        // 2. Two distinct DMA-BUF objects (AMD radeonsi separate-BO layout) import & compose cleanly.
        let two_obj_desc = VaapiSurfaceDescriptor {
            dmabuf_fd: y_fd,
            uv_dmabuf_fd: uv_fd,
            width: w,
            height: h,
            aligned_width: w,
            aligned_height: h,
            object_size: y_size,
            uv_object_size: uv_size,
            drm_modifier: 0,
            uv_drm_modifier: 0,
            y_offset: y_off,
            y_pitch,
            uv_offset: uv_off,
            uv_pitch,
            pixel_format: PixelFormat::Nv12,
        };
        let target = VaapiNv12Target::from_va_descriptor(&gpu, two_obj_desc)
            .expect("2-object AMD-style NV12 DMA-BUF import should succeed");
        let mut pipe = DynamicSbsNv12Pipeline::new(&gpu).expect("compositor pipeline");
        pipe.dispatch_composited(
            None,
            None,
            &target,
            None,
            None,
            &crate::dmabuf::CompositorRenderParams {
                has_scene_eyes: false,
                ..Default::default()
            },
        )
        .expect("compose into 2-object NV12 DMA-BUF target");
        drop(pipe);
        drop(target);
        // SAFETY: all GPU work completed and imported handles dropped.
        unsafe {
            gpu.0.device.destroy_image(y_src_img, None);
            gpu.0.device.free_memory(y_src_mem, None);
            gpu.0.device.destroy_image(uv_src_img, None);
            gpu.0.device.free_memory(uv_src_mem, None);
        }
    }
}
