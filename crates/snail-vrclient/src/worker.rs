//! Nonblocking background IPC workers for Canal A (`PoseV2Client`) and Canal B (`FrameIpcClient`).
//! OpenVR callbacks only read atomics / `try_lock` cached state and enqueue via `try_send`.
//!
//! Canal A is spoken in v3 (v2 + body trackers) when the server supports it.
//! A server that predates v3 closes the connection on the first v3 request;
//! the worker then reconnects in v2 and the body trackers stay absent.

use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::HeadsetOptics;
use snail_local_ipc::{
    BodySnapshot, CompositorVisualsMsg, FrameIpcClient, FrameServerMessage, HandPoseSnapshot,
    HapticPulseCmd, InvalidationReason, JitterMode, OverlayLayerMsg, PoseCursor, PoseReplyState,
    PoseV2Client, PoseV2Reply, PoseV3Reply, PoseV4Reply, PoseV5Reply, RegisterImageMsg,
    ServerFrameFeedbackMsg, ServerOpticsMsg, ServerPacingMsg, SubmitEyeMsg, UnregisterImageMsg,
    UploadRawImageMsg,
};
use snail_runtime::{DynamicRenderTargetSink, RenderTargetGeometry, RenderTimingFeedback};

use crate::abi::{
    VREvent_Data_t, VREvent_Input_BindingsLoaded, VREvent_IpdChanged,
    VREvent_SteamVRSectionSettingChanged, VREvent_TrackedDeviceActivated,
    VREvent_TrackedDeviceDeactivated, VREvent_TrackedDeviceUserInteractionEnded,
    VREvent_TrackedDeviceUserInteractionStarted, VREvent_t, K_TRACKED_DEVICE_INDEX_HMD,
};
use crate::frame_replay::FrameReplay;
use crate::hand_mode::{
    classify, transition_events, ControllerInputMode, HandProfilePolicy, ModeDebouncer,
    OpticalProfile,
};

const MAX_HAPTIC_QUEUE: usize = 16;
const MAX_FRAME_QUEUE: usize = 24;
pub(crate) const MAX_EVENT_QUEUE: usize = 64;
const POSE_AFK_DELAY: Duration = Duration::from_secs(4);
const BODY_WAKE_GRACE: Duration = Duration::from_secs(2);

pub(crate) fn push_event_bounded(events: &Mutex<VecDeque<VREvent_t>>, evt: VREvent_t) {
    if let Ok(mut q) = events.lock() {
        if q.len() >= MAX_EVENT_QUEUE {
            q.pop_front();
        }
        q.push_back(evt);
    }
}

pub(crate) fn push_section_setting_changed(events: &Mutex<VecDeque<VREvent_t>>) {
    push_event_bounded(
        events,
        VREvent_t {
            eventType: VREvent_SteamVRSectionSettingChanged as u32,
            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
            eventAgeSeconds: 0.0,
            data: VREvent_Data_t::default(),
        },
    );
}

pub(crate) fn push_ipd_changed(events: &Mutex<VecDeque<VREvent_t>>, ipd_meters: f32) {
    let mut raw = [0u8; 48];
    raw[..4].copy_from_slice(&ipd_meters.to_le_bytes());
    push_event_bounded(
        events,
        VREvent_t {
            eventType: VREvent_IpdChanged as u32,
            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
            eventAgeSeconds: 0.0,
            data: VREvent_Data_t { raw },
        },
    );
}

#[derive(Clone, Copy, Debug)]
pub struct FadeRamp {
    pub start_rgba: [f32; 4],
    pub target_rgba: [f32; 4],
    pub started_at: Instant,
    pub duration_s: f32,
}

impl Default for FadeRamp {
    fn default() -> Self {
        Self {
            start_rgba: [0.0; 4],
            target_rgba: [0.0; 4],
            started_at: Instant::now(),
            duration_s: 0.0,
        }
    }
}

impl FadeRamp {
    pub fn eval(self) -> [f32; 4] {
        if self.duration_s <= 0.0001 {
            return self.target_rgba;
        }
        let t = (self.started_at.elapsed().as_secs_f32() / self.duration_s).clamp(0.0, 1.0);
        std::array::from_fn(|i| self.start_rgba[i] + (self.target_rgba[i] - self.start_rgba[i]) * t)
    }

    pub fn set_target(&mut self, target: [f32; 4], seconds: f32) {
        self.start_rgba = self.eval();
        self.target_rgba = target.map(|c| {
            if c.is_finite() {
                c.clamp(0.0, 1.0)
            } else {
                0.0
            }
        });
        self.started_at = Instant::now();
        self.duration_s = if seconds.is_finite() {
            seconds.max(0.0)
        } else {
            0.0
        };
    }

    pub fn is_animating(self) -> bool {
        self.duration_s > 0.0001 && self.started_at.elapsed().as_secs_f32() < self.duration_s
    }
}

#[derive(Default)]
pub struct CompositorVisualSync {
    pub scene_fade: FadeRamp,
    pub bg_fade: FadeRamp,
    pub grid_fade: FadeRamp,
    pub skybox_count: u8,
    pub skybox_image_ids: [u64; 6],
    pub rendering_suspended: bool,
    last_sent: Option<CompositorVisualsMsg>,
    last_sent_at: Option<Instant>,
}

impl CompositorVisualSync {
    pub fn snapshot_msg(&self) -> CompositorVisualsMsg {
        CompositorVisualsMsg {
            skybox_count: self.skybox_count,
            rendering_suspended: self.rendering_suspended,
            scene_fade_rgba: self.scene_fade.eval(),
            bg_fade_rgba: self.bg_fade.eval(),
            grid_alpha: self.grid_fade.eval()[0].clamp(0.0, 1.0),
            skybox_image_ids: self.skybox_image_ids,
        }
    }

    /// Makes the next poll send the current visuals even if unchanged.
    pub fn forget_sent(&mut self) {
        self.last_sent = None;
        self.last_sent_at = None;
    }

    pub fn poll_update(&mut self, force: bool) -> Option<CompositorVisualsMsg> {
        let msg = self.snapshot_msg();
        let animating = self.scene_fade.is_animating()
            || self.bg_fade.is_animating()
            || self.grid_fade.is_animating();
        let interval_ok = self
            .last_sent_at
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(16));
        if force || self.last_sent != Some(msg) && (!animating || interval_ok) {
            self.last_sent = Some(msg);
            self.last_sent_at = Some(Instant::now());
            return Some(msg);
        }
        None
    }
}

/// Live atomics updated immediately on `ServerFrameFeedbackMsg` and read by `GetRecommendedRenderTargetSize`.
pub struct SharedRuntimeFeedback {
    pub base_eye_width: AtomicU32,
    pub base_eye_height: AtomicU32,
    pub eye_width: AtomicU32,
    pub eye_height: AtomicU32,
    pub sharpness_mille: AtomicU32,
    pub mip_lod_bias_mille: AtomicI32,
    pub refresh_millihz: AtomicU32,
    /// SSW pacing from the server: `WaitGetPoses` runs at refresh / this
    /// (1 = full rate, 2 = `locked_half`, RFC-0007 §4, more while the
    /// headset sleeps).
    pub pace_divisor: AtomicU8,
    /// Sub-pixel jitter mode requested by the server (or `SNAILXR_JITTER` env override).
    pub jitter_mode: AtomicU8,
    jitter_env_override: bool,
    pub config_revision: AtomicU32,
    pub hmd_connected: AtomicBool,
    /// `true` while the user is wearing the headset (false on off-head IR sensor or sleep timeout).
    pub hmd_on_head: AtomicBool,
    pub session_active: AtomicBool,
    pub dropped_late_frames: AtomicU64,
    pub last_render_work_ns: AtomicU64,
    pub last_deadline_missed: AtomicBool,
    pub ipd_milli_tenths: AtomicU32, // 640 = 64.0 mm (0.064 m)
    left_fov_bits: [AtomicU32; 4],
    right_fov_bits: [AtomicU32; 4],
    ipd_env_override: bool,
    left_fov_env_override: bool,
    right_fov_env_override: bool,
    pub optics_ready: AtomicBool,
    pub visuals: Mutex<CompositorVisualSync>,
    /// Body tracker roles ever activated in this process (bit `role - 1`).
    /// Like SteamVR, a tracker keeps its class once it has existed.
    pub body_trackers_seen: AtomicU32,
    /// Debounced [`ControllerInputMode`] of the left and right hand, written by the pose worker
    /// before it announces a change.
    pub hand_input_mode: [AtomicU8; 2],
    /// [`crate::hand_mode::OpticalProfile`] declared by the loaded action manifest (0 = none).
    pub optical_profile: AtomicU8,
    /// Reflex-1 Phase Sync enabled flag (controlled by `ServerPacingMsg` or `SNAILXR_PHASE_SYNC`).
    pub phase_sync_enabled: AtomicBool,
    phase_sync_env_override: bool,
    /// Recent time the headset picked a frame, in PC monotonic ns (`0` = none).
    pub vsync_anchor_pc_ns: AtomicU64,
    /// Measured time from submit to a decoded frame on the headset in ns (`0` = unmeasured).
    pub pipeline_tail_ns: AtomicU64,
    /// Clock-mapping uncertainty bound in ns.
    pub mapping_uncertainty_ns: AtomicU32,
    /// Safety margin override in ns (`0` = pacer default).
    pub safety_margin_ns: AtomicU32,
}

