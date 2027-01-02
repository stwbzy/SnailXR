//! Nonblocking background IPC workers connecting the OpenXR runtime directly to
//! `snail-server`'s Canal A (`pose.sock`) and Canal B (`frame.sock`).
//!
//! OpenXR frame, view, space, action, and haptic callbacks never perform socket
//! I/O or block on IPC: they only read atomics / `try_lock` snapshots and
//! enqueue bounded commands via `try_send` / nonblocking queue push.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::{HeadsetOptics, PoseSample, SessionId};
use snail_local_ipc::{
    create_raw_rgba_memfd, touch_plus_buttons, BodySnapshot, FrameIpcClient, FrameServerMessage,
    HandPoseSnapshot, HapticPulseCmd, OverlayLayerMsg, PoseCursor, PoseReplyState, PoseV2Client,
    PoseV2Reply, PoseV3Reply, PoseV4Reply, PoseV5Reply, RegisterImageMsg, ServerFrameFeedbackMsg,
    ServerOpticsMsg, ServerPacingMsg, SubmitEyeMsg, TouchPlusControllerState, UnregisterImageMsg,
};
use snail_runtime::{SpaceDrag, SpaceKey};

const MAX_HAPTIC_QUEUE: usize = 16;
const MAX_FRAME_QUEUE: usize = 24;
const POSE_IO_TIMEOUT: Duration = Duration::from_millis(20);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(50);

/// Programmatic IPC configuration override (used by embedders and headless
/// integration tests to point at explicit Unix sockets without mutating process
/// environment variables).
#[derive(Clone, Debug, Default)]
pub struct RuntimeIpcConfig {
    /// Explicit Canal A (`pose.sock`) path.
    pub pose_socket: Option<PathBuf>,
    /// Explicit Canal B (`frame.sock`) path.
    pub frame_socket: Option<PathBuf>,
    /// Allow virtual software swapchains (backed by `memfd`) when no Vulkan
    /// device is bound, enabling end-to-end headless testing of `frame.sock`.
    pub allow_virtual_swapchain: bool,
    /// When `true`, skip automatic `$HOME/.local/share/snailxr/run/` and
    /// `$XDG_RUNTIME_DIR/snailxr/` discovery.
    pub disable_auto_discovery: bool,
}

static RUNTIME_IPC_OVERRIDE: OnceLock<Mutex<Option<RuntimeIpcConfig>>> = OnceLock::new();

/// Sets an explicit runtime IPC configuration for subsequent sessions.
pub fn configure_runtime_ipc(config: RuntimeIpcConfig) {
    let lock = RUNTIME_IPC_OVERRIDE.get_or_init(|| Mutex::new(None));
    if let Ok(mut guard) = lock.lock() {
        *guard = Some(config);
    }
}

