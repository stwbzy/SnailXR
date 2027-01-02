#![doc = include_str!("../README.md")]

macro_rules! xr_try {
    ($value:expr) => {
        match $value {
            Ok(value) => value,
            Err(result) => return result,
        }
    };
}

mod actions;
mod calibration_worker;
mod extensions;
mod frames;
mod graphics;
mod ipc_bridge;
mod lifecycle;
mod sessions;
mod spaces;
mod tracking;

use actions::*;
use extensions::*;
use frames::*;
use graphics::*;
use ipc_bridge::*;
use sessions::*;
use spaces::*;

use std::collections::VecDeque;
use std::ffi::{c_char, CStr};
use std::mem::{size_of, transmute_copy};
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};

use ash::{vk, vk::Handle as VkHandle};
use openxr_sys::{self as xr, Handle};
use snail_core::{FrameId, TimestampNs};
use snail_gpu::{CapturePool, CapturedEye, GpuDevice, GpuImage, SubmitResult};
use snail_local_ipc::SystemMonotonicClock;
use snail_runtime::{CalibrationSlot, RigidTransform};

pub use calibration_worker::{CalibrationWorker, CalibrationWorkerConfig, CalibrationWorkerReport};
pub use ipc_bridge::{configure_runtime_ipc, reset_runtime_ipc_config, RuntimeIpcConfig};
pub use tracking::{
    app_space_binding, calibration_revocation_handle, calibration_status, install_calibration,
    last_view_tracking, revoke_calibration, submit_calibrated_tracking, CalibrationRevocation,
    ProviderTrackingError, RemoteInputClaim,
};

use lifecycle::ImageOrder;

const API_VERSION: xr::Version = xr::Version::new(1, 1, 38);
const SYSTEM: u64 = 1;
const PERIOD: i64 = 11_111_111;
const MAX_SPACES: usize = 8;
const MAX_SWAPCHAINS: usize = 8;
const MAX_EVENTS: usize = 32;

const EXTENSIONS: [(&[u8], u32); 9] = [
    (xr::MND_HEADLESS_EXTENSION_NAME, 3),
    (xr::KHR_VULKAN_ENABLE_EXTENSION_NAME, 8),
    (xr::KHR_VULKAN_ENABLE2_EXTENSION_NAME, 2),
    (xr::KHR_OPENGL_ENABLE_EXTENSION_NAME, 10),
    (xr::KHR_CONVERT_TIMESPEC_TIME_EXTENSION_NAME, 1),
    (xr::KHR_COMPOSITION_LAYER_DEPTH_EXTENSION_NAME, 6),
    (xr::KHR_VISIBILITY_MASK_EXTENSION_NAME, 2),
    (xr::META_TOUCH_CONTROLLER_PLUS_EXTENSION_NAME, 1),
    (xr::FB_DISPLAY_REFRESH_RATE_EXTENSION_NAME, 1),
];

#[derive(Clone, Copy, Debug, Default)]
pub struct ProviderReport {
    pub sessions_created: u64,
    pub frames_ended: u64,
    pub captured_eyes: u64,
    pub capture_drops: u64,
    pub ipc_frames_submitted: u64,
    pub quad_layers_submitted: u64,
    pub depth_layers_submitted: u64,
    pub haptics_sent: u64,
    pub last_frame_id: Option<FrameId>,
}

pub(crate) struct InstanceData {
    pub handle: u64,
    pub headless: bool,
    pub vulkan: bool,
    pub vulkan2: bool,
    pub opengl: bool,
    pub timespec: bool,
    pub depth_layer: bool,
    pub visibility_mask: bool,
    pub touch_plus: bool,
    pub display_refresh_rate: bool,
    pub graphics_requirements: bool,
    pub opengl_requirements: bool,
    pub vk_instance: Option<u64>,
    pub physical: Option<u64>,
    pub actions: ActionRegistry,
}