impl SharedRuntimeFeedback {
    pub fn hand_input_modes(&self) -> [ControllerInputMode; 2] {
        [0, 1]
            .map(|i| ControllerInputMode::from_u8(self.hand_input_mode[i].load(Ordering::Acquire)))
    }

    pub fn optical_profile(&self) -> Option<OpticalProfile> {
        OpticalProfile::from_u8(self.optical_profile.load(Ordering::Acquire))
    }
}

impl Default for SharedRuntimeFeedback {
    fn default() -> Self {
        let w = env_u32("SNAILXR_EYE_WIDTH", 1440).max(64);
        let h = env_u32("SNAILXR_EYE_HEIGHT", 1584).max(64);
        let hz = env_u32("SNAILXR_REFRESH_MILLIHZ", 90_000).clamp(60_000, 120_000);
        let (ipd_tenths, ipd_env_override) = env_ipd_tenths(640);
        let defaults = HeadsetOptics::QUEST_3S_DEFAULT;
        let (left_fov, left_fov_env_override) = env_fov4("SNAILXR_FOV_LEFT", defaults.left_fov_rad);
        let (right_fov, right_fov_env_override) =
            env_fov4("SNAILXR_FOV_RIGHT", defaults.right_fov_rad);
        let (jitter_mode, jitter_env_override) = match std::env::var("SNAILXR_JITTER")
            .ok()
            .and_then(|raw| JitterMode::parse(&raw))
        {
            Some(mode) => (mode, true),
            None => (JitterMode::Off, false),
        };
        let (phase_sync_enabled, phase_sync_env_override) =
            match std::env::var("SNAILXR_PHASE_SYNC")
                .ok()
                .map(|raw| raw.trim().to_ascii_lowercase())
                .as_deref()
            {
                Some("0" | "false" | "off") => (false, true),
                Some("1" | "true" | "on") => (true, true),
                _ => (false, false),
            };
        Self {
            base_eye_width: AtomicU32::new(w),
            base_eye_height: AtomicU32::new(h),
            eye_width: AtomicU32::new(w),
            eye_height: AtomicU32::new(h),
            sharpness_mille: AtomicU32::new(0),
            mip_lod_bias_mille: AtomicI32::new(0),
            refresh_millihz: AtomicU32::new(hz),
            pace_divisor: AtomicU8::new(1),
            jitter_mode: AtomicU8::new(jitter_mode as u8),
            jitter_env_override,
            config_revision: AtomicU32::new(1),
            hmd_connected: AtomicBool::new(true),
            hmd_on_head: AtomicBool::new(true),
            session_active: AtomicBool::new(false),
            dropped_late_frames: AtomicU64::new(0),
            last_render_work_ns: AtomicU64::new(0),
            last_deadline_missed: AtomicBool::new(false),
            ipd_milli_tenths: AtomicU32::new(ipd_tenths),
            left_fov_bits: left_fov.map(|v| AtomicU32::new(v.to_bits())),
            right_fov_bits: right_fov.map(|v| AtomicU32::new(v.to_bits())),
            ipd_env_override,
            left_fov_env_override,
            right_fov_env_override,
            optics_ready: AtomicBool::new(false),
            visuals: Mutex::new(CompositorVisualSync::default()),
            body_trackers_seen: AtomicU32::new(0),
            hand_input_mode: [AtomicU8::new(0), AtomicU8::new(0)],
            optical_profile: AtomicU8::new(0),
            phase_sync_enabled: AtomicBool::new(phase_sync_enabled),
            phase_sync_env_override,
            vsync_anchor_pc_ns: AtomicU64::new(0),
            pipeline_tail_ns: AtomicU64::new(0),
            mapping_uncertainty_ns: AtomicU32::new(0),
            safety_margin_ns: AtomicU32::new(0),
        }
    }
}

impl SharedRuntimeFeedback {
    /// Applies nonblocking server feedback, returning `true` when recommended eye size changed.
    pub fn apply_feedback(&self, fb: ServerFrameFeedbackMsg) -> bool {
        let prev_rev = self
            .config_revision
            .swap(fb.config_revision, Ordering::AcqRel);
        let prev_w = self
            .eye_width
            .swap(fb.recommended_eye_width, Ordering::AcqRel);
        let prev_h = self
            .eye_height
            .swap(fb.recommended_eye_height, Ordering::AcqRel);
        if fb.config_revision != prev_rev {
            self.base_eye_width
                .store(fb.recommended_eye_width, Ordering::Release);
            self.base_eye_height
                .store(fb.recommended_eye_height, Ordering::Release);
        }
        self.sharpness_mille
            .store(u32::from(fb.sharpness_mille), Ordering::Release);
        self.mip_lod_bias_mille
            .store(i32::from(fb.mip_lod_bias_mille), Ordering::Release);
        self.refresh_millihz
            .store(fb.active_refresh_millihz, Ordering::Release);
        let divisor = fb.effective_pace_divisor();
        if self.pace_divisor.swap(divisor, Ordering::AcqRel) != divisor {
            eprintln!(
                "[snail-vrclient] pacing: game at 1/{divisor} of the display rate{}",
                match divisor {
                    1 => "",
                    2 => " (locked_half)",
                    _ => " (sleep mode)",
                }
            );
        }
        self.dropped_late_frames
            .store(fb.dropped_late_frames, Ordering::Release);
        if !self.jitter_env_override {
            let next = fb.jitter_mode as u8;
            let prev = self.jitter_mode.swap(next, Ordering::AcqRel);
            if prev != next {
                let prev_mode = JitterMode::from_u8(prev).unwrap_or(JitterMode::Off);
                eprintln!(
                    "[snail-vrclient] jitter mode: {} -> {}",
                    prev_mode.as_str(),
                    fb.jitter_mode.as_str()
                );
            }
        }
        prev_w != fb.recommended_eye_width || prev_h != fb.recommended_eye_height
    }

    pub fn jitter_mode(&self) -> JitterMode {
        JitterMode::from_u8(self.jitter_mode.load(Ordering::Acquire)).unwrap_or(JitterMode::Off)
    }

    pub fn record_render_timing(&self, work_ns: u64, deadline_missed: bool) {
        self.last_render_work_ns.store(work_ns, Ordering::Release);
        self.last_deadline_missed
            .store(deadline_missed, Ordering::Release);
    }

    pub fn recommended_eye_size(&self) -> (u32, u32) {
        (
            self.eye_width.load(Ordering::Acquire),
            self.eye_height.load(Ordering::Acquire),
        )
    }

    pub fn refresh_hz(&self) -> f32 {
        self.refresh_millihz.load(Ordering::Acquire) as f32 / 1000.0
    }

    /// Display refreshes per game frame (1, 2 in `locked_half`, more while the headset
    /// sleeps).
    pub fn pace_divisor(&self) -> u32 {
        u32::from(self.pace_divisor.load(Ordering::Acquire).max(1))
    }

