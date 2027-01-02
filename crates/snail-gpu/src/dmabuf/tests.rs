use super::*;
use crate::encoder::{
    verify_avc_bt709_vui, verify_finite_avc_decode, EncoderFrame, EncoderReport, HardwareAvcBackend,
};
use crate::staging::rgba_stereo_to_nv12;
use snail_core::unwarp_axis;
use std::path::PathBuf;
use std::time::Duration;

fn solid_rgba(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        out.extend_from_slice(&rgba);
    }
    out
}

#[test]
fn zero_copy_vulkan_compute_and_vaapi_encode_resize_live() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 90, 4_000_000).unwrap();

    let left_rgba = solid_rgba(640, 360, [220, 40, 20, 255]);
    let right_rgba = solid_rgba(640, 360, [20, 120, 220, 255]);
    let left_tex = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &left_rgba).unwrap();
    let right_tex = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &right_rgba).unwrap();
    let (reg_l, fd_l) = left_tex.export_dmabuf(1).unwrap();
    let (reg_r, fd_r) = right_tex.export_dmabuf(2).unwrap();
    session.register_image(&reg_l, fd_l).unwrap();
    session.register_image(&reg_r, fd_r).unwrap();

    let sub_l = SubmitEyeMsg {
        frame_id: 1,
        eye: 0,
        image_id: 1,
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        pose_sequence: 10,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let sub_r = SubmitEyeMsg {
        frame_id: 1,
        eye: 1,
        image_id: 2,
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        pose_sequence: 10,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
    let au1 = session
        .compose_and_encode(&sub_l, &sub_r, None, None, FrameId::new(1), ts)
        .unwrap();
    assert_eq!(
        snail_codec::parse_annex_b_access_units::<1>(&au1.bytes)
            .unwrap()
            .len(),
        1
    );
    verify_avc_bt709_vui(&au1, Duration::from_secs(5)).unwrap();

    // Reference BT.709 NV12 check at 640x360 SBS (each eye 320x360)
    let ref_left = solid_rgba(320, 360, [220, 40, 20, 255]);
    let ref_right = solid_rgba(320, 360, [20, 120, 220, 255]);
    let ref_nv12 = rgba_stereo_to_nv12(&ref_left, &ref_right, 320, 360).unwrap();
    let max_err = verify_finite_avc_decode(
        &EncoderReport {
            backend: HardwareAvcBackend::Vaapi {
                render_node: PathBuf::from(render_node),
            },
            access_units: vec![au1],
            input_bytes: ref_nv12.len(),
            encoded_bytes: 0,
            finite_batch_time: Duration::ZERO,
        },
        640,
        360,
        &[EncoderFrame {
            frame_id: FrameId::new(1),
            source_time: ts,
            nv12: ref_nv12,
        }],
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(
        max_err <= 8,
        "BT.709 NV12 roundtrip max_err={max_err} too high"
    );

    // Hot resolution switch WITHOUT dropping game eye registrations (`640x360` -> `1280x720` -> `960x540`)!
    for (idx, (w, h)) in [(1280_u32, 720_u32), (960, 540)].into_iter().enumerate() {
        session.reconfigure(w, h, 90, 8_000_000).unwrap();
        assert_eq!(session.registered_images(), 2);
        let fid = FrameId::new((idx + 2) as u64);
        let au = session
            .compose_and_encode(&sub_l, &sub_r, None, None, fid, ts)
            .unwrap();
        assert_eq!(
            snail_codec::parse_annex_b_access_units::<1>(&au.bytes)
                .unwrap()
                .len(),
            1
        );
        verify_avc_bt709_vui(&au, Duration::from_secs(5)).unwrap();

        let ew = w / 2;
        let ref_l2 = solid_rgba(ew, h, [220, 40, 20, 255]);
        let ref_r2 = solid_rgba(ew, h, [20, 120, 220, 255]);
        let ref_nv12_2 = rgba_stereo_to_nv12(&ref_l2, &ref_r2, ew, h).unwrap();
        let err2 = verify_finite_avc_decode(
            &EncoderReport {
                backend: HardwareAvcBackend::Vaapi {
                    render_node: PathBuf::from(render_node),
                },
                access_units: vec![au],
                input_bytes: ref_nv12_2.len(),
                encoded_bytes: 0,
                finite_batch_time: Duration::ZERO,
            },
            w,
            h,
            &[EncoderFrame {
                frame_id: fid,
                source_time: ts,
                nv12: ref_nv12_2,
            }],
            Duration::from_secs(5),
        )
        .unwrap();
        assert!(err2 <= 8, "resized {w}x{h} max_err={err2} too high");
    }

    // Auto-DRS Level 2 upscale + Lanczos2+CAS inside fixed VA-API encoder canvas:
    // lower-res game eyes (448x252 -> 640x540 SBS, i.e. ~480x540 eye) should upscale+sharpen cleanly!
    let scaled_l_rgba = solid_rgba(448, 252, [180, 70, 50, 255]);
    let scaled_r_rgba = solid_rgba(448, 252, [40, 140, 200, 255]);
    let scaled_l = ExportedDmaBufRgba::create_and_upload(&gpu, 448, 252, &scaled_l_rgba).unwrap();
    let scaled_r = ExportedDmaBufRgba::create_and_upload(&gpu, 448, 252, &scaled_r_rgba).unwrap();
    let (reg_sl, fd_sl) = scaled_l.export_dmabuf(10).unwrap();
    let (reg_sr, fd_sr) = scaled_r.export_dmabuf(11).unwrap();
    session.register_image(&reg_sl, fd_sl).unwrap();
    session.register_image(&reg_sr, fd_sr).unwrap();
    session.set_sampling(
        SamplingFilter::Lanczos2Cas,
        ResampleQuality::Lanczos2Cas,
        450,
    );

    let sub_sl = SubmitEyeMsg {
        image_id: 10,
        ..sub_l
    };
    let sub_sr = SubmitEyeMsg {
        image_id: 11,
        ..sub_r
    };
    let au_scaled = session
        .compose_and_encode(&sub_sl, &sub_sr, None, None, FrameId::new(10), ts)
        .unwrap();
    verify_avc_bt709_vui(&au_scaled, Duration::from_secs(5)).unwrap();
    let stats = session.sampling_stats();
    assert_eq!(stats.frames_processed, 4);
    // Frame 1 is 1:1/downscaled (640x360 -> 320x360) and frame 3 is mixed-axis
    // (640x360 -> 480x540), so only frames 2 and 4 count as pure upscales.
    assert_eq!(stats.upscaled_frames, 2);
    assert_eq!(stats.cas_applied_frames, 2);
    assert_eq!(stats.last_src_width, 448);
    assert_eq!(stats.last_dst_width, 480);
    assert_eq!(stats.last_sharpness_mille, 450);
}

/// Intel DG2 scanout modifier (`I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC`).
const DG2_RC_CCS_CC: u64 = 0x0100_0000_0000_000c;

/// A `B8G8R8A8` (DRM `XRGB8888`) buffer like a compositor's scanout
/// buffer: optimal tiling with `modifier`, fast-cleared to `clear` and
/// with `block` copied over its left half, released to the external
/// queue in `GENERAL`. `None` when the driver cannot make one.
fn scanout_like_buffer(
    gpu: &GpuDevice,
    width: u32,
    height: u32,
    modifier: u64,
    clear: [u8; 4],
    block: [u8; 4],
) -> Option<(vk::Image, vk::DeviceMemory, RegisterImageMsg, OwnedFd)> {
    let planes = gpu.sampled_modifier_planes(vk::Format::B8G8R8A8_UNORM, modifier)?;
    let dev = &gpu.0.device;
    let modifiers = [modifier];
    let mut list =
        vk::ImageDrmFormatModifierListCreateInfoEXT::default().drm_format_modifiers(&modifiers);
    let mut external = vk::ExternalMemoryImageCreateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let info = vk::ImageCreateInfo::default()
        .image_type(vk::ImageType::TYPE_2D)
        .format(vk::Format::B8G8R8A8_UNORM)
        .extent(vk::Extent3D {
            width,
            height,
            depth: 1,
        })
        .mip_levels(1)
        .array_layers(1)
        .samples(vk::SampleCountFlags::TYPE_1)
        .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
        .usage(vk::ImageUsageFlags::TRANSFER_DST | vk::ImageUsageFlags::SAMPLED)
        .sharing_mode(vk::SharingMode::EXCLUSIVE)
        .initial_layout(vk::ImageLayout::UNDEFINED)
        .push_next(&mut external)
        .push_next(&mut list);
    // SAFETY: every struct in the chain lives across the call.
    let image = unsafe { dev.create_image(&info, None) }.ok()?;
    // SAFETY: the image belongs to `dev`.
    let req = unsafe { dev.get_image_memory_requirements(image) };
    let memory_type = gpu
        .memory_type(req.memory_type_bits, vk::MemoryPropertyFlags::DEVICE_LOCAL)
        .ok()?;
    let mut export = vk::ExportMemoryAllocateInfo::default()
        .handle_types(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
    let alloc = vk::MemoryAllocateInfo::default()
        .allocation_size(req.size)
        .memory_type_index(memory_type)
        .push_next(&mut export)
        .push_next(&mut dedicated);
    // SAFETY: test-only resources, destroyed by the caller after the GPU idles.
    let memory = unsafe { dev.allocate_memory(&alloc, None) }.ok()?;
    unsafe { dev.bind_image_memory(image, memory, 0) }.ok()?;

    let mut offsets = [0_u32; 4];
    let mut strides = [0_u32; 4];
    let plane_aspects = [
        vk::ImageAspectFlags::MEMORY_PLANE_0_EXT,
        vk::ImageAspectFlags::MEMORY_PLANE_1_EXT,
        vk::ImageAspectFlags::MEMORY_PLANE_2_EXT,
        vk::ImageAspectFlags::MEMORY_PLANE_3_EXT,
    ];
    for plane in 0..planes as usize {
        // SAFETY: the image uses a modifier with `planes` memory planes.
        let layout = unsafe {
            dev.get_image_subresource_layout(
                image,
                vk::ImageSubresource {
                    aspect_mask: plane_aspects[plane],
                    mip_level: 0,
                    array_layer: 0,
                },
            )
        };
        offsets[plane] = layout.offset as u32;
        strides[plane] = layout.row_pitch as u32;
    }

    // Fast clear (exercises the clear-color plane), then real pixels.
    let block_w = width / 2;
    // Memory order of B8G8R8A8 (DRM XRGB8888 little-endian).
    let bgra = [block[2], block[1], block[0], block[3]];
    let block_bytes: Vec<u8> = (0..block_w * height).flat_map(|_| bgra).collect();
    let buffer_info = vk::BufferCreateInfo::default()
        .size(block_bytes.len() as u64)
        .usage(vk::BufferUsageFlags::TRANSFER_SRC);
    // SAFETY: test-only staging buffer in host-visible memory, freed below.
    let (buffer, buffer_memory) = unsafe {
        let buffer = dev.create_buffer(&buffer_info, None).ok()?;
        let req = dev.get_buffer_memory_requirements(buffer);
        let host = gpu
            .memory_type(
                req.memory_type_bits,
                vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT,
            )
            .ok()?;
        let memory = dev
            .allocate_memory(
                &vk::MemoryAllocateInfo::default()
                    .allocation_size(req.size)
                    .memory_type_index(host),
                None,
            )
            .ok()?;
        dev.bind_buffer_memory(buffer, memory, 0).ok()?;
        let mapped = dev
            .map_memory(memory, 0, req.size, vk::MemoryMapFlags::empty())
            .ok()?;
        std::ptr::copy_nonoverlapping(block_bytes.as_ptr(), mapped.cast::<u8>(), block_bytes.len());
        dev.unmap_memory(memory);
        (buffer, memory)
    };
    let range = vk::ImageSubresourceRange::default()
        .aspect_mask(vk::ImageAspectFlags::COLOR)
        .level_count(1)
        .layer_count(1);
    let unorm = |c: [u8; 4]| c.map(|v| f32::from(v) / 255.0);
    // SAFETY: one-shot command buffer waited on before returning.
    unsafe {
        let pool = dev
            .create_command_pool(
                &vk::CommandPoolCreateInfo::default().queue_family_index(gpu.0.queue_family),
                None,
            )
            .ok()?;
        let cmd = dev
            .allocate_command_buffers(
                &vk::CommandBufferAllocateInfo::default()
                    .command_pool(pool)
                    .command_buffer_count(1),
            )
            .ok()?[0];
        dev.begin_command_buffer(cmd, &vk::CommandBufferBeginInfo::default())
            .ok()?;
        let to_dst = vk::ImageMemoryBarrier::default()
            .image(image)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
            .subresource_range(range);
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::TOP_OF_PIPE,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[to_dst],
        );
        dev.cmd_clear_color_image(
            cmd,
            image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &vk::ClearColorValue {
                float32: unorm(clear),
            },
            &[range],
        );
        let between = vk::MemoryBarrier::default()
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .dst_access_mask(vk::AccessFlags::TRANSFER_WRITE);
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::TRANSFER,
            vk::DependencyFlags::empty(),
            &[between],
            &[],
            &[],
        );
        dev.cmd_copy_buffer_to_image(
            cmd,
            buffer,
            image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            &[vk::BufferImageCopy::default()
                .image_subresource(vk::ImageSubresourceLayers {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    mip_level: 0,
                    base_array_layer: 0,
                    layer_count: 1,
                })
                .image_extent(vk::Extent3D {
                    width: block_w,
                    height,
                    depth: 1,
                })],
        );
        // Hand it over like a compositor whose buffer reached scanout.
        let release = vk::ImageMemoryBarrier::default()
            .image(image)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
            .new_layout(vk::ImageLayout::GENERAL)
            .src_access_mask(vk::AccessFlags::TRANSFER_WRITE)
            .src_queue_family_index(gpu.0.queue_family)
            .dst_queue_family_index(vk::QUEUE_FAMILY_EXTERNAL)
            .subresource_range(range);
        dev.cmd_pipeline_barrier(
            cmd,
            vk::PipelineStageFlags::TRANSFER,
            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            vk::DependencyFlags::empty(),
            &[],
            &[],
            &[release],
        );
        dev.end_command_buffer(cmd).ok()?;
        let cmds = [cmd];
        {
            let _queue = gpu.0.queue_lock.lock().ok()?;
            dev.queue_submit(
                gpu.0.queue,
                &[vk::SubmitInfo::default().command_buffers(&cmds)],
                vk::Fence::null(),
            )
            .ok()?;
            dev.queue_wait_idle(gpu.0.queue).ok()?;
        }
        dev.destroy_command_pool(pool, None);
        dev.destroy_buffer(buffer, None);
        dev.free_memory(buffer_memory, None);
    }

    let ext_fd = ash::khr::external_memory_fd::Device::new(&gpu.0.instance, dev);
    let info = vk::MemoryGetFdInfoKHR::default()
        .memory(memory)
        .handle_type(vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT);
    // SAFETY: exportable memory; the returned fd is ours.
    let fd = unsafe { OwnedFd::from_raw_fd(ext_fd.get_memory_fd(&info).ok()?) };
    let msg = RegisterImageMsg {
        image_id: 0,
        width,
        height,
        vk_format: vk::Format::B8G8R8A8_UNORM.as_raw() as u32,
        sample_count: 1,
        drm_modifier: modifier,
        plane_count: planes as u8,
        offsets,
        strides,
        mem_size: req.size,
    };
    Some((image, memory, msg, fd))
}

/// Encodes one desktop frame of `desktop` and compares the decode with
/// the expected pixels (`expected` is `width x height` RGBA).
fn assert_desktop_frame(
    session: &mut ZeroCopyVideoSession,
    params: &CompositorRenderParams,
    expected: &[u8],
    width: u32,
    height: u32,
    frame: u64,
) {
    let render_node = Path::new("/dev/dri/renderD128");
    let ts = TimestampNs::new(ClockDomain::Pc, 3_000_000);
    let (au, timings) = session
        .compose_and_encode_composited_gop(
            None,
            None,
            None,
            None,
            FrameId::new(frame),
            ts,
            params,
            false,
            true,
        )
        .unwrap();
    assert!(timings.vk_compose_wall_ns > 0);
    // The stream is the desktop itself: its halves are the "eyes".
    let half = (width / 2) as usize;
    let (mut left, mut right) = (Vec::new(), Vec::new());
    for row in expected.chunks_exact(width as usize * 4) {
        left.extend_from_slice(&row[..half * 4]);
        right.extend_from_slice(&row[half * 4..]);
    }
    let nv12 = rgba_stereo_to_nv12(&left, &right, width / 2, height).unwrap();
    let max_err = verify_finite_avc_decode(
        &EncoderReport {
            backend: HardwareAvcBackend::Vaapi {
                render_node: PathBuf::from(render_node),
            },
            access_units: vec![au],
            input_bytes: nv12.len(),
            encoded_bytes: 0,
            finite_batch_time: Duration::ZERO,
        },
        width,
        height,
        &[EncoderFrame {
            frame_id: FrameId::new(frame),
            source_time: ts,
            nv12,
        }],
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(max_err <= 8, "desktop frame {frame}: max_err={max_err}");
}

/// Intra refresh, frame cap, quality level, CBR and slices together: one IDR,
/// three slices in every picture, and a stream the headset's validator takes.
/// With `SNAILXR_TEST_DUMP=<dir>` the streams are written out for ffmpeg.
#[test]
fn tuned_vaapi_streams_stay_valid_with_one_idr_and_three_slices() {
    let node = Path::new("/dev/dri/renderD128");
    if !node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if gpu.is_nvidia() {
        return;
    }
    let (w, h) = (640_u32, 360_u32);
    // Blocks of pseudo-random colour: enough detail for every slice to code.
    let mut state = 0x2545_f491_u32;
    let blocks: Vec<[u8; 4]> = (0..(w / 2 / 8) * (h / 8))
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, _] = state.to_le_bytes();
            [r, g, b, 255]
        })
        .collect();
    let eye: Vec<u8> = (0..h)
        .flat_map(|y| (0..w / 2).map(move |x| (x, y)))
        .flat_map(|(x, y)| blocks[((y / 8) * (w / 2 / 8) + x / 8) as usize])
        .collect();
    for (codec, video_codec) in [
        (crate::VaapiCodec::H264, snail_codec::VideoCodec::Avc),
        (crate::VaapiCodec::Hevc, snail_codec::VideoCodec::Hevc),
        (crate::VaapiCodec::Av1, snail_codec::VideoCodec::Av1),
    ] {
        if !crate::supports_vaapi_codec(node, codec) {
            continue;
        }
        let tuning = crate::VaapiTuning {
            intra_refresh_frames: 16,
            rate_control: 1,
            rc_window_ms: 150,
            max_frame_percent: 200,
            quality_level: 4,
            slices: 3,
            chroma_qp_boost: 3,
            max_keyframe_percent: 300,
            ref_history: 0,
            center_boost: 2,
        };
        let mut session =
            ZeroCopyVideoSession::open_vaapi_tuned(&gpu, node, codec, w, h, 72, 8_000_000, tuning)
                .unwrap();
        let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &eye).unwrap();
        let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &eye).unwrap();
        let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
        let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
        session.register_image(&reg_l, fd_l).unwrap();
        session.register_image(&reg_r, fd_r).unwrap();
        let params = CompositorRenderParams {
            has_scene_eyes: true,
            ..CompositorRenderParams::default()
        };
        let mut annexb = Vec::new();
        // Past one H.264 frame_num / POC wrap, well beyond the old 240 GOP.
        for seq in 1..=300_u64 {
            let sub_l = SubmitEyeMsg {
                frame_id: seq,
                eye: 0,
                image_id: 1,
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let sub_r = SubmitEyeMsg {
                eye: 1,
                image_id: 2,
                ..sub_l
            };
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new(seq),
                    TimestampNs::new(ClockDomain::Pc, seq * 13_888_888),
                    &params,
                    true,
                    false,
                )
                .unwrap();
            let keyframe = au.dependency == snail_codec::AccessUnitDependency::Independent;
            assert_eq!(keyframe, seq == 1, "{codec:?} frame {seq}");
            snail_codec::validate_access_unit(video_codec, keyframe, &au.bytes)
                .unwrap_or_else(|error| panic!("{codec:?} frame {seq}: {error}"));
            let slices = au
                .bytes
                .windows(4)
                .filter(|w| {
                    w[..3] == [0, 0, 1]
                        && match video_codec {
                            snail_codec::VideoCodec::Avc => matches!(w[3] & 0x1f, 1 | 5),
                            _ => matches!((w[3] >> 1) & 0x3f, 1 | 19 | 20),
                        }
                })
                .count();
            // AV1 has its own tiling and ignores the slice count.
            if codec != crate::VaapiCodec::Av1 {
                assert_eq!(slices, 3, "{codec:?} frame {seq}");
            }
            annexb.extend_from_slice(&au.bytes);
        }
        if let Ok(dir) = std::env::var("SNAILXR_TEST_DUMP") {
            let ext = match codec {
                crate::VaapiCodec::H264 => "h264",
                crate::VaapiCodec::Hevc => "hevc",
                crate::VaapiCodec::Av1 => "obu",
            };
            std::fs::write(Path::new(&dir).join(format!("tuned.{ext}")), &annexb).unwrap();
        }
    }
}