impl InstanceData {
    pub(crate) fn has_vulkan(&self) -> bool {
        self.vulkan || self.vulkan2
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SpaceData {
    pub handle: u64,
    pub logical_id: u64,
    pub kind: xr::ReferenceSpaceType,
    pub offset: [f32; 3],
    pub pose_in_reference_space: RigidTransform,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[allow(clippy::enum_variant_names)]
pub(crate) enum QueuedEvent {
    SessionStateChanged {
        session: u64,
        state: xr::SessionState,
        time: i64,
    },
    InteractionProfileChanged {
        session: u64,
    },
    DisplayRefreshRateChanged {
        session: u64,
        from_hz: f32,
        to_hz: f32,
    },
    ReferenceSpaceChangePending {
        session: u64,
        reference_space_type: xr::ReferenceSpaceType,
        change_time: i64,
    },
    #[allow(dead_code)]
    VisibilityMaskChanged {
        session: u64,
        view_configuration_type: xr::ViewConfigurationType,
        view_index: u32,
    },
}

impl QueuedEvent {
    fn session_id(&self) -> u64 {
        match *self {
            Self::SessionStateChanged { session, .. }
            | Self::InteractionProfileChanged { session }
            | Self::DisplayRefreshRateChanged { session, .. }
            | Self::ReferenceSpaceChangePending { session, .. }
            | Self::VisibilityMaskChanged { session, .. } => session,
        }
    }
}

pub(crate) struct SessionData {
    pub handle: u64,
    pub app_epoch: u128,
    pub next_space_id: u64,
    pub calibration: CalibrationSlot,
    pub calibration_revocation: Arc<AtomicU64>,
    pub calibration_worker_claim: Option<Arc<AtomicBool>>,
    pub applied_revocation: u64,
    pub remote_input: bool,
    // One historical successful LOCAL view query, not another tracking queue.
    pub last_view_tracking: Option<(u64, i64, snail_runtime::CalibratedTracking)>,
    pub last_live_pose_seq: u32,
    pub last_space_key: Option<snail_runtime::SpaceKey>,
    pub lifecycle: xr::SessionState,
    pub running: bool,
    pub frame_waiting: bool,
    pub frame_waited: bool,
    pub frame_begun: bool,
    pub last_prediction: i64,
    pub frame_begin_ns: i64,
    pub phase_pacer: snail_timing::PhaseSyncPacer,
    pub graphics: Option<GpuDevice>,
    pub vk_export: Option<VulkanSwapchainContext>,
    pub opengl_session: bool,
    pub virtual_swapchains: bool,
    pub spaces: [Option<SpaceData>; MAX_SPACES],
    pub swapchains: [Option<SwapchainData>; MAX_SWAPCHAINS],
    pub capture: Option<Arc<Mutex<CapturePool>>>,
    pub ipc: IpcBridge,
    pub actions: SessionActions,
    pub next_ipc_image_id: u64,
    pub active_overlay_slots: [bool; snail_local_ipc::MAX_COMPOSITOR_OVERLAY_SLOTS],
    pub last_reported_refresh_hz: f32,
    pub last_space_drag_reset_seq: u64,
}

impl SessionData {
    pub(crate) fn has_render_backing(&self) -> bool {
        self.graphics.is_some()
            || self.vk_export.is_some()
            || self.opengl_session
            || self.virtual_swapchains
    }

    pub(crate) fn alloc_ipc_image_id(&mut self) -> u64 {
        let id = self.next_ipc_image_id.max(1);
        self.next_ipc_image_id = id.checked_add(1).unwrap_or(1);
        id
    }
}

pub(crate) struct State {
    pub next_handle: u64,
    pub next_frame: FrameId,
    pub instance: Option<InstanceData>,
    pub session: Option<SessionData>,
    pub events: VecDeque<QueuedEvent>,
    pub report: ProviderReport,
}

impl Default for State {
    fn default() -> Self {
        Self {
            next_handle: 1,
            next_frame: FrameId::new(1),
            instance: None,
            session: None,
            events: VecDeque::with_capacity(MAX_EVENTS),
            report: ProviderReport::default(),
        }
    }
}

impl State {
    pub(crate) fn handle(&mut self) -> Result<u64, xr::Result> {
        let value = self.next_handle;
        self.next_handle = value
            .checked_add(1)
            .ok_or(xr::Result::ERROR_LIMIT_REACHED)?;
        Ok(value)
    }

    pub(crate) fn instance(&self, handle: xr::Instance) -> Result<&InstanceData, xr::Result> {
        self.instance
            .as_ref()
            .filter(|value| value.handle == handle.into_raw())
            .ok_or(xr::Result::ERROR_HANDLE_INVALID)
    }

    pub(crate) fn instance_mut(
        &mut self,
        handle: xr::Instance,
    ) -> Result<&mut InstanceData, xr::Result> {
        self.instance
            .as_mut()
            .filter(|value| value.handle == handle.into_raw())
            .ok_or(xr::Result::ERROR_HANDLE_INVALID)
    }

    pub(crate) fn session(&mut self, handle: xr::Session) -> Result<&mut SessionData, xr::Result> {
        self.session
            .as_mut()
            .filter(|value| value.handle == handle.into_raw())
            .ok_or(xr::Result::ERROR_HANDLE_INVALID)
    }

    pub(crate) fn push_events(
        &mut self,
        session: u64,
        states: &[xr::SessionState],
    ) -> Result<(), xr::Result> {
        if MAX_EVENTS.saturating_sub(self.events.len()) < states.len() {
            return Err(xr::Result::ERROR_LIMIT_REACHED);
        }
        let time = i64::try_from(
            SystemMonotonicClock
                .now()
                .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)?
                .as_nanos(),
        )
        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)?;
        for state in states {
            self.events.push_back(QueuedEvent::SessionStateChanged {
                session,
                state: *state,
                time,
            });
        }
        Ok(())
    }

    pub(crate) fn push_interaction_profile_changed(
        &mut self,
        session: u64,
    ) -> Result<(), xr::Result> {
        if self.events.len() >= MAX_EVENTS {
            return Err(xr::Result::ERROR_LIMIT_REACHED);
        }
        self.events
            .push_back(QueuedEvent::InteractionProfileChanged { session });
        Ok(())
    }

    pub(crate) fn push_display_refresh_rate_changed(
        &mut self,
        session: u64,
        from_hz: f32,
        to_hz: f32,
    ) -> Result<(), xr::Result> {
        if self.events.len() >= MAX_EVENTS {
            return Err(xr::Result::ERROR_LIMIT_REACHED);
        }
        self.events
            .push_back(QueuedEvent::DisplayRefreshRateChanged {
                session,
                from_hz,
                to_hz,
            });
        Ok(())
    }

    pub(crate) fn push_reference_space_change_pending(
        &mut self,
        session: u64,
        reference_space_type: xr::ReferenceSpaceType,
        change_time: i64,
    ) -> Result<(), xr::Result> {
        if self.events.len() >= MAX_EVENTS {
            return Err(xr::Result::ERROR_LIMIT_REACHED);
        }
        self.events
            .push_back(QueuedEvent::ReferenceSpaceChangePending {
                session,
                reference_space_type,
                change_time,
            });
        Ok(())
    }
}

static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static FRAME_CV: Condvar = Condvar::new();

/// Acquires runtime state, serializing concurrent multi-threaded OpenXR calls
/// (e.g. Unity main thread polling actions/spaces alongside render thread frame calls).
pub(crate) fn locked() -> Result<MutexGuard<'static, State>, xr::Result> {
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
}

