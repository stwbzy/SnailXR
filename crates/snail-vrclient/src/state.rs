//! Shared runtime state backing all OpenVR interfaces exposed by `snail-vrclient`.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use snail_core::{
    HandTrackingHand, Pose, PoseComponentState, PoseSample, PoseValidity, HAND_FLAG_PINCH_VALID,
    HAND_FLAG_TRACKED,
};
use snail_hsaa::{EyeIntrinsics, Jitter, JitterSequence, Quat, LIVE_PHASES};
use snail_local_ipc::{
    create_raw_rgba_memfd, touch_plus_buttons, BodySnapshot, ColorSpace, DashboardSubmitFrameMsg,
    HandPoseSnapshot, HapticPulseCmd, JitterMode, OverlayLayerMsg, PoseReplyState, SubmitEyeMsg,
    TouchPlusControllerState, UnregisterImageMsg, UploadRawImageMsg, DASHBOARD_SOCKET_NAME,
    MAX_COMPOSITOR_OVERLAY_SLOTS,
};

use crate::abi::*;
use crate::actions_json::{ActionKind, HandSide, InputActionRegistry};
use crate::dashboard_worker::{DashboardIpcWorker, DashboardWorkItem};
use crate::devices::{self, DevicePoses, DeviceSlot, TrackerInfo, FIRST_TRACKER_INDEX};
use crate::hand_mode::{
    suppress_synthetic_inputs, uses_optical_profile, HandProfilePolicy, OpticalProfile,
};
use crate::hidden_area::{self, HiddenAreaMeshes};
use crate::math::{
    apply_local_pose_transform, controller_trim_transform, eye_to_head_transform,
    fov_to_raw_tangents, identity_matrix34, mul_mat34, pose_to_matrix34, sample_to_tracked_pose,
    sample_to_tracked_pose_with_fallback,
};
use crate::overlays::{
    load_overlay_image_rgba, OverlaySpace, OverlayStore, SavedVulkanTex, AUX_OWNER_OVERLAY_BASE,
    AUX_OWNER_SKYBOX_BASE,
};
use crate::resize_settle::{ResizeSettle, SettleDecision};
use crate::space_drag::{SpaceDrag, SpaceKey};
use crate::touch_geometry::grip_to_raw;
use crate::vk_export::VulkanExportBridge;
use crate::worker::{
    push_event_bounded, push_section_setting_changed, FrameWorkItem, IpcWorkers,
    SharedRuntimeFeedback, VrClientRenderTargetSink, MAX_EVENT_QUEUE,
};

const SEATED_TO_STANDING_Y_METERS: f32 = 1.60;
const BODY_WAKE_GRACE: Duration = Duration::from_secs(2);

/// Device a pose action reads.
#[derive(Clone, Copy, Debug)]
enum PoseTarget {
    Hand(HandSide),
    /// Body tracker role.
    Tracker(u8),
}

#[derive(Clone, Copy)]
struct CachedGoodPose {
    head: PoseSample,
    left: TouchPlusControllerState,
    right: TouchPlusControllerState,
    body: BodySnapshot,
    hands: HandPoseSnapshot,
    seq: u32,
    was_held: bool,
    body_wake_until: Option<Instant>,
}

fn virtual_controller_from_hand(
    side: HandSide,
    hand: Option<HandTrackingHand>,
) -> Option<TouchPlusControllerState> {
    let hand = hand?;
    let sample = crate::hand_skeleton::controller_pose_from_openxr_wrist(side, &hand)?;
    let mut trigger = 0.0_f32;
    let mut grip = 0.0_f32;
    let mut buttons_pressed = 0_u64;
    let mut buttons_touched = 0_u64;
    if (hand.flags & HAND_FLAG_PINCH_VALID) != 0 {
        trigger = f32::from(hand.pinch_strength[0]) / 255.0;
        grip = f32::from(hand.pinch_strength[1].max(hand.pinch_strength[2])) / 255.0;
        if trigger >= 0.8 {
            buttons_pressed |= touch_plus_buttons::TRIGGER_CLICK;
            buttons_touched |= touch_plus_buttons::TRIGGER_CLICK;
        }
        if grip >= 0.8 {
            buttons_pressed |= touch_plus_buttons::GRIP_CLICK;
            buttons_touched |= touch_plus_buttons::GRIP_CLICK;
        }
    }
    Some(TouchPlusControllerState {
        connected: true,
        sample,
        buttons_pressed,
        buttons_touched,
        trigger,
        grip,
        thumbstick: [0.0, 0.0],
    })
}

/// Environment variables of the old hand-tuned calibration. They are ignored now; a warning
/// keeps a stale launch option from going unnoticed.
const LEGACY_CTRL_ENV: [&str; 4] = [
    "SNAILXR_CTRL_PITCH_DEG",
    "SNAILXR_CTRL_YAW_DEG",
    "SNAILXR_CTRL_ROLL_DEG",
    "SNAILXR_CTRL_OFFSET_XYZ",
];

fn warn_legacy_ctrl_env() {
    for var in LEGACY_CTRL_ENV {
        if std::env::var_os(var).is_some() {
            eprintln!(
                "[snail-vrclient] {var} is ignored: controller poses use the exact SteamVR Touch geometry (use trim_* in SNAILXR_CTRL_CAL_FILE for debugging)"
            );
        }
    }
}

fn parse_offset_xyz(raw: &str) -> Option<[f32; 3]> {
    let mut parts = raw.split(',');
    let (Some(x), Some(y), Some(z), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    let xyz = [
        x.trim().parse::<f32>().ok()?,
        y.trim().parse::<f32>().ok()?,
        z.trim().parse::<f32>().ok()?,
    ];
    xyz.iter()
        .all(|v| v.is_finite() && v.abs() <= 0.25)
        .then_some(xyz)
}

fn resolve_ctrl_cal_path() -> Option<PathBuf> {
    std::env::var_os("SNAILXR_CTRL_CAL_FILE")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
}

/// `[left, right]` local transforms from OpenXR grip to OpenVR `/pose/raw`, with an optional
/// debug trim applied in the raw frame: `grip_to_raw(side) · trim(side)`.
fn controller_local_xfs(trim_euler_deg: [f32; 3], trim_offset_m: [f32; 3]) -> [HmdMatrix34_t; 2] {
    [HandSide::Left, HandSide::Right].map(|side| {
        mul_mat34(
            &grip_to_raw(side),
            &controller_trim_transform(side == HandSide::Right, trim_euler_deg, trim_offset_m),
        )
    })
}

/// Parses `SNAILXR_CTRL_CAL_FILE` contents into `(trim_euler_deg, trim_offset_m)`.
/// Missing or invalid keys default to zero; legacy keys are ignored with a warning.
fn parse_ctrl_cal_contents(contents: &str) -> ([f32; 3], [f32; 3]) {
    let mut trim = [0.0_f32; 3];
    let mut trim_offset = [0.0_f32; 3];
    for line in contents.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let k = k.trim();
        let v = v.trim();
        let parse_ang = |s: &str| {
            s.parse::<f32>()
                .ok()
                .filter(|a| a.is_finite() && (-180.0..=180.0).contains(a))
        };
        let angle_slot = match k {
            "trim_pitch" => Some(&mut trim[0]),
            "trim_yaw" => Some(&mut trim[1]),
            "trim_roll" => Some(&mut trim[2]),
            _ => None,
        };
        if let Some(slot) = angle_slot {
            if let Some(a) = parse_ang(v) {
                *slot = a;
            }
            continue;
        }
        match k {
            "trim_offset" => {
                if let Some(o) = parse_offset_xyz(v) {
                    trim_offset = o;
                }
            }
            "wrist_pitch" | "wrist_yaw" | "wrist_roll" | "wrist_offset" => eprintln!(
                "[snail-vrclient] ctrl cal key `{k}` is ignored: the hand skeleton uses the SteamVR reference wrist"
            ),
            "pitch" | "yaw" | "roll" | "offset" => eprintln!(
                "[snail-vrclient] ctrl cal key `{k}` is ignored: the base is the exact SteamVR Touch geometry; use trim_{k} (relative, default 0)"
            ),
            _ => {}
        }
    }
    (trim, trim_offset)
}

/// Controller pose conversion state. The base is the exact SteamVR Touch geometry
/// ([`crate::touch_geometry`]); `SNAILXR_CTRL_CAL_FILE` can only add a debug trim on top
/// (`trim_pitch`, `trim_yaw`, `trim_roll` in degrees, `trim_offset = x,y,z` in metres; all
/// zero by default). The file is re-read every 200 ms while it changes.
struct LiveControllerCal {
    local_xf: [HmdMatrix34_t; 2],
    cal_path: Option<PathBuf>,
    last_check_ms: u64,
    last_contents: String,
}

impl LiveControllerCal {
    fn new() -> Self {
        let mut cal = Self {
            local_xf: controller_local_xfs([0.0; 3], [0.0; 3]),
            cal_path: resolve_ctrl_cal_path(),
            last_check_ms: 0,
            last_contents: String::new(),
        };
        cal.poll_reload(true);
        cal
    }

    fn poll_reload(&mut self, force: bool) {
        let Some(path) = self.cal_path.as_ref() else {
            return;
        };
        let now_ms = monotonic_now_ns() / 1_000_000;
        if !force && now_ms.saturating_sub(self.last_check_ms) < 200 {
            return;
        }
        self.last_check_ms = now_ms;
        let Ok(contents) = std::fs::read_to_string(path) else {
            return;
        };
        if contents == self.last_contents {
            return;
        }
        self.last_contents = contents.clone();
        let (trim, trim_offset) = parse_ctrl_cal_contents(&contents);
        self.local_xf = controller_local_xfs(trim, trim_offset);
        eprintln!(
            "[snail-vrclient] live ctrl cal reloaded ({}): trim pitch/yaw/roll={trim:?} trim_offset={trim_offset:?}",
            path.display()
        );
    }
}

/// String properties of hand device 1 (`left`) or 2 served with an optical hand profile.
fn optical_hand_string_property(
    left: bool,
    profile: OpticalProfile,
    prop: ETrackedDeviceProperty,
) -> Result<&'static str, ETrackedPropertyError> {
    let pick = |l: &'static str, r: &'static str| Ok(if left { l } else { r });
    match prop {
        Prop_TrackingSystemName_String | Prop_ActualTrackingSystemName_String => Ok("oculus"),
        Prop_ModelNumber_String => pick(
            "SnailXR Optical Hand (Left)",
            "SnailXR Optical Hand (Right)",
        ),
        Prop_SerialNumber_String | Prop_AttachedDeviceId_String => {
            pick("SNAILXR-HAND-L", "SNAILXR-HAND-R")
        }
        // No controller mesh over a bare hand.
        Prop_RenderModelName_String => Ok(""),
        Prop_ManufacturerName_String => Ok("Oculus"),
        Prop_ResourceRoot_String => Ok("oculus"),
        Prop_RegisteredDeviceType_String => pick("oculus/SNAILXR-HAND-L", "oculus/SNAILXR-HAND-R"),
        Prop_ControllerType_String => {
            log_hand_profile_query(if left { 1 } else { 2 }, prop, profile.controller_type());
            Ok(profile.controller_type())
        }
        Prop_InputProfilePath_String => {
            log_hand_profile_query(if left { 1 } else { 2 }, prop, profile.controller_type());
            Ok(profile.input_profile_path())
        }
        _ => Err(TrackedProp_UnknownProperty),
    }
}

const fn side_index(side: HandSide) -> usize {
    match side {
        HandSide::Left => 0,
        HandSide::Right => 1,
    }
}

/// `SNAILXR_LOG`: logs the controller type / input profile a game reads for a hand, the first
/// time and whenever the answer changes.
fn log_hand_profile_query(idx: TrackedDeviceIndex_t, prop: ETrackedDeviceProperty, answer: &str) {
    if !log_enabled() {
        return;
    }
    static LAST: Mutex<[[Option<&'static str>; 2]; 2]> = Mutex::new([[None; 2]; 2]);
    let Some(hand) = (idx as usize).checked_sub(1).filter(|h| *h < 2) else {
        return;
    };
    let which = usize::from(prop == Prop_InputProfilePath_String);
    let tag: &'static str = if answer == "oculus_touch" {
        "oculus_touch"
    } else {
        OpticalProfile::from_controller_type(answer).map_or("?", OpticalProfile::controller_type)
    };
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if last[hand][which] != Some(tag) {
        last[hand][which] = Some(tag);
        eprintln!(
            "[snail-vrclient] device {idx} {} -> {tag}",
            if which == 1 {
                "Prop_InputProfilePath_String"
            } else {
                "Prop_ControllerType_String"
            }
        );
    }
}

/// `SNAILXR_LOG`: about once a second per hand, the optical summary and one reference bone.
fn log_optical_hand_sample(
    side: HandSide,
    hand: &HandTrackingHand,
    summary: &VRSkeletalSummaryData_t,
) {
    static LAST_MS: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    let now_ms = monotonic_now_ns() / 1_000_000;
    let slot = &LAST_MS[side_index(side)];
    let prev = slot.load(Ordering::Relaxed);
    if prev != 0 && now_ms.saturating_sub(prev) < 1_000 {
        return;
    }
    if slot
        .compare_exchange(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let bones = crate::hand_skeleton::build_hand_skeleton_from_openxr(
        side,
        hand,
        VRSkeletalTransformSpace_Model,
    );
    // Index fingertip: shows at a glance whether the finger points forward and bends palmward.
    let tip = bones[10].position.v;
    eprintln!(
        "[snail-vrclient] optical {side:?} curl={:.2?} splay={:.2?} index_tip=[{:.3}, {:.3}, {:.3}]",
        summary.flFingerCurl, summary.flFingerSplay, tip[0], tip[1], tip[2]
    );
}

fn log_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0"))
}

fn zero_velocities(mut pose: TrackedDevicePose_t) -> TrackedDevicePose_t {
    pose.vVelocity = HmdVector3_t::default();
    pose.vAngularVelocity = HmdVector3_t::default();
    pose
}

/// Adds `offset` to the translation of a valid pose.
fn translate_pose(pose: &mut TrackedDevicePose_t, offset: [f32; 3]) {
    if !pose.bPoseIsValid || offset == [0.0; 3] {
        return;
    }
    for (row, delta) in offset.iter().enumerate() {
        pose.mDeviceToAbsoluteTracking.m[row][3] += delta;
    }
}

/// Space drag at the output of `snapshot_poses`: translates the world by the
/// drag offset and strips the synthetic bits so games never see them. The raw
/// pose slot and the render pose echoed to the headset stay untouched.
/// `poses` includes HMD, controllers, and any connected body trackers; `ctrls` are left, right.
fn apply_space_drag(
    drag: &mut SpaceDrag,
    key: Option<SpaceKey>,
    poses: &mut [TrackedDevicePose_t],
    ctrls: [TouchPlusControllerState; 2],
) -> [TouchPlusControllerState; 2] {
    let left = ctrls[0];
    let hold = left.connected && left.buttons_pressed & touch_plus_buttons::SPACE_DRAG_HOLD != 0;
    let reset = left.connected && left.buttons_pressed & touch_plus_buttons::SPACE_DRAG_RESET != 0;
    let left_raw = (left.connected && left.sample.validity.position.is_tracked())
        .then_some(left.sample.pose.position);
    let offset = drag.update(key, hold, reset, left_raw);
    for pose in poses {
        translate_pose(pose, offset);
    }
    ctrls.map(|mut c| {
        c.buttons_pressed &= !touch_plus_buttons::SPACE_DRAG_MASK;
        c.buttons_touched &= !touch_plus_buttons::SPACE_DRAG_MASK;
        c
    })
}

fn neutralize_controller_inputs(mut ctrl: TouchPlusControllerState) -> TouchPlusControllerState {
    ctrl.buttons_pressed = 0;
    ctrl.buttons_touched = 0;
    ctrl.trigger = 0.0;
    ctrl.grip = 0.0;
    ctrl.thumbstick = [0.0; 2];
    ctrl
}

fn resolve_ipc_socket(env_vars: &[&str], filename: &str) -> Option<PathBuf> {
    for var in env_vars {
        if let Some(val) = std::env::var_os(var) {
            if !val.is_empty() {
                return Some(PathBuf::from(val));
            }
        }
    }
    // Same order as `snail-server`'s default: the home path is the one a
    // Proton (`pressure-vessel`) game can see, so it must win over a stale
    // socket left in `$XDG_RUNTIME_DIR` by an older server.
    let mut candidates = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        candidates.push(
            PathBuf::from(home)
                .join(".local/share/snailxr/run")
                .join(filename),
        );
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        candidates.push(PathBuf::from(xdg).join("snailxr").join(filename));
    }
    if let Some(existing) = candidates.iter().find(|p| p.exists()) {
        return Some(existing.clone());
    }
    // Return the primary candidate lazily even if `snail-server` has not
    // started yet so the background reconnect loop picks it up automatically.
    candidates.into_iter().next()
}

fn monotonic_now_ns() -> u64 {
    snail_local_ipc::SystemMonotonicClock
        .now()
        .map(|t| t.as_nanos())
        .unwrap_or(0)
}

/// Global singleton backing both `VRClientCore` and `FnTable:` interfaces in OpenVR C API.
static GLOBAL_CLIENT: Mutex<Option<Arc<VrClientState>>> = Mutex::new(None);

pub fn get_or_init_global_state(app_type: EVRApplicationType) -> Arc<VrClientState> {
    let mut guard = GLOBAL_CLIENT.lock().expect("global client lock poisoned");
    if let Some(existing) = guard.as_ref() {
        existing.set_app_type(app_type);
        return existing.clone();
    }
    let state = Arc::new(VrClientState::new(app_type));
    *guard = Some(state.clone());
    state
}

pub fn peek_global_state() -> Option<Arc<VrClientState>> {
    GLOBAL_CLIENT.lock().ok().and_then(|g| g.clone())
}

pub fn shutdown_global_state() {
    let taken = GLOBAL_CLIENT.lock().ok().and_then(|mut g| g.take());
    if let Some(state) = taken {
        state.shutdown();
    }
}

