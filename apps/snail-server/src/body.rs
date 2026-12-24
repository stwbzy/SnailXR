//! Estimated full-body trackers in the server (FBT plan, stage 3).
//!
//! [`BodyService`] runs inside the tracking sink: every head sample from the
//! Quest goes through `snail_body::BodyEstimator` and the resulting trackers
//! are published next to the head pose in Canal A v3, where `snail-vrclient`
//! exposes them to the game. The estimator costs about a microsecond per
//! sample, so it runs inline on the network thread.
//!
//! [`BodyControl`] is the shared handle the rest of the server uses: the
//! settings applier switches the trackers on/off and changes their settings,
//! stdin and the Quest menu (`BodyCommand`, protocol v0.16) queue actions, and
//! `body status` / `BodyStatus` read the last state. Nothing here ever blocks the tracking path: the service
//! only `try_lock`s the control.
//!
//! `body record` hands a [`BodyRecorder`] to the service through the control;
//! the service then writes every input sample and every estimator event
//! (settings, calibration, floor, feet reset) for `body-lab replay`.
//!
//! Calibration gesture: holding both triggers and both grips for
//! [`GESTURE_HOLD_S`] starts a calibration (stand straight, look ahead). The
//! controllers buzz once when it starts, twice when it succeeds and long when
//! it fails.
//!
//! «Calibrate FBT» in VRChat ([`crate::vrchat_log`]) is answered with a T-pose
//! of the estimated trackers ([`crate::auto_tpose`]).

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Mutex, TryLockError};

use snail_body::recording::RecordingEvent;
use snail_body::skeleton::BodyProportions;
use snail_body::{
    BodyConfig, BodyEstimator, BodyFrame, BodyInput, Calibration, CalibrationStatus, GaitMode,
    MetaSkeleton, MotionHints, Posture, Quat, SupervisedTracker, TrackerPose, TrackerRole,
    Transform, Vec3,
};
use snail_core::{PoseSample, ReferenceSpaceGeneration, SessionId};
use snail_local_ipc::{
    body_flags, BodySnapshot, BodyTrackerState, HapticPulseCmd, LatestPoseInputSlot,
    TouchPlusControllerState, MAX_BODY_TRACKERS,
};
use snail_protocol::{BodyJointsPacket, BodySkeleton};
use snail_runtime::RuntimeTracking;

use crate::auto_tpose::{AutoTPose, TPoseOutcome};
use crate::body_record::{BodyRecorder, BodyRecorderSender};
use crate::body_source::BodySource;
use crate::control::BodyAction;
use crate::meta_body::{self, MetaBodyConfig, MetaBodyDriver, MetaBodyStatus, MetaHead, MetaTick};
use crate::vrchat_log::VrchatEvent;

/// How long both triggers and both grips must be held to start a calibration.
pub const GESTURE_HOLD_S: f64 = 3.0;
/// Maximum tracking gap allowed while holding the calibration gesture.
const GESTURE_MAX_GAP_S: f64 = 0.25;
/// Trigger/grip value that counts as pressed.
const GESTURE_PRESS: f32 = 0.85;
/// Height of the grip pose origin above the floor when a Touch controller
/// rests on the ground (floor recentering).
const CONTROLLER_REST_HEIGHT_M: f32 = 0.05;
/// The floor of a profile is refused outside this range over the tracking
/// floor. Standing it is the real floor; seated, the bed or the seat.
const STANDING_FLOOR_RANGE_M: (f32, f32) = (-0.5, 0.5);
const SEATED_FLOOR_RANGE_M: (f32, f32) = snail_body::config::FLOOR_RANGE_M;
/// Queued actions beyond this are dropped.
const MAX_PENDING_ACTIONS: usize = 8;
/// VRChat log events beyond this are dropped (nobody is streaming).
const MAX_VRCHAT_EVENTS: usize = 16;
/// Bounded queue of finished request answers waiting to be sent to the headset.
const MAX_PENDING_ANSWERS: usize = 16;

/// How a request ended (`BodyStatus` answers on the wire).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BodyAnswer {
    /// The headset's `BodyCommand` sequence, 0 for stdin and the gesture.
    pub request: u32,
    pub ok: bool,
}

/// Last known body tracking state, for `body status` and the Quest menu.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BodyStatus {
    /// Trackers configured (0 = off).
    pub trackers: u8,
    /// Trackers currently published.
    pub publishing: u8,
    pub calibrated: bool,
    /// Progress `0..=1` while a calibration runs.
    pub calibrating: Option<f32>,
    pub height_m: f32,
    pub floor_y: f32,
    pub posture: Option<Posture>,
    pub steps: u64,
    /// The last finished request and how many have finished so far.
    pub last_answer: Option<BodyAnswer>,
    pub answers: u32,
    /// Set while the trackers come from Meta body tracking.
    pub meta: Option<MetaBodyStatus>,
}

impl BodyStatus {
    /// One operator line (`body status`).
    pub fn line(&self) -> String {
        if self.trackers == 0 {
            return "BODY off (fbt 3|6|8 turns it on)".to_owned();
        }
        if let Some(meta) = &self.meta {
            return format!(
                "BODY meta trackers={} publishing={} held={} calibration={:?} fidelity={:?}",
                self.trackers,
                self.publishing,
                meta.held.count_ones(),
                meta.calibration,
                meta.fidelity
            );
        }
        let calibration = match (self.calibrating, self.calibrated) {
            (Some(p), _) => format!("calibrating {:.0} %", p * 100.0),
            (None, true) => format!("calibrated height={:.2}m", self.height_m),
            (None, false) => format!(
                "not calibrated (assumed height={:.2}m; hold both triggers + grips {GESTURE_HOLD_S:.0} s)",
                self.height_m
            ),
        };
        let posture = self.posture.map_or("-", posture_name);
        format!(
            "BODY trackers={} publishing={} {calibration} floor={:+.3}m posture={posture} steps={}",
            self.trackers, self.publishing, self.floor_y, self.steps
        )
    }

    /// This state as a protocol v0.16 `BodyStatus`.
    pub fn to_wire(
        &self,
        sequence: u32,
        result: snail_protocol::BodyResult,
    ) -> snail_protocol::BodyStatus {
        let trackers = if snail_protocol::BODY_TRACKER_SETS.contains(&self.trackers) {
            self.trackers
        } else {
            0
        };
        snail_protocol::BodyStatus {
            sequence: snail_protocol::Sequence::new(sequence),
            result,
            calibrated: self.calibrated,
            calibrating_percent: self
                .calibrating
                .map(|p| (p.clamp(0.0, 1.0) * 100.0).round() as u8),
            posture: match self.posture {
                None => snail_protocol::BodyPosture::Unknown,
                Some(Posture::Standing) => snail_protocol::BodyPosture::Standing,
                Some(Posture::Crouching) => snail_protocol::BodyPosture::Crouching,
                Some(Posture::Sitting) => snail_protocol::BodyPosture::Sitting,
                Some(Posture::Lying) => snail_protocol::BodyPosture::Lying,
            },
            trackers,
            publishing: self.publishing.min(trackers).min(MAX_BODY_TRACKERS as u8),
            height_mm: if self.height_m.is_finite() {
                (self.height_m * 1000.0)
                    .round()
                    .clamp(0.0, f32::from(u16::MAX)) as u16
            } else {
                0
            },
        }
    }
}

fn posture_name(posture: Posture) -> &'static str {
    match posture {
        Posture::Standing => "standing",
        Posture::Crouching => "crouching",
        Posture::Sitting => "sitting",
        Posture::Lying => "lying",
    }
}

/// A floor measured with the lower controller, for the settings of its profile.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MeasuredFloor {
    pub seated: bool,
    /// Over the tracking floor.
    pub mm: i16,
}

#[derive(Debug)]
struct ControlInner {
    config: Option<BodyConfig>,
    /// Meta body source; never set together with `config`.
    meta: Option<MetaBodyConfig>,
    /// Bumped on every `set_config` and `set_meta_config`.
    serial: u64,
    /// Queued actions with the request that asked for them.
    actions: Vec<(BodyAction, u32)>,
    /// What VRChat's log said since the last sample.
    vrchat_events: Vec<VrchatEvent>,
    status: BodyStatus,
    /// Floor measured with a controller and not yet stored in the settings.
    measured_floor: Option<MeasuredFloor>,
    /// Answers not yet sent over TCP to the headset.
    pending_answers: VecDeque<BodyAnswer>,
    /// Active recording owned on the control/stdin side so `stop_recording()`
    /// flushes and joins immediately even when no headset is streaming.
    active_recorder: Option<BodyRecorder>,
    /// Sender handed to the service: `Some(Some)` starts, `Some(None)` stops.
    recorder_update: Option<Option<BodyRecorderSender>>,
}

impl ControlInner {
    /// Shows new settings before the service applies them.
    fn settings_changed(&mut self) {
        let set = self
            .config
            .map(|c| c.trackers)
            .or(self.meta.map(|m| m.trackers));
        self.status.trackers = set.map_or(0, |set| set.count());
        if set.is_none() {
            self.status.publishing = 0;
        }
        if self.meta.is_none() {
            self.status.meta = None;
        }
    }
}

/// Shared handle between the settings applier, the operator and the service.
#[derive(Debug)]
pub struct BodyControl {
    inner: Mutex<ControlInner>,
    /// Fixed at server startup. Only the estimated source uses this setting.
    gait: GaitMode,
}

impl BodyControl {
    /// `None` starts with body tracking off.
    pub fn new(config: Option<BodyConfig>) -> Self {
        Self {
            gait: GaitMode::Original,
            inner: Mutex::new(ControlInner {
                config,
                meta: None,
                serial: 1,
                actions: Vec::new(),
                vrchat_events: Vec::new(),
                measured_floor: None,
                pending_answers: VecDeque::new(),
                active_recorder: None,
                recorder_update: None,
                status: BodyStatus {
                    trackers: config.map_or(0, |c| c.trackers.count()),
                    ..BodyStatus::default()
                },
            }),
        }
    }

