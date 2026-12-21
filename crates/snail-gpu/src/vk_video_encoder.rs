//! Opt-in pure-Rust Vulkan Video (`VK_KHR_video_encode_*`) hardware encoder
//! backend (RFC-0012 Phase 1).
//!
//! Activated explicitly via `SNAILXR_ENCODER=vkvideo` (or `ZeroCopyVideoSession::open_vkvideo_with_format`).
//! Uses `VK_KHR_video_queue`, `VK_KHR_video_encode_queue`, `VK_KHR_video_encode_h264`,
//! and `VK_KHR_video_encode_h265` on the dedicated `VK_QUEUE_VIDEO_ENCODE_BIT_KHR`
//! queue family of the existing [`GpuDevice`], keeping the NV12 plane handoff
//! 100% VRAM-local via `vkCmdCopyImage` with zero DMA-BUF / CUDA re-import.

use std::ptr;

use ash::vk;
use snail_codec::AccessUnitDependency;
use snail_core::{ClockDomain, FrameId, TimestampNs};

use crate::device::GpuDevice;
use crate::encoder::EncodedAccessUnit;
use crate::vaapi_encoder::{PixelFormat, VaapiCodec};

/// Number of NV12 source slots in the Vulkan Video ring (matches VA-API/NVENC).
pub const VK_VIDEO_RING_SLOTS: usize = 3;

/// Size of the host-visible bitstream readback buffer (8 MiB, generous for 4K IDR).
const BITSTREAM_BUFFER_BYTES: u64 = 8 * 1024 * 1024;

/// Aligns `value` up to the next multiple of `align` (which must be > 0).
pub(crate) fn align_up(value: u32, align: u32) -> u32 {
    let a = align.max(1);
    value.div_ceil(a).saturating_mul(a)
}

/// Computes the 2-slot DPB ping-pong next slot index (`0` <-> `1`).
pub(crate) fn next_dpb_ping_pong(current: usize) -> usize {
    1 - (current & 1)
}

struct VkVideoImage {
    image: vk::Image,
    memory: vk::DeviceMemory,
    view: vk::ImageView,
    layout: vk::ImageLayout,
}

/// Checks whether the given [`GpuDevice`] supports Vulkan Video encoding for
/// `codec` and `pixel_format` (Phase 1: 8-bit NV12 H.264 & HEVC).
pub fn supports_vk_video_codec_with_format(
    gpu: &GpuDevice,
    codec: VaapiCodec,
    pixel_format: PixelFormat,
) -> bool {
    if pixel_format != PixelFormat::Nv12 {
        return false;
    }
    match codec {
        VaapiCodec::H264 => {
            if !gpu.has_vk_video_h264() {
                return false;
            }
        }
        VaapiCodec::Hevc => {
            if !gpu.has_vk_video_h265() {
                return false;
            }
        }
        // AV1 Vulkan Video encode is RFC-0012 Phase 2 (requires Vulkan >= 1.3.302 / ash > 0.38).
        VaapiCodec::Av1 => return false,
    }
    query_video_caps(gpu, codec).is_ok()
}

struct VideoCodecCaps {
    min_coded_extent: vk::Extent2D,
    max_coded_extent: vk::Extent2D,
    picture_access_granularity: vk::Extent2D,
    std_header_version: vk::ExtensionProperties,
    rate_control_modes: vk::VideoEncodeRateControlModeFlagsKHR,
    dpb_separate_images: bool,
}

fn build_h264_profile<'a>(
    h264_profile: &'a mut vk::VideoEncodeH264ProfileInfoKHR<'a>,
) -> vk::VideoProfileInfoKHR<'a> {
    *h264_profile = vk::VideoEncodeH264ProfileInfoKHR::default()
        .std_profile_idc(vk::native::StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_MAIN);
    vk::VideoProfileInfoKHR::default()
        .video_codec_operation(vk::VideoCodecOperationFlagsKHR::ENCODE_H264)
        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
        .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .push_next(h264_profile)
}

fn build_h265_profile<'a>(
    h265_profile: &'a mut vk::VideoEncodeH265ProfileInfoKHR<'a>,
) -> vk::VideoProfileInfoKHR<'a> {
    *h265_profile = vk::VideoEncodeH265ProfileInfoKHR::default()
        .std_profile_idc(vk::native::StdVideoH265ProfileIdc_STD_VIDEO_H265_PROFILE_IDC_MAIN);
    vk::VideoProfileInfoKHR::default()
        .video_codec_operation(vk::VideoCodecOperationFlagsKHR::ENCODE_H265)
        .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
        .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
        .push_next(h265_profile)
}

fn query_video_caps(gpu: &GpuDevice, codec: VaapiCodec) -> Result<VideoCodecCaps, String> {
    let vq_inst = ash::khr::video_queue::Instance::new(gpu.entry(), &gpu.0.instance);
    let mut h264_prof = vk::VideoEncodeH264ProfileInfoKHR::default();
    let mut h265_prof = vk::VideoEncodeH265ProfileInfoKHR::default();
    let mut usage = vk::VideoEncodeUsageInfoKHR::default()
        .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::STREAMING)
        .video_content_hints(vk::VideoEncodeContentFlagsKHR::RENDERED)
        .tuning_mode(vk::VideoEncodeTuningModeKHR::ULTRA_LOW_LATENCY);

    let profile = match codec {
        VaapiCodec::H264 => build_h264_profile(&mut h264_prof).push_next(&mut usage),
        VaapiCodec::Hevc => build_h265_profile(&mut h265_prof).push_next(&mut usage),
        VaapiCodec::Av1 => return Err("Vulkan Video AV1 encode is not enabled in Phase 1".into()),
    };

    let mut enc_caps = vk::VideoEncodeCapabilitiesKHR::default();
    let mut h264_caps = vk::VideoEncodeH264CapabilitiesKHR::default();
    let mut h265_caps = vk::VideoEncodeH265CapabilitiesKHR::default();
    let mut caps = vk::VideoCapabilitiesKHR::default().push_next(&mut enc_caps);
    caps = match codec {
        VaapiCodec::H264 => caps.push_next(&mut h264_caps),
        VaapiCodec::Hevc => caps.push_next(&mut h265_caps),
        VaapiCodec::Av1 => caps,
    };

    // SAFETY: `gpu.0.physical` is a live physical device with `VK_KHR_video_queue` enabled.
    let res = unsafe {
        (vq_inst.fp().get_physical_device_video_capabilities_khr)(
            gpu.0.physical,
            &profile,
            &mut caps,
        )
    };
    if res != vk::Result::SUCCESS {
        return Err(format!(
            "vkGetPhysicalDeviceVideoCapabilitiesKHR({codec:?}) failed: {res:?}"
        ));
    }

    // Verify NV12 (`G8_B8R8_2PLANE_420_UNORM`) is supported for both encode SRC and DPB.
    let profiles = [profile];
    for (label, usage_flags) in [
        ("SRC", vk::ImageUsageFlags::VIDEO_ENCODE_SRC_KHR),
        ("DPB", vk::ImageUsageFlags::VIDEO_ENCODE_DPB_KHR),
    ] {
        let mut profile_list = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
        let fmt_info = vk::PhysicalDeviceVideoFormatInfoKHR::default()
            .image_usage(usage_flags)
            .push_next(&mut profile_list);
        let mut count = 0_u32;
        // SAFETY: two-call Vulkan query on live physical device.
        let r1 = unsafe {
            (vq_inst.fp().get_physical_device_video_format_properties_khr)(
                gpu.0.physical,
                &fmt_info,
                &mut count,
                ptr::null_mut(),
            )
        };
        if r1 != vk::Result::SUCCESS || count == 0 {
            return Err(format!(
                "vkGetPhysicalDeviceVideoFormatPropertiesKHR({label}) returned {r1:?} (count={count})"
            ));
        }
        let mut props = vec![vk::VideoFormatPropertiesKHR::default(); count as usize];
        // SAFETY: `props` has `count` initialized `VideoFormatPropertiesKHR` entries.
        let r2 = unsafe {
            (vq_inst.fp().get_physical_device_video_format_properties_khr)(
                gpu.0.physical,
                &fmt_info,
                &mut count,
                props.as_mut_ptr(),
            )
        };
        if r2 != vk::Result::SUCCESS {
            return Err(format!(
                "vkGetPhysicalDeviceVideoFormatPropertiesKHR({label}) fill failed: {r2:?}"
            ));
        }
        let has_nv12 = props
            .iter()
            .any(|p| p.format == vk::Format::G8_B8R8_2PLANE_420_UNORM);
        if !has_nv12 {
            return Err(format!(
                "Vulkan Video {label} does not advertise G8_B8R8_2PLANE_420_UNORM (NV12)"
            ));
        }
    }

    let dpb_separate_images = caps
        .flags
        .contains(vk::VideoCapabilityFlagsKHR::SEPARATE_REFERENCE_IMAGES);
    let min_coded_extent = caps.min_coded_extent;
    let max_coded_extent = caps.max_coded_extent;
    let picture_access_granularity = caps.picture_access_granularity;
    let std_header_version = caps.std_header_version;
    let rate_control_modes = enc_caps.rate_control_modes;
    Ok(VideoCodecCaps {
        min_coded_extent,
        max_coded_extent,
        picture_access_granularity,
        std_header_version,
        rate_control_modes,
        dpb_separate_images,
    })
}

fn find_memory_type(
    mem_props: &vk::PhysicalDeviceMemoryProperties,
    type_bits: u32,
    required: vk::MemoryPropertyFlags,
) -> Option<u32> {
    (0..mem_props.memory_type_count).find(|&idx| {
        type_bits & (1 << idx) != 0
            && mem_props.memory_types[idx as usize]
                .property_flags
                .contains(required)
    })
}