/// The rate control bitrate changes the size of the frames live: no keyframe, no new nominal
/// bitrate, and a bitrate change goes back to it.
#[test]
fn rc_bitrate_resizes_frames_live_without_a_keyframe() {
    let node = Path::new("/dev/dri/renderD128");
    if !node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if gpu.is_nvidia() {
        return;
    }
    let (w, h) = (640_u32, 360_u32);
    // Noise that never repeats between neighbours: every frame spends its whole budget.
    let mut state = 0x2545_f491_u32;
    let mut noise = || -> Vec<u8> {
        (0..w / 2 * h)
            .flat_map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let [r, g, b, _] = state.to_le_bytes();
                [r / 4 + 96, g / 4 + 96, b / 4 + 96, 255]
            })
            .collect()
    };
    let textures: Vec<_> = (0..4)
        .map(|_| ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &noise()).unwrap())
        .collect();
    for codec in [
        crate::VaapiCodec::H264,
        crate::VaapiCodec::Hevc,
        crate::VaapiCodec::Av1,
    ] {
        if !crate::supports_vaapi_codec(node, codec) {
            continue;
        }
        let mut session =
            ZeroCopyVideoSession::open_vaapi(&gpu, node, codec, w, h, 72, 20_000_000).unwrap();
        assert!(session.supports_rc_bitrate());
        for (id, texture) in (1..).zip(&textures) {
            let (register, fd) = texture.export_dmabuf(id).unwrap();
            session.register_image(&register, fd).unwrap();
        }
        let params = CompositorRenderParams {
            has_scene_eyes: true,
            ..CompositorRenderParams::default()
        };
        let mut seq = 0_u64;
        let mut mean_of_last_30 = |session: &mut ZeroCopyVideoSession| {
            let mut bytes = 0;
            for frame in 0..90 {
                seq += 1;
                let left = SubmitEyeMsg {
                    frame_id: seq,
                    eye: 0,
                    image_id: seq % 4 + 1,
                    uv_bounds: [0.0, 0.0, 1.0, 1.0],
                    pose_sequence: 1,
                    submitted_at_pc_ns: 1_000_000,
                    has_acquire_sync_fd: false,
                    render_work_ns: 0,
                    deadline_missed: false,
                    jitter_mode: snail_local_ipc::JitterMode::Off,
                    jitter_data: [0.0; 4],
                    color_space: snail_local_ipc::ColorSpace::Auto,
                };
                let right = SubmitEyeMsg {
                    eye: 1,
                    image_id: (seq + 1) % 4 + 1,
                    ..left
                };
                let (au, _) = session
                    .compose_and_encode_composited_gop(
                        Some(&left),
                        Some(&right),
                        None,
                        None,
                        FrameId::new(seq),
                        TimestampNs::new(ClockDomain::Pc, seq * 13_888_888),
                        &params,
                        true,
                        false,
                    )
                    .unwrap();
                let keyframe = au.dependency == snail_codec::AccessUnitDependency::Independent;
                // H.264 and HEVC have a periodic keyframe of their own at 240.
                assert_eq!(keyframe, seq == 1 || seq == 241, "{codec:?} frame {seq}");
                if frame >= 60 && !keyframe {
                    bytes += au.bytes.len();
                }
            }
            bytes / 30
        };
        let even = mean_of_last_30(&mut session);
        session.set_rc_bitrate_bps(40_000_000).unwrap();
        assert_eq!(
            (session.bitrate_bps(), session.rc_bitrate_bps()),
            (20_000_000, 40_000_000)
        );
        let doubled = mean_of_last_30(&mut session);
        session.set_bitrate_bps(20_000_000).unwrap();
        assert_eq!(session.rc_bitrate_bps(), 20_000_000);
        let back = mean_of_last_30(&mut session);
        eprintln!("{codec:?}: {even} -> {doubled} -> {back} bytes");
        assert!(doubled * 10 > even * 14, "{codec:?}: {even} -> {doubled}");
        assert!(back * 10 < doubled * 8, "{codec:?}: {doubled} -> {back}");
    }
}

/// The cap of the HEVC keyframes is a share of the bitrate. A desktop stream has so little
/// that its first picture could not be read, and a still desktop sends hardly any more.
#[test]
fn a_low_bitrate_still_gives_the_first_picture_room() {
    let node = Path::new("/dev/dri/renderD128");
    if !node.exists() || !crate::supports_vaapi_codec(node, crate::VaapiCodec::Hevc) {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if gpu.is_nvidia() {
        return;
    }
    let (w, h) = (1280_u32, 720_u32);
    let mut state = 0x2545_f491_u32;
    let noise: Vec<u8> = (0..w / 2 * h)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            let [r, g, b, _] = state.to_le_bytes();
            [r, g, b, 255]
        })
        .collect();
    let eye = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &noise).unwrap();
    let mut session =
        ZeroCopyVideoSession::open_vaapi(&gpu, node, crate::VaapiCodec::Hevc, w, h, 72, 4_000_000)
            .unwrap();
    let (register, fd) = eye.export_dmabuf(1).unwrap();
    session.register_image(&register, fd).unwrap();
    let left = SubmitEyeMsg {
        frame_id: 1,
        eye: 0,
        image_id: 1,
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        pose_sequence: 1,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let right = SubmitEyeMsg { eye: 1, ..left };
    let params = CompositorRenderParams {
        has_scene_eyes: true,
        ..CompositorRenderParams::default()
    };
    let (au, _) = session
        .compose_and_encode_composited_gop(
            Some(&left),
            Some(&right),
            None,
            None,
            FrameId::new(1),
            TimestampNs::new(ClockDomain::Pc, 13_888_888),
            &params,
            true,
            true,
        )
        .unwrap();
    // 250 % of the bitrate would be 17 kB.
    assert!(au.bytes.len() > 60_000, "{} bytes", au.bytes.len());
}