    /// Applies live Reflex-1 Phase Sync pacing inputs from `snail-server`.
    pub fn apply_pacing(&self, msg: ServerPacingMsg) {
        if !msg.is_well_formed() {
            return;
        }
        if !self.phase_sync_env_override {
            self.phase_sync_enabled
                .store(msg.phase_sync_enabled, Ordering::Release);
        }
        self.vsync_anchor_pc_ns
            .store(msg.vsync_anchor_pc_ns, Ordering::Release);
        if msg.pipeline_tail_ns > 0 {
            self.pipeline_tail_ns
                .store(msg.pipeline_tail_ns, Ordering::Release);
        }
        self.mapping_uncertainty_ns
            .store(msg.mapping_uncertainty_ns, Ordering::Release);
        self.safety_margin_ns
            .store(msg.safety_margin_ns, Ordering::Release);
    }

    /// Returns `(phase_sync_enabled, vsync_anchor_pc_ns, pipeline_tail_ns,
    /// mapping_uncertainty_ns, safety_margin_ns)`.
    pub fn phase_sync_state(&self) -> (bool, Option<u64>, u64, u64, u64) {
        let enabled = self.phase_sync_enabled.load(Ordering::Acquire);
        let anchor = self.vsync_anchor_pc_ns.load(Ordering::Acquire);
        let tail = self.pipeline_tail_ns.load(Ordering::Acquire);
        let unc = u64::from(self.mapping_uncertainty_ns.load(Ordering::Acquire));
        let margin = u64::from(self.safety_margin_ns.load(Ordering::Acquire));
        (enabled, (anchor > 0).then_some(anchor), tail, unc, margin)
    }

    pub fn ipd_meters(&self) -> f32 {
        self.ipd_milli_tenths.load(Ordering::Acquire) as f32 * 0.0001
    }

    /// Current OpenXR per-eye FOV in radians (`[left, right, up, down]`).
    pub fn eye_fov_rad(&self, eye_idx: usize) -> [f32; 4] {
        let src = if eye_idx == 0 {
            &self.left_fov_bits
        } else {
            &self.right_fov_bits
        };
        std::array::from_fn(|i| f32::from_bits(src[i].load(Ordering::Acquire)))
    }

    /// Applies live headset optics from `snail-server`, returning `true` when IPD or FOV changed.
    pub fn apply_optics(&self, msg: ServerOpticsMsg) -> bool {
        if !msg.is_well_formed() {
            return false;
        }
        let mut changed = false;
        if !self.ipd_env_override {
            let tenths = (msg.optics.ipd_meters * 10_000.0).round() as u32;
            let prev = self.ipd_milli_tenths.swap(tenths, Ordering::AcqRel);
            if prev != tenths {
                changed = true;
            }
        }
        if !self.left_fov_env_override {
            for i in 0..4 {
                let bits = msg.optics.left_fov_rad[i].to_bits();
                let prev = self.left_fov_bits[i].swap(bits, Ordering::AcqRel);
                if (f32::from_bits(prev) - msg.optics.left_fov_rad[i]).abs() > 0.0005 {
                    changed = true;
                }
            }
        }
        if !self.right_fov_env_override {
            for i in 0..4 {
                let bits = msg.optics.right_fov_rad[i].to_bits();
                let prev = self.right_fov_bits[i].swap(bits, Ordering::AcqRel);
                if (f32::from_bits(prev) - msg.optics.right_fov_rad[i]).abs() > 0.0005 {
                    changed = true;
                }
            }
        }
        self.optics_ready.store(true, Ordering::Release);
        changed
    }
}

/// [`DynamicRenderTargetSink`] adapter backed directly by `snail-vrclient` atomics & events.
pub struct VrClientRenderTargetSink {
    feedback: Arc<SharedRuntimeFeedback>,
    events: Arc<Mutex<VecDeque<VREvent_t>>>,
}

impl VrClientRenderTargetSink {
    pub fn new(
        feedback: Arc<SharedRuntimeFeedback>,
        events: Arc<Mutex<VecDeque<VREvent_t>>>,
    ) -> Self {
        Self { feedback, events }
    }
}

impl DynamicRenderTargetSink for VrClientRenderTargetSink {
    fn base_render_size(&self) -> (u32, u32) {
        (
            self.feedback.base_eye_width.load(Ordering::Acquire),
            self.feedback.base_eye_height.load(Ordering::Acquire),
        )
    }

    fn apply_recommended_render_size(&mut self, geometry: RenderTargetGeometry) {
        self.feedback
            .base_eye_width
            .store(geometry.base_width.max(64), Ordering::Release);
        self.feedback
            .base_eye_height
            .store(geometry.base_height.max(64), Ordering::Release);
        let prev_w = self
            .feedback
            .eye_width
            .swap(geometry.target_width.max(64), Ordering::AcqRel);
        let prev_h = self
            .feedback
            .eye_height
            .swap(geometry.target_height.max(64), Ordering::AcqRel);
        self.feedback
            .sharpness_mille
            .store(u32::from(geometry.sharpness_mille), Ordering::Release);
        self.feedback
            .mip_lod_bias_mille
            .store(i32::from(geometry.mip_lod_bias_mille), Ordering::Release);
        if prev_w != geometry.target_width || prev_h != geometry.target_height {
            push_section_setting_changed(&self.events);
        }
    }

    fn poll_render_timing(&mut self) -> Option<RenderTimingFeedback> {
        let work_ns = self.feedback.last_render_work_ns.load(Ordering::Acquire);
        if work_ns == 0 {
            return None;
        }
        Some(RenderTimingFeedback {
            gpu_render_ns: Some(work_ns),
            cpu_submit_ns: None,
            encode_ns: 0,
            deadline_missed: self.feedback.last_deadline_missed.load(Ordering::Acquire),
        })
    }
}

pub enum FrameWorkItem {
    RegisterImage {
        msg: RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    },
    UnregisterImage(UnregisterImageMsg),
    SubmitEye {
        msg: SubmitEyeMsg,
        acquire_sync_fd: Option<OwnedFd>,
    },
    UploadRawImage {
        msg: UploadRawImageMsg,
        rgba_fd: OwnedFd,
    },
    OverlayLayer(OverlayLayerMsg),
    CompositorVisuals(CompositorVisualsMsg),
}

#[derive(Default)]
struct FrameQueue {
    items: VecDeque<FrameWorkItem>,
    droppable_len: usize,
    closed: bool,
    replay: FrameReplay,
}

fn is_control(item: &FrameWorkItem) -> bool {
    matches!(
        item,
        FrameWorkItem::RegisterImage { .. } | FrameWorkItem::UnregisterImage(_)
    )
}

impl FrameQueue {
    fn enqueue(&mut self, item: FrameWorkItem) -> bool {
        if self.closed {
            return false;
        }
        self.replay.observe(&item);
        match item {
            FrameWorkItem::RegisterImage { .. } => {
                self.items.push_back(item);
                true
            }
            FrameWorkItem::UnregisterImage(unreg) => {
                let has_unsent_register = self.items.iter().any(|existing| {
                    matches!(
                        existing,
                        FrameWorkItem::RegisterImage { msg, .. } if msg.image_id == unreg.image_id
                    )
                });
                if has_unsent_register {
                    // Cancel the unsent RegisterImage and any queued SubmitEye referencing it so
                    // the DMA-BUF FD is released immediately without a round-trip.
                    self.items.retain(|existing| match existing {
                        FrameWorkItem::RegisterImage { msg, .. } => msg.image_id != unreg.image_id,
                        FrameWorkItem::SubmitEye { msg, .. } => msg.image_id != unreg.image_id,
                        _ => true,
                    });
                    self.droppable_len = self.items.iter().filter(|i| !is_control(i)).count();
                } else {
                    self.items.push_back(FrameWorkItem::UnregisterImage(unreg));
                }
                true
            }
            other => {
                if self.droppable_len >= MAX_FRAME_QUEUE {
                    return false;
                }
                self.items.push_back(other);
                self.droppable_len += 1;
                true
            }
        }
    }

    fn pop_front(&mut self) -> Option<FrameWorkItem> {
        let item = self.items.pop_front()?;
        if !is_control(&item) {
            self.droppable_len = self.droppable_len.saturating_sub(1);
        }
        Some(item)
    }

    fn drop_droppable(&mut self) {
        self.items.retain(is_control);
        self.droppable_len = 0;
    }

    /// Forgets everything, including what a reconnect would resend. Used when
    /// Canal B is switched off: the images behind it are released with it.
    fn clear(&mut self) {
        self.items.clear();
        self.droppable_len = 0;
        self.replay.clear();
    }