/// Clears any programmatic runtime IPC override, restoring default discovery.
pub fn reset_runtime_ipc_config() {
    if let Some(lock) = RUNTIME_IPC_OVERRIDE.get() {
        if let Ok(mut guard) = lock.lock() {
            *guard = None;
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ResolvedIpcConfig {
    pub pose_socket: Option<PathBuf>,
    pub frame_socket: Option<PathBuf>,
    pub allow_virtual_swapchain: bool,
}

fn env_path(vars: &[&str]) -> Option<PathBuf> {
    for var in vars {
        if let Some(val) = std::env::var_os(var) {
            if !val.is_empty() {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}

fn env_flag(var: &str) -> bool {
    std::env::var_os(var).is_some_and(|v| v != "0" && !v.is_empty())
}

fn default_socket_path(filename: &str) -> Option<PathBuf> {
    // Same priority order as `snail-vrclient` and `snail-server`:
    // `$HOME/.local/share/snailxr/run` works inside Proton `pressure-vessel`.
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
    candidates.into_iter().next()
}

/// Resolves socket paths for a newly created session.
///
/// Pure `XR_MND_headless` sessions do not auto-discover `pose.sock`/`frame.sock`
/// so headless lab tools never disrupt a running `snail-server`'s desktop stream
/// unless explicitly configured via [`configure_runtime_ipc`] or environment vars.
pub(crate) fn resolve_runtime_ipc(is_graphical: bool) -> ResolvedIpcConfig {
    if let Some(lock) = RUNTIME_IPC_OVERRIDE.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(cfg) = guard.as_ref() {
                let pose_socket = cfg.pose_socket.clone().or_else(|| {
                    if cfg.disable_auto_discovery {
                        None
                    } else {
                        env_path(&["SNAILXR_POSE_V2_SOCKET", "SNAILXR_POSE_SOCKET"])
                            .or_else(|| is_graphical.then(|| default_socket_path("pose.sock"))?)
                    }
                });
                let frame_socket = cfg.frame_socket.clone().or_else(|| {
                    if cfg.disable_auto_discovery {
                        None
                    } else {
                        env_path(&["SNAILXR_FRAME_SOCKET"])
                            .or_else(|| is_graphical.then(|| default_socket_path("frame.sock"))?)
                    }
                });
                return ResolvedIpcConfig {
                    pose_socket,
                    frame_socket,
                    allow_virtual_swapchain: cfg.allow_virtual_swapchain,
                };
            }
        }
    }

    let allow_virtual_swapchain = env_flag("SNAILXR_OPENXR_VIRTUAL_SWAPCHAIN");
    if env_flag("SNAILXR_OPENXR_SYNTHETIC") {
        return ResolvedIpcConfig {
            pose_socket: None,
            frame_socket: None,
            allow_virtual_swapchain,
        };
    }

    let pose_socket = env_path(&["SNAILXR_POSE_V2_SOCKET", "SNAILXR_POSE_SOCKET"]).or_else(|| {
        if is_graphical {
            default_socket_path("pose.sock")
        } else {
            None
        }
    });
    let frame_socket = env_path(&["SNAILXR_FRAME_SOCKET"]).or_else(|| {
        if is_graphical {
            default_socket_path("frame.sock")
        } else {
            None
        }
    });

    ResolvedIpcConfig {
        pose_socket,
        frame_socket,
        allow_virtual_swapchain,
    }
}

/// Newest live tracking snapshot pulled from `pose.sock` (Canal A), with
/// `SPACE_DRAG_V1` translation and `world_y_offset_m` applied and synthetic
/// space-drag button bits stripped so games never see them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LiveTrackingSnapshot {
    pub session_id: SessionId,
    pub reference_space_generation: u32,
    pub head: PoseSample,
    pub sequence: u32,
    pub left: TouchPlusControllerState,
    pub right: TouchPlusControllerState,
    #[allow(dead_code)]
    pub pose_time_pc_ns: u64,
}

/// Lock-free atomics updated by the Canal B (`frame.sock`) worker from server
/// feedback (`ServerFrameFeedbackMsg`) and live headset optics (`ServerOpticsMsg`).
pub(crate) struct LiveOpticsAndFeedback {
    eye_width: AtomicU32,
    eye_height: AtomicU32,
    refresh_millihz: AtomicU32,
    pace_divisor: AtomicU8,
    ipd_milli_tenths: AtomicU32,
    left_fov_bits: [AtomicU32; 4],
    right_fov_bits: [AtomicU32; 4],
    optics_received: AtomicBool,
    feedback_received: AtomicBool,
    feedback_count: AtomicU32,
    pose_connected: AtomicBool,
    frame_connected: AtomicBool,
    frames_submitted: AtomicU64,
    phase_sync_enabled: AtomicBool,
    phase_sync_env_override: bool,
    vsync_anchor_pc_ns: AtomicU64,
    pipeline_tail_ns: AtomicU64,
    mapping_uncertainty_ns: AtomicU32,
    safety_margin_ns: AtomicU32,
}

impl Default for LiveOpticsAndFeedback {
    fn default() -> Self {
        let width = std::env::var("SNAILXR_EYE_WIDTH")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1440)
            .clamp(64, 4096);
        let height = std::env::var("SNAILXR_EYE_HEIGHT")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(1584)
            .clamp(64, 4096);
        let refresh = std::env::var("SNAILXR_REFRESH_MILLIHZ")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(90_000)
            .clamp(30_000, 144_000);
        let defaults = HeadsetOptics::QUEST_3S_DEFAULT;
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
            eye_width: AtomicU32::new(width),
            eye_height: AtomicU32::new(height),
            refresh_millihz: AtomicU32::new(refresh),
            pace_divisor: AtomicU8::new(1),
            ipd_milli_tenths: AtomicU32::new((defaults.ipd_meters * 10_000.0).round() as u32),
            left_fov_bits: defaults.left_fov_rad.map(|v| AtomicU32::new(v.to_bits())),
            right_fov_bits: defaults.right_fov_rad.map(|v| AtomicU32::new(v.to_bits())),
            optics_received: AtomicBool::new(false),
            feedback_received: AtomicBool::new(false),
            feedback_count: AtomicU32::new(0),
            pose_connected: AtomicBool::new(false),
            frame_connected: AtomicBool::new(false),
            frames_submitted: AtomicU64::new(0),
            phase_sync_enabled: AtomicBool::new(phase_sync_enabled),
            phase_sync_env_override,
            vsync_anchor_pc_ns: AtomicU64::new(0),
            pipeline_tail_ns: AtomicU64::new(0),
            mapping_uncertainty_ns: AtomicU32::new(0),
            safety_margin_ns: AtomicU32::new(0),
        }
    }
}

impl LiveOpticsAndFeedback {
    pub(crate) fn apply_feedback(&self, msg: ServerFrameFeedbackMsg) {
        if !msg.is_well_formed() {
            return;
        }
        self.eye_width
            .store(msg.recommended_eye_width.clamp(64, 4096), Ordering::Release);
        self.eye_height.store(
            msg.recommended_eye_height.clamp(64, 4096),
            Ordering::Release,
        );
        self.refresh_millihz.store(
            msg.active_refresh_millihz.clamp(30_000, 144_000),
            Ordering::Release,
        );
        self.pace_divisor
            .store(msg.effective_pace_divisor(), Ordering::Release);
        self.feedback_received.store(true, Ordering::Release);
        self.feedback_count.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn feedback_count(&self) -> u32 {
        self.feedback_count.load(Ordering::Acquire)
    }

    pub(crate) fn apply_optics(&self, msg: ServerOpticsMsg) {
        if !msg.is_well_formed() {
            return;
        }
        let tenths = (msg.optics.ipd_meters * 10_000.0).round() as u32;
        self.ipd_milli_tenths.store(tenths, Ordering::Release);
        for i in 0..4 {
            self.left_fov_bits[i].store(msg.optics.left_fov_rad[i].to_bits(), Ordering::Release);
            self.right_fov_bits[i].store(msg.optics.right_fov_rad[i].to_bits(), Ordering::Release);
        }
        self.optics_received.store(true, Ordering::Release);
    }

    pub(crate) fn apply_pacing(&self, msg: ServerPacingMsg) {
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

    pub(crate) fn phase_sync_state(&self) -> (bool, Option<u64>, u64, u64, u64) {
        let enabled = self.phase_sync_enabled.load(Ordering::Acquire);
        let anchor = self.vsync_anchor_pc_ns.load(Ordering::Acquire);
        let tail = self.pipeline_tail_ns.load(Ordering::Acquire);
        let unc = u64::from(self.mapping_uncertainty_ns.load(Ordering::Acquire));
        let margin = u64::from(self.safety_margin_ns.load(Ordering::Acquire));
        (enabled, (anchor > 0).then_some(anchor), tail, unc, margin)
    }

    pub(crate) fn refresh_period_and_divisor(&self) -> (u64, u8) {
        let refresh_mhz = u64::from(self.refresh_millihz.load(Ordering::Acquire).max(30_000));
        let divisor = self.pace_divisor.load(Ordering::Acquire).max(1);
        (1_000_000_000_000_u64 / refresh_mhz, divisor)
    }

    pub(crate) fn recommended_eye_size(&self) -> (u32, u32) {
        (
            self.eye_width.load(Ordering::Acquire),
            self.eye_height.load(Ordering::Acquire),
        )
    }

    pub(crate) fn display_period_ns(&self) -> i64 {
        let refresh_mhz = u64::from(self.refresh_millihz.load(Ordering::Acquire).max(30_000));
        let divisor = u64::from(self.pace_divisor.load(Ordering::Acquire).max(1));
        // 1_000_000_000_000 ns/s * 1000 mHz/Hz -> 1e12 / refresh_millihz * divisor
        let period = (1_000_000_000_000_u64 / refresh_mhz).saturating_mul(divisor);
        i64::try_from(period).unwrap_or(11_111_111)
    }

    pub(crate) fn active_refresh_hz(&self) -> f32 {
        self.refresh_millihz.load(Ordering::Acquire) as f32 / 1000.0
    }

    pub(crate) fn set_local_refresh_hz(&self, hz: f32) {
        let mhz = (hz * 1000.0).round() as u32;
        self.refresh_millihz
            .store(mhz.clamp(30_000, 144_000), Ordering::Release);
    }

    pub(crate) fn ipd_meters(&self) -> f32 {
        self.ipd_milli_tenths.load(Ordering::Acquire) as f32 * 0.0001
    }

    pub(crate) fn eye_fov_rad(&self, eye_idx: usize) -> [f32; 4] {
        let src = if eye_idx == 0 {
            &self.left_fov_bits
        } else {
            &self.right_fov_bits
        };
        std::array::from_fn(|i| f32::from_bits(src[i].load(Ordering::Acquire)))
    }

    pub(crate) fn has_live_optics(&self) -> bool {
        self.optics_received.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub(crate) fn has_live_feedback(&self) -> bool {
        self.feedback_received.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub(crate) fn is_pose_connected(&self) -> bool {
        self.pose_connected.load(Ordering::Acquire)
    }

    #[allow(dead_code)]
    pub(crate) fn is_frame_connected(&self) -> bool {
        self.frame_connected.load(Ordering::Acquire)
    }
}

/// Outbound Canal B (`frame.sock`) work item.
pub(crate) enum FrameWorkItem {
    RegisterImage {
        msg: RegisterImageMsg,
        dmabuf_fd: OwnedFd,
    },
    UnregisterImage(UnregisterImageMsg),
    SubmitEye {
        msg: SubmitEyeMsg,
        acquire_sync_fd: Option<OwnedFd>,
    },
    OverlayLayer(OverlayLayerMsg),
}

#[derive(Default)]
struct FrameQueue {
    items: VecDeque<FrameWorkItem>,
    droppable_len: usize,
    closed: bool,
    /// Active image registrations retained so a reconnect to `frame.sock`
    /// transparently replays all live swapchain DMA-BUF descriptors.
    replay: HashMap<u64, (RegisterImageMsg, OwnedFd)>,
    /// Active compositor quad overlays retained for reconnect replay.
    overlays: HashMap<u8, OverlayLayerMsg>,
}

fn is_control(item: &FrameWorkItem) -> bool {
    matches!(
        item,
        FrameWorkItem::RegisterImage { .. }
            | FrameWorkItem::UnregisterImage(_)
            | FrameWorkItem::OverlayLayer(_)
    )
}

impl FrameQueue {
    fn enqueue(&mut self, item: FrameWorkItem) -> bool {
        if self.closed {
            return false;
        }
        match &item {
            FrameWorkItem::RegisterImage { msg, dmabuf_fd } => {
                if let Ok(dup) = dmabuf_fd.try_clone() {
                    self.replay.insert(msg.image_id, (*msg, dup));
                }
            }
            FrameWorkItem::UnregisterImage(unreg) => {
                self.replay.remove(&unreg.image_id);
                self.overlays.retain(|_, ov| ov.image_id != unreg.image_id);
            }
            FrameWorkItem::OverlayLayer(msg) => {
                if msg.visible {
                    self.overlays.insert(msg.slot, *msg);
                } else {
                    self.overlays.remove(&msg.slot);
                }
            }
            FrameWorkItem::SubmitEye { .. } => {}
        }
        match item {
            FrameWorkItem::RegisterImage { .. } => {
                self.items.push_back(item);
                true
            }
            FrameWorkItem::OverlayLayer(msg) => {
                // Coalesce pending updates for the same overlay slot.
                self.items.retain(|existing| {
                    !matches!(existing, FrameWorkItem::OverlayLayer(prev) if prev.slot == msg.slot)
                });
                self.items.push_back(FrameWorkItem::OverlayLayer(msg));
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
                    self.items.retain(|existing| match existing {
                        FrameWorkItem::RegisterImage { msg, .. } => msg.image_id != unreg.image_id,
                        FrameWorkItem::SubmitEye { msg, .. } => msg.image_id != unreg.image_id,
                        FrameWorkItem::OverlayLayer(msg) => {
                            !msg.visible || msg.image_id != unreg.image_id
                        }
                        FrameWorkItem::UnregisterImage(_) => true,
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

    fn rewind_for_new_connection(&mut self) {
        let queued = std::mem::take(&mut self.items);
        let mut keys: Vec<u64> = self.replay.keys().copied().collect();
        keys.sort_unstable();
        for id in keys {
            if let Some((msg, fd)) = self.replay.get(&id) {
                if let Ok(dup) = fd.try_clone() {
                    self.items.push_back(FrameWorkItem::RegisterImage {
                        msg: *msg,
                        dmabuf_fd: dup,
                    });
                }
            }
        }
        self.items.extend(queued.into_iter().filter(|item| {
            matches!(
                item,
                FrameWorkItem::SubmitEye { msg, .. } if self.replay.contains_key(&msg.image_id)
            )
        }));
        let mut overlay_slots: Vec<u8> = self.overlays.keys().copied().collect();
        overlay_slots.sort_unstable();
        for slot in overlay_slots {
            if let Some(&ov) = self.overlays.get(&slot) {
                if !ov.visible || self.replay.contains_key(&ov.image_id) {
                    self.items.push_back(FrameWorkItem::OverlayLayer(ov));
                }
            }
        }
        self.droppable_len = self.items.iter().filter(|i| !is_control(i)).count();
    }
}

/// Session-scoped live IPC worker pair (`pose.sock` + `frame.sock`).
pub(crate) struct IpcBridge {
    stop: Arc<AtomicBool>,
    latest_tracking: Arc<Mutex<Option<LiveTrackingSnapshot>>>,
    space_drag_reset_seq: Arc<AtomicU64>,
    haptic_tx: mpsc::SyncSender<HapticPulseCmd>,
    frame_queue: Arc<(Mutex<FrameQueue>, Condvar)>,
    feedback: Arc<LiveOpticsAndFeedback>,
    has_pose_socket: bool,
    has_frame_socket: bool,
    pose_thread: Option<JoinHandle<()>>,
    frame_thread: Option<JoinHandle<()>>,
}

impl IpcBridge {
    pub(crate) fn start(pose_socket: Option<PathBuf>, frame_socket: Option<PathBuf>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let latest_tracking = Arc::new(Mutex::new(None));
        let space_drag_reset_seq = Arc::new(AtomicU64::new(0));
        let (haptic_tx, haptic_rx) = mpsc::sync_channel(MAX_HAPTIC_QUEUE);
        let frame_queue = Arc::new((Mutex::new(FrameQueue::default()), Condvar::new()));
        let feedback = Arc::new(LiveOpticsAndFeedback::default());

        let has_pose_socket = pose_socket.is_some();
        let has_frame_socket = frame_socket.is_some();

        let pose_thread = pose_socket.and_then(|path| {
            let stop = stop.clone();
            let latest = latest_tracking.clone();
            let reset_seq = space_drag_reset_seq.clone();
            let fb = feedback.clone();
            thread::Builder::new()
                .name("snailxr-openxr-pose".into())
                .spawn(move || run_pose_worker(path, stop, latest, reset_seq, haptic_rx, fb))
                .ok()
        });

        let frame_thread = frame_socket.and_then(|path| {
            let stop = stop.clone();
            let queue = frame_queue.clone();
            let fb = feedback.clone();
            thread::Builder::new()
                .name("snailxr-openxr-frame".into())
                .spawn(move || run_frame_worker(path, stop, queue, fb))
                .ok()
        });

        // Bounded startup grace during `xrCreateSession` (never in a frame callback)
        // so initial view/optics queries immediately see live server parameters when
        // `snail-server` is already listening.
        if has_frame_socket || has_pose_socket {
            let deadline = Instant::now() + Duration::from_millis(60);
            while Instant::now() < deadline {
                let frame_ready = !has_frame_socket || feedback.has_live_optics();
                let pose_ready =
                    !has_pose_socket || latest_tracking.try_lock().ok().and_then(|g| *g).is_some();
                if frame_ready && pose_ready {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
        }

        Self {
            stop,
            latest_tracking,
            space_drag_reset_seq,
            haptic_tx,
            frame_queue,
            feedback,
            has_pose_socket,
            has_frame_socket,
            pose_thread,
            frame_thread,
        }
    }

    pub(crate) fn space_drag_reset_seq(&self) -> u64 {
        self.space_drag_reset_seq.load(Ordering::Acquire)
    }

    pub(crate) fn has_pose_source(&self) -> bool {
        self.has_pose_socket
    }

    pub(crate) fn has_frame_sink(&self) -> bool {
        self.has_frame_socket
    }

    pub(crate) fn feedback(&self) -> &LiveOpticsAndFeedback {
        &self.feedback
    }

    /// Nonblocking snapshot of the newest tracking sample from `pose.sock`.
    pub(crate) fn latest_tracking(&self) -> Option<LiveTrackingSnapshot> {
        self.latest_tracking.try_lock().ok().and_then(|g| *g)
    }

    /// Nonblocking haptic dispatch to `pose.sock`.
    pub(crate) fn enqueue_haptic(&self, cmd: HapticPulseCmd) -> bool {
        if !self.has_pose_socket || !cmd.is_well_formed() {
            return false;
        }
        self.haptic_tx.try_send(cmd).is_ok()
    }

    /// Nonblocking enqueue of a DMA-BUF registration, unregistration, or eye submit.
    pub(crate) fn enqueue_frame(&self, item: FrameWorkItem) -> bool {
        if !self.has_frame_socket {
            return false;
        }
        let (lock, cvar) = &*self.frame_queue;
        let Ok(mut q) = lock.lock() else {
            return false;
        };
        let ok = q.enqueue(item);
        if ok {
            cvar.notify_one();
        }
        ok
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        {
            let (lock, cvar) = &*self.frame_queue;
            if let Ok(mut q) = lock.lock() {
                q.closed = true;
            }
            cvar.notify_all();
        }
        if let Some(handle) = self.pose_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.frame_thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for IpcBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Allocates a tiny sealed `memfd` used by virtual/software swapchains in
/// headless tests so `RegisterImageMsg` transfers a genuine `SCM_RIGHTS` FD.
pub(crate) fn create_virtual_image_fd() -> io::Result<OwnedFd> {
    create_raw_rgba_memfd(&[0, 0, 0, 255])
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum PoseProto {
    V5,
    V4,
    V3,
    V2,
}

fn closed_by_peer(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof | io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
    )
}

fn exchange_pose(
    client: &mut PoseV2Client,
    proto: PoseProto,
    cursor: PoseCursor,
    haptic: Option<HapticPulseCmd>,
) -> io::Result<PoseV5Reply> {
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
        (Some(cmd), PoseProto::V5) => client.send_haptic_v5_timeout(cursor, cmd, POSE_IO_TIMEOUT),
        (Some(cmd), PoseProto::V4) => client
            .send_haptic_v4_timeout(cursor, cmd, POSE_IO_TIMEOUT)
            .map(lift_v4),
        (Some(cmd), PoseProto::V3) => client
            .send_haptic_v3_timeout(cursor, cmd, POSE_IO_TIMEOUT)
            .map(lift_v3),
        (Some(cmd), PoseProto::V2) => client
            .send_haptic_timeout(cursor, cmd, POSE_IO_TIMEOUT)
            .map(lift_v2),
        (None, PoseProto::V5) => client.request_latest_v5_timeout(cursor, POSE_IO_TIMEOUT),
        (None, PoseProto::V4) => client
            .request_latest_v4_timeout(cursor, POSE_IO_TIMEOUT)
            .map(lift_v4),
        (None, PoseProto::V3) => client
            .request_latest_v3_timeout(cursor, POSE_IO_TIMEOUT)
            .map(lift_v3),
        (None, PoseProto::V2) => client
            .request_latest_timeout(cursor, POSE_IO_TIMEOUT)
            .map(lift_v2),
    }
}

fn translate_sample(sample: &mut PoseSample, offset: [f32; 3]) {
    if !sample.validity.position.is_valid() || offset == [0.0; 3] {
        return;
    }
    for (pos, delta) in sample.pose.position.iter_mut().zip(offset) {
        *pos += delta;
    }
}

fn strip_space_drag_bits(mut ctrl: TouchPlusControllerState) -> TouchPlusControllerState {
    ctrl.buttons_pressed &= !touch_plus_buttons::SPACE_DRAG_MASK;
    ctrl.buttons_touched &= !touch_plus_buttons::SPACE_DRAG_MASK;
    ctrl
}

fn apply_pose_reply(
    latest: &Mutex<Option<LiveTrackingSnapshot>>,
    space_drag: &mut SpaceDrag,
    space_drag_reset_seq: &AtomicU64,
    reply: PoseV5Reply,
) {
    space_drag.set_scale(reply.space_drag_scale);
    let v2 = reply.v4.v3.v2;
    match v2.head.state {
        PoseReplyState::Updated(update) | PoseReplyState::Unchanged(update) => {
            let key: SpaceKey = (update.session_id, update.reference_space_generation.get());
            let left_raw = v2.left;
            let hold = left_raw.connected
                && (left_raw.buttons_pressed & touch_plus_buttons::SPACE_DRAG_HOLD) != 0;
            let reset = left_raw.connected
                && (left_raw.buttons_pressed & touch_plus_buttons::SPACE_DRAG_RESET) != 0;
            let left_pos = (left_raw.connected && left_raw.sample.validity.position.is_tracked())
                .then_some(left_raw.sample.pose.position);
            let (drag_offset, reset_edge) =
                space_drag.update_with_reset_edge(Some(key), hold, reset, left_pos);
            if reset_edge {
                space_drag_reset_seq.fetch_add(1, Ordering::AcqRel);
            }
            let world_y = if reply.v4.v3.body.world_y_offset_m.is_finite() {
                reply.v4.v3.body.world_y_offset_m
            } else {
                0.0
            };
            let total_offset = [drag_offset[0], drag_offset[1] + world_y, drag_offset[2]];

            let mut head = update.head;
            translate_sample(&mut head, total_offset);
            let mut left = strip_space_drag_bits(left_raw);
            if hold || reset {
                left.buttons_pressed &= !touch_plus_buttons::MENU;
            }
            if left.connected {
                translate_sample(&mut left.sample, total_offset);
            }
            let mut right = strip_space_drag_bits(v2.right);
            if right.connected {
                translate_sample(&mut right.sample, total_offset);
            }

            if let Ok(mut guard) = latest.lock() {
                *guard = Some(LiveTrackingSnapshot {
                    session_id: update.session_id,
                    reference_space_generation: update.reference_space_generation.get(),
                    head,
                    sequence: update.sequence,
                    left,
                    right,
                    pose_time_pc_ns: update.pose_time_pc.as_nanos(),
                });
            }
        }
        PoseReplyState::Invalidated(_) | PoseReplyState::NoSample => {
            // Freeze/keep any accumulated space-drag offset across brief tracking dropouts
            // while releasing the active hold so re-acquisition re-anchors without jumping.
            space_drag.update(None, false, false, None);
            if let Ok(mut guard) = latest.lock() {
                *guard = None;
            }
        }
        PoseReplyState::Busy => {}
    }
}

fn run_pose_worker(
    path: PathBuf,
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<Option<LiveTrackingSnapshot>>>,
    space_drag_reset_seq: Arc<AtomicU64>,
    haptic_rx: mpsc::Receiver<HapticPulseCmd>,
    feedback: Arc<LiveOpticsAndFeedback>,
) {
    let mut client: Option<PoseV2Client> = None;
    let mut cursor = PoseCursor::EMPTY;
    let mut next_connect = Instant::now();
    let mut probe_proto = PoseProto::V5;
    let mut conn_proto = PoseProto::V5;
    let mut conn_answered = false;
    let mut space_drag = SpaceDrag::default();

    while !stop.load(Ordering::Acquire) {
        if client.is_none() {
            if Instant::now() >= next_connect {
                match PoseV2Client::connect_timeout(&path, CONNECT_TIMEOUT) {
                    Ok(c) => {
                        client = Some(c);
                        cursor = PoseCursor::EMPTY;
                        space_drag.clear();
                        conn_proto = probe_proto;
                        conn_answered = false;
                        feedback.pose_connected.store(true, Ordering::Release);
                    }
                    Err(_) => {
                        next_connect = Instant::now() + Duration::from_millis(25);
                    }
                }
            } else {
                while haptic_rx.try_recv().is_ok() {}
                thread::sleep(Duration::from_millis(2));
                continue;
            }
        }

        let Some(ref mut c) = client else {
            continue;
        };

        let mut pending_haptics = VecDeque::with_capacity(4);
        while let Ok(cmd) = haptic_rx.try_recv() {
            pending_haptics.push_back(cmd);
        }

        match exchange_pose(c, conn_proto, cursor, pending_haptics.pop_front()) {
            Ok(reply) => {
                conn_answered = true;
                if matches!(reply.v4.v3.v2.head.state, PoseReplyState::Busy) {
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                cursor = cursor.after(reply.v4.v3.v2.head);
                apply_pose_reply(&latest, &mut space_drag, &space_drag_reset_seq, reply);
            }
            Err(err) => {
                let fallback = if !conn_answered && closed_by_peer(&err) {
                    match conn_proto {
                        PoseProto::V5 => Some(PoseProto::V4),
                        PoseProto::V4 => Some(PoseProto::V3),
                        PoseProto::V3 => Some(PoseProto::V2),
                        PoseProto::V2 => None,
                    }
                } else {
                    None
                };
                if let Some(next_proto) = fallback {
                    probe_proto = next_proto;
                    next_connect = Instant::now();
                } else {
                    probe_proto = PoseProto::V5;
                    next_connect = Instant::now() + Duration::from_millis(25);
                }
                client = None;
                cursor = PoseCursor::EMPTY;
                feedback.pose_connected.store(false, Ordering::Release);
                continue;
            }
        }

        while let (Some(ref mut c), Some(cmd)) = (&mut client, pending_haptics.pop_front()) {
            match exchange_pose(c, conn_proto, cursor, Some(cmd)) {
                Ok(reply) => {
                    if !matches!(reply.v4.v3.v2.head.state, PoseReplyState::Busy) {
                        cursor = cursor.after(reply.v4.v3.v2.head);
                        apply_pose_reply(&latest, &mut space_drag, &space_drag_reset_seq, reply);
                    }
                }
                Err(_) => {
                    client = None;
                    feedback.pose_connected.store(false, Ordering::Release);
                    break;
                }
            }
        }

        thread::sleep(Duration::from_millis(1));
    }
    feedback.pose_connected.store(false, Ordering::Release);
}

fn send_frame_item(client: &FrameIpcClient, item: FrameWorkItem) -> io::Result<bool> {
    match item {
        FrameWorkItem::RegisterImage { msg, dmabuf_fd } => {
            client.register_image(msg, &dmabuf_fd, false)?;
            Ok(false)
        }
        FrameWorkItem::UnregisterImage(msg) => {
            client.unregister_image(msg, false)?;
            Ok(false)
        }
        FrameWorkItem::SubmitEye {
            msg,
            acquire_sync_fd,
        } => {
            client.submit_eye(msg, acquire_sync_fd.as_ref().map(AsRawFd::as_raw_fd), false)?;
            Ok(true)
        }
        FrameWorkItem::OverlayLayer(msg) => {
            client.update_overlay_layer(msg, false)?;
            Ok(false)
        }
    }
}

fn run_frame_worker(
    path: PathBuf,
    stop: Arc<AtomicBool>,
    queue: Arc<(Mutex<FrameQueue>, Condvar)>,
    feedback: Arc<LiveOpticsAndFeedback>,
) {
    let (lock, cvar) = &*queue;
    let mut client: Option<FrameIpcClient> = None;
    let mut next_connect = Instant::now();

    while !stop.load(Ordering::Acquire) {
        if client.is_none() && Instant::now() >= next_connect {
            match FrameIpcClient::connect_timeout(&path, CONNECT_TIMEOUT) {
                Ok(c) => {
                    let _ = c.set_nonblocking(true);
                    client = Some(c);
                    feedback.frame_connected.store(true, Ordering::Release);
                    if let Ok(mut q) = lock.lock() {
                        q.rewind_for_new_connection();
                    }
                }
                Err(_) => {
                    next_connect = Instant::now() + Duration::from_millis(25);
                }
            }
        }

        if let Some(ref c) = client {
            loop {
                match c.try_recv_server_message() {
                    Ok(Some(FrameServerMessage::Feedback(msg))) => feedback.apply_feedback(msg),
                    Ok(Some(FrameServerMessage::Optics(msg))) => feedback.apply_optics(msg),
                    Ok(Some(FrameServerMessage::Pacing(msg))) => feedback.apply_pacing(msg),
                    Ok(None) => break,
                    Err(_) => {
                        client = None;
                        feedback.frame_connected.store(false, Ordering::Release);
                        next_connect = Instant::now() + Duration::from_millis(25);
                        break;
                    }
                }
            }
        }

        if client.is_none() {
            if let Ok(mut q) = lock.lock() {
                q.drop_droppable();
            }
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
                match send_frame_item(c, next_item) {
                    Ok(was_eye) => {
                        if was_eye {
                            feedback.frames_submitted.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    Err(_) => {
                        client = None;
                        feedback.frame_connected.store(false, Ordering::Release);
                        next_connect = Instant::now() + Duration::from_millis(25);
                        break;
                    }
                }
                item = lock.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            }
        }
    }
    feedback.frame_connected.store(false, Ordering::Release);
}