#[test]
fn desktop_scanout_buffers_encode_one_to_one_with_the_cursor_on_top() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let (w, h) = (640_u32, 360_u32);
    let mut session = ZeroCopyVideoSession::open(&gpu, render_node, w, h, 60, 8_000_000).unwrap();
    let red = [220, 40, 20, 255];
    let blue = [20, 120, 220, 255];

    // A linear desktop: left half red, right half blue.
    let desktop: Vec<u8> = (0..h)
        .flat_map(|_| (0..w).flat_map(move |x| if x < w / 2 { red } else { blue }))
        .collect();
    let linear = ExportedDmaBufRgba::create_and_upload(&gpu, w, h, &desktop).unwrap();
    let (msg, fd) = linear.export_dmabuf(0x4000_0000_0000_0001).unwrap();
    session.register_image(&msg, fd).unwrap();
    // A 32x32 opaque white cursor (premultiplied) at (100, 64).
    let cursor_id = 0x4000_0000_0000_0002;
    session
        .upload_raw_rgba(cursor_id, 32, 32, &solid_rgba(32, 32, [255; 4]))
        .unwrap();
    let mut params = CompositorRenderParams {
        desktop: Some(DesktopCompose::whole(msg.image_id)),
        // Ignored in desktop mode.
        scene_fade_rgba: [0.0, 0.0, 0.0, 1.0],
        grid_alpha: 1.0,
        ..CompositorRenderParams::default()
    };
    assert_desktop_frame(&mut session, &params, &desktop, w, h, 1);

    params.desktop = Some(DesktopCompose {
        cursor: Some(DesktopCursor::at(cursor_id, [100, 64], [32, 32], [w, h])),
        ..DesktopCompose::whole(msg.image_id)
    });
    let mut with_cursor = desktop.clone();
    for y in 64..96 {
        for x in 100..132 {
            let at = ((y * w + x) * 4) as usize;
            with_cursor[at..at + 4].copy_from_slice(&[255; 4]);
        }
    }
    assert_desktop_frame(&mut session, &params, &with_cursor, w, h, 2);

    // The Arc A750 scanout modifier, when this GPU has it.
    let Some((image, memory, mut ccs, ccs_fd)) =
        scanout_like_buffer(&gpu, w, h, DG2_RC_CCS_CC, blue, red)
    else {
        eprintln!("skipping the CCS buffer: this GPU cannot sample {DG2_RC_CCS_CC:#x}");
        return;
    };
    ccs.image_id = 0x4000_0000_0000_0003;
    session.register_image(&ccs, ccs_fd).unwrap();
    params.desktop = Some(DesktopCompose::whole(ccs.image_id));
    // Two frames: the buffer must survive the release/acquire round trip.
    assert_desktop_frame(&mut session, &params, &desktop, w, h, 3);
    assert_desktop_frame(&mut session, &params, &desktop, w, h, 4);
    session.unregister_image(ccs.image_id).unwrap();
    gpu.quiesce_lifecycle().unwrap();
    // SAFETY: the GPU is idle and nothing references the test buffer.
    unsafe {
        gpu.0.device.destroy_image(image, None);
        gpu.0.device.free_memory(memory, None);
    }
}

#[test]
fn compositor_uniforms_std140_layout_and_fade_overlay_render_cleanly() {
    assert_eq!(std::mem::size_of::<GpuOverlayQuad>(), 96);
    assert_eq!(std::mem::size_of::<CompositorUniforms>(), 512);

    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();

    let ov_rgba = solid_rgba(64, 64, [240, 220, 40, 255]);
    let ov_id = 0x8000_0000_0000_0001_u64;
    session.upload_raw_rgba(ov_id, 64, 64, &ov_rgba).unwrap();
    assert!(session.has_image(ov_id));

    let sky_rgba = solid_rgba(64, 64, [20, 50, 140, 255]);
    let sky_id = 0x8000_0000_0000_0002_u64;
    session.upload_raw_rgba(sky_id, 64, 64, &sky_rgba).unwrap();

    let params = CompositorRenderParams {
        has_scene_eyes: false,
        scene_fade_rgba: [0.0, 0.0, 0.0, 0.5],
        bg_fade_rgba: [0.0; 4],
        grid_alpha: 0.6,
        skybox_image_ids: [sky_id, 0, 0, 0, 0, 0],
        skybox_count: 1,
        overlays: vec![OverlayRenderQuad {
            image_id: ov_id,
            center: [0.0, 1.6, -1.5],
            u_axis: [1.0 / 0.6, 0.0, 0.0],
            v_axis: [0.0, 1.0 / 0.6, 0.0],
            normal: [0.0, 0.0, 1.0],
            color_rgba: [1.0, 1.0, 1.0, 1.0],
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            opaque: false,
            foreign_queue: false,
            cursor: None,
        }],
        ..CompositorRenderParams::default()
    };
    let ts = TimestampNs::new(ClockDomain::Pc, 2_000_000);
    let (au, timings) = session
        .compose_and_encode_composited_timed(None, None, None, None, FrameId::new(1), ts, &params)
        .unwrap();
    verify_avc_bt709_vui(&au, Duration::from_secs(5)).unwrap();
    assert!(!au.bytes.is_empty());
    assert!(timings.vk_compose_wall_ns > 0);
    assert!(timings.vaapi_encode_ns > 0);
    if session.pipeline.timestamp_pool.is_some() {
        assert!(timings.vk_shader_gpu_ns.is_some());
    }
}

/// Composites one texture shared by both eyes (left half, right half) and
/// returns the left eye's luma.
fn left_eye_luma(
    session: &mut ZeroCopyVideoSession,
    image_id: u64,
    left_bounds: [f32; 4],
    quality: ResampleQuality,
    frame: u64,
) -> (Vec<u8>, Option<u64>) {
    session.set_sampling(SamplingFilter::Lanczos2Cas, quality, 450);
    let eye = |eye, uv_bounds| SubmitEyeMsg {
        frame_id: frame,
        eye,
        image_id,
        uv_bounds,
        pose_sequence: 1,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let (_, timings) = session
        .compose_and_encode_composited_timed(
            Some(&eye(0, left_bounds)),
            Some(&eye(1, [0.5, 0.0, 1.0, 1.0])),
            None,
            None,
            FrameId::new(frame),
            TimestampNs::new(ClockDomain::Pc, 4_000_000),
            &CompositorRenderParams::default(),
        )
        .unwrap();
    let mut luma = Vec::new();
    let (w, h) = session.read_last_luma(&mut luma).unwrap();
    let left = luma
        .chunks_exact(w as usize)
        .take(h as usize)
        .flat_map(|row| row[..w as usize / 2].iter().copied())
        .collect();
    (left, timings.vk_shader_gpu_ns)
}

/// Uploads a gray image and registers it as `format` (`R8G8B8A8_SRGB` reads
/// the same bytes through the sampler's sRGB decode, as game textures do).
fn register_gray(
    gpu: &GpuDevice,
    session: &mut ZeroCopyVideoSession,
    image_id: u64,
    (width, height): (u32, u32),
    format: vk::Format,
    gray: impl Fn(u32, u32) -> u8,
) -> ExportedDmaBufRgba {
    let pixels: Vec<u8> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let v = gray(x, y);
            [v, v, v, 255]
        })
        .collect();
    let image = ExportedDmaBufRgba::create_and_upload(gpu, width, height, &pixels).unwrap();
    let (mut msg, fd) = image.export_dmabuf(image_id).unwrap();
    msg.vk_format = format.as_raw() as u32;
    session.register_image(&msg, fd).unwrap();
    image
}

#[test]
fn hsaa_fused_nv12_writes_the_same_planes_as_the_compositor() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !gpu.has_vulkan_memory_model()
        || (!crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
            && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264))
    {
        return;
    }
    // Coloured eyes of 320×360, the stream's eye size, so HSAA is 1:1.
    let size = (640, 360);
    let pixels: Vec<u8> = (0..size.1)
        .flat_map(|y| (0..size.0).map(move |x| (x, y)))
        .flat_map(|(x, y): (u32, u32)| {
            let check = ((x / 3 + y / 5) % 2) as u8 * 160;
            [(x % 256) as u8, (y % 256) as u8, check, 255]
        })
        .collect();
    // A UNORM texture is shown as is; an sRGB one is decoded on the way
    // and re-encoded by whoever writes the planes.
    for format in [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB] {
        for chroma in [0, 1] {
            let planes = |fused: bool| {
                let mut session =
                    ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
                session.pipeline.chroma_mode = chroma;
                session.set_hsaa_fused_nv12(fused);
                let image =
                    ExportedDmaBufRgba::create_and_upload(&gpu, size.0, size.1, &pixels).unwrap();
                let (mut msg, fd) = image.export_dmabuf(1).unwrap();
                msg.vk_format = format.as_raw() as u32;
                session.register_image(&msg, fd).unwrap();
                let mut planes = Vec::new();
                for frame in 1..=3 {
                    left_eye_luma(
                        &mut session,
                        1,
                        [0.0, 0.0, 0.5, 1.0],
                        ResampleQuality::Hsaa,
                        frame,
                    );
                    let (mut y, mut uv) = (Vec::new(), Vec::new());
                    session.read_last_luma(&mut y).unwrap();
                    session.read_last_chroma(&mut uv).unwrap();
                    planes.push((y, uv));
                }
                assert_eq!(session.hsaa_fused_frames(), if fused { 3 } else { 0 });
                assert_eq!(session.sampling_stats().last_sharpness_mille, 0);
                planes
            };
            for (frame, (usual, fused)) in planes(false).iter().zip(planes(true)).enumerate() {
                let worst = |a: &[u8], b: &[u8]| {
                    assert_eq!(a.len(), b.len());
                    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap()
                };
                let (y, uv) = (worst(&usual.0, &fused.0), worst(&usual.1, &fused.1));
                assert!(
                    y <= 1 && uv <= 1,
                    "{format:?} chroma {chroma} frame {frame}: Y {y}, UV {uv}"
                );
            }
        }
    }
    // An upscaled eye is sharpened after HSAA, which needs the compositor.
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    session.set_hsaa_fused_nv12(true);
    let image =
        ExportedDmaBufRgba::create_and_upload(&gpu, 448, 252, &pixels[..448 * 252 * 4]).unwrap();
    let (msg, fd) = image.export_dmabuf(1).unwrap();
    session.register_image(&msg, fd).unwrap();
    left_eye_luma(
        &mut session,
        1,
        [0.0, 0.0, 0.5, 1.0],
        ResampleQuality::Hsaa,
        1,
    );
    assert_eq!(session.hsaa_fused_frames(), 0);
    assert!(session.sampling_stats().last_sharpness_mille > 0);
}

