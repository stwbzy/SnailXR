//! Headless Vulkan compute smoke tests compatible with Mesa Lavapipe.
//!
//! When `SNAILXR_GPU_TEST_SOFTWARE=1` is set (as in `.github/workflows/gpu-lavapipe.yml`),
//! these tests run on Mesa Lavapipe without requiring a physical GPU or DMA-BUF extensions.

#[cfg(test)]
mod tests {
    use ash::vk;

    use crate::device::GpuDevice;

    const SHADERS: &[(&str, &[u8])] = &[
        (
            "dynamic_sbs_nv12",
            include_bytes!("../assets/dynamic_sbs_nv12.spv"),
        ),
        (
            "dynamic_sbs_p010",
            include_bytes!("../assets/dynamic_sbs_p010.spv"),
        ),
        ("ssw_motion", include_bytes!("../assets/ssw_motion.spv")),
        ("ssw_halve", include_bytes!("../assets/ssw_halve.spv")),
        (
            "ssw_halve_r16",
            include_bytes!("../assets/ssw_halve_r16.spv"),
        ),
    ];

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

    #[test]
    fn lavapipe_smoke_all_core_compute_spirv_modules_load() {
        let Some(gpu) = smoke_device() else {
            return;
        };
        let dev = &gpu.0.device;
        for (name, spv) in SHADERS {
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
}