    /// Opt in before sharing this control with the tracking thread.
    pub fn with_gait_mode(mut self, gait: GaitMode) -> Self {
        self.gait = gait;
        self
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ControlInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// New settings; the service picks them up on its next sample.
    pub fn set_config(&self, config: Option<BodyConfig>) {
        let mut inner = self.lock();
        if inner.config != config {
            inner.config = config;
            inner.serial += 1;
            inner.settings_changed();
        }
    }

    /// New settings of the Meta body source.
    pub fn set_meta_config(&self, meta: Option<MetaBodyConfig>) {
        let mut inner = self.lock();
        if inner.meta != meta {
            inner.meta = meta;
            inner.serial += 1;
            inner.settings_changed();
        }
    }

    /// The estimator or the Meta source is on.
    pub fn is_on(&self) -> bool {
        let inner = self.lock();
        inner.config.is_some() || inner.meta.is_some()
    }

    pub fn config(&self) -> Option<BodyConfig> {
        self.lock().config
    }

    /// Queues a one-shot action ([`BodyAction::Status`] is answered by
    /// [`Self::status`] instead). `false` when the queue is full.
    pub fn push_action(&self, action: BodyAction) -> bool {
        self.push_request(action, 0)
    }

    /// Like [`Self::push_action`] for the headset's `BodyCommand` `request`;
    /// its outcome comes back in [`BodyStatus::last_answer`] and the pending
    /// answer queue.
    pub fn push_request(&self, action: BodyAction, request: u32) -> bool {
        let mut inner = self.lock();
        if inner.actions.len() >= MAX_PENDING_ACTIONS {
            return false;
        }
        inner.actions.push((action, request));
        true
    }

    /// Queues what [`crate::vrchat_log`] saw for the next sample.
    pub fn push_vrchat_event(&self, event: VrchatEvent) {
        let mut inner = self.lock();
        if inner.vrchat_events.len() < MAX_VRCHAT_EVENTS {
            inner.vrchat_events.push(event);
        }
    }

    /// Forgets queued events when the headset session ends.
    fn clear_vrchat_events(&self) {
        self.lock().vrchat_events.clear();
    }

    /// The floor measured since the last call, for the caller to store.
    pub fn take_measured_floor(&self) -> Option<MeasuredFloor> {
        self.lock().measured_floor.take()
    }

    pub fn status(&self) -> BodyStatus {
        self.lock().status
    }

    /// Non-blocking read of the current status + draining any pending answers
    /// (for the hot network loop in `synthetic.rs`).
    pub fn try_status_and_drain_answers(&self) -> Option<(BodyStatus, Vec<BodyAnswer>)> {
        let mut inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        let answers: Vec<BodyAnswer> = inner.pending_answers.drain(..).collect();
        Some((inner.status, answers))
    }

    /// Discards answers left over from an ended headset session.
    pub fn discard_pending_answers(&self) {
        self.lock().pending_answers.clear();
    }

    /// Starts recording the estimator input into `path` (a new file);
    /// replaces and flushes any running recording.
    pub fn start_recording(&self, path: &Path) -> std::io::Result<()> {
        let recorder = BodyRecorder::start(path)?;
        let sender = recorder.sender();
        let previous = {
            let mut inner = self.lock();
            inner.recorder_update = Some(Some(sender));
            inner.active_recorder.replace(recorder)
        };
        if let Some(prev) = previous {
            prev.stop();
        }
        Ok(())
    }

    /// Stops, flushes and joins the recording immediately (even with no
    /// headset streaming); `false` when none was running.
    pub fn stop_recording(&self) -> bool {
        let active = {
            let mut inner = self.lock();
            inner.recorder_update = Some(None);
            inner.active_recorder.take()
        };
        match active {
            Some(recorder) => {
                let was_alive = recorder.is_alive();
                recorder.stop();
                was_alive
            }
            None => false,
        }
    }

    /// Takes the queued requests, as the service would (tests).
    #[cfg(test)]
    pub(crate) fn take_requests_for_test(&self) -> Vec<(BodyAction, u32)> {
        std::mem::take(&mut self.lock().actions)
    }

    /// Records the outcome of `request`, as the service would (tests).
    #[cfg(test)]
    pub(crate) fn finish_request_for_test(&self, request: u32, ok: bool) {
        let mut inner = self.lock();
        let answer = BodyAnswer { request, ok };
        inner.status.last_answer = Some(answer);
        inner.status.answers = inner.status.answers.wrapping_add(1);
        if inner.pending_answers.len() >= MAX_PENDING_ANSWERS {
            inner.pending_answers.pop_front();
        }
        inner.pending_answers.push_back(answer);
    }
}

/// Edge detector for the calibration gesture.
#[derive(Clone, Copy, Debug)]
struct CalibrationGesture {
    held_since: Option<f64>,
    last_time_s: Option<f64>,
    /// Cleared when the gesture fires; set again once it is released.
    armed: bool,
}

impl CalibrationGesture {
    const fn new() -> Self {
        Self {
            held_since: None,
            last_time_s: None,
            armed: true,
        }
    }

    fn reset(&mut self) {
        self.held_since = None;
        self.last_time_s = None;
        self.armed = true;
    }

    fn pressed(controllers: &[TouchPlusControllerState; 2]) -> bool {
        controllers
            .iter()
            .all(|c| c.connected && c.trigger >= GESTURE_PRESS && c.grip >= GESTURE_PRESS)
    }

    /// `true` once per hold, when it has lasted [`GESTURE_HOLD_S`] without a tracking gap.
    fn update(&mut self, time_s: f64, controllers: &[TouchPlusControllerState; 2]) -> bool {
        if !time_s.is_finite() {
            return false;
        }
        let gap = self
            .last_time_s
            .is_some_and(|prev| time_s < prev || time_s - prev > GESTURE_MAX_GAP_S);
        self.last_time_s = Some(time_s);
        if gap {
            self.held_since = None;
        }
        if !Self::pressed(controllers) {
            self.held_since = None;
            self.armed = true;
            return false;
        }
        let since = *self.held_since.get_or_insert(time_s);
        if self.armed && time_s - since >= GESTURE_HOLD_S {
            self.armed = false;
            return true;
        }
        false
    }
}

/// Drives the estimator (or supervises Meta's body) from tracking samples and
/// publishes its trackers.
pub struct BodyService {
    control: std::sync::Arc<BodyControl>,
    seen_serial: u64,
    estimator: Option<BodyEstimator>,
    /// Meta body source; never on together with `estimator`.
    meta: Option<MetaBodyDriver>,
    /// Last rest pose the headset sent, kept while another source is active.
    meta_skeleton: Option<MetaSkeleton>,
    /// `BodySnapshot::revision` of the Meta trackers.
    meta_revision: u32,
    /// Kept while switched off, so turning it back on needs no new calibration.
    saved_calibration: Option<Calibration>,
    /// Measured floor waiting for the control lock.
    measured_floor: Option<MeasuredFloor>,
    gesture: CalibrationGesture,
    last_published: u8,
    /// World shift of the last published body block.
    last_world_y: f32,
    /// Request that started the running calibration (0 = stdin/gesture).
    calibration_request: Option<u32>,
    last_answer: Option<BodyAnswer>,
    answers: u32,
    /// Answers buffered locally until `control.inner.try_lock()` succeeds.
    unsent_answers: VecDeque<BodyAnswer>,
    recorder: Option<BodyRecorderSender>,
    /// Delayed second buzz for calibration success: `(fire_at_s, duration_s, amplitude)`.
    pending_buzz: Option<(f64, f32, f32)>,
    last_session_id: Option<SessionId>,
    last_generation: Option<ReferenceSpaceGeneration>,
    /// T-pose for VRChat's full-body calibration.
    auto_tpose: AutoTPose,
    vrchat_events: Vec<VrchatEvent>,
    /// Only writes the body block while the estimator is the active source.
    gate: Option<std::sync::Arc<crate::body_source::BodySourceGate>>,
}

impl BodyService {
    pub fn new(control: std::sync::Arc<BodyControl>) -> Self {
        Self {
            control,
            seen_serial: 0,
            estimator: None,
            meta: None,
            meta_skeleton: None,
            meta_revision: 0,
            saved_calibration: None,
            measured_floor: None,
            gesture: CalibrationGesture::new(),
            last_published: 0,
            last_world_y: 0.0,
            calibration_request: None,
            last_answer: None,
            answers: 0,
            unsent_answers: VecDeque::new(),
            recorder: None,
            pending_buzz: None,
            last_session_id: None,
            last_generation: None,
            auto_tpose: AutoTPose::default(),
            vrchat_events: Vec::new(),
            gate: None,
        }
    }

