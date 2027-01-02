use std::os::fd::OwnedFd;
use std::time::Duration;

use snail_local_ipc::{
    ColorSpace, JitterMode, OverlayLayerMsg, SubmitEyeMsg, MAX_COMPOSITOR_OVERLAY_SLOTS,
    OVERLAY_TRANSFORM_ABSOLUTE_SEATED, OVERLAY_TRANSFORM_ABSOLUTE_STANDING,
    OVERLAY_TRANSFORM_HEAD_RELATIVE, OVERLAY_TRANSFORM_LEFT_CONTROLLER,
    OVERLAY_TRANSFORM_RIGHT_CONTROLLER,
};

use super::*;

pub(super) unsafe extern "system" fn wait_frame(
    handle: xr::Session,
    info: *const xr::FrameWaitInfo,
    output: *mut xr::FrameState,
) -> xr::Result {
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if !info.is_null() {
        // SAFETY: nonnull optional wait input points to an initialized structure.
        let info = unsafe { &*info };
        if info.ty != xr::FrameWaitInfo::TYPE {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
    }
    // SAFETY: output storage is valid for this entire synchronous call.
    let output = unsafe { &mut *output };
    if output.ty != xr::FrameState::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    // Per OpenXR §10.3: pipelining `xrWaitFrame` while a prior frame is between
    // `xrBeginFrame` and `xrEndFrame` is valid. Only block if another `xrWaitFrame`
    // is already sleeping or has not yet been consumed by `xrBeginFrame`.
    loop {
        let session = xr_try!(state.session(handle));
        if !session.running {
            return xr::Result::ERROR_SESSION_NOT_RUNNING;
        }
        if !session.frame_waiting && !session.frame_waited {
            break;
        }
        state = xr_try!(wait_frame_state_timeout(state, Duration::from_millis(50)));
    }
    let session = xr_try!(state.session(handle));
    let (period, refresh_period_ns, pace_divisor) =
        if session.ipc.has_frame_sink() || session.ipc.feedback().has_live_feedback() {
            let (refresh_ns, divisor) = session.ipc.feedback().refresh_period_and_divisor();
            let period = session
                .ipc
                .feedback()
                .display_period_ns()
                .clamp(2_000_000, 100_000_000);
            (period, refresh_ns, divisor)
        } else {
            (PERIOD, PERIOD as u64, 1)
        };
    let previous = session.last_prediction;
    let clock_u64 = xr_try!(now()).as_nanos();
    let clock = xr_try!(i64::try_from(clock_u64).map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
    let (phase_sync_enabled, vsync_anchor, pipeline_tail_ns, mapping_unc_ns, margin_ns) =
        session.ipc.feedback().phase_sync_state();
    let sleep_ns = if phase_sync_enabled && vsync_anchor.is_some() {
        if pipeline_tail_ns > 0 {
            session.phase_pacer.observe_pipeline_tail(pipeline_tail_ns);
        }
        let decision = session.phase_pacer.plan_wake(snail_timing::PhaseSyncInput {
            now_pc_ns: clock_u64,
            refresh_period_ns,
            pace_divisor,
            phase_sync_enabled,
            pick_anchor_pc_ns: vsync_anchor,
            mapping_uncertainty_ns: mapping_unc_ns,
            safety_margin_override_ns: margin_ns,
        });
        i64::try_from(decision.sleep_ns)
            .unwrap_or(period)
            .min(period)
    } else {
        let delay = previous.saturating_sub(clock).max(0);
        if delay > 1_000_000_000 {
            return xr::Result::ERROR_RUNTIME_FAILURE;
        }
        delay.min(period)
    };
    session.frame_waiting = true;
    drop(state);
    // WaitFrame is the sole intentional pacer. Neither provider state nor GPU
    // queue mutex is held while sleeping; submission/encoding never waits here.
    if sleep_ns > 0 {
        std::thread::sleep(Duration::from_nanos(sleep_ns as u64));
    }
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    session.frame_waiting = false;
    if !session.running {
        notify_frame_state();
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    let wake_u64 = xr_try!(now()).as_nanos();
    session.phase_pacer.record_wake(wake_u64);
    let clock = xr_try!(i64::try_from(wake_u64).map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE));
    let prediction = xr_try!(clock
        .checked_add(period)
        .map(|value| value.max(previous.saturating_add(period)))
        .ok_or(xr::Result::ERROR_RUNTIME_FAILURE));
    session.last_prediction = prediction;
    session.frame_waited = true;
    notify_frame_state();
    output.predicted_display_time = xr::Time::from_nanos(prediction);
    output.predicted_display_period = xr::Duration::from_nanos(period);
    output.should_render =
        if session.has_render_backing() && session.lifecycle == xr::SessionState::FOCUSED {
            xr::TRUE
        } else {
            xr::FALSE
        };
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn begin_frame(
    handle: xr::Session,
    info: *const xr::FrameBeginInfo,
) -> xr::Result {
    if !info.is_null() {
        // SAFETY: nonnull optional begin input points to initialized storage.
        let info = unsafe { &*info };
        if info.ty != xr::FrameBeginInfo::TYPE {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
    }
    let begin_ns = i64::try_from(xr_try!(now()).as_nanos()).unwrap_or(0);
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if !session.frame_waited {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    session.frame_waited = false;
    let discarded = session.frame_begun;
    session.frame_begun = true;
    session.frame_begin_ns = begin_ns;
    notify_frame_state();
    if discarded {
        xr::Result::FRAME_DISCARDED
    } else {
        xr::Result::SUCCESS
    }
}

fn fov_valid(fov: xr::Fovf) -> bool {
    [
        fov.angle_left,
        fov.angle_right,
        fov.angle_up,
        fov.angle_down,
    ]
    .iter()
    .all(|value| value.is_finite() && value.abs() < std::f32::consts::FRAC_PI_2)
        && fov.angle_left < fov.angle_right
        && fov.angle_down < fov.angle_up
}

#[derive(Clone, Copy)]
struct ValidatedEye {
    chain_idx: usize,
    image_idx: usize,
    array_index: u32,
    uv_bounds: [f32; 4],
    rect: xr::Rect2Di,
}

#[derive(Clone, Copy)]
struct ValidatedQuadLayer {
    slot: u8,
    chain_idx: usize,
    image_idx: usize,
    array_index: u32,
    transform_mode: u8,
    sort_order: u32,
    width_meters: f32,
    texel_aspect: f32,
    uv_bounds: [f32; 4],
    position: [f32; 3],
    orientation: [f32; 4],
}

struct ExtractedLayers {
    projection: Option<[ValidatedEye; 2]>,
    depth_views: u64,
    quads: Vec<ValidatedQuadLayer>,
}

fn validate_sub_image(
    session: &SessionData,
    sub: xr::SwapchainSubImage,
    expect_depth: Option<bool>,
) -> Result<(usize, usize, [f32; 4]), xr::Result> {
    let chain_idx = session
        .swapchains
        .iter()
        .position(|c| {
            c.as_ref()
                .is_some_and(|c| c.handle == sub.swapchain.into_raw())
        })
        .ok_or(xr::Result::ERROR_HANDLE_INVALID)?;
    let chain = session.swapchains[chain_idx]
        .as_ref()
        .ok_or(xr::Result::ERROR_HANDLE_INVALID)?;
    if let Some(expected_depth) = expect_depth {
        if chain.is_depth != expected_depth {
            return Err(xr::Result::ERROR_LAYER_INVALID);
        }
    }
    let image_idx = chain
        .order
        .submitted_image()
        .ok_or(xr::Result::ERROR_CALL_ORDER_INVALID)?;
    let r = sub.image_rect;
    if sub.image_array_index >= chain.array_size
        || r.offset.x < 0
        || r.offset.y < 0
        || r.extent.width <= 0
        || r.extent.height <= 0
        || r.offset.x.saturating_add(r.extent.width) > chain.width as i32
        || r.offset.y.saturating_add(r.extent.height) > chain.height as i32
    {
        return Err(xr::Result::ERROR_SWAPCHAIN_RECT_INVALID);
    }
    let w = chain.width as f32;
    let h = chain.height as f32;
    let uv_bounds = [
        r.offset.x as f32 / w,
        r.offset.y as f32 / h,
        (r.offset.x + r.extent.width) as f32 / w,
        (r.offset.y + r.extent.height) as f32 / h,
    ];
    Ok((chain_idx, image_idx, uv_bounds))
}

unsafe fn validate_depth_chain(
    session: &SessionData,
    mut next: *const std::ffi::c_void,
) -> Result<bool, xr::Result> {
    let mut found_depth = false;
    for _ in 0..8 {
        if next.is_null() {
            break;
        }
        // SAFETY: OpenXR `next` chain nodes begin with `XrBaseInStructure`.
        let header = unsafe { &*next.cast::<xr::BaseInStructure>() };
        if header.ty == xr::CompositionLayerDepthInfoKHR::TYPE {
            // SAFETY: checked `COMPOSITION_LAYER_DEPTH_INFO_KHR` structure type.
            let depth = unsafe { &*next.cast::<xr::CompositionLayerDepthInfoKHR>() };
            validate_sub_image(session, depth.sub_image, Some(true))?;
            if !depth.min_depth.is_finite()
                || !depth.max_depth.is_finite()
                || depth.min_depth < 0.0
                || depth.max_depth > 1.0
                || depth.min_depth > depth.max_depth
                || !depth.near_z.is_finite()
                || !depth.far_z.is_finite()
                || depth.near_z <= 0.0
                || depth.far_z <= 0.0
                || (depth.near_z - depth.far_z).abs() <= f32::EPSILON
            {
                return Err(xr::Result::ERROR_LAYER_INVALID);
            }
            found_depth = true;
        }
        next = header.next.cast();
    }
    Ok(found_depth)
}

fn quad_space_transform(
    actions: &ActionRegistry,
    space: AnySpace,
    quad_pose: xr::Posef,
) -> Result<(u8, [f32; 3], [f32; 4]), xr::Result> {
    let local_xf = RigidTransform::new(
        [
            quad_pose.position.x,
            quad_pose.position.y,
            quad_pose.position.z,
        ],
        [
            quad_pose.orientation.x,
            quad_pose.orientation.y,
            quad_pose.orientation.z,
            quad_pose.orientation.w,
        ],
    )
    .map_err(|_| xr::Result::ERROR_POSE_INVALID)?;

    let (mode, base_xf) = match space {
        AnySpace::Reference(ref_space) => {
            let mode = match ref_space.kind {
                xr::ReferenceSpaceType::STAGE | xr::ReferenceSpaceType::LOCAL_FLOOR => {
                    OVERLAY_TRANSFORM_ABSOLUTE_STANDING
                }
                xr::ReferenceSpaceType::LOCAL => OVERLAY_TRANSFORM_ABSOLUTE_SEATED,
                xr::ReferenceSpaceType::VIEW => OVERLAY_TRANSFORM_HEAD_RELATIVE,
                _ => return Err(xr::Result::ERROR_LAYER_INVALID),
            };
            (mode, ref_space.pose_in_reference_space)
        }
        AnySpace::Action(action_space) => {
            let is_right = actions
                .paths
                .resolve(action_space.subaction_path)
                .is_some_and(|p| p.contains("right"));
            let mode = if is_right {
                OVERLAY_TRANSFORM_RIGHT_CONTROLLER
            } else {
                OVERLAY_TRANSFORM_LEFT_CONTROLLER
            };
            (mode, action_space.pose_in_action_space)
        }
    };

    let composed = base_xf
        .compose(local_xf)
        .map_err(|_| xr::Result::ERROR_POSE_INVALID)?
        .to_pose()
        .map_err(|_| xr::Result::ERROR_POSE_INVALID)?;
    Ok((mode, composed.position, composed.orientation))
}

unsafe fn extract_composition_layers(
    session: &SessionData,
    actions: &ActionRegistry,
    depth_enabled: bool,
    info: &xr::FrameEndInfo,
) -> Result<ExtractedLayers, xr::Result> {
    if info.layers.is_null() {
        return Err(xr::Result::ERROR_LAYER_INVALID);
    }
    let mut projection_layer: Option<&xr::CompositionLayerProjection> = None;
    let mut quads: Vec<ValidatedQuadLayer> = Vec::new();
    for i in 0..info.layer_count as usize {
        // SAFETY: caller guarantees `layer_count` readable layer header pointers.
        let header_ptr = unsafe { *info.layers.add(i) };
        if header_ptr.is_null() {
            return Err(xr::Result::ERROR_LAYER_INVALID);
        }
        // SAFETY: every OpenXR composition layer starts with `XrCompositionLayerBaseHeader`.
        let header = unsafe { &*header_ptr };
        if header.ty == xr::CompositionLayerProjection::TYPE && projection_layer.is_none() {
            resolve_any_space(session, header.space)?;
            // SAFETY: checked `COMPOSITION_LAYER_PROJECTION` type tag.
            projection_layer =
                Some(unsafe { &*header_ptr.cast::<xr::CompositionLayerProjection>() });
        } else if header.ty == xr::CompositionLayerQuad::TYPE {
            let space = resolve_any_space(session, header.space)?;
            // SAFETY: checked `COMPOSITION_LAYER_QUAD` type tag.
            let quad = unsafe { &*header_ptr.cast::<xr::CompositionLayerQuad>() };
            if !valid_pose(quad.pose)
                || !quad.size.width.is_finite()
                || !quad.size.height.is_finite()
                || quad.size.width <= 0.0
                || quad.size.height <= 0.0
            {
                return Err(xr::Result::ERROR_LAYER_INVALID);
            }
            let (chain_idx, image_idx, uv_bounds) =
                validate_sub_image(session, quad.sub_image, Some(false))?;
            if quads.len() < MAX_COMPOSITOR_OVERLAY_SLOTS {
                let (transform_mode, position, orientation) =
                    quad_space_transform(actions, space, quad.pose)?;
                let texel_aspect = (quad.size.height / quad.size.width).clamp(0.05, 20.0);
                quads.push(ValidatedQuadLayer {
                    slot: quads.len() as u8,
                    chain_idx,
                    image_idx,
                    array_index: quad.sub_image.image_array_index,
                    transform_mode,
                    sort_order: i as u32,
                    width_meters: quad.size.width,
                    texel_aspect,
                    uv_bounds,
                    position,
                    orientation,
                });
            }
        }
    }

    let mut depth_views = 0_u64;
    let projection = if let Some(layer) = projection_layer {
        if layer.view_count != 2 || layer.views.is_null() {
            return Err(xr::Result::ERROR_LAYER_INVALID);
        }
        let mut eyes: [Option<ValidatedEye>; 2] = [None, None];
        for (eye_i, slot) in eyes.iter_mut().enumerate() {
            // SAFETY: checked `view_count == 2` guarantees two initialized views.
            let view = unsafe { &*layer.views.add(eye_i) };
            if view.ty != xr::CompositionLayerProjectionView::TYPE
                || !valid_pose(view.pose)
                || !fov_valid(view.fov)
            {
                return Err(xr::Result::ERROR_LAYER_INVALID);
            }
            let (chain_idx, image_idx, uv_bounds) =
                validate_sub_image(session, view.sub_image, Some(false))?;
            if depth_enabled && !view.next.is_null() {
                // SAFETY: `view.next` is an OpenXR extension chain.
                if unsafe { validate_depth_chain(session, view.next) }? {
                    depth_views = depth_views.saturating_add(1);
                }
            }
            *slot = Some(ValidatedEye {
                chain_idx,
                image_idx,
                array_index: view.sub_image.image_array_index,
                uv_bounds,
                rect: view.sub_image.image_rect,
            });
        }
        let [Some(left), Some(right)] = eyes else {
            return Err(xr::Result::ERROR_LAYER_INVALID);
        };
        if left.chain_idx == right.chain_idx
            && left.image_idx == right.image_idx
            && left.array_index == right.array_index
            && left.rect.offset.x == right.rect.offset.x
            && left.rect.offset.y == right.rect.offset.y
            && left.rect.extent.width == right.rect.extent.width
            && left.rect.extent.height == right.rect.extent.height
        {
            return Err(xr::Result::ERROR_LAYER_INVALID);
        }
        Some([left, right])
    } else {
        None
    };

    Ok(ExtractedLayers {
        projection,
        depth_views,
        quads,
    })
}

fn submit_ipc_eye(
    session: &mut SessionData,
    eye_idx: u8,
    eye: ValidatedEye,
    frame_id: u64,
    submitted_at_pc_ns: i64,
    render_work_ns: u64,
) -> Result<bool, xr::Result> {
    if !session.ipc.has_frame_sink() {
        return Ok(false);
    }
    let pose_sequence = session.last_live_pose_seq;

    // Extract image metadata without holding conflicting borrows across `vk_export` and `swapchains`.
    enum Action {
        Direct {
            image_id: u64,
            sync_fd: Option<OwnedFd>,
        },
        Copy {
            src_image: vk::Image,
            width: u32,
            height: u32,
            sample_count: u32,
            format: vk::Format,
        },
        Virtual {
            image_id: u64,
        },
        None,
    }

    let action = {
        let Some(chain) = session.swapchains[eye.chain_idx].as_ref() else {
            return Err(xr::Result::ERROR_HANDLE_INVALID);
        };
        match &chain.backing {
            SwapchainBacking::DirectDmabuf { images } => {
                let img = &images[eye.image_idx];
                let sync_fd = if let Some(vk_ctx) = session.vk_export.as_ref() {
                    vk_ctx.export_direct_dmabuf_sync(img).map_err(|e| {
                        eprintln!("snail-openxr-provider: export_direct_dmabuf_sync failed: {e}");
                        xr::Result::ERROR_RUNTIME_FAILURE
                    })?
                } else {
                    None
                };
                Action::Direct {
                    image_id: img.image_id,
                    sync_fd,
                }
            }
            SwapchainBacking::VulkanStandard { images } => Action::Copy {
                src_image: images[eye.image_idx].0,
                width: chain.width,
                height: chain.height,
                sample_count: chain.sample_count,
                format: chain.vk_format,
            },
            SwapchainBacking::OpenGl { images } => Action::Virtual {
                image_id: images[eye.image_idx].image_id,
            },
            SwapchainBacking::Virtual { images } => Action::Virtual {
                image_id: images[eye.image_idx].image_id,
            },
            SwapchainBacking::LabGpu { .. } => Action::None,
        }
    };

    let (image_id, acquire_sync_fd) = match action {
        Action::Direct { image_id, sync_fd } => (image_id, sync_fd),
        Action::Virtual { image_id } => (image_id, None),
        Action::Copy {
            src_image,
            width,
            height,
            sample_count,
            format,
        } => {
            let next_id = session.next_ipc_image_id.max(1);
            let mut allocated = false;
            let outcome = {
                let Some(vk_ctx) = session.vk_export.as_mut() else {
                    return Ok(false);
                };
                vk_ctx
                    .export_copy_layer(
                        eye_idx,
                        src_image,
                        eye.array_index,
                        width,
                        height,
                        sample_count,
                        format,
                        || {
                            allocated = true;
                            next_id
                        },
                    )
                    .map_err(|e| {
                        eprintln!("snail-openxr-provider: export_copy_layer failed: {e}");
                        xr::Result::ERROR_RUNTIME_FAILURE
                    })?
            };
            if allocated {
                session.next_ipc_image_id = next_id.checked_add(1).unwrap_or(1);
            }
            for unreg in outcome.unregisters {
                session
                    .ipc
                    .enqueue_frame(FrameWorkItem::UnregisterImage(unreg));
            }
            if let Some((msg, dmabuf_fd)) = outcome.register {
                session
                    .ipc
                    .enqueue_frame(FrameWorkItem::RegisterImage { msg, dmabuf_fd });
            }
            (outcome.image_id, outcome.sync_fd)
        }
        Action::None => return Ok(false),
    };

    if image_id == 0 {
        return Ok(false);
    }

    let msg = SubmitEyeMsg {
        frame_id,
        eye: eye_idx,
        image_id,
        uv_bounds: eye.uv_bounds,
        pose_sequence,
        submitted_at_pc_ns,
        has_acquire_sync_fd: acquire_sync_fd.is_some(),
        render_work_ns,
        deadline_missed: false,
        jitter_mode: JitterMode::Off,
        jitter_data: [0.0; 4],
        color_space: ColorSpace::Auto,
    };
    Ok(session.ipc.enqueue_frame(FrameWorkItem::SubmitEye {
        msg,
        acquire_sync_fd,
    }))
}

fn submit_ipc_quad_layers(
    session: &mut SessionData,
    quads: &[ValidatedQuadLayer],
) -> Result<u64, xr::Result> {
    if !session.ipc.has_frame_sink() {
        return Ok(0);
    }
    let mut new_active = [false; MAX_COMPOSITOR_OVERLAY_SLOTS];
    let mut submitted = 0_u64;

    for quad in quads {
        let slot_idx = usize::from(quad.slot);
        if slot_idx >= MAX_COMPOSITOR_OVERLAY_SLOTS {
            continue;
        }
        enum QuadAction {
            Direct {
                image_id: u64,
            },
            Copy {
                src_image: vk::Image,
                width: u32,
                height: u32,
                sample_count: u32,
                format: vk::Format,
            },
            None,
        }
        let action = {
            let Some(chain) = session.swapchains[quad.chain_idx].as_ref() else {
                return Err(xr::Result::ERROR_HANDLE_INVALID);
            };
            match &chain.backing {
                SwapchainBacking::DirectDmabuf { images } => QuadAction::Direct {
                    image_id: images[quad.image_idx].image_id,
                },
                SwapchainBacking::OpenGl { images } => QuadAction::Direct {
                    image_id: images[quad.image_idx].image_id,
                },
                SwapchainBacking::Virtual { images } => QuadAction::Direct {
                    image_id: images[quad.image_idx].image_id,
                },
                SwapchainBacking::VulkanStandard { images } => QuadAction::Copy {
                    src_image: images[quad.image_idx].0,
                    width: chain.width,
                    height: chain.height,
                    sample_count: chain.sample_count,
                    format: chain.vk_format,
                },
                SwapchainBacking::LabGpu { .. } => QuadAction::None,
            }
        };

        let image_id = match action {
            QuadAction::Direct { image_id } => image_id,
            QuadAction::Copy {
                src_image,
                width,
                height,
                sample_count,
                format,
            } => {
                let next_id = session.next_ipc_image_id.max(1);
                let mut allocated = false;
                let outcome = {
                    let Some(vk_ctx) = session.vk_export.as_mut() else {
                        continue;
                    };
                    vk_ctx
                        .export_copy_layer(
                            2 + quad.slot,
                            src_image,
                            quad.array_index,
                            width,
                            height,
                            sample_count,
                            format,
                            || {
                                allocated = true;
                                next_id
                            },
                        )
                        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)?
                };
                if allocated {
                    session.next_ipc_image_id = next_id.checked_add(1).unwrap_or(1);
                }
                for unreg in outcome.unregisters {
                    session
                        .ipc
                        .enqueue_frame(FrameWorkItem::UnregisterImage(unreg));
                }
                if let Some((msg, dmabuf_fd)) = outcome.register {
                    session
                        .ipc
                        .enqueue_frame(FrameWorkItem::RegisterImage { msg, dmabuf_fd });
                }
                outcome.image_id
            }
            QuadAction::None => 0,
        };

        if image_id == 0 {
            continue;
        }
        let msg = OverlayLayerMsg {
            slot: quad.slot,
            visible: true,
            transform_mode: quad.transform_mode,
            image_id,
            sort_order: quad.sort_order,
            width_meters: quad.width_meters,
            color_rgba: [1.0, 1.0, 1.0, 1.0],
            uv_bounds: quad.uv_bounds,
            position: quad.position,
            orientation: quad.orientation,
            texel_aspect: quad.texel_aspect,
            flags: 0,
        };
        if session.ipc.enqueue_frame(FrameWorkItem::OverlayLayer(msg)) {
            new_active[slot_idx] = true;
            submitted = submitted.saturating_add(1);
        }
    }

    // Clear any previously active overlay slots not present in this frame.
    for (slot_idx, (&was_active, &is_active)) in session
        .active_overlay_slots
        .iter()
        .zip(new_active.iter())
        .enumerate()
    {
        if was_active && !is_active {
            let clear = OverlayLayerMsg {
                slot: slot_idx as u8,
                visible: false,
                transform_mode: OVERLAY_TRANSFORM_ABSOLUTE_STANDING,
                image_id: 0,
                sort_order: 0,
                width_meters: 1.0,
                color_rgba: [1.0; 4],
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                position: [0.0; 3],
                orientation: [0.0, 0.0, 0.0, 1.0],
                texel_aspect: 1.0,
                flags: 0,
            };
            session
                .ipc
                .enqueue_frame(FrameWorkItem::OverlayLayer(clear));
        }
    }
    session.active_overlay_slots = new_active;
    Ok(submitted)
}

pub(super) unsafe extern "system" fn end_frame(
    handle: xr::Session,
    info: *const xr::FrameEndInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: initialized frame-end input remains readable throughout this call.
    let info = unsafe { &*info };
    if info.ty != xr::FrameEndInfo::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if info.display_time.as_nanos() <= 0 {
        return xr::Result::ERROR_TIME_INVALID;
    }
    if info.environment_blend_mode != xr::EnvironmentBlendMode::OPAQUE {
        return xr::Result::ERROR_ENVIRONMENT_BLEND_MODE_UNSUPPORTED;
    }
    if info.layer_count > 16 {
        return xr::Result::ERROR_LAYER_LIMIT_EXCEEDED;
    }
    let mut state = xr_try!(locked());
    let depth_enabled = state.instance.as_ref().is_some_and(|i| i.depth_layer);
    {
        let session = xr_try!(state.session(handle));
        if !session.running {
            return xr::Result::ERROR_SESSION_NOT_RUNNING;
        }
        if !session.frame_begun {
            return xr::Result::ERROR_CALL_ORDER_INVALID;
        }
        if info.layer_count == 0 {
            let _ = submit_ipc_quad_layers(session, &[]);
            session.frame_begun = false;
            state.report.frames_ended = state.report.frames_ended.saturating_add(1);
            return xr::Result::SUCCESS;
        }
        if !session.has_render_backing() {
            return xr::Result::ERROR_LAYER_INVALID;
        }
    }

    let extracted = {
        let Some(instance) = state.instance.as_ref() else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        let Some(session) = state
            .session
            .as_ref()
            .filter(|v| v.handle == handle.into_raw())
        else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        // SAFETY: validates bounded projection, depth, and quad metadata after release.
        xr_try!(unsafe {
            extract_composition_layers(session, &instance.actions, depth_enabled, info)
        })
    };

    let mut quad_submitted = 0_u64;
    if extracted.projection.is_none() {
        let session = xr_try!(state.session(handle));
        quad_submitted = xr_try!(submit_ipc_quad_layers(session, &extracted.quads));
        session.frame_begun = false;
        state.report.frames_ended = state.report.frames_ended.saturating_add(1);
        state.report.quad_layers_submitted = state
            .report
            .quad_layers_submitted
            .saturating_add(quad_submitted);
        return xr::Result::SUCCESS;
    }

    let Some(eyes) = extracted.projection else {
        return xr::Result::ERROR_LAYER_INVALID;
    };

    let frame_id = state.next_frame;
    let next = xr_try!(frame_id
        .get()
        .checked_add(1)
        .ok_or(xr::Result::ERROR_LIMIT_REACHED));
    let source_time = xr_try!(now());
    let submitted_at_pc_ns = i64::try_from(source_time.as_nanos()).unwrap_or(0);

    let session = xr_try!(state.session(handle));
    let render_work_ns = submitted_at_pc_ns
        .saturating_sub(session.frame_begin_ns)
        .max(0) as u64;
    if render_work_ns > 0 {
        session.phase_pacer.observe_render(render_work_ns);
    }

    // Check if both eyes are LabGpu (legacy CapturePool path) vs live IPC path.
    let lab_sources: Option<[(Arc<GpuImage>, u32); 2]> = (|| {
        let left_chain = session.swapchains[eyes[0].chain_idx].as_ref()?;
        let right_chain = session.swapchains[eyes[1].chain_idx].as_ref()?;
        match (&left_chain.backing, &right_chain.backing) {
            (SwapchainBacking::LabGpu { images: l }, SwapchainBacking::LabGpu { images: r }) => {
                Some([
                    (l[eyes[0].image_idx].clone(), eyes[0].array_index),
                    (r[eyes[1].image_idx].clone(), eyes[1].array_index),
                ])
            }
            _ => None,
        }
    })();

    let mut captured = 0_u64;
    let mut capture_drop = false;
    let mut ipc_submitted = false;

    if let Some(sources) = lab_sources {
        let Some(capture) = &mut session.capture else {
            return xr::Result::ERROR_RUNTIME_FAILURE;
        };
        let submitted = match capture.try_lock() {
            Ok(mut capture) => capture.submit_stereo(sources, frame_id, source_time),
            Err(std::sync::TryLockError::WouldBlock) => Ok(SubmitResult::WouldBlock),
            Err(_) => Err(snail_gpu::GpuError::Invalid("capture pool poisoned")),
        };
        match submitted {
            Ok(SubmitResult::Submitted) => captured = 2,
            Ok(SubmitResult::WouldBlock) => capture_drop = true,
            Err(_) => {
                session.frame_begun = false;
                session.frame_waited = false;
                session.frame_waiting = false;
                session.running = false;
                notify_frame_state();
                return xr::Result::ERROR_SESSION_LOST;
            }
        }
    } else if session.ipc.has_frame_sink() {
        let left_ok = xr_try!(submit_ipc_eye(
            session,
            0,
            eyes[0],
            frame_id.get(),
            submitted_at_pc_ns,
            render_work_ns,
        ));
        let right_ok = xr_try!(submit_ipc_eye(
            session,
            1,
            eyes[1],
            frame_id.get(),
            submitted_at_pc_ns,
            render_work_ns,
        ));
        ipc_submitted = left_ok && right_ok;
        quad_submitted = xr_try!(submit_ipc_quad_layers(session, &extracted.quads));
    }

    session.frame_begun = false;
    state.next_frame = FrameId::new(next);
    state.report.last_frame_id = Some(frame_id);
    state.report.frames_ended = state.report.frames_ended.saturating_add(1);
    state.report.captured_eyes = state.report.captured_eyes.saturating_add(captured);
    state.report.quad_layers_submitted = state
        .report
        .quad_layers_submitted
        .saturating_add(quad_submitted);
    state.report.depth_layers_submitted = state
        .report
        .depth_layers_submitted
        .saturating_add(extracted.depth_views);
    if capture_drop {
        state.report.capture_drops = state.report.capture_drops.saturating_add(1);
    }
    if ipc_submitted {
        state.report.ipc_frames_submitted = state.report.ipc_frames_submitted.saturating_add(1);
    }
    xr::Result::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn mirrored_or_nonfinite_fovs_are_rejected() {
        assert!(fov_valid(xr::Fovf {
            angle_left: -0.7,
            angle_right: 0.7,
            angle_up: 0.7,
            angle_down: -0.7
        }));
        assert!(!fov_valid(xr::Fovf {
            angle_left: 0.7,
            angle_right: -0.7,
            angle_up: 0.7,
            angle_down: -0.7
        }));
        assert!(!fov_valid(xr::Fovf {
            angle_left: f32::NAN,
            angle_right: 0.7,
            angle_up: 0.7,
            angle_down: -0.7
        }));
    }
}