    /// Restarts the queue for a new connection: first everything the server
    /// has to know, then the queued eyes that can still be composed. Other
    /// queued items are already part of the replay or describe the old server.
    fn rewind_for_new_connection(&mut self) {
        let queued = std::mem::take(&mut self.items);
        self.items.extend(self.replay.items());
        self.items.extend(queued.into_iter().filter(|item| {
            matches!(
                item,
                FrameWorkItem::SubmitEye { msg, .. } if self.replay.contains(msg.image_id)
            )
        }));
        self.droppable_len = self.items.iter().filter(|i| !is_control(i)).count();
    }
}

pub struct IpcWorkers {
    stop: Arc<AtomicBool>,
    frame_enabled: Arc<AtomicBool>,
    latest_pose: Arc<Mutex<Option<PoseV5Reply>>>,
    haptic_tx: mpsc::SyncSender<HapticPulseCmd>,
    /// Single FIFO queue shared with the frame worker so `RegisterImage` / `UnregisterImage`
    /// preserve exact order relative to `SubmitEye` and wake the worker immediately.
    frame_queue: Arc<(Mutex<FrameQueue>, Condvar)>,
    pub feedback: Arc<SharedRuntimeFeedback>,
    pose_thread: Option<JoinHandle<()>>,
    frame_thread: Option<JoinHandle<()>>,
}