    /// Publishes through `gate`: nothing is written unless the estimator or
    /// Meta is the active body source.
    pub fn with_gate(mut self, gate: std::sync::Arc<crate::body_source::BodySourceGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Called when tracking is cleared/invalidated (disconnect, expiry, recenter).
    pub fn on_clear(&mut self) {
        self.gesture.reset();
        self.auto_tpose.cancel();
        self.pending_buzz = None;
        self.last_published = 0;
        self.last_world_y = 0.0;
        if let Some(est) = &mut self.estimator {
            est.cancel_calibration();
        }
        self.suspend_meta();
        if let Some(request) = self.calibration_request.take() {
            self.answer(request, false);
        }
        if let Ok(mut inner) = self.control.inner.try_lock() {
            inner.status.publishing = 0;
            inner.status.calibrating = None;
            inner.status.posture = None;
            flush_answers_locked(
                &mut self.unsent_answers,
                self.last_answer,
                self.answers,
                &mut inner,
            );
        }
    }

    /// The user took the headset off: the caller invalidated the slot, body
    /// block included.
    pub fn on_absent(&mut self) {
        self.last_world_y = 0.0;
        if self.meta.is_some() {
            self.last_published = 0;
            self.auto_tpose.cancel();
            self.suspend_meta();
        }
    }

    /// The Meta body waits frozen for the user to be back.
    fn suspend_meta(&mut self) {
        if let Some(meta) = &mut self.meta {
            meta.suspend();
            self.meta_revision = self.meta_revision.wrapping_add(1);
        }
    }

    fn reset_meta(&mut self) {
        if let Some(meta) = &mut self.meta {
            meta.reset();
            self.meta_revision = self.meta_revision.wrapping_add(1);
        }
    }

    /// Rest pose of the body the headset tracks.
    pub fn on_body_skeleton(&mut self, message: &BodySkeleton) {
        let Some(skeleton) = meta_body::skeleton(message) else {
            eprintln!("BODY meta: the headset sent a broken skeleton, ignored");
            return;
        };
        if self.meta_skeleton == Some(skeleton) {
            return;
        }
        self.meta_skeleton = Some(skeleton);
        if let Some(meta) = &mut self.meta {
            meta.set_skeleton(skeleton);
        }
    }

    /// Joints of one headset frame; they follow the head sample of that frame.
    pub fn on_body_joints(&mut self, packet: &BodyJointsPacket, slot: &LatestPoseInputSlot) {
        let Some(meta) = &mut self.meta else { return };
        let Some(trackers) = meta.joints(packet) else {
            return;
        };
        self.publish_meta(trackers, packet.pose_time.as_nanos(), slot);
    }

    /// A head sample with the Meta source on.
    fn tick_meta(&mut self, head: MetaHead, slot: &LatestPoseInputSlot) {
        let Some(meta) = &mut self.meta else { return };
        match meta.tick(head) {
            MetaTick::Keep => {}
            MetaTick::Hold(trackers) => self.publish_meta(trackers, head.headset_ns, slot),
            MetaTick::Lost => self.publish(slot, BodySnapshot::EMPTY),
        }
        let Some(meta) = &self.meta else { return };
        let info = meta.status();
        self.write_status(BodyStatus {
            trackers: meta.config().trackers.count(),
            publishing: self.last_published,
            calibrated: info.calibration == snail_protocol::BodyCalibration::Valid,
            meta: Some(info),
            ..BodyStatus::default()
        });
    }

    fn publish_meta(
        &mut self,
        supervised: Vec<SupervisedTracker>,
        headset_ns: u64,
        slot: &LatestPoseInputSlot,
    ) {
        let Some(meta) = &self.meta else { return };
        let Some(head) = meta.head().copied() else {
            return;
        };
        let pose_time_pc_ns = head.to_pc(headset_ns);
        let mut trackers: Vec<TrackerPose> = supervised.iter().map(|t| t.tracker).collect();
        let mut held: Vec<TrackerRole> = supervised
            .iter()
            .filter(|t| t.held)
            .map(|t| t.tracker.role)
            .collect();
        if self.auto_tpose.is_running() {
            if let Some(pose) = &head.pose {
                let time_s = pose_time_pc_ns as f64 * 1.0e-9;
                self.auto_tpose.apply(&mut trackers, pose, time_s);
                held.clear();
            }
        }
        let snapshot = trackers_snapshot(
            BodySnapshot {
                revision: self.meta_revision,
                source_sequence: head.sequence,
                pose_time_pc_ns,
                calibrated: true,
                ..BodySnapshot::EMPTY
            },
            &trackers,
            |role| held.contains(&role),
        );
        self.publish(slot, snapshot);
    }

    /// One head sample (already published to the head slot). `controllers`
    /// are the Canal A controller states of the same sample.
    pub fn on_tracking(
        &mut self,
        tracking: &RuntimeTracking,
        controllers: &[TouchPlusControllerState; 2],
        slot: &LatestPoseInputSlot,
    ) {
        if let Some(gate) = &self.gate {
            gate.flush_pending(slot);
        }
        let time_s = tracking.pose_time_pc.as_nanos() as f64 * 1.0e-9;

        // Handle headset session reconnects and Meta reference-space recenters cleanly.
        let new_session = self
            .last_session_id
            .is_some_and(|prev| prev != tracking.session_id);
        let new_generation = self
            .last_generation
            .is_some_and(|prev| prev != tracking.reference_space_generation());
        if new_session || new_generation {
            self.auto_tpose.cancel();
        }
        if new_session {
            self.reset_meta();
            // Whatever VRChat asked for while nobody was streaming is stale.
            self.control.clear_vrchat_events();
            self.gesture.reset();
            self.pending_buzz = None;
            self.calibration_request = None;
            self.unsent_answers.clear();
            if let Some(est) = &mut self.estimator {
                est.cancel_calibration();
                est.reset_pose();
            }
            if let Ok(mut inner) = self.control.inner.try_lock() {
                inner.pending_answers.clear();
            }
        } else if new_generation {
            self.gesture.reset();
            self.pending_buzz = None;
            if let Some(est) = &mut self.estimator {
                est.cancel_calibration();
                est.reset_pose();
            }
            if let Some(request) = self.calibration_request.take() {
                self.answer(request, false);
            }
        }
        self.last_session_id = Some(tracking.session_id);
        self.last_generation = Some(tracking.reference_space_generation());

        if let Some((fire_at, duration_s, amplitude)) = self.pending_buzz {
            if time_s >= fire_at {
                self.pending_buzz = None;
                buzz_now(slot, duration_s, amplitude);
            }
        }

        let input = BodyInput {
            time_s,
            head: transform(&tracking.source.head),
            left_hand: controllers[0]
                .connected
                .then(|| transform(&controllers[0].sample))
                .flatten(),
            right_hand: controllers[1]
                .connected
                .then(|| transform(&controllers[1].sample))
                .flatten(),
        }
        .sanitized();
        let actions = self.sync_control();
        for (action, request) in actions {
            self.run_action(action, request, &input, slot);
        }
        self.run_auto_tpose(&input, slot);
        // Calibration gesture (both triggers + grips for 3 s) is only armed while
        // uncalibrated so two closed fists in VRChat cannot overwrite calibration.
        let gesture_ready = self
            .estimator
            .as_ref()
            .is_some_and(|est| est.calibration().is_none());
        if self.gesture.update(time_s, controllers) && gesture_ready {
            if let Some(est) = &mut self.estimator {
                println!("BODY calibration gesture: stand straight and look ahead");
                est.start_calibration();
                if let Some(previous) = self.calibration_request.replace(0) {
                    self.answer(previous, false);
                }
                self.record(RecordingEvent::Calibrate);
                buzz_now(slot, 0.08, 0.5);
            }
        }
        if let Some(recorder) = &self.recorder {
            if !recorder.sample(&input) {
                self.recorder = None;
            }
        }

        if self.meta.is_some() {
            if let Some(request) = self.calibration_request.take() {
                self.answer(request, false);
            }
            self.tick_meta(
                MetaHead {
                    pose: input.head,
                    ..meta_head(tracking)
                },
                slot,
            );
            return;
        }
        let Some(est) = &mut self.estimator else {
            self.publish(slot, BodySnapshot::EMPTY);
            if let Some(request) = self.calibration_request.take() {
                self.answer(request, false);
            }
            self.write_status(BodyStatus {
                trackers: 0,
                ..BodyStatus::default()
            });
            return;
        };
        let update = if est.gait_mode() == GaitMode::Hybrid {
            est.update_with_motion(&input, motion_hints(&tracking.source.head, controllers))
        } else {
            est.update(&input)
        };
        let mut calibrating = None;
        let mut finished = None;
        match update.calibration {
            Some(CalibrationStatus::Collecting { progress, .. }) => {
                calibrating = Some(progress);
            }
            Some(CalibrationStatus::Done(cal)) => {
                println!(
                    "BODY calibrated: height={:.2}m (eye {:.2}m)",
                    cal.proportions.height,
                    cal.eye_height()
                );
                buzz_now(slot, 0.06, 0.6);
                self.pending_buzz = Some((time_s + 0.15, 0.06, 0.6));
                finished = Some(true);
            }
            Some(CalibrationStatus::Failed(problem)) => {
                eprintln!("BODY calibration failed: {problem}");
                buzz_now(slot, 0.4, 0.8);
                finished = Some(false);
            }
            None => {}
        }
        let mut frame = update.frame;
        if let (Some(frame), Some(head)) = (&mut frame, &input.head) {
            self.auto_tpose.apply(&mut frame.trackers, head, time_s);
        }
        let mut snapshot = frame.as_ref().map_or(BodySnapshot::EMPTY, |frame| {
            to_snapshot(frame, tracking.sequence, tracking.pose_time_pc.as_nanos())
        });
        lower_world(&mut snapshot, est.floor_y());
        let status = BodyStatus {
            trackers: est.config().trackers.count(),
            publishing: snapshot.count,
            calibrated: est.calibration().is_some(),
            calibrating,
            height_m: est.calibration().map_or_else(
                || {
                    est.config()
                        .user_height_m
                        .unwrap_or(snail_body::estimator::DEFAULT_HEIGHT_M)
                },
                |c| c.proportions.height,
            ),
            floor_y: est.floor_y(),
            posture: frame.as_ref().map(|f| f.posture.current),
            steps: est.steps_taken(),
            ..BodyStatus::default()
        };
        self.publish(slot, snapshot);
        if let Some(ok) = finished {
            let request = self.calibration_request.take().unwrap_or(0);
            self.answer(request, ok);
        }
        self.write_status(status);
    }

    /// Who this service publishes for.
    fn source(&self) -> BodySource {
        if self.meta.is_some() {
            BodySource::Meta
        } else {
            BodySource::Estimated
        }
    }

    /// Hands VRChat the T-pose it asks for; only with the estimator or Meta
    /// driving the trackers and the headset tracked.
    fn run_auto_tpose(&mut self, input: &BodyInput, slot: &LatestPoseInputSlot) {
        let events = std::mem::take(&mut self.vrchat_events);
        let driving = self
            .gate
            .as_ref()
            .is_none_or(|gate| gate.active() == self.source());
        let ready = match (&self.meta, &self.estimator) {
            (Some(meta), _) => meta.status().active != 0,
            (None, Some(est)) => !est.is_calibrating(),
            (None, None) => false,
        };
        if !driving || !ready || input.head.is_none() {
            return self.auto_tpose.cancel();
        }
        for event in events {
            match event {
                VrchatEvent::CalibrationStarted => {
                    println!("BODY VRChat calibration: T-pose sent, look straight ahead");
                    let template = match (&self.meta, &self.estimator) {
                        (Some(meta), _) => meta.t_pose().unwrap_or_default(),
                        (None, Some(est)) => est.t_pose(),
                        (None, None) => Vec::new(),
                    };
                    if let Some(meta) = &mut self.meta {
                        meta.release_legs();
                    }
                    self.auto_tpose.start(template, input.time_s);
                    buzz_now(slot, 0.08, 0.5);
                }
                VrchatEvent::Measured => self.auto_tpose.measured(),
                VrchatEvent::AvatarReloaded => self.auto_tpose.cancel(),
            }
        }
        match self.auto_tpose.update(input.time_s) {
            Some(TPoseOutcome::Calibrated) => {
                println!("BODY VRChat calibration: done");
                buzz_now(slot, 0.06, 0.6);
                self.pending_buzz = Some((input.time_s + 0.15, 0.06, 0.6));
            }
            Some(TPoseOutcome::NoAnswer) => {
                eprintln!(
                    "BODY VRChat calibration: no answer from VRChat; stand in T-pose and pull both triggers"
                );
                buzz_now(slot, 0.4, 0.8);
            }
            None => {}
        }
    }

    /// The controllers as the game must see them: during VRChat's calibration
    /// the triggers are pulled for the user, and behind the system menu the
    /// hands go with the frozen body. Comes before [`Self::on_tracking`] with
    /// the same sample.
    pub fn filter_controllers(
        &mut self,
        tracking: &RuntimeTracking,
        controllers: &mut [TouchPlusControllerState; 2],
    ) {
        let same_session = self
            .last_session_id
            .is_none_or(|last| last == tracking.session_id);
        if let Some(meta) = self.meta.as_mut().filter(|_| same_session) {
            meta.hold_hands(&meta_head(tracking), controllers);
        }
        self.auto_tpose.filter_controllers(controllers);
    }

    fn answer(&mut self, request: u32, ok: bool) {
        let answer = BodyAnswer { request, ok };
        self.last_answer = Some(answer);
        self.answers = self.answers.wrapping_add(1);
        if self.unsent_answers.len() >= MAX_PENDING_ANSWERS {
            self.unsent_answers.pop_front();
        }
        self.unsent_answers.push_back(answer);
    }

    /// Publishes `status` (with the answers) without blocking; a busy lock
    /// only delays it to the next sample.
    fn write_status(&mut self, status: BodyStatus) {
        if let Ok(mut inner) = self.control.inner.try_lock() {
            inner.status = BodyStatus {
                last_answer: self.last_answer,
                answers: self.answers,
                ..status
            };
            flush_answers_locked(
                &mut self.unsent_answers,
                self.last_answer,
                self.answers,
                &mut inner,
            );
        }
    }

    /// Applies new settings and takes the queued actions, without blocking.
    fn sync_control(&mut self) -> Vec<(BodyAction, u32)> {
        let control = std::sync::Arc::clone(&self.control);
        let mut inner = match control.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return Vec::new(),
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if inner.serial != self.seen_serial {
            self.seen_serial = inner.serial;
            self.apply_config(inner.config);
            self.apply_meta_config(inner.meta);
        }
        if let Some(recorder) = inner.recorder_update.take() {
            self.recorder = recorder;
            self.record_state();
        }
        if let Some(floor) = self.measured_floor.take() {
            inner.measured_floor = Some(floor);
        }
        self.vrchat_events.append(&mut inner.vrchat_events);
        std::mem::take(&mut inner.actions)
    }

    /// Writes `event` to the running recording.
    fn record(&mut self, event: RecordingEvent) {
        if let Some(recorder) = &self.recorder {
            if !recorder.event(&event) {
                self.recorder = None;
            }
        }
    }

    /// Writes the whole estimator state, so a replay starts from it.
    fn record_state(&mut self) {
        let Some(est) = &self.estimator else {
            self.record(RecordingEvent::Config(None));
            return;
        };
        let config = *est.config();
        let state = est.calibration().map_or_else(
            || RecordingEvent::Floor(est.floor_y()),
            |cal| RecordingEvent::Calibration(*cal),
        );
        self.record(RecordingEvent::Config(Some(config)));
        self.record(state);
    }

    fn apply_config(&mut self, config: Option<BodyConfig>) {
        // The running T-pose belongs to the old body.
        self.auto_tpose.cancel();
        match (config, &mut self.estimator) {
            (None, Some(est)) => {
                self.saved_calibration = est.calibration().copied();
                self.estimator = None;
                self.record(RecordingEvent::Config(None));
            }
            (None, None) => {}
            (Some(config), Some(est)) => match est.set_config(config) {
                Ok(()) => self.record(RecordingEvent::Config(Some(config))),
                Err(error) => eprintln!("BODY settings rejected: {error}"),
            },
            (Some(config), None) => match BodyEstimator::new(config) {
                Ok(mut est) => {
                    est.set_gait_mode(self.control.gait);
                    println!("BODY estimated gait = {}", self.control.gait.as_str());
                    if let Some(mut cal) = self.saved_calibration {
                        // A configured height wins over the calibrated one.
                        if let Some(height) = config.user_height_m {
                            cal.proportions = BodyProportions::from_height(height);
                        }
                        est.set_calibration(cal);
                    }
                    est.set_floor_y(config.floor_y);
                    self.estimator = Some(est);
                    self.record_state();
                }
                Err(error) => eprintln!("BODY settings rejected: {error}"),
            },
        }
    }

    fn apply_meta_config(&mut self, config: Option<MetaBodyConfig>) {
        match (config, &mut self.meta) {
            (None, None) => return,
            (None, Some(_)) => self.meta = None,
            (Some(config), Some(meta)) => {
                if *meta.config() == config {
                    return;
                }
                meta.set_config(config);
            }
            (Some(config), None) => {
                self.meta = Some(MetaBodyDriver::new(config, self.meta_skeleton));
            }
        }
        self.meta_revision = self.meta_revision.wrapping_add(1);
    }

    fn run_action(
        &mut self,
        action: BodyAction,
        request: u32,
        input: &BodyInput,
        slot: &LatestPoseInputSlot,
    ) {
        let Some(est) = &mut self.estimator else {
            if action != BodyAction::Status {
                if self.meta.is_some() {
                    eprintln!("BODY meta: calibration, floor and feet belong to the headset");
                } else {
                    eprintln!("BODY is off (fbt 3|6|8 turns it on)");
                }
                self.answer(request, false);
            }
            return;
        };
        match action {
            BodyAction::Calibrate => {
                println!("BODY calibrating: stand straight and look ahead");
                est.start_calibration();
                self.record(RecordingEvent::Calibrate);
                if let Some(previous) = self.calibration_request.replace(request) {
                    // A new calibration replaces one still running.
                    self.answer(previous, false);
                }
                buzz_now(slot, 0.08, 0.5);
            }
            BodyAction::ResetFeet => {
                est.reset_pose();
                self.record(RecordingEvent::ResetFeet);
                println!("BODY feet reset");
                self.answer(request, true);
            }
            BodyAction::RecenterFloor => {
                let seated = est.config().seated;
                let range = if seated {
                    SEATED_FLOOR_RANGE_M
                } else {
                    STANDING_FLOOR_RANGE_M
                };
                let lowest = [input.left_hand, input.right_hand]
                    .into_iter()
                    .flatten()
                    .map(|t| t.position.y)
                    .reduce(f32::min);
                let ok = match lowest {
                    Some(y) if (range.0..=range.1).contains(&(y - CONTROLLER_REST_HEIGHT_M)) => {
                        // Whole millimetres, as the settings keep it.
                        let mm = ((y - CONTROLLER_REST_HEIGHT_M) * 1000.0).round() as i16;
                        let floor = f32::from(mm) / 1000.0;
                        est.set_floor_y(floor);
                        self.measured_floor = Some(MeasuredFloor { seated, mm });
                        self.record(RecordingEvent::Floor(floor));
                        println!("BODY floor set to {floor:+.3}m");
                        buzz_now(slot, 0.06, 0.5);
                        true
                    }
                    Some(y) => {
                        eprintln!(
                            "BODY floor not changed: the lower controller is {y:.2}m high (rest it on the floor)"
                        );
                        false
                    }
                    None => {
                        eprintln!("BODY floor not changed: no controller is tracked");
                        false
                    }
                };
                self.answer(request, ok);
            }
            BodyAction::Status => {}
        }
    }

    fn publish(&mut self, slot: &LatestPoseInputSlot, snapshot: BodySnapshot) {
        let source = self.source();
        if let Some(gate) = &self.gate {
            if gate.active() != source {
                // Another source owns the block (the switch emptied it).
                self.last_published = 0;
                self.last_world_y = 0.0;
                return;
            }
        }
        let world_y = snapshot.world_y_offset_m;
        if snapshot.count == 0 && self.last_published == 0 && world_y == self.last_world_y {
            return;
        }
        let written = match &self.gate {
            Some(gate) => gate.publish(source, slot, snapshot).unwrap_or(false),
            None => slot.try_publish_body(snapshot).is_ok(),
        };
        if written {
            if (snapshot.count == 0) != (self.last_published == 0) {
                println!(
                    "BODY trackers {}",
                    if snapshot.count == 0 {
                        "disconnected".to_owned()
                    } else {
                        format!("connected ({})", snapshot.count)
                    }
                );
            }
            self.last_published = snapshot.count;
            self.last_world_y = world_y;
        }
    }
}

/// Moves locally buffered answers into the shared control queue.
fn flush_answers_locked(
    unsent: &mut VecDeque<BodyAnswer>,
    last_answer: Option<BodyAnswer>,
    answers: u32,
    inner: &mut ControlInner,
) {
    inner.status.last_answer = last_answer;
    inner.status.answers = answers;
    while let Some(answer) = unsent.pop_front() {
        if inner.pending_answers.len() >= MAX_PENDING_ANSWERS {
            inner.pending_answers.pop_front();
        }
        inner.pending_answers.push_back(answer);
    }
}

fn meta_head(tracking: &RuntimeTracking) -> MetaHead {
    MetaHead {
        pose: transform(&tracking.source.head),
        headset_ns: tracking.source.pose_time.as_nanos(),
        pc_ns: tracking.pose_time_pc.as_nanos(),
        generation: tracking.reference_space_generation().get(),
        sequence: tracking.sequence,
    }
}

/// OpenXR can supply valid poses while inferring a lost component. Keep
/// that distinction for hybrid step timing without changing the IK input.
fn motion_hints(head: &PoseSample, controllers: &[TouchPlusControllerState; 2]) -> MotionHints {
    let tracked = |sample: &PoseSample| {
        sample.validity.position.is_tracked() && sample.validity.orientation.is_tracked()
    };
    let [x, y, z] = head.pose.linear_velocity;
    let velocity = Vec3::new(x, y, z);
    MotionHints {
        head_velocity: (tracked(head)
            && head.validity.linear_velocity_valid
            && velocity.is_finite())
        .then_some(velocity),
        tracked_hands: controllers
            .each_ref()
            .map(|c| c.connected && tracked(&c.sample)),
    }
}

/// Tracked pose as an estimator transform; `None` unless position and
/// orientation are both valid.
fn transform(sample: &PoseSample) -> Option<Transform> {
    if !sample.validity.position.is_valid() || !sample.validity.orientation.is_valid() {
        return None;
    }
    let [x, y, z] = sample.pose.position;
    let [qx, qy, qz, qw] = sample.pose.orientation;
    let t = Transform::new(Vec3::new(x, y, z), Quat::new(qx, qy, qz, qw));
    t.is_finite().then_some(t)
}

fn to_snapshot(frame: &BodyFrame, sequence: u32, pose_time_pc_ns: u64) -> BodySnapshot {
    trackers_snapshot(
        BodySnapshot {
            revision: frame.revision,
            source_sequence: sequence,
            pose_time_pc_ns,
            calibrated: frame.calibrated,
            posture: frame.posture.current.id(),
            count: 0,
            ..BodySnapshot::EMPTY
        },
        &frame.trackers,
        |_| frame.held,
    )
}

/// Makes the floor of the profile the floor of the game: the trackers go down
/// by it here, the headset and the controllers in the game's runtime. Kept
/// without trackers, so losing them does not lift the player.
fn lower_world(snapshot: &mut BodySnapshot, floor_y: f32) {
    if floor_y == 0.0 {
        return;
    }
    snapshot.world_y_offset_m = -floor_y;
    for tracker in &mut snapshot.trackers[..usize::from(snapshot.count)] {
        tracker.pose.position[1] -= floor_y;
    }
}

/// `snapshot` with `trackers` in it, or empty if one of them is broken.
fn trackers_snapshot(
    mut snapshot: BodySnapshot,
    trackers: &[TrackerPose],
    held: impl Fn(TrackerRole) -> bool,
) -> BodySnapshot {
    for (slot, t) in snapshot
        .trackers
        .iter_mut()
        .zip(trackers.iter().take(MAX_BODY_TRACKERS))
    {
        let q = t.pose.rotation.normalize();
        let p = t.pose.position;
        let mut flags = body_flags::VALID;
        if t.planted {
            flags |= body_flags::PLANTED;
        }
        if held(t.role) {
            flags |= body_flags::HELD;
        }
        *slot = BodyTrackerState {
            role: t.role.id(),
            flags,
            pose: snail_core::Pose {
                position: [p.x, p.y, p.z],
                orientation: [q.x, q.y, q.z, q.w],
                linear_velocity: [
                    t.linear_velocity.x,
                    t.linear_velocity.y,
                    t.linear_velocity.z,
                ],
                angular_velocity: [
                    t.angular_velocity.x,
                    t.angular_velocity.y,
                    t.angular_velocity.z,
                ],
            },
            confidence: t.confidence.clamp(0.0, 1.0),
        };
        snapshot.count += 1;
    }
    if snapshot.is_well_formed() {
        snapshot
    } else {
        BodySnapshot::EMPTY
    }
}

/// Queues one immediate pulse on both controllers.
fn buzz_now(slot: &LatestPoseInputSlot, duration_s: f32, amplitude: f32) {
    for controller in 0..2 {
        let _ = slot.try_push_haptic(HapticPulseCmd {
            controller,
            start_offset_s: 0.0,
            duration_s,
            frequency_hz: 160.0,
            amplitude,
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use snail_core::{
        ClockDomain, ControllerPoseSample, DurationNs, Pose, PoseComponentState, PoseValidity,
        ReferenceSpaceGeneration, SessionId, TimestampNs, TrackingSnapshot,
    };
    use snail_local_ipc::{body_roles, InvalidationReason, PoseSource, PoseUpdate};

    use super::*;

    const DT_NS: u64 = 11_111_111;

    fn tracked(position: [f32; 3]) -> PoseSample {
        PoseSample {
            pose: Pose {
                position,
                ..Pose::IDENTITY
            },
            validity: PoseValidity {
                position: PoseComponentState::Tracked,
                orientation: PoseComponentState::Tracked,
                linear_velocity_valid: false,
                angular_velocity_valid: false,
            },
            predicted: false,
        }
    }

    fn tracking(seq: u32, head: PoseSample) -> RuntimeTracking {
        let hs = |ns| TimestampNs::new(ClockDomain::Headset, ns);
        let pc = |ns| TimestampNs::new(ClockDomain::Pc, ns);
        let t = 1_000_000_000 + u64::from(seq) * DT_NS;
        RuntimeTracking {
            session_id: SessionId::new(1),
            sequence: seq,
            source: TrackingSnapshot {
                observed_time: hs(t),
                pose_time: hs(t),
                target_display_time: hs(t),
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                head,
                controllers: [None::<ControllerPoseSample>, None],
            },
            received_at_pc: pc(t),
            observed_at_pc: pc(t),
            pose_time_pc: pc(t),
            target_display_time_pc: pc(t),
            mapping_revision: 1,
            mapping_uncertainty: DurationNs::new(0),
        }
    }

    fn hands(trigger: f32, grip: f32) -> [TouchPlusControllerState; 2] {
        [-0.25_f32, 0.25].map(|x| TouchPlusControllerState {
            connected: true,
            sample: tracked([x, 0.85, -0.05]),
            trigger,
            grip,
            ..TouchPlusControllerState::DISCONNECTED
        })
    }

    /// Slot with a head sample, so the body block is readable.
    pub(crate) fn slot() -> LatestPoseInputSlot {
        let slot = LatestPoseInputSlot::default();
        let rt = tracking(0, tracked([0.0, 1.6, 0.0]));
        slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: rt.session_id,
            sequence: 0,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: rt.source.observed_time,
            pose_time_headset: rt.source.pose_time,
            target_display_time_headset: rt.source.target_display_time,
            received_at_pc: rt.received_at_pc,
            observed_at_pc: rt.observed_at_pc,
            pose_time_pc: rt.pose_time_pc,
            target_display_time_pc: rt.target_display_time_pc,
            mapping_uncertainty: rt.mapping_uncertainty,
            head: rt.source.head,
        })
        .unwrap();
        slot
    }

    fn run(
        service: &mut BodyService,
        slot: &LatestPoseInputSlot,
        seqs: std::ops::Range<u32>,
        controllers: [TouchPlusControllerState; 2],
    ) {
        for seq in seqs {
            service.on_tracking(&tracking(seq, tracked([0.0, 1.6, 0.0])), &controllers, slot);
        }
    }

    fn drain(slot: &LatestPoseInputSlot) -> usize {
        std::iter::from_fn(|| slot.try_pop_haptic().ok().flatten()).count()
    }

    #[test]
    fn publishes_six_trackers_when_on_and_none_when_off() {
        let control = Arc::new(BodyControl::new(None));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..10, hands(0.0, 0.0));
        assert_eq!(slot.try_snapshot_body().unwrap().count, 0);

        control.set_config(Some(BodyConfig::default()));
        run(&mut service, &slot, 10..100, hands(0.0, 0.0));
        let body = slot.try_snapshot_body().unwrap();
        assert_eq!(body.count, 6);
        assert_eq!(body.source_sequence, 99);
        assert_eq!(body.posture, Posture::Standing.id());
        let roles: Vec<u8> = body.trackers().iter().map(|t| t.role).collect();
        assert_eq!(
            roles,
            [
                body_roles::WAIST,
                body_roles::LEFT_FOOT,
                body_roles::RIGHT_FOOT,
                body_roles::LEFT_KNEE,
                body_roles::RIGHT_KNEE,
                body_roles::CHEST
            ]
        );
        let foot = body.tracker(body_roles::LEFT_FOOT).unwrap();
        assert_ne!(foot.flags & body_flags::PLANTED, 0);
        assert_eq!(foot.pose.linear_velocity, [0.0; 3]);
        let status = control.status();
        assert_eq!((status.trackers, status.publishing), (6, 6));
        assert!(status.line().contains("trackers=6"));

        control.set_config(None);
        run(&mut service, &slot, 100..101, hands(0.0, 0.0));
        assert_eq!(slot.try_snapshot_body().unwrap().count, 0);
        assert_eq!(control.status().trackers, 0);
    }

    #[test]
    fn vrchat_calibration_gets_a_t_pose_only_from_the_estimator() {
        use crate::body_source::{BodySource, BodySourceGate};

        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let gate = Arc::new(BodySourceGate::new(BodySource::Estimated));
        let mut service = BodyService::new(Arc::clone(&control)).with_gate(Arc::clone(&gate));
        let slot = slot();
        let sent = |service: &mut BodyService| {
            let mut c = hands(0.3, 0.0);
            service.filter_controllers(&tracking(0, tracked([0.0, 1.1, 0.0])), &mut c);
            c.map(|c| c.trigger)
        };
        // Sitting: the live feet are on the floor, the T-pose ones below it.
        let sit = |service: &mut BodyService, seqs: std::ops::Range<u32>| {
            let mut pulled = false;
            for seq in seqs {
                let head = tracked([0.0, 1.1, 0.0]);
                service.on_tracking(&tracking(seq, head), &hands(0.3, 0.0), &slot);
                pulled |= sent(service) == [1.0; 2];
            }
            pulled
        };
        let foot = || {
            let body = slot.try_snapshot_body().unwrap();
            body.tracker(body_roles::LEFT_FOOT).unwrap().pose.position[1]
        };
        assert!(!sit(&mut service, 1..100));
        assert_eq!(sent(&mut service), [0.3; 2]);
        let live = foot();
        assert!(live > -0.05, "{live}");

        control.push_vrchat_event(VrchatEvent::CalibrationStarted);
        assert!(!sit(&mut service, 100..160), "settling");
        assert!(foot() < live - 0.4, "{}", foot());
        assert!(sit(&mut service, 160..200), "both triggers pulled");
        control.push_vrchat_event(VrchatEvent::Measured);
        sit(&mut service, 200..300);
        assert!((foot() - live).abs() < 0.02, "{}", foot());
        assert!(drain(&slot) >= 4, "start and success buzz");

        // With another source (or off) the game's calibration is left alone.
        gate.set(BodySource::SlimeVr, &slot);
        control.push_vrchat_event(VrchatEvent::CalibrationStarted);
        assert!(!sit(&mut service, 300..500));
        gate.set(BodySource::Estimated, &slot);
        control.set_config(None);
        control.push_vrchat_event(VrchatEvent::CalibrationStarted);
        assert!(!sit(&mut service, 500..700));
    }

    #[test]
    fn hybrid_uses_only_tracked_motion_and_valid_finite_velocity() {
        let mut head = tracked([0.0, 1.6, 0.0]);
        head.pose.linear_velocity = [0.1, 0.2, -0.8];
        let mut controllers = hands(0.0, 0.0);
        let hints = motion_hints(&head, &controllers);
        assert_eq!(hints.head_velocity, None);
        assert_eq!(hints.tracked_hands, [true, true]);

        head.validity.linear_velocity_valid = true;
        controllers[0].sample.validity.position = PoseComponentState::Valid;
        let hints = motion_hints(&head, &controllers);
        assert_eq!(hints.head_velocity, Some(Vec3::new(0.1, 0.2, -0.8)));
        assert_eq!(hints.tracked_hands, [false, true]);
        assert!(transform(&controllers[0].sample).is_some());

        head.validity.position = PoseComponentState::Valid;
        controllers[0].connected = false;
        controllers[0].sample.validity.position = PoseComponentState::Tracked;
        controllers[1].sample.validity.orientation = PoseComponentState::Valid;
        let hints = motion_hints(&head, &controllers);
        assert_eq!(hints.head_velocity, None);
        assert_eq!(hints.tracked_hands, [false, false]);

        head.validity.position = PoseComponentState::Tracked;
        head.pose.linear_velocity[0] = f32::NAN;
        assert_eq!(motion_hints(&head, &controllers).head_velocity, None);
    }

    #[test]
    fn gait_selection_is_private_to_the_estimated_source_and_survives_off() {
        for gait in [GaitMode::Dynamic, GaitMode::Hybrid] {
            let control =
                Arc::new(BodyControl::new(Some(BodyConfig::default())).with_gait_mode(gait));
            let mut service = BodyService::new(Arc::clone(&control));
            service.sync_control();
            assert_eq!(service.estimator.as_ref().unwrap().gait_mode(), gait);
            control.set_config(None);
            service.sync_control();
            assert!(service.estimator.is_none());
            control.set_config(Some(BodyConfig::default()));
            service.sync_control();
            assert_eq!(service.estimator.as_ref().unwrap().gait_mode(), gait);
        }
        assert_eq!(BodyControl::new(None).gait, GaitMode::Original);
    }

    #[test]
    fn recording_replays_to_the_same_body() {
        use snail_body::recording::{parse_entries, RecordingEntry};
        use snail_body::TrackerRole;

        let dir = std::env::temp_dir().join(format!("snail-body-service-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session.rec");
        let _ = std::fs::remove_file(&path);

        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        assert!(!control.stop_recording(), "nothing to stop yet");
        control.start_recording(&path).unwrap();
        // Still for calibration, then walking forward, then a feet reset.
        let head = |seq: u32| {
            let t = seq as f32 / 90.0;
            let z = -0.5 * (t - 2.0).max(0.0);
            tracked([
                0.0,
                1.6 + 0.01 * (t * 11.0).sin() * (t > 2.0) as u32 as f32,
                z,
            ])
        };
        for seq in 1..400 {
            if seq == 5 {
                assert!(control.push_action(BodyAction::Calibrate));
            }
            if seq == 300 {
                assert!(control.push_action(BodyAction::ResetFeet));
            }
            service.on_tracking(&tracking(seq, head(seq)), &hands(0.0, 0.0), &slot);
        }
        let live = slot.try_snapshot_body().unwrap();
        let live_est = service.estimator.as_ref().unwrap();
        let (live_cal, live_steps) = (*live_est.calibration().unwrap(), live_est.steps_taken());
        assert!(live_steps > 0);
        assert!(control.stop_recording());
        service.on_tracking(&tracking(400, head(400)), &hands(0.0, 0.0), &slot);

        // The writer finishes on its own thread.
        let mut entries = Vec::new();
        for _ in 0..300 {
            let text = std::fs::read_to_string(&path).unwrap();
            entries = parse_entries(&text).unwrap();
            let samples = entries
                .iter()
                .filter(|e| matches!(e, RecordingEntry::Sample(_)))
                .count();
            if samples == 399 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let mut est = None;
        let mut last = None;
        for entry in &entries {
            match entry {
                RecordingEntry::Event(e) => e.apply(&mut est),
                RecordingEntry::Sample(input) => {
                    last = est.as_mut().and_then(|e| e.update(input).frame);
                }
            }
        }
        let est = est.unwrap();
        assert_eq!(est.calibration(), Some(&live_cal));
        assert_eq!(est.steps_taken(), live_steps);
        let waist = last
            .unwrap()
            .tracker(TrackerRole::Waist)
            .unwrap()
            .pose
            .position;
        let live_waist = live.tracker(body_roles::WAIST).unwrap().pose.position;
        assert_eq!([waist.x, waist.y, waist.z], live_waist);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gesture_calibrates_once_per_hold() {
        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..30, hands(0.0, 0.0));
        assert_eq!(drain(&slot), 0);
        // 2.5 s of trigger + grip only (no grip on one side): nothing.
        let mut one_side = hands(1.0, 1.0);
        one_side[1].grip = 0.2;
        run(&mut service, &slot, 30..400, one_side);
        assert_eq!(drain(&slot), 0);
        // Full gesture for 3 s: one start pulse per controller.
        // 272 samples span 271 intervals = 3.011 s.
        run(&mut service, &slot, 400..672, hands(1.0, 1.0));
        assert_eq!(drain(&slot), 2, "start buzz on both controllers");
        // Keep holding: the still head completes the calibration (double buzz)
        // and the gesture does not fire again.
        run(&mut service, &slot, 672..1200, hands(1.0, 1.0));
        assert_eq!(drain(&slot), 4, "success buzz, no second start");
        let status = control.status();
        assert!(status.calibrated);
        assert!(
            (status.height_m - snail_body::BodyProportions::height_from_eye_height(1.6)).abs()
                < 0.01
        );
        // Release and hold again: disarmed once calibrated so VRChat closed fists
        // never overwrite calibration accidentally.
        run(&mut service, &slot, 1200..1210, hands(0.0, 0.0));
        run(&mut service, &slot, 1210..1482, hands(1.0, 1.0));
        assert_eq!(drain(&slot), 0);
    }

    #[test]
    fn calibration_survives_switching_off_and_on() {
        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        assert!(control.push_action(BodyAction::Calibrate));
        run(&mut service, &slot, 1..200, hands(0.0, 0.0));
        assert!(control.status().calibrated);
        control.set_config(None);
        run(&mut service, &slot, 200..201, hands(0.0, 0.0));
        control.set_config(Some(BodyConfig::default()));
        run(&mut service, &slot, 201..210, hands(0.0, 0.0));
        assert!(control.status().calibrated);
        assert!(slot.try_snapshot_body().unwrap().calibrated);
    }

    #[test]
    fn floor_recentering_uses_the_lower_controller() {
        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..20, hands(0.0, 0.0));
        let mut on_floor = hands(0.0, 0.0);
        on_floor[0].sample = tracked([-0.3, 0.08, -0.2]);
        assert!(control.push_action(BodyAction::RecenterFloor));
        run(&mut service, &slot, 20..22, on_floor);
        assert!((control.status().floor_y - 0.03).abs() < 1e-4);
        // Too high: refused.
        assert!(control.push_action(BodyAction::RecenterFloor));
        run(&mut service, &slot, 22..24, hands(0.0, 0.0));
        assert!((control.status().floor_y - 0.03).abs() < 1e-4);
    }

    #[test]
    fn a_seated_profile_makes_the_bed_the_floor_of_the_game() {
        let seated = |floor_y| {
            Some(BodyConfig {
                seated: true,
                floor_y,
                ..BodyConfig::default()
            })
        };
        let control = Arc::new(BodyControl::new(seated(0.0)));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..20, hands(0.0, 0.0));
        assert_eq!(slot.try_snapshot_body().unwrap().world_y_offset_m, 0.0);
        // The lower controller rests on a bed 80 cm high.
        let mut on_bed = hands(0.0, 0.0);
        on_bed[1].sample = tracked([0.3, 0.8504, -0.2]);
        on_bed[0].sample = tracked([-0.3, 1.2, -0.2]);
        assert!(control.push_action(BodyAction::RecenterFloor));
        run(&mut service, &slot, 20..23, on_bed);
        let floor = MeasuredFloor {
            seated: true,
            mm: 800,
        };
        assert_eq!(control.take_measured_floor(), Some(floor));
        assert_eq!(control.take_measured_floor(), None);
        // The settings store it, which changes nothing.
        control.set_config(seated(0.8));
        run(&mut service, &slot, 23..60, hands(0.0, 0.0));
        let body = slot.try_snapshot_body().unwrap();
        assert_eq!(body.world_y_offset_m, -0.8);
        for role in [body_roles::LEFT_FOOT, body_roles::RIGHT_FOOT] {
            let y = body.tracker(role).unwrap().pose.position[1];
            assert!((0.0..0.2).contains(&y), "{y}");
        }
        // Without trackers the player stays down.
        let mut lost = tracked([0.0, 1.6, 0.0]);
        lost.validity.position = PoseComponentState::Invalid;
        for seq in 60..400 {
            service.on_tracking(&tracking(seq, lost), &hands(0.0, 0.0), &slot);
        }
        let body = slot.try_snapshot_body().unwrap();
        assert_eq!((body.count, body.world_y_offset_m), (0, -0.8));
        // Back to standing.
        control.set_config(Some(BodyConfig::default()));
        run(&mut service, &slot, 400..420, hands(0.0, 0.0));
        assert_eq!(slot.try_snapshot_body().unwrap().world_y_offset_m, 0.0);
        control.set_config(seated(0.8));
        run(&mut service, &slot, 420..440, hands(0.0, 0.0));
        control.set_config(None);
        run(&mut service, &slot, 440..442, hands(0.0, 0.0));
        let body = slot.try_snapshot_body().unwrap();
        assert_eq!((body.count, body.world_y_offset_m), (0, 0.0));
    }

    #[test]
    fn lost_headset_holds_then_disconnects() {
        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..50, hands(0.0, 0.0));
        let mut lost = tracked([0.0, 1.6, 0.0]);
        lost.validity.position = PoseComponentState::Invalid;
        service.on_tracking(&tracking(50, lost), &hands(0.0, 0.0), &slot);
        let body = slot.try_snapshot_body().unwrap();
        assert_eq!(body.count, 6);
        assert!(body
            .trackers()
            .iter()
            .all(|t| t.flags & body_flags::HELD != 0));
        for seq in 51..200 {
            service.on_tracking(&tracking(seq, lost), &hands(0.0, 0.0), &slot);
        }
        assert_eq!(slot.try_snapshot_body().unwrap().count, 0);
        // Invalidating the slot also clears the body.
        run(&mut service, &slot, 200..260, hands(0.0, 0.0));
        assert_eq!(slot.try_snapshot_body().unwrap().count, 6);
        slot.invalidate(InvalidationReason::TrackingExpired);
        assert_eq!(slot.try_snapshot_body().unwrap().count, 0);
    }