/// Builds a BT.709 H.264 SPS + PPS pair (Main profile, 8-bit 4:2:0, 1 ref frame, zero B-frames).
pub(crate) fn build_h264_sps_pps(
    width: u32,
    height: u32,
    coded_width: u32,
    coded_height: u32,
    fps_num: u32,
) -> (
    vk::native::StdVideoH264SequenceParameterSetVui,
    vk::native::StdVideoH264SequenceParameterSet,
    vk::native::StdVideoH264PictureParameterSet,
) {
    // SAFETY: POD bitfield struct from Khronos `vk_video` C headers; all-zero is valid.
    let mut vui_flags: vk::native::StdVideoH264SpsVuiFlags = unsafe { std::mem::zeroed() };
    vui_flags.set_video_signal_type_present_flag(1);
    vui_flags.set_video_full_range_flag(0); // BT.709 limited range (matches dynamic_sbs_nv12.comp)
    vui_flags.set_color_description_present_flag(1);
    vui_flags.set_timing_info_present_flag(1);
    vui_flags.set_fixed_frame_rate_flag(1);
    vui_flags.set_bitstream_restriction_flag(1);

    let vui = vk::native::StdVideoH264SequenceParameterSetVui {
        flags: vui_flags,
        aspect_ratio_idc:
            vk::native::StdVideoH264AspectRatioIdc_STD_VIDEO_H264_ASPECT_RATIO_IDC_SQUARE,
        sar_width: 1,
        sar_height: 1,
        video_format: 5,             // Unspecified
        colour_primaries: 1,         // BT.709
        transfer_characteristics: 1, // BT.709
        matrix_coefficients: 1,      // BT.709
        num_units_in_tick: 1,
        time_scale: fps_num.max(1).saturating_mul(2),
        max_num_reorder_frames: 0,
        max_dec_frame_buffering: 1,
        chroma_sample_loc_type_top_field: 0,
        chroma_sample_loc_type_bottom_field: 0,
        reserved1: 0,
        pHrdParameters: ptr::null(),
    };

    let mb_w = align_up(coded_width, 16) / 16;
    let mb_h = align_up(coded_height, 16) / 16;
    let crop_right = (mb_w * 16).saturating_sub(width) / 2;
    let crop_bottom = (mb_h * 16).saturating_sub(height) / 2;

    // SAFETY: POD bitfield struct from Khronos `vk_video` C headers; all-zero is valid.
    let mut sps_flags: vk::native::StdVideoH264SpsFlags = unsafe { std::mem::zeroed() };
    sps_flags.set_frame_mbs_only_flag(1);
    sps_flags.set_direct_8x8_inference_flag(1);
    sps_flags.set_vui_parameters_present_flag(1);
    if crop_right > 0 || crop_bottom > 0 {
        sps_flags.set_frame_cropping_flag(1);
    }

    let sps = vk::native::StdVideoH264SequenceParameterSet {
        flags: sps_flags,
        profile_idc: vk::native::StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_MAIN,
        level_idc: vk::native::StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_2,
        chroma_format_idc:
            vk::native::StdVideoH264ChromaFormatIdc_STD_VIDEO_H264_CHROMA_FORMAT_IDC_420,
        seq_parameter_set_id: 0,
        bit_depth_luma_minus8: 0,
        bit_depth_chroma_minus8: 0,
        log2_max_frame_num_minus4: 4, // max_frame_num = 256
        pic_order_cnt_type: vk::native::StdVideoH264PocType_STD_VIDEO_H264_POC_TYPE_2,
        offset_for_non_ref_pic: 0,
        offset_for_top_to_bottom_field: 0,
        log2_max_pic_order_cnt_lsb_minus4: 4,
        num_ref_frames_in_pic_order_cnt_cycle: 0,
        max_num_ref_frames: 1,
        reserved1: 0,
        pic_width_in_mbs_minus1: mb_w.saturating_sub(1),
        pic_height_in_map_units_minus1: mb_h.saturating_sub(1),
        frame_crop_left_offset: 0,
        frame_crop_right_offset: crop_right,
        frame_crop_top_offset: 0,
        frame_crop_bottom_offset: crop_bottom,
        reserved2: 0,
        pOffsetForRefFrame: ptr::null(),
        pScalingLists: ptr::null(),
        pSequenceParameterSetVui: ptr::null(), // Linked by caller on stack
    };

    // SAFETY: POD bitfield struct from Khronos `vk_video` C headers; all-zero is valid.
    let mut pps_flags: vk::native::StdVideoH264PpsFlags = unsafe { std::mem::zeroed() };
    pps_flags.set_entropy_coding_mode_flag(1); // CABAC
    pps_flags.set_deblocking_filter_control_present_flag(1);

    let pps = vk::native::StdVideoH264PictureParameterSet {
        flags: pps_flags,
        seq_parameter_set_id: 0,
        pic_parameter_set_id: 0,
        num_ref_idx_l0_default_active_minus1: 0,
        num_ref_idx_l1_default_active_minus1: 0,
        weighted_bipred_idc:
            vk::native::StdVideoH264WeightedBipredIdc_STD_VIDEO_H264_WEIGHTED_BIPRED_IDC_DEFAULT,
        pic_init_qp_minus26: 0,
        pic_init_qs_minus26: 0,
        chroma_qp_index_offset: 0,
        second_chroma_qp_index_offset: 0,
        pScalingLists: ptr::null(),
    };

    (vui, sps, pps)
}

/// Builds a BT.709 H.265 VPS + SPS + PPS triple (Main 8-bit 4:2:0, 1 ref frame, zero B-frames).
pub(crate) struct H265ParamSetBundle {
    pub ptl: vk::native::StdVideoH265ProfileTierLevel,
    pub dec_pic_buf_mgr: vk::native::StdVideoH265DecPicBufMgr,
    pub vui: vk::native::StdVideoH265SequenceParameterSetVui,
    pub vps: vk::native::StdVideoH265VideoParameterSet,
    pub sps: vk::native::StdVideoH265SequenceParameterSet,
    pub pps: vk::native::StdVideoH265PictureParameterSet,
}

pub(crate) fn build_h265_param_sets(
    width: u32,
    height: u32,
    coded_width: u32,
    coded_height: u32,
    fps_num: u32,
) -> H265ParamSetBundle {
    // SAFETY: POD bitfield struct from Khronos `vk_video` C headers; all-zero is valid.
    let mut ptl_flags: vk::native::StdVideoH265ProfileTierLevelFlags =
        unsafe { std::mem::zeroed() };
    ptl_flags.set_general_progressive_source_flag(1);
    ptl_flags.set_general_frame_only_constraint_flag(1);

    let ptl = vk::native::StdVideoH265ProfileTierLevel {
        flags: ptl_flags,
        general_profile_idc: vk::native::StdVideoH265ProfileIdc_STD_VIDEO_H265_PROFILE_IDC_MAIN,
        general_level_idc: vk::native::StdVideoH265LevelIdc_STD_VIDEO_H265_LEVEL_IDC_5_1,
    };

    let mut dec_pic_buf_mgr = vk::native::StdVideoH265DecPicBufMgr {
        max_latency_increase_plus1: [0; 7],
        max_dec_pic_buffering_minus1: [0; 7],
        max_num_reorder_pics: [0; 7],
    };
    dec_pic_buf_mgr.max_dec_pic_buffering_minus1[0] = 1;
    dec_pic_buf_mgr.max_num_reorder_pics[0] = 0;

    // SAFETY: POD bitfield struct from Khronos `vk_video` C headers; all-zero is valid.
    let mut vui_flags: vk::native::StdVideoH265SpsVuiFlags = unsafe { std::mem::zeroed() };
    vui_flags.set_video_signal_type_present_flag(1);
    vui_flags.set_video_full_range_flag(0);
    vui_flags.set_colour_description_present_flag(1);
    vui_flags.set_vui_timing_info_present_flag(1);

    let vui = vk::native::StdVideoH265SequenceParameterSetVui {
        flags: vui_flags,
        aspect_ratio_idc:
            vk::native::StdVideoH265AspectRatioIdc_STD_VIDEO_H265_ASPECT_RATIO_IDC_SQUARE,
        sar_width: 1,
        sar_height: 1,
        video_format: 5,
        colour_primaries: 1,
        transfer_characteristics: 1,
        matrix_coeffs: 1,
        chroma_sample_loc_type_top_field: 0,
        chroma_sample_loc_type_bottom_field: 0,
        reserved1: 0,
        reserved2: 0,
        def_disp_win_left_offset: 0,
        def_disp_win_right_offset: 0,
        def_disp_win_top_offset: 0,
        def_disp_win_bottom_offset: 0,
        vui_num_units_in_tick: 1,
        vui_time_scale: fps_num.max(1),
        vui_num_ticks_poc_diff_one_minus1: 0,
        min_spatial_segmentation_idc: 0,
        reserved3: 0,
        max_bytes_per_pic_denom: 0,
        max_bits_per_min_cu_denom: 0,
        log2_max_mv_length_horizontal: 15,
        log2_max_mv_length_vertical: 15,
        pHrdParameters: ptr::null(),
    };

    // SAFETY: POD bitfield struct from Khronos `vk_video` C headers; all-zero is valid.
    let mut vps_flags: vk::native::StdVideoH265VpsFlags = unsafe { std::mem::zeroed() };
    vps_flags.set_vps_temporal_id_nesting_flag(1);
    vps_flags.set_vps_sub_layer_ordering_info_present_flag(1);
    vps_flags.set_vps_timing_info_present_flag(1);

    let vps = vk::native::StdVideoH265VideoParameterSet {
        flags: vps_flags,
        vps_video_parameter_set_id: 0,
        vps_max_sub_layers_minus1: 0,
        reserved1: 0,
        reserved2: 0,
        vps_num_units_in_tick: 1,
        vps_time_scale: fps_num.max(1),
        vps_num_ticks_poc_diff_one_minus1: 0,
        reserved3: 0,
        pDecPicBufMgr: ptr::null(),
        pHrdParameters: ptr::null(),
        pProfileTierLevel: ptr::null(),
    };

    let aligned_w = align_up(coded_width, 16);
    let aligned_h = align_up(coded_height, 16);
    let crop_right = aligned_w.saturating_sub(width) / 2;
    let crop_bottom = aligned_h.saturating_sub(height) / 2;

    let mut sps_flags = vk::native::StdVideoH265SpsFlags {
        _bitfield_align_1: [],
        _bitfield_1: Default::default(),
    };
    sps_flags.set_sps_temporal_id_nesting_flag(1);
    sps_flags.set_vui_parameters_present_flag(1);
    sps_flags.set_sample_adaptive_offset_enabled_flag(1);
    if crop_right > 0 || crop_bottom > 0 {
        sps_flags.set_conformance_window_flag(1);
    }

    let sps = vk::native::StdVideoH265SequenceParameterSet {
        flags: sps_flags,
        chroma_format_idc:
            vk::native::StdVideoH265ChromaFormatIdc_STD_VIDEO_H265_CHROMA_FORMAT_IDC_420,
        pic_width_in_luma_samples: aligned_w,
        pic_height_in_luma_samples: aligned_h,
        sps_video_parameter_set_id: 0,
        sps_max_sub_layers_minus1: 0,
        sps_seq_parameter_set_id: 0,
        bit_depth_luma_minus8: 0,
        bit_depth_chroma_minus8: 0,
        log2_max_pic_order_cnt_lsb_minus4: 4,
        log2_min_luma_coding_block_size_minus3: 0, // min CU = 8
        log2_diff_max_min_luma_coding_block_size: 2, // max CTU = 32 (safe across Intel/AMD/NVIDIA)
        log2_min_luma_transform_block_size_minus2: 0, // min TU = 4
        log2_diff_max_min_luma_transform_block_size: 3, // max TU = 32
        max_transform_hierarchy_depth_inter: 2,
        max_transform_hierarchy_depth_intra: 2,
        num_short_term_ref_pic_sets: 0,
        num_long_term_ref_pics_sps: 0,
        pcm_sample_bit_depth_luma_minus1: 0,
        pcm_sample_bit_depth_chroma_minus1: 0,
        log2_min_pcm_luma_coding_block_size_minus3: 0,
        log2_diff_max_min_pcm_luma_coding_block_size: 0,
        reserved1: 0,
        reserved2: 0,
        palette_max_size: 0,
        delta_palette_max_predictor_size: 0,
        motion_vector_resolution_control_idc: 0,
        sps_num_palette_predictor_initializers_minus1: 0,
        conf_win_left_offset: 0,
        conf_win_right_offset: crop_right,
        conf_win_top_offset: 0,
        conf_win_bottom_offset: crop_bottom,
        pProfileTierLevel: ptr::null(),
        pDecPicBufMgr: ptr::null(),
        pScalingLists: ptr::null(),
        pShortTermRefPicSet: ptr::null(),
        pLongTermRefPicsSps: ptr::null(),
        pSequenceParameterSetVui: ptr::null(),
        pPredictorPaletteEntries: ptr::null(),
    };

    let mut pps_flags = vk::native::StdVideoH265PpsFlags {
        _bitfield_align_1: [],
        _bitfield_1: Default::default(),
    };
    pps_flags.set_cu_qp_delta_enabled_flag(1);

    let pps = vk::native::StdVideoH265PictureParameterSet {
        flags: pps_flags,
        pps_pic_parameter_set_id: 0,
        pps_seq_parameter_set_id: 0,
        sps_video_parameter_set_id: 0,
        num_extra_slice_header_bits: 0,
        num_ref_idx_l0_default_active_minus1: 0,
        num_ref_idx_l1_default_active_minus1: 0,
        init_qp_minus26: 0,
        diff_cu_qp_delta_depth: 0,
        pps_cb_qp_offset: 0,
        pps_cr_qp_offset: 0,
        pps_beta_offset_div2: 0,
        pps_tc_offset_div2: 0,
        log2_parallel_merge_level_minus2: 0,
        log2_max_transform_skip_block_size_minus2: 0,
        diff_cu_chroma_qp_offset_depth: 0,
        chroma_qp_offset_list_len_minus1: 0,
        cb_qp_offset_list: [0; 6],
        cr_qp_offset_list: [0; 6],
        log2_sao_offset_scale_luma: 0,
        log2_sao_offset_scale_chroma: 0,
        pps_act_y_qp_offset_plus5: 0,
        pps_act_cb_qp_offset_plus5: 0,
        pps_act_cr_qp_offset_plus3: 0,
        pps_num_palette_predictor_initializers: 0,
        luma_bit_depth_entry_minus8: 0,
        chroma_bit_depth_entry_minus8: 0,
        num_tile_columns_minus1: 0,
        num_tile_rows_minus1: 0,
        reserved1: 0,
        reserved2: 0,
        column_width_minus1: [0; 19],
        row_height_minus1: [0; 21],
        reserved3: 0,
        pScalingLists: ptr::null(),
        pPredictorPaletteEntries: ptr::null(),
    };

    H265ParamSetBundle {
        ptl,
        dec_pic_buf_mgr,
        vui,
        vps,
        sps,
        pps,
    }
}

