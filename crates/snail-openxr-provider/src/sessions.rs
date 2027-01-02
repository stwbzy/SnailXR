use super::*;

pub(crate) fn now() -> Result<TimestampNs, xr::Result> {
    SystemMonotonicClock
        .now()
        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
}

pub(super) unsafe extern "system" fn create_session(
    instance: xr::Instance,
    info: *const xr::SessionCreateInfo,
    output: *mut xr::Session,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: valid usage provides a readable creation structure.
    let info = unsafe { &*info };
    if info.ty != xr::SessionCreateInfo::TYPE || !info.create_flags.is_empty() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // Initialization-only epoch minting. No entropy/file I/O in pose callbacks.
    let epoch = xr_try!(
        snail_local_ipc::ServerEpoch::generate().map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
    );
    let mut state = xr_try!(locked());
    xr_try!(system(&state, instance, info.system_id));
    if state.session.is_some() {
        return xr::Result::ERROR_LIMIT_REACHED;
    }
    let data = xr_try!(state.instance(instance));
    // Walk the `info.next` chain per OpenXR §2.9, skipping unrecognized chained structs.
    let mut binding_ptr: Option<(xr::StructureType, *const std::ffi::c_void)> = None;
    let mut cursor = info.next;
    for _ in 0..32 {
        if cursor.is_null() {
            break;
        }
        // SAFETY: every OpenXR `next` chain node starts with `XrBaseInStructure`.
        let header = unsafe { &*cursor.cast::<xr::BaseInStructure>() };
        if matches!(
            header.ty,
            xr::GraphicsBindingVulkanKHR::TYPE
                | xr::GraphicsBindingOpenGLXlibKHR::TYPE
                | xr::GraphicsBindingOpenGLXcbKHR::TYPE
                | xr::GraphicsBindingOpenGLWaylandKHR::TYPE
        ) {
            binding_ptr = Some((header.ty, cursor));
            break;
        }
        cursor = header.next.cast();
    }
    let is_graphical = binding_ptr.is_some();
    let ipc_cfg = resolve_runtime_ipc(is_graphical);

    let (graphics, vk_export, opengl_session, virtual_swapchains) = match binding_ptr {
        None => {
            if !data.headless {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            (None, None, false, ipc_cfg.allow_virtual_swapchain)
        }
        Some((xr::GraphicsBindingVulkanKHR::TYPE, ptr)) => {
            if !data.has_vulkan() {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            if !data.graphics_requirements {
                return xr::Result::ERROR_GRAPHICS_REQUIREMENTS_CALL_MISSING;
            }
            // SAFETY: checked Vulkan tag identifies the complete binding, supplied by app.
            let binding = unsafe { &*ptr.cast::<xr::GraphicsBindingVulkanKHR>() };
            if binding.instance.is_null()
                || binding.physical_device.is_null()
                || binding.device.is_null()
            {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            if let Some(expected_pd) = data.physical {
                if expected_pd != binding.physical_device as u64 {
                    return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
                }
            }
            // SAFETY: OpenXR binding valid usage guarantees compatible live app-owned
            // Vulkan handles and synchronization; they outlive session destruction.
            let vk_ctx = xr_try!(unsafe {
                VulkanSwapchainContext::new(
                    vk::Instance::from_raw(binding.instance as u64),
                    vk::PhysicalDevice::from_raw(binding.physical_device as u64),
                    vk::Device::from_raw(binding.device as u64),
                    binding.queue_family_index,
                    binding.queue_index,
                )
            }
            .map_err(|_| xr::Result::ERROR_GRAPHICS_DEVICE_INVALID));

            // Retain the borrowed `snail_gpu::GpuDevice` fallback when `frame.sock` is
            // inactive or `vkGetMemoryFdKHR` is absent (for `pcvr-lab` GPU checks).
            let lab_gpu = if ipc_cfg.frame_socket.is_none() || !vk_ctx.has_dmabuf_ext() {
                // SAFETY: same borrowed app-owned Vulkan context.
                unsafe {
                    GpuDevice::borrow_vulkan(
                        vk::Instance::from_raw(binding.instance as u64),
                        vk::PhysicalDevice::from_raw(binding.physical_device as u64),
                        vk::Device::from_raw(binding.device as u64),
                        binding.queue_family_index,
                        binding.queue_index,
                    )
                }
                .ok()
            } else {
                None
            };
            (lab_gpu, Some(vk_ctx), false, false)
        }
        Some((xr::GraphicsBindingOpenGLXlibKHR::TYPE, ptr)) => {
            if !data.opengl {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            if !data.opengl_requirements {
                return xr::Result::ERROR_GRAPHICS_REQUIREMENTS_CALL_MISSING;
            }
            // SAFETY: checked OpenGL Xlib binding tag supplied by app.
            let binding = unsafe { &*ptr.cast::<xr::GraphicsBindingOpenGLXlibKHR>() };
            if binding.x_display.is_null() || binding.glx_context.is_null() {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            (None, None, true, false)
        }
        Some((xr::GraphicsBindingOpenGLXcbKHR::TYPE, ptr)) => {
            if !data.opengl {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            if !data.opengl_requirements {
                return xr::Result::ERROR_GRAPHICS_REQUIREMENTS_CALL_MISSING;
            }
            // SAFETY: checked OpenGL XCB binding tag supplied by app.
            let binding = unsafe { &*ptr.cast::<xr::GraphicsBindingOpenGLXcbKHR>() };
            if binding.connection.is_null() || binding.glx_context == 0 {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            (None, None, true, false)
        }
        Some((xr::GraphicsBindingOpenGLWaylandKHR::TYPE, ptr)) => {
            if !data.opengl {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            if !data.opengl_requirements {
                return xr::Result::ERROR_GRAPHICS_REQUIREMENTS_CALL_MISSING;
            }
            // SAFETY: checked OpenGL Wayland binding tag supplied by app.
            let binding = unsafe { &*ptr.cast::<xr::GraphicsBindingOpenGLWaylandKHR>() };
            if binding.display.is_null() {
                return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID;
            }
            (None, None, true, false)
        }
        _ => return xr::Result::ERROR_GRAPHICS_DEVICE_INVALID,
    };

    let frame_sock_exists = ipc_cfg.frame_socket.as_ref().is_some_and(|p| p.exists());
    let ipc = IpcBridge::start(ipc_cfg.pose_socket, ipc_cfg.frame_socket);
    // One-time initialization wait so an immediate `xrEnumerateViewConfigurationViews`
    // sees the live immersive VR eye resolution rather than fallback or transient desktop size.
    if is_graphical && frame_sock_exists {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
        while std::time::Instant::now() < deadline {
            let count = ipc.feedback().feedback_count();
            if count >= 1 {
                let (w, h) = ipc.feedback().recommended_eye_size();
                let hz = ipc.feedback().active_refresh_hz();
                // Older server builds may emit one transient desktop feedback (e.g. 960x1080@60Hz)
                // right before switching to the immersive VR stream; give it a brief window to update.
                let looks_like_desktop = count == 1 && w == 960 && h == 1080 && hz <= 60.5;
                if !looks_like_desktop {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    let initial_refresh_hz = ipc.feedback().active_refresh_hz();
    let initial_space_drag_reset_seq = ipc.space_drag_reset_seq();
    let initial_space_key = ipc
        .latest_tracking()
        .map(|snap| (snap.session_id, snap.reference_space_generation));
    let handle = xr_try!(state.handle());
    xr_try!(state.push_events(handle, &[xr::SessionState::IDLE, xr::SessionState::READY]));
    state.session = Some(SessionData {
        handle,
        app_epoch: u128::from_le_bytes(epoch.as_bytes()),
        next_space_id: 1,
        calibration: CalibrationSlot::new(snail_runtime::CalibrationPolicy::default()),
        calibration_revocation: Arc::new(AtomicU64::new(0)),
        calibration_worker_claim: None,
        applied_revocation: 0,
        remote_input: false,
        last_view_tracking: None,
        last_live_pose_seq: 0,
        last_space_key: initial_space_key,
        lifecycle: xr::SessionState::READY,
        running: false,
        frame_waiting: false,
        frame_waited: false,
        frame_begun: false,
        last_prediction: 0,
        frame_begin_ns: 0,
        phase_pacer: snail_timing::PhaseSyncPacer::default(),
        graphics,
        vk_export,
        opengl_session,
        virtual_swapchains,
        spaces: [None; MAX_SPACES],
        swapchains: std::array::from_fn(|_| None),
        capture: None,
        ipc,
        actions: SessionActions::default(),
        next_ipc_image_id: 1,
        active_overlay_slots: [false; snail_local_ipc::MAX_COMPOSITOR_OVERLAY_SLOTS],
        last_reported_refresh_hz: initial_refresh_hz,
        last_space_drag_reset_seq: initial_space_drag_reset_seq,
    });
    state.report.sessions_created = state.report.sessions_created.saturating_add(1);
    // SAFETY: output points to writable caller-owned handle storage.
    unsafe {
        *output = xr::Session::from_raw(handle);
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn destroy_session(handle: xr::Session) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(state.session(handle));
    state.session = None;
    let raw = handle.into_raw();
    state.events.retain(|ev| ev.session_id() != raw);
    notify_frame_state();
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn begin_session(
    handle: xr::Session,
    info: *const xr::SessionBeginInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: initialized begin-info input is readable for this call.
    let info = unsafe { &*info };
    if info.ty != xr::SessionBeginInfo::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if session.running {
        return xr::Result::ERROR_SESSION_RUNNING;
    }
    if session.lifecycle != xr::SessionState::READY {
        return xr::Result::ERROR_SESSION_NOT_READY;
    }
    // XR_MND_headless ignores primaryViewConfigurationType for pure headless sessions.
    if session.has_render_backing()
        && info.primary_view_configuration_type != xr::ViewConfigurationType::PRIMARY_STEREO
    {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    xr_try!(state.push_events(
        handle.into_raw(),
        &[
            xr::SessionState::SYNCHRONIZED,
            xr::SessionState::VISIBLE,
            xr::SessionState::FOCUSED
        ]
    ));
    let session = xr_try!(state.session(handle));
    session.running = true;
    session.lifecycle = xr::SessionState::FOCUSED;
    session.frame_waiting = false;
    session.frame_waited = false;
    session.frame_begun = false;
    notify_frame_state();
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn request_exit(handle: xr::Session) -> xr::Result {
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if session.lifecycle == xr::SessionState::STOPPING {
        return xr::Result::SUCCESS;
    }
    xr_try!(state.push_events(
        handle.into_raw(),
        &[
            xr::SessionState::VISIBLE,
            xr::SessionState::SYNCHRONIZED,
            xr::SessionState::STOPPING
        ]
    ));
    let session = xr_try!(state.session(handle));
    session.lifecycle = xr::SessionState::STOPPING;
    session.calibration.revoke();
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn end_session(handle: xr::Session) -> xr::Result {
    let mut state = xr_try!(locked());
    let session = xr_try!(state.session(handle));
    if !session.running {
        return xr::Result::ERROR_SESSION_NOT_RUNNING;
    }
    if session.lifecycle != xr::SessionState::STOPPING {
        return xr::Result::ERROR_SESSION_NOT_STOPPING;
    }
    xr_try!(state.push_events(handle.into_raw(), &[xr::SessionState::IDLE]));
    let session = xr_try!(state.session(handle));
    session.running = false;
    session.lifecycle = xr::SessionState::IDLE;
    session.frame_waiting = false;
    session.frame_waited = false;
    session.frame_begun = false;
    session.calibration.revoke();
    notify_frame_state();
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn poll_event(
    instance: xr::Instance,
    output: *mut xr::EventDataBuffer,
) -> xr::Result {
    let mut state = xr_try!(locked());
    let refresh_ext = xr_try!(state.instance(instance)).display_refresh_rate;
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies a writable event buffer with its initialized header.
    if unsafe { (*output).ty != xr::EventDataBuffer::TYPE } {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if refresh_ext {
        let changed = state.session.as_mut().and_then(|session| {
            let live_hz = session.ipc.feedback().active_refresh_hz();
            if (live_hz - session.last_reported_refresh_hz).abs() >= 0.25 {
                let prev = session.last_reported_refresh_hz;
                session.last_reported_refresh_hz = live_hz;
                Some((session.handle, prev, live_hz))
            } else {
                None
            }
        });
        if let Some((session_id, from_hz, to_hz)) = changed {
            let _ = state.push_display_refresh_rate_changed(session_id, from_hz, to_hz);
        }
    }
    let space_change = state.session.as_mut().and_then(|session| {
        let mut kinds = Vec::with_capacity(3);
        let seq = session.ipc.space_drag_reset_seq();
        if seq != session.last_space_drag_reset_seq {
            session.last_space_drag_reset_seq = seq;
            kinds.push(xr::ReferenceSpaceType::LOCAL);
        }
        if !session.remote_input && session.ipc.has_pose_source() {
            if let Some(snap) = session.ipc.latest_tracking() {
                let key = (snap.session_id, snap.reference_space_generation);
                let changed = session.last_space_key.is_some_and(|prev| prev != key);
                session.last_space_key = Some(key);
                if changed {
                    let mut had_space = false;
                    for sp in session.spaces.iter().flatten() {
                        if matches!(
                            sp.kind,
                            xr::ReferenceSpaceType::LOCAL
                                | xr::ReferenceSpaceType::STAGE
                                | xr::ReferenceSpaceType::LOCAL_FLOOR
                        ) {
                            had_space = true;
                            if !kinds.contains(&sp.kind) {
                                kinds.push(sp.kind);
                            }
                        }
                    }
                    if !had_space {
                        for kind in [
                            xr::ReferenceSpaceType::STAGE,
                            xr::ReferenceSpaceType::LOCAL_FLOOR,
                            xr::ReferenceSpaceType::LOCAL,
                        ] {
                            if !kinds.contains(&kind) {
                                kinds.push(kind);
                            }
                        }
                    }
                }
            }
        }
        (!kinds.is_empty()).then_some((session.handle, kinds))
    });
    if let Some((session_id, kinds)) = space_change {
        let change_time = now()
            .ok()
            .and_then(|t| i64::try_from(t.as_nanos()).ok())
            .filter(|&t| t > 0)
            .unwrap_or(1);
        for kind in kinds {
            let _ = state.push_reference_space_change_pending(session_id, kind, change_time);
        }
    }
    let Some(event) = state.events.pop_front() else {
        return xr::Result::EVENT_UNAVAILABLE;
    };
    match event {
        QueuedEvent::SessionStateChanged {
            session,
            state: lifecycle,
            time: nanos,
        } => {
            // SAFETY: EventDataBuffer has size/alignment for every base event. Write
            // only the supported concrete event; no pointers to provider storage leak.
            unsafe {
                output.cast::<xr::EventDataSessionStateChanged>().write(
                    xr::EventDataSessionStateChanged {
                        ty: xr::EventDataSessionStateChanged::TYPE,
                        next: ptr::null(),
                        session: xr::Session::from_raw(session),
                        state: lifecycle,
                        time: xr::Time::from_nanos(nanos),
                    },
                );
            }
        }
        QueuedEvent::InteractionProfileChanged { session } => {
            // SAFETY: EventDataBuffer has size/alignment for InteractionProfileChanged.
            unsafe {
                output
                    .cast::<xr::EventDataInteractionProfileChanged>()
                    .write(xr::EventDataInteractionProfileChanged {
                        ty: xr::EventDataInteractionProfileChanged::TYPE,
                        next: ptr::null(),
                        session: xr::Session::from_raw(session),
                    });
            }
        }
        QueuedEvent::DisplayRefreshRateChanged { from_hz, to_hz, .. } => {
            // SAFETY: EventDataBuffer has size/alignment for DisplayRefreshRateChangedFB.
            unsafe {
                output
                    .cast::<xr::EventDataDisplayRefreshRateChangedFB>()
                    .write(xr::EventDataDisplayRefreshRateChangedFB {
                        ty: xr::EventDataDisplayRefreshRateChangedFB::TYPE,
                        next: ptr::null(),
                        from_display_refresh_rate: from_hz,
                        to_display_refresh_rate: to_hz,
                    });
            }
        }
        QueuedEvent::ReferenceSpaceChangePending {
            session,
            reference_space_type,
            change_time,
        } => {
            // SAFETY: EventDataBuffer has size/alignment for ReferenceSpaceChangePending.
            unsafe {
                output
                    .cast::<xr::EventDataReferenceSpaceChangePending>()
                    .write(xr::EventDataReferenceSpaceChangePending {
                        ty: xr::EventDataReferenceSpaceChangePending::TYPE,
                        next: ptr::null(),
                        session: xr::Session::from_raw(session),
                        reference_space_type,
                        change_time: xr::Time::from_nanos(change_time),
                        pose_valid: xr::Bool32::from_raw(0),
                        pose_in_previous_space: identity_pose([0.0; 3]),
                    });
            }
        }
        QueuedEvent::VisibilityMaskChanged {
            session,
            view_configuration_type,
            view_index,
        } => {
            // SAFETY: EventDataBuffer has size/alignment for VisibilityMaskChangedKHR.
            unsafe {
                output
                    .cast::<xr::EventDataVisibilityMaskChangedKHR>()
                    .write(xr::EventDataVisibilityMaskChangedKHR {
                        ty: xr::EventDataVisibilityMaskChangedKHR::TYPE,
                        next: ptr::null(),
                        session: xr::Session::from_raw(session),
                        view_configuration_type,
                        view_index,
                    });
            }
        }
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn time_to_timespec(
    instance: xr::Instance,
    time: xr::Time,
    output: *mut libc::timespec,
) -> xr::Result {
    let state = xr_try!(locked());
    if !xr_try!(state.instance(instance)).timespec {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let nanos = time.as_nanos();
    if nanos <= 0 {
        return xr::Result::ERROR_TIME_INVALID;
    }
    // SAFETY: writable output follows libc timespec ABI, using CLOCK_MONOTONIC.
    unsafe {
        *output = libc::timespec {
            tv_sec: nanos / 1_000_000_000,
            tv_nsec: nanos % 1_000_000_000,
        };
    }
    xr::Result::SUCCESS
}

pub(super) unsafe extern "system" fn timespec_to_time(
    instance: xr::Instance,
    input: *const libc::timespec,
    output: *mut xr::Time,
) -> xr::Result {
    let state = xr_try!(locked());
    if !xr_try!(state.instance(instance)).timespec {
        return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
    }
    if input.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides readable timespec and writable XrTime storage.
    let input = unsafe { &*input };
    if input.tv_sec < 0 || !(0..1_000_000_000).contains(&input.tv_nsec) {
        return xr::Result::ERROR_TIME_INVALID;
    }
    let Some(nanos) = input
        .tv_sec
        .checked_mul(1_000_000_000)
        .and_then(|value| value.checked_add(input.tv_nsec))
        .filter(|value| *value > 0)
    else {
        return xr::Result::ERROR_TIME_INVALID;
    };
    // SAFETY: output pointer was checked and belongs to this caller.
    unsafe {
        *output = xr::Time::from_nanos(nanos);
    }
    xr::Result::SUCCESS
}