/// Nonblocking lock acquisition for host-local calibration control APIs (RFC-0004).
pub(crate) fn try_locked() -> Result<MutexGuard<'static, State>, xr::Result> {
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .try_lock()
        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
}

pub(crate) fn notify_frame_state() {
    FRAME_CV.notify_all();
}

pub(crate) fn wait_frame_state_timeout(
    guard: MutexGuard<'static, State>,
    timeout: std::time::Duration,
) -> Result<MutexGuard<'static, State>, xr::Result> {
    FRAME_CV
        .wait_timeout(guard, timeout)
        .map(|(g, _)| g)
        .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
}

/// Provider diagnostics; never a headset pose or frame channel.
pub fn report() -> Result<ProviderReport, xr::Result> {
    Ok(locked()?.report)
}

/// Current session's bounded GPU accounting; diagnostic only, not a resource IPC.
pub fn capture_report() -> Result<Option<snail_gpu::CaptureReport>, xr::Result> {
    let pool = locked()?
        .session
        .as_ref()
        .and_then(|session| session.capture.as_ref())
        .cloned();
    pool.map(|pool| {
        pool.try_lock()
            .map(|pool| pool.report())
            .map_err(|_| xr::Result::ERROR_RUNTIME_FAILURE)
    })
    .transpose()
}

/// One session's owned bounded readback pool. It has no callback/state lock,
/// no FIFO and no borrowed image handle exposed to the consumer.
pub struct CaptureConsumer(Arc<Mutex<CapturePool>>);
impl CaptureConsumer {
    pub fn try_take(&self) -> Result<Option<CapturedEye>, String> {
        let mut pool = match self.0.try_lock() {
            Ok(pool) => pool,
            Err(std::sync::TryLockError::WouldBlock) => return Ok(None),
            Err(_) => return Err("owned capture pool poisoned".into()),
        };
        pool.try_take().map_err(|error| error.to_string())
    }
}

/// Obtain before starting the sole capture consumer, outside frame callbacks.
/// # Safety
/// The app's borrowed Vulkan instance/device/queue must outlive this consumer,
/// including pending captures. Join/drop it before destroying the app graphics
/// context. This is not a portable or cross-process GPU handle.
pub unsafe fn capture_consumer() -> Result<CaptureConsumer, String> {
    let state = locked().map_err(|result| format!("provider: {result:?}"))?;
    Ok(CaptureConsumer(
        state
            .session
            .as_ref()
            .ok_or("no provider session")?
            .capture
            .as_ref()
            .ok_or("no graphics capture pool")?
            .clone(),
    ))
}

/// Laboratory consumer only: readback allocates and must not run in XR callbacks.
pub fn take_capture() -> Result<Option<CapturedEye>, String> {
    // SAFETY: this synchronous readback's guard never escapes; the owning app
    // already must serialize graphics/session teardown with provider calls.
    unsafe { capture_consumer()? }.try_take()
}

/// # Safety
/// Loader pointers must refer to initialized correctly sized ABI structures.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn xrNegotiateLoaderRuntimeInterface(
    loader: *const xr::NegotiateLoaderInfo,
    request: *mut xr::NegotiateRuntimeRequest,
) -> xr::Result {
    if loader.is_null() || request.is_null() {
        return xr::Result::ERROR_INITIALIZATION_FAILED;
    }
    // SAFETY: caller supplies loader-owned readable/writable negotiation storage.
    let (loader, request) = unsafe { (&*loader, &mut *request) };
    if loader.struct_type != xr::LoaderInterfaceStructs::LOADER_INFO
        || loader.struct_version != xr::LOADER_INFO_STRUCT_VERSION as u32
        || loader.struct_size != size_of::<xr::NegotiateLoaderInfo>()
        || request.struct_type != xr::LoaderInterfaceStructs::RUNTIME_REQUEST
        || request.struct_version != xr::RUNTIME_INFO_STRUCT_VERSION as u32
        || request.struct_size != size_of::<xr::NegotiateRuntimeRequest>()
        || loader.min_interface_version > 1
        || loader.max_interface_version < 1
        || loader.min_api_version > API_VERSION
        || loader.max_api_version < xr::Version::new(1, 0, 0)
    {
        return xr::Result::ERROR_INITIALIZATION_FAILED;
    }
    request.runtime_interface_version = 1;
    request.runtime_api_version = API_VERSION.min(loader.max_api_version);
    request.get_instance_proc_addr = Some(get_proc);
    xr::Result::SUCCESS
}

