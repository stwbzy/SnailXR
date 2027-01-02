use std::ffi::{c_char, CStr, CString};
use std::mem::size_of;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use ash::{vk, vk::Handle as VkHandle};
use openxr_sys::{self as xr, Handle};
use snail_core::{
    ClockDomain, DurationNs, HeadsetOptics, Pose, PoseComponentState, PoseSample, PoseValidity,
    ReferenceSpaceGeneration, SessionId, TimestampNs,
};
use snail_local_ipc::{
    bind_v2_listener, serve_v2_connection_until, touch_plus_buttons, FrameClientMessage,
    FrameIpcListener, HapticPulseCmd, JitterMode, LatestPoseInputSlot, PoseSource, PoseUpdate,
    RegisterImageMsg, ServerEpoch, ServerFrameFeedbackMsg, ServerOpticsMsg, SubmitEyeMsg,
    SystemMonotonicClock, TouchPlusControllerState, UnregisterImageMsg,
};
use snail_openxr_provider::{
    configure_runtime_ipc, report, reset_runtime_ipc_config, xrNegotiateLoaderRuntimeInterface,
    RuntimeIpcConfig,
};

static TEST_SERIAL: Mutex<()> = Mutex::new(());
static TEST_DIR_COUNTER: AtomicUsize = AtomicUsize::new(1);

fn make_private_temp_dir(tag: &str) -> PathBuf {
    let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("snailxr-oxr-{tag}-{}-{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp socket dir");
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 temp socket dir");
    dir
}

fn negotiate_get_proc() -> xr::pfn::GetInstanceProcAddr {
    let loader_info = xr::NegotiateLoaderInfo {
        struct_type: xr::LoaderInterfaceStructs::LOADER_INFO,
        struct_version: xr::LOADER_INFO_STRUCT_VERSION as u32,
        struct_size: size_of::<xr::NegotiateLoaderInfo>(),
        min_interface_version: 1,
        max_interface_version: 1,
        min_api_version: xr::Version::new(1, 0, 0),
        max_api_version: xr::Version::new(1, 1, 38),
    };
    let mut runtime_req = xr::NegotiateRuntimeRequest {
        struct_type: xr::LoaderInterfaceStructs::RUNTIME_REQUEST,
        struct_version: xr::RUNTIME_INFO_STRUCT_VERSION as u32,
        struct_size: size_of::<xr::NegotiateRuntimeRequest>(),
        runtime_interface_version: 0,
        runtime_api_version: xr::Version::from_raw(0),
        get_instance_proc_addr: None,
    };
    let res = unsafe { xrNegotiateLoaderRuntimeInterface(&loader_info, &mut runtime_req) };
    assert_eq!(res, xr::Result::SUCCESS);
    assert_eq!(runtime_req.runtime_interface_version, 1);
    assert!(runtime_req.runtime_api_version >= xr::Version::new(1, 0, 0));
    runtime_req
        .get_instance_proc_addr
        .expect("runtime must return xrGetInstanceProcAddr")
}

unsafe fn load_fn<T: Copy>(
    get_proc: xr::pfn::GetInstanceProcAddr,
    instance: xr::Instance,
    name: &CStr,
) -> T {
    let mut raw = None;
    let res = unsafe { get_proc(instance, name.as_ptr(), &mut raw) };
    assert_eq!(
        res,
        xr::Result::SUCCESS,
        "failed to resolve OpenXR function {}",
        name.to_string_lossy()
    );
    let func = raw.expect("resolved function pointer must be non-null");
    unsafe { std::mem::transmute_copy(&func) }
}

fn copy_fixed_str<const N: usize>(s: &str) -> [c_char; N] {
    let mut out = [0 as c_char; N];
    for (dst, &b) in out.iter_mut().zip(s.as_bytes()) {
        *dst = b as c_char;
    }
    out
}

fn string_to_path(pfn: xr::pfn::StringToPath, instance: xr::Instance, path: &str) -> xr::Path {
    let cstr = CString::new(path).unwrap();
    let mut out = xr::Path::NULL;
    assert_eq!(
        unsafe { pfn(instance, cstr.as_ptr(), &mut out) },
        xr::Result::SUCCESS,
        "xrStringToPath({path})"
    );
    assert_ne!(out, xr::Path::NULL);
    out
}

fn path_to_string(pfn: xr::pfn::PathToString, instance: xr::Instance, path: xr::Path) -> String {
    let mut count = 0_u32;
    assert_eq!(
        unsafe { pfn(instance, path, 0, &mut count, ptr::null_mut()) },
        xr::Result::SUCCESS
    );
    let mut buf = vec![0 as c_char; count as usize];
    assert_eq!(
        unsafe { pfn(instance, path, count, &mut count, buf.as_mut_ptr()) },
        xr::Result::SUCCESS
    );
    unsafe { CStr::from_ptr(buf.as_ptr()) }
        .to_str()
        .unwrap()
        .to_owned()
}

fn identity_xr_pose() -> xr::Posef {
    xr::Posef {
        orientation: xr::Quaternionf {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        },
        position: xr::Vector3f {
            x: 0.0,
            y: 0.0,
            z: 0.0,
        },
    }
}

#[derive(Default)]
struct RecordedFrameMessages {
    registers: Vec<RegisterImageMsg>,
    unregisters: Vec<UnregisterImageMsg>,
    submits: Vec<SubmitEyeMsg>,
    overlays: Vec<snail_local_ipc::OverlayLayerMsg>,
}

struct MockSnailServer {
    _dir: PathBuf,
    pose_path: PathBuf,
    frame_path: PathBuf,
    stop: Arc<AtomicBool>,
    pose_slot: Arc<LatestPoseInputSlot>,
    haptics: Arc<Mutex<Vec<HapticPulseCmd>>>,
    frames: Arc<Mutex<RecordedFrameMessages>>,
    pose_thread: Option<thread::JoinHandle<()>>,
    frame_thread: Option<thread::JoinHandle<()>>,
}