/// Pure-Rust Vulkan Video (`VK_KHR_video_encode_*`) hardware encoder.
pub struct VkVideoEncoder {
    gpu: GpuDevice,
    codec: VaapiCodec,
    pixel_format: PixelFormat,
    width: u32,
    height: u32,
    coded_width: u32,
    coded_height: u32,
    fps_num: u32,
    bitrate_bps: u32,
    applied_bitrate_bps: u32,
    profile_name: &'static str,
    video_queue_family: u32,
    video_queue: vk::Queue,
    vq_dev: ash::khr::video_queue::Device,
    ve_dev: ash::khr::video_encode_queue::Device,
    sync2_dev: ash::khr::synchronization2::Device,
    video_session: vk::VideoSessionKHR,
    session_memories: Vec<vk::DeviceMemory>,
    session_params: vk::VideoSessionParametersKHR,
    cached_headers: Vec<u8>,
    src_images: Vec<VkVideoImage>,
    dpb_images: Vec<VkVideoImage>,
    bitstream_buf: vk::Buffer,
    bitstream_mem: vk::DeviceMemory,
    bitstream_ptr: *mut u8,
    bitstream_size: u64,
    feedback_pool: vk::QueryPool,
    copy_cmd_pool: vk::CommandPool,
    copy_cmd: vk::CommandBuffer,
    copy_done_sem: vk::Semaphore,
    encode_cmd_pool: vk::CommandPool,
    encode_cmd: vk::CommandBuffer,
    encode_fence: vk::Fence,
    rc_mode: vk::VideoEncodeRateControlModeFlagsKHR,
    dpb_initialized: [bool; 2],
    active_ref_slot: Option<usize>,
    next_dpb_slot: usize,
    frame_num: u32,
    idr_pic_id: u16,
    poc: i32,
    needs_session_reset: bool,
    needs_rc_update: bool,
}

// SAFETY: `VkVideoEncoder` owns its Vulkan handles and is serialized by `ZeroCopyVideoSession`
// (and `GpuDevice`'s internal queue mutexes).
unsafe impl Send for VkVideoEncoder {}

