use std::os::fd::OwnedFd;
use std::time::Duration;

use snail_local_ipc::{ColorSpace, JitterMode, SubmitEyeMsg};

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
        if info.ty != xr::FrameWaitInfo::TYPE || !info.next.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
    }
    // SAFETY: output storage is valid for this entire synchronous call.
    let output = unsafe { &mut *output };
    if output.ty != xr::FrameState::TYPE || !output.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if session.phase != FramePhase::Idle {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    let period = if session.ipc.has_frame_sink() || session.ipc.feedback().has_live_feedback() {
        session
            .ipc
            .feedback()
            .display_period_ns()
            .clamp(2_000_000, 100_000_000)
    } else {
        PERIOD
    };
    let previous = session.last_prediction;
    let clock = xr_try!(
        i64::try_from(xr_try!(now()).as_nanos()).map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
    );
    let delay = previous.saturating_sub(clock).max(0);
    if delay > 1_000_000_000 {
        return xr::Result::ERROR_RUNTIME_FAILURE;
    }
    let sleep_ns = delay.min(period);
    session.phase = FramePhase::Waiting;
    drop(state);
    // WaitFrame is the sole intentional pacer. Neither provider state nor GPU
    // queue mutex is held while sleeping; submission/encoding never waits here.
    if sleep_ns > 0 {
        std::thread::sleep(Duration::from_nanos(sleep_ns as u64));
    }
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if session.phase != FramePhase::Waiting {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    let clock = xr_try!(
        i64::try_from(xr_try!(now()).as_nanos()).map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
    );
    let prediction = xr_try!(clock
        .checked_add(period)
        .map(|value| value.max(previous.saturating_add(period)))
        .ok_or(xr::Result::ERROR_RUNTIME_FAILURE));
    session.last_prediction = prediction;
    session.phase = FramePhase::Waited;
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
        if info.ty != xr::FrameBeginInfo::TYPE || !info.next.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
    }
    let begin_ns = i64::try_from(xr_try!(now()).as_nanos()).unwrap_or(0);
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if session.phase != FramePhase::Waited {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    session.frame_begin_ns = begin_ns;
    session.phase = FramePhase::Begun;
    xr::Result::SUCCESS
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

unsafe fn extract_projection_eyes(
    session: &SessionData,
    info: &xr::FrameEndInfo,
) -> Result<Option<[ValidatedEye; 2]>, xr::Result> {
    if info.layers.is_null() {
        return Err(xr::Result::ERROR_LAYER_INVALID);
    }
    let mut projection_layer: Option<&xr::CompositionLayerProjection> = None;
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
        }
    }
    let Some(layer) = projection_layer else {
        return Ok(None);
    };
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
        let sub = view.sub_image;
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
        if chain.is_depth {
            return Err(xr::Result::ERROR_LAYER_INVALID);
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
        *slot = Some(ValidatedEye {
            chain_idx,
            image_idx,
            array_index: sub.image_array_index,
            uv_bounds,
            rect: r,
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
    Ok(Some([left, right]))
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
                    vk_ctx
                        .export_direct_dmabuf_sync(img)
                        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)?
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

pub(super) unsafe extern "system" fn end_frame(
    handle: xr::Session,
    info: *const xr::FrameEndInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: initialized frame-end input remains readable throughout this call.
    let info = unsafe { &*info };
    if info.ty != xr::FrameEndInfo::TYPE || !info.next.is_null() {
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
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if session.phase != FramePhase::Begun {
        return xr::Result::ERROR_CALL_ORDER_INVALID;
    }
    if info.layer_count == 0 {
        session.phase = FramePhase::Idle;
        state.report.frames_ended = state.report.frames_ended.saturating_add(1);
        return xr::Result::SUCCESS;
    }
    if !session.has_render_backing() {
        return xr::Result::ERROR_LAYER_INVALID;
    }

    // SAFETY: validates bounded projection metadata after the app released swapchain images.
    let Some(eyes) = xr_try!(unsafe { extract_projection_eyes(session, info) }) else {
        session.phase = FramePhase::Idle;
        state.report.frames_ended = state.report.frames_ended.saturating_add(1);
        return xr::Result::SUCCESS;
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
                session.phase = FramePhase::Idle;
                session.running = false;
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
    }

    session.phase = FramePhase::Idle;
    state.next_frame = FrameId::new(next);
    state.report.last_frame_id = Some(frame_id);
    state.report.frames_ended = state.report.frames_ended.saturating_add(1);
    state.report.captured_eyes = state.report.captured_eyes.saturating_add(captured);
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