    #[test]
    fn requests_are_answered_with_their_sequence() {
        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..20, hands(0.0, 0.0));
        assert_eq!(control.status().answers, 0);

        // Calibration: answered when it finishes, not when it starts.
        assert!(control.push_request(BodyAction::Calibrate, 41));
        run(&mut service, &slot, 20..22, hands(0.0, 0.0));
        let started = control.status();
        assert_eq!(started.answers, 0);
        assert!(started.calibrating.is_some());
        let wire = started.to_wire(41, snail_protocol::BodyResult::Report);
        assert!(wire.calibrating_percent.is_some());
        assert_eq!(wire.trackers, 6);
        run(&mut service, &slot, 22..200, hands(0.0, 0.0));
        let done = control.status();
        assert_eq!(
            done.last_answer,
            Some(BodyAnswer {
                request: 41,
                ok: true
            })
        );
        assert_eq!(done.answers, 1);
        let wire = done.to_wire(41, snail_protocol::BodyResult::Done);
        assert!(wire.calibrated && wire.calibrating_percent.is_none());
        assert!((1_500..1_900).contains(&wire.height_mm));
        assert_eq!(wire.posture, snail_protocol::BodyPosture::Standing);

        // Floor too high: failed. Feet reset: done.
        assert!(control.push_request(BodyAction::RecenterFloor, 42));
        assert!(control.push_request(BodyAction::ResetFeet, 43));
        run(&mut service, &slot, 200..202, hands(0.0, 0.0));
        let status = control.status();
        assert_eq!(status.answers, 3);
        assert_eq!(
            status.last_answer,
            Some(BodyAnswer {
                request: 43,
                ok: true
            })
        );