impl IpcWorkers {
    pub fn start(
        pose_socket: Option<PathBuf>,
        frame_socket: Option<PathBuf>,
        frame_enabled: bool,
        feedback: Arc<SharedRuntimeFeedback>,
        events: Arc<Mutex<VecDeque<VREvent_t>>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let frame_enabled = Arc::new(AtomicBool::new(frame_enabled));
        let latest_pose = Arc::new(Mutex::new(None));
        let (haptic_tx, haptic_rx) = mpsc::sync_channel(MAX_HAPTIC_QUEUE);
        let frame_queue = Arc::new((Mutex::new(FrameQueue::default()), Condvar::new()));

        let pose_thread = {
            let stop = stop.clone();
            let latest = latest_pose.clone();
            let fb = feedback.clone();
            let ev = events.clone();
            thread::Builder::new()
                .name("snail-vrclient-pose".into())
                .spawn(move || run_pose_worker(pose_socket, stop, latest, haptic_rx, fb, ev))
                .ok()
        };

        let has_frame_socket = frame_socket.is_some();
        let frame_thread = {
            let stop = stop.clone();
            let frame_enabled = frame_enabled.clone();
            let queue = frame_queue.clone();
            let fb = feedback.clone();
            let ev = events;
            thread::Builder::new()
                .name("snail-vrclient-frame".into())
                .spawn(move || run_frame_worker(frame_socket, stop, frame_enabled, queue, fb, ev))
                .ok()
        };

        // Wait briefly so initial GetProjectionMatrix/GetEyeToHeadTransform during VR_Init
        // already sees the connected headset's measured IPD and per-eye FOV.
        if has_frame_socket {
            let deadline = Instant::now() + Duration::from_millis(80);
            while !feedback.optics_ready.load(Ordering::Acquire) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(2));
            }
        }

        Self {
            stop,
            frame_enabled,
            latest_pose,
            haptic_tx,
            frame_queue,
            feedback,
            pose_thread,
            frame_thread,
        }
    }

    pub fn is_frame_enabled(&self) -> bool {
        self.frame_enabled.load(Ordering::Acquire)
    }

    /// Enables or disables the Canal B (`frame.sock`) connection for this runtime instance.
    /// Non-scene applications (`VRApplication_Background`, `Utility`, etc.) must not open
    /// `frame.sock` because `snail-server` switches out of desktop streaming on accept.
    pub fn set_frame_enabled(&self, enabled: bool) {
        let (lock, cvar) = &*self.frame_queue;
        let was_enabled = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            let was = self.frame_enabled.swap(enabled, Ordering::AcqRel);
            if was && !enabled {
                q.clear();
            }
            was
        };
        if was_enabled != enabled {
            cvar.notify_all();
        }
    }

    /// Latest reply; `body`, `hands`, and `space_drag_scale` fall back cleanly when the server speaks older Canal A versions.
    pub fn latest_pose_snapshot(&self) -> Option<PoseV5Reply> {
        self.latest_pose.lock().ok().and_then(|g| *g)
    }

    pub fn enqueue_haptic(&self, cmd: HapticPulseCmd) {
        let _ = self.haptic_tx.try_send(cmd);
    }

    /// Frame items (`SubmitEye`, overlays, visuals, raw uploads) are droppable when the queue
    /// is full and return `false`. `RegisterImage` / `UnregisterImage` are never dropped (`true`
    /// unless the worker is shutting down or Canal B is disabled for a non-scene app).
    pub fn enqueue_frame(&self, item: FrameWorkItem) -> bool {
        if !self.frame_enabled.load(Ordering::Acquire) {
            return false;
        }
        let (lock, cvar) = &*self.frame_queue;
        let Ok(mut q) = lock.lock() else {
            return false;
        };
        if !self.frame_enabled.load(Ordering::Acquire) {
            return false;
        }
        let ok = q.enqueue(item);
        if ok {
            cvar.notify_one();
        }
        ok
    }

    pub fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        {
            let (lock, cvar) = &*self.frame_queue;
            if let Ok(mut q) = lock.lock() {
                q.closed = true;
            }
            cvar.notify_all();
        }
        if let Some(h) = self.pose_thread.take() {
            let _ = h.join();
        }
        if let Some(h) = self.frame_thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for IpcWorkers {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_pose_worker(
    socket: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<PoseV5Reply>>>,
    haptic_rx: mpsc::Receiver<HapticPulseCmd>,
    feedback: Arc<SharedRuntimeFeedback>,
    events: Arc<Mutex<VecDeque<VREvent_t>>>,
) {
    let Some(path) = socket else {
        while !stop.load(Ordering::Acquire) {
            while haptic_rx.try_recv().is_ok() {}
            thread::sleep(Duration::from_millis(10));
        }
        return;
    };

    let mut client: Option<PoseV2Client> = None;
    let mut cursor = PoseCursor::EMPTY;
    let mut next_connect = Instant::now();
    let log_enabled = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");
    let mut logged_connect_err = false;
    let mut logged_first_updated = false;
    let mut logged_invalidated = false;
    let mut hand_modes = ModeDebouncer::default();
    let hand_policy = HandProfilePolicy::from_env();
    // v5 unless disabled; probed again on every reconnect so an upgraded
    // server is picked up without restarting the game.
    let v3_wanted = v3_enabled();
    let v4_wanted = v4_enabled();
    let initial_proto = if v3_wanted && v4_wanted {
        PoseProto::V5
    } else if v3_wanted {
        PoseProto::V3
    } else {
        PoseProto::V2
    };
    let mut probe_proto = initial_proto;
    let mut conn_proto = initial_proto;
    let mut conn_answered = false;
    let mut prev_tracker_mask = 0_u32;
    let mut had_live_pose = false;
    let mut last_live_at: Option<Instant> = None;
    let mut was_on_head = true;
    let mut prev_live = false;
    let mut body_wake_until: Option<Instant> = None;

    while !stop.load(Ordering::Acquire) {
        if client.is_none() {
            if Instant::now() >= next_connect {
                match PoseV2Client::connect_timeout(&path, Duration::from_millis(50)) {
                    Ok(c) => {
                        if log_enabled {
                            eprintln!(
                                "[snail-vrclient] connected pose IPC ({}): {}",
                                probe_proto.label(),
                                path.display()
                            );
                        }
                        client = Some(c);
                        cursor = PoseCursor::EMPTY;
                        conn_proto = probe_proto;
                        conn_answered = false;
                        logged_connect_err = false;
                        logged_first_updated = false;
                        logged_invalidated = false;
                        feedback.session_active.store(true, Ordering::Release);
                    }
                    Err(err) => {
                        if log_enabled && !logged_connect_err {
                            eprintln!(
                                "[snail-vrclient] pose IPC connect retry ({}): {err}",
                                path.display()
                            );
                            logged_connect_err = true;
                        }
                        next_connect = Instant::now() + Duration::from_millis(50);
                    }
                }
            } else {
                while haptic_rx.try_recv().is_ok() {}
                thread::sleep(Duration::from_millis(5));
                continue;
            }
        }

        let Some(ref mut c) = client else { continue };

        let mut pending_haptics = VecDeque::with_capacity(4);
        while let Ok(cmd) = haptic_rx.try_recv() {
            pending_haptics.push_back(cmd);
        }

        let io_res = exchange(c, conn_proto, cursor, pending_haptics.pop_front());

        match io_res {
            Ok(reply) => {
                conn_answered = true;
                if matches!(reply.v4.v3.v2.head.state, PoseReplyState::Busy) {
                    // Transient server slot contention: retain last valid pose and session state
                    // instead of clobbering `latest` with an invalid identity frame.
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                cursor = cursor.after(reply.v4.v3.v2.head);
                if log_enabled {
                    match reply.v4.v3.v2.head.state {
                        PoseReplyState::Updated(u) => {
                            logged_invalidated = false;
                            if !logged_first_updated {
                                eprintln!(
                                    "[snail-vrclient] pose IPC first Updated seq={} pos={:?} ori={:?} left={} right={} trackers={} hands=[{},{}]",
                                    u.sequence,
                                    u.head.pose.position,
                                    u.head.pose.orientation,
                                    reply.v4.v3.v2.left.connected,
                                    reply.v4.v3.v2.right.connected,
                                    reply.v4.v3.body.count,
                                    is_hand_tracked(reply.v4.hands.hands[0]),
                                    is_hand_tracked(reply.v4.hands.hands[1]),
                                );
                                logged_first_updated = true;
                            }
                        }
                        PoseReplyState::Unchanged(_) => {
                            logged_invalidated = false;
                        }
                        PoseReplyState::Invalidated(reason) => {
                            logged_first_updated = false;
                            if !logged_invalidated {
                                eprintln!("[snail-vrclient] pose IPC invalidated: {reason:?}");
                                logged_invalidated = true;
                            }
                        }
                        PoseReplyState::NoSample | PoseReplyState::Busy => {
                            logged_first_updated = false;
                        }
                    }
                }
                let live = matches!(
                    reply.v4.v3.v2.head.state,
                    PoseReplyState::Updated(_) | PoseReplyState::Unchanged(_)
                );
                feedback.session_active.store(live, Ordering::Release);
                feedback.hmd_connected.store(true, Ordering::Release);
                let now_on_head = if live {
                    had_live_pose = true;
                    let now = Instant::now();
                    last_live_at = Some(now);
                    if !prev_live && prev_tracker_mask != 0 {
                        body_wake_until = Some(now + BODY_WAKE_GRACE);
                    }
                    if crate::devices::tracker_mask(&reply.v4.v3.body) != 0 {
                        body_wake_until = None;
                    }
                    true
                } else {
                    body_wake_until = None;
                    !(matches!(
                        reply.v4.v3.v2.head.state,
                        PoseReplyState::Invalidated(InvalidationReason::UserAbsent)
                    ) || !was_on_head
                        || (had_live_pose
                            && last_live_at.is_some_and(|t| t.elapsed() >= POSE_AFK_DELAY)))
                };
                feedback.hmd_on_head.store(now_on_head, Ordering::Release);
                if now_on_head != was_on_head {
                    let event_type = if now_on_head {
                        VREvent_TrackedDeviceUserInteractionStarted as u32
                    } else {
                        VREvent_TrackedDeviceUserInteractionEnded as u32
                    };
                    push_event_bounded(
                        &events,
                        VREvent_t {
                            eventType: event_type,
                            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
                            eventAgeSeconds: 0.0,
                            data: VREvent_Data_t::default(),
                        },
                    );
                    was_on_head = now_on_head;
                }
                // Store the reply BEFORE emitting activation/deactivation events
                // so a game calling IsTrackedDeviceConnected or WaitGetPoses
                // inside its event handler sees the new hand/tracker immediately.
                let raw_modes = if live {
                    Some([
                        classify(&reply.v4.v3.v2.left, reply.v4.hands.hands[0]),
                        classify(&reply.v4.v3.v2.right, reply.v4.hands.hands[1]),
                    ])
                } else {
                    None
                };
                let body_snapshot = reply.v4.v3.body;
                if live {
                    let mask = crate::devices::tracker_mask(&body_snapshot);
                    if mask != 0 {
                        feedback.body_trackers_seen.fetch_or(mask, Ordering::AcqRel);
                    }
                }
                if let Ok(mut guard) = latest.lock() {
                    *guard = Some(reply);
                }
                if let Some(raw_modes) = raw_modes {
                    // A physical<->optical swap changes what the device is only when the game
                    // has an optical profile and the policy switches per hand.
                    let profile_swaps = hand_policy == HandProfilePolicy::Auto
                        && feedback.optical_profile().is_some();
                    for (i, prev, next) in hand_modes.update(raw_modes, Instant::now()) {
                        // Publish the new mode before the events so a game reading the
                        // controller type in its handler already sees the new profile.
                        feedback.hand_input_mode[i].store(next as u8, Ordering::Release);
                        if log_enabled {
                            eprintln!(
                                "[snail-vrclient] hand {} mode {prev:?} -> {next:?} (profile {})",
                                if i == 0 { "L" } else { "R" },
                                if profile_swaps { "switches" } else { "fixed" }
                            );
                        }
                        for &event_type in transition_events(prev, next, profile_swaps) {
                            push_event_bounded(
                                &events,
                                VREvent_t {
                                    eventType: event_type as u32,
                                    trackedDeviceIndex: if event_type
                                        == VREvent_Input_BindingsLoaded
                                    {
                                        K_TRACKED_DEVICE_INDEX_HMD
                                    } else {
                                        (i + 1) as u32
                                    },
                                    eventAgeSeconds: 0.0,
                                    data: VREvent_Data_t::default(),
                                },
                            );
                        }
                    }
                }
                // Trackers follow live replies only: while the headset is off-head,
                // asleep, or waking up, held trackers must not flap.
                if live {
                    let mask = crate::devices::tracker_mask(&body_snapshot);
                    let suppress_wake_drop = mask == 0
                        && prev_tracker_mask != 0
                        && body_wake_until.is_some_and(|until| Instant::now() < until);
                    if mask != prev_tracker_mask && !suppress_wake_drop {
                        if log_enabled {
                            eprintln!(
                                "[snail-vrclient] body trackers {} (mask 0x{mask:02x})",
                                mask.count_ones()
                            );
                        }
                        for (idx, on) in crate::devices::tracker_changes(prev_tracker_mask, mask) {
                            push_device_event(&events, idx, on);
                        }
                        prev_tracker_mask = mask;
                    }
                }
                prev_live = live;
            }
            Err(err) => {
                let fallback = if !conn_answered && closed_by_peer(&err) {
                    match conn_proto {
                        PoseProto::V5 => Some(PoseProto::V4),
                        PoseProto::V4 if v3_wanted => Some(PoseProto::V3),
                        PoseProto::V4 | PoseProto::V3 => Some(PoseProto::V2),
                        PoseProto::V2 => None,
                    }
                } else {
                    None
                };
                if let Some(next_proto) = fallback {
                    if log_enabled {
                        eprintln!(
                            "[snail-vrclient] server has no Canal A {} ({err}); falling back to {}",
                            conn_proto.label(),
                            next_proto.label(),
                        );
                    }
                    probe_proto = next_proto;
                    next_connect = Instant::now();
                } else {
                    if log_enabled {
                        eprintln!("[snail-vrclient] pose IPC disconnected: {err}");
                    }
                    probe_proto = initial_proto;
                    next_connect = Instant::now() + Duration::from_millis(25);
                }
                client = None;
                cursor = PoseCursor::EMPTY;
                feedback.session_active.store(false, Ordering::Release);
                prev_live = false;
                if had_live_pose
                    && was_on_head
                    && last_live_at.is_some_and(|t| t.elapsed() >= POSE_AFK_DELAY)
                {
                    feedback.hmd_on_head.store(false, Ordering::Release);
                    push_event_bounded(
                        &events,
                        VREvent_t {
                            eventType: VREvent_TrackedDeviceUserInteractionEnded as u32,
                            trackedDeviceIndex: K_TRACKED_DEVICE_INDEX_HMD,
                            eventAgeSeconds: 0.0,
                            data: VREvent_Data_t::default(),
                        },
                    );
                    was_on_head = false;
                }
            }
        }

        // Flush remaining burst haptics while socket is healthy.
        while let (Some(ref mut c), Some(cmd)) = (&mut client, pending_haptics.pop_front()) {
            if let Ok(reply) = exchange(c, conn_proto, cursor, Some(cmd)) {
                if !matches!(reply.v4.v3.v2.head.state, PoseReplyState::Busy) {
                    let live_haptic = matches!(
                        reply.v4.v3.v2.head.state,
                        PoseReplyState::Updated(_) | PoseReplyState::Unchanged(_)
                    );
                    let body_snapshot = reply.v4.v3.body;
                    if live_haptic {
                        let mask = crate::devices::tracker_mask(&body_snapshot);
                        if mask != 0 {
                            feedback.body_trackers_seen.fetch_or(mask, Ordering::AcqRel);
                            body_wake_until = None;
                        }
                    }
                    cursor = cursor.after(reply.v4.v3.v2.head);
                    if let Ok(mut guard) = latest.lock() {
                        *guard = Some(reply);
                    }
                    if live_haptic {
                        let mask = crate::devices::tracker_mask(&body_snapshot);
                        let suppress_wake_drop = mask == 0
                            && prev_tracker_mask != 0
                            && body_wake_until.is_some_and(|until| Instant::now() < until);
                        if mask != prev_tracker_mask && !suppress_wake_drop {
                            for (idx, on) in
                                crate::devices::tracker_changes(prev_tracker_mask, mask)
                            {
                                push_device_event(&events, idx, on);
                            }
                            prev_tracker_mask = mask;
                        }
                    }
                    prev_live = live_haptic;
                }
            } else {
                client = None;
                break;
            }
        }

        thread::sleep(Duration::from_millis(1));
    }
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PoseProto {
    V5,
    V4,
    V3,
    V2,
}

impl PoseProto {
    const fn label(self) -> &'static str {
        match self {
            Self::V5 => "v5",
            Self::V4 => "v4",
            Self::V3 => "v3",
            Self::V2 => "v2",
        }
    }
}

/// `SNAILXR_POSE_V3=0` forces Canal A v2 (no body trackers).
fn v3_enabled() -> bool {
    std::env::var("SNAILXR_POSE_V3").map_or(true, |v| v != "0")
}

/// `SNAILXR_POSE_V4=0` disables Canal A v4 (optical hand tracking).
fn v4_enabled() -> bool {
    std::env::var("SNAILXR_POSE_V4").map_or(true, |v| v != "0")
}

fn is_hand_tracked(hand: Option<snail_core::HandTrackingHand>) -> bool {
    hand.is_some_and(|h| (h.flags & snail_core::HAND_FLAG_TRACKED) != 0 && h.is_well_formed())
}

fn closed_by_peer(err: &std::io::Error) -> bool {
    matches!(
        err.kind(),
        std::io::ErrorKind::UnexpectedEof
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::BrokenPipe
    )
}

/// One Canal A exchange in the connection's version. Older replies carry
/// empty body/hands snapshots.
fn exchange(
    c: &mut PoseV2Client,
    proto: PoseProto,
    cursor: PoseCursor,
    haptic: Option<HapticPulseCmd>,
) -> std::io::Result<PoseV5Reply> {
    const TIMEOUT: Duration = Duration::from_millis(20);
    let lift_v4 = |v4: PoseV4Reply| PoseV5Reply {
        v4,
        space_drag_scale: snail_local_ipc::SPACE_DRAG_SCALE_MIN,
    };
    let lift_v3 = |v3: PoseV3Reply| {
        lift_v4(PoseV4Reply {
            v3,
            hands: HandPoseSnapshot::EMPTY,
        })
    };
    let lift_v2 = |v2: PoseV2Reply| {
        lift_v3(PoseV3Reply {
            v2,
            body: BodySnapshot::EMPTY,
        })
    };
    match (haptic, proto) {
        (Some(cmd), PoseProto::V5) => c.send_haptic_v5_timeout(cursor, cmd, TIMEOUT),
        (Some(cmd), PoseProto::V4) => c.send_haptic_v4_timeout(cursor, cmd, TIMEOUT).map(lift_v4),
        (Some(cmd), PoseProto::V3) => c.send_haptic_v3_timeout(cursor, cmd, TIMEOUT).map(lift_v3),
        (Some(cmd), PoseProto::V2) => c.send_haptic_timeout(cursor, cmd, TIMEOUT).map(lift_v2),
        (None, PoseProto::V5) => c.request_latest_v5_timeout(cursor, TIMEOUT),
        (None, PoseProto::V4) => c.request_latest_v4_timeout(cursor, TIMEOUT).map(lift_v4),
        (None, PoseProto::V3) => c.request_latest_v3_timeout(cursor, TIMEOUT).map(lift_v3),
        (None, PoseProto::V2) => c.request_latest_timeout(cursor, TIMEOUT).map(lift_v2),
    }
}

fn push_device_event(
    events: &Mutex<VecDeque<VREvent_t>>,
    idx: crate::abi::TrackedDeviceIndex_t,
    activated: bool,
) {
    push_event_bounded(
        events,
        VREvent_t {
            eventType: if activated {
                VREvent_TrackedDeviceActivated as u32
            } else {
                VREvent_TrackedDeviceDeactivated as u32
            },
            trackedDeviceIndex: idx,
            eventAgeSeconds: 0.0,
            data: VREvent_Data_t::default(),
        },
    );
}

fn run_frame_worker(
    socket: Option<PathBuf>,
    stop: Arc<AtomicBool>,
    frame_enabled: Arc<AtomicBool>,
    queue: Arc<(Mutex<FrameQueue>, Condvar)>,
    feedback: Arc<SharedRuntimeFeedback>,
    events: Arc<Mutex<VecDeque<VREvent_t>>>,
) {
    let (lock, cvar) = &*queue;
    let Some(path) = socket else {
        while !stop.load(Ordering::Acquire) {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if q.items.is_empty() && !q.closed {
                let (next_q, _) = cvar
                    .wait_timeout(q, Duration::from_millis(10))
                    .unwrap_or_else(|e| e.into_inner());
                q = next_q;
            }
            // No server to send to: release items (and their dma-buf fds) immediately.
            q.clear();
        }
        return;
    };

    let mut client: Option<FrameIpcClient> = None;
    let mut next_connect = Instant::now();
    let log_enabled = std::env::var_os("SNAILXR_LOG").is_some_and(|v| v != "0");

    while !stop.load(Ordering::Acquire) {
        if !frame_enabled.load(Ordering::Acquire) {
            if client.take().is_some() {
                next_connect = Instant::now();
                if log_enabled {
                    eprintln!("[snail-vrclient] disconnected frame IPC (non-scene app_type)");
                }
            }
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            // Checked under the lock: a concurrent enable may already have
            // queued registrations that must survive.
            if !frame_enabled.load(Ordering::Acquire) {
                q.clear();
            }
            if !q.closed && !stop.load(Ordering::Acquire) && !frame_enabled.load(Ordering::Acquire)
            {
                let _ = cvar
                    .wait_timeout(q, Duration::from_millis(20))
                    .unwrap_or_else(|e| e.into_inner());
            }
            continue;
        }

        if client.is_none() && Instant::now() >= next_connect {
            match FrameIpcClient::connect_timeout(&path, Duration::from_millis(50)) {
                Ok(c) => {
                    let _ = c.set_nonblocking(true);
                    if log_enabled {
                        eprintln!("[snail-vrclient] connected frame IPC: {}", path.display());
                    }
                    client = Some(c);
                    // The server may be a new process that knows nothing yet.
                    lock.lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .rewind_for_new_connection();
                    if let Ok(mut visuals) = feedback.visuals.lock() {
                        visuals.forget_sent();
                    }
                }
                Err(_) => {
                    next_connect = Instant::now() + Duration::from_millis(50);
                }
            }
        }

        // Drain nonblocking server feedback & optics packets even if app isn't currently submitting.
        if let Some(ref c) = client {
            loop {
                match c.try_recv_server_message() {
                    Ok(Some(FrameServerMessage::Feedback(msg))) => {
                        if feedback.apply_feedback(msg) {
                            push_section_setting_changed(&events);
                            if log_enabled {
                                eprintln!(
                                    "[snail-vrclient] recommended render size -> {}x{} (rev={} sharp={}‰)",
                                    msg.recommended_eye_width,
                                    msg.recommended_eye_height,
                                    msg.config_revision,
                                    msg.sharpness_mille
                                );
                            }
                        }
                    }
                    Ok(Some(FrameServerMessage::Optics(msg))) => {
                        if feedback.apply_optics(msg) {
                            push_ipd_changed(&events, feedback.ipd_meters());
                            if log_enabled {
                                eprintln!(
                                    "[snail-vrclient] live headset optics -> ipd={:.2}mm left_fov={:?} right_fov={:?}",
                                    feedback.ipd_meters() * 1000.0,
                                    feedback.eye_fov_rad(0),
                                    feedback.eye_fov_rad(1),
                                );
                            }
                        }
                    }
                    Ok(Some(FrameServerMessage::Pacing(msg))) => {
                        feedback.apply_pacing(msg);
                    }
                    Ok(None) => break,
                    Err(_) => {
                        client = None;
                        next_connect = Instant::now() + Duration::from_millis(25);
                        break;
                    }
                }
            }
        }

        if client.is_none() {
            lock.lock()
                .unwrap_or_else(|e| e.into_inner())
                .drop_droppable();
            thread::sleep(Duration::from_millis(2));
            continue;
        }

        let first = {
            let mut q = lock.lock().unwrap_or_else(|e| e.into_inner());
            if q.items.is_empty() && !q.closed && !stop.load(Ordering::Acquire) {
                let (next_q, _) = cvar
                    .wait_timeout(q, Duration::from_millis(2))
                    .unwrap_or_else(|e| e.into_inner());
                q = next_q;
            }
            q.pop_front()
        };

        if let (Some(ref c), Some(first)) = (&client, first) {
            let mut item = Some(first);
            while let Some(next_item) = item.take() {
                if send_frame_item(c, next_item).is_err() {
                    client = None;
                    next_connect = Instant::now() + Duration::from_millis(25);
                    break;
                }
                item = lock.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            }
        }

        if let Some(ref c) = client {
            let pending_vis = feedback
                .visuals
                .try_lock()
                .ok()
                .and_then(|mut v| v.poll_update(false));
            if let Some(msg) = pending_vis {
                if c.update_compositor_visuals(msg, true).is_err() {
                    client = None;
                    next_connect = Instant::now() + Duration::from_millis(25);
                }
            }
        }
    }
}

fn send_frame_item(c: &FrameIpcClient, item: FrameWorkItem) -> std::io::Result<()> {
    match item {
        FrameWorkItem::RegisterImage { msg, dmabuf_fd } => c.register_image(msg, &dmabuf_fd, false),
        FrameWorkItem::UnregisterImage(msg) => c.unregister_image(msg, false),
        FrameWorkItem::SubmitEye {
            msg,
            acquire_sync_fd,
        } => {
            use std::os::fd::AsRawFd;
            c.submit_eye(msg, acquire_sync_fd.as_ref().map(|f| f.as_raw_fd()), false)
        }
        FrameWorkItem::UploadRawImage { msg, rgba_fd } => c.upload_raw_image(msg, &rgba_fd, false),
        FrameWorkItem::OverlayLayer(msg) => c.update_overlay_layer(msg, false),
        FrameWorkItem::CompositorVisuals(msg) => c.update_compositor_visuals(msg, false),
    }
}

fn env_u32(name: &str, default: u32) -> u32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(default)
}

fn env_ipd_tenths(default: u32) -> (u32, bool) {
    match std::env::var("SNAILXR_IPD_MM")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|mm| mm.is_finite() && (45.0..=85.0).contains(mm))
    {
        Some(mm) => ((mm * 10.0).round() as u32, true),
        None => (default, false),
    }
}

