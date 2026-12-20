//! Direct zero-copy NVIDIA NVENC H.264 / HEVC / AV1 hardware encoder
//! (CUDA OPAQUE_FD interop, NV12 8-bit & P010 10-bit, BT.709 VUI / color config).

#[cfg(snail_has_nvenc)]
use std::os::fd::IntoRawFd;
use std::os::fd::OwnedFd;

#[cfg(snail_has_nvenc)]
use snail_codec::AccessUnitDependency;
use snail_core::{ClockDomain, FrameId, TimestampNs};

use crate::{EncodedAccessUnit, GpuDevice, PixelFormat, VaapiCodec, VaapiTuning};

/// Optional NVENC tuning; all zero keeps the preset behaviour. Matches
/// `SnailNvTuning`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct NvencTuning {
    intra_refresh_frames: u32,
    slices: u32,
    aq_strength: u32,
    preset: u32,
}

impl NvencTuning {
    /// `SNAILXR_ENC_INTRA_REFRESH` and `_SLICES` mean the same as with VA-API;
    /// AQ and preset exist only here.
    #[cfg_attr(not(snail_has_nvenc), allow(dead_code))]
    fn from_vars(var: impl Fn(&str) -> Option<String>) -> Self {
        let shared = VaapiTuning::from_vars(&var);
        let number = |name: &str, max: u32| {
            var(name)
                .and_then(|value| value.trim().parse::<u32>().ok())
                .map_or(0, |value| value.min(max))
        };
        Self {
            intra_refresh_frames: shared.intra_refresh_frames,
            slices: shared.slices,
            aq_strength: number("SNAILXR_ENC_NVENC_AQ", 15),
            preset: number("SNAILXR_ENC_NVENC_PRESET", 7),
        }
    }
}

/// Probes whether `gpu` (matched by Vulkan physical device UUID) exposes
/// hardware NVENC encoding for `codec` (8-bit NV12).
pub fn supports_nvenc_codec(gpu: &GpuDevice, codec: VaapiCodec) -> bool {
    supports_nvenc_codec_with_format(gpu, codec, PixelFormat::Nv12)
}

/// Probes whether `gpu` (matched by Vulkan physical device UUID) exposes
/// hardware NVENC encoding for `codec` and `pixel_format` (`Nv12` 8-bit or `P010` 10-bit).
pub fn supports_nvenc_codec_with_format(
    gpu: &GpuDevice,
    codec: VaapiCodec,
    pixel_format: PixelFormat,
) -> bool {
    if !pixel_format.supported_by_codec(codec) {
        return false;
    }
    #[cfg(not(snail_has_nvenc))]
    {
        let _ = (gpu, codec, pixel_format);
        false
    }
    #[cfg(snail_has_nvenc)]
    {
        // SAFETY: `device_uuid` is a valid 16-byte buffer.
        unsafe {
            ffi::snail_nvenc_supports_codec_fmt(
                gpu.0.device_uuid.as_ptr(),
                codec as i32,
                pixel_format as i32,
            ) != 0
        }
    }
}

/// Probes whether CUDA device 0 on this host exposes hardware NVENC encoding for `codec` (8-bit NV12).
pub fn supports_any_nvenc_codec(codec: VaapiCodec) -> bool {
    supports_any_nvenc_codec_with_format(codec, PixelFormat::Nv12)
}

/// Probes whether CUDA device 0 on this host exposes hardware NVENC encoding for `codec` and `pixel_format`.
pub fn supports_any_nvenc_codec_with_format(codec: VaapiCodec, pixel_format: PixelFormat) -> bool {
    if !pixel_format.supported_by_codec(codec) {
        return false;
    }
    #[cfg(not(snail_has_nvenc))]
    {
        let _ = (codec, pixel_format);
        false
    }
    #[cfg(snail_has_nvenc)]
    {
        // SAFETY: NULL `vk_uuid` selects CUDA device 0.
        unsafe {
            ffi::snail_nvenc_supports_codec_fmt(std::ptr::null(), codec as i32, pixel_format as i32)
                != 0
        }
    }
}