        // Off: a request that slipped in fails.
        control.set_config(None);
        assert!(control.push_request(BodyAction::Calibrate, 44));
        run(&mut service, &slot, 202..204, hands(0.0, 0.0));
        let off = control.status();
        assert_eq!(
            off.last_answer,
            Some(BodyAnswer {
                request: 44,
                ok: false
            })
        );
        assert_eq!(
            off.to_wire(0, snail_protocol::BodyResult::Report).trackers,
            0
        );
    }

    #[test]
    fn action_queue_is_bounded() {
        let control = BodyControl::new(None);
        for _ in 0..MAX_PENDING_ACTIONS {
            assert!(control.push_action(BodyAction::ResetFeet));
        }
        assert!(!control.push_action(BodyAction::ResetFeet));
    }

    #[test]
    fn on_clear_and_session_switch_reset_state_and_cancel_calibration() {
        let control = Arc::new(BodyControl::new(Some(BodyConfig::default())));
        let mut service = BodyService::new(Arc::clone(&control));
        let slot = slot();
        run(&mut service, &slot, 1..20, hands(0.0, 0.0));
        assert!(control.push_request(BodyAction::Calibrate, 77));
        run(&mut service, &slot, 20..22, hands(0.0, 0.0));
        assert!(control.status().calibrating.is_some());

        service.on_clear();
        let (status, answers) = control.try_status_and_drain_answers().unwrap();
        assert_eq!(status.publishing, 0);
        assert!(status.calibrating.is_none());
        assert_eq!(
            answers,
            vec![BodyAnswer {
                request: 77,
                ok: false
            }]
        );

        // Start a calibration on session 1, then reconnect on session 2:
        // stale sequence 88 must be dropped instead of answered onto session 2.
        assert!(control.push_request(BodyAction::Calibrate, 88));
        run(&mut service, &slot, 22..25, hands(0.0, 0.0));
        let mut s2 = tracking(1, tracked([0.0, 1.6, 0.0]));
        s2.session_id = SessionId::new(2);
        service.on_tracking(&s2, &hands(0.0, 0.0), &slot);
        let (status2, answers2) = control.try_status_and_drain_answers().unwrap();
        assert!(status2.calibrating.is_none());
        assert!(answers2.is_empty());
    }