impl VkVideoEncoder {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        gpu: &GpuDevice,
        codec: VaapiCodec,
        pixel_format: PixelFormat,
        width: u32,
        height: u32,
        fps_num: u32,
        bitrate_bps: u32,
    ) -> Result<Self, String> {
        if pixel_format != PixelFormat::Nv12 {
            return Err(format!(
                "Vulkan Video Phase 1 supports PixelFormat::Nv12 only (got {pixel_format:?})"
            ));
        }
        if width < 64 || height < 64 || (width & 1) != 0 || (height & 1) != 0 {
            return Err(format!("invalid Vulkan Video dimensions {width}x{height}"));
        }
        let Some((video_queue_family, video_queue)) = gpu.video_encode_queue() else {
            return Err("GpuDevice has no VK_QUEUE_VIDEO_ENCODE_BIT_KHR queue".into());
        };
        let caps_info = query_video_caps(gpu, codec)?;
        let coded_width = align_up(width, caps_info.picture_access_granularity.width.max(16));
        let coded_height = align_up(height, caps_info.picture_access_granularity.height.max(16));
        if coded_width < caps_info.min_coded_extent.width
            || coded_height < caps_info.min_coded_extent.height
            || coded_width > caps_info.max_coded_extent.width
            || coded_height > caps_info.max_coded_extent.height
        {
            return Err(format!(
                "Vulkan Video coded extent {coded_width}x{coded_height} outside driver limits {:?}..{:?}",
                caps_info.min_coded_extent, caps_info.max_coded_extent
            ));
        }

        let dev = &gpu.0.device;
        let vq_dev = ash::khr::video_queue::Device::new(&gpu.0.instance, dev);
        let ve_dev = ash::khr::video_encode_queue::Device::new(&gpu.0.instance, dev);
        let sync2_dev = ash::khr::synchronization2::Device::new(&gpu.0.instance, dev);

        let mut h264_prof = vk::VideoEncodeH264ProfileInfoKHR::default();
        let mut h265_prof = vk::VideoEncodeH265ProfileInfoKHR::default();
        let mut usage = vk::VideoEncodeUsageInfoKHR::default()
            .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::STREAMING)
            .video_content_hints(vk::VideoEncodeContentFlagsKHR::RENDERED)
            .tuning_mode(vk::VideoEncodeTuningModeKHR::ULTRA_LOW_LATENCY);
        let profile = match codec {
            VaapiCodec::H264 => build_h264_profile(&mut h264_prof).push_next(&mut usage),
            VaapiCodec::Hevc => build_h265_profile(&mut h265_prof).push_next(&mut usage),
            VaapiCodec::Av1 => return Err("Vulkan Video AV1 not enabled in Phase 1".into()),
        };

        let std_header_version = caps_info.std_header_version;
        let session_create = vk::VideoSessionCreateInfoKHR::default()
            .queue_family_index(video_queue_family)
            .video_profile(&profile)
            .picture_format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
            .max_coded_extent(vk::Extent2D {
                width: coded_width,
                height: coded_height,
            })
            .reference_picture_format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
            .max_dpb_slots(2)
            .max_active_reference_pictures(1)
            .std_header_version(&std_header_version);

        let mut video_session = vk::VideoSessionKHR::null();
        // SAFETY: `session_create` references valid stack profile/header structs.
        let res = unsafe {
            (vq_dev.fp().create_video_session_khr)(
                dev.handle(),
                &session_create,
                ptr::null(),
                &mut video_session,
            )
        };
        if res != vk::Result::SUCCESS {
            return Err(format!("vkCreateVideoSessionKHR failed: {res:?}"));
        }

        // Bind video session memory requirements.
        let mut mem_req_count = 0_u32;
        // SAFETY: two-call Vulkan query on live `video_session`.
        let r1 = unsafe {
            (vq_dev.fp().get_video_session_memory_requirements_khr)(
                dev.handle(),
                video_session,
                &mut mem_req_count,
                ptr::null_mut(),
            )
        };
        if r1 != vk::Result::SUCCESS {
            unsafe {
                (vq_dev.fp().destroy_video_session_khr)(dev.handle(), video_session, ptr::null());
            }
            return Err(format!(
                "vkGetVideoSessionMemoryRequirementsKHR(count) failed: {r1:?}"
            ));
        }
        let mut mem_reqs =
            vec![vk::VideoSessionMemoryRequirementsKHR::default(); mem_req_count as usize];
        if mem_req_count > 0 {
            // SAFETY: `mem_reqs` has `mem_req_count` elements.
            let r2 = unsafe {
                (vq_dev.fp().get_video_session_memory_requirements_khr)(
                    dev.handle(),
                    video_session,
                    &mut mem_req_count,
                    mem_reqs.as_mut_ptr(),
                )
            };
            if r2 != vk::Result::SUCCESS {
                unsafe {
                    (vq_dev.fp().destroy_video_session_khr)(
                        dev.handle(),
                        video_session,
                        ptr::null(),
                    );
                }
                return Err(format!(
                    "vkGetVideoSessionMemoryRequirementsKHR(fill) failed: {r2:?}"
                ));
            }
        }

        let mut session_memories = Vec::with_capacity(mem_reqs.len());
        let mut bind_infos = Vec::with_capacity(mem_reqs.len());
        for req in &mem_reqs {
            let Some(mem_type) = find_memory_type(
                &gpu.0.memory,
                req.memory_requirements.memory_type_bits,
                vk::MemoryPropertyFlags::DEVICE_LOCAL,
            )
            .or_else(|| {
                find_memory_type(
                    &gpu.0.memory,
                    req.memory_requirements.memory_type_bits,
                    vk::MemoryPropertyFlags::empty(),
                )
            }) else {
                for mem in session_memories {
                    unsafe { dev.free_memory(mem, None) };
                }
                unsafe {
                    (vq_dev.fp().destroy_video_session_khr)(
                        dev.handle(),
                        video_session,
                        ptr::null(),
                    );
                }
                return Err("no compatible Vulkan memory type for video session".into());
            };
            let alloc = vk::MemoryAllocateInfo::default()
                .allocation_size(req.memory_requirements.size)
                .memory_type_index(mem_type);
            let mem = match unsafe { dev.allocate_memory(&alloc, None) } {
                Ok(m) => m,
                Err(err) => {
                    for m in session_memories {
                        unsafe { dev.free_memory(m, None) };
                    }
                    unsafe {
                        (vq_dev.fp().destroy_video_session_khr)(
                            dev.handle(),
                            video_session,
                            ptr::null(),
                        );
                    }
                    return Err(format!("allocate video session memory: {err:?}"));
                }
            };
            session_memories.push(mem);
            bind_infos.push(
                vk::BindVideoSessionMemoryInfoKHR::default()
                    .memory_bind_index(req.memory_bind_index)
                    .memory(mem)
                    .memory_offset(0)
                    .memory_size(req.memory_requirements.size),
            );
        }
        if !bind_infos.is_empty() {
            // SAFETY: `bind_infos` references live allocations matching `mem_reqs`.
            let bind_res = unsafe {
                (vq_dev.fp().bind_video_session_memory_khr)(
                    dev.handle(),
                    video_session,
                    bind_infos.len() as u32,
                    bind_infos.as_ptr(),
                )
            };
            if bind_res != vk::Result::SUCCESS {
                for m in session_memories {
                    unsafe { dev.free_memory(m, None) };
                }
                unsafe {
                    (vq_dev.fp().destroy_video_session_khr)(
                        dev.handle(),
                        video_session,
                        ptr::null(),
                    );
                }
                return Err(format!("vkBindVideoSessionMemoryKHR failed: {bind_res:?}"));
            }
        }

        // Create codec session parameters and query driver-serialized Annex-B headers.
        let (session_params, cached_headers) = match create_session_params_and_headers(
            dev,
            &vq_dev,
            &ve_dev,
            video_session,
            codec,
            width,
            height,
            coded_width,
            coded_height,
            fps_num,
        ) {
            Ok(pair) => pair,
            Err(err) => {
                for m in session_memories {
                    unsafe { dev.free_memory(m, None) };
                }
                unsafe {
                    (vq_dev.fp().destroy_video_session_khr)(
                        dev.handle(),
                        video_session,
                        ptr::null(),
                    );
                }
                return Err(err);
            }
        };

        // Allocate NV12 encode source ring images and 2 DPB reference images.
        let mut src_images = Vec::with_capacity(VK_VIDEO_RING_SLOTS);
        let mut dpb_images = Vec::with_capacity(2);
        let alloc_images = (|| -> Result<(), String> {
            let profiles = [profile];
            let profile_list = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
            for _ in 0..VK_VIDEO_RING_SLOTS {
                src_images.push(create_nv12_video_image(
                    gpu,
                    coded_width,
                    coded_height,
                    vk::ImageUsageFlags::VIDEO_ENCODE_SRC_KHR | vk::ImageUsageFlags::TRANSFER_DST,
                    &profile_list,
                )?);
            }
            // Note: even when `dpb_separate_images` is false, allocating 2 distinct DPB
            // images works when `SEPARATE_REFERENCE_IMAGES` is set; if not set, a 2-layer
            // array image would be needed, so we record the capability.
            let _ = caps_info.dpb_separate_images;
            for _ in 0..2 {
                dpb_images.push(create_nv12_video_image(
                    gpu,
                    coded_width,
                    coded_height,
                    vk::ImageUsageFlags::VIDEO_ENCODE_DPB_KHR,
                    &profile_list,
                )?);
            }
            Ok(())
        })();
        if let Err(err) = alloc_images {
            destroy_video_images(dev, src_images);
            destroy_video_images(dev, dpb_images);
            unsafe {
                (vq_dev.fp().destroy_video_session_parameters_khr)(
                    dev.handle(),
                    session_params,
                    ptr::null(),
                );
                for m in session_memories {
                    dev.free_memory(m, None);
                }
                (vq_dev.fp().destroy_video_session_khr)(dev.handle(), video_session, ptr::null());
            }
            return Err(err);
        }

        // Allocate host-visible bitstream readback buffer.
        let (bitstream_buf, bitstream_mem, bitstream_ptr) = {
            let profiles = [profile];
            let mut profile_list = vk::VideoProfileListInfoKHR::default().profiles(&profiles);
            let buf_info = vk::BufferCreateInfo::default()
                .size(BITSTREAM_BUFFER_BYTES)
                .usage(vk::BufferUsageFlags::VIDEO_ENCODE_DST_KHR)
                .sharing_mode(vk::SharingMode::EXCLUSIVE)
                .push_next(&mut profile_list);
            let buf = unsafe { dev.create_buffer(&buf_info, None) }
                .map_err(|e| format!("create bitstream buffer: {e:?}"))?;
            let req = unsafe { dev.get_buffer_memory_requirements(buf) };
            let mem_type = find_memory_type(
                &gpu.0.memory,
                req.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE
                    | vk::MemoryPropertyFlags::HOST_COHERENT
                    | vk::MemoryPropertyFlags::HOST_CACHED,
            )
            .or_else(|| {
                find_memory_type(
                    &gpu.0.memory,
                    req.memory_type_bits,
                    vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
                )
            })
            .ok_or_else(|| {
                unsafe { dev.destroy_buffer(buf, None) };
                "no HOST_VISIBLE memory type for Vulkan Video bitstream buffer".to_string()
            })?;
            let mem = unsafe {
                dev.allocate_memory(
                    &vk::MemoryAllocateInfo::default()
                        .allocation_size(req.size)
                        .memory_type_index(mem_type),
                    None,
                )
            }
            .map_err(|e| {
                unsafe { dev.destroy_buffer(buf, None) };
                format!("allocate bitstream memory: {e:?}")
            })?;
            if let Err(e) = unsafe { dev.bind_buffer_memory(buf, mem, 0) } {
                unsafe {
                    dev.destroy_buffer(buf, None);
                    dev.free_memory(mem, None);
                }
                return Err(format!("bind bitstream memory: {e:?}"));
            }
            let ptr = unsafe {
                dev.map_memory(mem, 0, BITSTREAM_BUFFER_BYTES, vk::MemoryMapFlags::empty())
            }
            .map_err(|e| {
                unsafe {
                    dev.destroy_buffer(buf, None);
                    dev.free_memory(mem, None);
                }
                format!("map bitstream memory: {e:?}")
            })?
            .cast::<u8>();
            (buf, mem, ptr)
        };

        // Create VIDEO_ENCODE_FEEDBACK query pool (1 query: offset + bytes written + status).
        let mut feedback_create = vk::QueryPoolVideoEncodeFeedbackCreateInfoKHR::default()
            .encode_feedback_flags(
                vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BUFFER_OFFSET
                    | vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BYTES_WRITTEN,
            );
        let mut profile_for_pool = profile;
        let pool_info = vk::QueryPoolCreateInfo::default()
            .query_type(vk::QueryType::VIDEO_ENCODE_FEEDBACK_KHR)
            .query_count(1)
            .push_next(&mut profile_for_pool)
            .push_next(&mut feedback_create);
        let feedback_pool = unsafe { dev.create_query_pool(&pool_info, None) }
            .map_err(|e| format!("create video encode feedback query pool: {e:?}"))?;

        // Command pools / buffers / sync objects for VRAM-local copy and video encode queues.
        let copy_cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(gpu.0.queue_family),
                None,
            )
        }
        .map_err(|e| format!("create copy cmd pool: {e:?}"))?;
        let copy_cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(copy_cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }
        .map_err(|e| format!("alloc copy cmd buf: {e:?}"))?[0];
        let copy_done_sem =
            unsafe { dev.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
                .map_err(|e| format!("create copy semaphore: {e:?}"))?;

        let encode_cmd_pool = unsafe {
            dev.create_command_pool(
                &vk::CommandPoolCreateInfo::default()
                    .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER)
                    .queue_family_index(video_queue_family),
                None,
            )
        }
        .map_err(|e| format!("create video encode cmd pool: {e:?}"))?;
        let encode_cmd = unsafe {
            dev.allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(encode_cmd_pool)
                    .level(vk::CommandBufferLevel::PRIMARY)
                    .command_buffer_count(1),
            )
        }
        .map_err(|e| format!("alloc video encode cmd buf: {e:?}"))?[0];
        let encode_fence = unsafe { dev.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(|e| format!("create video encode fence: {e:?}"))?;

        let rc_mode = if caps_info
            .rate_control_modes
            .contains(vk::VideoEncodeRateControlModeFlagsKHR::CBR)
        {
            vk::VideoEncodeRateControlModeFlagsKHR::CBR
        } else if caps_info
            .rate_control_modes
            .contains(vk::VideoEncodeRateControlModeFlagsKHR::VBR)
        {
            vk::VideoEncodeRateControlModeFlagsKHR::VBR
        } else {
            vk::VideoEncodeRateControlModeFlagsKHR::DEFAULT
        };

        let profile_name = match codec {
            VaapiCodec::H264 => "VkVideo H.264 Main",
            VaapiCodec::Hevc => "VkVideo HEVC Main",
            VaapiCodec::Av1 => "VkVideo AV1 Main",
        };

        Ok(Self {
            gpu: gpu.clone(),
            codec,
            pixel_format,
            width,
            height,
            coded_width,
            coded_height,
            fps_num: fps_num.max(1),
            bitrate_bps: bitrate_bps.max(1_000_000),
            applied_bitrate_bps: bitrate_bps.max(1_000_000),
            profile_name,
            video_queue_family,
            video_queue,
            vq_dev,
            ve_dev,
            sync2_dev,
            video_session,
            session_memories,
            session_params,
            cached_headers,
            src_images,
            dpb_images,
            bitstream_buf,
            bitstream_mem,
            bitstream_ptr,
            bitstream_size: BITSTREAM_BUFFER_BYTES,
            feedback_pool,
            copy_cmd_pool,
            copy_cmd,
            copy_done_sem,
            encode_cmd_pool,
            encode_cmd,
            encode_fence,
            rc_mode,
            dpb_initialized: [false; 2],
            active_ref_slot: None,
            next_dpb_slot: 0,
            frame_num: 0,
            idr_pic_id: 0,
            poc: 0,
            needs_session_reset: true,
            needs_rc_update: true,
        })
    }

    pub fn slot_count(&self) -> usize {
        self.src_images.len()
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

    pub fn codec(&self) -> VaapiCodec {
        self.codec
    }

    pub fn pixel_format(&self) -> PixelFormat {
        self.pixel_format
    }

    pub fn profile_name(&self) -> &'static str {
        self.profile_name
    }

    pub fn cached_headers(&self) -> &[u8] {
        &self.cached_headers
    }

    pub fn set_bitrate_bps(&mut self, bitrate_bps: u32) -> Result<(), String> {
        let clamped = bitrate_bps.max(1_000_000);
        if clamped != self.bitrate_bps {
            self.bitrate_bps = clamped;
            self.needs_rc_update = true;
        }
        Ok(())
    }

    /// Copies the compute-generated Y (`R8_UNORM`) and UV (`R8G8_UNORM`) planes
    /// into `src_images[slot]` inside Vulkan VRAM and encodes one H.264/HEVC AU.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_slot_gop(
        &mut self,
        slot: u32,
        y_plane: vk::Image,
        uv_plane: vk::Image,
        frame_id: FrameId,
        source_time: TimestampNs,
        allow_p: bool,
        force_idr: bool,
    ) -> Result<EncodedAccessUnit, String> {
        if source_time.domain() != ClockDomain::Pc {
            return Err("source_time must be in ClockDomain::Pc".into());
        }
        let slot_idx = (slot as usize) % self.src_images.len();
        let is_idr = force_idr || !allow_p || self.active_ref_slot.is_none();
        if is_idr {
            self.frame_num = 0;
            self.poc = 0;
        }
        let recon_slot = if is_idr { 0 } else { self.next_dpb_slot };
        let ref_slot = if is_idr { None } else { self.active_ref_slot };

        let dev = &self.gpu.0.device;
        let same_family = self.gpu.0.queue_family == self.video_queue_family;

        // 1. Copy Y + UV planes into `src_images[slot_idx]` on the graphics/compute queue.
        {
            let _gfx_lock = self
                .gpu
                .0
                .queue_lock
                .lock()
                .map_err(|_| "graphics queue mutex poisoned".to_string())?;
            let src_img = &mut self.src_images[slot_idx];
            // SAFETY: `copy_cmd` is idle because the previous frame waited `encode_fence`.
            unsafe {
                dev.reset_command_buffer(self.copy_cmd, vk::CommandBufferResetFlags::empty())
                    .map_err(|e| format!("reset copy cmd: {e:?}"))?;
                dev.begin_command_buffer(
                    self.copy_cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin copy cmd: {e:?}"))?;

                let pre_barriers = [
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                        .old_layout(vk::ImageLayout::GENERAL)
                        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .image(y_plane)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::ALL_COMMANDS)
                        .src_access_mask(vk::AccessFlags2::MEMORY_WRITE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_READ)
                        .old_layout(vk::ImageLayout::GENERAL)
                        .new_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .image(uv_plane)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::NONE)
                        .src_access_mask(vk::AccessFlags2::NONE)
                        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
                        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                        .old_layout(src_img.layout)
                        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .image(src_img.image)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                ];
                let dep = vk::DependencyInfo::default().image_memory_barriers(&pre_barriers);
                (self.sync2_dev.fp().cmd_pipeline_barrier2_khr)(self.copy_cmd, &dep);

                let y_copy = vk::ImageCopy {
                    src_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    src_offset: vk::Offset3D::default(),
                    dst_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::PLANE_0,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    dst_offset: vk::Offset3D::default(),
                    extent: vk::Extent3D {
                        width: self.width,
                        height: self.height,
                        depth: 1,
                    },
                };
                dev.cmd_copy_image(
                    self.copy_cmd,
                    y_plane,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    src_img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[y_copy],
                );

                let uv_copy = vk::ImageCopy {
                    src_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::COLOR,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    src_offset: vk::Offset3D::default(),
                    dst_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: vk::ImageAspectFlags::PLANE_1,
                        mip_level: 0,
                        base_array_layer: 0,
                        layer_count: 1,
                    },
                    dst_offset: vk::Offset3D::default(),
                    extent: vk::Extent3D {
                        width: self.width / 2,
                        height: self.height / 2,
                        depth: 1,
                    },
                };
                dev.cmd_copy_image(
                    self.copy_cmd,
                    uv_plane,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    src_img.image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &[uv_copy],
                );

                // Transition Y/UV back to GENERAL for next compute pass, and release `src_img`
                // to the video encode queue family (or directly to VIDEO_ENCODE_SRC_KHR).
                let post_barriers = [
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COPY)
                        .src_access_mask(vk::AccessFlags2::TRANSFER_READ)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_WRITE)
                        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .image(y_plane)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COPY)
                        .src_access_mask(vk::AccessFlags2::TRANSFER_READ)
                        .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                        .dst_access_mask(vk::AccessFlags2::SHADER_WRITE)
                        .old_layout(vk::ImageLayout::TRANSFER_SRC_OPTIMAL)
                        .new_layout(vk::ImageLayout::GENERAL)
                        .image(uv_plane)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                    vk::ImageMemoryBarrier2::default()
                        .src_stage_mask(vk::PipelineStageFlags2::COPY)
                        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                        .dst_stage_mask(if same_family {
                            vk::PipelineStageFlags2::VIDEO_ENCODE_KHR
                        } else {
                            vk::PipelineStageFlags2::NONE
                        })
                        .dst_access_mask(if same_family {
                            vk::AccessFlags2::VIDEO_ENCODE_READ_KHR
                        } else {
                            vk::AccessFlags2::NONE
                        })
                        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                        .new_layout(vk::ImageLayout::VIDEO_ENCODE_SRC_KHR)
                        .src_queue_family_index(if same_family {
                            vk::QUEUE_FAMILY_IGNORED
                        } else {
                            self.gpu.0.queue_family
                        })
                        .dst_queue_family_index(if same_family {
                            vk::QUEUE_FAMILY_IGNORED
                        } else {
                            self.video_queue_family
                        })
                        .image(src_img.image)
                        .subresource_range(vk::ImageSubresourceRange {
                            aspect_mask: vk::ImageAspectFlags::COLOR,
                            base_mip_level: 0,
                            level_count: 1,
                            base_array_layer: 0,
                            layer_count: 1,
                        }),
                ];
                let post_dep = vk::DependencyInfo::default().image_memory_barriers(&post_barriers);
                (self.sync2_dev.fp().cmd_pipeline_barrier2_khr)(self.copy_cmd, &post_dep);
                src_img.layout = vk::ImageLayout::VIDEO_ENCODE_SRC_KHR;

                dev.end_command_buffer(self.copy_cmd)
                    .map_err(|e| format!("end copy cmd: {e:?}"))?;
                let cmd_bufs = [self.copy_cmd];
                let sig_sems = [self.copy_done_sem];
                let submit = vk::SubmitInfo::default()
                    .command_buffers(&cmd_bufs)
                    .signal_semaphores(&sig_sems);
                dev.queue_submit(self.gpu.0.queue, &[submit], vk::Fence::null())
                    .map_err(|e| format!("submit copy cmd: {e:?}"))?;
            }
        }

        // 2. Record and submit Vulkan Video encode command buffer on `video_queue`.
        let (bytes_offset, bytes_written) = {
            let _vid_lock = self
                .gpu
                .0
                .video_encode_queue_lock
                .lock()
                .map_err(|_| "video encode queue mutex poisoned".to_string())?;
            unsafe {
                dev.reset_fences(&[self.encode_fence])
                    .map_err(|e| format!("reset encode fence: {e:?}"))?;
                dev.reset_command_buffer(self.encode_cmd, vk::CommandBufferResetFlags::empty())
                    .map_err(|e| format!("reset encode cmd: {e:?}"))?;
                dev.begin_command_buffer(
                    self.encode_cmd,
                    &vk::CommandBufferBeginInfo::default()
                        .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT),
                )
                .map_err(|e| format!("begin encode cmd: {e:?}"))?;

                dev.cmd_reset_query_pool(self.encode_cmd, self.feedback_pool, 0, 1);

                // Acquire `src_img` on the video queue family (if distinct) and transition any
                // uninitialized DPB images to `VIDEO_ENCODE_DPB_KHR`.
                let mut pre_vid_barriers: Vec<vk::ImageMemoryBarrier2<'_>> = Vec::with_capacity(3);
                if !same_family {
                    pre_vid_barriers.push(
                        vk::ImageMemoryBarrier2::default()
                            .src_stage_mask(vk::PipelineStageFlags2::NONE)
                            .src_access_mask(vk::AccessFlags2::NONE)
                            .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_ENCODE_KHR)
                            .dst_access_mask(vk::AccessFlags2::VIDEO_ENCODE_READ_KHR)
                            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
                            .new_layout(vk::ImageLayout::VIDEO_ENCODE_SRC_KHR)
                            .src_queue_family_index(self.gpu.0.queue_family)
                            .dst_queue_family_index(self.video_queue_family)
                            .image(self.src_images[slot_idx].image)
                            .subresource_range(vk::ImageSubresourceRange {
                                aspect_mask: vk::ImageAspectFlags::COLOR,
                                base_mip_level: 0,
                                level_count: 1,
                                base_array_layer: 0,
                                layer_count: 1,
                            }),
                    );
                }
                for (i, dpb) in self.dpb_images.iter_mut().enumerate() {
                    if !self.dpb_initialized[i] {
                        pre_vid_barriers.push(
                            vk::ImageMemoryBarrier2::default()
                                .src_stage_mask(vk::PipelineStageFlags2::NONE)
                                .src_access_mask(vk::AccessFlags2::NONE)
                                .dst_stage_mask(vk::PipelineStageFlags2::VIDEO_ENCODE_KHR)
                                .dst_access_mask(
                                    vk::AccessFlags2::VIDEO_ENCODE_WRITE_KHR
                                        | vk::AccessFlags2::VIDEO_ENCODE_READ_KHR,
                                )
                                .old_layout(vk::ImageLayout::UNDEFINED)
                                .new_layout(vk::ImageLayout::VIDEO_ENCODE_DPB_KHR)
                                .image(dpb.image)
                                .subresource_range(vk::ImageSubresourceRange {
                                    aspect_mask: vk::ImageAspectFlags::COLOR,
                                    base_mip_level: 0,
                                    level_count: 1,
                                    base_array_layer: 0,
                                    layer_count: 1,
                                }),
                        );
                        dpb.layout = vk::ImageLayout::VIDEO_ENCODE_DPB_KHR;
                        self.dpb_initialized[i] = true;
                    }
                }
                if !pre_vid_barriers.is_empty() {
                    let dep =
                        vk::DependencyInfo::default().image_memory_barriers(&pre_vid_barriers);
                    (self.sync2_dev.fp().cmd_pipeline_barrier2_khr)(self.encode_cmd, &dep);
                }

                // Picture resources for source, reconstructed DPB, and optional reference DPB.
                let src_pic_res = vk::VideoPictureResourceInfoKHR::default()
                    .coded_offset(vk::Offset2D { x: 0, y: 0 })
                    .coded_extent(vk::Extent2D {
                        width: self.coded_width,
                        height: self.coded_height,
                    })
                    .base_array_layer(0)
                    .image_view_binding(self.src_images[slot_idx].view);

                let recon_pic_res = vk::VideoPictureResourceInfoKHR::default()
                    .coded_offset(vk::Offset2D { x: 0, y: 0 })
                    .coded_extent(vk::Extent2D {
                        width: self.coded_width,
                        height: self.coded_height,
                    })
                    .base_array_layer(0)
                    .image_view_binding(self.dpb_images[recon_slot].view);

                let ref_pic_res = ref_slot.map(|rs| {
                    vk::VideoPictureResourceInfoKHR::default()
                        .coded_offset(vk::Offset2D { x: 0, y: 0 })
                        .coded_extent(vk::Extent2D {
                            width: self.coded_width,
                            height: self.coded_height,
                        })
                        .base_array_layer(0)
                        .image_view_binding(self.dpb_images[rs].view)
                });

                // Build begin_slots (active references + recon slot with slot_index = -1).
                let mut begin_slots: Vec<vk::VideoReferenceSlotInfoKHR<'_>> = Vec::with_capacity(2);
                if let (Some(rs), Some(ref_res)) = (ref_slot, ref_pic_res.as_ref()) {
                    begin_slots.push(
                        vk::VideoReferenceSlotInfoKHR::default()
                            .slot_index(rs as i32)
                            .picture_resource(ref_res),
                    );
                }
                begin_slots.push(
                    vk::VideoReferenceSlotInfoKHR::default()
                        .slot_index(-1)
                        .picture_resource(&recon_pic_res),
                );

                let begin_max_bitrate =
                    if self.rc_mode == vk::VideoEncodeRateControlModeFlagsKHR::CBR {
                        u64::from(self.applied_bitrate_bps)
                    } else {
                        u64::from(self.applied_bitrate_bps).saturating_mul(12) / 10
                    };
                let begin_rc_layer = vk::VideoEncodeRateControlLayerInfoKHR::default()
                    .average_bitrate(u64::from(self.applied_bitrate_bps))
                    .max_bitrate(begin_max_bitrate)
                    .frame_rate_numerator(self.fps_num)
                    .frame_rate_denominator(1);
                let begin_rc_layers = [begin_rc_layer];
                let mut begin_rc_info = vk::VideoEncodeRateControlInfoKHR::default()
                    .rate_control_mode(self.rc_mode)
                    .layers(&begin_rc_layers)
                    .virtual_buffer_size_in_ms(500)
                    .initial_virtual_buffer_size_in_ms(250);

                let mut begin_coding = vk::VideoBeginCodingInfoKHR::default()
                    .video_session(self.video_session)
                    .video_session_parameters(self.session_params)
                    .reference_slots(&begin_slots);
                if !self.needs_session_reset {
                    begin_coding = begin_coding.push_next(&mut begin_rc_info);
                }
                (self.vq_dev.fp().cmd_begin_video_coding_khr)(self.encode_cmd, &begin_coding);

                // Control: reset session on first frame and/or push rate control update.
                if self.needs_session_reset || self.needs_rc_update {
                    let mut ctrl_flags = vk::VideoCodingControlFlagsKHR::empty();
                    if self.needs_session_reset {
                        ctrl_flags |= vk::VideoCodingControlFlagsKHR::RESET;
                    }
                    let ctrl_max_bitrate =
                        if self.rc_mode == vk::VideoEncodeRateControlModeFlagsKHR::CBR {
                            u64::from(self.bitrate_bps)
                        } else {
                            u64::from(self.bitrate_bps).saturating_mul(12) / 10
                        };
                    let ctrl_rc_layer = vk::VideoEncodeRateControlLayerInfoKHR::default()
                        .average_bitrate(u64::from(self.bitrate_bps))
                        .max_bitrate(ctrl_max_bitrate)
                        .frame_rate_numerator(self.fps_num)
                        .frame_rate_denominator(1);
                    let ctrl_rc_layers = [ctrl_rc_layer];
                    let mut ctrl_rc_info = vk::VideoEncodeRateControlInfoKHR::default()
                        .rate_control_mode(self.rc_mode)
                        .layers(&ctrl_rc_layers)
                        .virtual_buffer_size_in_ms(500)
                        .initial_virtual_buffer_size_in_ms(250);
                    if self.needs_rc_update {
                        ctrl_flags |= vk::VideoCodingControlFlagsKHR::ENCODE_RATE_CONTROL;
                    }
                    let mut ctrl = vk::VideoCodingControlInfoKHR::default().flags(ctrl_flags);
                    if self.needs_rc_update {
                        ctrl = ctrl.push_next(&mut ctrl_rc_info);
                    }
                    (self.vq_dev.fp().cmd_control_video_coding_khr)(self.encode_cmd, &ctrl);
                    self.needs_session_reset = false;
                    self.needs_rc_update = false;
                    self.applied_bitrate_bps = self.bitrate_bps;
                }

                // Encode one picture (codec-specific pNext chain) inside feedback query.
                dev.cmd_begin_query(
                    self.encode_cmd,
                    self.feedback_pool,
                    0,
                    vk::QueryControlFlags::empty(),
                );
                match self.codec {
                    VaapiCodec::H264 => self.record_encode_h264(
                        &src_pic_res,
                        &recon_pic_res,
                        recon_slot as i32,
                        ref_slot.map(|rs| rs as i32),
                        ref_pic_res.as_ref(),
                        is_idr,
                    ),
                    VaapiCodec::Hevc => self.record_encode_h265(
                        &src_pic_res,
                        &recon_pic_res,
                        recon_slot as i32,
                        ref_slot.map(|rs| rs as i32),
                        ref_pic_res.as_ref(),
                        is_idr,
                    ),
                    VaapiCodec::Av1 => {}
                }
                dev.cmd_end_query(self.encode_cmd, self.feedback_pool, 0);

                let end_coding = vk::VideoEndCodingInfoKHR::default();
                (self.vq_dev.fp().cmd_end_video_coding_khr)(self.encode_cmd, &end_coding);

                dev.end_command_buffer(self.encode_cmd)
                    .map_err(|e| format!("end encode cmd: {e:?}"))?;

                let wait_sems = [self.copy_done_sem];
                let wait_stages = [vk::PipelineStageFlags::ALL_COMMANDS];
                let cmd_bufs = [self.encode_cmd];
                let submit = vk::SubmitInfo::default()
                    .wait_semaphores(&wait_sems)
                    .wait_dst_stage_mask(&wait_stages)
                    .command_buffers(&cmd_bufs);
                dev.queue_submit(self.video_queue, &[submit], self.encode_fence)
                    .map_err(|e| format!("submit video encode cmd: {e:?}"))?;

                dev.wait_for_fences(&[self.encode_fence], true, 2_000_000_000)
                    .map_err(|e| format!("wait video encode fence: {e:?}"))?;

                // Read 1 feedback query: [offset: u32, bytes_written: u32, status: u32].
                #[repr(C)]
                #[derive(Clone, Copy, Default)]
                struct FeedbackResult {
                    offset: u32,
                    written: u32,
                    status: u32,
                }
                let mut query_results = [FeedbackResult::default(); 1];
                dev.get_query_pool_results(
                    self.feedback_pool,
                    0,
                    &mut query_results,
                    vk::QueryResultFlags::WAIT | vk::QueryResultFlags::WITH_STATUS_KHR,
                )
                .map_err(|e| format!("read video encode feedback query: {e:?}"))?;
                let offset = u64::from(query_results[0].offset);
                let written = u64::from(query_results[0].written);
                let status = query_results[0].status;
                if status == 0
                    || written == 0
                    || offset.saturating_add(written) > self.bitstream_size
                {
                    return Err(format!(
                        "Vulkan Video encode produced invalid bitstream (offset={offset}, written={written}, status={status})"
                    ));
                }
                (offset as usize, written as usize)
            }
        };

        // 3. Copy bitstream out of mapped HOST_VISIBLE buffer (prepend cached headers on IDR).
        let mut payload = Vec::with_capacity(
            (if is_idr { self.cached_headers.len() } else { 0 }) + bytes_written,
        );
        if is_idr && !self.cached_headers.is_empty() {
            payload.extend_from_slice(&self.cached_headers);
        }
        // SAFETY: `encode_fence` completed and `bytes_offset + bytes_written <= bitstream_size`.
        let slice = unsafe {
            std::slice::from_raw_parts(self.bitstream_ptr.add(bytes_offset), bytes_written)
        };
        payload.extend_from_slice(slice);

        // Advance GOP / DPB ping-pong state.
        self.active_ref_slot = Some(recon_slot);
        self.next_dpb_slot = next_dpb_ping_pong(recon_slot);
        self.frame_num = self.frame_num.wrapping_add(1) & 0xFF;
        self.poc = self.poc.wrapping_add(2);
        if is_idr {
            self.idr_pic_id = self.idr_pic_id.wrapping_add(1);
        }

        let dependency = if is_idr {
            AccessUnitDependency::Independent
        } else {
            AccessUnitDependency::Reference
        };
        Ok(EncodedAccessUnit {
            frame_id,
            source_time,
            dependency,
            bytes: payload,
        })
    }

    unsafe fn record_encode_h264(
        &self,
        src_pic_res: &vk::VideoPictureResourceInfoKHR<'_>,
        recon_pic_res: &vk::VideoPictureResourceInfoKHR<'_>,
        recon_slot_idx: i32,
        ref_slot_idx: Option<i32>,
        ref_pic_res: Option<&vk::VideoPictureResourceInfoKHR<'_>>,
        is_idr: bool,
    ) {
        let mut ref_lists = vk::native::StdVideoEncodeH264ReferenceListsInfo {
            flags: vk::native::StdVideoEncodeH264ReferenceListsInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            RefPicList0: [0xFF; 32],
            RefPicList1: [0xFF; 32],
            refList0ModOpCount: 0,
            refList1ModOpCount: 0,
            refPicMarkingOpCount: 0,
            reserved1: [0; 7],
            pRefList0ModOperations: ptr::null(),
            pRefList1ModOperations: ptr::null(),
            pRefPicMarkingOperations: ptr::null(),
        };
        if let Some(rs) = ref_slot_idx {
            ref_lists.RefPicList0[0] = rs as u8;
        }

        let mut pic_flags = vk::native::StdVideoEncodeH264PictureInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: Default::default(),
        };
        pic_flags.set_IdrPicFlag(u32::from(is_idr));
        pic_flags.set_is_reference(1);

        let std_pic = vk::native::StdVideoEncodeH264PictureInfo {
            flags: pic_flags,
            seq_parameter_set_id: 0,
            pic_parameter_set_id: 0,
            idr_pic_id: self.idr_pic_id,
            primary_pic_type: if is_idr {
                vk::native::StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR
            } else {
                vk::native::StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P
            },
            frame_num: self.frame_num,
            PicOrderCnt: self.poc,
            temporal_id: 0,
            reserved1: [0; 3],
            pRefLists: &ref_lists,
        };

        let std_slice = vk::native::StdVideoEncodeH264SliceHeader {
            flags: vk::native::StdVideoEncodeH264SliceHeaderFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            first_mb_in_slice: 0,
            slice_type: if is_idr {
                vk::native::StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_I
            } else {
                vk::native::StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_P
            },
            slice_alpha_c0_offset_div2: 0,
            slice_beta_offset_div2: 0,
            slice_qp_delta: 0,
            reserved1: 0,
            cabac_init_idc: vk::native::StdVideoH264CabacInitIdc_STD_VIDEO_H264_CABAC_INIT_IDC_0,
            disable_deblocking_filter_idc:
                vk::native::StdVideoH264DisableDeblockingFilterIdc_STD_VIDEO_H264_DISABLE_DEBLOCKING_FILTER_IDC_DISABLED,
            pWeightTable: ptr::null(),
        };

        let constant_qp = if self.rc_mode == vk::VideoEncodeRateControlModeFlagsKHR::DISABLED {
            26
        } else {
            0
        };
        let nalu_slice = vk::VideoEncodeH264NaluSliceInfoKHR::default()
            .constant_qp(constant_qp)
            .std_slice_header(&std_slice);
        let nalu_slices = [nalu_slice];
        let mut h264_pic = vk::VideoEncodeH264PictureInfoKHR::default()
            .nalu_slice_entries(&nalu_slices)
            .std_picture_info(&std_pic);

        let std_recon_dpb = vk::native::StdVideoEncodeH264ReferenceInfo {
            flags: vk::native::StdVideoEncodeH264ReferenceInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            primary_pic_type: std_pic.primary_pic_type,
            FrameNum: self.frame_num,
            PicOrderCnt: self.poc,
            long_term_pic_num: 0,
            long_term_frame_idx: 0,
            temporal_id: 0,
        };
        let mut recon_dpb_ext =
            vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&std_recon_dpb);
        let recon_slot = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(recon_slot_idx)
            .picture_resource(recon_pic_res)
            .push_next(&mut recon_dpb_ext);

        let prev_frame_num = self.frame_num.wrapping_sub(1) & 0xFF;
        let prev_poc = self.poc.wrapping_sub(2);
        let std_ref_dpb = vk::native::StdVideoEncodeH264ReferenceInfo {
            flags: vk::native::StdVideoEncodeH264ReferenceInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            primary_pic_type: if prev_frame_num == 0 {
                vk::native::StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR
            } else {
                vk::native::StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P
            },
            FrameNum: prev_frame_num,
            PicOrderCnt: prev_poc,
            long_term_pic_num: 0,
            long_term_frame_idx: 0,
            temporal_id: 0,
        };
        let mut ref_dpb_ext =
            vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&std_ref_dpb);
        let mut ref_slots = Vec::with_capacity(1);
        if let (Some(rs), Some(ref_res)) = (ref_slot_idx, ref_pic_res) {
            ref_slots.push(
                vk::VideoReferenceSlotInfoKHR::default()
                    .slot_index(rs)
                    .picture_resource(ref_res)
                    .push_next(&mut ref_dpb_ext),
            );
        }

        let mut encode_info = vk::VideoEncodeInfoKHR::default()
            .dst_buffer(self.bitstream_buf)
            .dst_buffer_offset(0)
            .dst_buffer_range(self.bitstream_size)
            .src_picture_resource(*src_pic_res)
            .setup_reference_slot(&recon_slot)
            .reference_slots(&ref_slots)
            .push_next(&mut h264_pic);
        if ref_slots.is_empty() {
            encode_info.reference_slot_count = 0;
            encode_info.p_reference_slots = ptr::null();
        }
        unsafe {
            (self.ve_dev.fp().cmd_encode_video_khr)(self.encode_cmd, &encode_info);
        }
    }

    unsafe fn record_encode_h265(
        &self,
        src_pic_res: &vk::VideoPictureResourceInfoKHR<'_>,
        recon_pic_res: &vk::VideoPictureResourceInfoKHR<'_>,
        recon_slot_idx: i32,
        ref_slot_idx: Option<i32>,
        ref_pic_res: Option<&vk::VideoPictureResourceInfoKHR<'_>>,
        is_idr: bool,
    ) {
        let mut ref_lists = vk::native::StdVideoEncodeH265ReferenceListsInfo {
            flags: vk::native::StdVideoEncodeH265ReferenceListsInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            num_ref_idx_l0_active_minus1: 0,
            num_ref_idx_l1_active_minus1: 0,
            RefPicList0: [0xFF; 15],
            RefPicList1: [0xFF; 15],
            list_entry_l0: [0; 15],
            list_entry_l1: [0; 15],
        };
        if let Some(rs) = ref_slot_idx {
            ref_lists.RefPicList0[0] = rs as u8;
        }

        let mut st_rps = vk::native::StdVideoH265ShortTermRefPicSet {
            flags: unsafe { std::mem::zeroed() },
            delta_idx_minus1: 0,
            use_delta_flag: 0,
            abs_delta_rps_minus1: 0,
            used_by_curr_pic_flag: 0,
            used_by_curr_pic_s0_flag: u16::from(!is_idr),
            used_by_curr_pic_s1_flag: 0,
            reserved1: 0,
            reserved2: 0,
            reserved3: 0,
            num_negative_pics: u8::from(!is_idr),
            num_positive_pics: 0,
            delta_poc_s0_minus1: [0; 16],
            delta_poc_s1_minus1: [0; 16],
        };
        if !is_idr {
            // POC steps by 2 per frame -> delta_poc = 2 -> minus1 = 1
            st_rps.delta_poc_s0_minus1[0] = 1;
        }

        let mut pic_flags = vk::native::StdVideoEncodeH265PictureInfoFlags {
            _bitfield_align_1: [],
            _bitfield_1: Default::default(),
        };
        pic_flags.set_is_reference(1);
        pic_flags.set_IrapPicFlag(u32::from(is_idr));

        let std_pic = vk::native::StdVideoEncodeH265PictureInfo {
            flags: pic_flags,
            pic_type: if is_idr {
                vk::native::StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_IDR
            } else {
                vk::native::StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_P
            },
            sps_video_parameter_set_id: 0,
            pps_seq_parameter_set_id: 0,
            pps_pic_parameter_set_id: 0,
            short_term_ref_pic_set_idx: 0,
            PicOrderCntVal: self.poc,
            TemporalId: 0,
            reserved1: [0; 7],
            pRefLists: &ref_lists,
            pShortTermRefPicSet: &st_rps,
            pLongTermRefPics: ptr::null(),
        };

        let mut slice_flags = vk::native::StdVideoEncodeH265SliceSegmentHeaderFlags {
            _bitfield_align_1: [],
            _bitfield_1: Default::default(),
        };
        slice_flags.set_first_slice_segment_in_pic_flag(1);
        slice_flags.set_slice_sao_luma_flag(1);
        slice_flags.set_slice_sao_chroma_flag(1);

        let std_slice = vk::native::StdVideoEncodeH265SliceSegmentHeader {
            flags: slice_flags,
            slice_type: if is_idr {
                vk::native::StdVideoH265SliceType_STD_VIDEO_H265_SLICE_TYPE_I
            } else {
                vk::native::StdVideoH265SliceType_STD_VIDEO_H265_SLICE_TYPE_P
            },
            slice_segment_address: 0,
            collocated_ref_idx: 0,
            MaxNumMergeCand: 5,
            slice_cb_qp_offset: 0,
            slice_cr_qp_offset: 0,
            slice_beta_offset_div2: 0,
            slice_tc_offset_div2: 0,
            slice_act_y_qp_offset: 0,
            slice_act_cb_qp_offset: 0,
            slice_act_cr_qp_offset: 0,
            slice_qp_delta: 0,
            reserved1: 0,
            pWeightTable: ptr::null(),
        };

        let constant_qp = if self.rc_mode == vk::VideoEncodeRateControlModeFlagsKHR::DISABLED {
            26
        } else {
            0
        };
        let nalu_slice = vk::VideoEncodeH265NaluSliceSegmentInfoKHR::default()
            .constant_qp(constant_qp)
            .std_slice_segment_header(&std_slice);
        let nalu_slices = [nalu_slice];
        let mut h265_pic = vk::VideoEncodeH265PictureInfoKHR::default()
            .nalu_slice_segment_entries(&nalu_slices)
            .std_picture_info(&std_pic);

        let std_recon_dpb = vk::native::StdVideoEncodeH265ReferenceInfo {
            flags: vk::native::StdVideoEncodeH265ReferenceInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            pic_type: std_pic.pic_type,
            PicOrderCntVal: self.poc,
            TemporalId: 0,
        };
        let mut recon_dpb_ext =
            vk::VideoEncodeH265DpbSlotInfoKHR::default().std_reference_info(&std_recon_dpb);
        let recon_slot = vk::VideoReferenceSlotInfoKHR::default()
            .slot_index(recon_slot_idx)
            .picture_resource(recon_pic_res)
            .push_next(&mut recon_dpb_ext);

        let prev_poc = self.poc.wrapping_sub(2);
        let std_ref_dpb = vk::native::StdVideoEncodeH265ReferenceInfo {
            flags: vk::native::StdVideoEncodeH265ReferenceInfoFlags {
                _bitfield_align_1: [],
                _bitfield_1: Default::default(),
            },
            pic_type: if prev_poc == 0 {
                vk::native::StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_IDR
            } else {
                vk::native::StdVideoH265PictureType_STD_VIDEO_H265_PICTURE_TYPE_P
            },
            PicOrderCntVal: prev_poc,
            TemporalId: 0,
        };
        let mut ref_dpb_ext =
            vk::VideoEncodeH265DpbSlotInfoKHR::default().std_reference_info(&std_ref_dpb);
        let mut ref_slots = Vec::with_capacity(1);
        if let (Some(rs), Some(ref_res)) = (ref_slot_idx, ref_pic_res) {
            ref_slots.push(
                vk::VideoReferenceSlotInfoKHR::default()
                    .slot_index(rs)
                    .picture_resource(ref_res)
                    .push_next(&mut ref_dpb_ext),
            );
        }

        let mut encode_info = vk::VideoEncodeInfoKHR::default()
            .dst_buffer(self.bitstream_buf)
            .dst_buffer_offset(0)
            .dst_buffer_range(self.bitstream_size)
            .src_picture_resource(*src_pic_res)
            .setup_reference_slot(&recon_slot)
            .reference_slots(&ref_slots)
            .push_next(&mut h265_pic);
        if ref_slots.is_empty() {
            encode_info.reference_slot_count = 0;
            encode_info.p_reference_slots = ptr::null();
        }
        unsafe {
            (self.ve_dev.fp().cmd_encode_video_khr)(self.encode_cmd, &encode_info);
        }
    }
}