fn env_fov4(var: &str, default: [f32; 4]) -> ([f32; 4], bool) {
    let Ok(raw) = std::env::var(var) else {
        return (default, false);
    };
    let mut vals = raw.split(',').filter_map(|s| s.trim().parse::<f32>().ok());
    if let (Some(l), Some(r), Some(u), Some(d), None) = (
        vals.next(),
        vals.next(),
        vals.next(),
        vals.next(),
        vals.next(),
    ) {
        if [l, r, u, d].iter().all(|v| v.is_finite() && v.abs() < 1.55)
            && l < 0.0
            && r > 0.0
            && u > 0.0
            && d < 0.0
        {
            return ([l, r, u, d], true);
        }
    }
    (default, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_fd() -> OwnedFd {
        std::fs::File::open("/dev/null").unwrap().into()
    }

    fn reg(image_id: u64) -> FrameWorkItem {
        FrameWorkItem::RegisterImage {
            msg: RegisterImageMsg {
                image_id,
                width: 64,
                height: 64,
                vk_format: 0,
                sample_count: 1,
                drm_modifier: 0,
                plane_count: 1,
                offsets: [0; 4],
                strides: [256, 0, 0, 0],
                mem_size: 16384,
            },
            dmabuf_fd: dummy_fd(),
        }
    }

    fn unreg(image_id: u64) -> FrameWorkItem {
        FrameWorkItem::UnregisterImage(UnregisterImageMsg { image_id })
    }

    fn submit(image_id: u64) -> FrameWorkItem {
        FrameWorkItem::SubmitEye {
            msg: SubmitEyeMsg {
                frame_id: 1,
                eye: 0,
                image_id,
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: 0,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: snail_local_ipc::JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            },
            acquire_sync_fd: None,
        }
    }

    #[test]
    fn control_items_are_never_dropped_when_frame_queue_is_full() {
        let mut q = FrameQueue::default();
        for i in 0..MAX_FRAME_QUEUE {
            assert!(q.enqueue(submit(i as u64 + 1)));
        }
        assert!(!q.enqueue(submit(999)));
        assert!(q.enqueue(reg(100)));
        assert!(q.enqueue(unreg(50)));
        assert_eq!(q.droppable_len, MAX_FRAME_QUEUE);
        assert_eq!(q.items.len(), MAX_FRAME_QUEUE + 2);
    }

    #[test]
    fn strict_fifo_order_keeps_submit_before_unregister() {
        let mut q = FrameQueue::default();
        assert!(q.enqueue(submit(7)));
        assert!(q.enqueue(unreg(7)));
        assert!(matches!(
            q.pop_front(),
            Some(FrameWorkItem::SubmitEye { msg, .. }) if msg.image_id == 7
        ));
        assert!(matches!(
            q.pop_front(),
            Some(FrameWorkItem::UnregisterImage(msg)) if msg.image_id == 7
        ));
        assert!(q.pop_front().is_none());
    }

    #[test]
    fn unregister_coalesces_unsent_register_and_its_submits() {
        let mut q = FrameQueue::default();
        assert!(q.enqueue(submit(1)));
        assert!(q.enqueue(reg(42)));
        assert!(q.enqueue(submit(42)));
        assert_eq!(q.droppable_len, 2);
        assert!(q.enqueue(unreg(42)));
        assert_eq!(q.droppable_len, 1);
        assert_eq!(q.items.len(), 1);
        assert!(matches!(
            q.pop_front(),
            Some(FrameWorkItem::SubmitEye { msg, .. }) if msg.image_id == 1
        ));
        assert_eq!(q.droppable_len, 0);
    }

    #[test]
    fn a_new_connection_gets_each_registration_once_and_only_composable_eyes() {
        let mut q = FrameQueue::default();
        assert!(q.enqueue(reg(1)));
        assert!(q.enqueue(submit(1)));
        assert!(q.enqueue(submit(2))); // never registered
        q.rewind_for_new_connection();
        assert!(matches!(
            q.pop_front(),
            Some(FrameWorkItem::RegisterImage { msg, .. }) if msg.image_id == 1
        ));
        assert!(matches!(
            q.pop_front(),
            Some(FrameWorkItem::SubmitEye { msg, .. }) if msg.image_id == 1
        ));
        assert!(q.pop_front().is_none());
        assert_eq!(q.droppable_len, 0);
    }

    #[test]
    fn switching_canal_b_off_forgets_what_would_be_resent() {
        let mut q = FrameQueue::default();
        assert!(q.enqueue(reg(1)));
        q.clear();
        q.rewind_for_new_connection();
        assert!(q.pop_front().is_none());
    }

    struct PrivateTempDir(PathBuf);

    impl PrivateTempDir {
        fn new(prefix: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("{prefix}_{}_{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
    }

    impl Drop for PrivateTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn non_scene_worker_does_not_connect_to_frame_ipc_and_drops_enqueued_items() {
        let dir = PrivateTempDir::new("sxr_ns");
        let sock = dir.0.join("frame.sock");
        let listener = snail_local_ipc::FrameIpcListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();

        let feedback = Arc::new(SharedRuntimeFeedback::default());
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let mut workers = IpcWorkers::start(None, Some(sock), false, feedback, events);

        assert!(!workers.is_frame_enabled());
        assert!(!workers.enqueue_frame(submit(1)));
        assert!(!workers.enqueue_frame(reg(2)));

        thread::sleep(Duration::from_millis(150));
        match listener.accept() {
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            Ok(_) => panic!("non-scene worker unexpectedly connected to frame.sock"),
            Err(err) => panic!("unexpected accept error: {err}"),
        }

        workers.shutdown();
    }

    #[test]
    fn enabling_and_disabling_frame_ipc_connects_receives_feedback_and_disconnects() {
        let dir = PrivateTempDir::new("sxr_sc");
        let sock = dir.0.join("frame.sock");
        let listener = snail_local_ipc::FrameIpcListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();

        let feedback = Arc::new(SharedRuntimeFeedback::default());
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let mut workers = IpcWorkers::start(None, Some(sock), false, feedback.clone(), events);

        thread::sleep(Duration::from_millis(80));
        assert!(matches!(
            listener.accept(),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        ));

        workers.set_frame_enabled(true);
        assert!(workers.is_frame_enabled());

        let deadline = Instant::now() + Duration::from_secs(2);
        let server_conn = loop {
            match listener.accept() {
                Ok(conn) => break conn,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < deadline,
                        "timed out waiting for frame IPC connect"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("unexpected accept error: {err}"),
            }
        };

        server_conn
            .send_feedback(
                ServerFrameFeedbackMsg {
                    config_revision: 2,
                    recommended_eye_width: 1280,
                    recommended_eye_height: 720,
                    active_refresh_millihz: 90_000,
                    released_image_id: 1,
                    dropped_late_frames: 0,
                    sharpness_mille: 0,
                    mip_lod_bias_mille: 0,
                    pace_divisor: 0,
                    jitter_mode: JitterMode::Off,
                },
                false,
            )
            .unwrap();

        let fb_deadline = Instant::now() + Duration::from_secs(2);
        while feedback.recommended_eye_size() != (1280, 720) {
            assert!(
                Instant::now() < fb_deadline,
                "timed out waiting for ServerFrameFeedbackMsg"
            );
            thread::sleep(Duration::from_millis(5));
        }

        workers.set_frame_enabled(false);
        assert!(!workers.is_frame_enabled());

        let eof_deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match server_conn.recv_message(true) {
                Ok(None) => break,
                Ok(Some(_)) => {}
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < eof_deadline,
                        "timed out waiting for clean EOF on frame IPC disable"
                    );
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("unexpected recv error waiting for EOF: {err}"),
            }
        }

        workers.shutdown();
    }

    fn accept_within(
        listener: &snail_local_ipc::FrameIpcListener,
        timeout: Duration,
    ) -> snail_local_ipc::FrameIpcServerConn {
        let deadline = Instant::now() + timeout;
        loop {
            match listener.accept() {
                Ok(conn) => return conn,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "timed out waiting for connect");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(err) => panic!("unexpected accept error: {err}"),
            }
        }
    }

    /// Short description of every message up to and including the first one
    /// equal to `last`.
    fn receive_until(conn: &snail_local_ipc::FrameIpcServerConn, last: &str) -> Vec<String> {
        use snail_local_ipc::FrameClientMessage as M;
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut seen = Vec::new();
        loop {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {last}; received {seen:?}"
            );
            let name = match conn.recv_message(true) {
                Ok(Some(M::RegisterImage { msg, .. })) => format!("register {}", msg.image_id),
                Ok(Some(M::UnregisterImage(msg))) => format!("unregister {}", msg.image_id),
                Ok(Some(M::SubmitEye { msg, .. })) => format!("submit {}", msg.image_id),
                Ok(Some(M::UploadRawImage { msg, .. })) => format!("raw {}", msg.image_id),
                Ok(Some(M::OverlayLayer(msg))) => format!("overlay {}", msg.image_id),
                Ok(Some(M::CompositorVisuals(_))) => "visuals".to_string(),
                Ok(None) => panic!("unexpected EOF; received {seen:?}"),
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                }
                Err(err) => panic!("unexpected recv error: {err}"),
            };
            let done = name == last;
            seen.push(name);
            if done {
                return seen;
            }
        }
    }

    fn raw_upload(image_id: u64) -> FrameWorkItem {
        FrameWorkItem::UploadRawImage {
            msg: UploadRawImageMsg {
                image_id,
                width: 1,
                height: 1,
                mem_size: 4,
            },
            rgba_fd: snail_local_ipc::create_raw_rgba_memfd(&[255; 4]).unwrap(),
        }
    }

    fn overlay_layer(image_id: u64) -> FrameWorkItem {
        FrameWorkItem::OverlayLayer(OverlayLayerMsg {
            slot: 0,
            visible: true,
            transform_mode: 0,
            image_id,
            sort_order: 0,
            width_meters: 1.0,
            color_rgba: [1.0; 4],
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            position: [0.0, 0.0, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
            texel_aspect: 1.0,
            flags: 0,
        })
    }

    #[test]
    fn server_restart_resends_registrations_before_new_frames() {
        let dir = PrivateTempDir::new("sxr_rs");
        let sock = dir.0.join("frame.sock");
        let listener = snail_local_ipc::FrameIpcListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();

        let feedback = Arc::new(SharedRuntimeFeedback::default());
        let events = Arc::new(Mutex::new(VecDeque::new()));
        let mut workers = IpcWorkers::start(None, Some(sock.clone()), true, feedback, events);
        let first = accept_within(&listener, Duration::from_secs(2));

        assert!(workers.enqueue_frame(reg(7)));
        assert!(workers.enqueue_frame(reg(8)));
        assert!(workers.enqueue_frame(raw_upload(9)));
        assert!(workers.enqueue_frame(overlay_layer(9)));
        assert!(workers.enqueue_frame(unreg(8)));
        assert!(workers.enqueue_frame(submit(7)));
        receive_until(&first, "submit 7");

        // The server goes away and a new one binds the same path.
        drop(first);
        drop(listener);
        let listener = snail_local_ipc::FrameIpcListener::bind(&sock).unwrap();
        listener.set_nonblocking(true).unwrap();
        let second = accept_within(&listener, Duration::from_secs(2));

        // A game reusing its export slot only submits; it never registers again.
        thread::sleep(Duration::from_millis(50));
        assert!(workers.enqueue_frame(submit(7)));
        let seen = receive_until(&second, "submit 7");
        let at = |name: &str| seen.iter().position(|m| m == name);

        assert!(at("register 7").is_some(), "image 7 not resent: {seen:?}");
        assert!(at("raw 9") < at("overlay 9"), "overlay order: {seen:?}");
        assert!(at("raw 9").is_some(), "raw upload not resent: {seen:?}");
        assert!(at("visuals").is_some(), "visuals not resent: {seen:?}");
        assert!(
            at("register 8").is_none(),
            "unregistered image resent: {seen:?}"
        );

        workers.shutdown();
    }

    #[test]
    fn push_ipd_changed_writes_ipd_meters_to_event_data() {
        let events = Mutex::new(VecDeque::new());
        let expected_ipd = 0.0645_f32;
        push_ipd_changed(&events, expected_ipd);

        let evt = events.lock().unwrap().pop_front().unwrap();
        let event_type = evt.eventType;
        let device_index = evt.trackedDeviceIndex;
        let raw = unsafe { evt.data.raw };
        assert_eq!(event_type, VREvent_IpdChanged as u32);
        assert_eq!(device_index, K_TRACKED_DEVICE_INDEX_HMD);
        assert_eq!(
            f32::from_le_bytes(raw[..4].try_into().unwrap()),
            expected_ipd
        );
        assert!(raw[4..].iter().all(|&b| b == 0));
    }
}