    // --- Meta body source -------------------------------------------------

    use crate::body_source::BodySourceGate;
    use snail_body::{LegLockMode, SupervisorProfile, TrackerSet};
    use snail_protocol::{
        BodyCalibration, BodyFidelity, BodyJoint, BodySkeletonJoint, MetaBodyJoint, PackedQuat,
        Sequence,
    };

    const META: MetaBodyConfig = MetaBodyConfig {
        trackers: TrackerSet::Six,
        profile: Some(SupervisorProfile::Balanced),
        leg_lock: LegLockMode::Off,
    };

    /// Standing T-pose, facing -Z, floor at 0.
    const STANCE: [[f32; 3]; 17] = [
        [0.0, 0.95, 0.0],
        [0.0, 1.15, 0.0],
        [0.0, 1.30, 0.0],
        [0.0, 1.48, 0.0],
        [0.0, 1.58, 0.0],
        [-0.18, 1.42, 0.0],
        [-0.46, 1.42, 0.0],
        [0.18, 1.42, 0.0],
        [0.46, 1.42, 0.0],
        [-0.09, 0.90, 0.0],
        [-0.09, 0.50, 0.0],
        [-0.09, 0.08, 0.0],
        [-0.09, 0.02, -0.13],
        [0.09, 0.90, 0.0],
        [0.09, 0.50, 0.0],
        [0.09, 0.08, 0.0],
        [0.09, 0.02, -0.13],
    ];