/// Pure-C AV1 OBU framing & NVENC parameter helpers (always linked on Linux).
mod obu_ffi {
    use std::ffi::c_int;

    #[repr(C)]
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct SnailNvGuid {
        pub data1: u32,
        pub data2: u16,
        pub data3: u16,
        pub data4: [u8; 8],
    }

    extern "C" {
        #[allow(dead_code)]
        pub static SNAIL_NV_CODEC_AV1_GUID: SnailNvGuid;
        #[allow(dead_code)]
        pub static SNAIL_NV_AV1_PROFILE_MAIN_GUID: SnailNvGuid;
        #[allow(dead_code)]
        pub static SNAIL_NV_HEVC_PROFILE_MAIN10_GUID: SnailNvGuid;

        #[allow(dead_code)]
        pub fn snail_nvenc_validate_open_params(
            codec: c_int,
            pixfmt: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            max_slots: u32,
        ) -> c_int;

        #[allow(dead_code)]
        pub fn snail_nvenc_min_pitch(width: u32, pixfmt: c_int) -> u32;

        #[allow(dead_code)]
        pub fn snail_nvenc_min_buffer_bytes(pitch: u32, height: u32) -> u64;

        #[allow(dead_code)]
        pub fn snail_nvenc_normalize_av1_au(
            in_buf: *const u8,
            in_len: usize,
            force_keyframe: c_int,
            cached_seq_hdr: *mut u8,
            cached_seq_len: *mut usize,
            cached_seq_cap: usize,
            out_buf: *mut u8,
            out_cap: usize,
            out_len: *mut usize,
            out_is_keyframe: *mut c_int,
        ) -> c_int;
    }
}

/// Normalizes a low-overhead AV1 OBU temporal unit emitted by NVENC into
/// SnailXR's canonical OBU framing (matching VA-API AV1 and `snail-codec`).
pub fn normalize_nvenc_av1_au(
    input: &[u8],
    force_keyframe: bool,
    cached_seq_hdr: &mut Vec<u8>,
) -> Result<(Vec<u8>, bool), &'static str> {
    let mut seq_buf = [0_u8; 128];
    let mut seq_len = cached_seq_hdr.len().min(seq_buf.len());
    seq_buf[..seq_len].copy_from_slice(&cached_seq_hdr[..seq_len]);
    let mut out_buf = vec![0_u8; input.len().saturating_add(seq_buf.len())];
    let mut out_len = 0_usize;
    let mut is_key = 0_i32;
    // SAFETY: all slices and pointers are valid with explicit lengths/capacities.
    let rc = unsafe {
        obu_ffi::snail_nvenc_normalize_av1_au(
            input.as_ptr(),
            input.len(),
            i32::from(force_keyframe),
            seq_buf.as_mut_ptr(),
            &mut seq_len,
            seq_buf.len(),
            out_buf.as_mut_ptr(),
            out_buf.len(),
            &mut out_len,
            &mut is_key,
        )
    };
    if rc != 0 {
        return Err("invalid or oversized NVENC AV1 OBU access unit");
    }
    cached_seq_hdr.clear();
    cached_seq_hdr.extend_from_slice(&seq_buf[..seq_len]);
    out_buf.truncate(out_len);
    Ok((out_buf, is_key != 0))
}

#[cfg(snail_has_nvenc)]
mod ffi {
    use std::ffi::{c_char, c_int};

    #[repr(C)]
    pub struct SnailNvEnc {
        _opaque: [u8; 0],
    }

