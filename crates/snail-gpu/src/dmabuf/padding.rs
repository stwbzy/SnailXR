//! Pure Vulkan image-copy padding & data types for DMA-BUF / NV12 / P010 surfaces.
#![forbid(unsafe_code)]

use ash::vk;

/// Parameters describing one external DMA-BUF plane layout for Vulkan import.
#[derive(Clone, Copy, Debug)]
pub struct ExternalDmaBufPlaneDesc {
    pub width: u32,
    pub height: u32,
    pub vk_format: vk::Format,
    pub sample_count: vk::SampleCountFlags,
    pub drm_modifier: u64,
    pub plane_count: u8,
    pub offsets: [u64; 4],
    pub strides: [u64; 4],
    pub mem_size: u64,
}

/// Hardware zero-copy encode backend backing [`super::ZeroCopyVideoSession`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncodeBackendKind {
    Vaapi,
    Nvenc,
    /// Opt-in pure-Rust Vulkan Video (`VK_KHR_video_encode_*`) backend (RFC-0012).
    VkVideo,
}

/// Explicit encoder backend selection parsed from `SNAILXR_ENCODER`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EncoderPreference {
    Auto,
    Vaapi,
    Nvenc,
    VkVideo,
}

/// Parses `SNAILXR_ENCODER` (`auto`, `vaapi`, `nvenc`, `vkvideo`/`vulkan`).
pub fn parse_encoder_preference(raw: Option<&str>) -> EncoderPreference {
    let Some(val) = raw else {
        return EncoderPreference::Auto;
    };
    match val.trim().to_ascii_lowercase().as_str() {
        "vkvideo" | "vulkan" | "vulkan-video" | "vk_video" => EncoderPreference::VkVideo,
        "vaapi" | "va" => EncoderPreference::Vaapi,
        "nvenc" | "cuda" => EncoderPreference::Nvenc,
        _ => EncoderPreference::Auto,
    }
}

/// Reads the process `SNAILXR_ENCODER` override (defaults to [`EncoderPreference::Auto`]).
pub fn configured_encoder_preference() -> EncoderPreference {
    let raw = std::env::var("SNAILXR_ENCODER").ok();
    parse_encoder_preference(raw.as_deref())
}

/// Measured per-stage timing breakdown for one zero-copy composited encode.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CompositedEncodeTimings {
    /// CPU wall duration across Vulkan dispatch, external sync wait, and fence wait.
    pub vk_compose_wall_ns: u64,
    /// GPU shader compute duration from Vulkan timestamp queries when supported.
    pub vk_shader_gpu_ns: Option<u64>,
    /// VA-API hardware encode, sync, and bitstream map duration.
    pub vaapi_encode_ns: u64,
}

/// Computes non-overlapping `vk::ImageCopy` regions that replicate the bottom
/// visible row and right visible column across any VA-API surface alignment
/// padding (e.g. `1080..1088` on 1080p HEVC).
///
/// Leaving bottom rows uninitialized (`U=0, V=0`) causes Intel iHD HEVC CBR at
/// lower bitrates (`30 Mbps`) to bleed magenta/pink chroma drift across the
/// frame via SAO and inter-frame prediction.
pub(super) fn nv12_plane_padding_copies(
    visible_w: u32,
    visible_h: u32,
    aligned_w: u32,
    aligned_h: u32,
) -> Vec<vk::ImageCopy> {
    if visible_w == 0 || visible_h == 0 || (aligned_w <= visible_w && aligned_h <= visible_h) {
        return Vec::new();
    }
    let layer = vk::ImageSubresourceLayers {
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: 1,
    };
    let mut copies = Vec::new();
    for y in visible_h..aligned_h {
        copies.push(vk::ImageCopy {
            src_subresource: layer,
            src_offset: vk::Offset3D {
                x: 0,
                y: (visible_h - 1) as i32,
                z: 0,
            },
            dst_subresource: layer,
            dst_offset: vk::Offset3D {
                x: 0,
                y: y as i32,
                z: 0,
            },
            extent: vk::Extent3D {
                width: visible_w,
                height: 1,
                depth: 1,
            },
        });
    }
    for x in visible_w..aligned_w {
        copies.push(vk::ImageCopy {
            src_subresource: layer,
            src_offset: vk::Offset3D {
                x: (visible_w - 1) as i32,
                y: 0,
                z: 0,
            },
            dst_subresource: layer,
            dst_offset: vk::Offset3D {
                x: x as i32,
                y: 0,
                z: 0,
            },
            extent: vk::Extent3D {
                width: 1,
                height: visible_h,
                depth: 1,
            },
        });
        for y in visible_h..aligned_h {
            copies.push(vk::ImageCopy {
                src_subresource: layer,
                src_offset: vk::Offset3D {
                    x: (visible_w - 1) as i32,
                    y: (visible_h - 1) as i32,
                    z: 0,
                },
                dst_subresource: layer,
                dst_offset: vk::Offset3D {
                    x: x as i32,
                    y: y as i32,
                    z: 0,
                },
                extent: vk::Extent3D {
                    width: 1,
                    height: 1,
                    depth: 1,
                },
            });
        }
    }
    copies
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoder_preference_parses_env_values() {
        assert_eq!(parse_encoder_preference(None), EncoderPreference::Auto);
        assert_eq!(parse_encoder_preference(Some("")), EncoderPreference::Auto);
        assert_eq!(
            parse_encoder_preference(Some("auto")),
            EncoderPreference::Auto
        );
        assert_eq!(
            parse_encoder_preference(Some("vkvideo")),
            EncoderPreference::VkVideo
        );
        assert_eq!(
            parse_encoder_preference(Some(" VKVIDEO ")),
            EncoderPreference::VkVideo
        );
        assert_eq!(
            parse_encoder_preference(Some("vulkan")),
            EncoderPreference::VkVideo
        );
        assert_eq!(
            parse_encoder_preference(Some("vaapi")),
            EncoderPreference::Vaapi
        );
        assert_eq!(
            parse_encoder_preference(Some("nvenc")),
            EncoderPreference::Nvenc
        );
    }
}