    fn skeleton_message() -> BodySkeleton {
        BodySkeleton {
            sequence: Sequence::new(1),
            skeleton_changed_count: 1,
            joints: STANCE.map(|position| BodySkeletonJoint {
                position,
                orientation: PackedQuat::IDENTITY,
            }),
        }
    }

    /// The stance, shifted along X, located with the head sample `seq`.
    fn joints(seq: u32, shift: f32) -> BodyJointsPacket {
        BodyJointsPacket {
            sequence: Sequence::new(seq),
            pose_time: tracking(seq, tracked([0.0; 3])).source.pose_time,
            reference_space_generation: 1,
            active: true,
            paused: false,
            confidence: 100,
            skeleton_changed_count: 1,
            fidelity: BodyFidelity::High,
            calibration: BodyCalibration::Valid,
            joints: STANCE.map(|[x, y, z]| BodyJoint {
                position: [x + shift, y, z],
                orientation: PackedQuat::IDENTITY,
                flags: 15,
            }),
        }
    }

    struct Meta {
        control: Arc<BodyControl>,
        gate: Arc<BodySourceGate>,
        service: BodyService,
        slot: LatestPoseInputSlot,
    }

    impl Meta {
        fn new(config: MetaBodyConfig) -> Self {
            let control = Arc::new(BodyControl::new(None));
            control.set_meta_config(Some(config));
            let gate = Arc::new(BodySourceGate::new(BodySource::Meta));
            let mut service = BodyService::new(Arc::clone(&control)).with_gate(Arc::clone(&gate));
            // Before the first head sample, as after a source change.
            service.on_body_skeleton(&skeleton_message());
            Self {
                control,
                gate,
                service,
                slot: slot(),
            }
        }

        fn head(&mut self, seq: u32) {
            let head = tracking(seq, tracked([0.0, 1.6, 0.0]));
            self.service
                .on_tracking(&head, &hands(0.0, 0.0), &self.slot);
        }

        fn frame(&mut self, seq: u32, packet: &BodyJointsPacket) {
            self.head(seq);
            self.service.on_body_joints(packet, &self.slot);
        }

        fn run(&mut self, seqs: std::ops::Range<u32>) {
            for seq in seqs {
                self.frame(seq, &joints(seq, 0.0));
            }
        }

        fn body(&self) -> BodySnapshot {
            self.slot.try_snapshot_body().unwrap()
        }

        fn tracker(&self, role: TrackerRole) -> BodyTrackerState {
            let body = self.body();
            *body.trackers[..usize::from(body.count)]
                .iter()
                .find(|t| t.role == role.id())
                .unwrap()
        }
    }

    #[test]
    fn meta_joints_become_trackers_with_the_pc_time_of_their_frame() {
        let mut meta = Meta::new(META);
        // No head sample yet: nothing to hang the body from.
        meta.service.on_body_joints(&joints(1, 0.0), &meta.slot);
        assert_eq!(meta.body().count, 0);
        meta.run(1..60);
        let body = meta.body();
        assert_eq!(body.count, 6);
        let head = tracking(59, tracked([0.0; 3]));
        assert_eq!(body.pose_time_pc_ns, head.pose_time_pc.as_nanos());
        assert_eq!(body.source_sequence, 59);
        let waist = meta.tracker(TrackerRole::Waist);
        assert!((waist.pose.position[1] - 0.95).abs() < 0.02, "{waist:?}");
        assert_eq!(waist.flags & body_flags::HELD, 0);

        meta.head(60);
        let status = meta.control.status();
        assert_eq!((status.trackers, status.publishing), (6, 6));
        assert!(status.calibrated);
        let entries = status.meta.unwrap().entries();
        assert_eq!(entries.len(), 6);
        assert!(entries
            .iter()
            .all(|e| e.health == snail_protocol::TrackerHealth::Ok));
        assert!(status.line().contains("BODY meta trackers=6"));
    }

    #[test]
    fn meta_holds_only_the_anomalous_tracker() {
        let mut meta = Meta::new(META);
        // The head walks on, or the calm hold would stop everybody.
        let frame = |meta: &mut Meta, seq: u32, packet: &BodyJointsPacket| {
            look(meta, seq, [seq as f32 * 0.003, 1.6, 0.0], 1);
            meta.service.on_body_joints(packet, &meta.slot);
        };
        for seq in 1..60 {
            frame(&mut meta, seq, &joints(seq, 0.0));
        }
        let good = meta.tracker(TrackerRole::LeftFoot);
        for seq in 60..75 {
            // Everybody moves slowly; the left ankle is thrown 3 m away.
            let mut packet = joints(seq, (seq - 59) as f32 * 0.002);
            packet.joints[MetaBodyJoint::LeftFootAnkle.index()].position[2] -= 3.0;
            frame(&mut meta, seq, &packet);
            let foot = meta.tracker(TrackerRole::LeftFoot);
            assert_ne!(foot.flags & body_flags::HELD, 0, "frame {seq}");
            for (held, last) in foot.pose.position.iter().zip(good.pose.position) {
                assert!((held - last).abs() < 1e-3, "{foot:?}");
            }
            assert_eq!(foot.pose.linear_velocity, [0.0; 3]);
        }
        for role in [TrackerRole::Waist, TrackerRole::RightFoot] {
            let tracker = meta.tracker(role);
            assert_eq!(tracker.flags & body_flags::HELD, 0);
        }
        assert!(meta.tracker(TrackerRole::Waist).pose.position[0] > 0.015);
        look(&mut meta, 75, [0.225, 1.6, 0.0], 1);
        let entries = meta.control.status().meta.unwrap().entries();
        let held: Vec<u8> = entries
            .iter()
            .filter(|e| e.health == snail_protocol::TrackerHealth::Held)
            .map(|e| e.role)
            .collect();
        assert_eq!(held, [snail_protocol::tracker_place::LEFT_FOOT]);

        // Back to normal: the foot follows again.
        for seq in 75..140 {
            frame(&mut meta, seq, &joints(seq, 0.03));
        }
        let foot = meta.tracker(TrackerRole::LeftFoot);
        assert_eq!(foot.flags & body_flags::HELD, 0);
        assert!((foot.pose.position[0] + 0.06).abs() < 0.01, "{foot:?}");
    }

    #[test]
    fn meta_data_loss_holds_and_then_disconnects() {
        let mut meta = Meta::new(META);
        meta.run(1..60);
        // Two lost frames are not a hold.
        meta.head(60);
        meta.head(61);
        assert_eq!(meta.tracker(TrackerRole::Waist).flags & body_flags::HELD, 0);
        for seq in 62..100 {
            meta.head(seq);
        }
        let body = meta.body();
        assert_eq!(body.count, 6);
        assert!(body.trackers[..6]
            .iter()
            .all(|t| t.flags & body_flags::HELD != 0));
        // Nobody sends for 2 s: the trackers go.
        for seq in 100..260 {
            meta.head(seq);
        }
        assert_eq!(meta.body().count, 0);
        assert_eq!(meta.control.status().publishing, 0);
        meta.run(260..320);
        assert_eq!(meta.body().count, 6);

        // Unsupervised, the last pose stands for half a second.
        let mut raw = Meta::new(MetaBodyConfig {
            profile: None,
            ..META
        });
        raw.run(1..10);
        assert_eq!(raw.body().count, 6);
        for seq in 10..70 {
            raw.head(seq);
        }
        assert_eq!(raw.body().count, 0);
    }

    #[test]
    fn meta_ignores_joints_of_another_space_and_an_absent_user() {
        let mut meta = Meta::new(META);
        meta.head(1);
        for seq in 2..60 {
            let mut packet = joints(seq, 0.0);
            packet.reference_space_generation = 2;
            meta.frame(seq, &packet);
        }
        assert_eq!(meta.body().count, 0);
        meta.run(60..120);
        assert_eq!(meta.body().count, 6);

        // Headset off: the sink empties the slot and tells the service.
        meta.slot.invalidate(InvalidationReason::UserAbsent);
        meta.service.on_absent();
        meta.service.on_body_joints(&joints(120, 0.0), &meta.slot);
        assert!(meta
            .slot
            .try_snapshot_body()
            .map_or(true, |body| body.count == 0));
    }