impl Drop for VkVideoEncoder {
    fn drop(&mut self) {
        let dev = &self.gpu.0.device;
        // SAFETY: teardown waits device idle before freeing owned Vulkan Video resources.
        unsafe {
            let _ = dev.device_wait_idle();
            dev.destroy_fence(self.encode_fence, None);
            dev.destroy_command_pool(self.encode_cmd_pool, None);
            dev.destroy_semaphore(self.copy_done_sem, None);
            dev.destroy_command_pool(self.copy_cmd_pool, None);
            dev.destroy_query_pool(self.feedback_pool, None);
            dev.unmap_memory(self.bitstream_mem);
            dev.destroy_buffer(self.bitstream_buf, None);
            dev.free_memory(self.bitstream_mem, None);
            for img in self.src_images.drain(..) {
                dev.destroy_image_view(img.view, None);
                dev.destroy_image(img.image, None);
                dev.free_memory(img.memory, None);
            }
            for img in self.dpb_images.drain(..) {
                dev.destroy_image_view(img.view, None);
                dev.destroy_image(img.image, None);
                dev.free_memory(img.memory, None);
            }
            (self.vq_dev.fp().destroy_video_session_parameters_khr)(
                dev.handle(),
                self.session_params,
                ptr::null(),
            );
            (self.vq_dev.fp().destroy_video_session_khr)(
                dev.handle(),
                self.video_session,
                ptr::null(),
            );
            for mem in self.session_memories.drain(..) {
                dev.free_memory(mem, None);
            }
        }
    }
}