#[test]
fn sgsr_upscale_stays_in_its_eye_and_treats_srgb_textures_alike() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    let size = (256, 96);
    let unorm = vk::Format::R8G8B8A8_UNORM;

    // Flat eyes of different brightness: a read across the boundary would
    // show up as a seam, with the bounds either way up.
    let halves = |x, _| if x < 128 { 100 } else { 230 };
    let _flat = register_gray(&gpu, &mut session, 1, size, unorm, halves);
    for (frame, bounds) in [(1, [0.0, 0.0, 0.5, 1.0]), (2, [0.0, 1.0, 0.5, 0.0])] {
        let (luma, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Sgsr, frame);
        let (min, max) = (luma.iter().min().unwrap(), luma.iter().max().unwrap());
        assert!(max - min <= 1, "bounds {bounds:?}: luma {min}..{max}");
    }
    assert_eq!(
        session.sampling_stats().cas_applied_frames,
        0,
        "SGSR must not count toward CAS telemetry"
    );
    assert_eq!(session.sampling_stats().last_sharpness_mille, 0);

    // Dark diagonal stripes, where sRGB and linear values differ the most.
    let stripes = |x: u32, y: u32| {
        if ((x + 2 * y) / 7).is_multiple_of(2) {
            20
        } else {
            45
        }
    };
    let _plain = register_gray(&gpu, &mut session, 2, size, unorm, stripes);
    let _srgb = register_gray(
        &gpu,
        &mut session,
        3,
        size,
        vk::Format::R8G8B8A8_SRGB,
        stripes,
    );
    let bounds = [0.0, 0.0, 0.5, 1.0];
    let (bilinear, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Bilinear, 3);
    let (sgsr, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Sgsr, 4);
    let (sgsr_srgb, _) = left_eye_luma(&mut session, 3, bounds, ResampleQuality::Sgsr, 5);
    let changed = sgsr
        .iter()
        .zip(&bilinear)
        .filter(|(a, b)| a.abs_diff(**b) >= 2)
        .count();
    assert!(changed > sgsr.len() / 20, "SGSR changed {changed} pixels");
    // The sampler filters sRGB textures in linear light, so even bilinear
    // differs a little; SGSR must not add much on top of that.
    let (bilinear_srgb, _) = left_eye_luma(&mut session, 3, bounds, ResampleQuality::Bilinear, 6);
    let diff = |a: &[u8], b: &[u8]| {
        let d: Vec<u8> = a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).collect();
        let mean = d.iter().map(|&v| f64::from(v)).sum::<f64>() / d.len() as f64;
        (*d.iter().max().unwrap(), mean)
    };
    let reference = diff(&bilinear, &bilinear_srgb);
    let measured = diff(&sgsr, &sgsr_srgb);
    println!("sRGB vs UNORM (max, mean): bilinear {reference:?}, sgsr {measured:?}");
    let report = format!("{measured:?} vs {reference:?}");
    assert!(measured.0 <= reference.0 + 2, "{report}");
    assert!(measured.1 <= reference.1 + 0.5, "{report}");

    // High-contrast 2-texel stripe at the right edge of the left eye (x=126..128)
    // adjacent to a dark right eye (x>=128): SGSR must not shift inward or bleed.
    let edge_stripe = |x: u32, _| {
        if x < 126 {
            100
        } else if x < 128 {
            220
        } else {
            20
        }
    };
    let _edge = register_gray(&gpu, &mut session, 4, size, unorm, edge_stripe);
    let (edge_bilin, _) = left_eye_luma(&mut session, 4, bounds, ResampleQuality::Bilinear, 7);
    let (edge_sgsr, _) = left_eye_luma(&mut session, 4, bounds, ResampleQuality::Sgsr, 8);
    let out_eye_w = 320_usize;
    for row in 0..360_usize {
        let col = row * out_eye_w + (out_eye_w - 1);
        assert!(
            edge_sgsr[col].abs_diff(edge_bilin[col]) <= 2,
            "boundary row {row}: sgsr={} bilinear={}",
            edge_sgsr[col],
            edge_bilin[col]
        );
    }

    // HDR linear SFLOAT texture with out-of-range values (2.5 and -0.5):
    // sgsr_gather must clamp to [0, 1] before OETF and avoid div-by-zero NaN.
    let mut hdr_pixels = Vec::with_capacity((size.0 * size.1) as usize);
    for _y in 0..size.1 {
        for x in 0..size.0 {
            let c = if x < 64 {
                0x4100_u16 // +2.5
            } else if x < 128 {
                0xb800_u16 // -0.5
            } else {
                0x3400_u16 // +0.25
            };
            hdr_pixels.push([c, c, c, 0x3c00]);
        }
    }
    let hdr = ExportedDmaBufRgba::create_and_upload_rgba16f(&gpu, size.0, size.1, &hdr_pixels)
        .expect("R16G16B16A16_SFLOAT linear DMA-BUF");
    let (msg, fd) = hdr.export_dmabuf(5).unwrap();
    session.register_image(&msg, fd).unwrap();
    let (hdr_luma, _) = left_eye_luma(&mut session, 5, bounds, ResampleQuality::Sgsr, 9);
    for row in 0..360_usize {
        for x in 10..140_usize {
            let y_val = hdr_luma[row * out_eye_w + x];
            assert!(y_val >= 233, "HDR +2.5 pixel ({x},{row}) got luma {y_val}");
        }
        for x in 180..310_usize {
            let y_val = hdr_luma[row * out_eye_w + x];
            assert!(y_val <= 18, "HDR -0.5 pixel ({x},{row}) got luma {y_val}");
        }
    }
    assert_eq!(session.sampling_stats().cas_applied_frames, 0);
}

#[test]
fn sharp_chroma_keeps_greys_and_restores_the_luminance_of_coloured_edges() {
    assert_eq!(chroma_mode(None), 0);
    assert_eq!(chroma_mode(Some("box")), 0);
    assert_eq!(chroma_mode(Some("Sharp")), 1);
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    // Left eye: flat grey above, one-pixel red and grey columns below.
    let pixels: Vec<u8> = (0..360_u32)
        .flat_map(|y| (0..640_u32).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            if y >= 180 && x % 2 == 0 {
                [230, 20, 20, 255]
            } else {
                [60, 60, 60, 255]
            }
        })
        .collect();
    let image = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &pixels).unwrap();
    let (mut msg, fd) = image.export_dmabuf(1).unwrap();
    msg.vk_format = vk::Format::R8G8B8A8_UNORM.as_raw() as u32;
    session.register_image(&msg, fd).unwrap();
    let bounds = [0.0, 0.0, 0.5, 1.0];
    session.pipeline.chroma_mode = 0;
    let (plain, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Bilinear, 1);
    session.pipeline.chroma_mode = 1;
    let (sharp, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Bilinear, 2);
    let width = 320;
    let row = |image: &[u8], y: usize| image[y * width..(y + 1) * width].to_vec();
    for (a, b) in row(&plain, 90).iter().zip(row(&sharp, 90)) {
        assert!(a.abs_diff(b) <= 1, "grey changed: {a} -> {b}");
    }
    // Sharing one chroma value leaves the grey column too bright and the red
    // one too dark: the correction moves them in opposite directions.
    let (plain, sharp) = (row(&plain, 270), row(&sharp, 270));
    assert!(
        i16::from(sharp[100]) - i16::from(plain[100]) >= 4,
        "red column luma {} -> {}",
        plain[100],
        sharp[100]
    );
    assert!(
        i16::from(plain[101]) - i16::from(sharp[101]) >= 4,
        "grey column luma {} -> {}",
        plain[101],
        sharp[101]
    );
}

#[test]
fn fine_chroma_switches_live_with_a_keyframe() {
    let node = Path::new("/dev/dri/renderD128");
    if !node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    let (w, h) = (640_u32, 360_u32);
    let pixels: Vec<u8> = (0..w / 2 * h)
        .flat_map(|i| {
            [
                (i % 251) as u8,
                (i / 97 % 256) as u8,
                (i % 13 * 19) as u8,
                255,
            ]
        })
        .collect();
    for (codec, format) in [
        (crate::VaapiCodec::H264, PixelFormat::Nv12),
        (crate::VaapiCodec::Hevc, PixelFormat::Nv12),
        (crate::VaapiCodec::Hevc, PixelFormat::P010),
        (crate::VaapiCodec::Av1, PixelFormat::Nv12),
        (crate::VaapiCodec::Av1, PixelFormat::P010),
    ] {
        if !crate::supports_vaapi_codec_with_format(node, codec, format) {
            continue;
        }
        let mut session = ZeroCopyVideoSession::open_vaapi_with_format(
            &gpu, node, codec, format, w, h, 72, 20_000_000,
        )
        .unwrap();
        let eye = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &pixels).unwrap();
        let (register, fd) = eye.export_dmabuf(1).unwrap();
        session.register_image(&register, fd).unwrap();
        let mut keyframes = Vec::new();
        for frame in 1..=9_u64 {
            match frame {
                4 => session.set_fine_chroma(true),
                // Asking again changes nothing.
                5 => session.set_fine_chroma(true),
                7 => session.set_fine_chroma(false),
                _ => {}
            }
            let left = SubmitEyeMsg {
                frame_id: frame,
                eye: 0,
                image_id: 1,
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let right = SubmitEyeMsg { eye: 1, ..left };
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&left),
                    Some(&right),
                    None,
                    None,
                    FrameId::new(frame),
                    TimestampNs::new(ClockDomain::Pc, frame * 13_888_888),
                    &CompositorRenderParams {
                        has_scene_eyes: true,
                        ..CompositorRenderParams::default()
                    },
                    true,
                    false,
                )
                .unwrap();
            assert_eq!(
                session.pipeline.fine_chroma.is_some(),
                (4..7).contains(&frame),
                "{codec:?} {format:?} frame {frame}"
            );
            if au.dependency == snail_codec::AccessUnitDependency::Independent {
                keyframes.push(frame);
            }
        }
        assert_eq!(keyframes, [1, 4, 7], "{codec:?} {format:?}");
    }
}

/// What the headset shows for a decoded frame: colour interpolated between the
/// blocks (midpoint siting), added to the luma. sRGB values, 0..1.
fn shown_by_the_headset(luma: &[u8], uv: &[u8], width: usize, x: usize, y: usize) -> [f32; 3] {
    let (columns, rows) = (width / 2, uv.len() / width);
    let block = |column: isize, row: isize, plane: usize| {
        let column = column.clamp(0, columns as isize - 1) as usize;
        let row = row.clamp(0, rows as isize - 1) as usize;
        (f32::from(uv[(row * columns + column) * 2 + plane]) - 128.0) / 224.0
    };
    let (column, row) = ((x / 2) as isize, (y / 2) as isize);
    let (dx, dy) = ((x % 2) as isize * 2 - 1, (y % 2) as isize * 2 - 1);
    let [cb, cr] = [0, 1].map(|plane| {
        0.5625 * block(column, row, plane)
            + 0.1875 * (block(column + dx, row, plane) + block(column, row + dy, plane))
            + 0.0625 * block(column + dx, row + dy, plane)
    });
    let y = (f32::from(luma[y * width + x]) - 16.0) / 219.0;
    [
        y + 1.5748 * cr,
        y - 0.187_324 * cb - 0.468_124 * cr,
        y + 1.8556 * cb,
    ]
    .map(|value| value.clamp(0.0, 1.0))
}

#[test]
fn fine_chroma_shows_small_lights_closer_to_the_game() {
    assert_eq!(chroma_mode(Some(" Fine")), CHROMA_FINE);
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    // Left eye: a dark grey ramp with coloured lights of 3x3 pixels.
    const LIGHTS: [[u8; 3]; 6] = [
        [255, 30, 30],
        [30, 255, 50],
        [40, 70, 255],
        [255, 190, 30],
        [255, 40, 220],
        [20, 233, 227],
    ];
    let source = |x: usize, y: usize| -> [u8; 3] {
        if x % 13 < 3 && y % 11 < 3 {
            LIGHTS[(x / 13 + y / 11) % LIGHTS.len()]
        } else {
            [(20 + y / 6) as u8; 3]
        }
    };
    let pixels: Vec<u8> = (0..360)
        .flat_map(|y| (0..640).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let [r, g, b] = source(x, y);
            [r, g, b, 255]
        })
        .collect();
    let image = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &pixels).unwrap();
    let (mut msg, fd) = image.export_dmabuf(1).unwrap();
    msg.vk_format = vk::Format::R8G8B8A8_UNORM.as_raw() as u32;
    session.register_image(&msg, fd).unwrap();
    let linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let luminance =
        |c: [f32; 3]| 0.2126 * linear(c[0]) + 0.7152 * linear(c[1]) + 0.0722 * linear(c[2]);
    // RMS error of luminance (as an sRGB grey) and of colour over the eye.
    let mut errors = |fine: bool, frame| {
        session.set_fine_chroma(fine);
        // Both eyes show the left half 1:1.
        left_eye_luma(
            &mut session,
            1,
            [0.0, 0.0, 0.5, 1.0],
            ResampleQuality::Bilinear,
            frame,
        );
        let (mut luma, mut uv) = (Vec::new(), Vec::new());
        session.read_last_luma(&mut luma).unwrap();
        session.read_last_chroma(&mut uv).unwrap();
        let grey = |l: f32| l.max(0.0).powf(1.0 / 2.4);
        let (mut light, mut colour, mut worst) = (0.0, 0.0, 0.0_f32);
        let mut count = 0.0;
        for y in 8..352 {
            for x in 8..312 {
                let wanted = source(x, y).map(|c| f32::from(c) / 255.0);
                let seen = shown_by_the_headset(&luma, &uv, 640, x, y);
                let off = grey(luminance(seen)) - grey(luminance(wanted));
                light += off * off;
                worst = worst.max(off.abs());
                colour += (0..3).map(|c| (seen[c] - wanted[c]).powi(2)).sum::<f32>();
                count += 1.0;
            }
        }
        let rms = |sum: f32| (sum / count).sqrt();
        (rms(light), rms(colour), worst, luma)
    };
    let plain = errors(false, 1);
    let fine = errors(true, 2);
    let again = errors(false, 3);
    println!(
        "luminance {:.4} -> {:.4} (worst {:.3} -> {:.3}), colour {:.4} -> {:.4}",
        plain.0, fine.0, plain.2, fine.2, plain.1, fine.1
    );
    assert!(fine.0 < plain.0 * 0.2, "luminance error");
    // No pixel may be left far off: a solver that runs away paints it black.
    assert!(fine.2 < 0.06, "worst luminance error");
    assert!(fine.1 < plain.1 * 0.9, "colour error");
    assert!(
        plain.3 == again.3,
        "going back must restore the plain planes"
    );
}

