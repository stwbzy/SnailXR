//! Direct zero-copy VA-API H.264 / HEVC hardware encoder (DRM_PRIME_2 surface export + BT.709 VUI).

use std::ffi::CString;
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::Path;

use ash::vk;
use snail_codec::AccessUnitDependency;
use snail_core::{ClockDomain, FrameId, TimestampNs};

use crate::EncodedAccessUnit;

/// Encoded YUV 4:2:0 pixel format / color depth for hardware zero-copy pipelines.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(i32)]
pub enum PixelFormat {
    /// 8-bit semi-planar YUV 4:2:0 (`NV12`: `R8_UNORM` Y + `R8G8_UNORM` UV).
    #[default]
    Nv12 = 0,
    /// 10-bit MSB-aligned semi-planar YUV 4:2:0 (`P010`: `R16_UNORM` Y + `R16G16_UNORM` UV).
    /// Valid only for HEVC Main10 and AV1 Main 10-bit (never H.264).
    P010 = 1,
}

impl PixelFormat {
    /// Decodes a raw C pixel-format discriminant (`0 = NV12`, `1 = P010`).
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Nv12),
            1 => Some(Self::P010),
            _ => None,
        }
    }

    /// Returns whether this format carries 10-bit samples (`P010`).
    pub const fn is_ten_bit(self) -> bool {
        matches!(self, Self::P010)
    }

    /// Returns the bit depth per luma/chroma component (`8` or `10`).
    pub const fn bit_depth(self) -> u8 {
        match self {
            Self::Nv12 => 8,
            Self::P010 => 10,
        }
    }

    /// Bytes occupied by one luma sample in linear memory (`1` for NV12, `2` for P010).
    pub const fn bytes_per_luma_sample(self) -> u32 {
        match self {
            Self::Nv12 => 1,
            Self::P010 => 2,
        }
    }

    /// Returns whether `codec` permits this pixel format (H.264 is always 8-bit NV12).
    pub const fn supported_by_codec(self, codec: VaapiCodec) -> bool {
        match self {
            Self::Nv12 => true,
            Self::P010 => matches!(codec, VaapiCodec::Hevc | VaapiCodec::Av1),
        }
    }

    /// Vulkan storage format for the luma (Y) plane.
    pub const fn y_vk_format(self) -> vk::Format {
        match self {
            Self::Nv12 => vk::Format::R8_UNORM,
            Self::P010 => vk::Format::R16_UNORM,
        }
    }

    /// Vulkan storage format for the interleaved chroma (UV) plane.
    pub const fn uv_vk_format(self) -> vk::Format {
        match self {
            Self::Nv12 => vk::Format::R8G8_UNORM,
            Self::P010 => vk::Format::R16G16_UNORM,
        }
    }
}

/// Supported hardware VA-API video codec families.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum VaapiCodec {
    /// ISO/IEC 14496-10 H.264 / AVC (High -> Main -> CBP fallback).
    H264 = 0,
    /// ISO/IEC 23008-2 H.265 / HEVC Main / Main 10 Profile.
    Hevc = 1,
    /// AOMedia AV1 Main profile, 8-bit or 10-bit 4:2:0.
    Av1 = 2,
}

/// Probes whether `render_node` exposes packed-header hardware VA-API encode
/// for `codec` (8-bit NV12).
pub fn supports_vaapi_codec(render_node: impl AsRef<Path>, codec: VaapiCodec) -> bool {
    supports_vaapi_codec_with_format(render_node, codec, PixelFormat::Nv12)
}

/// Probes whether `render_node` exposes packed-header hardware VA-API encode
/// for `codec` and `pixel_format` (`Nv12` 8-bit or `P010` 10-bit).
pub fn supports_vaapi_codec_with_format(
    render_node: impl AsRef<Path>,
    codec: VaapiCodec,
    pixel_format: PixelFormat,
) -> bool {
    if !pixel_format.supported_by_codec(codec) {
        return false;
    }
    #[cfg(not(snail_has_vaapi))]
    {
        let _ = (render_node, codec, pixel_format);
        false
    }
    #[cfg(snail_has_vaapi)]
    {
        let Ok(Some(path_str)) = Ok::<_, ()>(render_node.as_ref().to_str()) else {
            return false;
        };
        let Ok(node_c) = CString::new(path_str) else {
            return false;
        };
        // SAFETY: `node_c` is a valid NUL-terminated string.
        unsafe {
            ffi::snail_va_enc_supports_codec_fmt(node_c.as_ptr(), codec as i32, pixel_format as i32)
                != 0
        }
    }
}