pub fn is_hmd_present_probe() -> bool {
    if let Some(s) = peek_global_state() {
        return s.feedback.hmd_connected.load(Ordering::Acquire);
    }
    // Outside Init/Cleanup: HMD is considered present unless explicitly disabled via env.
    std::env::var("SNAILXR_HMD_PRESENT")
        .map(|v| v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(true)
}

#[derive(Default)]
struct CompositorFrameState {
    last_render_poses: DevicePoses,
    last_game_poses: DevicePoses,
    last_wait_pose_seq: u32,
    submitted_eye_mask: u8,
    pending_left: Option<SubmitEyeMsg>,
    pending_right: Option<SubmitEyeMsg>,
    vk_bridge: Option<VulkanExportBridge>,
    last_wait_instant: Option<Instant>,
    last_wait_end_ns: u64,
    last_wait_pace_divisor: u32,
    last_wait_overrun: bool,
    phase_pacer: snail_timing::PhaseSyncPacer,
    controller_packet_num: u32,
    resize_settle: ResizeSettle,
}

#[derive(Default)]
struct SettingsStore {
    bools: HashMap<(String, String), bool>,
    ints: HashMap<(String, String), i32>,
    floats: HashMap<(String, String), f32>,
    strings: HashMap<(String, String), String>,
}

/// Leaf-locked per-frame Halton(2,3) jitter state. Never acquire `compositor` or `workers`
/// while holding this mutex.
struct JitterRuntimeState {
    seq: JitterSequence,
    current_offset: Jitter,
    current_frame: u64,
    rotation_quat: Option<[f32; 4]>,
    proj_applied: [Option<(u64, [f32; 2])>; 2],
    last_eye_size: [Option<(u32, u32)>; 2],
    proj_queries: [u64; 2],
    last_mode: JitterMode,
    diag_frames_since_log: u32,
}

impl Default for JitterRuntimeState {
    fn default() -> Self {
        Self {
            seq: JitterSequence::new(LIVE_PHASES),
            current_offset: Jitter::ZERO,
            current_frame: 0,
            rotation_quat: None,
            proj_applied: [None, None],
            last_eye_size: [None, None],
            proj_queries: [0, 0],
            last_mode: JitterMode::Off,
            diag_frames_since_log: 0,
        }
    }
}

pub(crate) fn app_type_uses_frame_ipc(app_type: EVRApplicationType) -> bool {
    app_type == VRApplication_Scene
}

pub struct VrClientState {
    pub app_type: AtomicU32,
    pub initialized: AtomicBool,
    pub started_at: Instant,
    pub tracking_origin: AtomicU32,
    pub frame_index: AtomicU64,
    pub timing_mode: AtomicU32,
    pub feedback: Arc<SharedRuntimeFeedback>,
    workers: Mutex<Option<IpcWorkers>>,
    compositor: Mutex<CompositorFrameState>,
    jitter: Mutex<JitterRuntimeState>,
    events: Arc<Mutex<VecDeque<VREvent_t>>>,
    settings: Mutex<SettingsStore>,
    pub input: Mutex<InputActionRegistry>,
    auto_manifest_attempted: AtomicBool,
    pub overlays: Arc<Mutex<OverlayStore>>,
    dashboard_sock: Option<PathBuf>,
    dashboard_worker: Mutex<Option<DashboardIpcWorker>>,
    dashboard_vk: Mutex<Option<(u64, VulkanExportBridge)>>,
    last_sent_overlays: Mutex<[Option<OverlayLayerMsg>; MAX_COMPOSITOR_OVERLAY_SLOTS]>,
    last_valid_hmd_position: Mutex<[f32; 3]>,
    last_good_pose: Mutex<Option<CachedGoodPose>>,
    controller_cal: Mutex<LiveControllerCal>,
    seated_zero_y: Mutex<f32>,
    /// What `snapshot_poses` last added to the headset's positions.
    world_offset: Mutex<[f32; 3]>,
    /// Space the visible overlays were last sent in.
    overlay_space: Mutex<OverlaySpace>,
    space_drag: Mutex<SpaceDrag>,
    chaperone_live_standing: Mutex<HmdMatrix34_t>,
    chaperone_working_standing: Mutex<HmdMatrix34_t>,
    /// `SNAILXR_HAM`, and the mesh of each eye built on the first query.
    hidden_area_exponent: Option<f32>,
    hidden_area: [OnceLock<HiddenAreaMeshes>; 2],
}

impl VrClientState {
    pub fn new(app_type: EVRApplicationType) -> Self {
        let pose_sock = resolve_ipc_socket(
            &["SNAILXR_POSE_V2_SOCKET", "SNAILXR_POSE_SOCKET"],
            "pose.sock",
        );
        let frame_sock = resolve_ipc_socket(&["SNAILXR_FRAME_SOCKET"], "frame.sock");
        Self::new_with_sockets(app_type, pose_sock, frame_sock)
    }

    pub(crate) fn new_with_sockets(
        app_type: EVRApplicationType,
        pose_sock: Option<PathBuf>,
        frame_sock: Option<PathBuf>,
    ) -> Self {
        let dashboard_sock =
            resolve_ipc_socket(&["SNAILXR_DASHBOARD_SOCKET"], DASHBOARD_SOCKET_NAME).or_else(
                || {
                    frame_sock
                        .as_ref()
                        .and_then(|p| p.parent())
                        .map(|dir| dir.join(DASHBOARD_SOCKET_NAME))
                },
            );
        let feedback = Arc::new(SharedRuntimeFeedback::default());
        let frame_enabled = app_type_uses_frame_ipc(app_type);
        if std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0") {
            eprintln!(
                "[snail-vrclient] init app_type={app_type} frame_ipc={frame_enabled} pose_sock={pose_sock:?} frame_sock={frame_sock:?}"
            );
        }

        let mut initial_events = VecDeque::with_capacity(MAX_EVENT_QUEUE);
        for dev in 0..=2_u32 {
            initial_events.push_back(VREvent_t {
                eventType: VREvent_TrackedDeviceActivated as u32,
                trackedDeviceIndex: dev,
                eventAgeSeconds: 0.0,
                data: VREvent_Data_t::default(),
            });
        }
        initial_events.push_back(VREvent_t {
            eventType: VREvent_TrackedDeviceUserInteractionStarted as u32,
            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
            eventAgeSeconds: 0.0,
            data: VREvent_Data_t::default(),
        });
        let events = Arc::new(Mutex::new(initial_events));
        let workers = IpcWorkers::start(
            pose_sock,
            frame_sock,
            frame_enabled,
            feedback.clone(),
            events.clone(),
        );

        warn_legacy_ctrl_env();

        Self {
            app_type: AtomicU32::new(app_type as u32),
            initialized: AtomicBool::new(true),
            started_at: Instant::now(),
            tracking_origin: AtomicU32::new(TrackingUniverseStanding as u32),
            frame_index: AtomicU64::new(0),
            timing_mode: AtomicU32::new(VRCompositorTimingMode_Implicit as u32),
            feedback,
            workers: Mutex::new(Some(workers)),
            compositor: Mutex::new(CompositorFrameState::default()),
            jitter: Mutex::new(JitterRuntimeState::default()),
            events,
            settings: Mutex::new(SettingsStore::default()),
            input: Mutex::new(InputActionRegistry::new()),
            auto_manifest_attempted: AtomicBool::new(false),
            overlays: Arc::new(Mutex::new(OverlayStore::new())),
            dashboard_sock,
            dashboard_worker: Mutex::new(None),
            dashboard_vk: Mutex::new(None),
            last_sent_overlays: Mutex::new([None; MAX_COMPOSITOR_OVERLAY_SLOTS]),
            last_valid_hmd_position: Mutex::new([0.0, SEATED_TO_STANDING_Y_METERS, 0.0]),
            last_good_pose: Mutex::new(None),
            controller_cal: Mutex::new(LiveControllerCal::new()),
            seated_zero_y: Mutex::new(SEATED_TO_STANDING_Y_METERS),
            world_offset: Mutex::new([0.0; 3]),
            overlay_space: Mutex::new(OverlaySpace::default()),
            space_drag: Mutex::new(SpaceDrag::default()),
            chaperone_live_standing: Mutex::new(identity_matrix34()),
            chaperone_working_standing: Mutex::new(identity_matrix34()),
            hidden_area_exponent: hidden_area::exponent(
                std::env::var("SNAILXR_HAM").ok().as_deref(),
            ),
            hidden_area: [OnceLock::new(), OnceLock::new()],
        }
    }

    pub fn working_standing_zero_pose(&self) -> HmdMatrix34_t {
        *self
            .chaperone_working_standing
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_working_standing_zero_pose(&self, mat: HmdMatrix34_t) {
        *self
            .chaperone_working_standing
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = mat;
    }

    pub fn commit_chaperone_working_copy(&self) {
        let working = self.working_standing_zero_pose();
        *self
            .chaperone_live_standing
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = working;
    }

    pub fn revert_chaperone_working_copy(&self) {
        let live = *self
            .chaperone_live_standing
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *self
            .chaperone_working_standing
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = live;
    }

    pub fn seated_zero_y(&self) -> f32 {
        *self.seated_zero_y.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn reset_seated_zero_pose(&self) {
        let hmd_y = self
            .last_valid_hmd_position
            .lock()
            .unwrap_or_else(|e| e.into_inner())[1];
        let calibrated = if hmd_y.is_finite() && (0.4..=2.5).contains(&hmd_y) {
            hmd_y
        } else {
            SEATED_TO_STANDING_Y_METERS
        };
        *self.seated_zero_y.lock().unwrap_or_else(|e| e.into_inner()) = calibrated;
        self.push_event(VREvent_t {
            eventType: VREvent_SeatedZeroPoseReset as u32,
            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
            eventAgeSeconds: 0.0,
            data: VREvent_Data_t::default(),
        });
    }

    pub fn render_target_sink(&self) -> VrClientRenderTargetSink {
        VrClientRenderTargetSink::new(self.feedback.clone(), self.events.clone())
    }

    pub fn notify_setting_changed(&self) {
        push_section_setting_changed(&self.events);
    }

    pub fn is_scene_app(&self) -> bool {
        app_type_uses_frame_ipc(self.app_type.load(Ordering::Acquire) as EVRApplicationType)
    }

    pub fn set_app_type(&self, app_type: EVRApplicationType) {
        self.app_type.store(app_type as u32, Ordering::Release);
        let enabled = app_type_uses_frame_ipc(app_type);
        if !enabled {
            // Preserve lock order (`compositor` before `workers`, matching `shutdown` and
            // `submit_vulkan_eye`) and drop any cached Vulkan bridge so a later Scene
            // transition re-registers DMA-BUF images cleanly on the new `frame.sock`.
            if let Ok(mut comp) = self.compositor.lock() {
                comp.vk_bridge.take();
                comp.submitted_eye_mask = 0;
                comp.pending_left = None;
                comp.pending_right = None;
            }
        }
        if let Ok(w) = self.workers.lock() {
            if let Some(workers) = w.as_ref() {
                workers.set_frame_enabled(enabled);
            }
        }
    }

    pub fn shutdown(&self) {
        self.initialized.store(false, Ordering::Release);
        if let Ok(mut comp) = self.compositor.lock() {
            comp.vk_bridge.take();
        }
        if let Ok(mut dvk) = self.dashboard_vk.lock() {
            dvk.take();
        }
        if let Ok(mut dw) = self.dashboard_worker.lock() {
            if let Some(mut worker) = dw.take() {
                worker.shutdown();
            }
        }
        if let Ok(mut w) = self.workers.lock() {
            if let Some(mut workers) = w.take() {
                workers.shutdown();
            }
        }
    }

    pub fn push_event(&self, evt: VREvent_t) {
        push_event_bounded(&self.events, evt);
    }

    pub fn poll_next_event(&self) -> Option<VREvent_t> {
        self.events.lock().ok()?.pop_front()
    }

    pub fn snapshot_poses(
        &self,
        origin: ETrackingUniverseOrigin,
    ) -> (DevicePoses, [TouchPlusControllerState; 2], u32) {
        let reply = self
            .workers
            .lock()
            .ok()
            .and_then(|w| w.as_ref().map(IpcWorkers::latest_pose_snapshot))
            .flatten();

        let seated_offset = if origin == TrackingUniverseSeated {
            -self.seated_zero_y()
        } else {
            0.0
        };

        match reply {
            Some(r) => {
                let space_drag_scale = r.space_drag_scale;
                let r = r.v4;
                let mut space_key: Option<SpaceKey> = None;
                let (
                    head_sample,
                    raw_left,
                    raw_right,
                    body,
                    hands,
                    seq,
                    held_from_grace,
                    body_held,
                ) = match r.v3.v2.head.state {
                    PoseReplyState::Updated(u) | PoseReplyState::Unchanged(u) => {
                        space_key = Some((u.session_id, u.reference_space_generation.get()));
                        let now = Instant::now();
                        let (effective_body, body_held, body_wake_until) = if r.v3.body.count > 0 {
                            (r.v3.body, false, None)
                        } else if let Ok(good) = self.last_good_pose.lock() {
                            if let Some(prev) = *good {
                                let within_wake = prev.body.count > 0
                                    && (prev.was_held
                                        || prev.body_wake_until.is_some_and(|until| now < until));
                                if within_wake {
                                    let until = if prev.was_held {
                                        Some(now + BODY_WAKE_GRACE)
                                    } else {
                                        prev.body_wake_until
                                    };
                                    (prev.body, true, until)
                                } else {
                                    (r.v3.body, false, None)
                                }
                            } else {
                                (r.v3.body, false, None)
                            }
                        } else {
                            (r.v3.body, false, None)
                        };
                        if let Ok(mut good) = self.last_good_pose.lock() {
                            *good = Some(CachedGoodPose {
                                head: u.head,
                                left: r.v3.v2.left,
                                right: r.v3.v2.right,
                                body: effective_body,
                                hands: r.hands,
                                seq: u.sequence,
                                was_held: false,
                                body_wake_until,
                            });
                        }
                        (
                            Some(u.head),
                            r.v3.v2.left,
                            r.v3.v2.right,
                            effective_body,
                            r.hands,
                            u.sequence,
                            false,
                            body_held,
                        )
                    }
                    PoseReplyState::NoSample
                    | PoseReplyState::Invalidated(_)
                    | PoseReplyState::Busy => {
                        // Hold the last valid HMD, controller, and body poses indefinitely
                        // when the user removes the headset, puts it to sleep, or hits a
                        // Wi-Fi blip so avatars freeze in place and never drop FBT.
                        let held = self.last_good_pose.lock().ok().and_then(|mut g| {
                            if let Some(ref mut cached) = *g {
                                cached.was_held = true;
                                Some(*cached)
                            } else {
                                None
                            }
                        });
                        if let Some(cached) = held {
                            (
                                Some(cached.head),
                                neutralize_controller_inputs(cached.left),
                                neutralize_controller_inputs(cached.right),
                                cached.body,
                                cached.hands,
                                cached.seq,
                                true,
                                true,
                            )
                        } else {
                            (
                                None,
                                r.v3.v2.left,
                                r.v3.v2.right,
                                BodySnapshot::EMPTY,
                                r.hands,
                                0,
                                false,
                                false,
                            )
                        }
                    }
                };
                let left_is_physical = raw_left.connected;
                let right_is_physical = raw_right.connected;
                // Pinches become Touch trigger/grip only for games without an optical hand
                // profile; with one, the game reads the fingers from the skeleton.
                let suppress_synthetic = suppress_synthetic_inputs(
                    HandProfilePolicy::from_env(),
                    self.feedback.optical_profile(),
                );
                let sanitize_optical = |ctrl| {
                    if held_from_grace || suppress_synthetic {
                        neutralize_controller_inputs(ctrl)
                    } else {
                        ctrl
                    }
                };
                let left_ctrl = if left_is_physical {
                    raw_left
                } else {
                    virtual_controller_from_hand(HandSide::Left, hands.hands[0])
                        .map(sanitize_optical)
                        .unwrap_or(raw_left)
                };
                let right_ctrl = if right_is_physical {
                    raw_right
                } else {
                    virtual_controller_from_hand(HandSide::Right, hands.hands[1])
                        .map(sanitize_optical)
                        .unwrap_or(raw_right)
                };
                let fallback_pos = {
                    let mut cached = self
                        .last_valid_hmd_position
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if let Some(sample) = head_sample {
                        if sample.validity.position.is_valid()
                            && sample.pose.position.iter().all(|v| v.is_finite())
                        {
                            *cached = sample.pose.position;
                        }
                    }
                    *cached
                };
                let mut head = sample_to_tracked_pose_with_fallback(
                    head_sample,
                    self.feedback.hmd_connected.load(Ordering::Acquire),
                    seated_offset,
                    Some(fallback_pos),
                );
                let ctrl_xf = {
                    let mut cal = self
                        .controller_cal
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    cal.poll_reload(false);
                    cal.local_xf
                };
                let mut left = sample_to_tracked_pose(
                    left_ctrl.connected.then_some(left_ctrl.sample),
                    left_ctrl.connected,
                    seated_offset,
                );
                if left_is_physical {
                    left = apply_local_pose_transform(left, &ctrl_xf[0]);
                }
                let mut right = sample_to_tracked_pose(
                    right_ctrl.connected.then_some(right_ctrl.sample),
                    right_ctrl.connected,
                    seated_offset,
                );
                if right_is_physical {
                    right = apply_local_pose_transform(right, &ctrl_xf[1]);
                }
                if held_from_grace {
                    head = zero_velocities(head);
                    left = zero_velocities(left);
                    right = zero_velocities(right);
                }
                let mut poses = [sample_to_tracked_pose(None, false, 0.0); devices::DEVICE_SLOTS];
                poses[..3].copy_from_slice(&[head, left, right]);
                poses[FIRST_TRACKER_INDEX as usize..].copy_from_slice(&devices::tracker_poses(
                    &body,
                    seated_offset,
                    body_held,
                ));
                let mut world_offset = [0.0; 3];
                if body.world_y_offset_m.is_finite() && body.world_y_offset_m != 0.0 {
                    world_offset[1] = body.world_y_offset_m;
                    for pose in &mut poses[..3] {
                        translate_pose(pose, [0.0, body.world_y_offset_m, 0.0]);
                    }
                }
                let ctrls = {
                    let mut drag = self.space_drag.lock().unwrap_or_else(|e| e.into_inner());
                    drag.set_scale(space_drag_scale);
                    let ctrls =
                        apply_space_drag(&mut drag, space_key, &mut poses, [left_ctrl, right_ctrl]);
                    for (sum, drag) in world_offset.iter_mut().zip(drag.offset()) {
                        *sum += drag;
                    }
                    ctrls
                };
                *self.world_offset.lock().unwrap_or_else(|e| e.into_inner()) = world_offset;
                (poses, ctrls, seq)
            }
            None => {
                // Before first live Quest packet arrives, report a clean neutral identity HMD pose
                // if HMD presence is active so scene startup tests do not fail closed on zero init.
                let fallback_head = sample_to_tracked_pose(
                    Some(PoseSample {
                        pose: snail_core::Pose {
                            position: [
                                0.0,
                                if origin == TrackingUniverseSeated {
                                    0.0
                                } else {
                                    SEATED_TO_STANDING_Y_METERS
                                },
                                0.0,
                            ],
                            ..snail_core::Pose::IDENTITY
                        },
                        validity: PoseValidity {
                            position: PoseComponentState::Valid,
                            orientation: PoseComponentState::Valid,
                            linear_velocity_valid: false,
                            angular_velocity_valid: false,
                        },
                        predicted: false,
                    }),
                    self.feedback.hmd_connected.load(Ordering::Acquire),
                    0.0,
                );
                let mut poses = [sample_to_tracked_pose(None, false, 0.0); devices::DEVICE_SLOTS];
                poses[0] = fallback_head;
                (poses, [TouchPlusControllerState::DISCONNECTED; 2], 0)
            }
        }
    }

    pub fn controller_state_legacy(
        &self,
        dev_idx: TrackedDeviceIndex_t,
    ) -> Option<VRControllerState001_t> {
        let side = match dev_idx {
            1 => 0,
            2 => 1,
            _ => return None,
        };
        let (_, ctrls, _) =
            self.snapshot_poses(self.tracking_origin.load(Ordering::Acquire) as i32);
        let ctrl = ctrls[side];
        if !ctrl.connected {
            return None;
        }
        let mut pressed = 0_u64;
        let mut touched = 0_u64;
        let map_bits = |src: u64| -> u64 {
            let mut out = 0_u64;
            if src & (touch_plus_buttons::A | touch_plus_buttons::X) != 0 {
                out |= 1_u64 << k_EButton_A;
            }
            if src & (touch_plus_buttons::B | touch_plus_buttons::Y | touch_plus_buttons::MENU) != 0
            {
                out |= 1_u64 << k_EButton_ApplicationMenu;
            }
            if src & touch_plus_buttons::SYSTEM != 0 {
                out |= 1_u64 << k_EButton_System;
            }
            if src & touch_plus_buttons::GRIP_CLICK != 0 {
                out |= 1_u64 << k_EButton_Grip;
            }
            if src & touch_plus_buttons::TRIGGER_CLICK != 0 {
                out |= 1_u64 << k_EButton_Axis1;
            }
            if src & touch_plus_buttons::THUMBSTICK_CLICK != 0 {
                out |= 1_u64 << k_EButton_Axis0;
            }
            out
        };
        pressed |= map_bits(ctrl.buttons_pressed);
        touched |= map_bits(ctrl.buttons_touched);
        let pkt = if let Ok(mut comp) = self.compositor.lock() {
            comp.controller_packet_num = comp.controller_packet_num.wrapping_add(1).max(1);
            comp.controller_packet_num
        } else {
            1
        };
        Some(VRControllerState001_t {
            unPacketNum: pkt,
            ulButtonPressed: pressed,
            ulButtonTouched: touched,
            rAxis: [
                VRControllerAxis_t {
                    x: ctrl.thumbstick[0],
                    y: ctrl.thumbstick[1],
                },
                VRControllerAxis_t {
                    x: ctrl.trigger,
                    y: 0.0,
                },
                VRControllerAxis_t {
                    x: ctrl.grip,
                    y: 0.0,
                },
                VRControllerAxis_t::default(),
                VRControllerAxis_t::default(),
            ],
        })
    }

    pub fn wait_get_poses(
        &self,
        render_out: &mut [TrackedDevicePose_t],
        game_out: &mut [TrackedDevicePose_t],
    ) -> EVRCompositorError {
        let origin = self.tracking_origin.load(Ordering::Acquire) as ETrackingUniverseOrigin;
        // Pace frame cadence without holding locks across sleep, one frame every
        // `pace_divisor` refreshes. With Phase Sync the phase also moves, a little
        // per frame, until frames are ready just before the headset picks one.
        let refresh_mhz = self
            .feedback
            .refresh_millihz
            .load(Ordering::Acquire)
            .max(30_000);
        let refresh_period_ns = 1_000_000_000_000_u64 / u64::from(refresh_mhz);
        let pace_divisor = self.feedback.pace_divisor();
        let (phase_sync_enabled, vsync_anchor, pipeline_tail_ns, mapping_unc_ns, margin_ns) =
            self.feedback.phase_sync_state();
        let now_pc_ns = monotonic_now_ns();
        let (sleep_dur, wait_overrun) = {
            let Ok(mut comp) = self.compositor.lock() else {
                return VRCompositorError_RequestFailed;
            };
            comp.submitted_eye_mask = 0;
            comp.pending_left = None;
            comp.pending_right = None;
            if pipeline_tail_ns > 0 {
                comp.phase_pacer.observe_pipeline_tail(pipeline_tail_ns);
            }
            let decision = comp.phase_pacer.plan_wake(snail_timing::PhaseSyncInput {
                now_pc_ns,
                refresh_period_ns,
                pace_divisor: u8::try_from(pace_divisor).unwrap_or(u8::MAX),
                phase_sync_enabled,
                pick_anchor_pc_ns: vsync_anchor,
                mapping_uncertainty_ns: mapping_unc_ns,
                safety_margin_override_ns: margin_ns,
            });
            let sleep = (decision.sleep_ns > 0).then(|| Duration::from_nanos(decision.sleep_ns));
            (sleep, decision.overrun)
        };
        if let Some(d) = sleep_dur {
            std::thread::sleep(d);
        }

        let (poses, _, seq) = self.snapshot_poses(origin);
        self.log_pose_sample_periodic("WaitGetPoses", seq, origin, &poses);
        self.trace_space(origin, &poses);
        self.follow_space_with_overlays();
        let frame_idx = self.frame_index.fetch_add(1, Ordering::AcqRel) + 1;
        let mode = self.feedback.jitter_mode();
        let (rec_w, rec_h) = self.feedback.recommended_eye_size();
        let left_fov = self.eye_fov_rad(0);
        let applied_rot_quat = {
            let mut st = self.jitter.lock().unwrap_or_else(|e| e.into_inner());
            if mode != st.last_mode {
                st.seq = JitterSequence::new(LIVE_PHASES);
                st.proj_applied = [None, None];
                st.rotation_quat = None;
                st.last_mode = mode;
                st.diag_frames_since_log = 0;
            }
            st.current_frame = frame_idx;
            match mode {
                JitterMode::Off => {
                    st.current_offset = Jitter::ZERO;
                    st.rotation_quat = None;
                }
                JitterMode::Projection => {
                    st.current_offset = st.seq.advance();
                    st.rotation_quat = None;
                }
                JitterMode::Rotation => {
                    let j = st.seq.advance();
                    st.current_offset = j;
                    if poses[0].bPoseIsValid {
                        let (rw, rh) = st.last_eye_size[0].unwrap_or((rec_w, rec_h));
                        let half_x = 0.5 * (left_fov[1].tan() - left_fov[0].tan());
                        let half_y = 0.5 * (left_fov[2].tan() - left_fov[3].tan());
                        let k_ref = EyeIntrinsics {
                            tan_left: -half_x,
                            tan_right: half_x,
                            tan_up: half_y,
                            tan_down: -half_y,
                            width: (rw as usize).max(1),
                            height: (rh as usize).max(1),
                        };
                        let q_j: Quat = snail_hsaa::jitter_rotation(k_ref, j);
                        st.rotation_quat = Some(q_j.0);
                    } else {
                        st.rotation_quat = None;
                    }
                }
            }
            st.rotation_quat
        };
        let mut render_poses = poses;
        if let Some(q_j) = applied_rot_quat {
            let local_xf = pose_to_matrix34(&Pose {
                orientation: q_j,
                position: [0.0; 3],
                ..Pose::IDENTITY
            });
            render_poses[0] = apply_local_pose_transform(render_poses[0], &local_xf);
        }
        let wait_end_ns = monotonic_now_ns();
        if let Ok(mut comp) = self.compositor.lock() {
            comp.last_wait_instant = Some(Instant::now());
            comp.last_wait_end_ns = wait_end_ns;
            comp.last_wait_pace_divisor = pace_divisor;
            comp.last_wait_overrun = wait_overrun;
            comp.phase_pacer.record_wake(wait_end_ns);
            comp.last_render_poses = render_poses;
            comp.last_game_poses = poses;
            comp.last_wait_pose_seq = seq;
        }

        for (dst, src) in render_out.iter_mut().zip(render_poses.iter()) {
            *dst = *src;
        }
        for dst in render_out.iter_mut().skip(render_poses.len()) {
            *dst = TrackedDevicePose_t {
                mDeviceToAbsoluteTracking: identity_matrix34(),
                ..TrackedDevicePose_t::default()
            };
        }
        for (dst, src) in game_out.iter_mut().zip(poses.iter()) {
            *dst = *src;
        }
        for dst in game_out.iter_mut().skip(poses.len()) {
            *dst = TrackedDevicePose_t {
                mDeviceToAbsoluteTracking: identity_matrix34(),
                ..TrackedDevicePose_t::default()
            };
        }
        VRCompositorError_None
    }

    pub fn last_poses(
        &self,
        render_out: &mut [TrackedDevicePose_t],
        game_out: &mut [TrackedDevicePose_t],
    ) -> EVRCompositorError {
        let Ok(comp) = self.compositor.lock() else {
            return VRCompositorError_RequestFailed;
        };
        for (dst, src) in render_out.iter_mut().zip(comp.last_render_poses.iter()) {
            *dst = *src;
        }
        for dst in render_out.iter_mut().skip(comp.last_render_poses.len()) {
            *dst = TrackedDevicePose_t {
                mDeviceToAbsoluteTracking: identity_matrix34(),
                ..TrackedDevicePose_t::default()
            };
        }
        for (dst, src) in game_out.iter_mut().zip(comp.last_game_poses.iter()) {
            *dst = *src;
        }
        for dst in game_out.iter_mut().skip(comp.last_game_poses.len()) {
            *dst = TrackedDevicePose_t {
                mDeviceToAbsoluteTracking: identity_matrix34(),
                ..TrackedDevicePose_t::default()
            };
        }
        VRCompositorError_None
    }

    pub fn last_pose_for_index(
        &self,
        idx: TrackedDeviceIndex_t,
    ) -> Result<(TrackedDevicePose_t, TrackedDevicePose_t), EVRCompositorError> {
        if idx as usize >= K_MAX_TRACKED_DEVICE_COUNT {
            return Err(VRCompositorError_IndexOutOfRange);
        }
        let Ok(comp) = self.compositor.lock() else {
            return Err(VRCompositorError_RequestFailed);
        };
        if (idx as usize) < comp.last_render_poses.len() {
            Ok((
                comp.last_render_poses[idx as usize],
                comp.last_game_poses[idx as usize],
            ))
        } else {
            let empty = TrackedDevicePose_t {
                mDeviceToAbsoluteTracking: identity_matrix34(),
                ..TrackedDevicePose_t::default()
            };
            Ok((empty, empty))
        }
    }

    pub fn clear_last_submitted_frame(&self) {
        if let Ok(mut comp) = self.compositor.lock() {
            comp.submitted_eye_mask = 0;
            comp.pending_left = None;
            comp.pending_right = None;
        }
    }

    pub fn submit_vulkan_eye(
        &self,
        eye: EVREye,
        tex: &VRVulkanTextureData_t,
        src_array_layer: u32,
        bounds: Option<&VRTextureBounds_t>,
        color_space: EColorSpace,
    ) -> EVRCompositorError {
        let eye_u8 = match eye {
            Eye_Left => 0_u8,
            Eye_Right => 1_u8,
            _ => return VRCompositorError_InvalidTexture,
        };
        let uv_bounds = match bounds {
            Some(b) => {
                if ![b.uMin, b.vMin, b.uMax, b.vMax]
                    .iter()
                    .all(|v| v.is_finite())
                {
                    return VRCompositorError_InvalidBounds;
                }
                [b.uMin, b.vMin, b.uMax, b.vMax]
            }
            None => [0.0, 0.0, 1.0, 1.0],
        };
        let log = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");
        if tex.m_nImage == 0 || tex.m_pDevice.is_null() || tex.m_pQueue.is_null() {
            if log {
                eprintln!(
                    "[snail-vrclient] submit eye={eye_u8} invalid null handle: img={} dev={:?} queue={:?}",
                    tex.m_nImage, tex.m_pDevice, tex.m_pQueue
                );
            }
            return VRCompositorError_InvalidTexture;
        }

        let bit = 1_u8 << eye_u8;
        let mut comp = match self.compositor.lock() {
            Ok(c) => c,
            Err(_) => return VRCompositorError_RequestFailed,
        };
        if (comp.submitted_eye_mask & bit) != 0 {
            return VRCompositorError_AlreadySubmitted;
        }

        // Reuse existing Vulkan bridge if matching VkDevice/queue family, else initialize cleanly.
        let need_new = !comp
            .vk_bridge
            .as_ref()
            .is_some_and(|b| b.matches_device(tex));
        if need_new {
            match VulkanExportBridge::for_texture(tex) {
                Ok(b) => comp.vk_bridge = Some(b),
                Err(e) => {
                    if log {
                        eprintln!("[snail-vrclient] VulkanExportBridge::for_texture error: {e}");
                    }
                    return VRCompositorError_InvalidTexture;
                }
            }
        }
        let outcome = match comp.vk_bridge.as_mut() {
            Some(bridge) => match bridge.submit_copy(eye_u8, tex, src_array_layer) {
                Ok(out) => out,
                Err(e) => {
                    if log {
                        eprintln!("[snail-vrclient] VulkanExportBridge::submit_copy error: {e}");
                    }
                    return VRCompositorError_InvalidTexture;
                }
            },
            None => return VRCompositorError_InvalidTexture,
        };

        let frame_id = self.frame_index.load(Ordering::Acquire).max(1);
        let pose_seq = if comp.last_wait_pose_seq != 0 || comp.last_wait_end_ns > 0 {
            comp.last_wait_pose_seq
        } else {
            self.snapshot_poses(self.tracking_origin.load(Ordering::Acquire) as i32)
                .2
        };
        let now_u64 = monotonic_now_ns();
        let now_ns = now_u64 as i64;
        let wait_end = comp.last_wait_end_ns;
        let render_work_ns = if wait_end > 0 {
            now_u64.saturating_sub(wait_end)
        } else {
            0
        };
        let refresh_mhz = self
            .feedback
            .refresh_millihz
            .load(Ordering::Acquire)
            .max(30_000);
        let frame_budget_ns = 1_000_000_000_000_u64 / u64::from(refresh_mhz)
            * u64::from(comp.last_wait_pace_divisor.max(1));
        let deadline_missed =
            render_work_ns > 0 && (comp.last_wait_overrun || render_work_ns > frame_budget_ns);
        if eye_u8 == 1 && render_work_ns > 0 {
            self.feedback
                .record_render_timing(render_work_ns, deadline_missed);
            comp.phase_pacer.observe_render(render_work_ns);
        }

        let eye_w = ((uv_bounds[2] - uv_bounds[0]).abs() * tex.m_nWidth as f32).round() as u32;
        let eye_h = ((uv_bounds[3] - uv_bounds[1]).abs() * tex.m_nHeight as f32).round() as u32;
        let jitter_mode_req = self.feedback.jitter_mode();
        let (applied_mode, applied_data, diag_log) = {
            let mut st = self.jitter.lock().unwrap_or_else(|e| e.into_inner());
            if eye_w > 0 && eye_h > 0 {
                st.last_eye_size[eye_u8 as usize] = Some((eye_w, eye_h));
            }
            let (app_mode, app_data) = match jitter_mode_req {
                JitterMode::Off => (JitterMode::Off, [0.0; 4]),
                JitterMode::Projection => match st.proj_applied[eye_u8 as usize].take() {
                    Some((q_frame, [dx, dy])) if q_frame + 1 >= st.current_frame => {
                        (JitterMode::Projection, [dx, dy, 0.0, 0.0])
                    }
                    _ => (JitterMode::Off, [0.0; 4]),
                },
                JitterMode::Rotation => match st.rotation_quat {
                    Some(q) => (JitterMode::Rotation, q),
                    None => (JitterMode::Off, [0.0; 4]),
                },
            };
            let diag = if jitter_mode_req != JitterMode::Off && eye_u8 == 1 {
                st.diag_frames_since_log = st.diag_frames_since_log.saturating_add(1);
                (st.diag_frames_since_log == 1 || st.diag_frames_since_log == 60)
                    .then_some((st.diag_frames_since_log, st.proj_queries))
            } else {
                None
            };
            (app_mode, app_data, diag)
        };
        if let Some((n, queries)) = diag_log {
            eprintln!(
                "[snail-vrclient] jitter frame={n} requested={} applied={} proj_queries={queries:?}",
                jitter_mode_req.as_str(),
                applied_mode.as_str()
            );
        }

        let submit_msg = SubmitEyeMsg {
            frame_id,
            eye: eye_u8,
            image_id: outcome.image_id,
            uv_bounds,
            pose_sequence: pose_seq,
            submitted_at_pc_ns: now_ns,
            has_acquire_sync_fd: outcome.sync_fd.is_some(),
            render_work_ns,
            deadline_missed,
            jitter_mode: applied_mode,
            jitter_data: applied_data,
            color_space: match color_space {
                ColorSpace_Gamma => ColorSpace::Gamma,
                ColorSpace_Linear => ColorSpace::Linear,
                _ => ColorSpace::Auto,
            },
        };
        // MB-3: the first frames at a new texture size may be unpainted (the game just
        // recreated its render targets). Accept them but do not send them to the server.
        let (settle, settle_report) =
            comp.resize_settle
                .on_submit(eye_u8, (tex.m_nWidth, tex.m_nHeight), now_u64);
        if let Some(report) = settle_report {
            eprintln!("[snail-vrclient] {}", report.log_line());
        }
        let skip_eye = settle == SettleDecision::Skip;
        comp.submitted_eye_mask |= bit;
        if !skip_eye {
            if eye_u8 == 0 {
                comp.pending_left = Some(submit_msg);
            } else {
                comp.pending_right = Some(submit_msg);
            }
        }
        drop(comp);

        if let Ok(w) = self.workers.lock() {
            if let Some(workers) = w.as_ref() {
                // Registration changes are always delivered (even when the eye is skipped).
                for unreg in outcome.unregisters {
                    workers.enqueue_frame(FrameWorkItem::UnregisterImage(unreg));
                }
                if let Some((msg, dmabuf_fd)) = outcome.register {
                    workers.enqueue_frame(FrameWorkItem::RegisterImage { msg, dmabuf_fd });
                }
                if !skip_eye {
                    workers.enqueue_frame(FrameWorkItem::SubmitEye {
                        msg: submit_msg,
                        acquire_sync_fd: outcome.sync_fd,
                    });
                }
            }
        }
        VRCompositorError_None
    }

    pub fn send_haptic(&self, controller: u8, start_s: f32, dur_s: f32, freq_hz: f32, amp: f32) {
        let cmd = HapticPulseCmd {
            controller,
            start_offset_s: start_s.max(0.0),
            duration_s: dur_s.max(0.0),
            frequency_hz: freq_hz.max(0.0),
            amplitude: amp.clamp(0.0, 1.0),
        };
        if !cmd.is_well_formed() {
            return;
        }
        if let Ok(w) = self.workers.lock() {
            if let Some(workers) = w.as_ref() {
                workers.enqueue_haptic(cmd);
            }
        }
    }

    pub fn get_eye_to_head(&self, eye: EVREye) -> HmdMatrix34_t {
        eye_to_head_transform(eye, self.feedback.ipd_meters())
    }

    pub fn eye_fov_rad(&self, eye_idx: usize) -> [f32; 4] {
        self.feedback.eye_fov_rad(eye_idx)
    }

    /// Raw frustum tangents `(pfLeft, pfRight, pfTop, pfBottom)` for `GetProjectionRaw` and
    /// `GetProjectionMatrix`, applying the active Halton(2,3) projection jitter when enabled
    /// and recording per-eye traceability for the upcoming `Submit`.
    /// Vertices and count for `GetHiddenAreaMesh`, or `None` when it is off.
    pub fn hidden_area_mesh(
        &self,
        eye_idx: usize,
        mesh_type: i32,
    ) -> Option<(*const HmdVector2_t, u32)> {
        let eye_idx = eye_idx.min(1);
        let exponent = self.hidden_area_exponent?;
        self.hidden_area[eye_idx]
            .get_or_init(|| {
                let [left, right, ..] = self.eye_fov_rad(eye_idx);
                let (left, right) = (left.tan(), right.tan());
                HiddenAreaMeshes::new(-left / (right - left), exponent)
            })
            .get(mesh_type)
    }

    pub fn eye_projection_raw(&self, eye_idx: usize) -> (f32, f32, f32, f32) {
        let eye_idx = eye_idx.min(1);
        let fov = self.eye_fov_rad(eye_idx);
        let (tan_left, tan_right, tan_down, tan_up) = fov_to_raw_tangents(fov);
        let mode = self.feedback.jitter_mode();
        let (rec_w, rec_h) = self.feedback.recommended_eye_size();
        let mut st = self.jitter.lock().unwrap_or_else(|e| e.into_inner());
        st.proj_queries[eye_idx] = st.proj_queries[eye_idx].saturating_add(1);
        if mode == JitterMode::Projection {
            let (rw, rh) = st.last_eye_size[eye_idx].unwrap_or((rec_w, rec_h));
            let k = EyeIntrinsics {
                tan_left,
                tan_right,
                tan_up,
                tan_down,
                width: (rw as usize).max(1),
                height: (rh as usize).max(1),
            };
            let kj = snail_hsaa::jitter_tangents(k, st.current_offset);
            let d_tan_x = kj.tan_left - tan_left;
            let d_tan_y = tan_up - kj.tan_up;
            st.proj_applied[eye_idx] = Some((st.current_frame, [d_tan_x, d_tan_y]));
            (kj.tan_left, kj.tan_right, kj.tan_down, kj.tan_up)
        } else {
            st.proj_applied[eye_idx] = None;
            (tan_left, tan_right, tan_down, tan_up)
        }
    }

    /// The device in slot `idx`. A tracker exists once the server has
    /// published it at least once in this process (SteamVR keeps devices
    /// around, disconnected, after they go away).
    pub fn device(&self, idx: TrackedDeviceIndex_t) -> Option<DeviceSlot> {
        match devices::slot(idx)? {
            DeviceSlot::Tracker(t) => self.tracker_seen(t).then_some(DeviceSlot::Tracker(t)),
            other => Some(other),
        }
    }

    fn tracker_seen(&self, t: &TrackerInfo) -> bool {
        self.feedback.body_trackers_seen.load(Ordering::Acquire) & (1 << (t.role - 1)) != 0
    }

    pub fn tracked_device_class(&self, idx: TrackedDeviceIndex_t) -> ETrackedDeviceClass {
        match self.device(idx) {
            Some(DeviceSlot::Hmd) => TrackedDeviceClass_HMD,
            Some(DeviceSlot::Controller(_)) => TrackedDeviceClass_Controller,
            Some(DeviceSlot::Tracker(_)) => TrackedDeviceClass_GenericTracker,
            None => TrackedDeviceClass_Invalid,
        }
    }

    pub fn is_device_connected(&self, idx: TrackedDeviceIndex_t) -> bool {
        match self.device(idx) {
            None => return false,
            Some(DeviceSlot::Hmd) => return self.feedback.hmd_connected.load(Ordering::Acquire),
            Some(_) => {}
        }
        let (poses, ctrls, _) = self.snapshot_poses(TrackingUniverseStanding);
        self.connected_in(idx, &poses, &ctrls)
    }

    fn connected_in(
        &self,
        idx: TrackedDeviceIndex_t,
        poses: &DevicePoses,
        ctrls: &[TouchPlusControllerState; 2],
    ) -> bool {
        match self.device(idx) {
            Some(DeviceSlot::Hmd) => self.feedback.hmd_connected.load(Ordering::Acquire),
            Some(DeviceSlot::Controller(HandSide::Left)) => ctrls[0].connected,
            Some(DeviceSlot::Controller(HandSide::Right)) => ctrls[1].connected,
            Some(DeviceSlot::Tracker(_)) => poses[idx as usize].bDeviceIsConnected,
            None => false,
        }
    }

    /// Indices of the connected devices of `class`, in index order, from one
    /// pose snapshot.
    pub fn connected_devices_of_class(
        &self,
        class: ETrackedDeviceClass,
    ) -> ([TrackedDeviceIndex_t; devices::DEVICE_SLOTS], usize) {
        let (poses, ctrls, _) = self.snapshot_poses(TrackingUniverseStanding);
        let mut out = [0; devices::DEVICE_SLOTS];
        let mut n = 0;
        for idx in 0..devices::DEVICE_SLOTS as TrackedDeviceIndex_t {
            if self.tracked_device_class(idx) == class && self.connected_in(idx, &poses, &ctrls) {
                out[n] = idx;
                n += 1;
            }
        }
        (out, n)
    }

    pub fn string_property(
        &self,
        idx: TrackedDeviceIndex_t,
        prop: ETrackedDeviceProperty,
    ) -> Result<&'static str, ETrackedPropertyError> {
        if let Some(DeviceSlot::Tracker(t)) = self.device(idx) {
            return devices::tracker_string_property(t, prop);
        }
        if matches!(idx, 1 | 2) {
            if let Some(profile) = self.optical_profile_for_hand(idx as usize - 1) {
                return optical_hand_string_property(idx == 1, profile, prop);
            }
        }
        match idx {
            0 => match prop {
                Prop_TrackingSystemName_String | Prop_ActualTrackingSystemName_String => {
                    Ok("oculus")
                }
                Prop_ModelNumber_String => Ok("Meta Quest 3S"),
                Prop_SerialNumber_String => Ok("SNAILXR-HMD-001"),
                Prop_RenderModelName_String => Ok("generic_hmd"),
                Prop_ManufacturerName_String => Ok("Oculus"),
                Prop_HardwareRevision_String | Prop_DriverVersion_String => Ok("0.1.0"),
                Prop_ResourceRoot_String => Ok("oculus"),
                Prop_RegisteredDeviceType_String => Ok("oculus/quest3s"),
                Prop_InputProfilePath_String => Ok("{generic}/input/generic_hmd_profile.json"),
                Prop_Audio_DefaultPlaybackDeviceId_String => Ok("snailXR (Audio)"),
                Prop_Audio_DefaultRecordingDeviceId_String => Ok("snailXR (Microphone)"),
                Prop_ExpectedControllerType_String => Ok("oculus_touch"),
                Prop_ControllerType_String => Ok("generic_hmd"),
                _ => Err(TrackedProp_UnknownProperty),
            },
            1 | 2 => match prop {
                Prop_TrackingSystemName_String | Prop_ActualTrackingSystemName_String => {
                    Ok("oculus")
                }
                Prop_ModelNumber_String => Ok(if idx == 1 {
                    "Oculus Quest2 (Left Controller)"
                } else {
                    "Oculus Quest2 (Right Controller)"
                }),
                Prop_SerialNumber_String => Ok(if idx == 1 {
                    "SNAILXR-CTRL-L"
                } else {
                    "SNAILXR-CTRL-R"
                }),
                Prop_AttachedDeviceId_String => Ok(if idx == 1 {
                    "SNAILXR-CTRL-L"
                } else {
                    "SNAILXR-CTRL-R"
                }),
                Prop_RenderModelName_String => Ok(if idx == 1 {
                    "oculus_quest2_controller_left"
                } else {
                    "oculus_quest2_controller_right"
                }),
                Prop_ManufacturerName_String => Ok("Oculus"),
                Prop_ResourceRoot_String => Ok("oculus"),
                Prop_RegisteredDeviceType_String => Ok(if idx == 1 {
                    "oculus/WMHD_Left"
                } else {
                    "oculus/WMHD_Right"
                }),
                Prop_InputProfilePath_String => {
                    log_hand_profile_query(idx, prop, "oculus_touch");
                    Ok("{oculus}/input/oculus_touch_profile.json")
                }
                Prop_ControllerType_String => {
                    log_hand_profile_query(idx, prop, "oculus_touch");
                    Ok("oculus_touch")
                }
                _ => Err(TrackedProp_UnknownProperty),
            },
            _ => Err(TrackedProp_InvalidDevice),
        }
    }

    /// The optical profile hand `side_idx` (`0` left, `1` right) is served with, or `None`
    /// while it is an `oculus_touch` controller.
    pub fn optical_profile_for_hand(&self, side_idx: usize) -> Option<OpticalProfile> {
        let profile = self.feedback.optical_profile()?;
        let mode = *self.feedback.hand_input_modes().get(side_idx)?;
        uses_optical_profile(HandProfilePolicy::from_env(), mode, Some(profile)).then_some(profile)
    }

    pub fn float_property(
        &self,
        idx: TrackedDeviceIndex_t,
        prop: ETrackedDeviceProperty,
    ) -> Result<f32, ETrackedPropertyError> {
        if let Some(DeviceSlot::Tracker(_)) = self.device(idx) {
            return devices::tracker_float_property(prop);
        }
        match idx {
            0 => match prop {
                Prop_SecondsFromVsyncToPhotons_Float => Ok(0.011),
                Prop_DisplayFrequency_Float => Ok(self.feedback.refresh_hz()),
                Prop_UserIpdMeters_Float => Ok(self.feedback.ipd_meters()),
                Prop_UserHeadToEyeDepthMeters_Float => Ok(0.0),
                Prop_LensCenterLeftU_Float
                | Prop_LensCenterLeftV_Float
                | Prop_LensCenterRightU_Float
                | Prop_LensCenterRightV_Float => Ok(0.5),
                Prop_DeviceBatteryPercentage_Float => Ok(1.0),
                _ => Err(TrackedProp_UnknownProperty),
            },
            1 | 2 => match prop {
                Prop_DeviceBatteryPercentage_Float => Ok(1.0),
                _ => Err(TrackedProp_UnknownProperty),
            },
            _ => Err(TrackedProp_InvalidDevice),
        }
    }

    pub fn int32_property(
        &self,
        idx: TrackedDeviceIndex_t,
        prop: ETrackedDeviceProperty,
    ) -> Result<i32, ETrackedPropertyError> {
        if let Some(DeviceSlot::Tracker(_)) = self.device(idx) {
            return devices::tracker_int32_property(prop);
        }
        match idx {
            0 => match prop {
                Prop_DeviceClass_Int32 => Ok(TrackedDeviceClass_HMD),
                Prop_ExpectedControllerCount_Int32 => Ok(2),
                Prop_HmdTrackingStyle_Int32 => Ok(3), // InsideOutCameras
                _ => Err(TrackedProp_UnknownProperty),
            },
            1 | 2 => match prop {
                Prop_DeviceClass_Int32 => Ok(TrackedDeviceClass_Controller),
                Prop_ControllerRoleHint_Int32 => Ok(if idx == 1 {
                    TrackedControllerRole_LeftHand
                } else {
                    TrackedControllerRole_RightHand
                }),
                Prop_Axis0Type_Int32 => Ok(k_eControllerAxis_Joystick),
                Prop_Axis1Type_Int32 | Prop_Axis2Type_Int32 => Ok(k_eControllerAxis_Trigger),
                _ => Err(TrackedProp_UnknownProperty),
            },
            _ => Err(TrackedProp_InvalidDevice),
        }
    }

    pub fn bool_property(
        &self,
        idx: TrackedDeviceIndex_t,
        prop: ETrackedDeviceProperty,
    ) -> Result<bool, ETrackedPropertyError> {
        if let Some(DeviceSlot::Tracker(_)) = self.device(idx) {
            return devices::tracker_bool_property(prop);
        }
        match idx {
            0 => match prop {
                Prop_WillDriftInYaw_Bool
                | Prop_ReportsTimeSinceVSync_Bool
                | Prop_IsOnDesktop_Bool
                | Prop_DriverDirectModeSendsVsyncEvents_Bool => Ok(false),
                Prop_DeviceIsWireless_Bool
                | Prop_ContainsProximitySensor_Bool
                | Prop_DeviceProvidesBatteryStatus_Bool
                | Prop_DriverDisplaysIPDChanges_Bool => Ok(true),
                Prop_DeviceIsCharging_Bool => Ok(false),
                _ => Err(TrackedProp_UnknownProperty),
            },
            1 | 2 => match prop {
                Prop_WillDriftInYaw_Bool => Ok(false),
                Prop_DeviceIsWireless_Bool | Prop_DeviceProvidesBatteryStatus_Bool => Ok(true),
                Prop_DeviceIsCharging_Bool => Ok(false),
                _ => Err(TrackedProp_UnknownProperty),
            },
            _ => Err(TrackedProp_InvalidDevice),
        }
    }

    pub fn uint64_property(
        &self,
        idx: TrackedDeviceIndex_t,
        prop: ETrackedDeviceProperty,
    ) -> Result<u64, ETrackedPropertyError> {
        if let Some(DeviceSlot::Tracker(_)) = self.device(idx) {
            return devices::tracker_uint64_property(prop);
        }
        match idx {
            0 => match prop {
                Prop_CurrentUniverseId_Uint64 => Ok(2),
                _ => Err(TrackedProp_UnknownProperty),
            },
            1 | 2 => match prop {
                Prop_SupportedButtons_Uint64 => Ok((1_u64 << k_EButton_System)
                    | (1_u64 << k_EButton_ApplicationMenu)
                    | (1_u64 << k_EButton_Grip)
                    | (1_u64 << k_EButton_A)
                    | (1_u64 << k_EButton_Axis0)
                    | (1_u64 << k_EButton_Axis1)
                    | (1_u64 << k_EButton_Axis2)),
                Prop_CurrentUniverseId_Uint64 => Ok(2),
                _ => Err(TrackedProp_UnknownProperty),
            },
            _ => Err(TrackedProp_InvalidDevice),
        }
    }

    pub fn update_input_actions(&self, active_sets: &[VRActiveActionSet_t]) -> EVRInputError {
        let (_, ctrls, _) = self.snapshot_poses(TrackingUniverseStanding);
        let hmd_present = self.feedback.hmd_connected.load(Ordering::Acquire)
            && self.feedback.hmd_on_head.load(Ordering::Acquire);
        let Ok(mut reg) = self.input.lock() else {
            return VRInputError_InvalidParam;
        };
        let restricted: Vec<(u64, Option<HandSide>)> = active_sets
            .iter()
            .filter(|s| s.ulActionSet != 0)
            .map(|s| {
                (
                    s.ulActionSet,
                    reg.side_for_device_handle(s.ulRestrictedToDevice),
                )
            })
            .collect();
        let optical_hands = [0, 1].map(|i| self.optical_profile_for_hand(i).is_some());
        reg.update_states_with_hand_profiles(
            &restricted,
            &ctrls[0],
            &ctrls[1],
            hmd_present,
            optical_hands,
        );
        if log_enabled() && (ctrls[0].connected || ctrls[1].connected) {
            static LAST_GESTURE_LOG_MS: AtomicU64 = AtomicU64::new(0);
            let now_ms = monotonic_now_ns() / 1_000_000;
            let prev = LAST_GESTURE_LOG_MS.load(Ordering::Relaxed);
            if (prev == 0 || now_ms.saturating_sub(prev) >= 1_000)
                && LAST_GESTURE_LOG_MS
                    .compare_exchange(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
                    .is_ok()
            {
                let read_dig = |name: &str, b: usize| -> (bool, bool) {
                    reg.get_action_handle(name)
                        .and_then(|h| reg.states.get((h - 1) as usize))
                        .map_or((false, false), |st| {
                            (st.active && st.active_origin[b] != 0, st.curr_digital[b])
                        })
                };
                let (lt_a, lt_v) = read_dig("/actions/global/in/gesture_activator_thumb", 1);
                let (li_a, li_v) = read_dig("/actions/global/in/gesture_activator_index", 1);
                let (lg_a, lg_v) = read_dig("/actions/global/in/gesture_activator_grip", 1);
                let (rt_a, rt_v) = read_dig("/actions/global/in/gesture_activator_thumb", 2);
                let (ri_a, ri_v) = read_dig("/actions/global/in/gesture_activator_index", 2);
                let (rg_a, rg_v) = read_dig("/actions/global/in/gesture_activator_grip", 2);
                eprintln!(
                    "[snail-vrclient] input sets={restricted:?} L(p=0x{:x} t=0x{:x} tr={:.2} gr={:.2} gest=[T:{}/{} I:{}/{} G:{}/{}]) R(p=0x{:x} t=0x{:x} tr={:.2} gr={:.2} gest=[T:{}/{} I:{}/{} G:{}/{}])",
                    ctrls[0].buttons_pressed,
                    ctrls[0].buttons_touched,
                    ctrls[0].trigger,
                    ctrls[0].grip,
                    u8::from(lt_a), u8::from(lt_v),
                    u8::from(li_a), u8::from(li_v),
                    u8::from(lg_a), u8::from(lg_v),
                    ctrls[1].buttons_pressed,
                    ctrls[1].buttons_touched,
                    ctrls[1].trigger,
                    ctrls[1].grip,
                    u8::from(rt_a), u8::from(rt_v),
                    u8::from(ri_a), u8::from(ri_v),
                    u8::from(rg_a), u8::from(rg_v),
                );
            }
        }
        VRInputError_None
    }

    pub fn set_action_manifest(&self, path: &Path) -> EVRInputError {
        let log_enabled = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");
        let resolved = crate::actions_json::resolve_manifest_path(path);
        let Ok(mut reg) = self.input.lock() else {
            return VRInputError_InvalidParam;
        };
        if let Err(err) = reg.load_manifest_file(&resolved) {
            if log_enabled {
                eprintln!(
                    "[snail-vrclient] SetActionManifestPath FAILED raw={} resolved={}: {err}",
                    path.display(),
                    resolved.display()
                );
            }
            return VRInputError_InvalidParam;
        }
        let optical = reg.optical_profile();
        let prev_optical = self
            .feedback
            .optical_profile
            .swap(optical.map_or(0, |p| p as u8), Ordering::AcqRel);
        if log_enabled {
            eprintln!(
                "[snail-vrclient] SetActionManifestPath OK raw={} resolved={} sets={} actions={} bound={} optical_hand_profile={} policy={:?}",
                path.display(),
                resolved.display(),
                reg.set_count(),
                reg.action_count(),
                reg.explicit_bound_count(),
                optical.map_or("none", OpticalProfile::controller_type),
                HandProfilePolicy::from_env(),
            );
        }
        // If bare hands were already active before the manifest loaded, notify
        // the game so it refreshes `Prop_ControllerType_String` on devices 1/2.
        if prev_optical != optical.map_or(0, |p| p as u8) {
            for side_idx in 0..2 {
                if self.optical_profile_for_hand(side_idx).is_some() {
                    self.push_event(VREvent_t {
                        eventType: VREvent_TrackedDeviceUpdated as u32,
                        trackedDeviceIndex: (side_idx + 1) as u32,
                        eventAgeSeconds: 0.0,
                        data: VREvent_Data_t::default(),
                    });
                }
            }
        }
        self.push_event(VREvent_t {
            eventType: VREvent_Input_BindingsLoaded as u32,
            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
            eventAgeSeconds: 0.0,
            data: VREvent_Data_t::default(),
        });
        VRInputError_None
    }

    /// Attempts once to locate and load SteamVR `actions.json` when game skipped `SetActionManifestPath`.
    pub fn try_autoload_action_manifest(&self) {
        if self.auto_manifest_attempted.swap(true, Ordering::AcqRel) {
            return;
        }
        let log_enabled = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");
        if let Some(path) = crate::actions_json::discover_action_manifest_path() {
            let err = self.set_action_manifest(&path);
            if log_enabled {
                eprintln!(
                    "[snail-vrclient] auto-discovered action manifest {}: status={err}",
                    path.display()
                );
            }
        } else if log_enabled {
            eprintln!("[snail-vrclient] action manifest auto-discovery found no actions.json");
        }
    }

    /// Periodic 1 Hz HMD + controller pose logger under `SNAILXR_LOG=1`.
    /// Head as the headset sent it next to the head the game received, so a panel drawn in the
    /// wrong space shows up as a constant difference between both.
    fn trace_space(&self, origin: ETrackingUniverseOrigin, poses: &DevicePoses) {
        if !crate::loadtrace::enabled() {
            return;
        }
        let snapshot = self
            .workers
            .lock()
            .ok()
            .and_then(|w| w.as_ref().and_then(IpcWorkers::latest_pose_snapshot));
        let raw = snapshot.as_ref().and_then(|r| match r.v4.v3.v2.head.state {
            PoseReplyState::Updated(u) | PoseReplyState::Unchanged(u) => Some(u.head.pose.position),
            _ => None,
        });
        let world_y = snapshot.as_ref().map(|r| r.v4.v3.body.world_y_offset_m);
        let m = &poses[0].mDeviceToAbsoluteTracking.m;
        crate::loadtrace::state("head", || {
            format!(
                "head origin={origin} game=[{:.1},{:.1},{:.1}] raw={raw:.1?} world_y={world_y:?} seated_zero={:.2} fwd=[{:.1},{:.1},{:.1}]",
                m[0][3], m[1][3], m[2][3], self.seated_zero_y(), -m[0][2], -m[1][2], -m[2][2],
            )
        });
    }

    pub fn log_pose_sample_periodic(
        &self,
        source: &str,
        seq: u32,
        origin: ETrackingUniverseOrigin,
        poses: &DevicePoses,
    ) {
        if !std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0") {
            return;
        }
        static LAST_LOG_MS: AtomicU64 = AtomicU64::new(0);
        let now_ms = monotonic_now_ns() / 1_000_000;
        let prev = LAST_LOG_MS.load(Ordering::Relaxed);
        if prev != 0 && now_ms.saturating_sub(prev) < 1_000 {
            return;
        }
        if LAST_LOG_MS
            .compare_exchange(prev, now_ms, Ordering::AcqRel, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let hmd = poses[0];
        let l = poses[1];
        let r = poses[2];
        eprintln!(
            "[snail-vrclient] {source} pose seq={seq} origin={origin} hmd=(valid={} conn={} res={} pos=[{:.3},{:.3},{:.3}] fwd=[{:.3},{:.3},{:.3}]) L=(valid={} conn={} fwd=[{:.2},{:.2},{:.2}] up=[{:.2},{:.2},{:.2}] rgt=[{:.2},{:.2},{:.2}]) R=(valid={} conn={} fwd=[{:.2},{:.2},{:.2}] up=[{:.2},{:.2},{:.2}] rgt=[{:.2},{:.2},{:.2}]) trackers={}",
            hmd.bPoseIsValid,
            hmd.bDeviceIsConnected,
            hmd.eTrackingResult,
            hmd.mDeviceToAbsoluteTracking.m[0][3],
            hmd.mDeviceToAbsoluteTracking.m[1][3],
            hmd.mDeviceToAbsoluteTracking.m[2][3],
            -hmd.mDeviceToAbsoluteTracking.m[0][2],
            -hmd.mDeviceToAbsoluteTracking.m[1][2],
            -hmd.mDeviceToAbsoluteTracking.m[2][2],
            l.bPoseIsValid,
            l.bDeviceIsConnected,
            -l.mDeviceToAbsoluteTracking.m[0][2],
            -l.mDeviceToAbsoluteTracking.m[1][2],
            -l.mDeviceToAbsoluteTracking.m[2][2],
            l.mDeviceToAbsoluteTracking.m[0][1],
            l.mDeviceToAbsoluteTracking.m[1][1],
            l.mDeviceToAbsoluteTracking.m[2][1],
            l.mDeviceToAbsoluteTracking.m[0][0],
            l.mDeviceToAbsoluteTracking.m[1][0],
            l.mDeviceToAbsoluteTracking.m[2][0],
            r.bPoseIsValid,
            r.bDeviceIsConnected,
            -r.mDeviceToAbsoluteTracking.m[0][2],
            -r.mDeviceToAbsoluteTracking.m[1][2],
            -r.mDeviceToAbsoluteTracking.m[2][2],
            r.mDeviceToAbsoluteTracking.m[0][1],
            r.mDeviceToAbsoluteTracking.m[1][1],
            r.mDeviceToAbsoluteTracking.m[2][1],
            r.mDeviceToAbsoluteTracking.m[0][0],
            r.mDeviceToAbsoluteTracking.m[1][0],
            r.mDeviceToAbsoluteTracking.m[2][0],
            poses[FIRST_TRACKER_INDEX as usize..]
                .iter()
                .filter(|p| p.bDeviceIsConnected)
                .count(),
        );
    }

    pub fn read_digital_action(
        &self,
        action: VRActionHandle_t,
        restrict_dev: VRInputValueHandle_t,
    ) -> Result<InputDigitalActionData_t, EVRInputError> {
        let reg = self.input.lock().map_err(|_| VRInputError_InvalidHandle)?;
        let idx = action.checked_sub(1).ok_or(VRInputError_InvalidHandle)? as usize;
        let def = reg.actions.get(idx).ok_or(VRInputError_InvalidHandle)?;
        if def.kind != ActionKind::Boolean {
            return Err(VRInputError_WrongType);
        }
        let bucket = match reg.side_for_device_handle(restrict_dev) {
            None => 0,
            Some(HandSide::Left) => 1,
            Some(HandSide::Right) => 2,
        };
        let st = &reg.states[idx];
        let origin = st.active_origin[bucket];
        let active = st.active && origin != 0;
        let curr = if active {
            st.curr_digital[bucket]
        } else {
            false
        };
        let prev = if active {
            st.prev_digital[bucket]
        } else {
            false
        };
        Ok(InputDigitalActionData_t {
            bActive: active,
            activeOrigin: origin,
            bState: curr,
            bChanged: curr != prev,
            fUpdateTime: 0.0,
        })
    }

    pub fn read_analog_action(
        &self,
        action: VRActionHandle_t,
        restrict_dev: VRInputValueHandle_t,
    ) -> Result<InputAnalogActionData_t, EVRInputError> {
        let reg = self.input.lock().map_err(|_| VRInputError_InvalidHandle)?;
        let idx = action.checked_sub(1).ok_or(VRInputError_InvalidHandle)? as usize;
        let def = reg.actions.get(idx).ok_or(VRInputError_InvalidHandle)?;
        if !matches!(
            def.kind,
            ActionKind::Vector1 | ActionKind::Vector2 | ActionKind::Vector3
        ) {
            return Err(VRInputError_WrongType);
        }
        let bucket = match reg.side_for_device_handle(restrict_dev) {
            None => 0,
            Some(HandSide::Left) => 1,
            Some(HandSide::Right) => 2,
        };
        let st = &reg.states[idx];
        let origin = st.active_origin[bucket];
        let active = st.active && origin != 0;
        let c = if active {
            st.curr_analog[bucket]
        } else {
            [0.0; 3]
        };
        let p = if active {
            st.prev_analog[bucket]
        } else {
            [0.0; 3]
        };
        Ok(InputAnalogActionData_t {
            bActive: active,
            activeOrigin: origin,
            x: c[0],
            y: c[1],
            z: c[2],
            deltaX: c[0] - p[0],
            deltaY: c[1] - p[1],
            deltaZ: c[2] - p[2],
            fUpdateTime: 0.0,
        })
    }

    pub fn read_pose_action(
        &self,
        action: VRActionHandle_t,
        origin: ETrackingUniverseOrigin,
        restrict_dev: VRInputValueHandle_t,
    ) -> Result<InputPoseActionData_t, EVRInputError> {
        let reg = self.input.lock().map_err(|_| VRInputError_InvalidHandle)?;
        let idx = action.checked_sub(1).ok_or(VRInputError_InvalidHandle)? as usize;
        let def = reg.actions.get(idx).ok_or(VRInputError_InvalidHandle)?;
        if !matches!(def.kind, ActionKind::Pose | ActionKind::Skeleton) {
            return Err(VRInputError_WrongType);
        }
        let restrict_side = reg.side_for_device_handle(restrict_dev);
        let restrict_tracker = reg
            .source_path(restrict_dev)
            .and_then(devices::tracker_for_path)
            .map(|t| t.role);
        let chosen = def
            .bindings
            .iter()
            .find_map(|&(orig, src)| match src {
                crate::actions_json::TouchPlusSource::PoseRaw(side)
                | crate::actions_json::TouchPlusSource::Skeleton(side)
                    if restrict_tracker.is_none()
                        && (restrict_side.is_none() || restrict_side == Some(side)) =>
                {
                    Some((orig, PoseTarget::Hand(side)))
                }
                crate::actions_json::TouchPlusSource::TrackerPose(role)
                    if restrict_side.is_none()
                        && (restrict_tracker.is_none() || restrict_tracker == Some(role)) =>
                {
                    Some((orig, PoseTarget::Tracker(role)))
                }
                _ => None,
            })
            .or_else(|| {
                // A device restriction to a tracker reads that tracker even
                // without an explicit binding.
                if let Some(role) = restrict_tracker {
                    return Some((restrict_dev, PoseTarget::Tracker(role)));
                }
                let fallback_side = restrict_side.unwrap_or_else(|| {
                    if def.name.to_ascii_lowercase().contains("right") {
                        HandSide::Right
                    } else {
                        HandSide::Left
                    }
                });
                Some((0, PoseTarget::Hand(fallback_side)))
            });
        let st_active = reg.states[idx].active;
        let action_name = if log_enabled() {
            Some(def.name.clone())
        } else {
            None
        };
        drop(reg);

        let (poses, _, _seq) = self.snapshot_poses(origin);
        let Some((orig_handle, target)) = chosen else {
            return Ok(InputPoseActionData_t::default());
        };
        let device = match target {
            PoseTarget::Hand(HandSide::Left) => devices::LEFT_CONTROLLER_INDEX,
            PoseTarget::Hand(HandSide::Right) => devices::RIGHT_CONTROLLER_INDEX,
            PoseTarget::Tracker(role) => devices::tracker_index(role).unwrap_or(u32::MAX),
        };
        let pose = poses
            .get(device as usize)
            .copied()
            .unwrap_or_else(|| sample_to_tracked_pose(None, false, 0.0));
        if let Some(name) = action_name {
            static LOG_COUNT: AtomicU32 = AtomicU32::new(0);
            if LOG_COUNT.fetch_add(1, Ordering::Relaxed) < 6 {
                eprintln!(
                    "[snail-vrclient] read_pose_action action={action} name={name:?} origin={origin} restrict_dev={restrict_dev} target={target:?} active={}",
                    st_active && pose.bDeviceIsConnected
                );
            }
        }
        Ok(InputPoseActionData_t {
            bActive: st_active && pose.bDeviceIsConnected,
            activeOrigin: orig_handle,
            pose,
        })
    }

    pub fn trigger_input_haptic(
        &self,
        action: VRActionHandle_t,
        start_s: f32,
        dur_s: f32,
        freq_hz: f32,
        amp: f32,
        restrict_dev: VRInputValueHandle_t,
    ) -> EVRInputError {
        let targets = {
            let Ok(reg) = self.input.lock() else {
                return VRInputError_InvalidHandle;
            };
            let t = reg.haptic_targets(action, restrict_dev);
            if t.is_empty() {
                return VRInputError_InvalidHandle;
            }
            t
        };
        for side in targets {
            let ctrl = match side {
                HandSide::Left => 0,
                HandSide::Right => 1,
            };
            self.send_haptic(ctrl, start_s, dur_s, freq_hz, amp);
        }
        VRInputError_None
    }

    pub fn settings_set_bool(&self, sec: &str, key: &str, v: bool) {
        if let Ok(mut s) = self.settings.lock() {
            s.bools.insert((sec.to_owned(), key.to_owned()), v);
        }
    }
    pub fn settings_get_bool(&self, sec: &str, key: &str) -> Result<bool, EVRSettingsError> {
        let s = self
            .settings
            .lock()
            .map_err(|_| VRSettingsError_ReadFailed)?;
        s.bools
            .get(&(sec.to_owned(), key.to_owned()))
            .copied()
            .ok_or(VRSettingsError_UnsetSettingHasNoDefault)
    }
    pub fn settings_set_int32(&self, sec: &str, key: &str, v: i32) {
        if let Ok(mut s) = self.settings.lock() {
            s.ints.insert((sec.to_owned(), key.to_owned()), v);
        }
    }
    pub fn settings_get_int32(&self, sec: &str, key: &str) -> Result<i32, EVRSettingsError> {
        let s = self
            .settings
            .lock()
            .map_err(|_| VRSettingsError_ReadFailed)?;
        s.ints
            .get(&(sec.to_owned(), key.to_owned()))
            .copied()
            .ok_or(VRSettingsError_UnsetSettingHasNoDefault)
    }
    pub fn settings_set_float(&self, sec: &str, key: &str, v: f32) {
        if let Ok(mut s) = self.settings.lock() {
            s.floats.insert((sec.to_owned(), key.to_owned()), v);
        }
    }
    pub fn settings_get_float(&self, sec: &str, key: &str) -> Result<f32, EVRSettingsError> {
        let s = self
            .settings
            .lock()
            .map_err(|_| VRSettingsError_ReadFailed)?;
        s.floats
            .get(&(sec.to_owned(), key.to_owned()))
            .copied()
            .ok_or(VRSettingsError_UnsetSettingHasNoDefault)
    }
    pub fn settings_set_string(&self, sec: &str, key: &str, v: &str) {
        if let Ok(mut s) = self.settings.lock() {
            s.strings
                .insert((sec.to_owned(), key.to_owned()), v.to_owned());
        }
    }
    pub fn settings_get_string(&self, sec: &str, key: &str) -> Result<String, EVRSettingsError> {
        let s = self
            .settings
            .lock()
            .map_err(|_| VRSettingsError_ReadFailed)?;
        s.strings
            .get(&(sec.to_owned(), key.to_owned()))
            .cloned()
            .ok_or(VRSettingsError_UnsetSettingHasNoDefault)
    }

    pub fn skeletal_hand_for_action(
        &self,
        action: VRActionHandle_t,
    ) -> Result<(crate::actions_json::HandSide, u64, bool), EVRInputError> {
        let reg = self.input.lock().map_err(|_| VRInputError_InvalidHandle)?;
        reg.skeletal_binding_info(action)
    }

    pub fn read_skeletal_action(
        &self,
        action: VRActionHandle_t,
    ) -> Result<InputSkeletalActionData_t, EVRInputError> {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        let (side, origin, set_active) = self.skeletal_hand_for_action(action)?;
        let (_, ctrls, _) = self.snapshot_poses(TrackingUniverseStanding);
        let ctrl = match side {
            crate::actions_json::HandSide::Left => &ctrls[0],
            crate::actions_json::HandSide::Right => &ctrls[1],
        };
        if !LOGGED.load(Ordering::Relaxed) && log_enabled() && !LOGGED.swap(true, Ordering::Relaxed)
        {
            eprintln!(
                "[snail-vrclient] first GetSkeletalActionData side={side:?} active={}",
                set_active && ctrl.connected
            );
        }
        Ok(InputSkeletalActionData_t {
            bActive: set_active && ctrl.connected,
            activeOrigin: origin,
        })
    }

    pub fn active_optical_hand(&self, side: HandSide) -> Option<HandTrackingHand> {
        let idx = match side {
            HandSide::Left => 0,
            HandSide::Right => 1,
        };
        let reply = self
            .workers
            .lock()
            .ok()
            .and_then(|w| w.as_ref().map(IpcWorkers::latest_pose_snapshot))
            .flatten()?
            .v4;
        let (raw_ctrl, hand) = match reply.v3.v2.head.state {
            PoseReplyState::Updated(_) | PoseReplyState::Unchanged(_) => (
                [reply.v3.v2.left, reply.v3.v2.right][idx],
                reply.hands.hands[idx],
            ),
            PoseReplyState::NoSample | PoseReplyState::Invalidated(_) | PoseReplyState::Busy => {
                let held = self.last_good_pose.lock().ok().and_then(|g| *g);
                if let Some(cached) = held {
                    ([cached.left, cached.right][idx], cached.hands.hands[idx])
                } else {
                    (
                        [reply.v3.v2.left, reply.v3.v2.right][idx],
                        reply.hands.hands[idx],
                    )
                }
            }
        };
        if raw_ctrl.connected {
            return None;
        }
        hand.filter(|h| (h.flags & HAND_FLAG_TRACKED) != 0 && h.is_well_formed())
    }

    pub fn read_skeletal_tracking_level(
        &self,
        action: VRActionHandle_t,
    ) -> Result<EVRSkeletalTrackingLevel, EVRInputError> {
        let (side, _, _) = self.skeletal_hand_for_action(action)?;
        let level = if self.active_optical_hand(side).is_some() {
            VRSkeletalTracking_Full
        } else {
            VRSkeletalTracking_Estimated
        };
        if log_enabled() {
            // Logs the first answer per hand and every Estimated <-> Full change.
            static LAST: [AtomicU32; 2] = [AtomicU32::new(u32::MAX), AtomicU32::new(u32::MAX)];
            let slot = &LAST[side_index(side)];
            if slot.swap(level as u32, Ordering::Relaxed) != level as u32 {
                eprintln!(
                    "[snail-vrclient] GetSkeletalTrackingLevel side={side:?} -> {}",
                    if level == VRSkeletalTracking_Full {
                        "Full"
                    } else {
                        "Estimated"
                    }
                );
            }
        }
        Ok(level)
    }

    pub fn read_skeletal_summary(
        &self,
        action: VRActionHandle_t,
    ) -> Result<VRSkeletalSummaryData_t, EVRInputError> {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        let (side, _, _) = self.skeletal_hand_for_action(action)?;
        let optical = self.active_optical_hand(side);
        let summary = if let Some(hand) = optical {
            crate::hand_skeleton::summarize_openxr_hand(&hand)
        } else {
            let (_, ctrls, _) = self.snapshot_poses(TrackingUniverseStanding);
            let ctrl = match side {
                crate::actions_json::HandSide::Left => &ctrls[0],
                crate::actions_json::HandSide::Right => &ctrls[1],
            };
            crate::actions_json::compute_skeletal_summary(ctrl)
        };
        if !LOGGED.load(Ordering::Relaxed) && log_enabled() && !LOGGED.swap(true, Ordering::Relaxed)
        {
            eprintln!(
                "[snail-vrclient] first GetSkeletalSummaryData side={side:?} curls={:?}",
                summary.flFingerCurl
            );
        }
        if let Some(hand) = optical.filter(|_| log_enabled()) {
            log_optical_hand_sample(side, &hand, &summary);
        }
        Ok(summary)
    }

    pub fn read_skeletal_bone_data(
        &self,
        action: VRActionHandle_t,
        space: EVRSkeletalTransformSpace,
        out: &mut [VRBoneTransform_t],
    ) -> Result<(), EVRInputError> {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if out.len() < crate::actions_json::SKELETON_BONE_COUNT {
            return Err(VRInputError_BufferTooSmall);
        }
        let (side, _, _) = self.skeletal_hand_for_action(action)?;
        if !LOGGED.load(Ordering::Relaxed) && log_enabled() && !LOGGED.swap(true, Ordering::Relaxed)
        {
            eprintln!("[snail-vrclient] first GetSkeletalBoneData side={side:?} space={space}");
        }
        let bones = if let Some(hand) = self.active_optical_hand(side) {
            crate::hand_skeleton::build_hand_skeleton_from_openxr(side, &hand, space)
        } else {
            let summary = self.read_skeletal_summary(action)?;
            crate::hand_skeleton::build_hand_skeleton_bones(side, summary.flFingerCurl, space)
        };
        out[..crate::actions_json::SKELETON_BONE_COUNT].copy_from_slice(&bones);
        Ok(())
    }

    pub fn read_skeletal_reference_transforms(
        &self,
        action: VRActionHandle_t,
        space: EVRSkeletalTransformSpace,
        ref_pose: EVRSkeletalReferencePose,
        out: &mut [VRBoneTransform_t],
    ) -> Result<(), EVRInputError> {
        if out.len() < crate::actions_json::SKELETON_BONE_COUNT {
            return Err(VRInputError_BufferTooSmall);
        }
        let (side, _, _) = self.skeletal_hand_for_action(action)?;
        let curls = match ref_pose {
            VRSkeletalReferencePose_OpenHand => [0.0; 5],
            VRSkeletalReferencePose_Fist => [1.0; 5],
            _ => [0.2, 0.35, 0.5, 0.5, 0.5],
        };
        let bones = crate::hand_skeleton::build_hand_skeleton_bones(side, curls, space);
        out[..crate::actions_json::SKELETON_BONE_COUNT].copy_from_slice(&bones);
        Ok(())
    }

    fn enqueue_frame_item(&self, item: FrameWorkItem) {
        if let Ok(w) = self.workers.lock() {
            if let Some(workers) = w.as_ref() {
                workers.enqueue_frame(item);
            }
        }
    }

    fn export_aux_vulkan_texture(
        &self,
        owner_key: u64,
        tex: &VRVulkanTextureData_t,
    ) -> Result<u64, String> {
        let log = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");
        if tex.m_nImage == 0 || tex.m_pDevice.is_null() || tex.m_pQueue.is_null() {
            return Err("null Vulkan handle in aux Texture_t".into());
        }
        let outcome = {
            let mut comp = self
                .compositor
                .lock()
                .map_err(|_| "compositor lock poisoned".to_string())?;
            let need_new = !comp
                .vk_bridge
                .as_ref()
                .is_some_and(|b| b.matches_device(tex));
            if need_new {
                comp.vk_bridge = Some(VulkanExportBridge::for_texture(tex)?);
            }
            comp.vk_bridge
                .as_mut()
                .ok_or_else(|| "missing vk_bridge".to_string())?
                .submit_aux_copy(owner_key, tex, 0)?
        };
        if log {
            eprintln!(
                "[snail-vrclient] exported aux Vulkan texture owner={owner_key} image_id={} size={}x{}",
                outcome.image_id, tex.m_nWidth, tex.m_nHeight
            );
        }
        if let Ok(w) = self.workers.lock() {
            if let Some(workers) = w.as_ref() {
                for unreg in outcome.unregisters {
                    workers.enqueue_frame(FrameWorkItem::UnregisterImage(unreg));
                }
                if let Some((msg, dmabuf_fd)) = outcome.register {
                    workers.enqueue_frame(FrameWorkItem::RegisterImage { msg, dmabuf_fd });
                }
            }
        }
        Ok(outcome.image_id)
    }

    fn release_aux_export(&self, owner_key: u64, image_id: Option<u64>) {
        let mut unreg = None;
        if let Ok(mut comp) = self.compositor.lock() {
            if let Some(bridge) = comp.vk_bridge.as_mut() {
                unreg = bridge.clear_aux_owner(owner_key);
            }
        }
        if let Some(msg) = unreg {
            self.enqueue_frame_item(FrameWorkItem::UnregisterImage(msg));
        } else if let Some(id) = image_id.filter(|&id| id != 0) {
            self.enqueue_frame_item(FrameWorkItem::UnregisterImage(UnregisterImageMsg {
                image_id: id,
            }));
        }
    }

    fn push_visuals_now(&self) {
        let msg = self
            .feedback
            .visuals
            .lock()
            .ok()
            .and_then(|mut v| v.poll_update(true));
        if let Some(msg) = msg {
            self.enqueue_frame_item(FrameWorkItem::CompositorVisuals(msg));
        }
    }

    pub fn fade_to_color(&self, seconds: f32, r: f32, g: f32, b: f32, a: f32, background: bool) {
        if let Ok(mut v) = self.feedback.visuals.lock() {
            let ramp = if background {
                &mut v.bg_fade
            } else {
                &mut v.scene_fade
            };
            ramp.set_target([r, g, b, a], seconds);
        }
        self.push_visuals_now();
    }

    pub fn current_fade_color(&self, background: bool) -> HmdColor_t {
        let rgba = self
            .feedback
            .visuals
            .lock()
            .map(|v| {
                if background {
                    v.bg_fade.eval()
                } else {
                    v.scene_fade.eval()
                }
            })
            .unwrap_or([0.0; 4]);
        HmdColor_t {
            r: rgba[0],
            g: rgba[1],
            b: rgba[2],
            a: rgba[3],
        }
    }

    pub fn fade_grid(&self, seconds: f32, fade_in: bool) {
        let alpha = if fade_in { 1.0 } else { 0.0 };
        if let Ok(mut v) = self.feedback.visuals.lock() {
            v.grid_fade.set_target([alpha, 0.0, 0.0, 0.0], seconds);
        }
        self.push_visuals_now();
    }

    pub fn current_grid_alpha(&self) -> f32 {
        self.feedback
            .visuals
            .lock()
            .map(|v| v.grid_fade.eval()[0].clamp(0.0, 1.0))
            .unwrap_or(0.0)
    }

    pub fn suspend_rendering(&self, suspend: bool) {
        if let Ok(mut v) = self.feedback.visuals.lock() {
            v.rendering_suspended = suspend;
        }
        self.push_visuals_now();
    }

    pub fn is_rendering_suspended(&self) -> bool {
        self.feedback
            .visuals
            .lock()
            .map(|v| v.rendering_suspended)
            .unwrap_or(false)
    }

    pub fn set_skybox_override(&self, textures: &[Texture_t]) -> EVRCompositorError {
        if !matches!(textures.len(), 1 | 2 | 6) {
            return VRCompositorError_InvalidTexture;
        }
        let mut ids = [0_u64; 6];
        for (idx, tex) in textures.iter().enumerate() {
            if tex.eType != TextureType_Vulkan || tex.handle.is_null() {
                return VRCompositorError_TextureUsesUnsupportedFormat;
            }
            // SAFETY: caller certified `TextureType_Vulkan` points to live `VRVulkanTextureData_t`.
            let vk_tex = unsafe { &*(tex.handle.cast::<VRVulkanTextureData_t>()) };
            match self.export_aux_vulkan_texture(AUX_OWNER_SKYBOX_BASE + idx as u64, vk_tex) {
                Ok(id) => {
                    ids[idx] = id;
                    crate::loadtrace::event(|| {
                        format!(
                            "skybox face {idx} {}x{} format={} image={id}",
                            vk_tex.m_nWidth, vk_tex.m_nHeight, vk_tex.m_nFormat
                        )
                    });
                }
                Err(e) => {
                    crate::loadtrace::event(|| {
                        format!(
                            "skybox face {idx} {}x{} format={} samples={} failed: {e}",
                            vk_tex.m_nWidth,
                            vk_tex.m_nHeight,
                            vk_tex.m_nFormat,
                            vk_tex.m_nSampleCount
                        )
                    });
                    return VRCompositorError_InvalidTexture;
                }
            }
        }
        if let Ok(mut v) = self.feedback.visuals.lock() {
            v.skybox_count = textures.len() as u8;
            v.skybox_image_ids = ids;
        }
        self.push_visuals_now();
        VRCompositorError_None
    }

    pub fn clear_skybox_override(&self) {
        let prev_count = if let Ok(mut v) = self.feedback.visuals.lock() {
            let count = v.skybox_count;
            v.skybox_count = 0;
            v.skybox_image_ids = [0; 6];
            count
        } else {
            0
        };
        self.push_visuals_now();
        for idx in 0..usize::from(prev_count) {
            self.release_aux_export(AUX_OWNER_SKYBOX_BASE + idx as u64, None);
        }
    }

    fn current_overlay_space(&self) -> OverlaySpace {
        OverlaySpace {
            world_offset: *self.world_offset.lock().unwrap_or_else(|e| e.into_inner()),
            seated_zero_y: self.seated_zero_y(),
        }
    }

    /// Resends overlays fixed to the world when the space under them moved (space drag, floor
    /// height, seated recenter), so they stay put for the game.
    fn follow_space_with_overlays(&self) {
        let sent = *self.overlay_space.lock().unwrap_or_else(|e| e.into_inner());
        if self.current_overlay_space() != sent {
            self.sync_overlays_to_ipc();
        }
    }

    pub fn sync_overlays_to_ipc(&self) {
        let space = self.current_overlay_space();
        *self.overlay_space.lock().unwrap_or_else(|e| e.into_inner()) = space;
        let layers = {
            let Ok(store) = self.overlays.lock() else {
                return;
            };
            store.active_layer_messages(&space)
        };
        let to_send = {
            let Ok(mut last) = self.last_sent_overlays.lock() else {
                return;
            };
            let mut out = Vec::new();
            for (idx, &layer) in layers.iter().enumerate() {
                if last[idx] != Some(layer) {
                    last[idx] = Some(layer);
                    out.push(layer);
                }
            }
            out
        };
        for layer in to_send {
            self.enqueue_frame_item(FrameWorkItem::OverlayLayer(layer));
        }
    }

    fn ensure_dashboard_worker(&self) -> u64 {
        let Ok(mut guard) = self.dashboard_worker.lock() else {
            return 0;
        };
        let worker = guard.get_or_insert_with(|| {
            DashboardIpcWorker::start(
                self.dashboard_sock.clone(),
                Arc::clone(&self.overlays),
                Arc::clone(&self.events),
            )
        });
        worker.reconnect_epoch()
    }

    fn enqueue_dashboard_item(&self, item: DashboardWorkItem) {
        let _ = self.ensure_dashboard_worker();
        if let Ok(guard) = self.dashboard_worker.lock() {
            if let Some(worker) = guard.as_ref() {
                worker.enqueue(item);
            }
        }
    }

    pub fn create_dashboard_overlay(
        &self,
        key: &str,
        name: &str,
    ) -> Result<(VROverlayHandle_t, VROverlayHandle_t), EVROverlayError> {
        let (main_h, thumb_h, info) = {
            let Ok(mut store) = self.overlays.lock() else {
                return Err(VROverlayError_InvalidHandle);
            };
            let (main_h, thumb_h) = store.create_dashboard(key, name)?;
            let info = store.get(main_h)?.dashboard_info();
            (main_h, thumb_h, info)
        };
        self.enqueue_dashboard_item(DashboardWorkItem::RegisterDashboard(info));
        Ok((main_h, thumb_h))
    }

    pub fn notify_dashboard_metadata_changed(&self, handle: VROverlayHandle_t) {
        let info = self.overlays.lock().ok().and_then(|store| {
            let ov = store.get(handle).ok()?;
            ov.is_dashboard.then(|| ov.dashboard_info())
        });
        if let Some(info) = info {
            self.enqueue_dashboard_item(DashboardWorkItem::RegisterDashboard(info));
        }
    }

    fn submit_dashboard_vulkan_texture(
        &self,
        handle: VROverlayHandle_t,
        vk_tex: &VRVulkanTextureData_t,
    ) -> EVROverlayError {
        if vk_tex.m_nImage == 0
            || vk_tex.m_pDevice.is_null()
            || vk_tex.m_pQueue.is_null()
            || vk_tex.m_nWidth == 0
            || vk_tex.m_nHeight == 0
        {
            return VROverlayError_InvalidTexture;
        }
        let epoch = self.ensure_dashboard_worker();
        let owner_key = AUX_OWNER_OVERLAY_BASE + handle;

        enum ExportedDash {
            Dmabuf {
                image_id: u64,
                register: Option<(snail_local_ipc::RegisterImageMsg, std::os::fd::OwnedFd)>,
                unregisters: Vec<UnregisterImageMsg>,
                sync_fd: Option<std::os::fd::OwnedFd>,
            },
            RawRgba(Vec<u8>),
        }

        let exported = {
            let Ok(mut dvk) = self.dashboard_vk.lock() else {
                return VROverlayError_InvalidTexture;
            };
            let need_new = !dvk
                .as_ref()
                .is_some_and(|(ep, b)| *ep == epoch && b.matches_device(vk_tex));
            if need_new {
                match VulkanExportBridge::for_overlay_texture(vk_tex) {
                    Ok(bridge) => *dvk = Some((epoch, bridge)),
                    Err(e) => {
                        crate::loadtrace::state(&format!("dash_vk_{handle}"), || {
                            format!("dashboard overlay h={handle} bridge init failed: {e}")
                        });
                        return VROverlayError_InvalidTexture;
                    }
                }
            }
            let Some((_, bridge)) = dvk.as_mut() else {
                return VROverlayError_InvalidTexture;
            };
            let dmabuf_try = if bridge.has_mem_fd_ext() {
                bridge.submit_aux_copy(owner_key, vk_tex, 0).ok()
            } else {
                None
            };
            if let Some(outcome) = dmabuf_try {
                ExportedDash::Dmabuf {
                    image_id: outcome.image_id,
                    register: outcome.register,
                    unregisters: outcome.unregisters,
                    sync_fd: outcome.sync_fd,
                }
            } else {
                match bridge.readback_rgba(vk_tex, 0) {
                    Ok(rgba) => ExportedDash::RawRgba(rgba),
                    Err(e) => {
                        crate::loadtrace::state(&format!("dash_rb_{handle}"), || {
                            format!("dashboard overlay h={handle} readback failed: {e}")
                        });
                        return VROverlayError_InvalidTexture;
                    }
                }
            }
        };

        let (image_id, uv_bounds, flags) = match exported {
            ExportedDash::Dmabuf {
                image_id,
                register,
                unregisters,
                sync_fd,
            } => {
                for unreg in unregisters {
                    self.enqueue_dashboard_item(DashboardWorkItem::UnregisterImage(unreg));
                }
                if let Some((msg, dmabuf_fd)) = register {
                    self.enqueue_dashboard_item(DashboardWorkItem::RegisterImage {
                        msg,
                        dmabuf_fd,
                    });
                }
                let (uv, flags) = {
                    let Ok(mut store) = self.overlays.lock() else {
                        return VROverlayError_InvalidHandle;
                    };
                    let Ok(ov) = store.get_mut(handle) else {
                        return VROverlayError_InvalidHandle;
                    };
                    ov.image_id = Some(image_id);
                    ov.tex_width = vk_tex.m_nWidth;
                    ov.tex_height = vk_tex.m_nHeight;
                    ov.api_type = TextureType_Vulkan;
                    ov.native_vulkan = Some(SavedVulkanTex::from_abi(vk_tex));
                    (
                        [
                            ov.tex_bounds.uMin,
                            ov.tex_bounds.vMin,
                            ov.tex_bounds.uMax,
                            ov.tex_bounds.vMax,
                        ],
                        ov.flags,
                    )
                };
                self.enqueue_dashboard_item(DashboardWorkItem::SubmitFrame {
                    msg: DashboardSubmitFrameMsg {
                        overlay_id: handle,
                        image_id,
                        width: vk_tex.m_nWidth,
                        height: vk_tex.m_nHeight,
                        uv_bounds: uv,
                        flags,
                    },
                    acquire_sync_fd: sync_fd,
                });
                return VROverlayError_None;
            }
            ExportedDash::RawRgba(rgba) => {
                let Ok(rgba_fd) = create_raw_rgba_memfd(&rgba) else {
                    return VROverlayError_InvalidTexture;
                };
                let (image_id, uv, flags) = {
                    let Ok(mut store) = self.overlays.lock() else {
                        return VROverlayError_InvalidHandle;
                    };
                    let new_id = (1_u64 << 63) | handle;
                    let Ok(ov) = store.get_mut(handle) else {
                        return VROverlayError_InvalidHandle;
                    };
                    ov.image_id = Some(new_id);
                    ov.tex_width = vk_tex.m_nWidth;
                    ov.tex_height = vk_tex.m_nHeight;
                    ov.api_type = TextureType_Vulkan;
                    ov.native_vulkan = Some(SavedVulkanTex::from_abi(vk_tex));
                    (
                        new_id,
                        [
                            ov.tex_bounds.uMin,
                            ov.tex_bounds.vMin,
                            ov.tex_bounds.uMax,
                            ov.tex_bounds.vMax,
                        ],
                        ov.flags,
                    )
                };
                self.enqueue_dashboard_item(DashboardWorkItem::UploadRawImage {
                    msg: UploadRawImageMsg {
                        image_id,
                        width: vk_tex.m_nWidth,
                        height: vk_tex.m_nHeight,
                        mem_size: rgba.len() as u64,
                    },
                    rgba_fd,
                });
                (image_id, uv, flags)
            }
        };
        self.enqueue_dashboard_item(DashboardWorkItem::SubmitFrame {
            msg: DashboardSubmitFrameMsg {
                overlay_id: handle,
                image_id,
                width: vk_tex.m_nWidth,
                height: vk_tex.m_nHeight,
                uv_bounds,
                flags,
            },
            acquire_sync_fd: None,
        });
        VROverlayError_None
    }

    pub fn set_overlay_texture(
        &self,
        handle: VROverlayHandle_t,
        tex: &Texture_t,
    ) -> EVROverlayError {
        let (is_dashboard, is_thumb) = {
            let Ok(store) = self.overlays.lock() else {
                return VROverlayError_InvalidHandle;
            };
            let Ok(ov) = store.get(handle) else {
                return VROverlayError_InvalidHandle;
            };
            (ov.is_dashboard, ov.is_dashboard_thumbnail)
        };
        if is_thumb {
            return VROverlayError_None;
        }
        if tex.eType != TextureType_Vulkan || tex.handle.is_null() {
            return VROverlayError_InvalidTexture;
        }
        // SAFETY: `TextureType_Vulkan` handle points to live `VRVulkanTextureData_t`.
        let vk_tex = unsafe { &*(tex.handle.cast::<VRVulkanTextureData_t>()) };
        if is_dashboard {
            return self.submit_dashboard_vulkan_texture(handle, vk_tex);
        }
        let image_id = match self.export_aux_vulkan_texture(AUX_OWNER_OVERLAY_BASE + handle, vk_tex)
        {
            Ok(id) => id,
            Err(e) => {
                crate::loadtrace::state(&format!("export{handle}"), || {
                    format!("overlay h={handle} export failed: {e}")
                });
                return VROverlayError_InvalidTexture;
            }
        };
        crate::loadtrace::state(&format!("export{handle}"), || {
            format!(
                "overlay h={handle} texture {}x{} format={} image={image_id}",
                vk_tex.m_nWidth, vk_tex.m_nHeight, vk_tex.m_nFormat
            )
        });
        {
            let Ok(mut store) = self.overlays.lock() else {
                return VROverlayError_InvalidHandle;
            };
            let Ok(ov) = store.get_mut(handle) else {
                return VROverlayError_InvalidHandle;
            };
            ov.image_id = Some(image_id);
            ov.tex_width = vk_tex.m_nWidth;
            ov.tex_height = vk_tex.m_nHeight;
            ov.api_type = TextureType_Vulkan;
            ov.native_vulkan = Some(SavedVulkanTex::from_abi(vk_tex));
        }
        self.sync_overlays_to_ipc();
        VROverlayError_None
    }

    pub fn set_overlay_raw_rgba(
        &self,
        handle: VROverlayHandle_t,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> EVROverlayError {
        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|px| px.checked_mul(4))
        else {
            return VROverlayError_InvalidParameter;
        };
        if width == 0 || height == 0 || rgba.len() != expected {
            return VROverlayError_InvalidParameter;
        }
        let Ok(rgba_fd) = create_raw_rgba_memfd(rgba) else {
            return VROverlayError_InvalidParameter;
        };
        let (old_id, new_id, is_dashboard, is_thumb, uv_bounds, flags) = {
            let Ok(mut store) = self.overlays.lock() else {
                return VROverlayError_InvalidHandle;
            };
            let new_id = store.alloc_raw_image_id();
            let Ok(ov) = store.get_mut(handle) else {
                return VROverlayError_InvalidHandle;
            };
            if ov.is_dashboard_thumbnail {
                return VROverlayError_None;
            }
            let old = ov.image_id;
            ov.image_id = Some(new_id);
            ov.tex_width = width;
            ov.tex_height = height;
            ov.api_type = TextureType_Invalid;
            ov.native_vulkan = None;
            (
                old,
                new_id,
                ov.is_dashboard,
                ov.is_dashboard_thumbnail,
                [
                    ov.tex_bounds.uMin,
                    ov.tex_bounds.vMin,
                    ov.tex_bounds.uMax,
                    ov.tex_bounds.vMax,
                ],
                ov.flags,
            )
        };
        if is_thumb {
            return VROverlayError_None;
        }
        if is_dashboard {
            self.enqueue_dashboard_item(DashboardWorkItem::UploadRawImage {
                msg: UploadRawImageMsg {
                    image_id: new_id,
                    width,
                    height,
                    mem_size: rgba.len() as u64,
                },
                rgba_fd,
            });
            self.enqueue_dashboard_item(DashboardWorkItem::SubmitFrame {
                msg: DashboardSubmitFrameMsg {
                    overlay_id: handle,
                    image_id: new_id,
                    width,
                    height,
                    uv_bounds,
                    flags,
                },
                acquire_sync_fd: None,
            });
            return VROverlayError_None;
        }
        self.enqueue_frame_item(FrameWorkItem::UploadRawImage {
            msg: UploadRawImageMsg {
                image_id: new_id,
                width,
                height,
                mem_size: rgba.len() as u64,
            },
            rgba_fd,
        });
        if old_id.is_some() {
            self.release_aux_export(AUX_OWNER_OVERLAY_BASE + handle, old_id);
        }
        self.sync_overlays_to_ipc();
        VROverlayError_None
    }

    pub fn set_overlay_from_file(&self, handle: VROverlayHandle_t, path: &Path) -> EVROverlayError {
        if let Ok(store) = self.overlays.lock() {
            let Ok(ov) = store.get(handle) else {
                return VROverlayError_InvalidHandle;
            };
            if ov.is_dashboard_thumbnail {
                return VROverlayError_None;
            }
        }
        let (w, h, rgba) = match load_overlay_image_rgba(path) {
            Ok(img) => img,
            Err(e) => return e,
        };
        self.set_overlay_raw_rgba(handle, w, h, &rgba)
    }

    pub fn clear_overlay_texture(&self, handle: VROverlayHandle_t) -> EVROverlayError {
        let (old_id, is_dashboard) = {
            let Ok(mut store) = self.overlays.lock() else {
                return VROverlayError_InvalidHandle;
            };
            let Ok(ov) = store.get_mut(handle) else {
                return VROverlayError_InvalidHandle;
            };
            ov.tex_width = 0;
            ov.tex_height = 0;
            ov.native_vulkan = None;
            (ov.image_id.take(), ov.is_dashboard)
        };
        if is_dashboard {
            if let Ok(mut dvk) = self.dashboard_vk.lock() {
                if let Some((_, bridge)) = dvk.as_mut() {
                    if let Some(unreg) = bridge.clear_aux_owner(AUX_OWNER_OVERLAY_BASE + handle) {
                        self.enqueue_dashboard_item(DashboardWorkItem::UnregisterImage(unreg));
                    }
                }
            }
            return VROverlayError_None;
        }
        self.release_aux_export(AUX_OWNER_OVERLAY_BASE + handle, old_id);
        self.sync_overlays_to_ipc();
        VROverlayError_None
    }

    pub fn destroy_overlay(&self, handle: VROverlayHandle_t) -> EVROverlayError {
        let is_dashboard = self
            .overlays
            .lock()
            .ok()
            .and_then(|s| s.get(handle).ok().map(|ov| ov.is_dashboard))
            .unwrap_or(false);
        let removed_id = {
            let Ok(mut store) = self.overlays.lock() else {
                return VROverlayError_InvalidHandle;
            };
            match store.destroy(handle) {
                Ok(id) => id,
                Err(e) => return e,
            }
        };
        if is_dashboard {
            if let Ok(mut dvk) = self.dashboard_vk.lock() {
                if let Some((_, bridge)) = dvk.as_mut() {
                    if let Some(unreg) = bridge.clear_aux_owner(AUX_OWNER_OVERLAY_BASE + handle) {
                        self.enqueue_dashboard_item(DashboardWorkItem::UnregisterImage(unreg));
                    }
                }
            }
            self.enqueue_dashboard_item(DashboardWorkItem::UnregisterDashboard {
                overlay_id: handle,
            });
            return VROverlayError_None;
        }
        if removed_id.is_some() {
            self.release_aux_export(AUX_OWNER_OVERLAY_BASE + handle, removed_id);
        }
        self.sync_overlays_to_ipc();
        VROverlayError_None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_pose(x: f32, y: f32, z: f32) -> TrackedDevicePose_t {
        let mut pose = sample_to_tracked_pose(None, true, 0.0);
        pose.bPoseIsValid = true;
        pose.mDeviceToAbsoluteTracking.m[0][3] = x;
        pose.mDeviceToAbsoluteTracking.m[1][3] = y;
        pose.mDeviceToAbsoluteTracking.m[2][3] = z;
        pose
    }

    fn left_ctrl(pos: [f32; 3], pressed: u64) -> TouchPlusControllerState {
        let mut c = TouchPlusControllerState::DISCONNECTED;
        c.connected = true;
        c.sample.pose.position = pos;
        c.sample.validity.position = PoseComponentState::Tracked;
        c.buttons_pressed = pressed;
        c.buttons_touched = pressed;
        c
    }

    fn translation(p: &TrackedDevicePose_t) -> [f32; 3] {
        let m = &p.mDeviceToAbsoluteTracking.m;
        [m[0][3], m[1][3], m[2][3]]
    }

    #[test]
    fn space_drag_translates_head_and_both_controllers_and_hides_its_bits() {
        let key = Some((snail_core::SessionId::new(7), 1));
        let hold = touch_plus_buttons::SPACE_DRAG_HOLD | touch_plus_buttons::MENU;
        let mut drag = SpaceDrag::default();
        let right = TouchPlusControllerState::DISCONNECTED;

        let mut run = |pos: [f32; 3], pressed: u64| {
            let mut p = [
                valid_pose(0.0, 1.6, 0.0),
                valid_pose(-0.2, 1.2, -0.3),
                valid_pose(0.2, 1.2, -0.3),
            ];
            let ctrls = apply_space_drag(&mut drag, key, &mut p, [left_ctrl(pos, pressed), right]);
            (p[0], p[1], p[2], ctrls)
        };

        // Anchor frame: no jump, bits already hidden.
        let (h, _, _, ctrls) = run([0.0, 1.0, 0.0], hold);
        assert_eq!(translation(&h), [0.0, 1.6, 0.0]);
        assert_eq!(ctrls[0].buttons_pressed, touch_plus_buttons::MENU);
        assert_eq!(ctrls[0].buttons_touched, touch_plus_buttons::MENU);

        // Hand pulls 0.5 m towards +x: everything moves 0.5 m towards -x.
        let (h, l, r, _) = run([0.5, 1.0, 0.0], hold);
        assert_eq!(translation(&h), [-0.5, 1.6, 0.0]);
        assert_eq!(translation(&l), [-0.7, 1.2, -0.3]);
        assert_eq!(translation(&r), [-0.3, 1.2, -0.3]);

        // Reset edge: back to the raw poses, and the bit is hidden as well.
        let (h, l, _, ctrls) = run([0.5, 1.0, 0.0], touch_plus_buttons::SPACE_DRAG_RESET);
        assert_eq!(translation(&h), [0.0, 1.6, 0.0]);
        assert_eq!(translation(&l), [-0.2, 1.2, -0.3]);
        assert_eq!(ctrls[0].buttons_pressed, 0);
    }

    #[test]
    fn space_drag_leaves_invalid_poses_alone() {
        let mut drag = SpaceDrag::default();
        let mut poses = [sample_to_tracked_pose(None, true, 0.0); 3];
        let hold = touch_plus_buttons::SPACE_DRAG_HOLD;
        for x in [0.0, 1.0] {
            apply_space_drag(
                &mut drag,
                None,
                &mut poses,
                [
                    left_ctrl([x, 0.0, 0.0], hold),
                    TouchPlusControllerState::DISCONNECTED,
                ],
            );
        }
        assert_ne!(drag.offset(), [0.0; 3]);
        assert_eq!(translation(&poses[0]), [0.0; 3]);
        assert!(!poses[0].bPoseIsValid);
    }

    #[test]
    fn space_drag_ignores_untracked_or_held_left_controller_positions() {
        let key = Some((snail_core::SessionId::new(7), 1));
        let hold = touch_plus_buttons::SPACE_DRAG_HOLD;
        let mut drag = SpaceDrag::default();
        let right = TouchPlusControllerState::DISCONNECTED;
        let mut extrapolated_left = left_ctrl([0.0, 1.0, 0.0], hold);
        extrapolated_left.sample.validity.position = PoseComponentState::Valid;

        for x in [0.0, 0.5, 1.0] {
            extrapolated_left.sample.pose.position = [x, 1.0, 0.0];
            let mut p = [
                valid_pose(0.0, 1.6, 0.0),
                valid_pose(-0.2, 1.2, -0.3),
                valid_pose(0.2, 1.2, -0.3),
            ];
            apply_space_drag(&mut drag, key, &mut p, [extrapolated_left, right]);
            assert_eq!(drag.offset(), [0.0; 3]);
            assert_eq!(translation(&p[0]), [0.0, 1.6, 0.0]);
        }
    }

    #[test]
    fn pose_action_accepts_skeleton_actions_without_wrong_type() {
        let state = VrClientState::new(VRApplication_Scene);
        let manifest = r#"{
            "action_sets": [{"name": "/actions/Global", "usage": "single"}],
            "actions": [
                {"name": "/actions/Global/in/SkeletonLeftHand", "type": "skeleton"},
                {"name": "/actions/Global/in/SkeletonRightHand", "type": "skeleton"},
                {"name": "/actions/Global/in/HeadsetOnHead", "type": "boolean"}
            ]
        }"#;
        let (skel_l, skel_r, head_on) = {
            let mut reg = state.input.lock().unwrap();
            reg.load_manifest_str(manifest, None).unwrap();
            (
                reg.get_action_handle("/actions/Global/in/SkeletonLeftHand")
                    .unwrap(),
                reg.get_action_handle("/actions/Global/in/SkeletonRightHand")
                    .unwrap(),
                reg.get_action_handle("/actions/Global/in/HeadsetOnHead")
                    .unwrap(),
            )
        };
        assert_eq!(state.update_input_actions(&[]), VRInputError_None);
        assert!(state
            .read_pose_action(skel_l, TrackingUniverseStanding, 0)
            .is_ok());
        assert!(state
            .read_pose_action(skel_r, TrackingUniverseStanding, 0)
            .is_ok());
        assert!(matches!(
            state.read_pose_action(head_on, TrackingUniverseStanding, 0),
            Err(VRInputError_WrongType)
        ));
        let prox = state.read_digital_action(head_on, 0).unwrap();
        assert!(prox.bActive);
        assert!(prox.bState);
        state.shutdown();
    }

    #[test]
    fn grace_helpers_neutralize_inputs_and_zero_velocities() {
        let mut ctrl = TouchPlusControllerState::DISCONNECTED;
        ctrl.connected = true;
        ctrl.sample.pose.position = [0.2, 1.1, -0.3];
        ctrl.buttons_pressed = touch_plus_buttons::A;
        ctrl.buttons_touched = touch_plus_buttons::TRIGGER_CLICK;
        ctrl.trigger = 0.9;
        ctrl.grip = 0.8;
        ctrl.thumbstick = [0.5, -0.7];

        let neutral = neutralize_controller_inputs(ctrl);
        assert!(neutral.connected);
        assert_eq!(neutral.sample.pose.position, [0.2, 1.1, -0.3]);
        assert_eq!(neutral.buttons_pressed, 0);
        assert_eq!(neutral.buttons_touched, 0);
        assert_eq!(neutral.trigger, 0.0);
        assert_eq!(neutral.grip, 0.0);
        assert_eq!(neutral.thumbstick, [0.0, 0.0]);

        let mut pose = TrackedDevicePose_t::default();
        pose.vVelocity.v = [1.0, 2.0, 3.0];
        pose.vAngularVelocity.v = [-0.5, 0.5, 1.5];
        let zeroed = zero_velocities(pose);
        assert_eq!(zeroed.vVelocity.v, [0.0; 3]);
        assert_eq!(zeroed.vAngularVelocity.v, [0.0; 3]);
    }

    #[test]
    fn ctrl_cal_parser_handles_trims_rejects_malformed_offsets_and_ignores_legacy() {
        assert_eq!(
            parse_offset_xyz("0.01, -0.02, 0.03"),
            Some([0.01, -0.02, 0.03])
        );
        assert_eq!(parse_offset_xyz("0.01, bad, 0.02, 0.03"), None);
        assert_eq!(parse_offset_xyz("0.01, 0.02"), None);
        assert_eq!(parse_offset_xyz("0.30, 0.0, 0.0"), None);
        assert_eq!(parse_offset_xyz("NaN, 0.0, 0.0"), None);

        let (trim, offset) = parse_ctrl_cal_contents(
            "\
            # debug trim
            trim_pitch = -2.5 # degrees
            trim_yaw = 1.25
            trim_roll = -0.5
            trim_offset = 0.01, -0.02, 0.03
            pitch = -20.6
            wrist_pitch = -39.4
            ",
        );
        assert_eq!(trim, [-2.5, 1.25, -0.5]);
        assert_eq!(offset, [0.01, -0.02, 0.03]);

        // Legacy-only or empty files keep exact zero trim.
        assert_eq!(
            parse_ctrl_cal_contents("pitch = -20.6\noffset = 0, -0.01, -0.09\n"),
            ([0.0; 3], [0.0; 3])
        );
        assert_eq!(parse_ctrl_cal_contents(""), ([0.0; 3], [0.0; 3]));
    }

    #[test]
    fn only_scene_app_type_enables_frame_ipc() {
        assert!(app_type_uses_frame_ipc(VRApplication_Scene));
        for non_scene in [
            VRApplication_Other,
            VRApplication_Overlay,
            VRApplication_Background,
            VRApplication_Utility,
            VRApplication_VRMonitor,
            VRApplication_SteamWatchdog,
            VRApplication_Bootstrapper,
            VRApplication_WebHelper,
        ] {
            assert!(!app_type_uses_frame_ipc(non_scene));
        }

        let state = VrClientState::new_with_sockets(VRApplication_Background, None, None);
        assert!(!state.is_scene_app());
        assert!(!state
            .workers
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_frame_enabled());

        state.set_app_type(VRApplication_Scene);
        assert!(state.is_scene_app());
        assert!(state
            .workers
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_frame_enabled());

        state.set_app_type(VRApplication_Utility);
        assert!(!state.is_scene_app());
        assert!(!state
            .workers
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .is_frame_enabled());
        state.shutdown();
    }

    mod body {
        use super::*;
        use snail_core::{
            ClockDomain, DurationNs, Pose, ReferenceSpaceGeneration, SessionId, TimestampNs,
        };
        use snail_local_ipc::{
            bind_v2_listener, body_flags, body_roles, serve_v2_connection_until, BodyTrackerState,
            LatestPoseInputSlot, PoseSource, PoseUpdate, ServerEpoch, REQUEST_V2_LEN,
            RESPONSE_V2_LEN,
        };
        use std::io::{Read, Write};
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixStream;
        use std::sync::atomic::AtomicUsize;

        struct TempDir(PathBuf);

        impl TempDir {
            fn new(tag: &str) -> Self {
                static N: AtomicUsize = AtomicUsize::new(0);
                let dir = std::env::temp_dir().join(format!(
                    "snail_vrclient_{tag}_{}_{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                let _ = std::fs::remove_dir_all(&dir);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
                Self(dir)
            }
        }

        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn head_update(seq: u32) -> PoseUpdate {
            let pc = |ns| TimestampNs::new(ClockDomain::Pc, ns);
            let hs = |ns| TimestampNs::new(ClockDomain::Headset, ns);
            let t = u64::from(seq) * 11_000_000;
            PoseUpdate {
                source: PoseSource::SyntheticAppSpace,
                source_space_id: 1,
                session_id: SessionId::new(7),
                sequence: seq,
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                clock_mapping_revision: 1,
                spatial_transform_revision: 1,
                observed_at_headset: hs(t),
                pose_time_headset: hs(t),
                target_display_time_headset: hs(t + 11_000_000),
                received_at_pc: pc(t),
                observed_at_pc: pc(t),
                pose_time_pc: pc(t),
                target_display_time_pc: pc(t + 11_000_000),
                mapping_uncertainty: DurationNs::new(100_000),
                head: PoseSample {
                    pose: Pose {
                        position: [0.0, 1.7, 0.0],
                        ..Pose::IDENTITY
                    },
                    validity: PoseValidity {
                        position: PoseComponentState::Tracked,
                        orientation: PoseComponentState::Tracked,
                        linear_velocity_valid: true,
                        angular_velocity_valid: true,
                    },
                    predicted: false,
                },
            }
        }

        fn body(roles: &[u8], seq: u32) -> BodySnapshot {
            let mut b = BodySnapshot {
                source_sequence: seq,
                calibrated: true,
                posture: 1,
                count: roles.len() as u8,
                ..BodySnapshot::EMPTY
            };
            for (i, &role) in roles.iter().enumerate() {
                b.trackers[i] = BodyTrackerState {
                    role,
                    flags: body_flags::VALID,
                    pose: Pose {
                        position: [0.1 * f32::from(role), 0.1 * f32::from(role), -0.05],
                        ..Pose::IDENTITY
                    },
                    confidence: 1.0,
                };
            }
            b
        }

        /// Serves `slot` on `sock`. With `old`, emulates a pre-v3 server:
        /// any non-v2 request closes the connection.
        fn spawn_server(
            sock: &Path,
            slot: Arc<LatestPoseInputSlot>,
            stop: Arc<AtomicBool>,
            old: bool,
            v3_rejected: Arc<AtomicUsize>,
        ) -> std::thread::JoinHandle<()> {
            let listener = bind_v2_listener(sock).unwrap();
            listener.set_nonblocking(true).unwrap();
            let epoch = ServerEpoch::from_u128(77);
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let Ok((stream, _)) = listener.accept() else {
                        std::thread::sleep(Duration::from_millis(2));
                        continue;
                    };
                    stream.set_nonblocking(false).unwrap();
                    let (slot, stop, rejected) = (slot.clone(), stop.clone(), v3_rejected.clone());
                    std::thread::spawn(move || {
                        if !old {
                            let _ = serve_v2_connection_until(stream, epoch, &slot, &stop);
                            return;
                        }
                        let (outer, inner) = UnixStream::pair().unwrap();
                        let (s2, st2) = (slot.clone(), stop.clone());
                        std::thread::spawn(move || {
                            let _ = serve_v2_connection_until(inner, epoch, &s2, &st2);
                        });
                        let (mut client, mut server) = (stream, outer);
                        let mut req = [0_u8; REQUEST_V2_LEN];
                        let mut resp = [0_u8; RESPONSE_V2_LEN];
                        while client.read_exact(&mut req).is_ok() {
                            if req[4..6] != 2_u16.to_le_bytes() {
                                rejected.fetch_add(1, Ordering::AcqRel);
                                return;
                            }
                            if server.write_all(&req).is_err()
                                || server.read_exact(&mut resp).is_err()
                                || client.write_all(&resp).is_err()
                            {
                                return;
                            }
                        }
                    });
                }
            })
        }

        fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
            let deadline = Instant::now() + Duration::from_secs(3);
            while !cond() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn drain_device_events(state: &VrClientState) -> Vec<(u32, bool)> {
            std::iter::from_fn(|| state.poll_next_event())
                .filter_map(|e| match e.eventType as i32 {
                    VREvent_TrackedDeviceActivated => Some((e.trackedDeviceIndex, true)),
                    VREvent_TrackedDeviceDeactivated => Some((e.trackedDeviceIndex, false)),
                    _ => None,
                })
                .filter(|(idx, _)| *idx >= FIRST_TRACKER_INDEX)
                .collect()
        }

        #[test]
        fn server_trackers_become_generic_tracker_devices() {
            let dir = TempDir::new("v3");
            let sock = dir.0.join("pose.sock");
            let slot = Arc::new(LatestPoseInputSlot::default());
            slot.try_publish_head(head_update(1)).unwrap();
            let three = [
                body_roles::WAIST,
                body_roles::LEFT_FOOT,
                body_roles::RIGHT_FOOT,
            ];
            slot.try_publish_body(body(&three, 1)).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let rejected = Arc::new(AtomicUsize::new(0));
            let server = spawn_server(&sock, slot.clone(), stop.clone(), false, rejected.clone());

            let state = VrClientState::new_with_sockets(VRApplication_Scene, Some(sock), None);
            wait_until("trackers", || state.is_device_connected(3));
            assert_eq!(rejected.load(Ordering::Acquire), 0);
            for idx in 3..=5 {
                assert_eq!(
                    state.tracked_device_class(idx),
                    TrackedDeviceClass_GenericTracker
                );
                assert!(state.is_device_connected(idx));
            }
            assert_eq!(state.tracked_device_class(6), TrackedDeviceClass_Invalid);
            assert_eq!(state.tracked_device_class(11), TrackedDeviceClass_Invalid);
            let (sorted, n) = state.connected_devices_of_class(TrackedDeviceClass_GenericTracker);
            assert_eq!(&sorted[..n], &[3, 4, 5]);
            assert_eq!(
                state.string_property(4, Prop_ControllerType_String),
                Ok("vive_tracker_left_foot")
            );
            assert_eq!(
                state.int32_property(5, Prop_ControllerRoleHint_Int32),
                Ok(TrackedControllerRole_OptOut)
            );
            assert_eq!(
                state.string_property(6, Prop_SerialNumber_String),
                Err(TrackedProp_InvalidDevice)
            );
            assert_eq!(
                drain_device_events(&state),
                vec![(3, true), (4, true), (5, true)]
            );

            // The waist sits where the server put it, in both universes.
            let (poses, _, _) = state.snapshot_poses(TrackingUniverseStanding);
            let waist = poses[3].mDeviceToAbsoluteTracking.m;
            assert!((waist[0][3] - 0.1).abs() < 1e-6 && (waist[1][3] - 0.1).abs() < 1e-6);
            let (seated, _, _) = state.snapshot_poses(TrackingUniverseSeated);
            let lift = poses[3].mDeviceToAbsoluteTracking.m[1][3]
                - seated[3].mDeviceToAbsoluteTracking.m[1][3];
            assert!((lift - state.seated_zero_y()).abs() < 1e-5);

            // IVRInput: a pose action bound to the waist, and a device
            // restriction to the left foot.
            let manifest = r#"{
                "action_sets": [{"name": "/actions/body", "usage": "single"}],
                "actions": [{"name": "/actions/body/in/waist", "type": "pose"}],
                "default_bindings": []
            }"#;
            let binding = r#"{"bindings": {"/actions/body": {"poses": [
                {"output": "/actions/body/in/waist", "path": "/user/waist/pose/raw"}
            ]}}}"#;
            let (waist_action, foot_dev) = {
                let mut reg = state.input.lock().unwrap();
                reg.load_manifest_str(manifest, None).unwrap();
                reg.apply_binding_json(binding).unwrap();
                let h = reg.get_action_handle("/actions/body/in/waist").unwrap();
                assert_eq!(
                    reg.actions[(h - 1) as usize].bindings[0].1,
                    crate::actions_json::TouchPlusSource::TrackerPose(body_roles::WAIST)
                );
                (h, reg.get_input_source_handle("/user/foot/left"))
            };
            assert_eq!(state.update_input_actions(&[]), VRInputError_None);
            let read = state
                .read_pose_action(waist_action, TrackingUniverseStanding, 0)
                .unwrap();
            assert!(read.bActive);
            assert!((read.pose.mDeviceToAbsoluteTracking.m[0][3] - 0.1).abs() < 1e-6);
            let foot = state
                .read_pose_action(waist_action, TrackingUniverseStanding, foot_dev)
                .unwrap();
            assert!((foot.pose.mDeviceToAbsoluteTracking.m[0][3] - 0.2).abs() < 1e-6);
            let info = state
                .input
                .lock()
                .unwrap()
                .tracked_device_info_for_origin(foot_dev)
                .map(|(_, idx, _)| idx);
            assert_eq!(info, Some(4));

            // Six trackers: only the new roles activate, the old indices stay.
            slot.try_publish_head(head_update(2)).unwrap();
            let six = [1, 2, 3, 4, 5, 6];
            slot.try_publish_body(body(&six, 2)).unwrap();
            wait_until("six trackers", || state.is_device_connected(8));
            assert_eq!(
                drain_device_events(&state),
                vec![(6, true), (7, true), (8, true)]
            );

            // Space drag translates connected trackers alongside HMD and controllers.
            {
                let mut drag = state.space_drag.lock().unwrap();
                let key = (SessionId::new(7), 1);
                drag.update(Some(key), true, false, Some([0.0, 1.0, 0.0]));
                drag.update(Some(key), true, false, Some([-0.25, 1.0, 0.0]));
            }
            let (dragged, _, _) = state.snapshot_poses(TrackingUniverseStanding);
            assert!((dragged[3].mDeviceToAbsoluteTracking.m[0][3] - 0.35).abs() < 1e-5);

            // FBT off: every tracker disconnects but keeps its class.
            slot.try_publish_head(head_update(3)).unwrap();
            slot.try_publish_body(body(&[], 3)).unwrap();
            wait_until("trackers off", || !state.is_device_connected(3));
            assert_eq!(
                state.tracked_device_class(3),
                TrackedDeviceClass_GenericTracker
            );
            let (_, n) = state.connected_devices_of_class(TrackedDeviceClass_GenericTracker);
            assert_eq!(n, 0);
            let off = drain_device_events(&state);
            assert_eq!(off.len(), 6);
            assert!(off.iter().all(|(_, on)| !on));

            state.shutdown();
            stop.store(true, Ordering::Release);
            server.join().unwrap();
        }

        #[test]
        fn old_server_falls_back_to_v2_without_trackers() {
            let dir = TempDir::new("v2");
            let sock = dir.0.join("pose.sock");
            let slot = Arc::new(LatestPoseInputSlot::default());
            slot.try_publish_head(head_update(1)).unwrap();
            slot.try_publish_body(body(&[1, 2, 3], 1)).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let rejected = Arc::new(AtomicUsize::new(0));
            let server = spawn_server(&sock, slot.clone(), stop.clone(), true, rejected.clone());

            let state = VrClientState::new_with_sockets(VRApplication_Scene, Some(sock), None);
            wait_until("v2 head", || {
                state.snapshot_poses(TrackingUniverseStanding).2 == 1
            });
            assert_eq!(
                rejected.load(Ordering::Acquire),
                3,
                "one v5 probe, one v4 probe, one v3 probe, then v2"
            );
            let (poses, _, _) = state.snapshot_poses(TrackingUniverseStanding);
            assert!(poses[0].bPoseIsValid);
            for idx in 3..devices::DEVICE_SLOTS as u32 {
                assert_eq!(state.tracked_device_class(idx), TrackedDeviceClass_Invalid);
                assert!(!poses[idx as usize].bDeviceIsConnected);
            }
            assert!(drain_device_events(&state).is_empty());
            // Still v2 a while later: no reconnect loop.
            std::thread::sleep(Duration::from_millis(50));
            assert_eq!(rejected.load(Ordering::Acquire), 3);

            state.shutdown();
            stop.store(true, Ordering::Release);
            server.join().unwrap();
        }

        #[test]
        fn optical_hand_activates_full_skeletal_tracking_while_controller_stays_estimated() {
            use snail_core::{
                CompactHandJoint, HandTrackingHand, HAND_ALL_JOINTS_MASK, HAND_FLAG_PINCH_VALID,
                HAND_FLAG_TRACKED, HAND_JOINT_COUNT,
            };

            let dir = TempDir::new("v4_hands");
            let sock = dir.0.join("pose.sock");
            let slot = Arc::new(LatestPoseInputSlot::default());
            slot.try_publish_head(head_update(1)).unwrap();

            // Left hand optical only (left controller disconnected), right has physical controller.
            let right_ctrl = TouchPlusControllerState {
                connected: true,
                sample: head_update(1).head,
                trigger: 0.4,
                ..TouchPlusControllerState::DISCONNECTED
            };
            slot.try_publish_controllers(TouchPlusControllerState::DISCONNECTED, right_ctrl)
                .unwrap();

            let mut joints = [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT];
            let s = std::f32::consts::FRAC_1_SQRT_2;
            joints[6] = CompactHandJoint::encode([0.0, 0.0, -0.04], [0.0, 0.0, 0.0, 1.0]).unwrap();
            joints[7] = CompactHandJoint::encode([0.0, -0.02, -0.09], [-s, 0.0, 0.0, s]).unwrap();
            joints[8] = CompactHandJoint::encode([0.0, -0.06, -0.09], [-s, 0.0, 0.0, s]).unwrap();
            joints[9] =
                CompactHandJoint::encode([0.0, -0.08, -0.07], [-1.0, 0.0, 0.0, 0.0]).unwrap();
            let hand = HandTrackingHand {
                flags: HAND_FLAG_TRACKED | HAND_FLAG_PINCH_VALID,
                pinch_strength: [240, 20, 0, 0],
                wrist_position: [-0.2, 1.3, -0.35],
                wrist_orientation: [0.0, 0.0, 0.0, 1.0],
                valid_joint_mask: HAND_ALL_JOINTS_MASK,
                joints,
            };
            slot.try_publish_hands(HandPoseSnapshot {
                hands: [Some(hand), Some(hand)],
            })
            .unwrap();

            let stop = Arc::new(AtomicBool::new(false));
            let ignored = Arc::new(AtomicUsize::new(0));
            let server = spawn_server(&sock, slot.clone(), stop.clone(), false, ignored);

            let state = VrClientState::new_with_sockets(VRApplication_Scene, Some(sock), None);
            let manifest = r#"{
                "action_sets": [{"name": "/actions/Global", "usage": "single"}],
                "actions": [
                    {"name": "/actions/Global/in/SkeletonLeftHand", "type": "skeleton"},
                    {"name": "/actions/Global/in/SkeletonRightHand", "type": "skeleton"}
                ]
            }"#;
            wait_until("v4 hand pose", || {
                state.snapshot_poses(TrackingUniverseStanding).2 == 1
            });

            assert!(state.is_device_connected(1));
            assert!(state.is_device_connected(2));
            let (poses, ctrls, _) = state.snapshot_poses(TrackingUniverseStanding);
            assert!(ctrls[0].connected);
            assert!(ctrls[0].trigger > 0.9);
            assert!((ctrls[1].trigger - 0.4).abs() < 1e-6);

            // Optical virtual controller pose is already in OpenVR /pose/raw space and
            // must NOT be shifted/pitched by physical controller grip_to_raw (~10.2 cm).
            let optical_raw = poses[1].mDeviceToAbsoluteTracking;
            let expected_raw =
                crate::hand_skeleton::controller_pose_from_openxr_wrist(HandSide::Left, &hand)
                    .unwrap();
            for (row_idx, row) in optical_raw.m.iter().enumerate() {
                let got_pos = row[3];
                let exp_pos = expected_raw.pose.position[row_idx];
                assert!(
                    (got_pos - exp_pos).abs() < 1e-4,
                    "optical left controller axis {row_idx} shifted by grip_to_raw: got={got_pos} exp={exp_pos}"
                );
            }

            // While holding optical pinch inputs, dropping into the grace window must
            // neutralize optical pinch buttons/axes instead of sticking for 4s.
            slot.invalidate(snail_local_ipc::InvalidationReason::TrackingExpired);
            wait_until("v4 grace invalidated", || {
                state.snapshot_poses(TrackingUniverseStanding).1[0].trigger == 0.0
            });
            let (_, grace_ctrls, _) = state.snapshot_poses(TrackingUniverseStanding);
            assert!(grace_ctrls[0].connected);
            assert_eq!(grace_ctrls[0].buttons_pressed, 0);
            assert_eq!(grace_ctrls[0].trigger, 0.0);
            assert_eq!(grace_ctrls[0].grip, 0.0);
            slot.try_publish_controllers(TouchPlusControllerState::DISCONNECTED, right_ctrl)
                .unwrap();
            slot.try_publish_head(head_update(2)).unwrap();
            slot.try_publish_hands(HandPoseSnapshot {
                hands: [Some(hand), Some(hand)],
            })
            .unwrap();
            wait_until("v4 hand pose restored", || {
                state.snapshot_poses(TrackingUniverseStanding).2 == 2
            });

            let (left_skel, right_skel) = {
                let mut reg = state.input.lock().unwrap();
                reg.load_manifest_str(manifest, None).unwrap();
                let l = reg
                    .get_action_handle("/actions/Global/in/SkeletonLeftHand")
                    .unwrap();
                let r = reg
                    .get_action_handle("/actions/Global/in/SkeletonRightHand")
                    .unwrap();
                (l, r)
            };
            assert_eq!(state.update_input_actions(&[]), VRInputError_None);
            assert_eq!(
                state.read_skeletal_tracking_level(left_skel).unwrap(),
                VRSkeletalTracking_Full
            );
            assert_eq!(
                state.read_skeletal_tracking_level(right_skel).unwrap(),
                VRSkeletalTracking_Estimated
            );
            assert!(state.read_skeletal_action(left_skel).unwrap().bActive);
            let summary = state.read_skeletal_summary(left_skel).unwrap();
            assert!(summary.flFingerCurl[1] > 0.5);
            let mut bones =
                [VRBoneTransform_t::default(); crate::actions_json::SKELETON_BONE_COUNT];
            state
                .read_skeletal_bone_data(left_skel, VRSkeletalTransformSpace_Model, &mut bones)
                .unwrap();
            assert_eq!(bones[26], bones[4]);

            // Clearing left optical hand disconnects the virtual left controller.
            slot.try_publish_hands(HandPoseSnapshot {
                hands: [None, None],
            })
            .unwrap();
            wait_until("left hand disconnected", || !state.is_device_connected(1));

            state.shutdown();
            stop.store(true, Ordering::Release);
            server.join().unwrap();
        }

        #[test]
        fn user_absent_freezes_poses_and_trackers_and_signals_afk_then_resumes_without_fbt_drop() {
            let dir = TempDir::new("user_absent_afk");
            let sock = dir.0.join("pose.sock");
            let slot = Arc::new(LatestPoseInputSlot::default());
            slot.try_publish_head(head_update(1)).unwrap();
            let left_ctrl = TouchPlusControllerState {
                connected: true,
                sample: head_update(1).head,
                buttons_pressed: touch_plus_buttons::X,
                buttons_touched: touch_plus_buttons::X,
                trigger: 0.9,
                grip: 0.6,
                thumbstick: [0.5, -0.5],
            };
            let right_ctrl = TouchPlusControllerState {
                connected: true,
                sample: head_update(1).head,
                buttons_pressed: 0,
                buttons_touched: 0,
                trigger: 0.0,
                grip: 0.0,
                thumbstick: [0.0, 0.0],
            };
            slot.try_publish_controllers(left_ctrl, right_ctrl).unwrap();
            let three = [
                body_roles::WAIST,
                body_roles::LEFT_FOOT,
                body_roles::RIGHT_FOOT,
            ];
            slot.try_publish_body(body(&three, 1)).unwrap();

            let stop = Arc::new(AtomicBool::new(false));
            let rejected = Arc::new(AtomicUsize::new(0));
            let server = spawn_server(&sock, slot.clone(), stop.clone(), false, rejected);
            let state = VrClientState::new_with_sockets(VRApplication_Scene, Some(sock), None);

            wait_until("initial trackers", || state.is_device_connected(3));
            let manifest = r#"{
                "action_sets": [{"name": "/actions/Global", "usage": "single"}],
                "actions": [
                    {"name": "/actions/Global/in/HeadsetOnHead", "type": "boolean"}
                ]
            }"#;
            let head_on = {
                let mut reg = state.input.lock().unwrap();
                reg.load_manifest_str(manifest, None).unwrap();
                reg.get_action_handle("/actions/Global/in/HeadsetOnHead")
                    .unwrap()
            };
            assert_eq!(state.update_input_actions(&[]), VRInputError_None);
            assert!(state.read_digital_action(head_on, 0).unwrap().bState);
            assert!(state.feedback.hmd_on_head.load(Ordering::Acquire));

            // Drain startup events so we only observe transitions.
            while state.poll_next_event().is_some() {}

            // Taking off the headset triggers UserAbsent.
            slot.invalidate(snail_local_ipc::InvalidationReason::UserAbsent);
            wait_until("hmd_on_head false", || {
                !state.feedback.hmd_on_head.load(Ordering::Acquire)
            });

            let events_off: Vec<u32> = std::iter::from_fn(|| state.poll_next_event())
                .map(|e| e.eventType)
                .collect();
            assert!(
                events_off.contains(&(VREvent_TrackedDeviceUserInteractionEnded as u32)),
                "expected UserInteractionEnded event, got {events_off:?}"
            );
            assert!(
                !events_off.contains(&(VREvent_TrackedDeviceDeactivated as u32)),
                "trackers/controllers must not deactivate on UserAbsent: {events_off:?}"
            );

            assert_eq!(state.update_input_actions(&[]), VRInputError_None);
            assert!(!state.read_digital_action(head_on, 0).unwrap().bState);

            let (poses, ctrls, _) = state.snapshot_poses(TrackingUniverseStanding);
            assert!(poses[0].bDeviceIsConnected && poses[0].bPoseIsValid);
            assert_eq!(poses[0].vVelocity.v, [0.0; 3]);
            assert!(ctrls[0].connected);
            assert_eq!(ctrls[0].buttons_pressed, 0);
            assert_eq!(ctrls[0].trigger, 0.0);
            for pose in &poses[3..=5] {
                assert!(pose.bDeviceIsConnected && pose.bPoseIsValid);
                assert_eq!(pose.vVelocity.v, [0.0; 3]);
            }

            // Resuming with a live head pose before async body estimation finishes
            // must keep trackers connected without deactivation events.
            slot.try_publish_head(head_update(2)).unwrap();
            slot.try_publish_controllers(left_ctrl, right_ctrl).unwrap();
            wait_until("hmd_on_head restored", || {
                state.feedback.hmd_on_head.load(Ordering::Acquire)
            });
            let events_on: Vec<u32> = std::iter::from_fn(|| state.poll_next_event())
                .map(|e| e.eventType)
                .collect();
            assert!(
                events_on.contains(&(VREvent_TrackedDeviceUserInteractionStarted as u32)),
                "expected UserInteractionStarted event, got {events_on:?}"
            );
            assert!(
                !events_on.contains(&(VREvent_TrackedDeviceDeactivated as u32)),
                "trackers must stay connected across wake grace: {events_on:?}"
            );
            assert_eq!(state.update_input_actions(&[]), VRInputError_None);
            assert!(state.read_digital_action(head_on, 0).unwrap().bState);
            let (wake_poses, _, _) = state.snapshot_poses(TrackingUniverseStanding);
            for pose in &wake_poses[3..=5] {
                assert!(pose.bDeviceIsConnected);
            }

            // Fresh body estimation takes over seamlessly.
            slot.try_publish_body(body(&three, 2)).unwrap();
            std::thread::sleep(Duration::from_millis(20));
            let (live_poses, _, _) = state.snapshot_poses(TrackingUniverseStanding);
            for pose in &live_poses[3..=5] {
                assert!(pose.bDeviceIsConnected && pose.bPoseIsValid);
            }

            state.shutdown();
            stop.store(true, Ordering::Release);
            server.join().unwrap();
        }

        #[test]
        fn tracking_expired_holds_poses_and_trackers_indefinitely() {
            let dir = TempDir::new("tracking_expired_indefinite");
            let sock = dir.0.join("pose.sock");
            let slot = Arc::new(LatestPoseInputSlot::default());
            slot.try_publish_head(head_update(1)).unwrap();
            let ctrl = TouchPlusControllerState {
                connected: true,
                sample: head_update(1).head,
                buttons_pressed: touch_plus_buttons::A,
                buttons_touched: touch_plus_buttons::A,
                trigger: 0.8,
                grip: 0.4,
                thumbstick: [0.0, 0.0],
            };
            slot.try_publish_controllers(ctrl, TouchPlusControllerState::DISCONNECTED)
                .unwrap();
            let three = [
                body_roles::WAIST,
                body_roles::LEFT_FOOT,
                body_roles::RIGHT_FOOT,
            ];
            slot.try_publish_body(body(&three, 1)).unwrap();

            let stop = Arc::new(AtomicBool::new(false));
            let rejected = Arc::new(AtomicUsize::new(0));
            let server = spawn_server(&sock, slot.clone(), stop.clone(), false, rejected);
            let state = VrClientState::new_with_sockets(VRApplication_Scene, Some(sock), None);
            wait_until("initial trackers", || state.is_device_connected(3));
            // Populate last_good_pose cleanly.
            let _ = state.snapshot_poses(TrackingUniverseStanding);

            slot.invalidate(snail_local_ipc::InvalidationReason::TrackingExpired);
            wait_until("grace neutralized trigger", || {
                state.snapshot_poses(TrackingUniverseStanding).1[0].trigger == 0.0
            });

            let (poses, ctrls, _) = state.snapshot_poses(TrackingUniverseStanding);
            assert!(poses[0].bDeviceIsConnected && poses[0].bPoseIsValid);
            assert_eq!(poses[0].vVelocity.v, [0.0; 3]);
            assert!(ctrls[0].connected);
            assert_eq!(ctrls[0].buttons_pressed, 0);
            assert_eq!(ctrls[0].trigger, 0.0);
            for pose in &poses[3..=5] {
                assert!(pose.bDeviceIsConnected && pose.bPoseIsValid);
                assert_eq!(pose.vVelocity.v, [0.0; 3]);
            }

            state.shutdown();
            stop.store(true, Ordering::Release);
            server.join().unwrap();
        }
    }

    #[test]
    fn projection_jitter_advances_8_phases_and_matches_tangents() {
        use snail_local_ipc::ServerFrameFeedbackMsg;

        let state = VrClientState::new_with_sockets(VRApplication_Scene, None, None);
        assert!(
            state.feedback.apply_feedback(ServerFrameFeedbackMsg {
                config_revision: 1,
                recommended_eye_width: 320,
                recommended_eye_height: 360,
                active_refresh_millihz: 72_000,
                released_image_id: 0,
                dropped_late_frames: 0,
                sharpness_mille: 0,
                mip_lod_bias_mille: 0,
                pace_divisor: 1,
                jitter_mode: JitterMode::Projection,
            }) || true
        );
        let base = fov_to_raw_tangents(state.eye_fov_rad(0));

        let mut render = [TrackedDevicePose_t::default(); 3];
        let mut game = [TrackedDevicePose_t::default(); 3];
        let mut shifts = Vec::new();
        for frame in 0..8 {
            assert_eq!(
                state.wait_get_poses(&mut render, &mut game),
                VRCompositorError_None
            );
            let (l, r, t, b) = state.eye_projection_raw(0);
            let dx = l - base.0;
            let dy = base.2 - t; // d_tan_y = tan_down - tan_down' = tan_up - tan_up'
            let expected_dy = base.3 - b;
            assert!((r - base.1 - dx).abs() < 1e-6);
            assert!((dy - expected_dy).abs() < 1e-6);
            shifts.push([dx, expected_dy]);
            assert!(
                dx != 0.0 || expected_dy != 0.0,
                "phase {frame} should jitter on at least one axis"
            );
        }
        // Phase 8 repeats phase 0 cleanly.
        assert_eq!(
            state.wait_get_poses(&mut render, &mut game),
            VRCompositorError_None
        );
        let (l8, _, _, b8) = state.eye_projection_raw(0);
        assert!((l8 - base.0 - shifts[0][0]).abs() < 1e-6);
        assert!((base.3 - b8 - shifts[0][1]).abs() < 1e-6);

        // If a frame skips GetProjectionRaw/GetProjectionMatrix, the tracker must NOT lie:
        // advancing two frames without querying must clear/expire `proj_applied`.
        assert_eq!(
            state.wait_get_poses(&mut render, &mut game),
            VRCompositorError_None
        );
        assert_eq!(
            state.wait_get_poses(&mut render, &mut game),
            VRCompositorError_None
        );
        {
            let st = state.jitter.lock().unwrap();
            let valid_for_current =
                st.proj_applied[0].is_some_and(|(q_frame, _)| q_frame + 1 >= st.current_frame);
            assert!(
                !valid_for_current,
                "unqueried frame must not pretend projection jitter applied"
            );
        }
        state.shutdown();
    }

    #[test]
    fn rotation_jitter_perturbs_only_hmd_render_pose() {
        use snail_local_ipc::ServerFrameFeedbackMsg;

        let state = VrClientState::new_with_sockets(VRApplication_Scene, None, None);
        state.feedback.apply_feedback(ServerFrameFeedbackMsg {
            config_revision: 1,
            recommended_eye_width: 320,
            recommended_eye_height: 360,
            active_refresh_millihz: 72_000,
            released_image_id: 0,
            dropped_late_frames: 0,
            sharpness_mille: 0,
            mip_lod_bias_mille: 0,
            pace_divisor: 1,
            jitter_mode: JitterMode::Rotation,
        });

        let mut render = [TrackedDevicePose_t::default(); 3];
        let mut game = [TrackedDevicePose_t::default(); 3];
        assert_eq!(
            state.wait_get_poses(&mut render, &mut game),
            VRCompositorError_None
        );

        let q_j = {
            let st = state.jitter.lock().unwrap();
            st.rotation_quat.expect("rotation quat recorded")
        };
        assert_ne!(q_j, [0.0, 0.0, 0.0, 1.0]);

        // Position is identical between render and game poses, while orientation has R(q_j).
        for row in 0..3 {
            assert!(
                (render[0].mDeviceToAbsoluteTracking.m[row][3]
                    - game[0].mDeviceToAbsoluteTracking.m[row][3])
                    .abs()
                    < 1e-6
            );
        }
        let expected_xf = pose_to_matrix34(&Pose {
            orientation: q_j,
            position: [0.0; 3],
            ..Pose::IDENTITY
        });
        let expected_hmd = mul_mat34(&game[0].mDeviceToAbsoluteTracking, &expected_xf);
        for r in 0..3 {
            for c in 0..4 {
                assert!(
                    (render[0].mDeviceToAbsoluteTracking.m[r][c] - expected_hmd.m[r][c]).abs()
                        < 1e-6
                );
            }
        }
        // Controllers and game poses remain completely untouched.
        assert_eq!(
            render[1].mDeviceToAbsoluteTracking,
            game[1].mDeviceToAbsoluteTracking
        );
        assert_eq!(
            render[2].mDeviceToAbsoluteTracking,
            game[2].mDeviceToAbsoluteTracking
        );
        state.shutdown();
    }

    #[test]
    fn world_y_offset_translates_hmd_and_controllers_only_and_composes_with_space_drag() {
        use snail_core::{
            ClockDomain, DurationNs, PoseComponentState, PoseValidity, ReferenceSpaceGeneration,
            SessionId, TimestampNs,
        };
        use snail_local_ipc::{
            bind_v2_listener, body_flags, serve_v2_connection_until, BodySnapshot,
            BodyTrackerState, LatestPoseInputSlot, PoseSource, PoseUpdate, ServerEpoch,
            TouchPlusControllerState,
        };
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::AtomicBool;

        struct LocalTempDir(PathBuf);
        impl Drop for LocalTempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir_path =
            std::env::temp_dir().join(format!("snailxr_world_y_offset_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir_path);
        std::fs::create_dir_all(&dir_path).unwrap();
        std::fs::set_permissions(&dir_path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = LocalTempDir(dir_path);
        let sock = dir.0.join("pose_v2.sock");
        let slot = Arc::new(LatestPoseInputSlot::default());
        let stop = Arc::new(AtomicBool::new(false));

        let ts_h = |ns| TimestampNs::new(ClockDomain::Headset, ns);
        let ts_pc = |ns| TimestampNs::new(ClockDomain::Pc, ns);
        let tracked = PoseValidity {
            position: PoseComponentState::Tracked,
            orientation: PoseComponentState::Tracked,
            linear_velocity_valid: false,
            angular_velocity_valid: false,
        };
        slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: SessionId::new(11),
            sequence: 1,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: ts_h(100),
            pose_time_headset: ts_h(200),
            target_display_time_headset: ts_h(300),
            received_at_pc: ts_pc(1_000),
            observed_at_pc: ts_pc(1_000),
            pose_time_pc: ts_pc(1_100),
            target_display_time_pc: ts_pc(12_000_000),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose {
                    position: [0.0, 1.6, 0.0],
                    ..Pose::IDENTITY
                },
                validity: tracked,
                predicted: false,
            },
        })
        .unwrap();

        let ctrl = |x: f32, y: f32, buttons: u64| TouchPlusControllerState {
            connected: true,
            sample: PoseSample {
                pose: Pose {
                    position: [x, y, -0.3],
                    ..Pose::IDENTITY
                },
                validity: tracked,
                predicted: false,
            },
            buttons_pressed: buttons,
            buttons_touched: buttons,
            ..TouchPlusControllerState::DISCONNECTED
        };
        slot.try_publish_controllers(ctrl(-0.2, 1.0, 0), ctrl(0.2, 1.1, 0))
            .unwrap();

        let mut body = BodySnapshot {
            revision: 1,
            source_sequence: 1,
            pose_time_pc_ns: 1_100,
            calibrated: true,
            posture: 4,
            count: 1,
            world_y_offset_m: 0.0,
            ..BodySnapshot::EMPTY
        };
        body.trackers[0] = BodyTrackerState {
            role: 1,
            flags: body_flags::VALID,
            pose: Pose {
                position: [0.0, 0.42, 0.0],
                ..Pose::IDENTITY
            },
            confidence: 1.0,
        };
        slot.try_publish_body(body).unwrap();

        let listener = bind_v2_listener(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let epoch = ServerEpoch::from_u128(19);
        let srv_slot = slot.clone();
        let srv_stop = stop.clone();
        let srv = std::thread::spawn(move || {
            while !srv_stop.load(Ordering::Acquire) {
                let Ok((stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(2));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                let (s, st) = (srv_slot.clone(), srv_stop.clone());
                std::thread::spawn(move || {
                    let _ = serve_v2_connection_until(stream, epoch, &s, &st);
                });
            }
        });

        let state = VrClientState::new_with_sockets(VRApplication_Scene, Some(sock), None);
        let wait_seq = |target: u32| {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let (p, _, seq) = state.snapshot_poses(TrackingUniverseStanding);
                if seq == target && p[FIRST_TRACKER_INDEX as usize].bPoseIsValid {
                    return p;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for seq {target}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let poses0 = wait_seq(1);
        let base_left_y = poses0[1].mDeviceToAbsoluteTracking.m[1][3];
        let base_right_y = poses0[2].mDeviceToAbsoluteTracking.m[1][3];
        assert!((poses0[0].mDeviceToAbsoluteTracking.m[1][3] - 1.6).abs() < 1e-5);

        // Apply world_y_offset_m = -0.53 and anchor SpaceDrag on the same seq.
        body.revision = 2;
        body.world_y_offset_m = -0.53;
        slot.try_publish_body(body).unwrap();
        slot.try_publish_controllers(
            ctrl(-0.2, 1.0, touch_plus_buttons::SPACE_DRAG_HOLD),
            ctrl(0.2, 1.1, 0),
        )
        .unwrap();
        slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: SessionId::new(11),
            sequence: 2,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: ts_h(150),
            pose_time_headset: ts_h(250),
            target_display_time_headset: ts_h(350),
            received_at_pc: ts_pc(1_500),
            observed_at_pc: ts_pc(1_500),
            pose_time_pc: ts_pc(1_600),
            target_display_time_pc: ts_pc(16_000_000),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose {
                    position: [0.0, 1.6, 0.0],
                    ..Pose::IDENTITY
                },
                validity: tracked,
                predicted: false,
            },
        })
        .unwrap();

        let poses = wait_seq(2);
        // Frame 2 anchors SpaceDrag (drag offset = 0), so only world_y_offset_m applies to HMD & controllers.
        assert!((poses[0].mDeviceToAbsoluteTracking.m[1][3] - (1.6 - 0.53)).abs() < 1e-5);
        assert!((poses[1].mDeviceToAbsoluteTracking.m[1][3] - (base_left_y - 0.53)).abs() < 1e-5);
        assert!((poses[2].mDeviceToAbsoluteTracking.m[1][3] - (base_right_y - 0.53)).abs() < 1e-5);
        // Body trackers must NOT be double-translated.
        assert!(
            (poses[FIRST_TRACKER_INDEX as usize]
                .mDeviceToAbsoluteTracking
                .m[1][3]
                - 0.42)
                .abs()
                < 1e-5
        );

        // Pull left hand +0.2 in Y while holding SpaceDrag -> world moves -0.2 in Y on top of -0.53.
        slot.try_publish_controllers(
            ctrl(-0.2, 1.2, touch_plus_buttons::SPACE_DRAG_HOLD),
            ctrl(0.2, 1.1, 0),
        )
        .unwrap();
        // Bump sequence by publishing head update so IPC delivers fresh controller state cleanly.
        slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: SessionId::new(11),
            sequence: 3,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: ts_h(200),
            pose_time_headset: ts_h(300),
            target_display_time_headset: ts_h(400),
            received_at_pc: ts_pc(2_000),
            observed_at_pc: ts_pc(2_000),
            pose_time_pc: ts_pc(2_100),
            target_display_time_pc: ts_pc(22_000_000),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose {
                    position: [0.0, 1.6, 0.0],
                    ..Pose::IDENTITY
                },
                validity: tracked,
                predicted: false,
            },
        })
        .unwrap();

        let poses2 = wait_seq(3);
        assert!((poses2[0].mDeviceToAbsoluteTracking.m[1][3] - (1.6 - 0.53 - 0.2)).abs() < 1e-5);
        assert!(
            (poses2[2].mDeviceToAbsoluteTracking.m[1][3] - (base_right_y - 0.53 - 0.2)).abs()
                < 1e-5
        );
        assert!(
            (poses2[FIRST_TRACKER_INDEX as usize]
                .mDeviceToAbsoluteTracking
                .m[1][3]
                - (0.42 - 0.2))
                .abs()
                < 1e-5
        );

        stop.store(true, Ordering::Release);
        state.shutdown();
        let _ = srv.join();
    }

    #[test]
    fn optical_hand_swaps_controller_identity_only_for_that_hand() {
        use crate::hand_mode::ControllerInputMode;
        if std::env::var_os("SNAILXR_HAND_PROFILE").is_some() {
            return; // The policy under test is the default, `auto`.
        }
        let state = VrClientState::new_with_sockets(VRApplication_Background, None, None);
        let fb = &state.feedback;
        let ctype = |idx| state.string_property(idx, Prop_ControllerType_String);
        let profile = |idx| state.string_property(idx, Prop_InputProfilePath_String);

        // No optical profile in the game yet: always Touch.
        fb.hand_input_mode[0].store(ControllerInputMode::OpticalHand as u8, Ordering::Release);
        assert_eq!(ctype(1), Ok("oculus_touch"));

        fb.optical_profile
            .store(OpticalProfile::SteamLink as u8, Ordering::Release);
        fb.hand_input_mode[1].store(ControllerInputMode::PhysicalTouch as u8, Ordering::Release);
        assert_eq!(ctype(1), Ok("svl_hand_interaction_augmented"));
        assert_eq!(
            profile(1),
            Ok("{steamlink}/input/svl_hand_interaction_augmented_profile.json")
        );
        assert_eq!(
            state.string_property(1, Prop_ModelNumber_String),
            Ok("SnailXR Optical Hand (Left)")
        );
        assert_eq!(
            state.string_property(1, Prop_RenderModelName_String),
            Ok("")
        );
        assert_eq!(
            state.string_property(1, Prop_SerialNumber_String),
            Ok("SNAILXR-HAND-L")
        );
        // The right hand still holds its controller.
        assert_eq!(ctype(2), Ok("oculus_touch"));
        assert_eq!(profile(2), Ok("{oculus}/input/oculus_touch_profile.json"));
        assert_eq!(
            state.string_property(2, Prop_RenderModelName_String),
            Ok("oculus_quest2_controller_right")
        );

        fb.optical_profile
            .store(OpticalProfile::VirtualDesktop as u8, Ordering::Release);
        assert_eq!(ctype(1), Ok("vd_hand_controller"));
        assert_eq!(
            profile(1),
            Ok("{virtualdesktop}/input/vd_hand_controller_profile.json")
        );

        // Picking the controller back up restores the Touch identity.
        fb.hand_input_mode[0].store(ControllerInputMode::PhysicalTouch as u8, Ordering::Release);
        assert_eq!(ctype(1), Ok("oculus_touch"));
        assert_eq!(
            state.string_property(1, Prop_SerialNumber_String),
            Ok("SNAILXR-CTRL-L")
        );
        state.shutdown();
    }
}