/// The compute shader and `snail-core` have to agree on the curve: the
/// headset unwarps with the Rust numbers.
/// The slider must do something at every step, linear and foveated, on both
/// kinds of game texture, and leave flat areas alone.
#[test]
fn sharpness_slider_visibly_sharpens_edges() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    // Shown 1:1. Left half of the eye: soft grey stripes, as fine texture
    // detail; right half: flat.
    let stripes = |x: u32, _| match (x < 160, x % 8) {
        (true, 0..=2) => 110,
        (true, 3 | 7) => 125,
        (true, _) => 140,
        (false, _) => 125,
    };
    let formats = [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB];
    let _images: Vec<_> = formats
        .iter()
        .zip(1..)
        .map(|(format, id)| register_gray(&gpu, &mut session, id, (640, 360), *format, stripes))
        .collect();
    let mut frame = 0;
    let foveation = FoveationParams {
        center_left: [0.5; 2],
        center_right: [0.5; 2],
        edge_ratio: [0.42; 2],
    };
    for params in [None, Some(foveation)] {
        session.set_foveation(params);
        for image_id in [1, 2] {
            let mut contrast = Vec::new();
            for percent in [0, 5, 20, 50, 100] {
                session.set_explicit_sharpness(percent);
                frame += 1;
                let (luma, _) = left_eye_luma(
                    &mut session,
                    image_id,
                    [0.0, 0.0, 0.5, 1.0],
                    ResampleQuality::Lanczos2Cas,
                    frame,
                );
                let row = &luma[180 * 320..181 * 320];
                // Foveation blurs the outer columns on purpose.
                let steps = if params.is_some() {
                    row[110..150].windows(2)
                } else {
                    row[20..130].windows(2)
                };
                contrast.push(steps.map(|p| u32::from(p[0].abs_diff(p[1]))).sum::<u32>());
                assert!(
                    row[200..300].iter().all(|v| v.abs_diff(row[200]) <= 1),
                    "flat area changed at {percent} %"
                );
            }
            println!(
                "foveated={} image {image_id}: contrast {contrast:?}",
                params.is_some()
            );
            assert!(contrast.windows(2).all(|p| p[1] >= p[0]), "{contrast:?}");
            assert!(contrast[2] * 10 >= contrast[0] * 12, "{contrast:?}");
            assert!(contrast[4] * 10 >= contrast[0] * 17, "{contrast:?}");
        }
    }
}

/// A game below the size of the stream is sharpened without being asked. That
/// must not push edges past the colours they join, nor change any colour, with
/// and without foveation; the slider still may.
#[test]
fn automatic_sharpening_makes_no_halos() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    // 60 % of the stream each way; soft-edged bars, where CAS works the most.
    let bars = |x: u32, _| match x % 16 {
        0..=6 => 90,
        7 | 15 => 125,
        _ => 160,
    };
    let formats = [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB];
    let _images: Vec<_> = formats
        .iter()
        .zip(1..)
        .map(|(format, id)| register_gray(&gpu, &mut session, id, (384, 216), *format, bars))
        .collect();
    let foveation = FoveationParams {
        center_left: [0.5; 2],
        center_right: [0.5; 2],
        edge_ratio: [0.7; 2],
    };
    let mut frame = 0;
    for params in [None, Some(foveation)] {
        session.set_foveation(params);
        for image_id in [1, 2] {
            let mut range = |percent, quality| {
                session.set_explicit_sharpness(percent);
                frame += 1;
                let bounds = [0.0, 0.0, 0.5, 1.0];
                let (luma, _) = left_eye_luma(&mut session, image_id, bounds, quality, frame);
                let row = &luma[180 * 320 + 20..180 * 320 + 300];
                (*row.iter().min().unwrap(), *row.iter().max().unwrap())
            };
            let plain = range(0, ResampleQuality::Bilinear);
            let automatic = range(0, ResampleQuality::BilinearCas);
            let slider = range(50, ResampleQuality::BilinearCas);
            println!("plain {plain:?} automatic {automatic:?} slider {slider:?}");
            assert!(automatic.0 + 2 >= plain.0 && automatic.1 <= plain.1 + 2);
            assert!(slider.1 >= plain.1 + 4, "the slider keeps its overshoot");
        }
    }
}

/// A one-pixel ramp between black and white, as the edge of a letter: CAS
/// leaves it alone, the upper half of the slider must not. And detail fades
/// towards the edges as foveation grows, but not in the centre.
#[test]
fn strong_settings_show_where_it_matters() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    let unorm = vk::Format::R8G8B8A8_UNORM;
    let size = (640, 360);
    let bounds = [0.0, 0.0, 0.5, 1.0];
    let quality = ResampleQuality::Lanczos2Cas;
    let mut frame = 0;
    let mut next = || {
        frame += 1;
        frame
    };

    let _letter = register_gray(&gpu, &mut session, 1, size, unorm, |x, _| match x % 40 {
        0..=18 => 0,
        19 => 90,
        20..=38 => 255,
        _ => 90,
    });
    let mut edge = |percent| {
        session.set_explicit_sharpness(percent);
        let (luma, _) = left_eye_luma(&mut session, 1, bounds, quality, next());
        luma[180 * 320 + 139]
    };
    let (off, half, full) = (edge(0), edge(50), edge(100));
    assert!(off.abs_diff(half) <= 1, "CAS alone: {off} -> {half}");
    assert!(full + 20 <= off, "edge boost: {off} -> {full}");
    session.set_explicit_sharpness(0);

    // Stripes two source pixels wide. Contrast left at the centre and near
    // the left edge of the eye, for a rising slider.
    let _stripes = register_gray(&gpu, &mut session, 2, size, unorm, |x, _| {
        if (x / 2).is_multiple_of(2) {
            60
        } else {
            200
        }
    });
    let mut seen = Vec::new();
    for percent in [0, 20, 40, 60, 80] {
        session.set_foveation(FoveationParams::from_optics(
            percent,
            &snail_core::HeadsetOptics::default(),
        ));
        let (luma, _) = left_eye_luma(&mut session, 2, bounds, quality, next());
        let row = &luma[173 * 320..174 * 320];
        let contrast = |columns: std::ops::Range<usize>| {
            let part = &row[columns];
            part.iter().max().unwrap() - part.iter().min().unwrap()
        };
        seen.push((contrast(150..190), contrast(1..9)));
    }
    println!("centre and edge contrast: {seen:?}");
    let (centre, side) = seen[0];
    assert!(seen.iter().all(|s| s.0 + 6 >= centre), "{seen:?}");
    assert!(seen.windows(2).all(|p| p[1].1 <= p[0].1), "{seen:?}");
    assert!(u32::from(seen[4].1) * 3 < u32::from(side), "{seen:?}");
}

#[test]
fn foveated_output_follows_the_shared_unwarp_curve() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    let unorm = vk::Format::R8G8B8A8_UNORM;
    let size = (640, 360);
    // Ramps across the left eye and down both.
    let _across = register_gray(&gpu, &mut session, 1, size, unorm, |x, _| {
        (x.min(319) * 255 / 319) as u8
    });
    let _down = register_gray(&gpu, &mut session, 2, size, unorm, |_, y| {
        (y * 255 / 359) as u8
    });
    let params = FoveationParams {
        center_left: [0.54, 0.48],
        center_right: [0.46, 0.48],
        edge_ratio: [0.42, 0.55],
    };
    let bounds = [0.0, 0.0, 0.5, 1.0];
    let quality = ResampleQuality::Bilinear;
    let (linear, _) = left_eye_luma(&mut session, 1, bounds, quality, 1);
    session.set_foveation(Some(params));
    let (across, _) = left_eye_luma(&mut session, 1, bounds, quality, 2);
    let (down, _) = left_eye_luma(&mut session, 2, bounds, quality, 3);
    session.set_foveation(None);
    let (off, _) = left_eye_luma(&mut session, 1, bounds, quality, 4);
    assert_eq!(off, linear, "no parameters must leave the image linear");

    let luma = |v: f32| 16.0 + 219.0 * v.clamp(0.0, 1.0);
    // Source position of an encoded pixel, as a value of the ramp texture.
    let ramp = |e: f32, center: f32, ratio: f32, texels: f32| {
        (unwarp_axis(e, center, ratio) * texels - 0.5) / (texels - 1.0)
    };
    for x in 2..318_usize {
        let e = (x as f32 + 0.5) / 320.0;
        let want = luma(ramp(e, 0.54, 0.42, 320.0));
        let got = f32::from(across[100 * 320 + x]);
        assert!((got - want).abs() <= 2.0, "column {x}: {got} vs {want}");
    }
    for y in 2..358_usize {
        let e = (y as f32 + 0.5) / 360.0;
        let want = luma(ramp(e, 0.48, 0.55, 360.0));
        let got = f32::from(down[y * 320 + 100]);
        assert!((got - want).abs() <= 2.0, "row {y}: {got} vs {want}");
    }
}

#[test]
fn hsaa_upscale_stays_in_its_eye_and_settles_on_a_still_scene() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !gpu.has_vulkan_memory_model() {
        eprintln!("SKIP: {} lacks VK_KHR_vulkan_memory_model", gpu.name());
        return;
    }
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 4_000_000).unwrap();
    // Eyes of 128×96 in one texture, shown at 320×360 each.
    let size = (256, 96);
    let unorm = vk::Format::R8G8B8A8_UNORM;
    let mut frame = 0;
    let mut next = || {
        frame += 1;
        frame
    };

    // Flat eyes of different brightness: a read across the boundary would
    // show up as a seam, with the bounds either way up.
    let halves = |x, _| if x < 128 { 100 } else { 230 };
    let _flat = register_gray(&gpu, &mut session, 1, size, unorm, halves);
    for bounds in [[0.0, 0.0, 0.5, 1.0], [0.0, 1.0, 0.5, 0.0]] {
        for _ in 0..3 {
            let (luma, _) = left_eye_luma(&mut session, 1, bounds, ResampleQuality::Hsaa, next());
            let (min, max) = (luma.iter().min().unwrap(), luma.iter().max().unwrap());
            assert!(max - min <= 1, "bounds {bounds:?}: luma {min}..{max}");
        }
    }
    let stats = session.sampling_stats();
    assert_eq!(stats.last_filter_mode, SamplingStats::HSAA_MODE);
    assert_eq!(
        stats.cas_applied_frames, 6,
        "confidence-modulated gentle CAS runs on HSAA output"
    );
    assert!(
        (150..=300).contains(&stats.last_sharpness_mille),
        "unexpected auto CAS sharpness mille: {}",
        stats.last_sharpness_mille
    );

    // Slanted stripes, still: HSAA must land where the scaler does (no
    // shift, so the geometry is right) and settle frame after frame.
    let stripes = |x: u32, y: u32| {
        if ((x + 2 * y) / 5).is_multiple_of(2) {
            60
        } else {
            190
        }
    };
    let _stripes = register_gray(&gpu, &mut session, 2, size, unorm, stripes);
    let bounds = [0.0, 0.0, 0.5, 1.0];
    let (bilinear, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Bilinear, next());
    let mut frames = Vec::new();
    for _ in 0..8 {
        let (luma, _) = left_eye_luma(&mut session, 2, bounds, ResampleQuality::Hsaa, next());
        frames.push(luma);
    }
    let mean_diff = |a: &[u8], b: &[u8]| {
        a.iter()
            .zip(b)
            .map(|(a, b)| f64::from(a.abs_diff(*b)))
            .sum::<f64>()
            / a.len() as f64
    };
    let to_bilinear = mean_diff(frames.last().unwrap(), &bilinear);
    let first_step = mean_diff(&frames[1], &frames[0]);
    let last_step = mean_diff(&frames[7], &frames[6]);
    println!("HSAA vs bilinear {to_bilinear:.2}, frame-to-frame {first_step:.3} → {last_step:.3}");
    assert!(
        to_bilinear < 12.0,
        "HSAA strays from the image: {to_bilinear}"
    );
    assert!(last_step <= first_step + 0.01, "{first_step} → {last_step}");
    assert!(last_step < 0.5, "a still scene must settle: {last_step}");
    assert_eq!(
        session.sampling_stats().last_filter_mode,
        SamplingStats::HSAA_MODE
    );

    // Desktop-sized renders are not upscaled: back to Lanczos.
    let big = register_gray(&gpu, &mut session, 3, (800, 400), unorm, stripes);
    let _ = big;
    let (_, _) = left_eye_luma(&mut session, 3, bounds, ResampleQuality::Hsaa, next());
    assert_ne!(
        session.sampling_stats().last_filter_mode,
        SamplingStats::HSAA_MODE,
        "a 400×400 eye shown at 320×360 is downscaled, not HSAA's job"
    );
}