fn erase<T: Copy>(function: T) -> xr::pfn::VoidFunction {
    // SAFETY: all call sites pair a generated Khronos function pointer with its
    // command name; platform function-pointer representations have equal size.
    unsafe { transmute_copy(&function) }
}

unsafe extern "system" fn get_proc(
    instance: xr::Instance,
    name: *const c_char,
    output: *mut Option<xr::pfn::VoidFunction>,
) -> xr::Result {
    if name.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: OpenXR valid usage supplies a NUL-terminated name and writable output.
    let name = unsafe {
        *output = None;
        CStr::from_ptr(name)
    }
    .to_bytes();
    if instance == xr::Instance::NULL {
        if !matches!(
            name,
            b"xrGetInstanceProcAddr"
                | b"xrCreateInstance"
                | b"xrEnumerateInstanceExtensionProperties"
                | b"xrEnumerateApiLayerProperties"
        ) {
            return xr::Result::ERROR_HANDLE_INVALID;
        }
    } else {
        let state = xr_try!(locked());
        let data = xr_try!(state.instance(instance));
        let requires_vulkan1 = matches!(
            name,
            b"xrGetVulkanGraphicsRequirementsKHR"
                | b"xrGetVulkanGraphicsDeviceKHR"
                | b"xrGetVulkanInstanceExtensionsKHR"
                | b"xrGetVulkanDeviceExtensionsKHR"
        );
        let requires_vulkan2 = matches!(
            name,
            b"xrGetVulkanGraphicsRequirements2KHR"
                | b"xrGetVulkanGraphicsDevice2KHR"
                | b"xrCreateVulkanInstanceKHR"
                | b"xrCreateVulkanDeviceKHR"
        );
        let requires_timespec = matches!(
            name,
            b"xrConvertTimeToTimespecTimeKHR" | b"xrConvertTimespecTimeToTimeKHR"
        );
        let requires_opengl = matches!(name, b"xrGetOpenGLGraphicsRequirementsKHR");
        let requires_visibility_mask = matches!(name, b"xrGetVisibilityMaskKHR");
        let requires_display_refresh_rate = matches!(
            name,
            b"xrEnumerateDisplayRefreshRatesFB"
                | b"xrGetDisplayRefreshRateFB"
                | b"xrRequestDisplayRefreshRateFB"
        );
        if (requires_vulkan1 && !data.vulkan)
            || (requires_vulkan2 && !data.vulkan2)
            || (requires_timespec && !data.timespec)
            || (requires_opengl && !data.opengl)
            || (requires_visibility_mask && !data.visibility_mask)
            || (requires_display_refresh_rate && !data.display_refresh_rate)
        {
            return xr::Result::ERROR_FUNCTION_UNSUPPORTED;
        }
    }
    macro_rules! command {
        ($function:ident, $type:ident) => {
            Some(erase($function as xr::pfn::$type))
        };
    }
    let function = match name {
        // Loader / Instance
        b"xrGetInstanceProcAddr" => command!(get_proc, GetInstanceProcAddr),
        b"xrEnumerateApiLayerProperties" => {
            command!(enumerate_api_layers, EnumerateApiLayerProperties)
        }
        b"xrEnumerateInstanceExtensionProperties" => {
            command!(enumerate_extensions, EnumerateInstanceExtensionProperties)
        }
        b"xrCreateInstance" => command!(create_instance, CreateInstance),
        b"xrDestroyInstance" => command!(destroy_instance, DestroyInstance),
        b"xrGetInstanceProperties" => command!(instance_properties, GetInstanceProperties),
        b"xrResultToString" => command!(result_to_string, ResultToString),
        b"xrStructureTypeToString" => command!(structure_type_to_string, StructureTypeToString),

        // System & Views
        b"xrGetSystem" => command!(get_system, GetSystem),
        b"xrGetSystemProperties" => command!(system_properties, GetSystemProperties),
        b"xrEnumerateViewConfigurations" => {
            command!(view_configurations, EnumerateViewConfigurations)
        }
        b"xrGetViewConfigurationProperties" => {
            command!(view_properties, GetViewConfigurationProperties)
        }
        b"xrEnumerateViewConfigurationViews" => {
            command!(view_descriptions, EnumerateViewConfigurationViews)
        }
        b"xrEnumerateEnvironmentBlendModes" => {
            command!(blend_modes, EnumerateEnvironmentBlendModes)
        }

        // Session & Events
        b"xrCreateSession" => command!(create_session, CreateSession),
        b"xrDestroySession" => command!(destroy_session, DestroySession),
        b"xrBeginSession" => command!(begin_session, BeginSession),
        b"xrRequestExitSession" => command!(request_exit, RequestExitSession),
        b"xrEndSession" => command!(end_session, EndSession),
        b"xrPollEvent" => command!(poll_event, PollEvent),

        // Spaces & Views
        b"xrEnumerateReferenceSpaces" => command!(reference_spaces, EnumerateReferenceSpaces),
        b"xrCreateReferenceSpace" => command!(create_space, CreateReferenceSpace),
        b"xrGetReferenceSpaceBoundsRect" => {
            command!(reference_space_bounds_rect, GetReferenceSpaceBoundsRect)
        }
        b"xrDestroySpace" => command!(destroy_space, DestroySpace),
        b"xrLocateSpace" => command!(locate_space, LocateSpace),
        b"xrLocateSpaces" => command!(locate_spaces, LocateSpaces),
        b"xrLocateViews" => command!(locate_views, LocateViews),

        // Frame Loop
        b"xrWaitFrame" => command!(wait_frame, WaitFrame),
        b"xrBeginFrame" => command!(begin_frame, BeginFrame),
        b"xrEndFrame" => command!(end_frame, EndFrame),

        // Swapchains
        b"xrEnumerateSwapchainFormats" => command!(swapchain_formats, EnumerateSwapchainFormats),
        b"xrCreateSwapchain" => command!(create_swapchain, CreateSwapchain),
        b"xrDestroySwapchain" => command!(destroy_swapchain, DestroySwapchain),
        b"xrEnumerateSwapchainImages" => command!(swapchain_images, EnumerateSwapchainImages),
        b"xrAcquireSwapchainImage" => command!(acquire_image, AcquireSwapchainImage),
        b"xrWaitSwapchainImage" => command!(wait_image, WaitSwapchainImage),
        b"xrReleaseSwapchainImage" => command!(release_image, ReleaseSwapchainImage),

        // Paths, Actions & Haptics
        b"xrStringToPath" => command!(string_to_path, StringToPath),
        b"xrPathToString" => command!(path_to_string, PathToString),
        b"xrCreateActionSet" => command!(create_action_set, CreateActionSet),
        b"xrDestroyActionSet" => command!(destroy_action_set, DestroyActionSet),
        b"xrCreateAction" => command!(create_action, CreateAction),
        b"xrDestroyAction" => command!(destroy_action, DestroyAction),
        b"xrSuggestInteractionProfileBindings" => command!(
            suggest_interaction_profile_bindings,
            SuggestInteractionProfileBindings
        ),
        b"xrAttachSessionActionSets" => {
            command!(attach_session_action_sets, AttachSessionActionSets)
        }
        b"xrGetCurrentInteractionProfile" => {
            command!(
                get_current_interaction_profile,
                GetCurrentInteractionProfile
            )
        }
        b"xrSyncActions" => command!(sync_actions, SyncActions),
        b"xrGetActionStateBoolean" => command!(get_action_state_boolean, GetActionStateBoolean),
        b"xrGetActionStateFloat" => command!(get_action_state_float, GetActionStateFloat),
        b"xrGetActionStateVector2f" => command!(get_action_state_vector2f, GetActionStateVector2f),
        b"xrGetActionStatePose" => command!(get_action_state_pose, GetActionStatePose),
        b"xrCreateActionSpace" => command!(create_action_space, CreateActionSpace),
        b"xrEnumerateBoundSourcesForAction" => command!(
            enumerate_bound_sources_for_action,
            EnumerateBoundSourcesForAction
        ),
        b"xrGetInputSourceLocalizedName" => {
            command!(get_input_source_localized_name, GetInputSourceLocalizedName)
        }
        b"xrApplyHapticFeedback" => command!(apply_haptic_feedback, ApplyHapticFeedback),
        b"xrStopHapticFeedback" => command!(stop_haptic_feedback, StopHapticFeedback),

        // XR_KHR_vulkan_enable
        b"xrGetVulkanGraphicsRequirementsKHR" => {
            command!(graphics_requirements, GetVulkanGraphicsRequirementsKHR)
        }
        b"xrGetVulkanGraphicsDeviceKHR" => command!(graphics_device, GetVulkanGraphicsDeviceKHR),
        b"xrGetVulkanInstanceExtensionsKHR" => {
            command!(vulkan_instance_extensions, GetVulkanInstanceExtensionsKHR)
        }
        b"xrGetVulkanDeviceExtensionsKHR" => {
            command!(vulkan_device_extensions, GetVulkanDeviceExtensionsKHR)
        }

        // XR_KHR_vulkan_enable2
        b"xrGetVulkanGraphicsRequirements2KHR" => {
            command!(graphics_requirements2, GetVulkanGraphicsRequirements2KHR)
        }
        b"xrCreateVulkanInstanceKHR" => {
            command!(create_vulkan_instance, CreateVulkanInstanceKHR)
        }
        b"xrGetVulkanGraphicsDevice2KHR" => {
            command!(graphics_device2, GetVulkanGraphicsDevice2KHR)
        }
        b"xrCreateVulkanDeviceKHR" => command!(create_vulkan_device, CreateVulkanDeviceKHR),

        // XR_KHR_convert_timespec_time
        b"xrConvertTimeToTimespecTimeKHR" => {
            command!(time_to_timespec, ConvertTimeToTimespecTimeKHR)
        }
        b"xrConvertTimespecTimeToTimeKHR" => {
            command!(timespec_to_time, ConvertTimespecTimeToTimeKHR)
        }

        // XR_KHR_opengl_enable
        b"xrGetOpenGLGraphicsRequirementsKHR" => {
            command!(
                opengl_graphics_requirements,
                GetOpenGLGraphicsRequirementsKHR
            )
        }

        // XR_KHR_visibility_mask
        b"xrGetVisibilityMaskKHR" => command!(get_visibility_mask, GetVisibilityMaskKHR),

        // XR_FB_display_refresh_rate
        b"xrEnumerateDisplayRefreshRatesFB" => {
            command!(
                enumerate_display_refresh_rates,
                EnumerateDisplayRefreshRatesFB
            )
        }
        b"xrGetDisplayRefreshRateFB" => {
            command!(get_display_refresh_rate, GetDisplayRefreshRateFB)
        }
        b"xrRequestDisplayRefreshRateFB" => {
            command!(request_display_refresh_rate, RequestDisplayRefreshRateFB)
        }
        _ => None,
    };
    // SAFETY: initialized writable function output belongs to this caller.
    unsafe {
        *output = function;
    }
    if function.is_some() {
        xr::Result::SUCCESS
    } else {
        xr::Result::ERROR_FUNCTION_UNSUPPORTED
    }
}