fn destroy_video_images(dev: &ash::Device, images: Vec<VkVideoImage>) {
    for img in images {
        // SAFETY: images were created on `dev` and are not in use.
        unsafe {
            dev.destroy_image_view(img.view, None);
            dev.destroy_image(img.image, None);
            dev.free_memory(img.memory, None);
        }
    }
}

fn create_nv12_video_image(
    gpu: &GpuDevice,
    width: u32,
    height: u32,
    usage: vk::ImageUsageFlags,
    profile_list: &vk::VideoProfileListInfoKHR<'_>,
) -> Result<VkVideoImage, String> {
    let dev = &gpu.0.device;
    let mut profile_copy = *profile_list;
    let img_info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::OPTIMAL)
        .usage(usage)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut profile_copy);
    // SAFETY: `img_info` and `profile_copy` are valid for this call.
    let image = unsafe { dev.create_image(&img_info, None) }
        .map_err(|e| format!("create NV12 video image: {e:?}"))?;
    let req = unsafe { dev.get_image_memory_requirements(image) };
    let Some(mem_type) = find_memory_type(
        &gpu.0.memory,
        req.memory_type_bits,
        vk::MemoryPropertyFlags::DEVICE_LOCAL,
    )
    .or_else(|| {
        find_memory_type(
            &gpu.0.memory,
            req.memory_type_bits,
            vk::MemoryPropertyFlags::empty(),
        )
    }) else {
        unsafe { dev.destroy_image(image, None) };
        return Err("no compatible memory type for NV12 video image".into());
    };
    let memory = unsafe {
        dev.allocate_memory(
            &vk::MemoryAllocateInfo::default()
                .allocation_size(req.size)
                .memory_type_index(mem_type),
            None,
        )
    }
    .map_err(|e| {
        unsafe { dev.destroy_image(image, None) };
        format!("allocate NV12 video image memory: {e:?}")
    })?;
    if let Err(e) = unsafe { dev.bind_image_memory(image, memory, 0) } {
        unsafe {
            dev.destroy_image(image, None);
            dev.free_memory(memory, None);
        }
        return Err(format!("bind NV12 video image memory: {e:?}"));
    }
    let view_info = vk::ImageViewCreateInfo::default()
        .image(image)
        .view_type(vk::ImageViewType::TYPE_2D)
        .format(vk::Format::G8_B8R8_2PLANE_420_UNORM)
        .subresource_range(vk::ImageSubresourceRange {
            aspect_mask: vk::ImageAspectFlags::COLOR,
            base_mip_level: 0,
            level_count: 1,
            base_array_layer: 0,
            layer_count: 1,
        });
    let view = unsafe { dev.create_image_view(&view_info, None) }.map_err(|e| {
        unsafe {
            dev.destroy_image(image, None);
            dev.free_memory(memory, None);
        }
        format!("create NV12 video image view: {e:?}")
    })?;
    Ok(VkVideoImage {
        image,
        memory,
        view,
        layout: vk::ImageLayout::UNDEFINED,
    })
}