#[derive(Debug)]
pub struct VaapiSurfaceDescriptor {
    pub dmabuf_fd: OwnedFd,
    pub uv_dmabuf_fd: OwnedFd,
    pub width: u32,
    pub height: u32,
    pub aligned_width: u32,
    pub aligned_height: u32,
    pub object_size: u32,
    pub uv_object_size: u32,
    pub drm_modifier: u64,
    pub uv_drm_modifier: u64,
    pub y_offset: u32,
    pub y_pitch: u32,
    pub uv_offset: u32,
    pub uv_pitch: u32,
    pub pixel_format: PixelFormat,
}

#[cfg(snail_has_vaapi)]
mod ffi {
    use std::ffi::{c_char, c_int};

    #[repr(C)]
    pub struct SnailVaEnc {
        _opaque: [u8; 0],
    }

    #[repr(C)]
    #[derive(Default)]
    pub struct SnailVaSurfaceExport {
        pub dmabuf_fd: c_int,
        pub uv_dmabuf_fd: c_int,
        pub width: u32,
        pub height: u32,
        pub aligned_width: u32,
        pub aligned_height: u32,
        pub object_size: u32,
        pub uv_object_size: u32,
        pub drm_modifier: u64,
        pub uv_drm_modifier: u64,
        pub y_offset: u32,
        pub y_pitch: u32,
        pub uv_offset: u32,
        pub uv_pitch: u32,
        pub pixel_format: u32,
    }