#[test]
#[ignore = "GPU timing; run with --release --ignored --nocapture"]
fn resample_gpu_time() {
    let gpu = GpuDevice::create_external().unwrap();
    let mut session = ZeroCopyVideoSession::open(
        &gpu,
        Path::new("/dev/dri/renderD128"),
        3_200,
        1_792,
        90,
        50_000_000,
    )
    .unwrap();
    // Both eyes at 70 % render scale, full of slanted edges (SGSR skips flat areas).
    let size = (2_240, 1_256);
    let pattern = |x: u32, y: u32| {
        let band = ((x + 3 * y) / 9 + (3 * x).saturating_sub(y) / 23) % 3;
        40 + 80 * band as u8
    };
    let formats = [vk::Format::R8G8B8A8_UNORM, vk::Format::R8G8B8A8_SRGB];
    let _images: Vec<_> = formats
        .iter()
        .zip(1..)
        .map(|(format, id)| register_gray(&gpu, &mut session, id, size, *format, pattern))
        .collect();
    let qualities = [
        ResampleQuality::Bilinear,
        ResampleQuality::BilinearCas,
        ResampleQuality::Lanczos2Cas,
        ResampleQuality::Sgsr,
    ];
    let median = |samples: &mut Vec<u64>| {
        samples.sort_unstable();
        samples[samples.len() / 2] as f64 / 1e6
    };
    // Interleaved, so GPU clock changes hit every filter alike.
    let mut ns = vec![Vec::new(); formats.len() * qualities.len()];
    let mut frame = 0;
    for round in 0..120 {
        for (index, samples) in ns.iter_mut().enumerate() {
            frame += 1;
            let image_id = (index / qualities.len()) as u64 + 1;
            let quality = qualities[index % qualities.len()];
            let bounds = [0.0, 0.0, 0.5, 1.0];
            let (_, time) = left_eye_luma(&mut session, image_id, bounds, quality, frame);
            // The first rounds only warm the GPU up.
            if round >= 20 {
                samples.extend(time);
            }
        }
    }
    for (index, samples) in ns.iter_mut().enumerate() {
        println!(
            "{:?} {:12} median {:.3} ms",
            formats[index / qualities.len()],
            qualities[index % qualities.len()].as_str(),
            median(samples)
        );
    }
    // HSAA keeps a history, so it runs in blocks of its own (every frame
    // after the first reads the last one), each followed by a block of
    // Lanczos for a like-for-like comparison. Both include the compositor.
    let bounds = [0.0, 0.0, 0.5, 1.0];
    for (index, format) in formats.iter().enumerate() {
        let image_id = index as u64 + 1;
        for quality in [ResampleQuality::Hsaa, ResampleQuality::Lanczos2Cas] {
            let mut samples = Vec::new();
            for round in 0..120 {
                frame += 1;
                let (_, time) = left_eye_luma(&mut session, image_id, bounds, quality, frame);
                if round >= 20 {
                    samples.extend(time);
                }
            }
            println!(
                "{format:?} {:12} median {:.3} ms (block)",
                quality.as_str(),
                median(&mut samples)
            );
        }
    }
}

#[test]
fn zero_copy_high_profile_cabac_gop_p_frames_decode_cleanly() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 20_000_000).unwrap();
    assert!(matches!(
        session.profile_name(),
        "H264High+CABAC" | "nvenc-h264-high"
    ));

    let mut checkerboard = Vec::with_capacity(320 * 360 * 4);
    for y in 0..360_u32 {
        for x in 0..320_u32 {
            let c = if ((x / 16) + (y / 16)) % 2 == 0 {
                [220_u8, 60, 40, 255]
            } else {
                [30, 170, 230, 255]
            };
            checkerboard.extend_from_slice(&c);
        }
    }
    let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
    let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
    let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
    let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
    session.register_image(&reg_l, fd_l).unwrap();
    session.register_image(&reg_r, fd_r).unwrap();

    let params = CompositorRenderParams {
        has_scene_eyes: true,
        ..CompositorRenderParams::default()
    };

    let mut annexb = Vec::new();
    let mut idr_len = 0_usize;
    let mut p_lens = Vec::new();
    for seq in 1..=12_u64 {
        // Subtle UV pan on frames 2..=6 and 9..=12 to exercise P-frame motion vectors + recon ping-pong.
        let shift = (seq % 4) as f32 * 0.02;
        let sub_l = SubmitEyeMsg {
            frame_id: seq,
            eye: 0,
            image_id: 1,
            uv_bounds: [shift, 0.0, 1.0 - shift, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let sub_r = SubmitEyeMsg {
            eye: 1,
            image_id: 2,
            ..sub_l
        };
        let ts = TimestampNs::new(ClockDomain::Pc, seq * 13_888_888);
        let force_idr = seq == 8;
        let (au, _) = session
            .compose_and_encode_composited_gop(
                Some(&sub_l),
                Some(&sub_r),
                None,
                None,
                FrameId::new(seq),
                ts,
                &params,
                true,
                force_idr,
            )
            .unwrap();
        let has_nal = |nal: u8| {
            au.bytes
                .windows(4)
                .any(|w| w[..3] == [0, 0, 1] && (w[3] & 0x1f) == nal)
        };
        if seq == 1 || seq == 8 {
            assert_eq!(
                au.dependency,
                snail_codec::AccessUnitDependency::Independent
            );
            assert!(has_nal(5) && has_nal(7) && has_nal(8) && !has_nal(1));
            if seq == 1 {
                idr_len = au.bytes.len();
            }
        } else {
            assert_eq!(au.dependency, snail_codec::AccessUnitDependency::Reference);
            assert!(has_nal(1) && !has_nal(5) && !has_nal(7) && !has_nal(8));
            p_lens.push(au.bytes.len());
        }
        annexb.extend_from_slice(&au.bytes);
    }
    let avg_p = p_lens.iter().sum::<usize>() / p_lens.len();
    eprintln!(
        "Arc A750 H264High+CABAC test: idr_len={}B avg_p_len={}B ratio={:.1}%",
        idr_len,
        avg_p,
        (avg_p as f64 / idr_len as f64) * 100.0
    );
    assert!(
        avg_p < idr_len,
        "expected P-frames smaller than IDR: idr={idr_len} avg_p={avg_p}"
    );

    let mut child = Command::new("ffmpeg")
        .args([
            "-v", "error", "-xerror", "-f", "h264", "-i", "pipe:0", "-f", "null", "-",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ffmpeg must run");
    child.stdin.take().unwrap().write_all(&annexb).unwrap();
    let output = child.wait_with_output().unwrap();
    if !output.status.success() || !output.stderr.is_empty() {
        let mut trace = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-f",
                "h264",
                "-i",
                "pipe:0",
                "-c",
                "copy",
                "-bsf:v",
                "trace_headers",
                "-f",
                "null",
                "-",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        trace.stdin.take().unwrap().write_all(&annexb).unwrap();
        let trace_out = trace.wait_with_output().unwrap();
        panic!(
            "ffmpeg rejected High+CABAC GOP bitstream:\n{}\n--- TRACE HEADERS ---\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&trace_out.stderr)
        );
    }
}

#[test]
fn zero_copy_hevc_main_gop_p_frames_decode_cleanly() {
    use std::io::Write;
    use std::process::{Command, Stdio};

    let node = "/dev/dri/renderD128";
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(node, crate::VaapiCodec::Hevc)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::Hevc)
    {
        return;
    }
    let mut session = ZeroCopyVideoSession::open_with_codec(
        &gpu,
        node,
        crate::VaapiCodec::Hevc,
        640,
        360,
        72,
        12_000_000,
    )
    .expect("HEVC Main hardware session opens");
    assert!(matches!(
        session.profile_name(),
        "HEVCMain" | "nvenc-hevc-main"
    ));
    assert_eq!(session.codec(), crate::VaapiCodec::Hevc);

    let mut checkerboard = Vec::with_capacity(320 * 360 * 4);
    for y in 0..360 {
        for x in 0..320 {
            let bx = (x / 16) + (y / 16);
            let c = if (bx & 1) == 0 {
                [200, 70, 50, 255]
            } else {
                [45, 190, 210, 255]
            };
            checkerboard.extend_from_slice(&c);
        }
    }
    let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
    let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &checkerboard).unwrap();
    let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
    let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
    session.register_image(&reg_l, fd_l).unwrap();
    session.register_image(&reg_r, fd_r).unwrap();

    let params = CompositorRenderParams {
        has_scene_eyes: true,
        ..CompositorRenderParams::default()
    };

    let mut annexb = Vec::new();
    let mut idr_len = 0_usize;
    let mut p_lens = Vec::new();
    for seq in 1..=12_u64 {
        if seq == 5 {
            session.set_bitrate_bps(8_000_000).unwrap();
            assert_eq!(session.bitrate_bps(), 8_000_000);
        }
        let shift = (seq % 4) as f32 * 0.02;
        let sub_l = SubmitEyeMsg {
            frame_id: seq,
            eye: 0,
            image_id: 1,
            uv_bounds: [shift, 0.0, 1.0 - shift, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let sub_r = SubmitEyeMsg {
            eye: 1,
            image_id: 2,
            ..sub_l
        };
        let ts = TimestampNs::new(ClockDomain::Pc, seq * 13_888_888);
        let force_idr = seq == 8;
        let (au, _) = session
            .compose_and_encode_composited_gop(
                Some(&sub_l),
                Some(&sub_r),
                None,
                None,
                FrameId::new(seq),
                ts,
                &params,
                true,
                force_idr,
            )
            .unwrap();
        snail_codec::parse_annex_b_access_units_for_codec::<1>(
            snail_codec::VideoCodec::Hevc,
            &au.bytes,
        )
        .expect("HEVC AU must start with AUD(35) and contain VCL slice");
        let has_hevc_nal = |nal: u8| {
            au.bytes
                .windows(4)
                .any(|w| w[..3] == [0, 0, 1] && ((w[3] >> 1) & 0x3f) == nal)
        };
        if seq == 1 || seq == 8 {
            assert_eq!(
                au.dependency,
                snail_codec::AccessUnitDependency::Independent
            );
            assert!(has_hevc_nal(32) && has_hevc_nal(33) && has_hevc_nal(34));
            assert!((has_hevc_nal(19) || has_hevc_nal(20)) && !has_hevc_nal(1));
            if seq == 1 {
                idr_len = au.bytes.len();
            }
        } else {
            assert_eq!(au.dependency, snail_codec::AccessUnitDependency::Reference);
            assert!(
                has_hevc_nal(1)
                    && !has_hevc_nal(19)
                    && !has_hevc_nal(20)
                    && !has_hevc_nal(32)
                    && !has_hevc_nal(33)
                    && !has_hevc_nal(34)
            );
            p_lens.push(au.bytes.len());
        }
        annexb.extend_from_slice(&au.bytes);
    }
    let avg_p = p_lens.iter().sum::<usize>() / p_lens.len();
    eprintln!(
        "Arc A750 HEVCMain test: idr_len={}B avg_p_len={}B ratio={:.1}%",
        idr_len,
        avg_p,
        (avg_p as f64 / idr_len as f64) * 100.0
    );
    assert!(
        avg_p < idr_len,
        "expected HEVC P-frames smaller than IDR: idr={idr_len} avg_p={avg_p}"
    );

    let mut child = Command::new("ffmpeg")
        .args([
            "-v", "error", "-xerror", "-f", "hevc", "-i", "pipe:0", "-f", "null", "-",
        ])
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ffmpeg must run");
    child.stdin.take().unwrap().write_all(&annexb).unwrap();
    let output = child.wait_with_output().unwrap();
    if !output.status.success() || !output.stderr.is_empty() {
        let mut trace = Command::new("ffmpeg")
            .args([
                "-hide_banner",
                "-f",
                "hevc",
                "-i",
                "pipe:0",
                "-c",
                "copy",
                "-bsf:v",
                "trace_headers",
                "-f",
                "null",
                "-",
            ])
            .stdin(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        trace.stdin.take().unwrap().write_all(&annexb).unwrap();
        let trace_out = trace.wait_with_output().unwrap();
        panic!(
            "ffmpeg rejected HEVC Main GOP bitstream:\n{}\n--- TRACE HEADERS ---\n{}",
            String::from_utf8_lossy(&output.stderr),
            String::from_utf8_lossy(&trace_out.stderr)
        );
    }
}

#[test]
fn zero_copy_nvenc_h264_and_hevc_read_last_luma_and_live_codec_switch() {
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264) {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open_nvenc(&gpu, crate::VaapiCodec::H264, 640, 360, 90, 8_000_000)
            .expect("NVENC H264 session opens");
    assert_eq!(session.backend_kind(), EncodeBackendKind::Nvenc);
    assert_eq!(session.profile_name(), "nvenc-h264-high");

    let left_rgba = solid_rgba(320, 360, [210, 40, 30, 255]);
    let right_rgba = solid_rgba(320, 360, [30, 120, 210, 255]);
    let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &left_rgba).unwrap();
    let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, 320, 360, &right_rgba).unwrap();
    let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
    let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
    session.register_image(&reg_l, fd_l).unwrap();
    session.register_image(&reg_r, fd_r).unwrap();

    let sub_l = SubmitEyeMsg {
        frame_id: 1,
        eye: 0,
        image_id: 1,
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        pose_sequence: 1,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let sub_r = SubmitEyeMsg {
        eye: 1,
        image_id: 2,
        ..sub_l
    };
    let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
    let au1 = session
        .compose_and_encode(&sub_l, &sub_r, None, None, FrameId::new(1), ts)
        .unwrap();
    verify_avc_bt709_vui(&au1, Duration::from_secs(5)).unwrap();

    // Luma readback used by SSW recorder must still return exact 640x360 Y bytes.
    let mut luma = Vec::new();
    assert_eq!(session.read_last_luma(&mut luma).unwrap(), (640, 360));
    assert_eq!(luma.len(), 640 * 360);

    // Live bitrate update without tearing down the session.
    session.set_bitrate_bps(12_000_000).unwrap();
    assert_eq!(session.bitrate_bps(), 12_000_000);
    let (au2, _) = session
        .compose_and_encode_composited_gop(
            Some(&sub_l),
            Some(&sub_r),
            None,
            None,
            FrameId::new(2),
            TimestampNs::new(ClockDomain::Pc, 2_000_000),
            &CompositorRenderParams {
                has_scene_eyes: true,
                ..CompositorRenderParams::default()
            },
            true,
            false,
        )
        .unwrap();
    assert_eq!(au2.dependency, snail_codec::AccessUnitDependency::Reference);

    // Live codec switch H.264 -> HEVC Main preserving registered eyes.
    if crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::Hevc) {
        session
            .reconfigure_with_codec(crate::VaapiCodec::Hevc, 960, 540, 72, 10_000_000)
            .unwrap();
        assert_eq!(session.codec(), crate::VaapiCodec::Hevc);
        assert_eq!(session.profile_name(), "nvenc-hevc-main");
        assert_eq!(session.registered_images(), 2);
        let au3 = session
            .compose_and_encode(
                &sub_l,
                &sub_r,
                None,
                None,
                FrameId::new(3),
                TimestampNs::new(ClockDomain::Pc, 3_000_000),
            )
            .unwrap();
        snail_codec::parse_annex_b_access_units_for_codec::<1>(
            snail_codec::VideoCodec::Hevc,
            &au3.bytes,
        )
        .expect("NVENC HEVC IDR must be AUD-delimited");
    }
}

#[test]
fn two_concurrent_nvenc_sessions_encode_shared_dmabuf_desktop() {
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !gpu.is_nvidia() || !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264) {
        return;
    }
    let mut main =
        ZeroCopyVideoSession::open_nvenc(&gpu, crate::VaapiCodec::H264, 1280, 720, 90, 20_000_000)
            .expect("main NVENC session opens");

    let gpu_layer = gpu.clone();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let res = ZeroCopyVideoSession::open_nvenc(
            &gpu_layer,
            crate::VaapiCodec::H264,
            640,
            360,
            45,
            30_000_000,
        );
        let _ = tx.send(res);
    });
    let mut layer = rx
        .recv()
        .expect("layer opener thread replies")
        .expect("second concurrent NVENC session opens on RTX 3060 Ti");

    let rgba = solid_rgba(640, 360, [40, 180, 240, 255]);
    let tex = ExportedDmaBufRgba::create_and_upload(&gpu, 640, 360, &rgba).unwrap();
    let (reg, fd_main) = tex.export_dmabuf(10).unwrap();
    let fd_layer = fd_main.try_clone().unwrap();
    main.register_image(&reg, fd_main).unwrap();
    layer.register_image(&reg, fd_layer).unwrap();

    let params = CompositorRenderParams {
        desktop: Some(DesktopCompose {
            image_id: 10,
            source_uv: [0.0, 0.0, 1.0, 1.0],
            cursor: None,
        }),
        ..CompositorRenderParams::default()
    };
    let (au, _) = layer
        .compose_and_encode_composited_gop(
            None,
            None,
            None,
            None,
            FrameId::new(1),
            TimestampNs::new(ClockDomain::Pc, 3_000_000),
            &params,
            true,
            true,
        )
        .expect("layer NVENC session encodes shared DMA-BUF IDR");
    assert_eq!(
        au.dependency,
        snail_codec::AccessUnitDependency::Independent
    );
    verify_avc_bt709_vui(&au, Duration::from_secs(5)).unwrap();
}