#[allow(clippy::too_many_arguments)]
fn create_session_params_and_headers(
    dev: &ash::Device,
    vq_dev: &ash::khr::video_queue::Device,
    ve_dev: &ash::khr::video_encode_queue::Device,
    video_session: vk::VideoSessionKHR,
    codec: VaapiCodec,
    width: u32,
    height: u32,
    coded_width: u32,
    coded_height: u32,
    fps_num: u32,
) -> Result<(vk::VideoSessionParametersKHR, Vec<u8>), String> {
    let mut session_params = vk::VideoSessionParametersKHR::null();
    let headers = match codec {
        VaapiCodec::H264 => {
            let (vui, mut sps, pps) =
                build_h264_sps_pps(width, height, coded_width, coded_height, fps_num);
            sps.pSequenceParameterSetVui = &vui;
            let sps_arr = [sps];
            let pps_arr = [pps];
            let h264_add = vk::VideoEncodeH264SessionParametersAddInfoKHR::default()
                .std_sp_ss(&sps_arr)
                .std_pp_ss(&pps_arr);
            let mut h264_params = vk::VideoEncodeH264SessionParametersCreateInfoKHR::default()
                .max_std_sps_count(1)
                .max_std_pps_count(1)
                .parameters_add_info(&h264_add);
            let create_info = vk::VideoSessionParametersCreateInfoKHR::default()
                .video_session(video_session)
                .push_next(&mut h264_params);
            // SAFETY: all referenced SPS/PPS/VUI live on the stack during this call.
            let res = unsafe {
                (vq_dev.fp().create_video_session_parameters_khr)(
                    dev.handle(),
                    &create_info,
                    ptr::null(),
                    &mut session_params,
                )
            };
            if res != vk::Result::SUCCESS {
                return Err(format!(
                    "vkCreateVideoSessionParametersKHR(H264) failed: {res:?}"
                ));
            }

            let mut get_h264 = vk::VideoEncodeH264SessionParametersGetInfoKHR::default()
                .write_std_sps(true)
                .write_std_pps(true)
                .std_sps_id(0)
                .std_pps_id(0);
            let get_info = vk::VideoEncodeSessionParametersGetInfoKHR::default()
                .video_session_parameters(session_params)
                .push_next(&mut get_h264);
            let mut fb_h264 = vk::VideoEncodeH264SessionParametersFeedbackInfoKHR::default();
            let mut fb =
                vk::VideoEncodeSessionParametersFeedbackInfoKHR::default().push_next(&mut fb_h264);
            let mut data_size = 0_usize;
            let r1 = unsafe {
                (ve_dev.fp().get_encoded_video_session_parameters_khr)(
                    dev.handle(),
                    &get_info,
                    &mut fb,
                    &mut data_size,
                    ptr::null_mut(),
                )
            };
            let mut buf = vec![0_u8; data_size];
            if r1 == vk::Result::SUCCESS && data_size > 0 {
                let _ = unsafe {
                    (ve_dev.fp().get_encoded_video_session_parameters_khr)(
                        dev.handle(),
                        &get_info,
                        &mut fb,
                        &mut data_size,
                        buf.as_mut_ptr().cast(),
                    )
                };
                buf.truncate(data_size);
            }
            buf
        }
        VaapiCodec::Hevc => {
            let mut bundle =
                build_h265_param_sets(width, height, coded_width, coded_height, fps_num);
            bundle.vps.pDecPicBufMgr = &bundle.dec_pic_buf_mgr;
            bundle.vps.pProfileTierLevel = &bundle.ptl;
            bundle.sps.pProfileTierLevel = &bundle.ptl;
            bundle.sps.pDecPicBufMgr = &bundle.dec_pic_buf_mgr;
            bundle.sps.pSequenceParameterSetVui = &bundle.vui;
            let vps_arr = [bundle.vps];
            let sps_arr = [bundle.sps];
            let pps_arr = [bundle.pps];
            let h265_add = vk::VideoEncodeH265SessionParametersAddInfoKHR::default()
                .std_vp_ss(&vps_arr)
                .std_sp_ss(&sps_arr)
                .std_pp_ss(&pps_arr);
            let mut h265_params = vk::VideoEncodeH265SessionParametersCreateInfoKHR::default()
                .max_std_vps_count(1)
                .max_std_sps_count(1)
                .max_std_pps_count(1)
                .parameters_add_info(&h265_add);
            let create_info = vk::VideoSessionParametersCreateInfoKHR::default()
                .video_session(video_session)
                .push_next(&mut h265_params);
            // SAFETY: all referenced VPS/SPS/PPS/PTL/VUI live on stack during this call.
            let res = unsafe {
                (vq_dev.fp().create_video_session_parameters_khr)(
                    dev.handle(),
                    &create_info,
                    ptr::null(),
                    &mut session_params,
                )
            };
            if res != vk::Result::SUCCESS {
                return Err(format!(
                    "vkCreateVideoSessionParametersKHR(HEVC) failed: {res:?}"
                ));
            }

            let mut get_h265 = vk::VideoEncodeH265SessionParametersGetInfoKHR::default()
                .write_std_vps(true)
                .write_std_sps(true)
                .write_std_pps(true)
                .std_vps_id(0)
                .std_sps_id(0)
                .std_pps_id(0);
            let get_info = vk::VideoEncodeSessionParametersGetInfoKHR::default()
                .video_session_parameters(session_params)
                .push_next(&mut get_h265);
            let mut fb_h265 = vk::VideoEncodeH265SessionParametersFeedbackInfoKHR::default();
            let mut fb =
                vk::VideoEncodeSessionParametersFeedbackInfoKHR::default().push_next(&mut fb_h265);
            let mut data_size = 0_usize;
            let r1 = unsafe {
                (ve_dev.fp().get_encoded_video_session_parameters_khr)(
                    dev.handle(),
                    &get_info,
                    &mut fb,
                    &mut data_size,
                    ptr::null_mut(),
                )
            };
            let mut buf = vec![0_u8; data_size];
            if r1 == vk::Result::SUCCESS && data_size > 0 {
                let _ = unsafe {
                    (ve_dev.fp().get_encoded_video_session_parameters_khr)(
                        dev.handle(),
                        &get_info,
                        &mut fb,
                        &mut data_size,
                        buf.as_mut_ptr().cast(),
                    )
                };
                buf.truncate(data_size);
            }
            buf
        }
        VaapiCodec::Av1 => return Err("Vulkan Video AV1 not enabled in Phase 1".into()),
    };

    Ok((session_params, headers))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn align_up_and_dpb_ping_pong_behave_deterministically() {
        assert_eq!(align_up(1920, 16), 1920);
        assert_eq!(align_up(1080, 16), 1088);
        assert_eq!(align_up(1584, 16), 1584);
        assert_eq!(next_dpb_ping_pong(0), 1);
        assert_eq!(next_dpb_ping_pong(1), 0);
    }

    #[test]
    fn h264_sps_pps_builder_sets_bt709_vui_and_cropping() {
        let (vui, sps, pps) = build_h264_sps_pps(1920, 1080, 1920, 1088, 90);
        assert_eq!(vui.colour_primaries, 1);
        assert_eq!(vui.transfer_characteristics, 1);
        assert_eq!(vui.matrix_coefficients, 1);
        assert_eq!(vui.time_scale, 180);
        assert_eq!(sps.max_num_ref_frames, 1);
        assert_eq!(sps.pic_width_in_mbs_minus1, 119);
        assert_eq!(sps.pic_height_in_map_units_minus1, 67);
        assert_eq!(sps.frame_crop_bottom_offset, 4);
        assert_eq!(pps.flags.entropy_coding_mode_flag(), 1);
    }

    #[test]
    fn h265_param_sets_builder_sets_bt709_vui_and_conformance_window() {
        let bundle = build_h265_param_sets(1920, 1080, 1920, 1088, 90);
        assert_eq!(bundle.vui.colour_primaries, 1);
        assert_eq!(bundle.vui.transfer_characteristics, 1);
        assert_eq!(bundle.vui.matrix_coeffs, 1);
        assert_eq!(bundle.sps.pic_width_in_luma_samples, 1920);
        assert_eq!(bundle.sps.pic_height_in_luma_samples, 1088);
        assert_eq!(bundle.sps.conf_win_bottom_offset, 4);
        assert_eq!(bundle.sps.flags.conformance_window_flag(), 1);
    }

    #[test]
    fn vk_video_hardware_smoke_when_driver_exposes_encode_queue() {
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !gpu.has_vk_video_encode() {
            return;
        }
        for codec in [VaapiCodec::H264, VaapiCodec::Hevc] {
            if !supports_vk_video_codec_with_format(&gpu, codec, PixelFormat::Nv12) {
                continue;
            }
            let mut session = crate::ZeroCopyVideoSession::open_vkvideo_with_format(
                &gpu,
                codec,
                PixelFormat::Nv12,
                640,
                360,
                90,
                12_000_000,
            )
            .unwrap_or_else(|e| panic!("open_vkvideo_with_format({codec:?}) failed: {e}"));
            assert_eq!(session.backend_kind(), crate::EncodeBackendKind::VkVideo);

            let params = crate::CompositorRenderParams {
                has_scene_eyes: false,
                ..crate::CompositorRenderParams::default()
            };
            let t0 = TimestampNs::new(ClockDomain::Pc, 1_000_000_000);
            let au0 = session
                .compose_and_encode_composited_gop(
                    None,
                    None,
                    None,
                    None,
                    FrameId::new(1),
                    t0,
                    &params,
                    false,
                    true,
                )
                .unwrap_or_else(|e| panic!("vkvideo IDR ({codec:?}) failed: {e}"));
            assert_eq!(au0.0.dependency, AccessUnitDependency::Independent);
            assert!(
                au0.0.bytes.len() > 16,
                "expected non-empty Annex-B IDR payload for {codec:?}"
            );
            assert!(
                au0.0.bytes.starts_with(&[0, 0, 0, 1]) || au0.0.bytes.starts_with(&[0, 0, 1]),
                "expected Annex-B start code for {codec:?}"
            );

            let t1 = TimestampNs::new(ClockDomain::Pc, 1_011_111_111);
            let au1 = session
                .compose_and_encode_composited_gop(
                    None,
                    None,
                    None,
                    None,
                    FrameId::new(2),
                    t1,
                    &params,
                    true,
                    false,
                )
                .unwrap_or_else(|e| panic!("vkvideo P-frame ({codec:?}) failed: {e}"));
            assert_eq!(au1.0.dependency, AccessUnitDependency::Reference);
            assert!(
                !au1.0.bytes.is_empty(),
                "expected non-empty P-frame payload for {codec:?}"
            );

            session
                .set_bitrate_bps(20_000_000)
                .unwrap_or_else(|e| panic!("vkvideo set_bitrate_bps({codec:?}) failed: {e}"));
            let t2 = TimestampNs::new(ClockDomain::Pc, 1_022_222_222);
            let au2 = session
                .compose_and_encode_composited_gop(
                    None,
                    None,
                    None,
                    None,
                    FrameId::new(3),
                    t2,
                    &params,
                    true,
                    false,
                )
                .unwrap_or_else(|e| panic!("vkvideo post-bitrate P-frame ({codec:?}) failed: {e}"));
            assert!(!au2.0.bytes.is_empty());
        }
    }
}