    #[test]
    fn changing_the_source_swaps_the_estimator_and_meta() {
        let mut meta = Meta::new(META);
        meta.run(1..60);
        assert_eq!(meta.body().count, 6);

        // Estimated: Meta's joints are ignored.
        meta.gate.set(BodySource::Estimated, &meta.slot);
        meta.control.set_config(Some(BodyConfig::default()));
        meta.control.set_meta_config(None);
        assert_eq!(meta.body().count, 0, "the switch empties the block");
        meta.service.on_body_joints(&joints(60, 0.0), &meta.slot);
        assert_eq!(meta.body().count, 0);
        meta.run(60..120);
        assert_eq!(meta.body().count, 6);
        assert!(meta.control.status().meta.is_none());

        // Off.
        meta.gate.set(BodySource::Off, &meta.slot);
        meta.control.set_config(None);
        meta.run(120..140);
        assert_eq!(meta.body().count, 0);
        assert!(!meta.control.is_on());

        // Meta again, with the skeleton from before.
        meta.gate.set(BodySource::Meta, &meta.slot);
        meta.control.set_meta_config(Some(META));
        meta.run(140..200);
        assert_eq!(meta.body().count, 6);
        // Its calibration belongs to the headset.
        assert!(meta.control.push_request(BodyAction::Calibrate, 7));
        meta.head(200);
        let answer = meta.control.status().last_answer.unwrap();
        assert_eq!((answer.request, answer.ok), (7, false));
    }

    /// `head` in the space `generation`, hands as the headset sends them.
    fn look(meta: &mut Meta, seq: u32, head: [f32; 3], generation: u32) -> [[f32; 3]; 2] {
        let mut sample = tracking(seq, tracked(head));
        sample.source.reference_space_generation =
            ReferenceSpaceGeneration::new(generation).unwrap();
        let sent = hands(0.0, 0.0);
        let mut game = sent;
        meta.service.filter_controllers(&sample, &mut game);
        meta.service.on_tracking(&sample, &sent, &meta.slot);
        game.map(|hand| hand.sample.pose.position)
    }

    fn pause(meta: &mut Meta, seq: u32, generation: u32) {
        let mut packet = joints(seq, 0.0);
        packet.active = false;
        packet.paused = true;
        packet.confidence = 0;
        packet.calibration = BodyCalibration::Unknown;
        packet.reference_space_generation = generation;
        packet.joints = [BodyJoint::MISSING; 17];
        meta.service.on_body_joints(&packet, &meta.slot);
    }

    fn moved(now: [f32; 3], before: [f32; 3], by: [f32; 3]) {
        for axis in 0..3 {
            let error = now[axis] - before[axis] - by[axis];
            assert!(error.abs() < 2e-3, "{now:?} {before:?} {by:?}");
        }
    }

    #[test]
    fn behind_the_system_menu_the_whole_body_hangs_from_the_head() {
        for profile in [Some(SupervisorProfile::Balanced), None] {
            let mut meta = Meta::new(MetaBodyConfig { profile, ..META });
            let mut resting = [[0.0; 3]; 2];
            for seq in 1..60 {
                resting = look(&mut meta, seq, [0.0, 1.6, 0.0], 1);
                meta.service.on_body_joints(&joints(seq, 0.0), &meta.slot);
            }
            let before = meta.body();

            // A minute walking about and crouching with the menu open.
            let mut by = [0.0; 3];
            for seq in 60..5460 {
                let t = (seq - 59) as f32 / 5400.0;
                by = [0.8 * t, -0.3 * t, -1.2 * t];
                let head = [by[0], 1.6 + by[1], by[2]];
                let hands = look(&mut meta, seq, head, 1);
                pause(&mut meta, seq, 1);
                let body = meta.body();
                assert_eq!(body.count, 6, "frame {seq}");
                if seq > 61 {
                    for (now, rest) in hands.iter().zip(resting) {
                        moved(*now, rest, by);
                    }
                    for (now, rest) in body.trackers[..6].iter().zip(&before.trackers) {
                        let role = TrackerRole::from_id(now.role).unwrap();
                        let mut by = by;
                        if matches!(role, TrackerRole::LeftFoot | TrackerRole::RightFoot) {
                            // On the floor.
                            by[1] = 0.0;
                        }
                        if !matches!(role, TrackerRole::LeftKnee | TrackerRole::RightKnee) {
                            moved(now.pose.position, rest.pose.position, by);
                        }
                        assert_eq!(now.pose.linear_velocity, [0.0; 3]);
                    }
                }
            }
            assert!(meta.control.status().calibrated);

            // Back: it eases into the live body, which is elsewhere.
            let mut last = meta.tracker(TrackerRole::Waist).pose.position;
            for seq in 5460..5600 {
                let head = [by[0], 1.6 + by[1], by[2]];
                let hands = look(&mut meta, seq, head, 1);
                meta.service.on_body_joints(&joints(seq, 0.0), &meta.slot);
                let now = meta.tracker(TrackerRole::Waist).pose.position;
                let step: f32 = (0..3).map(|i| (now[i] - last[i]).powi(2)).sum();
                assert!(step.sqrt() < 0.08, "frame {seq}: {last:?} {now:?}");
                last = now;
                if seq > 5461 {
                    assert_eq!(hands, resting, "live hands again");
                }
            }
            moved(last, before.trackers[0].pose.position, [0.0; 3]);
            let waist = meta.tracker(TrackerRole::Waist);
            assert_eq!(waist.flags & body_flags::HELD, 0);
        }
    }

    #[test]
    fn a_recenter_never_drops_the_meta_trackers() {
        // With the menu open and without it.
        for paused in [true, false] {
            let mut meta = Meta::new(META);
            let mut resting = [[0.0; 3]; 2];
            for seq in 1..60 {
                resting = look(&mut meta, seq, [0.0, 1.6, 0.0], 1);
                meta.service.on_body_joints(&joints(seq, 0.0), &meta.slot);
            }
            let before = meta.body();
            if paused {
                for seq in 60..80 {
                    look(&mut meta, seq, [0.0, 1.6, 0.0], 1);
                    pause(&mut meta, seq, 1);
                }
            }
            for seq in 80..90 {
                let hands = look(&mut meta, seq, [2.0, 1.6, -1.0], 2);
                if paused {
                    pause(&mut meta, seq, 2);
                    moved(hands[0], resting[0], [2.0, 0.0, -1.0]);
                }
                let body = meta.body();
                assert_eq!(body.count, 6);
                for (now, rest) in body.trackers[..6].iter().zip(&before.trackers) {
                    moved(now.pose.position, rest.pose.position, [2.0, 0.0, -1.0]);
                }
            }
        }
    }

    #[test]
    fn the_meta_body_waits_for_the_app_to_be_back() {
        let mut meta = Meta::new(META);
        for seq in 1..60 {
            look(&mut meta, seq, [0.0, 1.6, 0.0], 1);
            meta.service.on_body_joints(&joints(seq, 0.0), &meta.slot);
        }
        let before = meta.body();
        // Home for ten seconds: no samples at all, then another space.
        meta.slot.invalidate(InvalidationReason::TrackingExpired);
        meta.service.on_clear();
        look(&mut meta, 1000, [0.5, 1.6, 0.0], 2);
        let waist = meta.service.meta.as_ref().unwrap().status();
        assert_eq!(waist.active.count_ones(), 6);
        assert_eq!(waist.held, waist.active);
        // Nothing comes: it does not stay for ever.
        for seq in 1001..1200 {
            look(&mut meta, seq, [0.5, 1.6, 0.0], 2);
        }
        assert_eq!(meta.service.meta.as_ref().unwrap().status().active, 0);
        assert_eq!(before.count, 6);
    }

    #[test]
    fn locked_legs_survive_the_system_menu_and_a_recenter() {
        let mut meta = Meta::new(MetaBodyConfig {
            leg_lock: LegLockMode::Always,
            ..META
        });
        let shifted = |seq, shift, generation| {
            let mut packet = joints(seq, shift);
            packet.reference_space_generation = generation;
            packet
        };
        look(&mut meta, 1, [0.0, 1.6, 0.0], 1);
        meta.service.on_body_joints(&joints(1, 0.0), &meta.slot);
        let before = meta.body();
        let same = |meta: &Meta, by| {
            for role in [TrackerRole::Waist, TrackerRole::LeftFoot] {
                let rest = before.tracker(role.id()).unwrap();
                moved(meta.tracker(role).pose.position, rest.pose.position, by);
            }
        };
        // The legs drift, the head does not.
        for seq in 2..200 {
            look(&mut meta, seq, [0.0, 1.6, 0.0], 1);
            let drift = shifted(seq, (seq as f32 * 0.002).min(0.2), 1);
            meta.service.on_body_joints(&drift, &meta.slot);
        }
        same(&meta, [0.0; 3]);
        // Neither does the chest: the neck is where it was.
        let chest = before.tracker(TrackerRole::Chest.id()).unwrap();
        moved(
            meta.tracker(TrackerRole::Chest).pose.position,
            chest.pose.position,
            [0.0; 3],
        );
        for seq in 200..260 {
            look(&mut meta, seq, [0.0, 1.6, 0.0], 1);
            pause(&mut meta, seq, 1);
        }
        for seq in 260..400 {
            look(&mut meta, seq, [2.0, 1.6, 0.0], 2);
            let live = shifted(seq, 2.1, 2);
            meta.service.on_body_joints(&live, &meta.slot);
        }
        same(&meta, [2.0, 0.0, 0.0]);
    }

    #[test]
    fn vrchat_gets_the_t_pose_of_the_meta_skeleton() {
        let mut meta = Meta::new(META);
        meta.run(1..60);
        // The user sits: the feet go forward.
        let sitting = |seq| {
            let mut packet = joints(seq, 0.0);
            for joint in [
                MetaBodyJoint::LeftLowerLeg,
                MetaBodyJoint::LeftFootAnkle,
                MetaBodyJoint::LeftFootBall,
                MetaBodyJoint::RightLowerLeg,
                MetaBodyJoint::RightFootAnkle,
                MetaBodyJoint::RightFootBall,
            ] {
                packet.joints[joint.index()].position[2] -= 0.4;
            }
            packet
        };
        for seq in 60..200 {
            meta.frame(seq, &sitting(seq));
        }
        assert!(meta.tracker(TrackerRole::LeftFoot).pose.position[2] < -0.3);
        meta.control
            .push_vrchat_event(VrchatEvent::CalibrationStarted);
        for seq in 200..300 {
            meta.frame(seq, &sitting(seq));
        }
        let (foot, waist) = (
            meta.tracker(TrackerRole::LeftFoot).pose.position,
            meta.tracker(TrackerRole::Waist).pose.position,
        );
        assert!((foot[2] - waist[2]).abs() < 0.02, "{foot:?} {waist:?}");
        assert!((waist[1] - foot[1] - 0.87).abs() < 0.02);
    }
}