#[test]
fn nv12_padding_copies_replicate_bottom_and_right_edges_without_overlap() {
    // Exact multiple of 16 needs zero padding copies.
    assert!(nv12_plane_padding_copies(1920, 1088, 1920, 1088).is_empty());

    // 1920x1080 -> 1920x1088 Y plane: 8 bottom rows replicated from row 1079.
    let y_1080 = nv12_plane_padding_copies(1920, 1080, 1920, 1088);
    assert_eq!(y_1080.len(), 8);
    for (i, copy) in y_1080.iter().enumerate() {
        assert_eq!(
            copy.src_offset,
            vk::Offset3D {
                x: 0,
                y: 1079,
                z: 0
            }
        );
        assert_eq!(
            copy.dst_offset,
            vk::Offset3D {
                x: 0,
                y: 1080 + i as i32,
                z: 0,
            }
        );
        assert_eq!(
            copy.extent,
            vk::Extent3D {
                width: 1920,
                height: 1,
                depth: 1,
            }
        );
    }

    // 960x540 -> 960x544 UV plane: 4 bottom rows replicated from row 539.
    let uv_1080 = nv12_plane_padding_copies(960, 540, 960, 544);
    assert_eq!(uv_1080.len(), 4);
    assert_eq!(uv_1080[0].src_offset.y, 539);
    assert_eq!(uv_1080[3].dst_offset.y, 543);

    // Both width and height padding (e.g. 100x50 -> 102x52): 2 rows + 2 cols + 4 corner px.
    let both = nv12_plane_padding_copies(100, 50, 102, 52);
    assert_eq!(both.len(), 2 + 2 + 4);
    for copy in &both {
        assert!(copy.src_offset.x < 100 && copy.src_offset.y < 50);
        assert!(copy.dst_offset.x >= 100 || copy.dst_offset.y >= 50);
    }
}

#[test]
fn zero_copy_hevc_1080p_30mbps_cbr_greyscale_has_no_chroma_drift() {
    let node = std::path::Path::new("/dev/dri/renderD128");
    if !node.exists() || !crate::supports_vaapi_codec(node, crate::VaapiCodec::Hevc) {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    let Ok(mut session) = ZeroCopyVideoSession::open_with_codec(
        &gpu,
        node,
        crate::VaapiCodec::Hevc,
        1920,
        1080,
        90,
        30_000_000,
    ) else {
        return;
    };
    let eye_w = 960u32;
    let h = 1080u32;
    let w = eye_w * 2;
    let mut grey = vec![0u8; (eye_w * h * 4) as usize];
    let mut seed = 0x1234_5678u32;
    for px in grey.as_chunks_mut::<4>().0 {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let v = 32u8.wrapping_add(((seed >> 24) & 63) as u8);
        px[0] = v;
        px[1] = v;
        px[2] = v;
        px[3] = 255;
    }
    let tex_l = ExportedDmaBufRgba::create_and_upload(&gpu, eye_w, h, &grey).unwrap();
    let tex_r = ExportedDmaBufRgba::create_and_upload(&gpu, eye_w, h, &grey).unwrap();
    let (reg_l, fd_l) = tex_l.export_dmabuf(1).unwrap();
    let (reg_r, fd_r) = tex_r.export_dmabuf(2).unwrap();
    session.register_image(&reg_l, fd_l).unwrap();
    session.register_image(&reg_r, fd_r).unwrap();
    let sub_l = SubmitEyeMsg {
        frame_id: 1,
        eye: 0,
        image_id: 1,
        uv_bounds: [0.0, 0.0, 1.0, 1.0],
        pose_sequence: 1,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let sub_r = SubmitEyeMsg {
        eye: 1,
        image_id: 2,
        ..sub_l
    };
    let params = CompositorRenderParams {
        has_scene_eyes: true,
        ..CompositorRenderParams::default()
    };
    let mut bitstream = Vec::new();
    for f in 0u64..15 {
        let (au, _) = session
            .compose_and_encode_composited_gop(
                Some(&sub_l),
                Some(&sub_r),
                None,
                None,
                FrameId::new(f + 1),
                TimestampNs::new(ClockDomain::Pc, (f + 1) * 11_111_111),
                &params,
                true,
                f == 0,
            )
            .unwrap();
        bitstream.extend_from_slice(&au.bytes);
    }
    let h265_path =
        std::env::temp_dir().join(format!("snailxr_hevc_pad_test_{}.h265", std::process::id()));
    let yuv_path =
        std::env::temp_dir().join(format!("snailxr_hevc_pad_test_{}.yuv", std::process::id()));
    std::fs::write(&h265_path, &bitstream).unwrap();
    let decode = std::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-v",
            "error",
            "-f",
            "hevc",
            "-i",
            h265_path.to_str().unwrap(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "yuv420p",
            yuv_path.to_str().unwrap(),
        ])
        .output();
    let _ = std::fs::remove_file(&h265_path);
    let Ok(decode) = decode else {
        let _ = std::fs::remove_file(&yuv_path);
        return;
    };
    assert!(
        decode.status.success() && decode.stderr.is_empty(),
        "ffmpeg HEVC decode errors: {}",
        String::from_utf8_lossy(&decode.stderr)
    );
    let yuv = std::fs::read(&yuv_path).unwrap();
    let _ = std::fs::remove_file(&yuv_path);
    let y_bytes = (w * h) as usize;
    let uv_bytes = ((w / 2) * (h / 2)) as usize;
    let frame_bytes = y_bytes + 2 * uv_bytes;
    assert_eq!(yuv.len(), 15 * frame_bytes);
    for f in 0..15 {
        let base = f * frame_bytes;
        let u = &yuv[base + y_bytes..base + y_bytes + uv_bytes];
        let v = &yuv[base + y_bytes + uv_bytes..base + frame_bytes];
        let (u_min, u_max) = u
            .iter()
            .fold((255u8, 0u8), |(lo, hi), &b| (lo.min(b), hi.max(b)));
        let (v_min, v_max) = v
            .iter()
            .fold((255u8, 0u8), |(lo, hi), &b| (lo.min(b), hi.max(b)));
        assert!(
            u_min >= 126 && u_max <= 130 && v_min >= 126 && v_max <= 130,
            "frame {f} chroma drifted from neutral 128: U=[{u_min}..{u_max}] V=[{v_min}..{v_max}]"
        );
    }
}

/// P frames inherit the previous frame's entropy contexts, so decoding must
/// work both across the whole GOP and starting at a forced keyframe.
#[test]
fn zero_copy_av1_inherited_contexts_decode_and_recover_at_a_keyframe() {
    const FRAMES: u64 = 24;
    const RECOVERY: u64 = 12;
    let node = std::path::Path::new("/dev/dri/renderD128");
    if !node.exists() || !crate::supports_vaapi_codec(node, crate::VaapiCodec::Av1) {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    let (eye_w, h) = (640_u32, 720_u32);
    let Ok(mut session) = ZeroCopyVideoSession::open_with_codec(
        &gpu,
        node,
        crate::VaapiCodec::Av1,
        eye_w * 2,
        h,
        90,
        8_000_000,
    ) else {
        return;
    };
    // Two textured pictures, so that P frames carry real residuals.
    let texture = |shift: u32| {
        let mut rgba = vec![0_u8; (eye_w * h * 4) as usize];
        for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % eye_w + shift, i as u32 / eye_w);
            let grain = (x.wrapping_mul(7_919) ^ y.wrapping_mul(104_729)) >> 3 & 31;
            *px = [
                (x / 4 + grain) as u8,
                (y / 4 + grain) as u8,
                ((x + y) / 8 + grain) as u8,
                255,
            ];
        }
        ExportedDmaBufRgba::create_and_upload(&gpu, eye_w, h, &rgba).unwrap()
    };
    let textures = [texture(0), texture(6)];
    for (image_id, tex) in (1_u64..).zip(&textures) {
        let (reg, fd) = tex.export_dmabuf(image_id).unwrap();
        session.register_image(&reg, fd).unwrap();
    }
    let params = CompositorRenderParams {
        has_scene_eyes: true,
        ..CompositorRenderParams::default()
    };
    let mut units = Vec::new();
    for f in 0..FRAMES {
        let image_id = 1 + f % 2;
        let sub_l = SubmitEyeMsg {
            frame_id: f + 1,
            eye: 0,
            image_id,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: snail_local_ipc::JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: snail_local_ipc::ColorSpace::Auto,
        };
        let sub_r = SubmitEyeMsg { eye: 1, ..sub_l };
        let (au, _) = session
            .compose_and_encode_composited_gop(
                Some(&sub_l),
                Some(&sub_r),
                None,
                None,
                FrameId::new(f + 1),
                TimestampNs::new(ClockDomain::Pc, (f + 1) * 11_111_111),
                &params,
                true,
                f == 0 || f == RECOVERY,
            )
            .unwrap();
        units.push(au.bytes);
    }
    let p_sizes: Vec<usize> = units
        .iter()
        .enumerate()
        .filter(|(f, _)| *f != 0 && *f != RECOVERY as usize)
        .map(|(_, au)| au.len())
        .collect();
    eprintln!(
        "AV1 average P frame: {} bytes",
        p_sizes.iter().sum::<usize>() / p_sizes.len()
    );

    for (label, first) in [("whole", 0), ("recovered", RECOVERY as usize)] {
        let path = std::env::temp_dir().join(format!(
            "snailxr_av1_ref_{label}_{}.obu",
            std::process::id()
        ));
        // The stream carries no temporal delimiters; ffmpeg needs one per unit.
        let stream: Vec<u8> = units[first..]
            .iter()
            .flat_map(|au| [0x12_u8, 0x00].iter().chain(au.iter()).copied())
            .collect();
        std::fs::write(&path, stream).unwrap();
        let decode = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "obu", "-i"])
            .arg(&path)
            .args(["-f", "rawvideo", "-pix_fmt", "yuv420p", "-"])
            .output();
        let _ = std::fs::remove_file(&path);
        let Ok(decode) = decode else {
            return;
        };
        assert!(
            decode.status.success() && decode.stderr.is_empty(),
            "ffmpeg rejected the {label} AV1 stream: {}",
            String::from_utf8_lossy(&decode.stderr)
        );
        let frame_bytes = (eye_w * 2 * h * 3 / 2) as usize;
        assert_eq!(
            decode.stdout.len(),
            (FRAMES as usize - first) * frame_bytes,
            "{label} stream lost frames"
        );
    }
}