impl MockSnailServer {
    fn start(tag: &str, feedback: ServerFrameFeedbackMsg, optics: ServerOpticsMsg) -> Self {
        let dir = make_private_temp_dir(tag);
        let pose_path = dir.join("pose.sock");
        let frame_path = dir.join("frame.sock");
        let stop = Arc::new(AtomicBool::new(false));
        let pose_slot = Arc::new(LatestPoseInputSlot::default());
        let haptics = Arc::new(Mutex::new(Vec::new()));
        let frames = Arc::new(Mutex::new(RecordedFrameMessages::default()));

        let pose_listener = bind_v2_listener(&pose_path).expect("bind mock pose.sock");
        pose_listener
            .set_nonblocking(true)
            .expect("nonblocking pose listener");
        let frame_listener = FrameIpcListener::bind(&frame_path).expect("bind mock frame.sock");

        let pose_stop = stop.clone();
        let slot_for_pose = pose_slot.clone();
        let haptics_for_pose = haptics.clone();
        let pose_thread = thread::spawn(move || {
            let epoch = ServerEpoch::generate().unwrap();
            while !pose_stop.load(Ordering::Acquire) {
                match pose_listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(10)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                        let haptics_drain = haptics_for_pose.clone();
                        let slot_drain = slot_for_pose.clone();
                        let stop_drain = pose_stop.clone();
                        let drain_handle = thread::spawn(move || {
                            while !stop_drain.load(Ordering::Acquire) {
                                while let Ok(Some(cmd)) = slot_drain.try_pop_haptic() {
                                    haptics_drain.lock().unwrap().push(cmd);
                                }
                                thread::sleep(Duration::from_millis(2));
                            }
                            while let Ok(Some(cmd)) = slot_drain.try_pop_haptic() {
                                haptics_drain.lock().unwrap().push(cmd);
                            }
                        });
                        let _ =
                            serve_v2_connection_until(stream, epoch, &slot_for_pose, &pose_stop);
                        let _ = drain_handle.join();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        let frame_stop = stop.clone();
        let frames_rec = frames.clone();
        let frame_thread = thread::spawn(move || {
            let _ = frame_listener.set_nonblocking(true);
            while !frame_stop.load(Ordering::Acquire) {
                match frame_listener.accept() {
                    Ok(conn) => {
                        let _ = conn.set_nonblocking(true);
                        let _ = conn.send_feedback(feedback, false);
                        let _ = conn.send_optics(optics, false);
                        while !frame_stop.load(Ordering::Acquire) {
                            if !conn.poll_readable(10) {
                                continue;
                            }
                            match conn.recv_message(true) {
                                Ok(Some(FrameClientMessage::RegisterImage { msg, dmabuf_fd })) => {
                                    drop(dmabuf_fd);
                                    frames_rec.lock().unwrap().registers.push(msg);
                                }
                                Ok(Some(FrameClientMessage::UnregisterImage(msg))) => {
                                    frames_rec.lock().unwrap().unregisters.push(msg);
                                }
                                Ok(Some(FrameClientMessage::SubmitEye {
                                    msg,
                                    acquire_sync_fd,
                                })) => {
                                    drop(acquire_sync_fd);
                                    frames_rec.lock().unwrap().submits.push(msg);
                                }
                                Ok(Some(FrameClientMessage::OverlayLayer(msg))) => {
                                    frames_rec.lock().unwrap().overlays.push(msg);
                                }
                                Ok(Some(_)) => {}
                                Ok(None) => break,
                                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                                Err(_) => break,
                            }
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            _dir: dir,
            pose_path,
            frame_path,
            stop,
            pose_slot,
            haptics,
            frames,
            pose_thread: Some(pose_thread),
            frame_thread: Some(frame_thread),
        }
    }
}

impl Drop for MockSnailServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.pose_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.frame_thread.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_dir_all(&self._dir);
    }
}

fn tracked_sample(
    pos: [f32; 3],
    quat: [f32; 4],
    lin_vel: [f32; 3],
    ang_vel: [f32; 3],
) -> PoseSample {
    PoseSample {
        pose: Pose {
            position: pos,
            orientation: quat,
            linear_velocity: lin_vel,
            angular_velocity: ang_vel,
        },
        validity: PoseValidity {
            position: PoseComponentState::Tracked,
            orientation: PoseComponentState::Tracked,
            linear_velocity_valid: true,
            angular_velocity_valid: true,
        },
        predicted: false,
    }
}

fn make_pose_update(
    session_id: u128,
    sequence: u32,
    head: PoseSample,
    now_pc: TimestampNs,
) -> PoseUpdate {
    let ts_hs = TimestampNs::new(ClockDomain::Headset, 1_000_000);
    PoseUpdate {
        source: PoseSource::QuestM6,
        source_space_id: 1,
        session_id: SessionId::new(session_id),
        sequence,
        reference_space_generation: ReferenceSpaceGeneration::INITIAL,
        clock_mapping_revision: 1,
        spatial_transform_revision: 1,
        observed_at_headset: ts_hs,
        pose_time_headset: ts_hs,
        target_display_time_headset: ts_hs,
        received_at_pc: now_pc,
        observed_at_pc: now_pc,
        pose_time_pc: now_pc,
        target_display_time_pc: now_pc,
        mapping_uncertainty: DurationNs::new(0),
        head,
    }
}

#[test]
fn godot_unity_full_openxr_session_over_real_unix_sockets() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let feedback = ServerFrameFeedbackMsg {
        config_revision: 1,
        recommended_eye_width: 1600,
        recommended_eye_height: 1728,
        active_refresh_millihz: 120_000,
        released_image_id: 0,
        dropped_late_frames: 0,
        sharpness_mille: 300,
        mip_lod_bias_mille: -200,
        pace_divisor: 2, // 120 Hz / 2 = 60 Hz SSW period (~16.666 ms)
        jitter_mode: JitterMode::Off,
    };
    let optics = ServerOpticsMsg {
        optics: HeadsetOptics {
            ipd_meters: 0.068,
            left_fov_rad: [-0.90, 0.78, 0.84, -0.86],
            right_fov_rad: [-0.78, 0.90, 0.84, -0.86],
        },
    };
    let server = MockSnailServer::start("full", feedback, optics);

    // Publish Quest HMD pose + Left/Right Touch Plus controller states into Canal A.
    let now_pc = SystemMonotonicClock.now().unwrap();
    let head_update = make_pose_update(
        1,
        42,
        tracked_sample(
            [0.15, 1.72, -0.35],
            [0.0, 0.0, 0.0, 1.0],
            [0.1, 0.0, -0.2],
            [0.0, 0.5, 0.0],
        ),
        now_pc,
    );
    server
        .pose_slot
        .try_publish_head(head_update)
        .expect("publish head");

    let left_ctrl = TouchPlusControllerState {
        connected: true,
        sample: tracked_sample(
            [-0.25, 1.15, -0.40],
            [0.0, 0.0, 0.0, 1.0],
            [0.3, -0.1, 0.2],
            [0.0, 0.0, 0.4],
        ),
        buttons_pressed: touch_plus_buttons::X | touch_plus_buttons::MENU,
        buttons_touched: touch_plus_buttons::X | touch_plus_buttons::THUMBREST,
        trigger: 0.20,
        grip: 0.62,
        thumbstick: [0.45, -0.75],
    };
    let right_ctrl = TouchPlusControllerState {
        connected: true,
        sample: tracked_sample(
            [0.30, 1.20, -0.45],
            [0.0, 0.0, 0.0, 1.0],
            [-0.2, 0.4, 0.0],
            [0.1, -0.2, 0.0],
        ),
        buttons_pressed: touch_plus_buttons::A | touch_plus_buttons::TRIGGER_CLICK,
        buttons_touched: touch_plus_buttons::A | touch_plus_buttons::TRIGGER_CLICK,
        trigger: 0.85,
        grip: 0.10,
        thumbstick: [-0.25, 0.50],
    };
    server
        .pose_slot
        .try_publish_controllers(left_ctrl, right_ctrl)
        .expect("publish controllers");

    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: Some(server.pose_path.clone()),
        frame_socket: Some(server.frame_path.clone()),
        allow_virtual_swapchain: true,
        disable_auto_discovery: true,
    });

    let get_proc = negotiate_get_proc();

    unsafe {
        // 1. Enumerate instance extensions via null instance.
        let enum_ext: xr::pfn::EnumerateInstanceExtensionProperties = load_fn(
            get_proc,
            xr::Instance::NULL,
            c"xrEnumerateInstanceExtensionProperties",
        );
        let mut ext_count = 0_u32;
        assert_eq!(
            enum_ext(ptr::null(), 0, &mut ext_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut ext_props = vec![
            xr::ExtensionProperties {
                ty: xr::ExtensionProperties::TYPE,
                next: ptr::null_mut(),
                extension_name: [0; xr::MAX_EXTENSION_NAME_SIZE],
                extension_version: 0,
            };
            ext_count as usize
        ];
        assert_eq!(
            enum_ext(
                ptr::null(),
                ext_count,
                &mut ext_count,
                ext_props.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        let names: Vec<String> = ext_props
            .iter()
            .map(|p| {
                CStr::from_ptr(p.extension_name.as_ptr())
                    .to_str()
                    .unwrap()
                    .to_owned()
            })
            .collect();
        for required in [
            "XR_MND_headless",
            "XR_KHR_vulkan_enable",
            "XR_KHR_vulkan_enable2",
            "XR_META_touch_controller_plus",
            "XR_KHR_convert_timespec_time",
        ] {
            assert!(
                names.iter().any(|n| n == required),
                "missing extension {required} in {names:?}"
            );
        }

        // 2. Create OpenXR instance (Godot/Unity style).
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let enabled_exts = [
            xr::MND_HEADLESS_EXTENSION_NAME.as_ptr().cast::<c_char>(),
            xr::META_TOUCH_CONTROLLER_PLUS_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
            xr::KHR_CONVERT_TIMESPEC_TIME_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
        ];
        let inst_ci = xr::InstanceCreateInfo {
            ty: xr::InstanceCreateInfo::TYPE,
            next: ptr::null(),
            create_flags: xr::InstanceCreateFlags::EMPTY,
            application_info: xr::ApplicationInfo {
                application_name: copy_fixed_str("SnailXR Vertical Slice Test"),
                application_version: 1,
                engine_name: copy_fixed_str("Godot/Unity Test Harness"),
                engine_version: 1,
                api_version: xr::Version::new(1, 0, 34),
            },
            enabled_api_layer_count: 0,
            enabled_api_layer_names: ptr::null(),
            enabled_extension_count: enabled_exts.len() as u32,
            enabled_extension_names: enabled_exts.as_ptr(),
        };
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(&inst_ci, &mut instance),
            xr::Result::SUCCESS
        );
        assert_ne!(instance, xr::Instance::NULL);

        // Load runtime entrypoints.
        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");
        let get_inst_props: xr::pfn::GetInstanceProperties =
            load_fn(get_proc, instance, c"xrGetInstanceProperties");
        let result_to_str: xr::pfn::ResultToString =
            load_fn(get_proc, instance, c"xrResultToString");
        let struct_to_str: xr::pfn::StructureTypeToString =
            load_fn(get_proc, instance, c"xrStructureTypeToString");
        let get_system: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let get_sys_props: xr::pfn::GetSystemProperties =
            load_fn(get_proc, instance, c"xrGetSystemProperties");
        let enum_views: xr::pfn::EnumerateViewConfigurationViews =
            load_fn(get_proc, instance, c"xrEnumerateViewConfigurationViews");
        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let destroy_session: xr::pfn::DestroySession =
            load_fn(get_proc, instance, c"xrDestroySession");
        let begin_session: xr::pfn::BeginSession = load_fn(get_proc, instance, c"xrBeginSession");
        let request_exit: xr::pfn::RequestExitSession =
            load_fn(get_proc, instance, c"xrRequestExitSession");
        let end_session: xr::pfn::EndSession = load_fn(get_proc, instance, c"xrEndSession");
        let poll_event: xr::pfn::PollEvent = load_fn(get_proc, instance, c"xrPollEvent");
        let enum_ref_spaces: xr::pfn::EnumerateReferenceSpaces =
            load_fn(get_proc, instance, c"xrEnumerateReferenceSpaces");
        let create_ref_space: xr::pfn::CreateReferenceSpace =
            load_fn(get_proc, instance, c"xrCreateReferenceSpace");
        let get_bounds: xr::pfn::GetReferenceSpaceBoundsRect =
            load_fn(get_proc, instance, c"xrGetReferenceSpaceBoundsRect");
        let destroy_space: xr::pfn::DestroySpace = load_fn(get_proc, instance, c"xrDestroySpace");
        let locate_space: xr::pfn::LocateSpace = load_fn(get_proc, instance, c"xrLocateSpace");
        let locate_views: xr::pfn::LocateViews = load_fn(get_proc, instance, c"xrLocateViews");
        let str_to_path: xr::pfn::StringToPath = load_fn(get_proc, instance, c"xrStringToPath");
        let path_to_str: xr::pfn::PathToString = load_fn(get_proc, instance, c"xrPathToString");
        let create_action_set: xr::pfn::CreateActionSet =
            load_fn(get_proc, instance, c"xrCreateActionSet");
        let destroy_action_set: xr::pfn::DestroyActionSet =
            load_fn(get_proc, instance, c"xrDestroyActionSet");
        let create_action: xr::pfn::CreateAction = load_fn(get_proc, instance, c"xrCreateAction");
        let destroy_action: xr::pfn::DestroyAction =
            load_fn(get_proc, instance, c"xrDestroyAction");
        let suggest_bindings: xr::pfn::SuggestInteractionProfileBindings =
            load_fn(get_proc, instance, c"xrSuggestInteractionProfileBindings");
        let attach_sets: xr::pfn::AttachSessionActionSets =
            load_fn(get_proc, instance, c"xrAttachSessionActionSets");
        let get_current_profile: xr::pfn::GetCurrentInteractionProfile =
            load_fn(get_proc, instance, c"xrGetCurrentInteractionProfile");
        let sync_actions: xr::pfn::SyncActions = load_fn(get_proc, instance, c"xrSyncActions");
        let get_bool: xr::pfn::GetActionStateBoolean =
            load_fn(get_proc, instance, c"xrGetActionStateBoolean");
        let get_float: xr::pfn::GetActionStateFloat =
            load_fn(get_proc, instance, c"xrGetActionStateFloat");
        let get_vec2: xr::pfn::GetActionStateVector2f =
            load_fn(get_proc, instance, c"xrGetActionStateVector2f");
        let get_pose_state: xr::pfn::GetActionStatePose =
            load_fn(get_proc, instance, c"xrGetActionStatePose");
        let create_action_space: xr::pfn::CreateActionSpace =
            load_fn(get_proc, instance, c"xrCreateActionSpace");
        let enum_bound_sources: xr::pfn::EnumerateBoundSourcesForAction =
            load_fn(get_proc, instance, c"xrEnumerateBoundSourcesForAction");
        let get_localized_name: xr::pfn::GetInputSourceLocalizedName =
            load_fn(get_proc, instance, c"xrGetInputSourceLocalizedName");
        let apply_haptics: xr::pfn::ApplyHapticFeedback =
            load_fn(get_proc, instance, c"xrApplyHapticFeedback");
        let stop_haptics: xr::pfn::StopHapticFeedback =
            load_fn(get_proc, instance, c"xrStopHapticFeedback");
        let enum_formats: xr::pfn::EnumerateSwapchainFormats =
            load_fn(get_proc, instance, c"xrEnumerateSwapchainFormats");
        let create_swapchain: xr::pfn::CreateSwapchain =
            load_fn(get_proc, instance, c"xrCreateSwapchain");
        let destroy_swapchain: xr::pfn::DestroySwapchain =
            load_fn(get_proc, instance, c"xrDestroySwapchain");
        let enum_images: xr::pfn::EnumerateSwapchainImages =
            load_fn(get_proc, instance, c"xrEnumerateSwapchainImages");
        let acquire_image: xr::pfn::AcquireSwapchainImage =
            load_fn(get_proc, instance, c"xrAcquireSwapchainImage");
        let wait_image: xr::pfn::WaitSwapchainImage =
            load_fn(get_proc, instance, c"xrWaitSwapchainImage");
        let release_image: xr::pfn::ReleaseSwapchainImage =
            load_fn(get_proc, instance, c"xrReleaseSwapchainImage");
        let wait_frame: xr::pfn::WaitFrame = load_fn(get_proc, instance, c"xrWaitFrame");
        let begin_frame: xr::pfn::BeginFrame = load_fn(get_proc, instance, c"xrBeginFrame");
        let end_frame: xr::pfn::EndFrame = load_fn(get_proc, instance, c"xrEndFrame");

        // Verify instance/string helpers & system properties.
        let mut ip = xr::InstanceProperties {
            ty: xr::InstanceProperties::TYPE,
            next: ptr::null_mut(),
            runtime_version: xr::Version::from_raw(0),
            runtime_name: [0; xr::MAX_RUNTIME_NAME_SIZE],
        };
        assert_eq!(get_inst_props(instance, &mut ip), xr::Result::SUCCESS);
        assert_eq!(
            CStr::from_ptr(ip.runtime_name.as_ptr()).to_str().unwrap(),
            "SnailXR OpenXR Runtime"
        );

        let mut res_buf = [0 as c_char; xr::MAX_RESULT_STRING_SIZE];
        assert_eq!(
            result_to_str(instance, xr::Result::SUCCESS, res_buf.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        assert_eq!(
            CStr::from_ptr(res_buf.as_ptr()).to_str().unwrap(),
            "XR_SUCCESS"
        );
        let mut st_buf = [0 as c_char; xr::MAX_STRUCTURE_NAME_SIZE];
        assert_eq!(
            struct_to_str(
                instance,
                xr::StructureType::SESSION_CREATE_INFO,
                st_buf.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        assert!(CStr::from_ptr(st_buf.as_ptr())
            .to_str()
            .unwrap()
            .contains("SESSION_CREATE_INFO"));

        let sys_info = xr::SystemGetInfo {
            ty: xr::SystemGetInfo::TYPE,
            next: ptr::null(),
            form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
        };
        let mut system_id = xr::SystemId::NULL;
        assert_eq!(
            get_system(instance, &sys_info, &mut system_id),
            xr::Result::SUCCESS
        );
        let mut sys_props = xr::SystemProperties {
            ty: xr::SystemProperties::TYPE,
            next: ptr::null_mut(),
            system_id: xr::SystemId::NULL,
            vendor_id: 0,
            system_name: [0; xr::MAX_SYSTEM_NAME_SIZE],
            graphics_properties: xr::SystemGraphicsProperties {
                max_swapchain_image_width: 0,
                max_swapchain_image_height: 0,
                max_layer_count: 0,
            },
            tracking_properties: xr::SystemTrackingProperties {
                orientation_tracking: xr::FALSE,
                position_tracking: xr::FALSE,
            },
        };
        assert_eq!(
            get_sys_props(instance, system_id, &mut sys_props),
            xr::Result::SUCCESS
        );
        assert_eq!(
            sys_props.graphics_properties.max_swapchain_image_width,
            4096
        );
        assert_eq!(sys_props.tracking_properties.position_tracking, xr::TRUE);

        let mut chained = xr::SystemHandTrackingPropertiesEXT {
            ty: xr::SystemHandTrackingPropertiesEXT::TYPE,
            next: ptr::null_mut(),
            supports_hand_tracking: xr::FALSE,
        };
        sys_props.next = ptr::addr_of_mut!(chained).cast();
        assert_eq!(
            get_sys_props(instance, system_id, &mut sys_props),
            xr::Result::SUCCESS
        );
        assert_eq!(chained.supports_hand_tracking, xr::FALSE);

        let workers: Vec<_> = (0..4)
            .map(|_| {
                let instance_raw = instance.into_raw();
                let system_raw = system_id.into_raw();
                thread::spawn(move || {
                    let mut props = xr::SystemProperties {
                        ty: xr::SystemProperties::TYPE,
                        next: ptr::null_mut(),
                        system_id: xr::SystemId::NULL,
                        vendor_id: 0,
                        system_name: [0; xr::MAX_SYSTEM_NAME_SIZE],
                        graphics_properties: xr::SystemGraphicsProperties {
                            max_swapchain_image_width: 0,
                            max_swapchain_image_height: 0,
                            max_layer_count: 0,
                        },
                        tracking_properties: xr::SystemTrackingProperties {
                            orientation_tracking: xr::FALSE,
                            position_tracking: xr::FALSE,
                        },
                    };
                    (0..2000).all(|_| {
                        get_sys_props(
                            xr::Instance::from_raw(instance_raw),
                            xr::SystemId::from_raw(system_raw),
                            &mut props,
                        ) == xr::Result::SUCCESS
                    })
                })
            })
            .collect();
        for worker in workers {
            assert!(worker.join().expect("worker panicked"));
        }

        // 3. Create Session -> connects live IPC workers to mock pose.sock + frame.sock.
        let session_ci = xr::SessionCreateInfo {
            ty: xr::SessionCreateInfo::TYPE,
            next: ptr::null(),
            create_flags: xr::SessionCreateFlags::EMPTY,
            system_id,
        };
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(instance, &session_ci, &mut session),
            xr::Result::SUCCESS
        );

        // Wait briefly for server feedback & pose to settle, then verify view descriptions reflect 1600x1728.
        let mut view_cfgs = [xr::ViewConfigurationView {
            ty: xr::ViewConfigurationView::TYPE,
            next: ptr::null_mut(),
            recommended_image_rect_width: 0,
            recommended_image_rect_height: 0,
            max_image_rect_width: 0,
            max_image_rect_height: 0,
            recommended_swapchain_sample_count: 0,
            max_swapchain_sample_count: 0,
        }; 2];
        let mut view_count = 0_u32;
        assert_eq!(
            enum_views(
                instance,
                system_id,
                xr::ViewConfigurationType::PRIMARY_STEREO,
                2,
                &mut view_count,
                view_cfgs.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(view_count, 2);
        assert_eq!(view_cfgs[0].recommended_image_rect_width, 1600);
        assert_eq!(view_cfgs[0].recommended_image_rect_height, 1728);

        // Poll initial IDLE + READY events.
        let mut polled_states = Vec::new();
        loop {
            let mut ev = xr::EventDataBuffer {
                ty: xr::EventDataBuffer::TYPE,
                next: ptr::null(),
                varying: [0; 4000],
            };
            let r = poll_event(instance, &mut ev);
            if r == xr::Result::EVENT_UNAVAILABLE {
                break;
            }
            assert_eq!(r, xr::Result::SUCCESS);
            if ev.ty == xr::EventDataSessionStateChanged::TYPE {
                let s = &*(&ev as *const xr::EventDataBuffer)
                    .cast::<xr::EventDataSessionStateChanged>();
                polled_states.push(s.state);
            }
        }
        assert_eq!(
            polled_states,
            vec![xr::SessionState::IDLE, xr::SessionState::READY]
        );

        // 4. Reference spaces & STAGE bounds.
        let mut ref_count = 0_u32;
        assert_eq!(
            enum_ref_spaces(session, 0, &mut ref_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut ref_types = vec![xr::ReferenceSpaceType::VIEW; ref_count as usize];
        assert_eq!(
            enum_ref_spaces(session, ref_count, &mut ref_count, ref_types.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        assert!(ref_types.contains(&xr::ReferenceSpaceType::STAGE));
        assert!(ref_types.contains(&xr::ReferenceSpaceType::LOCAL));
        assert!(ref_types.contains(&xr::ReferenceSpaceType::VIEW));

        let mut bounds = xr::Extent2Df::default();
        assert_eq!(
            get_bounds(session, xr::ReferenceSpaceType::STAGE, &mut bounds),
            xr::Result::SUCCESS
        );
        assert_eq!(bounds.width, 2.0);
        assert_eq!(bounds.height, 2.0);
        assert_eq!(
            get_bounds(session, xr::ReferenceSpaceType::LOCAL, &mut bounds),
            xr::Result::SPACE_BOUNDS_UNAVAILABLE
        );

        let make_space = |kind: xr::ReferenceSpaceType| {
            let ci = xr::ReferenceSpaceCreateInfo {
                ty: xr::ReferenceSpaceCreateInfo::TYPE,
                next: ptr::null(),
                reference_space_type: kind,
                pose_in_reference_space: identity_xr_pose(),
            };
            let mut sp = xr::Space::NULL;
            assert_eq!(create_ref_space(session, &ci, &mut sp), xr::Result::SUCCESS);
            sp
        };
        let stage_space = make_space(xr::ReferenceSpaceType::STAGE);
        let local_space = make_space(xr::ReferenceSpaceType::LOCAL);
        let view_space = make_space(xr::ReferenceSpaceType::VIEW);

        // 5. Action Set, Actions, Touch Plus + Oculus Touch + KHR Simple bindings & Haptics.
        let left_hand_path = string_to_path(str_to_path, instance, "/user/hand/left");
        let right_hand_path = string_to_path(str_to_path, instance, "/user/hand/right");
        assert_eq!(
            path_to_string(path_to_str, instance, left_hand_path),
            "/user/hand/left"
        );
        let both_hands = [left_hand_path, right_hand_path];

        let set_ci = xr::ActionSetCreateInfo {
            ty: xr::ActionSetCreateInfo::TYPE,
            next: ptr::null(),
            action_set_name: copy_fixed_str("gameplay"),
            localized_action_set_name: copy_fixed_str("Gameplay"),
            priority: 0,
        };
        let mut action_set = xr::ActionSet::NULL;
        assert_eq!(
            create_action_set(instance, &set_ci, &mut action_set),
            xr::Result::SUCCESS
        );

        let make_action = |name: &str, ty: xr::ActionType, subactions: &[xr::Path]| {
            let ci = xr::ActionCreateInfo {
                ty: xr::ActionCreateInfo::TYPE,
                next: ptr::null(),
                action_name: copy_fixed_str(name),
                action_type: ty,
                count_subaction_paths: subactions.len() as u32,
                subaction_paths: if subactions.is_empty() {
                    ptr::null()
                } else {
                    subactions.as_ptr()
                },
                localized_action_name: copy_fixed_str(name),
            };
            let mut act = xr::Action::NULL;
            assert_eq!(
                create_action(action_set, &ci, &mut act),
                xr::Result::SUCCESS
            );
            act
        };

        let act_primary = make_action("primary_btn", xr::ActionType::BOOLEAN_INPUT, &both_hands);
        let act_trigger = make_action("trigger_val", xr::ActionType::FLOAT_INPUT, &both_hands);
        let act_grip_val = make_action("grip_val", xr::ActionType::FLOAT_INPUT, &both_hands);
        let act_stick = make_action("thumbstick", xr::ActionType::VECTOR2F_INPUT, &both_hands);
        let act_grip_pose = make_action("grip_pose", xr::ActionType::POSE_INPUT, &both_hands);
        let act_aim_pose = make_action("aim_pose", xr::ActionType::POSE_INPUT, &both_hands);
        let act_haptic = make_action("haptic", xr::ActionType::VIBRATION_OUTPUT, &both_hands);

        // Suggest all three profiles; Meta Touch Controller Plus must take highest priority.
        let p_simple = string_to_path(
            str_to_path,
            instance,
            "/interaction_profiles/khr/simple_controller",
        );
        let p_oculus = string_to_path(
            str_to_path,
            instance,
            "/interaction_profiles/oculus/touch_controller",
        );
        let p_plus = string_to_path(
            str_to_path,
            instance,
            "/interaction_profiles/meta/touch_controller_plus",
        );

        let simple_bindings = [
            xr::ActionSuggestedBinding {
                action: act_primary,
                binding: string_to_path(
                    str_to_path,
                    instance,
                    "/user/hand/right/input/select/click",
                ),
            },
            xr::ActionSuggestedBinding {
                action: act_grip_pose,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/input/grip/pose"),
            },
        ];
        assert_eq!(
            suggest_bindings(
                instance,
                &xr::InteractionProfileSuggestedBinding {
                    ty: xr::InteractionProfileSuggestedBinding::TYPE,
                    next: ptr::null(),
                    interaction_profile: p_simple,
                    count_suggested_bindings: simple_bindings.len() as u32,
                    suggested_bindings: simple_bindings.as_ptr(),
                }
            ),
            xr::Result::SUCCESS
        );

        let plus_bindings = [
            xr::ActionSuggestedBinding {
                action: act_primary,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/input/x/click"),
            },
            xr::ActionSuggestedBinding {
                action: act_primary,
                binding: string_to_path(str_to_path, instance, "/user/hand/right/input/a/click"),
            },
            xr::ActionSuggestedBinding {
                action: act_trigger,
                binding: string_to_path(
                    str_to_path,
                    instance,
                    "/user/hand/left/input/trigger/value",
                ),
            },
            xr::ActionSuggestedBinding {
                action: act_trigger,
                binding: string_to_path(
                    str_to_path,
                    instance,
                    "/user/hand/right/input/trigger/value",
                ),
            },
            xr::ActionSuggestedBinding {
                action: act_grip_val,
                binding: string_to_path(
                    str_to_path,
                    instance,
                    "/user/hand/left/input/squeeze/value",
                ),
            },
            xr::ActionSuggestedBinding {
                action: act_stick,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/input/thumbstick"),
            },
            xr::ActionSuggestedBinding {
                action: act_stick,
                binding: string_to_path(str_to_path, instance, "/user/hand/right/input/thumbstick"),
            },
            xr::ActionSuggestedBinding {
                action: act_grip_pose,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/input/grip/pose"),
            },
            xr::ActionSuggestedBinding {
                action: act_aim_pose,
                binding: string_to_path(str_to_path, instance, "/user/hand/right/input/aim/pose"),
            },
            xr::ActionSuggestedBinding {
                action: act_haptic,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/output/haptic"),
            },
            xr::ActionSuggestedBinding {
                action: act_haptic,
                binding: string_to_path(str_to_path, instance, "/user/hand/right/output/haptic"),
            },
        ];
        // Also suggest Oculus Touch to confirm Touch Plus wins priority.
        assert_eq!(
            suggest_bindings(
                instance,
                &xr::InteractionProfileSuggestedBinding {
                    ty: xr::InteractionProfileSuggestedBinding::TYPE,
                    next: ptr::null(),
                    interaction_profile: p_oculus,
                    count_suggested_bindings: plus_bindings.len() as u32,
                    suggested_bindings: plus_bindings.as_ptr(),
                }
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            suggest_bindings(
                instance,
                &xr::InteractionProfileSuggestedBinding {
                    ty: xr::InteractionProfileSuggestedBinding::TYPE,
                    next: ptr::null(),
                    interaction_profile: p_plus,
                    count_suggested_bindings: plus_bindings.len() as u32,
                    suggested_bindings: plus_bindings.as_ptr(),
                }
            ),
            xr::Result::SUCCESS
        );

        assert_eq!(
            attach_sets(
                session,
                &xr::SessionActionSetsAttachInfo {
                    ty: xr::SessionActionSetsAttachInfo::TYPE,
                    next: ptr::null(),
                    count_action_sets: 1,
                    action_sets: &action_set,
                }
            ),
            xr::Result::SUCCESS
        );

        // Verify InteractionProfileChanged event was queued and Touch Plus is active.
        let mut ev = xr::EventDataBuffer {
            ty: xr::EventDataBuffer::TYPE,
            next: ptr::null(),
            varying: [0; 4000],
        };
        assert_eq!(poll_event(instance, &mut ev), xr::Result::SUCCESS);
        assert_eq!(ev.ty, xr::EventDataInteractionProfileChanged::TYPE);

        let mut prof_state = xr::InteractionProfileState {
            ty: xr::InteractionProfileState::TYPE,
            next: ptr::null_mut(),
            interaction_profile: xr::Path::NULL,
        };
        assert_eq!(
            get_current_profile(session, right_hand_path, &mut prof_state),
            xr::Result::SUCCESS
        );
        assert_eq!(
            path_to_string(path_to_str, instance, prof_state.interaction_profile),
            "/interaction_profiles/meta/touch_controller_plus"
        );

        // Enumerate bound sources + localized name (used by Unity/Godot UI).
        let mut bound_count = 0_u32;
        let bound_info = xr::BoundSourcesForActionEnumerateInfo {
            ty: xr::BoundSourcesForActionEnumerateInfo::TYPE,
            next: ptr::null(),
            action: act_primary,
        };
        assert_eq!(
            enum_bound_sources(session, &bound_info, 0, &mut bound_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        assert_eq!(bound_count, 2);
        let mut bound_paths = vec![xr::Path::NULL; bound_count as usize];
        assert_eq!(
            enum_bound_sources(
                session,
                &bound_info,
                bound_count,
                &mut bound_count,
                bound_paths.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        let mut loc_count = 0_u32;
        let loc_info = xr::InputSourceLocalizedNameGetInfo {
            ty: xr::InputSourceLocalizedNameGetInfo::TYPE,
            next: ptr::null(),
            source_path: bound_paths[1],
            which_components: xr::InputSourceLocalizedNameFlags::USER_PATH
                | xr::InputSourceLocalizedNameFlags::COMPONENT,
        };
        assert_eq!(
            get_localized_name(session, &loc_info, 0, &mut loc_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut loc_buf = vec![0 as c_char; loc_count as usize];
        assert_eq!(
            get_localized_name(
                session,
                &loc_info,
                loc_count,
                &mut loc_count,
                loc_buf.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        let loc_str = CStr::from_ptr(loc_buf.as_ptr()).to_str().unwrap();
        assert!(
            loc_str.contains("Right Hand") && loc_str.contains("A Button"),
            "got {loc_str}"
        );

        // Create action spaces (left grip, right aim).
        let mut left_grip_space = xr::Space::NULL;
        assert_eq!(
            create_action_space(
                session,
                &xr::ActionSpaceCreateInfo {
                    ty: xr::ActionSpaceCreateInfo::TYPE,
                    next: ptr::null(),
                    action: act_grip_pose,
                    subaction_path: left_hand_path,
                    pose_in_action_space: identity_xr_pose(),
                },
                &mut left_grip_space
            ),
            xr::Result::SUCCESS
        );
        let mut right_aim_space = xr::Space::NULL;
        assert_eq!(
            create_action_space(
                session,
                &xr::ActionSpaceCreateInfo {
                    ty: xr::ActionSpaceCreateInfo::TYPE,
                    next: ptr::null(),
                    action: act_aim_pose,
                    subaction_path: right_hand_path,
                    pose_in_action_space: identity_xr_pose(),
                },
                &mut right_aim_space
            ),
            xr::Result::SUCCESS
        );

        // 6. Begin session -> SYNCHRONIZED -> VISIBLE -> FOCUSED.
        assert_eq!(
            begin_session(
                session,
                &xr::SessionBeginInfo {
                    ty: xr::SessionBeginInfo::TYPE,
                    next: ptr::null(),
                    primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                }
            ),
            xr::Result::SUCCESS
        );
        let mut begin_states = Vec::new();
        loop {
            let mut ev = xr::EventDataBuffer {
                ty: xr::EventDataBuffer::TYPE,
                next: ptr::null(),
                varying: [0; 4000],
            };
            if poll_event(instance, &mut ev) == xr::Result::EVENT_UNAVAILABLE {
                break;
            }
            let s =
                &*(&ev as *const xr::EventDataBuffer).cast::<xr::EventDataSessionStateChanged>();
            begin_states.push(s.state);
        }
        assert_eq!(
            begin_states,
            vec![
                xr::SessionState::SYNCHRONIZED,
                xr::SessionState::VISIBLE,
                xr::SessionState::FOCUSED,
            ]
        );

        // 7. Create Left/Right SRGB color swapchains + D32 depth swapchain -> registers 6 FDs on frame.sock.
        let mut fmt_count = 0_u32;
        assert_eq!(
            enum_formats(session, 0, &mut fmt_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut fmts = vec![0_i64; fmt_count as usize];
        assert_eq!(
            enum_formats(session, fmt_count, &mut fmt_count, fmts.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        assert!(fmts.contains(&(vk::Format::R8G8B8A8_SRGB.as_raw() as i64)));
        assert!(fmts.contains(&(vk::Format::D32_SFLOAT.as_raw() as i64)));

        let make_swapchain = |format: vk::Format, usage: xr::SwapchainUsageFlags| {
            let mut sc = xr::Swapchain::NULL;
            let ci = xr::SwapchainCreateInfo {
                ty: xr::SwapchainCreateInfo::TYPE,
                next: ptr::null(),
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: usage,
                format: format.as_raw() as i64,
                sample_count: 1,
                width: 1600,
                height: 1728,
                face_count: 1,
                array_size: 1,
                mip_count: 1,
            };
            assert_eq!(create_swapchain(session, &ci, &mut sc), xr::Result::SUCCESS);
            let mut img_count = 0_u32;
            assert_eq!(
                enum_images(sc, 0, &mut img_count, ptr::null_mut()),
                xr::Result::SUCCESS
            );
            assert_eq!(img_count, 3);
            let mut vk_imgs = [xr::SwapchainImageVulkanKHR {
                ty: xr::SwapchainImageVulkanKHR::TYPE,
                next: ptr::null_mut(),
                image: 0,
            }; 3];
            assert_eq!(
                enum_images(
                    sc,
                    3,
                    &mut img_count,
                    vk_imgs.as_mut_ptr().cast::<xr::SwapchainImageBaseHeader>()
                ),
                xr::Result::SUCCESS
            );
            assert!(vk_imgs.iter().all(|i| i.image != 0));
            sc
        };

        let left_sc = make_swapchain(
            vk::Format::R8G8B8A8_SRGB,
            xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
        );
        let right_sc = make_swapchain(
            vk::Format::R8G8B8A8_SRGB,
            xr::SwapchainUsageFlags::COLOR_ATTACHMENT | xr::SwapchainUsageFlags::SAMPLED,
        );
        let depth_sc = make_swapchain(
            vk::Format::D32_SFLOAT,
            xr::SwapchainUsageFlags::DEPTH_STENCIL_ATTACHMENT,
        );

        // 8. Sync actions & verify Touch Plus state + haptics + space locations + 2 stereo frames!
        let active_set = xr::ActiveActionSet {
            action_set,
            subaction_path: xr::Path::NULL,
        };
        assert_eq!(
            sync_actions(
                session,
                &xr::ActionsSyncInfo {
                    ty: xr::ActionsSyncInfo::TYPE,
                    next: ptr::null(),
                    count_active_action_sets: 1,
                    active_action_sets: &active_set,
                }
            ),
            xr::Result::SUCCESS
        );

        let mut btn_a = xr::ActionStateBoolean {
            ty: xr::ActionStateBoolean::TYPE,
            next: ptr::null_mut(),
            current_state: xr::FALSE,
            changed_since_last_sync: xr::FALSE,
            last_change_time: xr::Time::from_nanos(0),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_bool(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: act_primary,
                    subaction_path: right_hand_path,
                },
                &mut btn_a
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(btn_a.is_active, xr::TRUE);
        assert_eq!(btn_a.current_state, xr::TRUE);
        assert_eq!(btn_a.changed_since_last_sync, xr::TRUE);

        let mut trig_r = xr::ActionStateFloat {
            ty: xr::ActionStateFloat::TYPE,
            next: ptr::null_mut(),
            current_state: 0.0,
            changed_since_last_sync: xr::FALSE,
            last_change_time: xr::Time::from_nanos(0),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_float(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: act_trigger,
                    subaction_path: right_hand_path,
                },
                &mut trig_r
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(trig_r.is_active, xr::TRUE);
        assert!((trig_r.current_state - 0.85).abs() < 1e-4);

        let mut grip_l = xr::ActionStateFloat {
            ty: xr::ActionStateFloat::TYPE,
            next: ptr::null_mut(),
            current_state: 0.0,
            changed_since_last_sync: xr::FALSE,
            last_change_time: xr::Time::from_nanos(0),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_float(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: act_grip_val,
                    subaction_path: left_hand_path,
                },
                &mut grip_l
            ),
            xr::Result::SUCCESS
        );
        assert!((grip_l.current_state - 0.62).abs() < 1e-4);

        let mut stick_l = xr::ActionStateVector2f {
            ty: xr::ActionStateVector2f::TYPE,
            next: ptr::null_mut(),
            current_state: xr::Vector2f::default(),
            changed_since_last_sync: xr::FALSE,
            last_change_time: xr::Time::from_nanos(0),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_vec2(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: act_stick,
                    subaction_path: left_hand_path,
                },
                &mut stick_l
            ),
            xr::Result::SUCCESS
        );
        assert!((stick_l.current_state.x - 0.45).abs() < 1e-4);
        assert!((stick_l.current_state.y - (-0.75)).abs() < 1e-4);

        let mut pose_st = xr::ActionStatePose {
            ty: xr::ActionStatePose::TYPE,
            next: ptr::null_mut(),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_pose_state(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: act_grip_pose,
                    subaction_path: left_hand_path,
                },
                &mut pose_st
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(pose_st.is_active, xr::TRUE);

        // Send haptic pulse + stop haptic -> verified received on pose.sock mock server.
        let vib = xr::HapticVibration {
            ty: xr::HapticVibration::TYPE,
            next: ptr::null(),
            duration: xr::Duration::from_nanos(20_000_000),
            frequency: 180.0,
            amplitude: 0.75,
        };
        assert_eq!(
            apply_haptics(
                session,
                &xr::HapticActionInfo {
                    ty: xr::HapticActionInfo::TYPE,
                    next: ptr::null(),
                    action: act_haptic,
                    subaction_path: right_hand_path,
                },
                (&vib as *const xr::HapticVibration).cast::<xr::HapticBaseHeader>(),
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            stop_haptics(
                session,
                &xr::HapticActionInfo {
                    ty: xr::HapticActionInfo::TYPE,
                    next: ptr::null(),
                    action: act_haptic,
                    subaction_path: left_hand_path,
                }
            ),
            xr::Result::SUCCESS
        );

        // Run 2 stereo frames and verify views, spaces, velocities, and frame.sock messages.
        for frame_i in 0..2 {
            let mut frame_state = xr::FrameState {
                ty: xr::FrameState::TYPE,
                next: ptr::null_mut(),
                predicted_display_time: xr::Time::from_nanos(0),
                predicted_display_period: xr::Duration::from_nanos(0),
                should_render: xr::FALSE,
            };
            assert_eq!(
                wait_frame(session, ptr::null(), &mut frame_state),
                xr::Result::SUCCESS
            );
            assert_eq!(frame_state.should_render, xr::TRUE);
            // 120 Hz with SSW pace_divisor = 2 => 16_666_666 ns.
            assert_eq!(frame_state.predicted_display_period.as_nanos(), 16_666_666);

            let t = frame_state.predicted_display_time;
            if frame_i == 0 {
                // Locate VIEW in STAGE and LOCAL + velocity.
                let mut vel = xr::SpaceVelocity {
                    ty: xr::SpaceVelocity::TYPE,
                    next: ptr::null_mut(),
                    velocity_flags: xr::SpaceVelocityFlags::EMPTY,
                    linear_velocity: xr::Vector3f::default(),
                    angular_velocity: xr::Vector3f::default(),
                };
                let mut loc = xr::SpaceLocation {
                    ty: xr::SpaceLocation::TYPE,
                    next: (&mut vel as *mut xr::SpaceVelocity).cast(),
                    location_flags: xr::SpaceLocationFlags::EMPTY,
                    pose: identity_xr_pose(),
                };
                assert_eq!(
                    locate_space(view_space, stage_space, t, &mut loc),
                    xr::Result::SUCCESS
                );
                assert!((loc.pose.position.x - 0.15).abs() < 1e-4);
                assert!((loc.pose.position.y - 1.72).abs() < 1e-4);
                assert!((loc.pose.position.z - (-0.35)).abs() < 1e-4);
                assert!(vel
                    .velocity_flags
                    .contains(xr::SpaceVelocityFlags::LINEAR_VALID));
                assert!((vel.linear_velocity.x - 0.1).abs() < 1e-4);

                let mut loc_local = xr::SpaceLocation {
                    ty: xr::SpaceLocation::TYPE,
                    next: ptr::null_mut(),
                    location_flags: xr::SpaceLocationFlags::EMPTY,
                    pose: identity_xr_pose(),
                };
                assert_eq!(
                    locate_space(view_space, local_space, t, &mut loc_local),
                    xr::Result::SUCCESS
                );
                // LOCAL sits at y = 1.60 in STAGE -> 1.72 - 1.60 = 0.12.
                assert!((loc_local.pose.position.y - 0.12).abs() < 1e-4);

                // Locate left grip action space and right aim action space in STAGE.
                let mut left_loc = xr::SpaceLocation {
                    ty: xr::SpaceLocation::TYPE,
                    next: ptr::null_mut(),
                    location_flags: xr::SpaceLocationFlags::EMPTY,
                    pose: identity_xr_pose(),
                };
                assert_eq!(
                    locate_space(left_grip_space, stage_space, t, &mut left_loc),
                    xr::Result::SUCCESS
                );
                assert!((left_loc.pose.position.x - (-0.25)).abs() < 1e-4);
                assert!((left_loc.pose.position.y - 1.15).abs() < 1e-4);
                assert!((left_loc.pose.position.z - (-0.40)).abs() < 1e-4);

                let mut right_aim_loc = xr::SpaceLocation {
                    ty: xr::SpaceLocation::TYPE,
                    next: ptr::null_mut(),
                    location_flags: xr::SpaceLocationFlags::EMPTY,
                    pose: identity_xr_pose(),
                };
                assert_eq!(
                    locate_space(right_aim_space, stage_space, t, &mut right_aim_loc),
                    xr::Result::SUCCESS
                );
                // aim = grip ([0.30, 1.20, -0.45]) + [0.0, -0.0673, -0.0735]
                assert!((right_aim_loc.pose.position.x - 0.30).abs() < 1e-4);
                assert!((right_aim_loc.pose.position.y - (1.20 - 0.0673)).abs() < 1e-4);
                assert!((right_aim_loc.pose.position.z - (-0.45 - 0.0735)).abs() < 1e-4);
                assert!((right_aim_loc.pose.orientation.x - (-0.5)).abs() < 1e-3);
            }

            // Locate stereo views in STAGE -> verify live 0.068 m IPD & asymmetric FOV.
            let mut view_state = xr::ViewState {
                ty: xr::ViewState::TYPE,
                next: ptr::null_mut(),
                view_state_flags: xr::ViewStateFlags::EMPTY,
            };
            let mut views = [xr::View {
                ty: xr::View::TYPE,
                next: ptr::null_mut(),
                pose: identity_xr_pose(),
                fov: xr::Fovf::default(),
            }; 2];
            let mut count = 0_u32;
            assert_eq!(
                locate_views(
                    session,
                    &xr::ViewLocateInfo {
                        ty: xr::ViewLocateInfo::TYPE,
                        next: ptr::null(),
                        view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                        display_time: t,
                        space: stage_space,
                    },
                    &mut view_state,
                    2,
                    &mut count,
                    views.as_mut_ptr()
                ),
                xr::Result::SUCCESS
            );
            assert_eq!(count, 2);
            assert!(view_state.view_state_flags.contains(
                xr::ViewStateFlags::POSITION_VALID | xr::ViewStateFlags::ORIENTATION_VALID
            ));
            let ipd = views[1].pose.position.x - views[0].pose.position.x;
            assert!((ipd - 0.068).abs() < 1e-4, "expected 0.068 IPD, got {ipd}");
            assert!((views[0].fov.angle_left - (-0.90)).abs() < 1e-4);
            assert!((views[1].fov.angle_right - 0.90).abs() < 1e-4);

            assert_eq!(begin_frame(session, ptr::null()), xr::Result::SUCCESS);

            // Acquire -> Wait -> Release on both eye swapchains.
            for sc in [left_sc, right_sc] {
                let mut idx = 0_u32;
                assert_eq!(
                    acquire_image(sc, ptr::null(), &mut idx),
                    xr::Result::SUCCESS
                );
                assert_eq!(
                    wait_image(
                        sc,
                        &xr::SwapchainImageWaitInfo {
                            ty: xr::SwapchainImageWaitInfo::TYPE,
                            next: ptr::null(),
                            timeout: xr::Duration::INFINITE,
                        }
                    ),
                    xr::Result::SUCCESS
                );
                assert_eq!(release_image(sc, ptr::null()), xr::Result::SUCCESS);
            }

            let proj_views = [
                xr::CompositionLayerProjectionView {
                    ty: xr::CompositionLayerProjectionView::TYPE,
                    next: ptr::null(),
                    pose: views[0].pose,
                    fov: views[0].fov,
                    sub_image: xr::SwapchainSubImage {
                        swapchain: left_sc,
                        image_rect: xr::Rect2Di {
                            offset: xr::Offset2Di { x: 0, y: 0 },
                            extent: xr::Extent2Di {
                                width: 1600,
                                height: 1728,
                            },
                        },
                        image_array_index: 0,
                    },
                },
                xr::CompositionLayerProjectionView {
                    ty: xr::CompositionLayerProjectionView::TYPE,
                    next: ptr::null(),
                    pose: views[1].pose,
                    fov: views[1].fov,
                    sub_image: xr::SwapchainSubImage {
                        swapchain: right_sc,
                        image_rect: xr::Rect2Di {
                            offset: xr::Offset2Di { x: 0, y: 0 },
                            extent: xr::Extent2Di {
                                width: 1600,
                                height: 1728,
                            },
                        },
                        image_array_index: 0,
                    },
                },
            ];
            let proj_layer = xr::CompositionLayerProjection {
                ty: xr::CompositionLayerProjection::TYPE,
                next: ptr::null(),
                layer_flags: xr::CompositionLayerFlags::EMPTY,
                space: stage_space,
                view_count: 2,
                views: proj_views.as_ptr(),
            };
            let layer_ptrs = [(&proj_layer as *const xr::CompositionLayerProjection)
                .cast::<xr::CompositionLayerBaseHeader>()];
            assert_eq!(
                end_frame(
                    session,
                    &xr::FrameEndInfo {
                        ty: xr::FrameEndInfo::TYPE,
                        next: ptr::null(),
                        display_time: t,
                        environment_blend_mode: xr::EnvironmentBlendMode::OPAQUE,
                        layer_count: 1,
                        layers: layer_ptrs.as_ptr(),
                    }
                ),
                xr::Result::SUCCESS
            );
        }

        // Destroy swapchains -> triggers UnregisterImage over frame.sock.
        assert_eq!(destroy_swapchain(depth_sc), xr::Result::SUCCESS);
        assert_eq!(destroy_swapchain(left_sc), xr::Result::SUCCESS);
        assert_eq!(destroy_swapchain(right_sc), xr::Result::SUCCESS);

        // Wait up to 500ms for background IPC workers to flush all messages to mock server.
        let deadline = Instant::now() + Duration::from_millis(500);
        while Instant::now() < deadline {
            let h_len = server.haptics.lock().unwrap().len();
            let f = server.frames.lock().unwrap();
            if h_len >= 2
                && f.registers.len() >= 6
                && f.submits.len() >= 4
                && f.unregisters.len() >= 6
            {
                break;
            }
            drop(f);
            thread::sleep(Duration::from_millis(5));
        }

        // Verify mock server received haptics + register/submit/unregister frame messages.
        let haptics = server.haptics.lock().unwrap().clone();
        assert_eq!(
            haptics.len(),
            2,
            "expected 2 haptic commands, got {haptics:?}"
        );
        assert_eq!(haptics[0].controller, 1); // right hand
        assert!((haptics[0].amplitude - 0.75).abs() < 1e-4);
        assert_eq!(haptics[1].controller, 0); // left hand stop
        assert_eq!(haptics[1].amplitude, 0.0);

        let frames = server.frames.lock().unwrap();
        assert_eq!(frames.registers.len(), 6, "3 left + 3 right color images");
        assert_eq!(
            frames.unregisters.len(),
            6,
            "all 6 color images unregistered"
        );
        assert_eq!(frames.submits.len(), 4, "2 stereo frames = 4 eye submits");
        assert_eq!(frames.submits[0].eye, 0);
        assert_eq!(frames.submits[1].eye, 1);
        assert_eq!(frames.submits[0].pose_sequence, 42);
        assert_eq!(frames.submits[0].uv_bounds, [0.0, 0.0, 1.0, 1.0]);
        assert_eq!(frames.submits[0].frame_id, frames.submits[1].frame_id);
        drop(frames);

        let rep = report().unwrap();
        assert_eq!(rep.frames_ended, 2);
        assert_eq!(rep.ipc_frames_submitted, 2);
        assert_eq!(rep.haptics_sent, 2);

        // Clean teardown lifecycle.
        assert_eq!(request_exit(session), xr::Result::SUCCESS);
        assert_eq!(end_session(session), xr::Result::SUCCESS);
        for sp in [
            left_grip_space,
            right_aim_space,
            stage_space,
            local_space,
            view_space,
        ] {
            assert_eq!(destroy_space(sp), xr::Result::SUCCESS);
        }
        for act in [
            act_primary,
            act_trigger,
            act_grip_val,
            act_stick,
            act_grip_pose,
            act_aim_pose,
            act_haptic,
        ] {
            assert_eq!(destroy_action(act), xr::Result::SUCCESS);
        }
        assert_eq!(destroy_action_set(action_set), xr::Result::SUCCESS);
        assert_eq!(destroy_session(session), xr::Result::SUCCESS);
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
    }

    reset_runtime_ipc_config();
}

#[test]
fn khr_simple_controller_fallback_works_standalone() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let server = MockSnailServer::start(
        "simple",
        ServerFrameFeedbackMsg {
            config_revision: 1,
            recommended_eye_width: 1440,
            recommended_eye_height: 1584,
            active_refresh_millihz: 90_000,
            released_image_id: 0,
            dropped_late_frames: 0,
            sharpness_mille: 0,
            mip_lod_bias_mille: 0,
            pace_divisor: 1,
            jitter_mode: JitterMode::Off,
        },
        ServerOpticsMsg {
            optics: HeadsetOptics::QUEST_3S_DEFAULT,
        },
    );
    let now_pc = SystemMonotonicClock.now().unwrap();
    server
        .pose_slot
        .try_publish_head(make_pose_update(
            2,
            7,
            tracked_sample([0.0, 1.6, 0.0], [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3]),
            now_pc,
        ))
        .unwrap();
    server
        .pose_slot
        .try_publish_controllers(
            TouchPlusControllerState::DISCONNECTED,
            TouchPlusControllerState {
                connected: true,
                sample: tracked_sample([0.2, 1.1, -0.3], [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3]),
                buttons_pressed: 0,
                buttons_touched: 0,
                trigger: 0.90, // >= 0.75 triggers KHR simple `/input/select/click`
                grip: 0.0,
                thumbstick: [0.0, 0.0],
            },
        )
        .unwrap();

    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: Some(server.pose_path.clone()),
        frame_socket: None,
        allow_virtual_swapchain: false,
        disable_auto_discovery: true,
    });

    let get_proc = negotiate_get_proc();
    unsafe {
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let ext = xr::MND_HEADLESS_EXTENSION_NAME.as_ptr().cast::<c_char>();
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("SimpleProfileTest"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 0, 34),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: 1,
                    enabled_extension_names: &ext,
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );
        let get_system: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let mut sys = xr::SystemId::NULL;
        assert_eq!(
            get_system(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: ptr::null(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut sys
            ),
            xr::Result::SUCCESS
        );
        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id: sys,
                },
                &mut session
            ),
            xr::Result::SUCCESS
        );

        let str_to_path: xr::pfn::StringToPath = load_fn(get_proc, instance, c"xrStringToPath");
        let path_to_str: xr::pfn::PathToString = load_fn(get_proc, instance, c"xrPathToString");
        let create_set: xr::pfn::CreateActionSet =
            load_fn(get_proc, instance, c"xrCreateActionSet");
        let create_act: xr::pfn::CreateAction = load_fn(get_proc, instance, c"xrCreateAction");
        let suggest: xr::pfn::SuggestInteractionProfileBindings =
            load_fn(get_proc, instance, c"xrSuggestInteractionProfileBindings");
        let attach: xr::pfn::AttachSessionActionSets =
            load_fn(get_proc, instance, c"xrAttachSessionActionSets");
        let get_prof: xr::pfn::GetCurrentInteractionProfile =
            load_fn(get_proc, instance, c"xrGetCurrentInteractionProfile");
        let begin_session: xr::pfn::BeginSession = load_fn(get_proc, instance, c"xrBeginSession");
        let sync: xr::pfn::SyncActions = load_fn(get_proc, instance, c"xrSyncActions");
        let get_bool: xr::pfn::GetActionStateBoolean =
            load_fn(get_proc, instance, c"xrGetActionStateBoolean");
        let destroy_session: xr::pfn::DestroySession =
            load_fn(get_proc, instance, c"xrDestroySession");
        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");

        let mut set = xr::ActionSet::NULL;
        assert_eq!(
            create_set(
                instance,
                &xr::ActionSetCreateInfo {
                    ty: xr::ActionSetCreateInfo::TYPE,
                    next: ptr::null(),
                    action_set_name: copy_fixed_str("simple"),
                    localized_action_set_name: copy_fixed_str("Simple"),
                    priority: 0,
                },
                &mut set
            ),
            xr::Result::SUCCESS
        );
        let mut select_act = xr::Action::NULL;
        assert_eq!(
            create_act(
                set,
                &xr::ActionCreateInfo {
                    ty: xr::ActionCreateInfo::TYPE,
                    next: ptr::null(),
                    action_name: copy_fixed_str("select"),
                    action_type: xr::ActionType::BOOLEAN_INPUT,
                    count_subaction_paths: 0,
                    subaction_paths: ptr::null(),
                    localized_action_name: copy_fixed_str("Select"),
                },
                &mut select_act
            ),
            xr::Result::SUCCESS
        );
        let binding = xr::ActionSuggestedBinding {
            action: select_act,
            binding: string_to_path(str_to_path, instance, "/user/hand/right/input/select/click"),
        };
        assert_eq!(
            suggest(
                instance,
                &xr::InteractionProfileSuggestedBinding {
                    ty: xr::InteractionProfileSuggestedBinding::TYPE,
                    next: ptr::null(),
                    interaction_profile: string_to_path(
                        str_to_path,
                        instance,
                        "/interaction_profiles/khr/simple_controller",
                    ),
                    count_suggested_bindings: 1,
                    suggested_bindings: &binding,
                }
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            attach(
                session,
                &xr::SessionActionSetsAttachInfo {
                    ty: xr::SessionActionSetsAttachInfo::TYPE,
                    next: ptr::null(),
                    count_action_sets: 1,
                    action_sets: &set,
                }
            ),
            xr::Result::SUCCESS
        );
        let right_p = string_to_path(str_to_path, instance, "/user/hand/right");
        let mut ps = xr::InteractionProfileState {
            ty: xr::InteractionProfileState::TYPE,
            next: ptr::null_mut(),
            interaction_profile: xr::Path::NULL,
        };
        assert_eq!(get_prof(session, right_p, &mut ps), xr::Result::SUCCESS);
        assert_eq!(
            path_to_string(path_to_str, instance, ps.interaction_profile),
            "/interaction_profiles/khr/simple_controller"
        );
        assert_eq!(
            begin_session(
                session,
                &xr::SessionBeginInfo {
                    ty: xr::SessionBeginInfo::TYPE,
                    next: ptr::null(),
                    primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                }
            ),
            xr::Result::SUCCESS
        );
        let active = xr::ActiveActionSet {
            action_set: set,
            subaction_path: xr::Path::NULL,
        };
        assert_eq!(
            sync(
                session,
                &xr::ActionsSyncInfo {
                    ty: xr::ActionsSyncInfo::TYPE,
                    next: ptr::null(),
                    count_active_action_sets: 1,
                    active_action_sets: &active,
                }
            ),
            xr::Result::SUCCESS
        );
        let mut out = xr::ActionStateBoolean {
            ty: xr::ActionStateBoolean::TYPE,
            next: ptr::null_mut(),
            current_state: xr::FALSE,
            changed_since_last_sync: xr::FALSE,
            last_change_time: xr::Time::from_nanos(0),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_bool(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: select_act,
                    subaction_path: xr::Path::NULL,
                },
                &mut out
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(out.is_active, xr::TRUE);
        assert_eq!(out.current_state, xr::TRUE);

        assert_eq!(destroy_session(session), xr::Result::SUCCESS);
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
    }
    reset_runtime_ipc_config();
}

static MOCK_VK_MERGED_INST_EXTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static MOCK_VK_MERGED_DEV_EXTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

unsafe extern "system" fn mock_vk_create_instance(
    ci: *const vk::InstanceCreateInfo<'_>,
    _alloc: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Instance,
) -> vk::Result {
    let ci = unsafe { &*ci };
    let mut names = Vec::new();
    for i in 0..ci.enabled_extension_count as usize {
        let p = unsafe { *ci.pp_enabled_extension_names.add(i) };
        names.push(unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned());
    }
    *MOCK_VK_MERGED_INST_EXTS.lock().unwrap() = names;
    unsafe {
        *out = vk::Instance::from_raw(0x1111_2222);
    }
    vk::Result::SUCCESS
}

unsafe extern "system" fn mock_vk_create_device(
    _pd: vk::PhysicalDevice,
    ci: *const vk::DeviceCreateInfo<'_>,
    _alloc: *const vk::AllocationCallbacks<'_>,
    out: *mut vk::Device,
) -> vk::Result {
    let ci = unsafe { &*ci };
    let mut names = Vec::new();
    for i in 0..ci.enabled_extension_count as usize {
        let p = unsafe { *ci.pp_enabled_extension_names.add(i) };
        names.push(unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_owned());
    }
    *MOCK_VK_MERGED_DEV_EXTS.lock().unwrap() = names;
    unsafe {
        *out = vk::Device::from_raw(0x3333_4444);
    }
    vk::Result::SUCCESS
}

unsafe extern "system" fn mock_vk_get_instance_proc_addr(
    _inst: xr::platform::VkInstance,
    name: *const c_char,
) -> Option<unsafe extern "system" fn()> {
    match unsafe { CStr::from_ptr(name) }.to_bytes() {
        b"vkCreateInstance" => Some(unsafe {
            std::mem::transmute::<
                unsafe extern "system" fn(
                    *const vk::InstanceCreateInfo<'_>,
                    *const vk::AllocationCallbacks<'_>,
                    *mut vk::Instance,
                ) -> vk::Result,
                unsafe extern "system" fn(),
            >(mock_vk_create_instance)
        }),
        b"vkCreateDevice" => Some(unsafe {
            std::mem::transmute::<
                unsafe extern "system" fn(
                    vk::PhysicalDevice,
                    *const vk::DeviceCreateInfo<'_>,
                    *const vk::AllocationCallbacks<'_>,
                    *mut vk::Device,
                ) -> vk::Result,
                unsafe extern "system" fn(),
            >(mock_vk_create_device)
        }),
        _ => None,
    }
}

#[test]
fn vulkan_enable_and_enable2_extension_merging() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let get_proc = negotiate_get_proc();

    unsafe {
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let exts = [
            xr::KHR_VULKAN_ENABLE_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
            xr::KHR_VULKAN_ENABLE2_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
        ];
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("VulkanEnable2Test"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 1, 0),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: exts.len() as u32,
                    enabled_extension_names: exts.as_ptr(),
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );

        let get_sys: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let mut sys = xr::SystemId::NULL;
        assert_eq!(
            get_sys(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: ptr::null(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut sys
            ),
            xr::Result::SUCCESS
        );

        let get_inst_exts: xr::pfn::GetVulkanInstanceExtensionsKHR =
            load_fn(get_proc, instance, c"xrGetVulkanInstanceExtensionsKHR");
        let get_dev_exts: xr::pfn::GetVulkanDeviceExtensionsKHR =
            load_fn(get_proc, instance, c"xrGetVulkanDeviceExtensionsKHR");
        let get_reqs: xr::pfn::GetVulkanGraphicsRequirementsKHR =
            load_fn(get_proc, instance, c"xrGetVulkanGraphicsRequirementsKHR");
        let get_reqs2: xr::pfn::GetVulkanGraphicsRequirements2KHR =
            load_fn(get_proc, instance, c"xrGetVulkanGraphicsRequirements2KHR");
        let create_vk_inst: xr::pfn::CreateVulkanInstanceKHR =
            load_fn(get_proc, instance, c"xrCreateVulkanInstanceKHR");
        let create_vk_dev: xr::pfn::CreateVulkanDeviceKHR =
            load_fn(get_proc, instance, c"xrCreateVulkanDeviceKHR");
        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");

        // Verify Vulkan 1 extension queries.
        let mut c = 0_u32;
        assert_eq!(
            get_inst_exts(instance, sys, 0, &mut c, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut buf = vec![0 as c_char; c as usize];
        assert_eq!(
            get_inst_exts(instance, sys, c, &mut c, buf.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        let inst_ext_str = CStr::from_ptr(buf.as_ptr()).to_str().unwrap();
        assert!(inst_ext_str.contains("VK_KHR_external_memory_capabilities"));

        assert_eq!(
            get_dev_exts(instance, sys, 0, &mut c, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut dbuf = vec![0 as c_char; c as usize];
        assert_eq!(
            get_dev_exts(instance, sys, c, &mut c, dbuf.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        let dev_ext_str = CStr::from_ptr(dbuf.as_ptr()).to_str().unwrap();
        assert!(dev_ext_str.contains("VK_KHR_external_memory_fd"));
        assert!(dev_ext_str.contains("VK_KHR_external_semaphore_fd"));

        let mut reqs = xr::GraphicsRequirementsVulkanKHR {
            ty: xr::GraphicsRequirementsVulkanKHR::TYPE,
            next: ptr::null_mut(),
            min_api_version_supported: xr::Version::from_raw(0),
            max_api_version_supported: xr::Version::from_raw(0),
        };
        assert_eq!(get_reqs(instance, sys, &mut reqs), xr::Result::SUCCESS);
        assert!(reqs.min_api_version_supported >= xr::Version::new(1, 1, 0));
        assert_eq!(get_reqs2(instance, sys, &mut reqs), xr::Result::SUCCESS);

        // Verify xrCreateVulkanInstanceKHR merges app + runtime extensions.
        let app_inst_exts = [c"VK_KHR_surface".as_ptr()];
        let vk_inst_ci = vk::InstanceCreateInfo::default().enabled_extension_names(&app_inst_exts);
        let mut created_vk_inst: xr::platform::VkInstance = ptr::null();
        let mut vk_res: xr::platform::VkResult = -1;
        assert_eq!(
            create_vk_inst(
                instance,
                &xr::VulkanInstanceCreateInfoKHR {
                    ty: xr::VulkanInstanceCreateInfoKHR::TYPE,
                    next: ptr::null(),
                    system_id: sys,
                    create_flags: xr::VulkanInstanceCreateFlagsKHR::EMPTY,
                    pfn_get_instance_proc_addr: Some(mock_vk_get_instance_proc_addr),
                    vulkan_create_info: (&vk_inst_ci as *const vk::InstanceCreateInfo<'_>).cast(),
                    vulkan_allocator: ptr::null(),
                },
                &mut created_vk_inst,
                &mut vk_res
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(vk_res, vk::Result::SUCCESS.as_raw());
        assert_eq!(created_vk_inst as u64, 0x1111_2222);
        let merged_inst = MOCK_VK_MERGED_INST_EXTS.lock().unwrap().clone();
        assert!(merged_inst.iter().any(|e| e == "VK_KHR_surface"));

        // Verify xrCreateVulkanDeviceKHR invokes pfnGetInstanceProcAddr("vkCreateDevice").
        let app_dev_exts = [c"VK_KHR_swapchain".as_ptr()];
        let vk_dev_ci = vk::DeviceCreateInfo::default().enabled_extension_names(&app_dev_exts);
        let mut created_vk_dev: xr::platform::VkDevice = ptr::null();
        let mut dev_vk_res: xr::platform::VkResult = -1;
        // Clear saved vk_instance isn't needed; mock physical device pointer is non-null.
        // Wait: because `saved_vk_inst` is a fake pointer (0x1111_2222), avoid dereferencing it
        // in ash::Instance::load by creating a fresh instance where create_vulkan_instance was
        // NOT called before testing create_vulkan_device.
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);

        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("VulkanEnable2DevTest"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 1, 0),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: exts.len() as u32,
                    enabled_extension_names: exts.as_ptr(),
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );
        let create_vk_dev2: xr::pfn::CreateVulkanDeviceKHR =
            load_fn(get_proc, instance, c"xrCreateVulkanDeviceKHR");
        let destroy_instance2: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");
        assert_eq!(
            create_vk_dev2(
                instance,
                &xr::VulkanDeviceCreateInfoKHR {
                    ty: xr::VulkanDeviceCreateInfoKHR::TYPE,
                    next: ptr::null(),
                    system_id: sys,
                    create_flags: xr::VulkanDeviceCreateFlagsKHR::EMPTY,
                    pfn_get_instance_proc_addr: Some(mock_vk_get_instance_proc_addr),
                    vulkan_physical_device: 0x5555_6666_usize as xr::platform::VkPhysicalDevice,
                    vulkan_create_info: (&vk_dev_ci as *const vk::DeviceCreateInfo<'_>).cast(),
                    vulkan_allocator: ptr::null(),
                },
                &mut created_vk_dev,
                &mut dev_vk_res
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(dev_vk_res, vk::Result::SUCCESS.as_raw());
        assert_eq!(created_vk_dev as u64, 0x3333_4444);
        let merged_dev = MOCK_VK_MERGED_DEV_EXTS.lock().unwrap().clone();
        assert!(merged_dev.iter().any(|e| e == "VK_KHR_swapchain"));
        assert!(merged_dev.iter().any(|e| e == "VK_KHR_external_memory_fd"));
        assert!(merged_dev
            .iter()
            .any(|e| e == "VK_KHR_external_semaphore_fd"));

        let _ = create_vk_dev;
        assert_eq!(destroy_instance2(instance), xr::Result::SUCCESS);
    }
}

#[test]
fn synthetic_fallback_works_without_ipc_sockets() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: None,
        frame_socket: None,
        allow_virtual_swapchain: false,
        disable_auto_discovery: true,
    });

    let get_proc = negotiate_get_proc();
    unsafe {
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let ext = xr::MND_HEADLESS_EXTENSION_NAME.as_ptr().cast::<c_char>();
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("SyntheticFallback"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 0, 34),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: 1,
                    enabled_extension_names: &ext,
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );
        let get_sys: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let mut sys = xr::SystemId::NULL;
        assert_eq!(
            get_sys(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: ptr::null(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut sys
            ),
            xr::Result::SUCCESS
        );
        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id: sys,
                },
                &mut session
            ),
            xr::Result::SUCCESS
        );
        let create_space: xr::pfn::CreateReferenceSpace =
            load_fn(get_proc, instance, c"xrCreateReferenceSpace");
        let mut local = xr::Space::NULL;
        assert_eq!(
            create_space(
                session,
                &xr::ReferenceSpaceCreateInfo {
                    ty: xr::ReferenceSpaceCreateInfo::TYPE,
                    next: ptr::null(),
                    reference_space_type: xr::ReferenceSpaceType::LOCAL,
                    pose_in_reference_space: identity_xr_pose(),
                },
                &mut local
            ),
            xr::Result::SUCCESS
        );
        let locate_views: xr::pfn::LocateViews = load_fn(get_proc, instance, c"xrLocateViews");
        let mut vs = xr::ViewState {
            ty: xr::ViewState::TYPE,
            next: ptr::null_mut(),
            view_state_flags: xr::ViewStateFlags::EMPTY,
        };
        let mut views = [xr::View {
            ty: xr::View::TYPE,
            next: ptr::null_mut(),
            pose: identity_xr_pose(),
            fov: xr::Fovf::default(),
        }; 2];
        let mut count = 0_u32;
        assert_eq!(
            locate_views(
                session,
                &xr::ViewLocateInfo {
                    ty: xr::ViewLocateInfo::TYPE,
                    next: ptr::null(),
                    view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                    display_time: xr::Time::from_nanos(1_000_000),
                    space: local,
                },
                &mut vs,
                2,
                &mut count,
                views.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        assert!((views[0].pose.position.x - (-0.032)).abs() < 1e-4);
        assert!((views[1].pose.position.x - 0.032).abs() < 1e-4);
        assert!((views[0].pose.position.y - 1.6).abs() < 1e-4);
        assert!((views[0].pose.position.z - (-0.5)).abs() < 1e-4);
        assert!((views[0].fov.angle_left - (-0.7)).abs() < 1e-4);

        let destroy_space: xr::pfn::DestroySpace = load_fn(get_proc, instance, c"xrDestroySpace");
        let destroy_session: xr::pfn::DestroySession =
            load_fn(get_proc, instance, c"xrDestroySession");
        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");
        assert_eq!(destroy_space(local), xr::Result::SUCCESS);
        assert_eq!(destroy_session(session), xr::Result::SUCCESS);
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
    }
    reset_runtime_ipc_config();
}

#[test]
fn phase2_quad_overlay_depth_visibility_mask_and_refresh_rate() {
    let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let feedback = ServerFrameFeedbackMsg {
        config_revision: 1,
        recommended_eye_width: 1440,
        recommended_eye_height: 1584,
        active_refresh_millihz: 90_000,
        released_image_id: 0,
        dropped_late_frames: 0,
        sharpness_mille: 500,
        mip_lod_bias_mille: 0,
        pace_divisor: 1,
        jitter_mode: snail_local_ipc::JitterMode::Off,
    };
    let optics = ServerOpticsMsg {
        optics: HeadsetOptics::QUEST_3S_DEFAULT,
    };
    let server = MockSnailServer::start("oxr_p2_layers", feedback, optics);
    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: Some(server.pose_path.clone()),
        frame_socket: Some(server.frame_path.clone()),
        allow_virtual_swapchain: true,
        disable_auto_discovery: true,
    });

    let get_proc = negotiate_get_proc();
    unsafe {
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let exts = [
            xr::MND_HEADLESS_EXTENSION_NAME.as_ptr().cast::<c_char>(),
            xr::KHR_COMPOSITION_LAYER_DEPTH_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
            xr::KHR_VISIBILITY_MASK_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
            xr::FB_DISPLAY_REFRESH_RATE_EXTENSION_NAME
                .as_ptr()
                .cast::<c_char>(),
        ];
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("Phase2Test"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 0, 34),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: exts.len() as u32,
                    enabled_extension_names: exts.as_ptr(),
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );

        let get_sys: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let mut sys = xr::SystemId::NULL;
        assert_eq!(
            get_sys(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: ptr::null(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut sys
            ),
            xr::Result::SUCCESS
        );

        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id: sys,
                },
                &mut session
            ),
            xr::Result::SUCCESS
        );

        let begin_session: xr::pfn::BeginSession = load_fn(get_proc, instance, c"xrBeginSession");
        assert_eq!(
            begin_session(
                session,
                &xr::SessionBeginInfo {
                    ty: xr::SessionBeginInfo::TYPE,
                    next: ptr::null(),
                    primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                }
            ),
            xr::Result::SUCCESS
        );

        // 1. Visibility mask 2-call query (hidden, visible, line loop + size check).
        let get_mask: xr::pfn::GetVisibilityMaskKHR =
            load_fn(get_proc, instance, c"xrGetVisibilityMaskKHR");
        for (kind, min_verts, min_idx) in [
            (
                xr::VisibilityMaskTypeKHR::HIDDEN_TRIANGLE_MESH,
                12_u32,
                12_u32,
            ),
            (xr::VisibilityMaskTypeKHR::VISIBLE_TRIANGLE_MESH, 8, 18),
            (xr::VisibilityMaskTypeKHR::LINE_LOOP, 8, 8),
        ] {
            let mut query = xr::VisibilityMaskKHR {
                ty: xr::VisibilityMaskKHR::TYPE,
                next: ptr::null_mut(),
                vertex_capacity_input: 0,
                vertex_count_output: 0,
                vertices: ptr::null_mut(),
                index_capacity_input: 0,
                index_count_output: 0,
                indices: ptr::null_mut(),
            };
            assert_eq!(
                get_mask(
                    session,
                    xr::ViewConfigurationType::PRIMARY_STEREO,
                    0,
                    kind,
                    &mut query
                ),
                xr::Result::SUCCESS
            );
            assert_eq!(query.vertex_count_output, min_verts);
            assert_eq!(query.index_count_output, min_idx);

            let mut verts =
                vec![xr::Vector2f { x: 0.0, y: 0.0 }; query.vertex_count_output as usize];
            let mut indices = vec![0_u32; query.index_count_output as usize];
            let mut fill = xr::VisibilityMaskKHR {
                ty: xr::VisibilityMaskKHR::TYPE,
                next: ptr::null_mut(),
                vertex_capacity_input: verts.len() as u32,
                vertex_count_output: 0,
                vertices: verts.as_mut_ptr(),
                index_capacity_input: indices.len() as u32,
                index_count_output: 0,
                indices: indices.as_mut_ptr(),
            };
            assert_eq!(
                get_mask(
                    session,
                    xr::ViewConfigurationType::PRIMARY_STEREO,
                    1,
                    kind,
                    &mut fill
                ),
                xr::Result::SUCCESS
            );
            assert!(verts.iter().all(|v| v.x.abs() <= 1.0 && v.y.abs() <= 1.0));
        }

        // 2. Display refresh rate enumeration, query, request & event delivery.
        let enum_rates: xr::pfn::EnumerateDisplayRefreshRatesFB =
            load_fn(get_proc, instance, c"xrEnumerateDisplayRefreshRatesFB");
        let get_rate: xr::pfn::GetDisplayRefreshRateFB =
            load_fn(get_proc, instance, c"xrGetDisplayRefreshRateFB");
        let req_rate: xr::pfn::RequestDisplayRefreshRateFB =
            load_fn(get_proc, instance, c"xrRequestDisplayRefreshRateFB");
        let poll_event: xr::pfn::PollEvent = load_fn(get_proc, instance, c"xrPollEvent");

        // Drain initial session state events.
        let mut ev = xr::EventDataBuffer {
            ty: xr::EventDataBuffer::TYPE,
            next: ptr::null(),
            varying: [0; 4000],
        };
        loop {
            ev.ty = xr::EventDataBuffer::TYPE;
            ev.next = ptr::null();
            if poll_event(instance, &mut ev) != xr::Result::SUCCESS {
                break;
            }
        }

        let mut rate_count = 0_u32;
        assert_eq!(
            enum_rates(session, 0, &mut rate_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        assert!(rate_count >= 4);
        let mut rates = vec![0.0_f32; rate_count as usize];
        assert_eq!(
            enum_rates(session, rate_count, &mut rate_count, rates.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        assert!(rates.contains(&90.0) && rates.contains(&120.0));

        let mut current_hz = 0.0_f32;
        assert_eq!(get_rate(session, &mut current_hz), xr::Result::SUCCESS);
        assert!((current_hz - 90.0).abs() < 0.5);

        assert_eq!(
            req_rate(session, 144.0),
            xr::Result::ERROR_DISPLAY_REFRESH_RATE_UNSUPPORTED_FB
        );
        assert_eq!(req_rate(session, 120.0), xr::Result::SUCCESS);
        assert_eq!(get_rate(session, &mut current_hz), xr::Result::SUCCESS);
        assert!((current_hz - 120.0).abs() < 0.5);

        ev.ty = xr::EventDataBuffer::TYPE;
        assert_eq!(poll_event(instance, &mut ev), xr::Result::SUCCESS);
        let changed = &*(&ev as *const xr::EventDataBuffer)
            .cast::<xr::EventDataDisplayRefreshRateChangedFB>();
        assert_eq!(changed.ty, xr::EventDataDisplayRefreshRateChangedFB::TYPE);
        assert!((changed.from_display_refresh_rate - 90.0).abs() < 0.5);
        assert!((changed.to_display_refresh_rate - 120.0).abs() < 0.5);

        // 3. Projection + Depth + Quad overlay submission and clear on next frame.
        let create_space: xr::pfn::CreateReferenceSpace =
            load_fn(get_proc, instance, c"xrCreateReferenceSpace");
        let mut stage = xr::Space::NULL;
        assert_eq!(
            create_space(
                session,
                &xr::ReferenceSpaceCreateInfo {
                    ty: xr::ReferenceSpaceCreateInfo::TYPE,
                    next: ptr::null(),
                    reference_space_type: xr::ReferenceSpaceType::STAGE,
                    pose_in_reference_space: identity_xr_pose(),
                },
                &mut stage
            ),
            xr::Result::SUCCESS
        );

        let create_sc: xr::pfn::CreateSwapchain = load_fn(get_proc, instance, c"xrCreateSwapchain");
        let acquire: xr::pfn::AcquireSwapchainImage =
            load_fn(get_proc, instance, c"xrAcquireSwapchainImage");
        let wait_img: xr::pfn::WaitSwapchainImage =
            load_fn(get_proc, instance, c"xrWaitSwapchainImage");
        let release_img: xr::pfn::ReleaseSwapchainImage =
            load_fn(get_proc, instance, c"xrReleaseSwapchainImage");
        let wait_frame: xr::pfn::WaitFrame = load_fn(get_proc, instance, c"xrWaitFrame");
        let begin_frame: xr::pfn::BeginFrame = load_fn(get_proc, instance, c"xrBeginFrame");
        let end_frame: xr::pfn::EndFrame = load_fn(get_proc, instance, c"xrEndFrame");

        let make_sc = |format: i64, width: u32, height: u32, usage: xr::SwapchainUsageFlags| {
            let mut sc = xr::Swapchain::NULL;
            assert_eq!(
                create_sc(
                    session,
                    &xr::SwapchainCreateInfo {
                        ty: xr::SwapchainCreateInfo::TYPE,
                        next: ptr::null(),
                        create_flags: xr::SwapchainCreateFlags::EMPTY,
                        usage_flags: usage,
                        format,
                        sample_count: 1,
                        width,
                        height,
                        face_count: 1,
                        array_size: 1,
                        mip_count: 1,
                    },
                    &mut sc
                ),
                xr::Result::SUCCESS
            );
            sc
        };
        let cycle_sc = |sc: xr::Swapchain| {
            let mut idx = 0_u32;
            assert_eq!(acquire(sc, ptr::null(), &mut idx), xr::Result::SUCCESS);
            assert_eq!(
                wait_img(
                    sc,
                    &xr::SwapchainImageWaitInfo {
                        ty: xr::SwapchainImageWaitInfo::TYPE,
                        next: ptr::null(),
                        timeout: xr::Duration::INFINITE,
                    }
                ),
                xr::Result::SUCCESS
            );
            assert_eq!(release_img(sc, ptr::null()), xr::Result::SUCCESS);
        };

        let left_sc = make_sc(
            ash::vk::Format::R8G8B8A8_SRGB.as_raw() as i64,
            1440,
            1584,
            xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
        );
        let right_sc = make_sc(
            ash::vk::Format::R8G8B8A8_SRGB.as_raw() as i64,
            1440,
            1584,
            xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
        );
        let depth_sc = make_sc(
            ash::vk::Format::D32_SFLOAT.as_raw() as i64,
            1440,
            1584,
            xr::SwapchainUsageFlags::DEPTH_STENCIL_ATTACHMENT,
        );
        let quad_sc = make_sc(
            ash::vk::Format::R8G8B8A8_SRGB.as_raw() as i64,
            512,
            256,
            xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
        );

        cycle_sc(left_sc);
        cycle_sc(right_sc);
        cycle_sc(depth_sc);
        cycle_sc(quad_sc);

        let mut frame_state = xr::FrameState {
            ty: xr::FrameState::TYPE,
            next: ptr::null_mut(),
            predicted_display_time: xr::Time::from_nanos(0),
            predicted_display_period: xr::Duration::from_nanos(0),
            should_render: xr::FALSE,
        };
        assert_eq!(
            wait_frame(session, ptr::null(), &mut frame_state),
            xr::Result::SUCCESS
        );
        assert_eq!(begin_frame(session, ptr::null()), xr::Result::SUCCESS);

        let depth_info = xr::CompositionLayerDepthInfoKHR {
            ty: xr::CompositionLayerDepthInfoKHR::TYPE,
            next: ptr::null(),
            sub_image: xr::SwapchainSubImage {
                swapchain: depth_sc,
                image_rect: xr::Rect2Di {
                    offset: xr::Offset2Di { x: 0, y: 0 },
                    extent: xr::Extent2Di {
                        width: 1440,
                        height: 1584,
                    },
                },
                image_array_index: 0,
            },
            min_depth: 0.0,
            max_depth: 1.0,
            near_z: 0.05,
            far_z: 100.0,
        };
        let proj_views = [
            xr::CompositionLayerProjectionView {
                ty: xr::CompositionLayerProjectionView::TYPE,
                next: (&depth_info as *const xr::CompositionLayerDepthInfoKHR).cast(),
                pose: identity_xr_pose(),
                fov: xr::Fovf {
                    angle_left: -0.7,
                    angle_right: 0.7,
                    angle_up: 0.7,
                    angle_down: -0.7,
                },
                sub_image: xr::SwapchainSubImage {
                    swapchain: left_sc,
                    image_rect: xr::Rect2Di {
                        offset: xr::Offset2Di { x: 0, y: 0 },
                        extent: xr::Extent2Di {
                            width: 1440,
                            height: 1584,
                        },
                    },
                    image_array_index: 0,
                },
            },
            xr::CompositionLayerProjectionView {
                ty: xr::CompositionLayerProjectionView::TYPE,
                next: (&depth_info as *const xr::CompositionLayerDepthInfoKHR).cast(),
                pose: identity_xr_pose(),
                fov: xr::Fovf {
                    angle_left: -0.7,
                    angle_right: 0.7,
                    angle_up: 0.7,
                    angle_down: -0.7,
                },
                sub_image: xr::SwapchainSubImage {
                    swapchain: right_sc,
                    image_rect: xr::Rect2Di {
                        offset: xr::Offset2Di { x: 0, y: 0 },
                        extent: xr::Extent2Di {
                            width: 1440,
                            height: 1584,
                        },
                    },
                    image_array_index: 0,
                },
            },
        ];
        let proj_layer = xr::CompositionLayerProjection {
            ty: xr::CompositionLayerProjection::TYPE,
            next: ptr::null(),
            layer_flags: xr::CompositionLayerFlags::EMPTY,
            space: stage,
            view_count: 2,
            views: proj_views.as_ptr(),
        };
        let quad_layer = xr::CompositionLayerQuad {
            ty: xr::CompositionLayerQuad::TYPE,
            next: ptr::null(),
            layer_flags: xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA,
            space: stage,
            eye_visibility: xr::EyeVisibility::BOTH,
            sub_image: xr::SwapchainSubImage {
                swapchain: quad_sc,
                image_rect: xr::Rect2Di {
                    offset: xr::Offset2Di { x: 0, y: 0 },
                    extent: xr::Extent2Di {
                        width: 512,
                        height: 256,
                    },
                },
                image_array_index: 0,
            },
            pose: xr::Posef {
                orientation: xr::Quaternionf {
                    x: 0.0,
                    y: 0.0,
                    z: 0.0,
                    w: 1.0,
                },
                position: xr::Vector3f {
                    x: 0.0,
                    y: 1.5,
                    z: -2.0,
                },
            },
            size: xr::Extent2Df {
                width: 1.6,
                height: 0.8,
            },
        };
        let layers = [
            (&proj_layer as *const xr::CompositionLayerProjection)
                .cast::<xr::CompositionLayerBaseHeader>(),
            (&quad_layer as *const xr::CompositionLayerQuad)
                .cast::<xr::CompositionLayerBaseHeader>(),
        ];
        assert_eq!(
            end_frame(
                session,
                &xr::FrameEndInfo {
                    ty: xr::FrameEndInfo::TYPE,
                    next: ptr::null(),
                    display_time: frame_state.predicted_display_time,
                    environment_blend_mode: xr::EnvironmentBlendMode::OPAQUE,
                    layer_count: layers.len() as u32,
                    layers: layers.as_ptr(),
                }
            ),
            xr::Result::SUCCESS
        );

        let rep = snail_openxr_provider::report().unwrap();
        assert_eq!(rep.depth_layers_submitted, 2);
        assert_eq!(rep.quad_layers_submitted, 1);

        // Wait for overlay message to arrive on mock frame.sock.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if !server.frames.lock().unwrap().overlays.is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        {
            let overlays = &server.frames.lock().unwrap().overlays;
            assert!(!overlays.is_empty(), "expected quad OverlayLayerMsg");
            let ov = overlays[0];
            assert_eq!(ov.slot, 0);
            assert!(ov.visible);
            assert_eq!(
                ov.transform_mode,
                snail_local_ipc::OVERLAY_TRANSFORM_ABSOLUTE_STANDING
            );
            assert!((ov.width_meters - 1.6).abs() < 1e-4);
            assert!((ov.texel_aspect - 0.5).abs() < 1e-4);
            assert!((ov.position[1] - 1.5).abs() < 1e-4);
            assert!((ov.position[2] - (-2.0)).abs() < 1e-4);
        }

        // Frame 2 without quad layer must emit visible=false to clear slot 0.
        cycle_sc(left_sc);
        cycle_sc(right_sc);
        assert_eq!(
            wait_frame(session, ptr::null(), &mut frame_state),
            xr::Result::SUCCESS
        );
        assert_eq!(begin_frame(session, ptr::null()), xr::Result::SUCCESS);
        let proj_only = [(&proj_layer as *const xr::CompositionLayerProjection)
            .cast::<xr::CompositionLayerBaseHeader>()];
        assert_eq!(
            end_frame(
                session,
                &xr::FrameEndInfo {
                    ty: xr::FrameEndInfo::TYPE,
                    next: ptr::null(),
                    display_time: frame_state.predicted_display_time,
                    environment_blend_mode: xr::EnvironmentBlendMode::OPAQUE,
                    layer_count: 1,
                    layers: proj_only.as_ptr(),
                }
            ),
            xr::Result::SUCCESS
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if server
                .frames
                .lock()
                .unwrap()
                .overlays
                .iter()
                .any(|o| o.slot == 0 && !o.visible)
            {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            server
                .frames
                .lock()
                .unwrap()
                .overlays
                .iter()
                .any(|o| o.slot == 0 && !o.visible),
            "expected slot 0 clear OverlayLayerMsg"
        );

        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
    }
    reset_runtime_ipc_config();
}

#[test]
fn phase2_opengl_enable_session_and_swapchains() {
    let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());

    let feedback = ServerFrameFeedbackMsg {
        config_revision: 1,
        recommended_eye_width: 1280,
        recommended_eye_height: 1280,
        active_refresh_millihz: 90_000,
        released_image_id: 0,
        dropped_late_frames: 0,
        sharpness_mille: 500,
        mip_lod_bias_mille: 0,
        pace_divisor: 1,
        jitter_mode: snail_local_ipc::JitterMode::Off,
    };
    let optics = ServerOpticsMsg {
        optics: HeadsetOptics::QUEST_3S_DEFAULT,
    };
    let server = MockSnailServer::start("oxr_p2_gl", feedback, optics);
    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: Some(server.pose_path.clone()),
        frame_socket: Some(server.frame_path.clone()),
        allow_virtual_swapchain: false,
        disable_auto_discovery: true,
    });

    let get_proc = negotiate_get_proc();
    unsafe {
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let ext = xr::KHR_OPENGL_ENABLE_EXTENSION_NAME
            .as_ptr()
            .cast::<c_char>();
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("OpenGLTest"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 0, 34),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: 1,
                    enabled_extension_names: &ext,
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );

        let get_sys: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let mut sys = xr::SystemId::NULL;
        assert_eq!(
            get_sys(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: ptr::null(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut sys
            ),
            xr::Result::SUCCESS
        );

        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let mut dummy_display = 1_usize;
        let mut dummy_ctx = 2_usize;
        let gl_binding = xr::GraphicsBindingOpenGLXlibKHR {
            ty: xr::GraphicsBindingOpenGLXlibKHR::TYPE,
            next: ptr::null(),
            x_display: (&mut dummy_display as *mut usize).cast(),
            visualid: 1,
            glx_fb_config: ptr::null_mut(),
            glx_drawable: 1,
            glx_context: (&mut dummy_ctx as *mut usize).cast(),
        };

        // Must fail before xrGetOpenGLGraphicsRequirementsKHR is called.
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: (&gl_binding as *const xr::GraphicsBindingOpenGLXlibKHR).cast(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id: sys,
                },
                &mut session
            ),
            xr::Result::ERROR_GRAPHICS_REQUIREMENTS_CALL_MISSING
        );

        let gl_req: xr::pfn::GetOpenGLGraphicsRequirementsKHR =
            load_fn(get_proc, instance, c"xrGetOpenGLGraphicsRequirementsKHR");
        let mut reqs = xr::GraphicsRequirementsOpenGLKHR {
            ty: xr::GraphicsRequirementsOpenGLKHR::TYPE,
            next: ptr::null_mut(),
            min_api_version_supported: xr::Version::new(0, 0, 0),
            max_api_version_supported: xr::Version::new(0, 0, 0),
        };
        assert_eq!(gl_req(instance, sys, &mut reqs), xr::Result::SUCCESS);
        assert_eq!(reqs.min_api_version_supported, xr::Version::new(4, 3, 0));

        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: (&gl_binding as *const xr::GraphicsBindingOpenGLXlibKHR).cast(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id: sys,
                },
                &mut session
            ),
            xr::Result::SUCCESS
        );

        let enum_fmts: xr::pfn::EnumerateSwapchainFormats =
            load_fn(get_proc, instance, c"xrEnumerateSwapchainFormats");
        let mut fmt_count = 0_u32;
        assert_eq!(
            enum_fmts(session, 0, &mut fmt_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        let mut fmts = vec![0_i64; fmt_count as usize];
        assert_eq!(
            enum_fmts(session, fmt_count, &mut fmt_count, fmts.as_mut_ptr()),
            xr::Result::SUCCESS
        );
        assert!(fmts.contains(&0x8C43)); // GL_SRGB8_ALPHA8

        let create_sc: xr::pfn::CreateSwapchain = load_fn(get_proc, instance, c"xrCreateSwapchain");
        let enum_imgs: xr::pfn::EnumerateSwapchainImages =
            load_fn(get_proc, instance, c"xrEnumerateSwapchainImages");
        let mut sc = xr::Swapchain::NULL;
        assert_eq!(
            create_sc(
                session,
                &xr::SwapchainCreateInfo {
                    ty: xr::SwapchainCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SwapchainCreateFlags::EMPTY,
                    usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                    format: 0x8C43,
                    sample_count: 1,
                    width: 1280,
                    height: 1280,
                    face_count: 1,
                    array_size: 1,
                    mip_count: 1,
                },
                &mut sc
            ),
            xr::Result::SUCCESS
        );
        let mut img_count = 0_u32;
        assert_eq!(
            enum_imgs(sc, 0, &mut img_count, ptr::null_mut()),
            xr::Result::SUCCESS
        );
        assert_eq!(img_count, 3);
        let mut imgs = [xr::SwapchainImageOpenGLKHR {
            ty: xr::SwapchainImageOpenGLKHR::TYPE,
            next: ptr::null_mut(),
            image: 0,
        }; 3];
        assert_eq!(
            enum_imgs(
                sc,
                3,
                &mut img_count,
                imgs.as_mut_ptr().cast::<xr::SwapchainImageBaseHeader>()
            ),
            xr::Result::SUCCESS
        );
        assert!(imgs.iter().all(|i| i.image != 0));

        // Verify Auto-DRS dynamic swapchain destroy + recreate at new resolution.
        let destroy_sc: xr::pfn::DestroySwapchain =
            load_fn(get_proc, instance, c"xrDestroySwapchain");
        assert_eq!(destroy_sc(sc), xr::Result::SUCCESS);
        let mut sc_resized = xr::Swapchain::NULL;
        assert_eq!(
            create_sc(
                session,
                &xr::SwapchainCreateInfo {
                    ty: xr::SwapchainCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SwapchainCreateFlags::EMPTY,
                    usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT,
                    format: 0x8C43,
                    sample_count: 1,
                    width: 1024,
                    height: 1024,
                    face_count: 1,
                    array_size: 1,
                    mip_count: 1,
                },
                &mut sc_resized
            ),
            xr::Result::SUCCESS
        );

        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
    }
    reset_runtime_ipc_config();
}

#[test]
fn multithreaded_pipelined_frames_chained_next_and_openxr_1_1_spaces() {
    let _guard = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    reset_runtime_ipc_config();
    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: None,
        frame_socket: None,
        allow_virtual_swapchain: true,
        disable_auto_discovery: true,
    });

    unsafe {
        let get_proc = negotiate_get_proc();
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");

        let headless_ext = xr::MND_HEADLESS_EXTENSION_NAME.as_ptr().cast::<c_char>();
        let exts = [headless_ext];
        let unknown_in = xr::BaseInStructure {
            ty: xr::StructureType::from_raw(1000999001),
            next: ptr::null(),
        };
        let mut unknown_out = xr::BaseOutStructure {
            ty: xr::StructureType::from_raw(1000999002),
            next: ptr::null_mut(),
        };

        let mut app_info = xr::ApplicationInfo {
            application_name: [0; xr::MAX_APPLICATION_NAME_SIZE],
            application_version: 1,
            engine_name: [0; xr::MAX_ENGINE_NAME_SIZE],
            engine_version: 1,
            api_version: xr::Version::new(1, 1, 0),
        };
        for (dst, b) in app_info.application_name.iter_mut().zip(b"UnityPipeline\0") {
            *dst = *b as c_char;
        }
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: (&unknown_in as *const xr::BaseInStructure).cast(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: app_info,
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: exts.len() as u32,
                    enabled_extension_names: exts.as_ptr(),
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );

        let get_system: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let get_sys_props: xr::pfn::GetSystemProperties =
            load_fn(get_proc, instance, c"xrGetSystemProperties");
        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let begin_session: xr::pfn::BeginSession = load_fn(get_proc, instance, c"xrBeginSession");
        let create_ref_space: xr::pfn::CreateReferenceSpace =
            load_fn(get_proc, instance, c"xrCreateReferenceSpace");
        let locate_space: xr::pfn::LocateSpace = load_fn(get_proc, instance, c"xrLocateSpace");
        let locate_spaces: xr::pfn::LocateSpaces = load_fn(get_proc, instance, c"xrLocateSpaces");
        let create_sc: xr::pfn::CreateSwapchain = load_fn(get_proc, instance, c"xrCreateSwapchain");
        let acquire_img: xr::pfn::AcquireSwapchainImage =
            load_fn(get_proc, instance, c"xrAcquireSwapchainImage");
        let wait_img: xr::pfn::WaitSwapchainImage =
            load_fn(get_proc, instance, c"xrWaitSwapchainImage");
        let release_img: xr::pfn::ReleaseSwapchainImage =
            load_fn(get_proc, instance, c"xrReleaseSwapchainImage");
        let wait_frame: xr::pfn::WaitFrame = load_fn(get_proc, instance, c"xrWaitFrame");
        let begin_frame: xr::pfn::BeginFrame = load_fn(get_proc, instance, c"xrBeginFrame");
        let end_frame: xr::pfn::EndFrame = load_fn(get_proc, instance, c"xrEndFrame");
        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");

        let mut system_id = xr::SystemId::NULL;
        assert_eq!(
            get_system(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: (&unknown_in as *const xr::BaseInStructure).cast(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut system_id
            ),
            xr::Result::SUCCESS
        );

        // Chained unrecognized struct on XrSystemProperties (exact Unity OpenXR call).
        let mut sys_props = xr::SystemProperties::out(ptr::null_mut()).assume_init();
        sys_props.next = (&mut unknown_out as *mut xr::BaseOutStructure).cast();
        assert_eq!(
            get_sys_props(instance, system_id, &mut sys_props),
            xr::Result::SUCCESS
        );

        // Session with unrecognized struct in `next` chain falls back to headless cleanly.
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: (&unknown_in as *const xr::BaseInStructure).cast(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id,
                },
                &mut session
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            begin_session(
                session,
                &xr::SessionBeginInfo {
                    ty: xr::SessionBeginInfo::TYPE,
                    next: (&unknown_in as *const xr::BaseInStructure).cast(),
                    primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                }
            ),
            xr::Result::SUCCESS
        );

        // OpenXR 1.1 LOCAL_FLOOR reference space + xrLocateSpaces.
        let identity = xr::Posef {
            orientation: xr::Quaternionf {
                x: 0.0,
                y: 0.0,
                z: 0.0,
                w: 1.0,
            },
            position: xr::Vector3f::default(),
        };
        let mut floor_space = xr::Space::NULL;
        let mut view_space = xr::Space::NULL;
        assert_eq!(
            create_ref_space(
                session,
                &xr::ReferenceSpaceCreateInfo {
                    ty: xr::ReferenceSpaceCreateInfo::TYPE,
                    next: ptr::null(),
                    reference_space_type: xr::ReferenceSpaceType::LOCAL_FLOOR,
                    pose_in_reference_space: identity,
                },
                &mut floor_space
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            create_ref_space(
                session,
                &xr::ReferenceSpaceCreateInfo {
                    ty: xr::ReferenceSpaceCreateInfo::TYPE,
                    next: ptr::null(),
                    reference_space_type: xr::ReferenceSpaceType::VIEW,
                    pose_in_reference_space: identity,
                },
                &mut view_space
            ),
            xr::Result::SUCCESS
        );

        let spaces = [view_space];
        let mut loc_data = [xr::SpaceLocationData::default()];
        let mut locs = xr::SpaceLocations {
            ty: xr::SpaceLocations::TYPE,
            next: ptr::null_mut(),
            location_count: 1,
            locations: loc_data.as_mut_ptr(),
        };
        assert_eq!(
            locate_spaces(
                session,
                &xr::SpacesLocateInfo {
                    ty: xr::SpacesLocateInfo::TYPE,
                    next: ptr::null(),
                    base_space: floor_space,
                    time: xr::Time::from_nanos(1_000_000),
                    space_count: 1,
                    spaces: spaces.as_ptr(),
                },
                &mut locs
            ),
            xr::Result::SUCCESS
        );
        assert!(loc_data[0]
            .location_flags
            .contains(xr::SpaceLocationFlags::POSITION_VALID));

        let mut sc = xr::Swapchain::NULL;
        assert_eq!(
            create_sc(
                session,
                &xr::SwapchainCreateInfo {
                    ty: xr::SwapchainCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SwapchainCreateFlags::EMPTY,
                    usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
                        | xr::SwapchainUsageFlags::MUTABLE_FORMAT,
                    format: ash::vk::Format::R8G8B8A8_SRGB.as_raw() as i64,
                    sample_count: 1,
                    width: 1280,
                    height: 1280,
                    face_count: 1,
                    array_size: 2,
                    mip_count: 1,
                },
                &mut sc
            ),
            xr::Result::SUCCESS
        );

        // Concurrent Unity-style pipelining: main thread runs WaitFrame(N+1) + LocateSpace
        // while render thread runs BeginFrame(N) + Acquire/Wait/Release + EndFrame(N).
        let (tx, rx) = std::sync::mpsc::channel::<xr::Time>();
        let session_raw = session.into_raw();
        let sc_raw = sc.into_raw();
        let floor_raw = floor_space.into_raw();
        let view_raw = view_space.into_raw();
        let render_thread = std::thread::spawn(move || {
            let session = xr::Session::from_raw(session_raw);
            let sc = xr::Swapchain::from_raw(sc_raw);
            while let Ok(display_time) = rx.recv() {
                assert_eq!(begin_frame(session, ptr::null()), xr::Result::SUCCESS);
                let mut idx = 0_u32;
                assert_eq!(acquire_img(sc, ptr::null(), &mut idx), xr::Result::SUCCESS);
                assert_eq!(
                    wait_img(
                        sc,
                        &xr::SwapchainImageWaitInfo {
                            ty: xr::SwapchainImageWaitInfo::TYPE,
                            next: ptr::null(),
                            timeout: xr::Duration::INFINITE,
                        }
                    ),
                    xr::Result::SUCCESS
                );
                assert_eq!(release_img(sc, ptr::null()), xr::Result::SUCCESS);
                assert_eq!(
                    end_frame(
                        session,
                        &xr::FrameEndInfo {
                            ty: xr::FrameEndInfo::TYPE,
                            next: ptr::null(),
                            display_time,
                            environment_blend_mode: xr::EnvironmentBlendMode::OPAQUE,
                            layer_count: 0,
                            layers: ptr::null(),
                        }
                    ),
                    xr::Result::SUCCESS
                );
            }
        });

        // Hammer concurrent LocateSpace while render thread acquires/releases swapchain images.
        let floor_sp = xr::Space::from_raw(floor_raw);
        let view_sp = xr::Space::from_raw(view_raw);
        for _ in 0..8 {
            let mut state = xr::FrameState {
                ty: xr::FrameState::TYPE,
                next: (&mut unknown_out as *mut xr::BaseOutStructure).cast(),
                predicted_display_time: xr::Time::from_nanos(0),
                predicted_display_period: xr::Duration::from_nanos(0),
                should_render: xr::FALSE,
            };
            assert_eq!(
                wait_frame(session, ptr::null(), &mut state),
                xr::Result::SUCCESS
            );
            let mut loc = xr::SpaceLocation {
                ty: xr::SpaceLocation::TYPE,
                next: (&mut unknown_out as *mut xr::BaseOutStructure).cast(),
                location_flags: xr::SpaceLocationFlags::EMPTY,
                pose: identity,
            };
            assert_eq!(
                locate_space(view_sp, floor_sp, state.predicted_display_time, &mut loc),
                xr::Result::SUCCESS
            );
            tx.send(state.predicted_display_time).unwrap();
        }
        drop(tx);
        render_thread.join().unwrap();

        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
        let _ = unknown_in;
    }
    reset_runtime_ipc_config();
}

#[test]
fn space_drag_and_meta_recenter_shift_poses_and_emit_reference_space_change() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let server = MockSnailServer::start(
        "space-drag-recenter",
        ServerFrameFeedbackMsg {
            config_revision: 1,
            recommended_eye_width: 1440,
            recommended_eye_height: 1584,
            active_refresh_millihz: 90_000,
            released_image_id: 0,
            dropped_late_frames: 0,
            sharpness_mille: 0,
            mip_lod_bias_mille: 0,
            pace_divisor: 1,
            jitter_mode: JitterMode::Off,
        },
        ServerOpticsMsg {
            optics: HeadsetOptics::QUEST_3S_DEFAULT,
        },
    );

    let ctrl_at = |pos: [f32; 3], buttons: u64| TouchPlusControllerState {
        connected: true,
        sample: tracked_sample(pos, [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3]),
        buttons_pressed: buttons,
        buttons_touched: buttons,
        trigger: 0.0,
        grip: 0.0,
        thumbstick: [0.0, 0.0],
    };

    let publish = |seq: u32,
                   gen: u32,
                   head_pos: [f32; 3],
                   left_pos: [f32; 3],
                   left_buttons: u64,
                   right_pos: [f32; 3]| {
        let now_pc = SystemMonotonicClock.now().unwrap();
        let mut update = make_pose_update(
            77,
            seq,
            tracked_sample(head_pos, [0.0, 0.0, 0.0, 1.0], [0.0; 3], [0.0; 3]),
            now_pc,
        );
        update.reference_space_generation = ReferenceSpaceGeneration::new(gen).unwrap();
        server.pose_slot.try_publish_head(update).unwrap();
        server
            .pose_slot
            .try_publish_controllers(ctrl_at(left_pos, left_buttons), ctrl_at(right_pos, 0))
            .unwrap();
    };

    publish(
        1,
        1,
        [0.0, 1.6, 0.0],
        [-0.2, 1.0, -0.3],
        0,
        [0.2, 1.0, -0.3],
    );

    configure_runtime_ipc(RuntimeIpcConfig {
        pose_socket: Some(server.pose_path.clone()),
        frame_socket: None,
        allow_virtual_swapchain: false,
        disable_auto_discovery: true,
    });

    let get_proc = negotiate_get_proc();
    unsafe {
        let create_instance: xr::pfn::CreateInstance =
            load_fn(get_proc, xr::Instance::NULL, c"xrCreateInstance");
        let ext = xr::MND_HEADLESS_EXTENSION_NAME.as_ptr().cast::<c_char>();
        let mut instance = xr::Instance::NULL;
        assert_eq!(
            create_instance(
                &xr::InstanceCreateInfo {
                    ty: xr::InstanceCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::InstanceCreateFlags::EMPTY,
                    application_info: xr::ApplicationInfo {
                        application_name: copy_fixed_str("SpaceDragRecenterTest"),
                        application_version: 1,
                        engine_name: copy_fixed_str("Test"),
                        engine_version: 1,
                        api_version: xr::Version::new(1, 1, 38),
                    },
                    enabled_api_layer_count: 0,
                    enabled_api_layer_names: ptr::null(),
                    enabled_extension_count: 1,
                    enabled_extension_names: &ext,
                },
                &mut instance
            ),
            xr::Result::SUCCESS
        );

        let get_system: xr::pfn::GetSystem = load_fn(get_proc, instance, c"xrGetSystem");
        let create_session: xr::pfn::CreateSession =
            load_fn(get_proc, instance, c"xrCreateSession");
        let begin_session: xr::pfn::BeginSession = load_fn(get_proc, instance, c"xrBeginSession");
        let poll_event: xr::pfn::PollEvent = load_fn(get_proc, instance, c"xrPollEvent");
        let create_ref_space: xr::pfn::CreateReferenceSpace =
            load_fn(get_proc, instance, c"xrCreateReferenceSpace");
        let locate_space: xr::pfn::LocateSpace = load_fn(get_proc, instance, c"xrLocateSpace");
        let locate_views: xr::pfn::LocateViews = load_fn(get_proc, instance, c"xrLocateViews");
        let str_to_path: xr::pfn::StringToPath = load_fn(get_proc, instance, c"xrStringToPath");
        let create_set: xr::pfn::CreateActionSet =
            load_fn(get_proc, instance, c"xrCreateActionSet");
        let create_act: xr::pfn::CreateAction = load_fn(get_proc, instance, c"xrCreateAction");
        let create_act_space: xr::pfn::CreateActionSpace =
            load_fn(get_proc, instance, c"xrCreateActionSpace");
        let suggest: xr::pfn::SuggestInteractionProfileBindings =
            load_fn(get_proc, instance, c"xrSuggestInteractionProfileBindings");
        let attach: xr::pfn::AttachSessionActionSets =
            load_fn(get_proc, instance, c"xrAttachSessionActionSets");
        let sync: xr::pfn::SyncActions = load_fn(get_proc, instance, c"xrSyncActions");
        let get_bool: xr::pfn::GetActionStateBoolean =
            load_fn(get_proc, instance, c"xrGetActionStateBoolean");
        let destroy_session: xr::pfn::DestroySession =
            load_fn(get_proc, instance, c"xrDestroySession");
        let destroy_instance: xr::pfn::DestroyInstance =
            load_fn(get_proc, instance, c"xrDestroyInstance");

        let mut sys = xr::SystemId::NULL;
        assert_eq!(
            get_system(
                instance,
                &xr::SystemGetInfo {
                    ty: xr::SystemGetInfo::TYPE,
                    next: ptr::null(),
                    form_factor: xr::FormFactor::HEAD_MOUNTED_DISPLAY,
                },
                &mut sys
            ),
            xr::Result::SUCCESS
        );
        let mut session = xr::Session::NULL;
        assert_eq!(
            create_session(
                instance,
                &xr::SessionCreateInfo {
                    ty: xr::SessionCreateInfo::TYPE,
                    next: ptr::null(),
                    create_flags: xr::SessionCreateFlags::EMPTY,
                    system_id: sys,
                },
                &mut session
            ),
            xr::Result::SUCCESS
        );

        let mut set = xr::ActionSet::NULL;
        assert_eq!(
            create_set(
                instance,
                &xr::ActionSetCreateInfo {
                    ty: xr::ActionSetCreateInfo::TYPE,
                    next: ptr::null(),
                    action_set_name: copy_fixed_str("drag_test"),
                    localized_action_set_name: copy_fixed_str("Drag Test"),
                    priority: 0,
                },
                &mut set
            ),
            xr::Result::SUCCESS
        );
        let left_hand = string_to_path(str_to_path, instance, "/user/hand/left");
        let right_hand = string_to_path(str_to_path, instance, "/user/hand/right");
        let hands = [left_hand, right_hand];
        let mut grip_act = xr::Action::NULL;
        let mut menu_act = xr::Action::NULL;
        assert_eq!(
            create_act(
                set,
                &xr::ActionCreateInfo {
                    ty: xr::ActionCreateInfo::TYPE,
                    next: ptr::null(),
                    action_name: copy_fixed_str("grip"),
                    action_type: xr::ActionType::POSE_INPUT,
                    count_subaction_paths: 2,
                    subaction_paths: hands.as_ptr(),
                    localized_action_name: copy_fixed_str("Grip"),
                },
                &mut grip_act
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            create_act(
                set,
                &xr::ActionCreateInfo {
                    ty: xr::ActionCreateInfo::TYPE,
                    next: ptr::null(),
                    action_name: copy_fixed_str("menu"),
                    action_type: xr::ActionType::BOOLEAN_INPUT,
                    count_subaction_paths: 0,
                    subaction_paths: ptr::null(),
                    localized_action_name: copy_fixed_str("Menu"),
                },
                &mut menu_act
            ),
            xr::Result::SUCCESS
        );
        let bindings = [
            xr::ActionSuggestedBinding {
                action: grip_act,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/input/grip/pose"),
            },
            xr::ActionSuggestedBinding {
                action: grip_act,
                binding: string_to_path(str_to_path, instance, "/user/hand/right/input/grip/pose"),
            },
            xr::ActionSuggestedBinding {
                action: menu_act,
                binding: string_to_path(str_to_path, instance, "/user/hand/left/input/menu/click"),
            },
        ];
        assert_eq!(
            suggest(
                instance,
                &xr::InteractionProfileSuggestedBinding {
                    ty: xr::InteractionProfileSuggestedBinding::TYPE,
                    next: ptr::null(),
                    interaction_profile: string_to_path(
                        str_to_path,
                        instance,
                        "/interaction_profiles/oculus/touch_controller",
                    ),
                    count_suggested_bindings: bindings.len() as u32,
                    suggested_bindings: bindings.as_ptr(),
                }
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            attach(
                session,
                &xr::SessionActionSetsAttachInfo {
                    ty: xr::SessionActionSetsAttachInfo::TYPE,
                    next: ptr::null(),
                    count_action_sets: 1,
                    action_sets: &set,
                }
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(
            begin_session(
                session,
                &xr::SessionBeginInfo {
                    ty: xr::SessionBeginInfo::TYPE,
                    next: ptr::null(),
                    primary_view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                }
            ),
            xr::Result::SUCCESS
        );

        let make_ref = |kind: xr::ReferenceSpaceType| {
            let mut sp = xr::Space::NULL;
            assert_eq!(
                create_ref_space(
                    session,
                    &xr::ReferenceSpaceCreateInfo {
                        ty: xr::ReferenceSpaceCreateInfo::TYPE,
                        next: ptr::null(),
                        reference_space_type: kind,
                        pose_in_reference_space: identity_xr_pose(),
                    },
                    &mut sp
                ),
                xr::Result::SUCCESS
            );
            sp
        };
        let stage_space = make_ref(xr::ReferenceSpaceType::STAGE);
        let floor_space = make_ref(xr::ReferenceSpaceType::LOCAL_FLOOR);
        let view_space = make_ref(xr::ReferenceSpaceType::VIEW);

        let make_grip_space = |sub: xr::Path| {
            let mut sp = xr::Space::NULL;
            assert_eq!(
                create_act_space(
                    session,
                    &xr::ActionSpaceCreateInfo {
                        ty: xr::ActionSpaceCreateInfo::TYPE,
                        next: ptr::null(),
                        action: grip_act,
                        subaction_path: sub,
                        pose_in_action_space: identity_xr_pose(),
                    },
                    &mut sp
                ),
                xr::Result::SUCCESS
            );
            sp
        };
        let left_grip = make_grip_space(left_hand);
        let right_grip = make_grip_space(right_hand);

        // Drain initial session/profile events.
        let mut ev = xr::EventDataBuffer {
            ty: xr::EventDataBuffer::TYPE,
            next: ptr::null(),
            varying: [0; 4000],
        };
        loop {
            ev.ty = xr::EventDataBuffer::TYPE;
            ev.next = ptr::null();
            if poll_event(instance, &mut ev) != xr::Result::SUCCESS {
                break;
            }
        }

        let wait_pos = |sp: xr::Space, base: xr::Space, expected: [f32; 3]| -> [f32; 3] {
            let deadline = Instant::now() + Duration::from_millis(500);
            let mut last = [0.0_f32; 3];
            while Instant::now() < deadline {
                let mut loc = xr::SpaceLocation {
                    ty: xr::SpaceLocation::TYPE,
                    next: ptr::null_mut(),
                    location_flags: xr::SpaceLocationFlags::EMPTY,
                    pose: identity_xr_pose(),
                };
                assert_eq!(
                    locate_space(sp, base, xr::Time::from_nanos(1_000_000), &mut loc),
                    xr::Result::SUCCESS
                );
                last = [
                    loc.pose.position.x,
                    loc.pose.position.y,
                    loc.pose.position.z,
                ];
                if (0..3).all(|i| (last[i] - expected[i]).abs() < 1e-3) {
                    return last;
                }
                thread::sleep(Duration::from_millis(3));
            }
            last
        };

        let p0 = wait_pos(view_space, floor_space, [0.0, 1.6, 0.0]);
        assert!((p0[1] - 1.6).abs() < 1e-3, "initial head: {p0:?}");

        // 1. Anchor Space Drag while holding left SPACE_DRAG_HOLD, then drag hand by (+0.5, +0.2, 0.0).
        let hold = snail_local_ipc::touch_plus_buttons::SPACE_DRAG_HOLD;
        publish(
            2,
            1,
            [0.0, 1.6, 0.0],
            [-0.2, 1.0, -0.3],
            hold,
            [0.2, 1.0, -0.3],
        );
        thread::sleep(Duration::from_millis(15));
        publish(
            3,
            1,
            [0.0, 1.6, 0.0],
            [0.3, 1.2, -0.3],
            hold,
            [0.2, 1.0, -0.3],
        );

        // Head shifts by (-0.5, -0.2, 0.0) in STAGE / LOCAL_FLOOR.
        let dragged_head = wait_pos(view_space, floor_space, [-0.5, 1.4, 0.0]);
        assert!(
            (dragged_head[0] - -0.5).abs() < 1e-3 && (dragged_head[1] - 1.4).abs() < 1e-3,
            "dragged head: {dragged_head:?}"
        );
        // Right controller shifts by the exact same offset (-0.5, -0.2, 0.0).
        let dragged_right = wait_pos(right_grip, stage_space, [-0.3, 0.8, -0.3]);
        assert!(
            (dragged_right[0] - -0.3).abs() < 1e-3 && (dragged_right[1] - 0.8).abs() < 1e-3,
            "dragged right grip: {dragged_right:?}"
        );
        // Left controller relative to VIEW cancels the world offset!
        let left_in_view = wait_pos(left_grip, view_space, [0.3, -0.4, -0.3]);
        assert!(
            (left_in_view[0] - 0.3).abs() < 1e-3 && (left_in_view[1] - -0.4).abs() < 1e-3,
            "left in view: {left_in_view:?}"
        );
        // Views also reflect the dragged head position.
        let mut view_state = xr::ViewState {
            ty: xr::ViewState::TYPE,
            next: ptr::null_mut(),
            view_state_flags: xr::ViewStateFlags::EMPTY,
        };
        let mut views = [xr::View {
            ty: xr::View::TYPE,
            next: ptr::null_mut(),
            pose: identity_xr_pose(),
            fov: xr::Fovf::default(),
        }; 2];
        let mut view_count = 0_u32;
        assert_eq!(
            locate_views(
                session,
                &xr::ViewLocateInfo {
                    ty: xr::ViewLocateInfo::TYPE,
                    next: ptr::null(),
                    view_configuration_type: xr::ViewConfigurationType::PRIMARY_STEREO,
                    display_time: xr::Time::from_nanos(1_000_000),
                    space: stage_space,
                },
                &mut view_state,
                2,
                &mut view_count,
                views.as_mut_ptr()
            ),
            xr::Result::SUCCESS
        );
        let mid_x = 0.5 * (views[0].pose.position.x + views[1].pose.position.x);
        let mid_y = 0.5 * (views[0].pose.position.y + views[1].pose.position.y);
        assert!((mid_x - -0.5).abs() < 1e-3 && (mid_y - 1.4).abs() < 1e-3);

        // Synthetic SPACE_DRAG_HOLD must not trigger menu action.
        let active = xr::ActiveActionSet {
            action_set: set,
            subaction_path: xr::Path::NULL,
        };
        assert_eq!(
            sync(
                session,
                &xr::ActionsSyncInfo {
                    ty: xr::ActionsSyncInfo::TYPE,
                    next: ptr::null(),
                    count_active_action_sets: 1,
                    active_action_sets: &active,
                }
            ),
            xr::Result::SUCCESS
        );
        let mut menu_state = xr::ActionStateBoolean {
            ty: xr::ActionStateBoolean::TYPE,
            next: ptr::null_mut(),
            current_state: xr::TRUE,
            changed_since_last_sync: xr::FALSE,
            last_change_time: xr::Time::from_nanos(0),
            is_active: xr::FALSE,
        };
        assert_eq!(
            get_bool(
                session,
                &xr::ActionStateGetInfo {
                    ty: xr::ActionStateGetInfo::TYPE,
                    next: ptr::null(),
                    action: menu_act,
                    subaction_path: xr::Path::NULL,
                },
                &mut menu_state
            ),
            xr::Result::SUCCESS
        );
        assert_eq!(menu_state.current_state, xr::FALSE);

        // 2. Release keeps offset; SPACE_DRAG_RESET zeroes it back to origin.
        publish(4, 1, [0.0, 1.6, 0.0], [0.3, 1.2, -0.3], 0, [0.2, 1.0, -0.3]);
        thread::sleep(Duration::from_millis(15));
        let kept = wait_pos(view_space, floor_space, [-0.5, 1.4, 0.0]);
        assert!(
            (kept[0] - -0.5).abs() < 1e-3,
            "kept after release: {kept:?}"
        );

        let reset = snail_local_ipc::touch_plus_buttons::SPACE_DRAG_RESET;
        publish(
            5,
            1,
            [0.0, 1.6, 0.0],
            [0.3, 1.2, -0.3],
            reset,
            [0.2, 1.0, -0.3],
        );
        let after_reset = wait_pos(view_space, floor_space, [0.0, 1.6, 0.0]);
        assert!(
            (after_reset[0] - 0.0).abs() < 1e-3 && (after_reset[1] - 1.6).abs() < 1e-3,
            "after reset: {after_reset:?}"
        );

        // 3. Drag again, then simulate Meta recenter (generation 1 -> 2):
        //    offset clears automatically AND xrPollEvent delivers ReferenceSpaceChangePending.
        publish(
            6,
            1,
            [0.0, 1.6, 0.0],
            [0.0, 1.0, 0.0],
            hold,
            [0.2, 1.0, -0.3],
        );
        thread::sleep(Duration::from_millis(15));
        publish(
            7,
            1,
            [0.0, 1.6, 0.0],
            [0.0, 0.5, 0.0],
            hold,
            [0.2, 1.0, -0.3],
        );
        let dragged_up = wait_pos(view_space, floor_space, [0.0, 2.1, 0.0]);
        assert!(
            (dragged_up[1] - 2.1).abs() < 1e-3,
            "dragged up: {dragged_up:?}"
        );

        publish(8, 2, [0.0, 1.65, 0.0], [0.0, 0.5, 0.0], 0, [0.2, 1.0, -0.3]);
        let recentered = wait_pos(view_space, floor_space, [0.0, 1.65, 0.0]);
        assert!(
            (recentered[1] - 1.65).abs() < 1e-3,
            "recenter must clear space drag and apply new origin: {recentered:?}"
        );

        let mut changed_spaces = Vec::new();
        loop {
            ev.ty = xr::EventDataBuffer::TYPE;
            ev.next = ptr::null();
            if poll_event(instance, &mut ev) != xr::Result::SUCCESS {
                break;
            }
            if ev.ty == xr::EventDataReferenceSpaceChangePending::TYPE {
                let change = &*(&ev as *const xr::EventDataBuffer)
                    .cast::<xr::EventDataReferenceSpaceChangePending>();
                assert_eq!(change.session, session);
                assert_eq!(change.pose_valid, xr::FALSE);
                assert!(change.change_time.as_nanos() > 0);
                changed_spaces.push(change.reference_space_type);
            }
        }
        assert!(
            changed_spaces.contains(&xr::ReferenceSpaceType::STAGE)
                && changed_spaces.contains(&xr::ReferenceSpaceType::LOCAL_FLOOR),
            "expected ReferenceSpaceChangePending for STAGE and LOCAL_FLOOR, got {changed_spaces:?}"
        );

        assert_eq!(destroy_session(session), xr::Result::SUCCESS);
        assert_eq!(destroy_instance(instance), xr::Result::SUCCESS);
    }
    reset_runtime_ipc_config();
}