    extern "C" {
        #[allow(dead_code)]
        pub fn snail_va_enc_supports_codec(render_node: *const c_char, codec: c_int) -> c_int;
        pub fn snail_va_enc_supports_codec_fmt(
            render_node: *const c_char,
            codec: c_int,
            pixfmt: c_int,
        ) -> c_int;

        #[allow(dead_code)]
        pub fn snail_va_enc_open(
            render_node: *const c_char,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            out_enc: *mut *mut SnailVaEnc,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        #[allow(dead_code)]
        pub fn snail_va_enc_open_tuned(
            render_node: *const c_char,
            codec: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            tuning: *const super::VaapiTuning,
            out_enc: *mut *mut SnailVaEnc,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_open_tuned_fmt(
            render_node: *const c_char,
            codec: c_int,
            pixfmt: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            tuning: *const super::VaapiTuning,
            out_enc: *mut *mut SnailVaEnc,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        #[allow(dead_code)]
        pub fn snail_va_enc_reconfigure(
            enc: *mut SnailVaEnc,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        #[allow(dead_code)]
        pub fn snail_va_enc_reconfigure_with_codec(
            enc: *mut SnailVaEnc,
            codec: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_reconfigure_with_codec_fmt(
            enc: *mut SnailVaEnc,
            codec: c_int,
            pixfmt: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_set_bitrate(
            enc: *mut SnailVaEnc,
            bitrate_bps: u32,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_set_rc_bitrate(
            enc: *mut SnailVaEnc,
            rc_bitrate_bps: u32,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_set_narrow(enc: *mut SnailVaEnc, narrow: c_int);
        pub fn snail_va_enc_set_chroma_qp_boost(enc: *mut SnailVaEnc, steps: u32);

        pub fn snail_va_enc_export_surface(
            enc: *const SnailVaEnc,
            index: u32,
            out_surface: *mut SnailVaSurfaceExport,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_profile_name(enc: *const SnailVaEnc) -> *const c_char;

        #[allow(dead_code)]
        pub fn snail_va_enc_encode_surface(
            enc: *mut SnailVaEnc,
            index: u32,
            idr_seq: u64,
            out_buf: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_encode_surface_gop(
            enc: *mut SnailVaEnc,
            index: u32,
            frame_seq: u64,
            allow_p: c_int,
            force_idr: c_int,
            out_buf: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
            out_is_idr: *mut c_int,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_va_enc_recover_from(enc: *mut SnailVaEnc, last_good_seq: u64) -> c_int;

        pub fn snail_va_enc_close(enc: *mut SnailVaEnc);
    }
}

/// [`VaapiTuning::chroma_qp_boost`] of the fine chroma mode (VQ-2). More than
/// this starts to take visible bits from luma (`tools/video_quality`).
pub const FINE_CHROMA_QP_BOOST: u32 = 8;

/// Optional VA-API encoder tuning. The default (all zero) is the shipped
/// behaviour; a driver that lacks a feature ignores that field.
///
/// Mirrors `SnailVaTuning` in `c/vaapi_dmabuf_enc.h`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VaapiTuning {
    /// Rolling intra refresh cycle in frames. Non-zero also drops the periodic
    /// IDR (H.264/HEVC where supported; AV1 just uses the long GOP).
    pub intra_refresh_frames: u32,
    /// 0 keeps VBR, 1 asks for CBR.
    pub rate_control: u32,
    /// Rate control window in milliseconds.
    pub rc_window_ms: u32,
    /// Largest P frame, as a percentage of the average frame budget.
    pub max_frame_percent: u32,
    /// Driver quality level (1 = best/slowest on iHD, 7 = fastest).
    pub quality_level: u32,
    /// Horizontal slices per picture (2-4).
    pub slices: u32,
    /// QP steps that U and V are quantised finer than Y (AV1 and HEVC).
    /// `SNAILXR_CHROMA=fine` asks for [`FINE_CHROMA_QP_BOOST`].
    pub chroma_qp_boost: u32,
    /// Largest keyframe, as a percentage of the average frame budget. Zero is
    /// 250 on HEVC and no limit on the others; 2000 is no limit in practice.
    pub max_keyframe_percent: u32,
    /// Non-zero: AV1 keeps the last eight pictures instead of one, so
    /// [`VaapiDmaBufEncoder::recover_from`] can do without a keyframe (E4).
    pub ref_history: u32,
    /// QP steps that the middle third of each eye is quantised finer; the
    /// middle half gets half of them (E5). Not on AV1: the driver has no zones.
    pub center_boost: u32,
}

impl VaapiTuning {
    /// Reads the `SNAILXR_ENC_*` variables. Unset or unparsable values stay off.
    pub fn from_env() -> Self {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    pub(crate) fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        let number = |name: &str, min: u32, max: u32| {
            var(name)
                .and_then(|value| value.trim().parse::<u32>().ok())
                .filter(|&value| value != 0)
                .map_or(0, |value| value.clamp(min, max))
        };
        Self {
            // `1` means "on" with a default cycle.
            intra_refresh_frames: match var("SNAILXR_ENC_INTRA_REFRESH").as_deref().map(str::trim) {
                Some("1") => 24,
                _ => number("SNAILXR_ENC_INTRA_REFRESH", 16, 32),
            },
            rate_control: u32::from(
                var("SNAILXR_ENC_RC").is_some_and(|value| value.trim().eq_ignore_ascii_case("cbr")),
            ),
            rc_window_ms: number("SNAILXR_ENC_RC_WINDOW_MS", 50, 1_000),
            max_frame_percent: number("SNAILXR_ENC_MAX_FRAME_PCT", 120, 1_000),
            quality_level: number("SNAILXR_ENC_QUALITY", 1, 7),
            slices: number("SNAILXR_ENC_SLICES", 1, 4),
            chroma_qp_boost: match number("SNAILXR_ENC_CHROMA_BOOST", 1, 12) {
                0 if var("SNAILXR_CHROMA")
                    .is_some_and(|value| value.trim().eq_ignore_ascii_case("fine")) =>
                {
                    FINE_CHROMA_QP_BOOST
                }
                steps => steps,
            },
            max_keyframe_percent: number("SNAILXR_ENC_MAX_KEYFRAME_PCT", 120, 2_000),
            // On unless `0`: it is what recovers from a loss without a keyframe.
            ref_history: u32::from(
                var("SNAILXR_ENC_REF_HISTORY").is_none_or(|value| value.trim() != "0"),
            ),
            center_boost: number("SNAILXR_ENC_CENTER_BOOST", 1, 12),
        }
    }
}

/// Persistent direct VA-API hardware encoder operating on exported DRM_PRIME_2 surfaces.
pub struct VaapiDmaBufEncoder {
    #[cfg(snail_has_vaapi)]
    raw: *mut ffi::SnailVaEnc,
    codec: VaapiCodec,
    pixel_format: PixelFormat,
    width: u32,
    height: u32,
    fps_num: u32,
    bitrate_bps: u32,
    ring_len: u32,
    scratch_au: Vec<u8>,
}

// SAFETY: SnailVaEnc owns an independent VADisplay/DRM fd serialized through `&mut self`.
unsafe impl Send for VaapiDmaBufEncoder {}

impl VaapiDmaBufEncoder {
    pub fn open(
        render_node: impl AsRef<Path>,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        ring_len: u32,
    ) -> Result<Self, String> {
        Self::open_with_codec(
            render_node,
            VaapiCodec::H264,
            width,
            height,
            fps_num,
            bitrate_bps,
            ring_len,
        )
    }

    pub fn open_with_codec(
        render_node: impl AsRef<Path>,
        codec: VaapiCodec,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        ring_len: u32,
    ) -> Result<Self, String> {
        Self::open_tuned(
            render_node,
            codec,
            width,
            height,
            fps_num,
            bitrate_bps,
            ring_len,
            VaapiTuning::from_env(),
        )
    }

    /// [`Self::open_with_codec`] with explicit tuning instead of the environment's.
    /// The tuning is kept across reconfigures.
    #[allow(clippy::too_many_arguments)]
    pub fn open_tuned(
        render_node: impl AsRef<Path>,
        codec: VaapiCodec,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        ring_len: u32,
        tuning: VaapiTuning,
    ) -> Result<Self, String> {
        Self::open_tuned_with_format(
            render_node,
            codec,
            PixelFormat::Nv12,
            width,
            height,
            fps_num,
            bitrate_bps,
            ring_len,
            tuning,
        )
    }

    /// [`Self::open_tuned`] with an explicit [`PixelFormat`] (`Nv12` 8-bit or `P010` 10-bit).
    #[allow(clippy::too_many_arguments)]
    pub fn open_tuned_with_format(
        render_node: impl AsRef<Path>,
        codec: VaapiCodec,
        pixel_format: PixelFormat,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        ring_len: u32,
        tuning: VaapiTuning,
    ) -> Result<Self, String> {
        if !pixel_format.supported_by_codec(codec) {
            return Err(format!(
                "VA-API pixel format {pixel_format:?} is not supported for {codec:?}"
            ));
        }
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = (
                render_node,
                codec,
                pixel_format,
                width,
                height,
                fps_num,
                bitrate_bps,
                ring_len,
                tuning,
            );
            Err("VA-API support was not available at build time".into())
        }
        #[cfg(snail_has_vaapi)]
        {
            let node_c = CString::new(
                render_node
                    .as_ref()
                    .to_str()
                    .ok_or("non-UTF8 DRM render node path")?,
            )
            .map_err(|_| "render node path contains NUL")?;
            let mut raw = std::ptr::null_mut();
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: node_c, raw, and err are valid stack pointers with explicit capacities.
            let rc = unsafe {
                ffi::snail_va_enc_open_tuned_fmt(
                    node_c.as_ptr(),
                    codec as i32,
                    pixel_format as i32,
                    width,
                    height,
                    fps_num,
                    bitrate_bps,
                    ring_len,
                    &tuning,
                    &mut raw,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            if rc != 0 || raw.is_null() {
                return Err(c_err_string(&err));
            }
            let needed_scratch = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(3)
                .saturating_mul(pixel_format.bytes_per_luma_sample() as usize)
                / 2
                + 262_144;
            Ok(Self {
                raw,
                codec,
                pixel_format,
                width,
                height,
                fps_num,
                bitrate_bps,
                ring_len,
                scratch_au: vec![0_u8; needed_scratch.max(1_024 * 1_024)],
            })
        }
    }

    pub fn codec(&self) -> VaapiCodec {
        self.codec
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn ring_len(&self) -> u32 {
        self.ring_len
    }

    pub fn fps_num(&self) -> u32 {
        self.fps_num
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    /// Updates CBR/VBR bitrate dynamically without tearing down surfaces or GOP references.
    pub fn set_bitrate_bps(&mut self, bitrate_bps: u32) -> Result<(), String> {
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = bitrate_bps;
            Err("VA-API support unavailable".into())
        }
        #[cfg(snail_has_vaapi)]
        {
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: self.raw is live; err is a valid 256-byte buffer.
            let rc = unsafe {
                ffi::snail_va_enc_set_bitrate(self.raw, bitrate_bps, err.as_mut_ptr(), err.len())
            };
            if rc != 0 {
                return Err(c_err_string(&err));
            }
            self.bitrate_bps = bitrate_bps;
            Ok(())
        }
    }

    /// Rate the encoder's rate control works to, keeping the stream's nominal
    /// [`Self::bitrate_bps`] and AV1 level: each frame gets
    /// `rc_bitrate_bps / fps_num`. [`Self::set_bitrate_bps`] and a reconfigure
    /// go back to the nominal bitrate.
    pub fn set_rc_bitrate_bps(&mut self, rc_bitrate_bps: u32) -> Result<(), String> {
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = rc_bitrate_bps;
            Err("VA-API support unavailable".into())
        }
        #[cfg(snail_has_vaapi)]
        {
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: self.raw is live; err is a valid 256-byte buffer.
            let rc = unsafe {
                ffi::snail_va_enc_set_rc_bitrate(
                    self.raw,
                    rc_bitrate_bps,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            if rc != 0 {
                return Err(c_err_string(&err));
            }
            Ok(())
        }
    }

    /// While the network cannot carry the video, every frame stays close to its
    /// share of the bitrate, keyframes too: a big one would not fit.
    pub fn set_narrow(&mut self, narrow: bool) {
        #[cfg(not(snail_has_vaapi))]
        let _ = narrow;
        #[cfg(snail_has_vaapi)]
        // SAFETY: self.raw is live.
        unsafe {
            ffi::snail_va_enc_set_narrow(self.raw, narrow.into());
        }
    }

    /// The decoder has every frame up to `last_good` but lost a later one: the
    /// next P frame predicts from the newest picture it does have. `false` when
    /// none is left (or without [`VaapiTuning::ref_history`]): send a keyframe.
    pub fn recover_from(&mut self, last_good: FrameId) -> bool {
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = last_good;
            false
        }
        #[cfg(snail_has_vaapi)]
        // SAFETY: self.raw is live and exclusively borrowed.
        unsafe {
            ffi::snail_va_enc_recover_from(self.raw, last_good.get()) != 0
        }
    }

    /// Changes [`VaapiTuning::chroma_qp_boost`]; a new value makes the next frame
    /// a keyframe.
    pub fn set_chroma_qp_boost(&mut self, steps: u32) {
        #[cfg(not(snail_has_vaapi))]
        let _ = steps;
        // SAFETY: self.raw is live.
        #[cfg(snail_has_vaapi)]
        unsafe {
            ffi::snail_va_enc_set_chroma_qp_boost(self.raw, steps);
        }
    }

    /// Reallocates VA surfaces and encoder context cleanly on stream resolution/bitrate change.
    pub fn reconfigure(
        &mut self,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        self.reconfigure_with_codec_and_format(
            self.codec,
            self.pixel_format,
            width,
            height,
            fps_num,
            bitrate_bps,
        )
    }

    /// Reallocates VA surfaces and encoder context cleanly when codec, resolution, or fps changes.
    pub fn reconfigure_with_codec(
        &mut self,
        codec: VaapiCodec,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        self.reconfigure_with_codec_and_format(
            codec,
            PixelFormat::Nv12,
            width,
            height,
            fps_num,
            bitrate_bps,
        )
    }

    /// Reallocates VA surfaces and encoder context cleanly when codec, pixel format, resolution, or fps changes.
    pub fn reconfigure_with_codec_and_format(
        &mut self,
        codec: VaapiCodec,
        pixel_format: PixelFormat,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<(), String> {
        if !pixel_format.supported_by_codec(codec) {
            return Err(format!(
                "VA-API pixel format {pixel_format:?} is not supported for {codec:?}"
            ));
        }
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = (codec, pixel_format, width, height, fps_num, bitrate_bps);
            Err("VA-API support unavailable".into())
        }
        #[cfg(snail_has_vaapi)]
        {
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: self.raw is live; err is writable 256-byte buffer.
            let rc = unsafe {
                ffi::snail_va_enc_reconfigure_with_codec_fmt(
                    self.raw,
                    codec as i32,
                    pixel_format as i32,
                    width,
                    height,
                    fps_num,
                    bitrate_bps,
                    self.ring_len,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            if rc != 0 {
                return Err(c_err_string(&err));
            }
            self.codec = codec;
            self.pixel_format = pixel_format;
            self.width = width;
            self.height = height;
            self.fps_num = fps_num;
            self.bitrate_bps = bitrate_bps;
            let needed = (width as usize)
                .saturating_mul(height as usize)
                .saturating_mul(3)
                .saturating_mul(pixel_format.bytes_per_luma_sample() as usize)
                / 2
                + 262_144;
            if needed > self.scratch_au.len() {
                self.scratch_au.resize(needed, 0);
            }
            Ok(())
        }
    }

    /// Exports DRM_PRIME_2 descriptor + duplicated FD for direct Vulkan compute rendering.
    pub fn export_surface(&self, index: u32) -> Result<VaapiSurfaceDescriptor, String> {
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = index;
            Err("VA-API support unavailable".into())
        }
        #[cfg(snail_has_vaapi)]
        {
            let mut out = ffi::SnailVaSurfaceExport::default();
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: self.raw is live, out and err are initialized stack storage.
            let rc = unsafe {
                ffi::snail_va_enc_export_surface(
                    self.raw,
                    index,
                    &mut out,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            if rc != 0 || out.dmabuf_fd < 0 || out.uv_dmabuf_fd < 0 {
                if out.dmabuf_fd >= 0 {
                    // SAFETY: close partially exported fd on unexpected failure.
                    let _ = unsafe { OwnedFd::from_raw_fd(out.dmabuf_fd) };
                }
                if out.uv_dmabuf_fd >= 0 {
                    // SAFETY: close partially exported fd on unexpected failure.
                    let _ = unsafe { OwnedFd::from_raw_fd(out.uv_dmabuf_fd) };
                }
                return Err(c_err_string(&err));
            }
            // SAFETY: C returned owned DRM PRIME fds exclusively for the caller.
            let dmabuf_fd = unsafe { OwnedFd::from_raw_fd(out.dmabuf_fd) };
            let uv_dmabuf_fd = unsafe { OwnedFd::from_raw_fd(out.uv_dmabuf_fd) };
            Ok(VaapiSurfaceDescriptor {
                dmabuf_fd,
                uv_dmabuf_fd,
                width: out.width,
                height: out.height,
                aligned_width: out.aligned_width,
                aligned_height: out.aligned_height,
                object_size: out.object_size,
                uv_object_size: out.uv_object_size,
                drm_modifier: out.drm_modifier,
                uv_drm_modifier: out.uv_drm_modifier,
                y_offset: out.y_offset,
                y_pitch: out.y_pitch,
                uv_offset: out.uv_offset,
                uv_pitch: out.uv_pitch,
                pixel_format: PixelFormat::from_raw(out.pixel_format).unwrap_or(self.pixel_format),
            })
        }
    }

    /// Encodes the VA surface already written in VRAM by Vulkan (`All-IDR + BT.709 VUI`).
    pub fn profile_name(&self) -> &'static str {
        #[cfg(not(snail_has_vaapi))]
        {
            "unavailable"
        }
        #[cfg(snail_has_vaapi)]
        {
            // SAFETY: self.raw is initialized cleanly; returns a static C string literal.
            let ptr = unsafe { ffi::snail_va_enc_profile_name(self.raw) };
            if ptr.is_null() {
                "unknown"
            } else {
                // SAFETY: string literal lives for `'static`.
                unsafe { std::ffi::CStr::from_ptr(ptr) }
                    .to_str()
                    .unwrap_or("unknown")
            }
        }
    }

    pub fn encode_surface(
        &mut self,
        index: u32,
        frame_id: FrameId,
        source_time: TimestampNs,
    ) -> Result<EncodedAccessUnit, String> {
        self.encode_surface_gop(index, frame_id, source_time, false, true)
    }

    /// Encodes one DMA-BUF surface into either an IDR (`Independent`) or CABAC P-frame (`Reference`).
    pub fn encode_surface_gop(
        &mut self,
        index: u32,
        frame_id: FrameId,
        source_time: TimestampNs,
        allow_p: bool,
        force_idr: bool,
    ) -> Result<EncodedAccessUnit, String> {
        if frame_id.get() == 0 || source_time.domain() != ClockDomain::Pc {
            return Err("invalid FrameId or non-PC source_time for VA-API encode".into());
        }
        #[cfg(not(snail_has_vaapi))]
        {
            let _ = (index, allow_p, force_idr);
            Err("VA-API support unavailable".into())
        }
        #[cfg(snail_has_vaapi)]
        {
            let mut out_len = 0_usize;
            let mut is_idr = 1_i32;
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: scratch_au holds mutable out_cap bytes; out_len, is_idr, and err are valid.
            let rc = unsafe {
                ffi::snail_va_enc_encode_surface_gop(
                    self.raw,
                    index,
                    frame_id.get(),
                    i32::from(allow_p),
                    i32::from(force_idr),
                    self.scratch_au.as_mut_ptr(),
                    self.scratch_au.len(),
                    &mut out_len,
                    &mut is_idr,
                    err.as_mut_ptr(),
                    err.len(),
                )
            };
            if rc != 0 || out_len == 0 {
                return Err(c_err_string(&err));
            }
            let dependency = if is_idr != 0 {
                AccessUnitDependency::Independent
            } else {
                AccessUnitDependency::Reference
            };
            Ok(EncodedAccessUnit {
                frame_id,
                source_time,
                dependency,
                bytes: crate::bitstream_pool::pooled_copy(&self.scratch_au[..out_len]),
            })
        }
    }
}

impl Drop for VaapiDmaBufEncoder {
    fn drop(&mut self) {
        #[cfg(snail_has_vaapi)]
        if !self.raw.is_null() {
            // SAFETY: self.raw was allocated by snail_va_enc_open and closed exactly once here.
            unsafe {
                ffi::snail_va_enc_close(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

#[cfg(snail_has_vaapi)]
fn c_err_string(buf: &[std::ffi::c_char]) -> String {
    // SAFETY: snprintf in C guarantees NUL termination within buf bounds.
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tuning_tests {
    use super::{VaapiTuning, FINE_CHROMA_QP_BOOST};

    #[test]
    fn tuning_is_off_unless_asked_and_out_of_range_values_are_clamped() {
        // Keeping several references is the one thing that is on by itself.
        let unset = VaapiTuning {
            ref_history: 1,
            ..VaapiTuning::default()
        };
        assert_eq!(VaapiTuning::from_vars(|_| None), unset);
        for junk in ["", "yes", "-3"] {
            let tuning = VaapiTuning::from_vars(|_| Some(junk.to_owned()));
            assert_eq!(tuning, unset, "{junk:?}");
        }
        assert_eq!(
            VaapiTuning::from_vars(|_| Some("0".to_owned())),
            VaapiTuning::default()
        );
        let fine = |name: &str| (name == "SNAILXR_CHROMA").then(|| " Fine".to_owned());
        assert_eq!(
            VaapiTuning::from_vars(fine).chroma_qp_boost,
            FINE_CHROMA_QP_BOOST
        );
        let vars = |name: &str| {
            Some(
                match name {
                    "SNAILXR_ENC_INTRA_REFRESH" => "1",
                    "SNAILXR_ENC_RC" => "CBR",
                    "SNAILXR_ENC_RC_WINDOW_MS" => "5",
                    "SNAILXR_ENC_MAX_FRAME_PCT" => " 180 ",
                    "SNAILXR_ENC_QUALITY" => "9",
                    _ => "8",
                }
                .to_owned(),
            )
        };
        assert_eq!(
            VaapiTuning::from_vars(vars),
            VaapiTuning {
                intra_refresh_frames: 24,
                rate_control: 1,
                rc_window_ms: 50,
                max_frame_percent: 180,
                quality_level: 7,
                slices: 4,
                chroma_qp_boost: 8,
                max_keyframe_percent: 120,
                ref_history: 1,
                center_boost: 8,
            }
        );
    }
}