#[test]
fn zero_copy_failed_reconfigure_keeps_session_usable() {
    let render_node = "/dev/dri/renderD128";
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !supports_zero_copy_codec(render_node, crate::VaapiCodec::H264) {
        return;
    }
    let mut session =
        ZeroCopyVideoSession::open(&gpu, render_node, 640, 360, 72, 8_000_000).unwrap();
    if gpu.is_nvidia() && crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264) {
        assert_eq!(session.backend_kind(), EncodeBackendKind::Nvenc);
    }

    // Invalid 0x0, unaligned, and out-of-range dimensions must return Err without poisoning the session.
    assert!(session.reconfigure(0, 0, 72, 8_000_000).is_err());
    assert!(session.reconfigure(66, 64, 72, 8_000_000).is_err());
    assert!(session.reconfigure(65_534, 65_534, 72, 8_000_000).is_err());
    // 4-aligned huge extent exercises driver surface rejection & rollback on VA-API/NVENC.
    assert!(session.reconfigure(16_384, 16_384, 72, 8_000_000).is_err());
    assert_eq!(session.stream_extent(), (640, 360));

    let (au, _) = session
        .compose_and_encode_composited_timed(
            None,
            None,
            None,
            None,
            FrameId::new(1),
            TimestampNs::new(ClockDomain::Pc, 1_000_000),
            &CompositorRenderParams {
                has_scene_eyes: false,
                ..CompositorRenderParams::default()
            },
        )
        .expect("session must remain usable after failed reconfigure");
    assert!(!au.bytes.is_empty());
}

#[test]
fn only_a_unorm_texture_declared_linear_changes_its_transfer_curve() {
    for format in [
        vk::Format::R8G8B8A8_UNORM,
        vk::Format::B8G8R8A8_UNORM,
        vk::Format::A2B10G10R10_UNORM_PACK32,
        vk::Format::R8G8B8A8_SRGB,
        vk::Format::R16G16B16A16_SFLOAT,
    ] {
        let from_format = is_linear_format(format);
        assert_eq!(needs_oetf(format, ColorSpace::Auto), from_format);
        assert_eq!(needs_oetf(format, ColorSpace::Gamma), from_format);
        assert!(needs_oetf(format, ColorSpace::Linear));
    }
}

#[test]
fn eye_readback_roundtrips_srgb_crop_and_vflip() {
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    let mut pipeline = DynamicSbsNv12Pipeline::new(&gpu).unwrap();
    let w = 16_u32;
    let h = 16_u32;
    let mut left_px = vec![0_u8; (w * h * 4) as usize];
    let mut right_px = vec![0_u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            // Distinct left/right colors and top (y < 8) vs bottom (y >= 8) bands.
            left_px[idx..idx + 4].copy_from_slice(if y < 8 {
                &[220, 40, 20, 255]
            } else {
                &[30, 210, 40, 255]
            });
            right_px[idx..idx + 4].copy_from_slice(if y < 8 {
                &[20, 60, 230, 255]
            } else {
                &[200, 190, 30, 255]
            });
        }
    }
    let l_img = ExportedDmaBufRgba::create_and_upload_srgb(&gpu, w, h, &left_px).unwrap();
    let r_img = ExportedDmaBufRgba::create_and_upload_srgb(&gpu, w, h, &right_px).unwrap();
    let (l_reg, l_fd) = l_img.export_dmabuf(1).unwrap();
    let (r_reg, r_fd) = r_img.export_dmabuf(2).unwrap();
    pipeline.register_image(&l_reg, l_fd).unwrap();
    pipeline.register_image(&r_reg, r_fd).unwrap();

    // Dispatch a dummy composited encode? No: transition eye textures to GENERAL/SHADER_READ_ONLY
    // is already done by `ExportedDmaBufRgba::create_and_upload_srgb`.
    // Crop to central 8x8 and V-flip (`v0 = 0.75, v1 = 0.25`) so row 0 reads y > 8 (green/yellow).
    let mk_submit = |eye: u8, image_id: u64| SubmitEyeMsg {
        frame_id: 1,
        eye,
        image_id,
        uv_bounds: [0.25, 0.75, 0.75, 0.25],
        pose_sequence: 1,
        submitted_at_pc_ns: 1_000_000,
        has_acquire_sync_fd: false,
        render_work_ns: 0,
        deadline_missed: false,
        jitter_mode: snail_local_ipc::JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: snail_local_ipc::ColorSpace::Auto,
    };
    let l_sub = mk_submit(0, 1);
    let r_sub = mk_submit(1, 2);
    let mut sbs = Vec::new();
    let (ew, eh) = pipeline
        .read_submitted_eyes_rgb(&l_sub, &r_sub, &mut sbs)
        .unwrap();
    assert_eq!((ew, eh), (8, 8));
    assert_eq!(sbs.len(), 2 * 8 * 8 * 3);

    // Top row (y = 0) sampled near v = 0.75 (bottom half of source -> green left, yellow right).
    let row0_left = &sbs[0..3];
    let row0_right = &sbs[8 * 3..8 * 3 + 3];
    assert!(
        (i16::from(row0_left[0]) - 30).abs() <= 2
            && (i16::from(row0_left[1]) - 210).abs() <= 2
            && (i16::from(row0_left[2]) - 40).abs() <= 2,
        "unexpected V-flipped left top row: {row0_left:?}"
    );
    assert!(
        (i16::from(row0_right[0]) - 200).abs() <= 2
            && (i16::from(row0_right[1]) - 190).abs() <= 2
            && (i16::from(row0_right[2]) - 30).abs() <= 2,
        "unexpected V-flipped right top row: {row0_right:?}"
    );

    // Bottom row (y = 7) sampled near v = 0.25 (top half of source -> red left, blue right).
    let row7_off = 7 * 2 * 8 * 3;
    let row7_left = &sbs[row7_off..row7_off + 3];
    let row7_right = &sbs[row7_off + 8 * 3..row7_off + 8 * 3 + 3];
    assert!(
        (i16::from(row7_left[0]) - 220).abs() <= 2
            && (i16::from(row7_left[1]) - 40).abs() <= 2
            && (i16::from(row7_left[2]) - 20).abs() <= 2,
        "unexpected V-flipped left bottom row: {row7_left:?}"
    );
    assert!(
        (i16::from(row7_right[0]) - 20).abs() <= 2
            && (i16::from(row7_right[1]) - 60).abs() <= 2
            && (i16::from(row7_right[2]) - 230).abs() <= 2,
        "unexpected V-flipped right bottom row: {row7_right:?}"
    );
}

/// E4: with a reference history, a loss the encoder hears of within eight
/// frames costs a P frame. Later, or without the history, a keyframe.
#[test]
fn av1_recovers_from_a_loss_with_a_p_frame() {
    let node = Path::new(crate::DEFAULT_RENDER_NODE);
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(node, crate::VaapiCodec::Av1) {
        return;
    }
    let (w, h) = (640_u32, 360_u32);
    let eye: Vec<u8> = (0..w / 2 * h)
        .flat_map(|i| [(i % 251) as u8, (i / 640) as u8, (i % 83) as u8, 255])
        .collect();
    for ref_history in [0, 1] {
        let tuning = crate::VaapiTuning {
            ref_history,
            ..crate::VaapiTuning::default()
        };
        let codec = crate::VaapiCodec::Av1;
        let mut session =
            ZeroCopyVideoSession::open_vaapi_tuned(&gpu, node, codec, w, h, 72, 8_000_000, tuning)
                .unwrap();
        let picture = ExportedDmaBufRgba::create_and_upload(&gpu, w / 2, h, &eye).unwrap();
        let (register, fd) = picture.export_dmabuf(1).unwrap();
        session.register_image(&register, fd).unwrap();
        assert!(
            !session.recover_from(FrameId::new(1)),
            "nothing encoded yet"
        );
        for seq in 1..=40_u64 {
            // (last good frame, whether the encoder still has something)
            let loss = match seq {
                10 => Some((7, true)),
                // 8 and 9 came after that loss: it must go back to 7.
                12 => Some((9, true)),
                30 => Some((22, true)),
                40 => Some((31, false)),
                _ => None,
            };
            let recovered = loss.map(|(good, kept)| {
                let recovered = session.recover_from(FrameId::new(good));
                assert_eq!(recovered, kept && ref_history == 1, "frame {seq}");
                recovered
            });
            let left = SubmitEyeMsg {
                frame_id: seq,
                eye: 0,
                image_id: 1,
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let right = SubmitEyeMsg { eye: 1, ..left };
            let force_idr = recovered == Some(false);
            let (au, _) = session
                .compose_and_encode_composited_gop(
                    Some(&left),
                    Some(&right),
                    None,
                    None,
                    FrameId::new(seq),
                    TimestampNs::new(ClockDomain::Pc, seq * 13_888_888),
                    &CompositorRenderParams {
                        has_scene_eyes: true,
                        ..CompositorRenderParams::default()
                    },
                    true,
                    force_idr,
                )
                .unwrap();
            let keyframe = au.dependency == snail_codec::AccessUnitDependency::Independent;
            assert_eq!(keyframe, seq == 1 || force_idr, "frame {seq}");
            snail_codec::validate_access_unit(snail_codec::VideoCodec::Av1, keyframe, &au.bytes)
                .unwrap_or_else(|error| panic!("frame {seq}: {error}"));
        }
    }
}

/// A game's six-face sky shows each picture where OpenVR says, upright and not mirrored, with no
/// floor grid over it, and hides the scene once the game fades to it.
#[test]
fn six_face_sky_is_upright_in_openvr_order_and_replaces_the_grid() {
    let render_node = Path::new("/dev/dri/renderD128");
    if !render_node.exists() {
        return;
    }
    let Ok(gpu) = GpuDevice::create_external() else {
        return;
    };
    if !crate::supports_vaapi_codec(render_node, crate::VaapiCodec::H264)
        && !crate::supports_nvenc_codec(&gpu, crate::VaapiCodec::H264)
    {
        return;
    }
    let (w, h) = (640_u32, 320_u32);
    let mut session = ZeroCopyVideoSession::open(&gpu, render_node, w, h, 72, 4_000_000).unwrap();

    // Quadrants as the viewer sees them; the first row of memory is the bottom of the picture.
    let (top_left, top_right, bottom_left, bottom_right) = (150_u8, 220_u8, 40_u8, 90_u8);
    let marked: Vec<u8> = (0..64 * 64)
        .flat_map(|i| {
            let (left, bottom) = (i % 64 < 32, i / 64 < 32);
            let v = match (left, bottom) {
                (true, false) => top_left,
                (false, false) => top_right,
                (true, true) => bottom_left,
                (false, true) => bottom_right,
            };
            [v, v, v, 255]
        })
        .collect();
    let plain = solid_rgba(64, 64, [0, 0, 0, 255]);
    let scene = solid_rgba(64, 64, [255, 255, 255, 255]);
    let id = |n: u64| 0x8000_0000_0000_0000_u64 | n;
    session.upload_raw_rgba(id(1), 64, 64, &marked).unwrap();
    for face in 0..6 {
        session
            .upload_raw_rgba(id(10 + face), 64, 64, &plain)
            .unwrap();
    }
    session.upload_raw_rgba(id(2), 64, 64, &scene).unwrap();

    let s = std::f32::consts::FRAC_1_SQRT_2;
    let views: [(&str, [f32; 4]); 6] = [
        ("front", [0.0, 0.0, 0.0, 1.0]),
        ("back", [0.0, 1.0, 0.0, 0.0]),
        ("left", [0.0, s, 0.0, s]),
        ("right", [0.0, -s, 0.0, s]),
        ("top", [s, 0.0, 0.0, s]),
        ("bottom", [-s, 0.0, 0.0, s]),
    ];
    let mut frame = 0;
    for (face, (name, hmd_quat)) in views.into_iter().enumerate() {
        for with_scene in [false, true] {
            frame += 1;
            let mut skybox_image_ids: [u64; 6] = std::array::from_fn(|i| id(10 + i as u64));
            skybox_image_ids[face] = id(1);
            let params = CompositorRenderParams {
                has_scene_eyes: with_scene,
                grid_alpha: 1.0,
                skybox_image_ids,
                skybox_count: 6,
                hmd_quat,
                left_fov_tan: [-0.9, 0.9, 0.9, -0.9],
                right_fov_tan: [-0.9, 0.9, 0.9, -0.9],
                ..CompositorRenderParams::default()
            };
            let eye = |eye| SubmitEyeMsg {
                frame_id: frame,
                eye,
                image_id: id(2),
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 1_000_000,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let (l, r) = (eye(0), eye(1));
            session
                .compose_and_encode_composited_timed(
                    with_scene.then_some(&l),
                    with_scene.then_some(&r),
                    None,
                    None,
                    FrameId::new(frame),
                    TimestampNs::new(ClockDomain::Pc, 4_000_000 + frame),
                    &params,
                )
                .unwrap();
            let mut luma = Vec::new();
            let (lw, lh) = session.read_last_luma(&mut luma).unwrap();
            let at = |x: f32, y: f32| {
                let (x, y) = ((x * lw as f32 * 0.5) as u32, (y * lh as f32) as u32);
                luma[(y * lw + x) as usize]
            };
            let seen = [
                at(0.25, 0.25),
                at(0.75, 0.25),
                at(0.25, 0.75),
                at(0.75, 0.75),
            ];
            // Limited-range luma of a grey.
            let want = [top_left, top_right, bottom_left, bottom_right]
                .map(|v| (16.0 + f32::from(v) * 219.0 / 255.0).round() as u8);
            assert!(
                seen.iter().zip(want).all(|(s, w)| s.abs_diff(w) <= 3),
                "{name} (scene submitted: {with_scene}): saw {seen:?}, want {want:?}"
            );
        }
    }
}