    extern "C" {
        #[allow(dead_code)]
        pub fn snail_nvenc_supports_codec(vk_uuid: *const u8, codec: c_int) -> c_int;
        pub fn snail_nvenc_supports_codec_fmt(
            vk_uuid: *const u8,
            codec: c_int,
            pixfmt: c_int,
        ) -> c_int;

        #[allow(dead_code)]
        pub fn snail_nvenc_open(
            vk_uuid: *const u8,
            codec: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            tuning: *const super::NvencTuning,
            out_enc: *mut *mut SnailNvEnc,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_nvenc_open_fmt(
            vk_uuid: *const u8,
            codec: c_int,
            pixfmt: c_int,
            width: u32,
            height: u32,
            fps_num: u32,
            bitrate_bps: u32,
            ring_len: u32,
            tuning: *const super::NvencTuning,
            out_enc: *mut *mut SnailNvEnc,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_nvenc_register_slot(
            enc: *mut SnailNvEnc,
            index: u32,
            opaque_fd: c_int,
            mem_size: u64,
            buffer_bytes: u64,
            pitch: u32,
            dedicated: c_int,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_nvenc_clear_slots(enc: *mut SnailNvEnc);

        pub fn snail_nvenc_set_bitrate(
            enc: *mut SnailNvEnc,
            bitrate_bps: u32,
            err_buf: *mut c_char,
            err_cap: usize,
        ) -> c_int;

        pub fn snail_nvenc_encode_slot_gop(
            enc: *mut SnailNvEnc,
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

        #[allow(dead_code)]
        pub fn snail_nvenc_session_supports_codec(enc: *const SnailNvEnc, codec: c_int) -> c_int;
        pub fn snail_nvenc_session_supports_codec_fmt(
            enc: *const SnailNvEnc,
            codec: c_int,
            pixfmt: c_int,
        ) -> c_int;
        pub fn snail_nvenc_profile_name(enc: *const SnailNvEnc) -> *const c_char;
        pub fn snail_nvenc_close(enc: *mut SnailNvEnc);
    }
}

/// Persistent direct NVENC hardware encoder operating on Vulkan-exported CUDA buffers.
pub struct NvencCudaEncoder {
    #[cfg(snail_has_nvenc)]
    raw: *mut ffi::SnailNvEnc,
    codec: VaapiCodec,
    pixel_format: PixelFormat,
    width: u32,
    height: u32,
    fps_num: u32,
    bitrate_bps: u32,
    ring_len: u32,
    #[cfg(snail_has_nvenc)]
    scratch_au: Vec<u8>,
}

// SAFETY: SnailNvEnc owns its own CUcontext (pushed/popped per call) and is serialized via `&mut self`.
unsafe impl Send for NvencCudaEncoder {}

impl NvencCudaEncoder {
    pub fn open_with_codec(
        gpu: &GpuDevice,
        codec: VaapiCodec,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        ring_len: u32,
    ) -> Result<Self, String> {
        Self::open_with_codec_and_format(
            gpu,
            codec,
            PixelFormat::Nv12,
            width,
            height,
            fps_num,
            bitrate_bps,
            ring_len,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_with_codec_and_format(
        gpu: &GpuDevice,
        codec: VaapiCodec,
        pixel_format: PixelFormat,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
        ring_len: u32,
    ) -> Result<Self, String> {
        if !pixel_format.supported_by_codec(codec) {
            return Err(format!(
                "NVENC pixel format {pixel_format:?} is not supported for {codec:?}"
            ));
        }
        #[cfg(not(snail_has_nvenc))]
        {
            let _ = (
                gpu,
                codec,
                pixel_format,
                width,
                height,
                fps_num,
                bitrate_bps,
                ring_len,
            );
            Err("NVENC support was not available at build time (missing ffnvcodec-headers)".into())
        }
        #[cfg(snail_has_nvenc)]
        {
            let mut raw = std::ptr::null_mut();
            let mut err = [0 as std::ffi::c_char; 256];
            let tuning = NvencTuning::from_vars(|name| std::env::var(name).ok());
            // SAFETY: device_uuid, tuning, raw, and err are valid stack pointers.
            let rc = unsafe {
                ffi::snail_nvenc_open_fmt(
                    gpu.0.device_uuid.as_ptr(),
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

    pub fn fps_num(&self) -> u32 {
        self.fps_num
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps
    }

    pub fn ring_len(&self) -> u32 {
        self.ring_len
    }

    pub fn register_slot(
        &mut self,
        index: u32,
        opaque_fd: OwnedFd,
        mem_size: u64,
        buffer_bytes: u64,
        pitch: u32,
        dedicated: bool,
    ) -> Result<(), String> {
        #[cfg(not(snail_has_nvenc))]
        {
            let _ = (index, opaque_fd, mem_size, buffer_bytes, pitch, dedicated);
            Err("NVENC support unavailable".into())
        }
        #[cfg(snail_has_nvenc)]
        {
            let raw_fd = opaque_fd.into_raw_fd();
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: snail_nvenc_register_slot consumes `raw_fd` in all cases.
            let rc = unsafe {
                ffi::snail_nvenc_register_slot(
                    self.raw,
                    index,
                    raw_fd,
                    mem_size,
                    buffer_bytes,
                    pitch,
                    i32::from(dedicated),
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

    pub fn clear_slots(&mut self) {
        #[cfg(snail_has_nvenc)]
        if !self.raw.is_null() {
            // SAFETY: self.raw is live; caller quiesced GPU work.
            unsafe {
                ffi::snail_nvenc_clear_slots(self.raw);
            }
        }
    }

    pub fn set_bitrate_bps(&mut self, bitrate_bps: u32) -> Result<(), String> {
        #[cfg(not(snail_has_nvenc))]
        {
            let _ = bitrate_bps;
            Err("NVENC support unavailable".into())
        }
        #[cfg(snail_has_nvenc)]
        {
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: self.raw is live; err is a valid 256-byte buffer.
            let rc = unsafe {
                ffi::snail_nvenc_set_bitrate(self.raw, bitrate_bps, err.as_mut_ptr(), err.len())
            };
            if rc != 0 {
                return Err(c_err_string(&err));
            }
            self.bitrate_bps = bitrate_bps;
            Ok(())
        }
    }

    pub fn supports_codec(&self, codec: VaapiCodec) -> bool {
        self.supports_codec_with_format(codec, PixelFormat::Nv12)
    }

    pub fn supports_codec_with_format(&self, codec: VaapiCodec, pixel_format: PixelFormat) -> bool {
        if !pixel_format.supported_by_codec(codec) {
            return false;
        }
        #[cfg(not(snail_has_nvenc))]
        {
            let _ = (codec, pixel_format);
            false
        }
        #[cfg(snail_has_nvenc)]
        {
            // SAFETY: self.raw is live for the lifetime of `&self`.
            unsafe {
                ffi::snail_nvenc_session_supports_codec_fmt(
                    self.raw,
                    codec as i32,
                    pixel_format as i32,
                ) != 0
            }
        }
    }

    pub fn profile_name(&self) -> &'static str {
        #[cfg(not(snail_has_nvenc))]
        {
            "unavailable"
        }
        #[cfg(snail_has_nvenc)]
        {
            // SAFETY: self.raw is live and returns a static C string literal.
            let ptr = unsafe { ffi::snail_nvenc_profile_name(self.raw) };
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

    pub fn encode_slot_gop(
        &mut self,
        index: u32,
        frame_id: FrameId,
        source_time: TimestampNs,
        allow_p: bool,
        force_idr: bool,
    ) -> Result<EncodedAccessUnit, String> {
        if frame_id.get() == 0 || source_time.domain() != ClockDomain::Pc {
            return Err("invalid FrameId or non-PC source_time for NVENC encode".into());
        }
        #[cfg(not(snail_has_nvenc))]
        {
            let _ = (index, allow_p, force_idr);
            Err("NVENC support unavailable".into())
        }
        #[cfg(snail_has_nvenc)]
        {
            let mut out_len = 0_usize;
            let mut is_idr = 1_i32;
            let mut err = [0 as std::ffi::c_char; 256];
            // SAFETY: scratch_au holds out_cap writable bytes; pointers are valid.
            let rc = unsafe {
                ffi::snail_nvenc_encode_slot_gop(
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

impl Drop for NvencCudaEncoder {
    fn drop(&mut self) {
        #[cfg(snail_has_nvenc)]
        if !self.raw.is_null() {
            // SAFETY: self.raw was allocated by snail_nvenc_open and closed once here.
            unsafe {
                ffi::snail_nvenc_close(self.raw);
            }
            self.raw = std::ptr::null_mut();
        }
    }
}

#[cfg(snail_has_nvenc)]
fn c_err_string(buf: &[std::ffi::c_char]) -> String {
    // SAFETY: snprintf in C guarantees NUL termination within buf bounds.
    unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use snail_codec::{
        validate_access_unit, VideoCodec, AV1_OBU_FRAME, AV1_OBU_FRAME_HEADER, AV1_OBU_PADDING,
        AV1_OBU_SEQUENCE_HEADER, AV1_OBU_TEMPORAL_DELIMITER, AV1_OBU_TILE_GROUP,
    };

    use super::{normalize_nvenc_av1_au, obu_ffi, NvencTuning};
    use crate::{PixelFormat, VaapiCodec};

    fn make_obu(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![(kind << 3) | 0x02, payload.len() as u8];
        out.extend_from_slice(payload);
        out
    }

    // show_existing_frame = 0, frame_type = KEY (0), show_frame = 1
    const KEY_HDR: u8 = 0b0001_0000;
    // show_existing_frame = 0, frame_type = INTER (1), show_frame = 1
    const INTER_HDR: u8 = 0b0011_0000;

    #[test]
    fn nvenc_tuning_is_off_unless_asked_and_clamped() {
        assert_eq!(NvencTuning::from_vars(|_| None), NvencTuning::default());
        let set = |name: &str| {
            Some(
                match name {
                    "SNAILXR_ENC_INTRA_REFRESH" => "1",
                    "SNAILXR_ENC_SLICES" => "2",
                    "SNAILXR_ENC_NVENC_AQ" => "99",
                    "SNAILXR_ENC_NVENC_PRESET" => "4",
                    _ => return None,
                }
                .to_string(),
            )
        };
        assert_eq!(
            NvencTuning::from_vars(set),
            NvencTuning {
                intra_refresh_frames: 24,
                slices: 2,
                aq_strength: 15,
                preset: 4,
            }
        );
    }

    #[test]
    fn nvenc_av1_and_main10_guids_match_nvidia_sdk() {
        // SAFETY: reading immutable static GUID definitions from nvenc_av1_obu.c.
        let (av1_codec, av1_main, hevc_main10) = unsafe {
            (
                obu_ffi::SNAIL_NV_CODEC_AV1_GUID,
                obu_ffi::SNAIL_NV_AV1_PROFILE_MAIN_GUID,
                obu_ffi::SNAIL_NV_HEVC_PROFILE_MAIN10_GUID,
            )
        };
        assert_eq!(av1_codec.data1, 0x0a35_2289);
        assert_eq!(av1_codec.data2, 0x0aa7);
        assert_eq!(av1_codec.data3, 0x4759);
        assert_eq!(
            av1_codec.data4,
            [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54]
        );
        assert_eq!(av1_main.data1, 0x5f2a_39f5);
        assert_eq!(hevc_main10.data1, 0xfa4d_2b6c);
    }

    #[test]
    fn nvenc_open_param_and_p010_pitch_validation() {
        // SAFETY: pure C validation helpers with no pointer arguments.
        unsafe {
            assert_eq!(
                obu_ffi::snail_nvenc_validate_open_params(
                    VaapiCodec::H264 as i32,
                    PixelFormat::Nv12 as i32,
                    3_664,
                    1_920,
                    90,
                    100_000_000,
                    2,
                    4,
                ),
                0
            );
            // H.264 must reject P010 10-bit.
            assert_ne!(
                obu_ffi::snail_nvenc_validate_open_params(
                    VaapiCodec::H264 as i32,
                    PixelFormat::P010 as i32,
                    3_664,
                    1_920,
                    90,
                    100_000_000,
                    2,
                    4,
                ),
                0
            );
            // HEVC Main10 and AV1 10-bit accept P010.
            for codec in [VaapiCodec::Hevc, VaapiCodec::Av1] {
                for fmt in [PixelFormat::Nv12, PixelFormat::P010] {
                    assert_eq!(
                        obu_ffi::snail_nvenc_validate_open_params(
                            codec as i32,
                            fmt as i32,
                            3_664,
                            1_920,
                            90,
                            100_000_000,
                            2,
                            4,
                        ),
                        0
                    );
                }
            }
            assert_eq!(
                obu_ffi::snail_nvenc_min_pitch(1_920, PixelFormat::Nv12 as i32),
                1_920
            );
            assert_eq!(
                obu_ffi::snail_nvenc_min_pitch(1_920, PixelFormat::P010 as i32),
                3_840
            );
            assert_eq!(
                obu_ffi::snail_nvenc_min_buffer_bytes(3_840, 1_080),
                3_840 * 1_620
            );
        }
    }

    #[test]
    fn nvenc_av1_normalizer_matches_vaapi_framing_and_passes_codec_validator() {
        let seq = make_obu(AV1_OBU_SEQUENCE_HEADER, &[0x08, 0x00, 0x00, 0x00, 0x42]);
        let td = make_obu(AV1_OBU_TEMPORAL_DELIMITER, &[]);
        let pad = make_obu(AV1_OBU_PADDING, &[0x00, 0x00, 0x00]);
        let key_frame = make_obu(AV1_OBU_FRAME, &[KEY_HDR, 0x11, 0x22, 0x33]);
        let inter_frame = make_obu(AV1_OBU_FRAME, &[INTER_HDR, 0x44, 0x55]);

        // NVENC keyframe with leading TD and trailing padding -> canonical [SEQ_HDR, FRAME].
        let mut cache = Vec::new();
        let raw_key = [td.clone(), seq.clone(), key_frame.clone(), pad.clone()].concat();
        let (norm_key, is_key) = normalize_nvenc_av1_au(&raw_key, true, &mut cache).unwrap();
        assert!(is_key);
        assert_eq!(cache, seq);
        assert_eq!(norm_key, [seq.clone(), key_frame.clone()].concat());
        assert_eq!(
            validate_access_unit(VideoCodec::Av1, true, &norm_key),
            Ok(())
        );

        // Forced IDR where driver omitted SEQ_HDR -> cached SEQ_HDR is re-injected.
        let raw_key_no_seq = [td.clone(), key_frame.clone()].concat();
        let (norm_key2, is_key2) =
            normalize_nvenc_av1_au(&raw_key_no_seq, true, &mut cache).unwrap();
        assert!(is_key2);
        assert_eq!(norm_key2, [seq.clone(), key_frame].concat());
        assert_eq!(
            validate_access_unit(VideoCodec::Av1, true, &norm_key2),
            Ok(())
        );

        // Inter frame with TD + stray SEQ_HDR -> stripped to [FRAME], passes inter validation.
        let raw_inter = [td.clone(), seq.clone(), inter_frame.clone(), pad].concat();
        let (norm_inter, is_key3) = normalize_nvenc_av1_au(&raw_inter, false, &mut cache).unwrap();
        assert!(!is_key3);
        assert_eq!(norm_inter, inter_frame);
        assert_eq!(
            validate_access_unit(VideoCodec::Av1, false, &norm_inter),
            Ok(())
        );

        // Also supports VA-API-style split OBU_FRAME_HEADER + OBU_TILE_GROUP.
        let fh = make_obu(AV1_OBU_FRAME_HEADER, &[INTER_HDR, 0x01, 0x02]);
        let tg = make_obu(AV1_OBU_TILE_GROUP, &[0xaa; 16]);
        let split_inter = [td, fh.clone(), tg.clone()].concat();
        let (norm_split, is_key4) =
            normalize_nvenc_av1_au(&split_inter, false, &mut cache).unwrap();
        assert!(!is_key4);
        assert_eq!(norm_split, [fh, tg].concat());
        assert_eq!(
            validate_access_unit(VideoCodec::Av1, false, &norm_split),
            Ok(())
        );

        // Malformed OBU (forbidden bit / empty / missing seq hdr on uncached key) fails cleanly.
        let mut empty_cache = Vec::new();
        assert!(normalize_nvenc_av1_au(&raw_key_no_seq, true, &mut empty_cache).is_err());
        let mut bad = raw_key;
        bad[0] |= 0x80;
        assert!(normalize_nvenc_av1_au(&bad, true, &mut cache).is_err());
    }
}