unsafe extern "system" fn enumerate_api_layers(
    capacity: u32,
    count: *mut u32,
    values: *mut xr::ApiLayerProperties,
) -> xr::Result {
    if count.is_null() || (capacity > 0 && values.is_null()) {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides writable count output.
    unsafe {
        *count = 0;
    }
    xr::Result::SUCCESS
}

unsafe extern "system" fn enumerate_extensions(
    layer: *const c_char,
    capacity: u32,
    count: *mut u32,
    values: *mut xr::ExtensionProperties,
) -> xr::Result {
    if !layer.is_null() {
        return xr::Result::ERROR_API_LAYER_NOT_PRESENT;
    }
    if count.is_null() || capacity > 0 && values.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides count and capacity-described output array.
    unsafe {
        *count = EXTENSIONS.len() as u32;
    }
    if capacity == 0 {
        return xr::Result::SUCCESS;
    }
    if capacity < EXTENSIONS.len() as u32 {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }
    for (index, (name, version)) in EXTENSIONS.iter().enumerate() {
        // SAFETY: capacity was checked; valid usage initializes each output header.
        let value = unsafe { &mut *values.add(index) };
        if value.ty != xr::ExtensionProperties::TYPE {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        value.extension_name = [0; xr::MAX_EXTENSION_NAME_SIZE];
        for (target, byte) in value.extension_name.iter_mut().zip(*name) {
            *target = *byte as c_char;
        }
        value.extension_version = *version;
    }
    xr::Result::SUCCESS
}

unsafe extern "system" fn create_instance(
    info: *const xr::InstanceCreateInfo,
    output: *mut xr::Instance,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller owns initialized instance creation input during this call.
    let info = unsafe { &*info };
    if info.ty != xr::InstanceCreateInfo::TYPE
        || info.enabled_extension_count > 64
        || info.enabled_extension_count > 0 && info.enabled_extension_names.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if !info.create_flags.is_empty() || info.enabled_api_layer_count != 0 {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let ver = info.application_info.api_version;
    if ver.major() != 1 || ver.minor() > 1 {
        return xr::Result::ERROR_API_VERSION_UNSUPPORTED;
    }
    let mut state = xr_try!(locked());
    if state.instance.is_some() {
        return xr::Result::ERROR_LIMIT_REACHED;
    }
    let mut data = InstanceData {
        handle: 0,
        headless: false,
        vulkan: false,
        vulkan2: false,
        opengl: false,
        timespec: false,
        depth_layer: false,
        visibility_mask: false,
        touch_plus: false,
        display_refresh_rate: false,
        graphics_requirements: false,
        opengl_requirements: false,
        vk_instance: None,
        physical: None,
        actions: ActionRegistry::default(),
    };
    for index in 0..info.enabled_extension_count as usize {
        // SAFETY: extension count names readable pointers to NUL-terminated names.
        let name = unsafe { *info.enabled_extension_names.add(index) };
        if name.is_null() {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        // SAFETY: nonnull extension name follows the OpenXR string ABI contract.
        match unsafe { CStr::from_ptr(name) }.to_bytes_with_nul() {
            xr::MND_HEADLESS_EXTENSION_NAME => data.headless = true,
            xr::KHR_VULKAN_ENABLE_EXTENSION_NAME => data.vulkan = true,
            xr::KHR_VULKAN_ENABLE2_EXTENSION_NAME => data.vulkan2 = true,
            xr::KHR_OPENGL_ENABLE_EXTENSION_NAME => data.opengl = true,
            xr::KHR_CONVERT_TIMESPEC_TIME_EXTENSION_NAME => data.timespec = true,
            xr::KHR_COMPOSITION_LAYER_DEPTH_EXTENSION_NAME => data.depth_layer = true,
            xr::KHR_VISIBILITY_MASK_EXTENSION_NAME => data.visibility_mask = true,
            xr::META_TOUCH_CONTROLLER_PLUS_EXTENSION_NAME => data.touch_plus = true,
            xr::FB_DISPLAY_REFRESH_RATE_EXTENSION_NAME => data.display_refresh_rate = true,
            _ => return xr::Result::ERROR_EXTENSION_NOT_PRESENT,
        }
    }
    data.handle = xr_try!(state.handle());
    // SAFETY: writable handle output; values are monotonically allocated, not pointers.
    unsafe {
        *output = xr::Instance::from_raw(data.handle);
    }
    state.instance = Some(data);
    state.report = ProviderReport::default();
    xr::Result::SUCCESS
}

unsafe extern "system" fn destroy_instance(instance: xr::Instance) -> xr::Result {
    let mut state = xr_try!(locked());
    xr_try!(state.instance(instance));
    // Session Drop destroys capture/swapchains/IPC workers off frame path.
    state.session = None;
    state.instance = None;
    state.events.clear();
    notify_frame_state();
    xr::Result::SUCCESS
}

unsafe extern "system" fn instance_properties(
    instance: xr::Instance,
    output: *mut xr::InstanceProperties,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(state.instance(instance));
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: valid usage supplies writable initialized output header.
    let output = unsafe { &mut *output };
    if output.ty != xr::InstanceProperties::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    output.runtime_version = xr::Version::new(0, 2, 0);
    output.runtime_name = [0; xr::MAX_RUNTIME_NAME_SIZE];
    for (target, byte) in output
        .runtime_name
        .iter_mut()
        .zip(b"SnailXR OpenXR Runtime\0")
    {
        *target = *byte as c_char;
    }
    xr::Result::SUCCESS
}

unsafe fn write_fixed_cstr(dst: *mut c_char, max_len: usize, text: &str) {
    let bytes = text.as_bytes();
    let copy_len = bytes.len().min(max_len.saturating_sub(1));
    for (i, &b) in bytes[..copy_len].iter().enumerate() {
        // SAFETY: caller guarantees `dst` has at least `max_len` writable bytes.
        unsafe {
            *dst.add(i) = b as c_char;
        }
    }
    // SAFETY: `copy_len < max_len`, so trailing NUL fits in `dst`.
    unsafe {
        *dst.add(copy_len) = 0;
    }
}

unsafe extern "system" fn result_to_string(
    instance: xr::Instance,
    value: xr::Result,
    buffer: *mut c_char,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(state.instance(instance));
    if buffer.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let text = format!("XR_{value:?}");
    // SAFETY: OpenXR guarantees `buffer` holds `XR_MAX_RESULT_STRING_SIZE` bytes.
    unsafe { write_fixed_cstr(buffer, xr::MAX_RESULT_STRING_SIZE, &text) };
    xr::Result::SUCCESS
}

unsafe extern "system" fn structure_type_to_string(
    instance: xr::Instance,
    value: xr::StructureType,
    buffer: *mut c_char,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(state.instance(instance));
    if buffer.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let text = format!("XR_TYPE_{value:?}");
    // SAFETY: OpenXR guarantees `buffer` holds `XR_MAX_STRUCTURE_NAME_SIZE` bytes.
    unsafe { write_fixed_cstr(buffer, xr::MAX_STRUCTURE_NAME_SIZE, &text) };
    xr::Result::SUCCESS
}

unsafe extern "system" fn get_system(
    instance: xr::Instance,
    info: *const xr::SystemGetInfo,
    output: *mut xr::SystemId,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(state.instance(instance));
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: readable system request and writable ID output follow valid usage.
    let info = unsafe { &*info };
    if info.ty != xr::SystemGetInfo::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if info.form_factor != xr::FormFactor::HEAD_MOUNTED_DISPLAY {
        return xr::Result::ERROR_FORM_FACTOR_UNSUPPORTED;
    }
    // SAFETY: checked writable output; this runtime owns its single HMD system.
    unsafe {
        *output = xr::SystemId::from_raw(SYSTEM);
    }
    xr::Result::SUCCESS
}

pub(crate) fn system(
    state: &State,
    instance: xr::Instance,
    id: xr::SystemId,
) -> Result<(), xr::Result> {
    state.instance(instance)?;
    if id.into_raw() != SYSTEM {
        Err(xr::Result::ERROR_SYSTEM_INVALID)
    } else {
        Ok(())
    }
}

unsafe extern "system" fn system_properties(
    instance: xr::Instance,
    id: xr::SystemId,
    output: *mut xr::SystemProperties,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(system(&state, instance, id));
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies writable initialized system property storage.
    let output = unsafe { &mut *output };
    if output.ty != xr::SystemProperties::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    output.system_id = id;
    output.vendor_id = 0x2833; // Meta/Oculus USB VID convention for Quest HMD
    output.system_name = [0; xr::MAX_SYSTEM_NAME_SIZE];
    for (target, byte) in output
        .system_name
        .iter_mut()
        .zip(b"SnailXR Meta Quest HMD\0")
    {
        *target = *byte as c_char;
    }
    output.graphics_properties = xr::SystemGraphicsProperties {
        max_swapchain_image_width: 4096,
        max_swapchain_image_height: 4096,
        max_layer_count: 16,
    };
    output.tracking_properties = xr::SystemTrackingProperties {
        orientation_tracking: xr::TRUE,
        position_tracking: xr::TRUE,
    };
    xr::Result::SUCCESS
}

pub(crate) unsafe fn enumerate<T: Copy>(
    items: &[T],
    capacity: u32,
    count: *mut u32,
    values: *mut T,
) -> xr::Result {
    if count.is_null() || capacity > 0 && values.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller owns count; capacity specifies storage readable/writable for T.
    unsafe {
        *count = items.len() as u32;
    }
    if capacity == 0 {
        return xr::Result::SUCCESS;
    }
    if capacity < items.len() as u32 {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }
    // SAFETY: checked capacity contains items.len() output entries, disjoint from input.
    unsafe {
        ptr::copy_nonoverlapping(items.as_ptr(), values, items.len());
    }
    xr::Result::SUCCESS
}

unsafe extern "system" fn view_configurations(
    instance: xr::Instance,
    id: xr::SystemId,
    capacity: u32,
    count: *mut u32,
    values: *mut xr::ViewConfigurationType,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(system(&state, instance, id));
    // SAFETY: forwarded valid usage output array for the fixed supported stereo enum.
    unsafe {
        enumerate(
            &[xr::ViewConfigurationType::PRIMARY_STEREO],
            capacity,
            count,
            values,
        )
    }
}

unsafe extern "system" fn view_properties(
    instance: xr::Instance,
    id: xr::SystemId,
    kind: xr::ViewConfigurationType,
    output: *mut xr::ViewConfigurationProperties,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(system(&state, instance, id));
    if kind != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: checked property pointer refers to caller's initialized header/storage.
    let output = unsafe { &mut *output };
    if output.ty != xr::ViewConfigurationProperties::TYPE {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    output.view_configuration_type = kind;
    output.fov_mutable = xr::TRUE;
    xr::Result::SUCCESS
}

unsafe extern "system" fn view_descriptions(
    instance: xr::Instance,
    id: xr::SystemId,
    kind: xr::ViewConfigurationType,
    capacity: u32,
    count: *mut u32,
    views: *mut xr::ViewConfigurationView,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(system(&state, instance, id));
    if kind != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    if count.is_null() || capacity > 0 && views.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: count is writable and an adequate view array has initialized headers.
    unsafe {
        *count = 2;
    }
    if capacity == 0 {
        return xr::Result::SUCCESS;
    }
    if capacity < 2 {
        return xr::Result::ERROR_SIZE_INSUFFICIENT;
    }
    let (rec_w, rec_h) = state
        .session
        .as_ref()
        .map(|s| s.ipc.feedback().recommended_eye_size())
        .unwrap_or_else(|| LiveOpticsAndFeedback::default().recommended_eye_size());
    for index in 0..2 {
        // SAFETY: capacity includes both view structures throughout this call.
        let view = unsafe { &mut *views.add(index) };
        if view.ty != xr::ViewConfigurationView::TYPE {
            return xr::Result::ERROR_VALIDATION_FAILURE;
        }
        view.recommended_image_rect_width = rec_w;
        view.recommended_image_rect_height = rec_h;
        view.max_image_rect_width = 4096;
        view.max_image_rect_height = 4096;
        view.recommended_swapchain_sample_count = 1;
        view.max_swapchain_sample_count = 4;
    }
    xr::Result::SUCCESS
}

unsafe extern "system" fn blend_modes(
    instance: xr::Instance,
    id: xr::SystemId,
    kind: xr::ViewConfigurationType,
    capacity: u32,
    count: *mut u32,
    modes: *mut xr::EnvironmentBlendMode,
) -> xr::Result {
    let state = xr_try!(locked());
    xr_try!(system(&state, instance, id));
    if kind != xr::ViewConfigurationType::PRIMARY_STEREO {
        return xr::Result::ERROR_VIEW_CONFIGURATION_TYPE_UNSUPPORTED;
    }
    // SAFETY: valid capacity/count/modes output ABI; opaque is the only supported mode.
    unsafe { enumerate(&[xr::EnvironmentBlendMode::OPAQUE], capacity, count, modes) }
}

impl Drop for SessionData {
    fn drop(&mut self) {
        // Cleanly release all swapchain GPU objects and unregister DMA-BUF IDs
        // before shutting down the IPC workers or dropping the Vulkan context.
        for slot in &mut self.swapchains {
            if let Some(chain) = slot.take() {
                graphics::release_swapchain_resources(chain, self.vk_export.as_ref(), &self.ipc);
            }
        }
        if let Some(vk_export) = self.vk_export.take() {
            for id in vk_export.registered_pool_image_ids() {
                self.ipc.enqueue_frame(FrameWorkItem::UnregisterImage(
                    snail_local_ipc::UnregisterImageMsg { image_id: id },
                ));
            }
            drop(vk_export);
        }
        if let Some(graphics) = &self.graphics {
            let _ = graphics.quiesce_lifecycle();
        }
        self.capture = None;
        self.ipc.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_admission_is_bounded_transactional_and_timestamps_the_transition() {
        let mut state = State::default();
        state
            .push_events(1, &[xr::SessionState::READY; MAX_EVENTS - 1])
            .unwrap();
        let before = state.events.clone();
        assert_eq!(
            state.push_events(1, &[xr::SessionState::VISIBLE, xr::SessionState::FOCUSED]),
            Err(xr::Result::ERROR_LIMIT_REACHED)
        );
        assert_eq!(state.events, before);
        assert!(matches!(
            state.events.front(),
            Some(QueuedEvent::SessionStateChanged { time, .. }) if *time > 0
        ));
    }

    #[test]
    fn exhausted_native_ids_do_not_wrap_or_alias_a_stale_handle() {
        let mut state = State {
            next_handle: u64::MAX,
            ..State::default()
        };
        assert_eq!(state.handle(), Err(xr::Result::ERROR_LIMIT_REACHED));
        assert_eq!(state.next_handle, u64::MAX);
    }
}
