//! Canal A v2/v3: newest head pose + Touch Plus controllers + nonblocking
//! haptic commands; v3 adds the estimated body trackers.
//!
//! Both versions share one socket and the same 80-byte request layout. The
//! server answers each request in the version it was asked in, so an old
//! `snail-vrclient` (v2) keeps working against a new server, and a new client
//! falls back to v2 when an old server drops its v3 request.

use std::io::{self, Read};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

use snail_core::{
    CompactHandJoint, HandTrackingHand, Pose, PoseSample, PoseValidity, SessionId, HAND_JOINT_COUNT,
};

use crate::body::{decode_body, encode_body, BodySnapshot, BODY_BLOCK_LEN};
use crate::model::{InvalidationReason, PoseUpdate};
use crate::slot::{LatestPoseSlot, PublishResult, SlotError, SlotSnapshot};
use crate::wire::{
    decode_cursor, decode_pose_sample, decode_response_prefix, encode_cursor, encode_pose_floats,
    encode_response_with_version, encode_validity, get_u16, get_u32, get_u64, invalid_data,
    is_zero, put_u16, put_u32, put_u64, read_fixed, remaining, write_fixed, PoseCursor, PoseReply,
    PoseReplyState, ServerEpoch,
};
use crate::RESPONSE_LEN;

/// Extended local pose + Touch Plus input protocol version.
pub const PROTOCOL_VERSION_V2: u16 = 2;
/// Fixed request length for Canal A v2.
pub const REQUEST_V2_LEN: usize = 80;
/// Fixed response length for Canal A v2 (`RESPONSE_LEN` + 2 controllers * 88 B).
pub const RESPONSE_V2_LEN: usize = RESPONSE_LEN + 2 * CONTROLLER_WIRE_LEN;
/// Canal A v3: v2 plus the body block.
pub const PROTOCOL_VERSION_V3: u16 = 3;
/// Fixed request length for Canal A v3 (same layout as v2).
pub const REQUEST_V3_LEN: usize = REQUEST_V2_LEN;
/// Fixed response length for Canal A v3: the v2 response plus the body block.
pub const RESPONSE_V3_LEN: usize = RESPONSE_V2_LEN + BODY_BLOCK_LEN;
/// Canal A v4: v3 plus optical OpenXR hand tracking joints (`[left, right]`).
pub const PROTOCOL_VERSION_V4: u16 = 4;
/// Fixed request length for Canal A v4 (same layout as v2/v3).
pub const REQUEST_V4_LEN: usize = REQUEST_V2_LEN;
/// Serialized byte length of one [`HandTrackingHand`] in Canal A v4.
pub const HAND_STATE_WIRE_LEN: usize = 1 + 4 + 12 + 16 + 4 + HAND_JOINT_COUNT * (3 * 2 + 4 * 2);
/// Fixed byte length of the hand-tracking block in Canal A v4.
pub const HAND_BLOCK_LEN: usize = 1 + 2 * HAND_STATE_WIRE_LEN;
/// Fixed response length for Canal A v4: the v3 response plus the hand block.
pub const RESPONSE_V4_LEN: usize = RESPONSE_V3_LEN + HAND_BLOCK_LEN;
/// Canal A v5: v4 plus the Space Drag speed multiplier (`f32`, 4 B).
pub const PROTOCOL_VERSION_V5: u16 = 5;
/// Fixed request length for Canal A v5 (same layout as v2/v3/v4).
pub const REQUEST_V5_LEN: usize = REQUEST_V2_LEN;
/// Fixed byte length of the Space Drag tuning block in Canal A v5.
pub const SPACE_DRAG_BLOCK_LEN: usize = 4;
/// Fixed response length for Canal A v5: the v4 response plus the Space Drag block.
pub const RESPONSE_V5_LEN: usize = RESPONSE_V4_LEN + SPACE_DRAG_BLOCK_LEN;
/// Minimum valid Space Drag scale carried over Canal A v5.
pub const SPACE_DRAG_SCALE_MIN: f32 = 1.0;
/// Maximum valid Space Drag scale carried over Canal A v5.
pub const SPACE_DRAG_SCALE_MAX: f32 = 10.0;
/// Bounded nonblocking haptic command ring capacity.
pub const MAX_HAPTIC_COMMANDS: usize = 16;

const MAGIC: &[u8; 4] = b"SXPI";
const CONTROLLER_WIRE_LEN: usize = 88;
const REQUEST_GET_LATEST: u8 = 1;
const REQUEST_SEND_HAPTIC: u8 = 2;

/// Touch Plus button bitmask definitions shared across core, server, Quest, and `snail-vrclient`.
pub use snail_core::touch_plus_buttons;

/// Snapshot of one Touch Plus controller (pose + buttons + analog axes).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TouchPlusControllerState {
    pub connected: bool,
    pub sample: PoseSample,
    pub buttons_pressed: u64,
    pub buttons_touched: u64,
    pub trigger: f32,
    pub grip: f32,
    pub thumbstick: [f32; 2],
}

impl TouchPlusControllerState {
    pub const DISCONNECTED: Self = Self {
        connected: false,
        sample: PoseSample {
            pose: Pose::IDENTITY,
            validity: PoseValidity::INVALID,
            predicted: false,
        },
        buttons_pressed: 0,
        buttons_touched: 0,
        trigger: 0.0,
        grip: 0.0,
        thumbstick: [0.0; 2],
    };

    /// Validates that analog inputs are within physical ranges and pose components are finite.
    pub fn is_well_formed(&self) -> bool {
        self.sample.pose.is_finite()
            && (!self.sample.validity.orientation.is_valid()
                || self.sample.pose.has_normalized_orientation(0.01))
            && self.trigger.is_finite()
            && (0.0..=1.0).contains(&self.trigger)
            && self.grip.is_finite()
            && (0.0..=1.0).contains(&self.grip)
            && self
                .thumbstick
                .iter()
                .all(|v| v.is_finite() && (-1.05..=1.05).contains(v))
    }
}

impl Default for TouchPlusControllerState {
    fn default() -> Self {
        Self::DISCONNECTED
    }
}

/// Lightweight nonblocking haptic pulse command sent from OpenVR to the server.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HapticPulseCmd {
    /// `0` = Left controller, `1` = Right controller.
    pub controller: u8,
    pub start_offset_s: f32,
    pub duration_s: f32,
    pub frequency_hz: f32,
    pub amplitude: f32,
}

impl HapticPulseCmd {
    pub fn is_well_formed(&self) -> bool {
        self.controller <= 1
            && self.start_offset_s.is_finite()
            && self.start_offset_s >= 0.0
            && self.duration_s.is_finite()
            && self.duration_s >= 0.0
            && self.frequency_hz.is_finite()
            && self.frequency_hz >= 0.0
            && self.amplitude.is_finite()
            && (0.0..=1.0).contains(&self.amplitude)
    }
}

#[derive(Default)]
struct BoundedHapticRing {
    items: [Option<HapticPulseCmd>; MAX_HAPTIC_COMMANDS],
    head: usize,
    len: usize,
    dropped_overflow: u64,
}

impl BoundedHapticRing {
    fn push(&mut self, cmd: HapticPulseCmd) {
        if self.len == MAX_HAPTIC_COMMANDS {
            // Drop oldest so recent haptic feedback stays responsive without growing memory.
            self.head = (self.head + 1) % MAX_HAPTIC_COMMANDS;
            self.len -= 1;
            self.dropped_overflow = self.dropped_overflow.saturating_add(1);
        }
        let tail = (self.head + self.len) % MAX_HAPTIC_COMMANDS;
        self.items[tail] = Some(cmd);
        self.len += 1;
    }

    fn pop(&mut self) -> Option<HapticPulseCmd> {
        if self.len == 0 {
            return None;
        }
        let item = self.items[self.head].take();
        self.head = (self.head + 1) % MAX_HAPTIC_COMMANDS;
        self.len -= 1;
        item
    }
}

/// Number of recent head poses retained for render-pose provenance lookups.
pub const HEAD_HISTORY_LEN: usize = 128;

/// Sequence-indexed O(1) ring of every head pose published to the slot (not
/// only those a consumer happened to sample), so a frame can be stamped with
/// the exact pose the game rendered with even when it fetched a pose between
/// two consumer wake-ups.
struct HeadHistory {
    items: Box<[Option<(u64, PoseUpdate)>; HEAD_HISTORY_LEN]>,
    newest_session: Option<SessionId>,
}

impl Default for HeadHistory {
    fn default() -> Self {
        Self {
            items: Box::new([None; HEAD_HISTORY_LEN]),
            newest_session: None,
        }
    }
}

/// Thread-safe, try-lock-only newest-state store for head pose, Touch Plus controllers, and haptics.
pub struct LatestPoseInputSlot {
    head: LatestPoseSlot,
    head_history: Mutex<HeadHistory>,
    head_history_generation: AtomicU64,
    controllers: Mutex<[TouchPlusControllerState; 2]>,
    haptics: Mutex<BoundedHapticRing>,
    /// `(head_history_generation, snapshot)` so `invalidate()` is lock-free and
    /// stale body snapshots are never served after an invalidation.
    body: Mutex<(u64, BodySnapshot)>,
    /// `(head_history_generation, snapshot)` for optical OpenXR hands (Canal A v4).
    hands: Mutex<(u64, HandPoseSnapshot)>,
    /// Lock-free `f32::to_bits` Space Drag speed multiplier (Canal A v5, default `1.0`).
    space_drag_scale_bits: AtomicU32,
}

impl Default for LatestPoseInputSlot {
    fn default() -> Self {
        Self {
            head: LatestPoseSlot::default(),
            head_history: Mutex::new(HeadHistory::default()),
            head_history_generation: AtomicU64::new(0),
            controllers: Mutex::new([TouchPlusControllerState::DISCONNECTED; 2]),
            haptics: Mutex::new(BoundedHapticRing::default()),
            body: Mutex::new((0, BodySnapshot::EMPTY)),
            hands: Mutex::new((0, HandPoseSnapshot::EMPTY)),
            space_drag_scale_bits: AtomicU32::new(SPACE_DRAG_SCALE_MIN.to_bits()),
        }
    }
}

impl LatestPoseInputSlot {
    pub fn head_slot(&self) -> &LatestPoseSlot {
        &self.head
    }

    /// Sets the live Space Drag speed multiplier (`1.0..=10.0`, lock-free).
    pub fn set_space_drag_scale(&self, scale: f32) {
        if !scale.is_finite() {
            return;
        }
        let clamped = scale.clamp(SPACE_DRAG_SCALE_MIN, SPACE_DRAG_SCALE_MAX);
        self.space_drag_scale_bits
            .store(clamped.to_bits(), Ordering::Release);
    }

    /// Reads the current Space Drag speed multiplier (`1.0..=10.0`, lock-free).
    pub fn space_drag_scale(&self) -> f32 {
        let scale = f32::from_bits(self.space_drag_scale_bits.load(Ordering::Acquire));
        if scale.is_finite() {
            scale.clamp(SPACE_DRAG_SCALE_MIN, SPACE_DRAG_SCALE_MAX)
        } else {
            SPACE_DRAG_SCALE_MIN
        }
    }

    pub fn try_publish_head(&self, update: PoseUpdate) -> Result<PublishResult, SlotError> {
        let result = self.head.try_publish(update)?;
        // The history is only a lookup aid: never block or fail a publish on it.
        let generation = self.head_history_generation.load(Ordering::Acquire);
        if let Ok(mut history) = self.head_history.try_lock() {
            let at = (update.sequence as usize) % HEAD_HISTORY_LEN;
            history.items[at] = Some((generation, update));
            history.newest_session = Some(update.session_id);
        }
        Ok(result)
    }

    /// Exact head pose published with `sequence` in the current (newest) session,
    /// if it is still retained.
    pub fn head_pose_by_sequence(&self, sequence: u32) -> Option<PoseUpdate> {
        let generation = self.head_history_generation.load(Ordering::Acquire);
        let history = self.head_history.lock().ok()?;
        let session = history.newest_session?;
        let (entry_gen, candidate) = history.items[(sequence as usize) % HEAD_HISTORY_LEN]?;
        if entry_gen == generation
            && self.head_history_generation.load(Ordering::Acquire) == generation
            && candidate.sequence == sequence
            && candidate.session_id == session
        {
            Some(candidate)
        } else {
            None
        }
    }

    pub fn try_publish_controllers(
        &self,
        left: TouchPlusControllerState,
        right: TouchPlusControllerState,
    ) -> Result<(), SlotError> {
        if !left.is_well_formed() || !right.is_well_formed() {
            return Err(SlotError::InvalidSample);
        }
        let mut guard = match self.controllers.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(SlotError::Poisoned),
        };
        *guard = [left, right];
        Ok(())
    }

    /// Replaces the body block (v3). [`BodySnapshot::EMPTY`] removes the trackers.
    pub fn try_publish_body(&self, body: BodySnapshot) -> Result<(), SlotError> {
        if !body.is_well_formed() {
            return Err(SlotError::InvalidSample);
        }
        let generation = self.head_history_generation.load(Ordering::Acquire);
        let mut guard = match self.body.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(SlotError::Poisoned),
        };
        *guard = (generation, body);
        Ok(())
    }

    /// Reads the current body block without re-reading the head slot (for
    /// callers that already verified head validity).
    fn try_snapshot_body_unchecked(&self) -> Result<BodySnapshot, SlotError> {
        let generation = self.head_history_generation.load(Ordering::Acquire);
        match self.body.try_lock() {
            Ok(guard) => {
                if guard.0 == generation
                    && self.head_history_generation.load(Ordering::Acquire) == generation
                {
                    Ok(guard.1)
                } else {
                    Ok(BodySnapshot::EMPTY)
                }
            }
            Err(TryLockError::WouldBlock) => Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => Err(SlotError::Poisoned),
        }
    }

    /// Current body block; empty while the head slot holds no sample.
    pub fn try_snapshot_body(&self) -> Result<BodySnapshot, SlotError> {
        if matches!(
            self.head.try_snapshot()?,
            SlotSnapshot::Empty | SlotSnapshot::Invalidated(_)
        ) {
            return Ok(BodySnapshot::EMPTY);
        }
        self.try_snapshot_body_unchecked()
    }

    /// Replaces the optical hand-tracking block (v4). [`HandPoseSnapshot::EMPTY`] clears it.
    pub fn try_publish_hands(&self, hands: HandPoseSnapshot) -> Result<(), SlotError> {
        if !hands.is_well_formed() {
            return Err(SlotError::InvalidSample);
        }
        let generation = self.head_history_generation.load(Ordering::Acquire);
        let mut guard = match self.hands.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(SlotError::Poisoned),
        };
        *guard = (generation, hands);
        Ok(())
    }

    fn try_snapshot_hands_unchecked(&self) -> Result<HandPoseSnapshot, SlotError> {
        let generation = self.head_history_generation.load(Ordering::Acquire);
        match self.hands.try_lock() {
            Ok(guard) => {
                if guard.0 == generation
                    && self.head_history_generation.load(Ordering::Acquire) == generation
                {
                    Ok(guard.1)
                } else {
                    Ok(HandPoseSnapshot::EMPTY)
                }
            }
            Err(TryLockError::WouldBlock) => Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => Err(SlotError::Poisoned),
        }
    }

    /// Current optical hand-tracking block; empty while the head slot holds no sample.
    pub fn try_snapshot_hands(&self) -> Result<HandPoseSnapshot, SlotError> {
        if matches!(
            self.head.try_snapshot()?,
            SlotSnapshot::Empty | SlotSnapshot::Invalidated(_)
        ) {
            return Ok(HandPoseSnapshot::EMPTY);
        }
        self.try_snapshot_hands_unchecked()
    }

    pub fn invalidate(&self, reason: InvalidationReason) {
        self.head.invalidate(reason);
        let next_gen = self.head_history_generation.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut guard) = self.controllers.try_lock() {
            *guard = [TouchPlusControllerState::DISCONNECTED; 2];
        }
        if let Ok(mut guard) = self.body.try_lock() {
            *guard = (next_gen, BodySnapshot::EMPTY);
        }
        if let Ok(mut guard) = self.hands.try_lock() {
            *guard = (next_gen, HandPoseSnapshot::EMPTY);
        }
    }

    pub fn try_snapshot(&self) -> Result<(SlotSnapshot, [TouchPlusControllerState; 2]), SlotError> {
        let head = self.head.try_snapshot()?;
        let controllers = match self.controllers.try_lock() {
            Ok(guard) => *guard,
            Err(TryLockError::WouldBlock) => return Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(SlotError::Poisoned),
        };
        if matches!(head, SlotSnapshot::Empty | SlotSnapshot::Invalidated(_)) {
            return Ok((head, [TouchPlusControllerState::DISCONNECTED; 2]));
        }
        Ok((head, controllers))
    }

    pub fn try_push_haptic(&self, cmd: HapticPulseCmd) -> Result<(), SlotError> {
        if !cmd.is_well_formed() {
            return Err(SlotError::InvalidSample);
        }
        let mut ring = match self.haptics.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(SlotError::Poisoned),
        };
        ring.push(cmd);
        Ok(())
    }

    pub fn try_pop_haptic(&self) -> Result<Option<HapticPulseCmd>, SlotError> {
        let mut ring = match self.haptics.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Err(SlotError::Busy),
            Err(TryLockError::Poisoned(_)) => return Err(SlotError::Poisoned),
        };
        Ok(ring.pop())
    }
}

/// Complete Canal A v2 reply (head pose + both Touch Plus controllers).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseV2Reply {
    pub head: PoseReply,
    pub left: TouchPlusControllerState,
    pub right: TouchPlusControllerState,
}

/// Complete Canal A v3 reply: the v2 reply plus the body trackers.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseV3Reply {
    pub v2: PoseV2Reply,
    pub body: BodySnapshot,
}

/// Optical OpenXR hand tracking snapshot carried by Canal A v4 (`[left, right]`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandPoseSnapshot {
    pub hands: [Option<HandTrackingHand>; 2],
}

impl HandPoseSnapshot {
    pub const EMPTY: Self = Self {
        hands: [None, None],
    };

    pub fn is_well_formed(&self) -> bool {
        self.hands
            .iter()
            .flatten()
            .all(HandTrackingHand::is_well_formed)
    }
}

impl Default for HandPoseSnapshot {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Complete Canal A v4 reply: the v3 reply plus optical OpenXR hands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseV4Reply {
    pub v3: PoseV3Reply,
    pub hands: HandPoseSnapshot,
}

/// Complete Canal A v5 reply: the v4 reply plus live Space Drag speed multiplier.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseV5Reply {
    pub v4: PoseV4Reply,
    pub space_drag_scale: f32,
}

#[derive(Clone, Copy, Debug)]
enum PoseV2RequestKind {
    GetLatest(PoseCursor),
    SendHaptic {
        cursor: PoseCursor,
        cmd: HapticPulseCmd,
    },
}

/// Non-callback worker client for Canal A v2/v3 (`PoseIpc` + controllers +
/// haptics, plus body trackers with the `_v3` methods).
///
/// A server that predates v3 closes the connection on a v3 request; the
/// caller then reconnects and uses the v2 methods.
pub struct PoseV2Client {
    stream: UnixStream,
}

impl PoseV2Client {
    pub fn connect_timeout(path: impl AsRef<Path>, timeout: Duration) -> io::Result<Self> {
        Ok(Self {
            stream: crate::connect::connect_timeout(path.as_ref(), timeout)?,
        })
    }

    pub fn from_stream(stream: UnixStream) -> io::Result<Self> {
        crate::connect::verify_same_user(&stream)?;
        Ok(Self { stream })
    }

    pub fn request_latest_timeout(
        &mut self,
        cursor: PoseCursor,
        timeout: Duration,
    ) -> io::Result<PoseV2Reply> {
        self.exchange(
            PoseV2RequestKind::GetLatest(cursor),
            PROTOCOL_VERSION_V2,
            timeout,
        )
        .map(|reply| reply.v4.v3.v2)
    }

    /// v3 request: like [`Self::request_latest_timeout`] plus the body block.
    pub fn request_latest_v3_timeout(
        &mut self,
        cursor: PoseCursor,
        timeout: Duration,
    ) -> io::Result<PoseV3Reply> {
        self.exchange(
            PoseV2RequestKind::GetLatest(cursor),
            PROTOCOL_VERSION_V3,
            timeout,
        )
        .map(|reply| reply.v4.v3)
    }

    /// v4 request: like [`Self::request_latest_v3_timeout`] plus optical hands.
    pub fn request_latest_v4_timeout(
        &mut self,
        cursor: PoseCursor,
        timeout: Duration,
    ) -> io::Result<PoseV4Reply> {
        self.exchange(
            PoseV2RequestKind::GetLatest(cursor),
            PROTOCOL_VERSION_V4,
            timeout,
        )
        .map(|reply| reply.v4)
    }

    /// v5 request: like [`Self::request_latest_v4_timeout`] plus live Space Drag scale.
    pub fn request_latest_v5_timeout(
        &mut self,
        cursor: PoseCursor,
        timeout: Duration,
    ) -> io::Result<PoseV5Reply> {
        self.exchange(
            PoseV2RequestKind::GetLatest(cursor),
            PROTOCOL_VERSION_V5,
            timeout,
        )
    }

    pub fn send_haptic_timeout(
        &mut self,
        cursor: PoseCursor,
        cmd: HapticPulseCmd,
        timeout: Duration,
    ) -> io::Result<PoseV2Reply> {
        if !cmd.is_well_formed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "malformed haptic command",
            ));
        }
        self.exchange(
            PoseV2RequestKind::SendHaptic { cursor, cmd },
            PROTOCOL_VERSION_V2,
            timeout,
        )
        .map(|reply| reply.v4.v3.v2)
    }

    /// v3 haptic request: queues `cmd` and returns the latest state with the body.
    pub fn send_haptic_v3_timeout(
        &mut self,
        cursor: PoseCursor,
        cmd: HapticPulseCmd,
        timeout: Duration,
    ) -> io::Result<PoseV3Reply> {
        if !cmd.is_well_formed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "malformed haptic command",
            ));
        }
        self.exchange(
            PoseV2RequestKind::SendHaptic { cursor, cmd },
            PROTOCOL_VERSION_V3,
            timeout,
        )
        .map(|reply| reply.v4.v3)
    }

    /// v4 haptic request: queues `cmd` and returns the latest state with body and hands.
    pub fn send_haptic_v4_timeout(
        &mut self,
        cursor: PoseCursor,
        cmd: HapticPulseCmd,
        timeout: Duration,
    ) -> io::Result<PoseV4Reply> {
        if !cmd.is_well_formed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "malformed haptic command",
            ));
        }
        self.exchange(
            PoseV2RequestKind::SendHaptic { cursor, cmd },
            PROTOCOL_VERSION_V4,
            timeout,
        )
        .map(|reply| reply.v4)
    }

    /// v5 haptic request: queues `cmd` and returns the latest state with body, hands, and Space Drag scale.
    pub fn send_haptic_v5_timeout(
        &mut self,
        cursor: PoseCursor,
        cmd: HapticPulseCmd,
        timeout: Duration,
    ) -> io::Result<PoseV5Reply> {
        if !cmd.is_well_formed() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "malformed haptic command",
            ));
        }
        self.exchange(
            PoseV2RequestKind::SendHaptic { cursor, cmd },
            PROTOCOL_VERSION_V5,
            timeout,
        )
    }

    fn exchange(
        &mut self,
        request: PoseV2RequestKind,
        version: u16,
        timeout: Duration,
    ) -> io::Result<PoseV5Reply> {
        if timeout.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "zero exchange timeout",
            ));
        }
        let original_read = self.stream.read_timeout()?;
        let original_write = self.stream.write_timeout()?;
        let started = Instant::now();
        let encoded = encode_request(request, version);
        let result = (|| {
            write_fixed(&mut self.stream, &encoded, started, Some(timeout))?;
            let mut response = [0; RESPONSE_V5_LEN];
            let len = match version {
                PROTOCOL_VERSION_V5 => RESPONSE_V5_LEN,
                PROTOCOL_VERSION_V4 => RESPONSE_V4_LEN,
                PROTOCOL_VERSION_V3 => RESPONSE_V3_LEN,
                _ => RESPONSE_V2_LEN,
            };
            read_fixed(
                &mut self.stream,
                &mut response[..len],
                started,
                Some(timeout),
                false,
            )?;
            decode_response(&response[..len], version)
        })();
        let _ = self.stream.set_read_timeout(original_read);
        let _ = self.stream.set_write_timeout(original_write);
        result
    }
}

fn read_v2_request_until(
    stream: &mut UnixStream,
    bytes: &mut [u8; REQUEST_V2_LEN],
    timeout: Option<Duration>,
    stop: &AtomicBool,
) -> io::Result<bool> {
    let mut offset = 0;
    let mut frame_started: Option<Instant> = None;
    while offset < bytes.len() {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        let step_timeout = if let Some(started) = frame_started {
            remaining(started, timeout)?
        } else {
            timeout
        };
        stream.set_read_timeout(step_timeout)?;
        match stream.read(&mut bytes[offset..]) {
            Ok(0) if offset == 0 => return Ok(false),
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated pose IPC frame",
                ))
            }
            Ok(count) => {
                if offset == 0 {
                    frame_started = Some(Instant::now());
                }
                offset += count;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error)
                if offset == 0
                    && matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
            {
                continue;
            }
            Err(_) if stop.load(Ordering::Acquire) => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    if let Some(started) = frame_started {
        remaining(started, timeout)?;
    }
    Ok(true)
}

/// Serves one Canal A connection until client disconnect or stop flag. Each
/// request is answered in its own version (v2 or v3).
pub fn serve_v2_connection_until(
    mut stream: UnixStream,
    server_epoch: ServerEpoch,
    slot: &LatestPoseInputSlot,
    stop: &AtomicBool,
) -> io::Result<crate::PoseIpcReport> {
    if server_epoch.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pose v2 IPC server epoch must be nonzero",
        ));
    }
    let mut report = crate::PoseIpcReport::default();
    loop {
        if stop.load(Ordering::Acquire) {
            return Ok(report);
        }
        let mut req_bytes = [0; REQUEST_V2_LEN];
        let timeout = stream.read_timeout()?;
        let read_ok = read_v2_request_until(&mut stream, &mut req_bytes, timeout, stop);
        let _ = stream.set_read_timeout(timeout);
        if !read_ok? {
            return Ok(report);
        }
        report.requests = report.requests.saturating_add(1);

        let (request, version) = decode_request(&req_bytes)?;
        let cursor = match request {
            PoseV2RequestKind::GetLatest(cursor) => cursor,
            PoseV2RequestKind::SendHaptic { cursor, cmd } => {
                let _ = slot.try_push_haptic(cmd);
                cursor
            }
        };

        let (head_state, controllers) = match slot.try_snapshot() {
            Ok((SlotSnapshot::Empty, c)) => {
                report.no_sample = report.no_sample.saturating_add(1);
                (PoseReplyState::NoSample, c)
            }
            Ok((SlotSnapshot::Invalidated(reason), c)) => {
                report.invalidated = report.invalidated.saturating_add(1);
                (PoseReplyState::Invalidated(reason), c)
            }
            Ok((SlotSnapshot::Sample(update), c)) => {
                let unchanged = cursor.server_epoch == server_epoch
                    && cursor.session_id == update.session_id
                    && cursor.sequence == update.sequence
                    && cursor.reference_space_generation == update.reference_space_generation.get()
                    && cursor.pose_time_pc_ns == update.pose_time_pc.as_nanos();
                if unchanged {
                    report.unchanged = report.unchanged.saturating_add(1);
                    (PoseReplyState::Unchanged(update), c)
                } else {
                    report.updated = report.updated.saturating_add(1);
                    (PoseReplyState::Updated(update), c)
                }
            }
            Err(SlotError::Busy | SlotError::Poisoned) => {
                report.busy = report.busy.saturating_add(1);
                (
                    PoseReplyState::Busy,
                    [TouchPlusControllerState::DISCONNECTED; 2],
                )
            }
            Err(SlotError::InvalidSample) => unreachable!(),
        };

        let mut encoded = [0; RESPONSE_V5_LEN];
        let len = if version == PROTOCOL_VERSION_V5 || version == PROTOCOL_VERSION_V4 {
            let (head_state_out, controllers_out, body, hands) = match head_state {
                PoseReplyState::Updated(_) | PoseReplyState::Unchanged(_) => {
                    match (
                        slot.try_snapshot_body_unchecked(),
                        slot.try_snapshot_hands_unchecked(),
                    ) {
                        (Ok(body), Ok(hands)) => (head_state, controllers, body, hands),
                        (Err(SlotError::Busy | SlotError::Poisoned), _)
                        | (_, Err(SlotError::Busy | SlotError::Poisoned)) => {
                            report.busy = report.busy.saturating_add(1);
                            (
                                PoseReplyState::Busy,
                                [TouchPlusControllerState::DISCONNECTED; 2],
                                BodySnapshot::EMPTY,
                                HandPoseSnapshot::EMPTY,
                            )
                        }
                        (Err(SlotError::InvalidSample), _) | (_, Err(SlotError::InvalidSample)) => {
                            unreachable!()
                        }
                    }
                }
                PoseReplyState::NoSample
                | PoseReplyState::Invalidated(_)
                | PoseReplyState::Busy => (
                    head_state,
                    controllers,
                    BodySnapshot::EMPTY,
                    HandPoseSnapshot::EMPTY,
                ),
            };
            let v3 = PoseV3Reply {
                v2: PoseV2Reply {
                    head: PoseReply {
                        server_epoch,
                        state: head_state_out,
                    },
                    left: controllers_out[0],
                    right: controllers_out[1],
                },
                body,
            };
            let v4 = PoseV4Reply { v3, hands };
            if version == PROTOCOL_VERSION_V5 {
                encode_v5_response(
                    &mut encoded,
                    PoseV5Reply {
                        v4,
                        space_drag_scale: slot.space_drag_scale(),
                    },
                );
                RESPONSE_V5_LEN
            } else {
                encode_v4_response(
                    (&mut encoded[..RESPONSE_V4_LEN])
                        .try_into()
                        .expect("RESPONSE_V4_LEN slice"),
                    v4,
                );
                RESPONSE_V4_LEN
            }
        } else if version == PROTOCOL_VERSION_V3 {
            let (head_state_out, controllers_out, body) = match head_state {
                PoseReplyState::Updated(_) | PoseReplyState::Unchanged(_) => {
                    match slot.try_snapshot_body_unchecked() {
                        Ok(body) => (head_state, controllers, body),
                        Err(SlotError::Busy | SlotError::Poisoned) => {
                            report.busy = report.busy.saturating_add(1);
                            (
                                PoseReplyState::Busy,
                                [TouchPlusControllerState::DISCONNECTED; 2],
                                BodySnapshot::EMPTY,
                            )
                        }
                        Err(SlotError::InvalidSample) => unreachable!(),
                    }
                }
                PoseReplyState::NoSample
                | PoseReplyState::Invalidated(_)
                | PoseReplyState::Busy => (head_state, controllers, BodySnapshot::EMPTY),
            };
            let v2 = PoseV2Reply {
                head: PoseReply {
                    server_epoch,
                    state: head_state_out,
                },
                left: controllers_out[0],
                right: controllers_out[1],
            };
            encode_v3_response(
                (&mut encoded[..RESPONSE_V3_LEN])
                    .try_into()
                    .expect("RESPONSE_V3_LEN slice"),
                PoseV3Reply { v2, body },
            );
            RESPONSE_V3_LEN
        } else {
            let v2 = PoseV2Reply {
                head: PoseReply {
                    server_epoch,
                    state: head_state,
                },
                left: controllers[0],
                right: controllers[1],
            };
            encoded[..RESPONSE_V2_LEN].copy_from_slice(&encode_v2_response(v2));
            RESPONSE_V2_LEN
        };
        let w_timeout = stream.write_timeout()?;
        write_fixed(&mut stream, &encoded[..len], Instant::now(), w_timeout)?;
        let _ = stream.set_write_timeout(w_timeout);
    }
}

/// Owner-only listener binding helper shared with `PoseIpcListener` semantics.
pub fn bind_v2_listener(path: impl AsRef<Path>) -> io::Result<UnixListener> {
    crate::connect::validate_private_parent(path.as_ref())?;
    let listener = UnixListener::bind(path.as_ref())?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn encode_request(request: PoseV2RequestKind, version: u16) -> [u8; REQUEST_V2_LEN] {
    let mut bytes = [0; REQUEST_V2_LEN];
    bytes[..4].copy_from_slice(MAGIC);
    put_u16(&mut bytes, 4, version);
    put_u16(&mut bytes, 6, REQUEST_V2_LEN as u16);
    match request {
        PoseV2RequestKind::GetLatest(cursor) => {
            bytes[8] = REQUEST_GET_LATEST;
            encode_cursor(&mut bytes, 12, cursor);
        }
        PoseV2RequestKind::SendHaptic { cursor, cmd } => {
            bytes[8] = REQUEST_SEND_HAPTIC;
            encode_cursor(&mut bytes, 12, cursor);
            bytes[60] = cmd.controller;
            put_u32(&mut bytes, 64, cmd.start_offset_s.to_bits());
            put_u32(&mut bytes, 68, cmd.duration_s.to_bits());
            put_u32(&mut bytes, 72, cmd.frequency_hz.to_bits());
            put_u32(&mut bytes, 76, cmd.amplitude.to_bits());
        }
    }
    bytes
}

fn decode_request(bytes: &[u8; REQUEST_V2_LEN]) -> io::Result<(PoseV2RequestKind, u16)> {
    let version = get_u16(bytes, 4);
    if &bytes[..4] != MAGIC
        || !matches!(
            version,
            PROTOCOL_VERSION_V2 | PROTOCOL_VERSION_V3 | PROTOCOL_VERSION_V4 | PROTOCOL_VERSION_V5
        )
        || usize::from(get_u16(bytes, 6)) != REQUEST_V2_LEN
        || !is_zero(&bytes[9..12])
    {
        return Err(invalid_data("invalid pose v2 IPC request header"));
    }
    let cursor = decode_cursor(bytes, 12)?;
    let kind = match bytes[8] {
        REQUEST_GET_LATEST if is_zero(&bytes[60..]) => PoseV2RequestKind::GetLatest(cursor),
        REQUEST_SEND_HAPTIC if is_zero(&bytes[61..64]) => {
            let cmd = HapticPulseCmd {
                controller: bytes[60],
                start_offset_s: f32::from_bits(get_u32(bytes, 64)),
                duration_s: f32::from_bits(get_u32(bytes, 68)),
                frequency_hz: f32::from_bits(get_u32(bytes, 72)),
                amplitude: f32::from_bits(get_u32(bytes, 76)),
            };
            if !cmd.is_well_formed() {
                return Err(invalid_data("malformed haptic pulse command"));
            }
            PoseV2RequestKind::SendHaptic { cursor, cmd }
        }
        _ => return Err(invalid_data("invalid pose v2 IPC request kind or padding")),
    };
    Ok((kind, version))
}

fn encode_v2_response(reply: PoseV2Reply) -> [u8; RESPONSE_V2_LEN] {
    let mut bytes = [0; RESPONSE_V2_LEN];
    let prefix =
        encode_response_with_version(reply.head, PROTOCOL_VERSION_V2, RESPONSE_V2_LEN as u16);
    bytes[..RESPONSE_LEN].copy_from_slice(&prefix);
    encode_controller(
        &mut bytes[RESPONSE_LEN..RESPONSE_LEN + CONTROLLER_WIRE_LEN],
        reply.left,
    );
    encode_controller(
        &mut bytes[RESPONSE_LEN + CONTROLLER_WIRE_LEN..RESPONSE_V2_LEN],
        reply.right,
    );
    bytes
}

/// The v2 layout with the v3 version/length in the prefix, then the body.
fn encode_v3_response(dst: &mut [u8; RESPONSE_V3_LEN], reply: PoseV3Reply) {
    let prefix =
        encode_response_with_version(reply.v2.head, PROTOCOL_VERSION_V3, RESPONSE_V3_LEN as u16);
    dst[..RESPONSE_LEN].copy_from_slice(&prefix);
    encode_controller(
        &mut dst[RESPONSE_LEN..RESPONSE_LEN + CONTROLLER_WIRE_LEN],
        reply.v2.left,
    );
    encode_controller(
        &mut dst[RESPONSE_LEN + CONTROLLER_WIRE_LEN..RESPONSE_V2_LEN],
        reply.v2.right,
    );
    encode_body(&mut dst[RESPONSE_V2_LEN..], &reply.body);
}

/// The v3 layout with the v4 version/length in the prefix, then the optical hand block.
fn encode_v4_response(dst: &mut [u8; RESPONSE_V4_LEN], reply: PoseV4Reply) {
    let prefix = encode_response_with_version(
        reply.v3.v2.head,
        PROTOCOL_VERSION_V4,
        RESPONSE_V4_LEN as u16,
    );
    dst[..RESPONSE_LEN].copy_from_slice(&prefix);
    encode_controller(
        &mut dst[RESPONSE_LEN..RESPONSE_LEN + CONTROLLER_WIRE_LEN],
        reply.v3.v2.left,
    );
    encode_controller(
        &mut dst[RESPONSE_LEN + CONTROLLER_WIRE_LEN..RESPONSE_V2_LEN],
        reply.v3.v2.right,
    );
    encode_body(&mut dst[RESPONSE_V2_LEN..RESPONSE_V3_LEN], &reply.v3.body);
    encode_hands(&mut dst[RESPONSE_V3_LEN..], &reply.hands);
}

/// The v4 layout with the v5 version/length in the prefix, then the Space Drag scale.
fn encode_v5_response(dst: &mut [u8; RESPONSE_V5_LEN], reply: PoseV5Reply) {
    let prefix = encode_response_with_version(
        reply.v4.v3.v2.head,
        PROTOCOL_VERSION_V5,
        RESPONSE_V5_LEN as u16,
    );
    dst[..RESPONSE_LEN].copy_from_slice(&prefix);
    encode_controller(
        &mut dst[RESPONSE_LEN..RESPONSE_LEN + CONTROLLER_WIRE_LEN],
        reply.v4.v3.v2.left,
    );
    encode_controller(
        &mut dst[RESPONSE_LEN + CONTROLLER_WIRE_LEN..RESPONSE_V2_LEN],
        reply.v4.v3.v2.right,
    );
    encode_body(
        &mut dst[RESPONSE_V2_LEN..RESPONSE_V3_LEN],
        &reply.v4.v3.body,
    );
    encode_hands(&mut dst[RESPONSE_V3_LEN..RESPONSE_V4_LEN], &reply.v4.hands);
    let scale = if reply.space_drag_scale.is_finite() {
        reply
            .space_drag_scale
            .clamp(SPACE_DRAG_SCALE_MIN, SPACE_DRAG_SCALE_MAX)
    } else {
        SPACE_DRAG_SCALE_MIN
    };
    put_u32(dst, RESPONSE_V4_LEN, scale.to_bits());
}

fn encode_hands(dst: &mut [u8], snapshot: &HandPoseSnapshot) {
    dst.fill(0);
    let mask = u8::from(snapshot.hands[0].is_some()) | (u8::from(snapshot.hands[1].is_some()) << 1);
    dst[0] = mask;
    for (slot_idx, hand) in snapshot.hands.iter().enumerate() {
        let Some(hand) = hand else {
            continue;
        };
        let off = 1 + slot_idx * HAND_STATE_WIRE_LEN;
        let out = &mut dst[off..off + HAND_STATE_WIRE_LEN];
        out[0] = hand.flags;
        out[1..5].copy_from_slice(&hand.pinch_strength);
        for (i, v) in hand.wrist_position.iter().enumerate() {
            put_u32(out, 5 + i * 4, v.to_bits());
        }
        for (i, v) in hand.wrist_orientation.iter().enumerate() {
            put_u32(out, 17 + i * 4, v.to_bits());
        }
        put_u32(out, 33, hand.valid_joint_mask);
        for (j, joint) in hand.joints.iter().enumerate() {
            let joff = 37 + j * 14;
            for (k, c) in joint.rel_pos_tenth_mm.iter().enumerate() {
                put_u16(out, joff + k * 2, *c as u16);
            }
            for (k, q) in joint.local_orient_q15.iter().enumerate() {
                put_u16(out, joff + 6 + k * 2, *q as u16);
            }
        }
    }
}

fn decode_hands(src: &[u8]) -> io::Result<HandPoseSnapshot> {
    if src.len() != HAND_BLOCK_LEN {
        return Err(invalid_data("invalid hand tracking IPC block length"));
    }
    let mask = src[0];
    if mask > 0x03 {
        return Err(invalid_data("invalid hand tracking IPC mask"));
    }
    let mut hands = [None, None];
    for (slot_idx, slot) in hands.iter_mut().enumerate() {
        if (mask & (1 << slot_idx)) == 0 {
            continue;
        }
        let off = 1 + slot_idx * HAND_STATE_WIRE_LEN;
        let inp = &src[off..off + HAND_STATE_WIRE_LEN];
        let flags = inp[0];
        let pinch_strength = [inp[1], inp[2], inp[3], inp[4]];
        let wrist_position = [
            f32::from_bits(get_u32(inp, 5)),
            f32::from_bits(get_u32(inp, 9)),
            f32::from_bits(get_u32(inp, 13)),
        ];
        let wrist_orientation = [
            f32::from_bits(get_u32(inp, 17)),
            f32::from_bits(get_u32(inp, 21)),
            f32::from_bits(get_u32(inp, 25)),
            f32::from_bits(get_u32(inp, 29)),
        ];
        let valid_joint_mask = get_u32(inp, 33);
        let mut joints = [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT];
        for (j, joint) in joints.iter_mut().enumerate() {
            let joff = 37 + j * 14;
            joint.rel_pos_tenth_mm = [
                get_u16(inp, joff) as i16,
                get_u16(inp, joff + 2) as i16,
                get_u16(inp, joff + 4) as i16,
            ];
            joint.local_orient_q15 = [
                get_u16(inp, joff + 6) as i16,
                get_u16(inp, joff + 8) as i16,
                get_u16(inp, joff + 10) as i16,
                get_u16(inp, joff + 12) as i16,
            ];
        }
        let hand = HandTrackingHand {
            flags,
            pinch_strength,
            wrist_position,
            wrist_orientation,
            valid_joint_mask,
            joints,
        };
        if !hand.is_well_formed() {
            return Err(invalid_data("invalid hand tracking IPC sample"));
        }
        *slot = Some(hand);
    }
    Ok(HandPoseSnapshot { hands })
}

/// Decodes a v2 (`RESPONSE_V2_LEN`), v3 (`RESPONSE_V3_LEN`), v4 (`RESPONSE_V4_LEN`),
/// or v5 (`RESPONSE_V5_LEN`) response.
fn decode_response(bytes: &[u8], version: u16) -> io::Result<PoseV5Reply> {
    let total = match version {
        PROTOCOL_VERSION_V5 => RESPONSE_V5_LEN,
        PROTOCOL_VERSION_V4 => RESPONSE_V4_LEN,
        PROTOCOL_VERSION_V3 => RESPONSE_V3_LEN,
        _ => RESPONSE_V2_LEN,
    };
    if bytes.len() != total {
        return Err(invalid_data("pose IPC response has the wrong length"));
    }
    let head = decode_response_prefix(bytes, version, total)?;
    let left = decode_controller(&bytes[RESPONSE_LEN..RESPONSE_LEN + CONTROLLER_WIRE_LEN])?;
    let right = decode_controller(&bytes[RESPONSE_LEN + CONTROLLER_WIRE_LEN..RESPONSE_V2_LEN])?;
    let body = if version >= PROTOCOL_VERSION_V3 {
        decode_body(&bytes[RESPONSE_V2_LEN..RESPONSE_V3_LEN])?
    } else {
        BodySnapshot::EMPTY
    };
    let hands = if version >= PROTOCOL_VERSION_V4 {
        decode_hands(&bytes[RESPONSE_V3_LEN..RESPONSE_V4_LEN])?
    } else {
        HandPoseSnapshot::EMPTY
    };
    let space_drag_scale = if version == PROTOCOL_VERSION_V5 {
        let scale = f32::from_bits(get_u32(bytes, RESPONSE_V4_LEN));
        if !scale.is_finite() || !(SPACE_DRAG_SCALE_MIN..=SPACE_DRAG_SCALE_MAX).contains(&scale) {
            return Err(invalid_data("pose v5 IPC space_drag_scale out of range"));
        }
        scale
    } else {
        SPACE_DRAG_SCALE_MIN
    };
    Ok(PoseV5Reply {
        v4: PoseV4Reply {
            v3: PoseV3Reply {
                v2: PoseV2Reply { head, left, right },
                body,
            },
            hands,
        },
        space_drag_scale,
    })
}

fn encode_controller(dst: &mut [u8], ctrl: TouchPlusControllerState) {
    dst[0] = u8::from(ctrl.connected);
    dst[1] = 0;
    put_u16(dst, 2, encode_validity(ctrl.sample));
    put_u64(dst, 4, ctrl.buttons_pressed);
    put_u64(dst, 12, ctrl.buttons_touched);
    put_u32(dst, 20, ctrl.trigger.to_bits());
    put_u32(dst, 24, ctrl.grip.to_bits());
    put_u32(dst, 28, ctrl.thumbstick[0].to_bits());
    put_u32(dst, 32, ctrl.thumbstick[1].to_bits());
    encode_pose_floats(dst, 36, ctrl.sample.pose);
}

fn decode_controller(src: &[u8]) -> io::Result<TouchPlusControllerState> {
    if src[0] > 1 || src[1] != 0 {
        return Err(invalid_data("invalid controller header"));
    }
    let connected = src[0] == 1;
    let validity = get_u16(src, 2);
    let sample = decode_pose_sample(src, validity, 36)?;
    let ctrl = TouchPlusControllerState {
        connected,
        sample,
        buttons_pressed: get_u64(src, 4),
        buttons_touched: get_u64(src, 12),
        trigger: f32::from_bits(get_u32(src, 20)),
        grip: f32::from_bits(get_u32(src, 24)),
        thumbstick: [
            f32::from_bits(get_u32(src, 28)),
            f32::from_bits(get_u32(src, 32)),
        ],
    };
    if !ctrl.is_well_formed() {
        return Err(invalid_data("malformed controller snapshot"));
    }
    Ok(ctrl)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PoseSource;
    use snail_core::{
        ClockDomain, DurationNs, PoseComponentState, ReferenceSpaceGeneration, SessionId,
        TimestampNs,
    };
    use std::sync::Arc;

    #[test]
    fn head_history_finds_poses_the_consumer_never_sampled() {
        let slot = LatestPoseInputSlot::default();
        assert!(slot.head_pose_by_sequence(1).is_none());
        for seq in 1..=5 {
            slot.try_publish_head(sample_head_update(seq)).unwrap();
        }
        // The latest-only slot holds sequence 5; the game may have used 3.
        assert_eq!(slot.head_pose_by_sequence(3).unwrap().sequence, 3);
        assert!(slot.head_pose_by_sequence(9).is_none());
        // Old entries are evicted after HEAD_HISTORY_LEN publishes.
        for seq in 6..(6 + HEAD_HISTORY_LEN as u32) {
            slot.try_publish_head(sample_head_update(seq)).unwrap();
        }
        assert!(slot.head_pose_by_sequence(3).is_none());
        assert!(slot
            .head_pose_by_sequence(6 + HEAD_HISTORY_LEN as u32 - 1)
            .is_some());
        slot.invalidate(InvalidationReason::SessionEnded);
        assert!(slot.head_pose_by_sequence(10).is_none());
        // Publishing a new session isolates lookups from prior sessions even
        // without an explicit invalidate() in between.
        let mut s1 = sample_head_update(3);
        s1.session_id = SessionId::new(100);
        slot.try_publish_head(s1).unwrap();
        assert_eq!(
            slot.head_pose_by_sequence(3).unwrap().session_id,
            SessionId::new(100)
        );
        let mut s2 = sample_head_update(1);
        s2.session_id = SessionId::new(200);
        slot.try_publish_head(s2).unwrap();
        assert!(slot.head_pose_by_sequence(3).is_none());
        assert_eq!(
            slot.head_pose_by_sequence(1).unwrap().session_id,
            SessionId::new(200)
        );
    }

    fn sample_head_update(seq: u32) -> PoseUpdate {
        PoseUpdate {
            source: PoseSource::SyntheticAppSpace,
            source_space_id: 1,
            session_id: SessionId::new(42),
            sequence: seq,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: TimestampNs::new(ClockDomain::Headset, 1_000),
            pose_time_headset: TimestampNs::new(ClockDomain::Headset, 2_000),
            target_display_time_headset: TimestampNs::new(ClockDomain::Headset, 12_000),
            received_at_pc: TimestampNs::new(ClockDomain::Pc, 10_000),
            observed_at_pc: TimestampNs::new(ClockDomain::Pc, 10_100),
            pose_time_pc: TimestampNs::new(ClockDomain::Pc, 11_000),
            target_display_time_pc: TimestampNs::new(ClockDomain::Pc, 22_000),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose::IDENTITY,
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

    #[test]
    fn v2_roundtrips_head_controllers_and_haptic_commands() {
        let (client_sock, server_sock) = UnixStream::pair().unwrap();
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(99);
        let stop = Arc::new(AtomicBool::new(false));

        let left = TouchPlusControllerState {
            connected: true,
            sample: PoseSample {
                pose: Pose {
                    position: [-0.2, 1.1, -0.35],
                    ..Pose::IDENTITY
                },
                validity: PoseValidity {
                    position: PoseComponentState::Tracked,
                    orientation: PoseComponentState::Tracked,
                    linear_velocity_valid: false,
                    angular_velocity_valid: false,
                },
                predicted: false,
            },
            buttons_pressed: touch_plus_buttons::X | touch_plus_buttons::TRIGGER_CLICK,
            buttons_touched: touch_plus_buttons::THUMBREST,
            trigger: 0.85,
            grip: 0.25,
            thumbstick: [0.4, -0.6],
        };
        let right = TouchPlusControllerState::DISCONNECTED;
        slot.try_publish_head(sample_head_update(7)).unwrap();
        slot.try_publish_controllers(left, right).unwrap();

        let srv_slot = slot.clone();
        let srv_stop = stop.clone();
        let srv = std::thread::spawn(move || {
            serve_v2_connection_until(server_sock, epoch, &srv_slot, &srv_stop)
        });

        let mut client = PoseV2Client {
            stream: client_sock,
        };
        let reply = client
            .request_latest_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert_eq!(reply.head.server_epoch, epoch);
        assert!(matches!(reply.head.state, PoseReplyState::Updated(_)));
        assert_eq!(reply.left, left);
        assert_eq!(reply.right, right);

        let haptic = HapticPulseCmd {
            controller: 0,
            start_offset_s: 0.0,
            duration_s: 0.05,
            frequency_hz: 160.0,
            amplitude: 0.75,
        };
        let cursor = PoseCursor::EMPTY.after(reply.head);
        let reply2 = client
            .send_haptic_timeout(cursor, haptic, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(reply2.head.state, PoseReplyState::Unchanged(_)));
        assert_eq!(slot.try_pop_haptic().unwrap(), Some(haptic));
        assert_eq!(slot.try_pop_haptic().unwrap(), None);

        drop(client);
        let report = srv.join().unwrap().unwrap();
        assert_eq!(report.updated, 1);
        assert_eq!(report.unchanged, 1);
    }

    fn spawn_server(
        slot: Arc<LatestPoseInputSlot>,
        epoch: ServerEpoch,
    ) -> (
        PoseV2Client,
        std::thread::JoinHandle<io::Result<crate::PoseIpcReport>>,
    ) {
        let (client_sock, server_sock) = UnixStream::pair().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let srv =
            std::thread::spawn(move || serve_v2_connection_until(server_sock, epoch, &slot, &stop));
        (
            PoseV2Client {
                stream: client_sock,
            },
            srv,
        )
    }

    #[test]
    fn new_client_new_server_v3_carries_the_body() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(7);
        slot.try_publish_head(sample_head_update(4)).unwrap();
        let body = crate::body::sample_body(6);
        slot.try_publish_body(body).unwrap();
        let (mut client, srv) = spawn_server(slot.clone(), epoch);

        let reply = client
            .request_latest_v3_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(reply.v2.head.state, PoseReplyState::Updated(_)));
        assert_eq!(reply.body, body);
        // v2 and v3 requests can be mixed on one connection.
        let v2 = client
            .request_latest_timeout(
                PoseCursor::EMPTY.after(reply.v2.head),
                Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(v2.head.server_epoch, epoch);
        assert!(matches!(v2.head.state, PoseReplyState::Unchanged(_)));
        let haptic = HapticPulseCmd {
            controller: 1,
            start_offset_s: 0.0,
            duration_s: 0.02,
            frequency_hz: 100.0,
            amplitude: 0.3,
        };
        let r3 = client
            .send_haptic_v3_timeout(PoseCursor::EMPTY, haptic, Duration::from_secs(1))
            .unwrap();
        assert_eq!(r3.body, body);
        assert_eq!(slot.try_pop_haptic().unwrap(), Some(haptic));

        // Invalidation drops the body with the head.
        slot.invalidate(InvalidationReason::SessionEnded);
        let r4 = client
            .request_latest_v3_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(r4.v2.head.state, PoseReplyState::Invalidated(_)));
        assert_eq!(r4.body, BodySnapshot::EMPTY);
        drop(client);
        assert_eq!(srv.join().unwrap().unwrap().requests, 4);
    }

    #[test]
    fn old_client_new_server_gets_the_unchanged_v2_bytes() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(8);
        slot.try_publish_head(sample_head_update(5)).unwrap();
        slot.try_publish_body(crate::body::sample_body(8)).unwrap();
        let (client_sock, server_sock) = UnixStream::pair().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let srv_slot = slot.clone();
        let srv = std::thread::spawn(move || {
            serve_v2_connection_until(server_sock, epoch, &srv_slot, &stop)
        });
        // Exactly what a pre-v3 client writes and reads.
        let mut sock = client_sock;
        let request = encode_request(
            PoseV2RequestKind::GetLatest(PoseCursor::EMPTY),
            PROTOCOL_VERSION_V2,
        );
        write_fixed(
            &mut sock,
            &request,
            Instant::now(),
            Some(Duration::from_secs(1)),
        )
        .unwrap();
        let mut response = [0_u8; RESPONSE_V2_LEN];
        read_fixed(
            &mut sock,
            &mut response,
            Instant::now(),
            Some(Duration::from_secs(1)),
            false,
        )
        .unwrap();
        let (head, controllers) = slot.try_snapshot().unwrap();
        let SlotSnapshot::Sample(update) = head else {
            panic!("no sample")
        };
        let expected = encode_v2_response(PoseV2Reply {
            head: PoseReply {
                server_epoch: epoch,
                state: PoseReplyState::Updated(update),
            },
            left: controllers[0],
            right: controllers[1],
        });
        assert_eq!(response, expected);
        drop(sock);
        assert_eq!(srv.join().unwrap().unwrap().requests, 1);
    }

    /// A pre-v3 server: exact v2 version check, error (connection closed) otherwise.
    fn old_server(mut stream: UnixStream, slot: &LatestPoseInputSlot, epoch: ServerEpoch) {
        loop {
            let mut req = [0_u8; REQUEST_V2_LEN];
            match read_fixed(&mut stream, &mut req, Instant::now(), None, true) {
                Ok(true) => {}
                _ => return,
            }
            let Ok((kind, PROTOCOL_VERSION_V2)) = decode_request(&req) else {
                return;
            };
            let _ = kind;
            let (head, c) = slot.try_snapshot().unwrap();
            let state = match head {
                SlotSnapshot::Sample(u) => PoseReplyState::Updated(u),
                _ => PoseReplyState::NoSample,
            };
            let bytes = encode_v2_response(PoseV2Reply {
                head: PoseReply {
                    server_epoch: epoch,
                    state,
                },
                left: c[0],
                right: c[1],
            });
            if write_fixed(&mut stream, &bytes, Instant::now(), None).is_err() {
                return;
            }
        }
    }

    #[test]
    fn new_client_old_server_fails_v3_then_falls_back_to_v2() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(9);
        slot.try_publish_head(sample_head_update(6)).unwrap();
        for attempt in 0..2 {
            let (client_sock, server_sock) = UnixStream::pair().unwrap();
            let srv_slot = slot.clone();
            let srv = std::thread::spawn(move || old_server(server_sock, &srv_slot, epoch));
            let mut client = PoseV2Client {
                stream: client_sock,
            };
            if attempt == 0 {
                let err = client
                    .request_latest_v3_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
                    .unwrap_err();
                assert!(
                    matches!(
                        err.kind(),
                        io::ErrorKind::UnexpectedEof
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::BrokenPipe
                    ),
                    "{err:?}"
                );
            } else {
                let reply = client
                    .request_latest_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
                    .unwrap();
                assert!(matches!(reply.head.state, PoseReplyState::Updated(_)));
            }
            drop(client);
            srv.join().unwrap();
        }
    }

    #[test]
    fn malformed_bodies_are_refused_by_the_slot() {
        let slot = LatestPoseInputSlot::default();
        let mut body = crate::body::sample_body(3);
        body.trackers[0].confidence = 2.0;
        assert_eq!(slot.try_publish_body(body), Err(SlotError::InvalidSample));
        // No head sample yet: the body reads as empty even when published.
        slot.try_publish_body(crate::body::sample_body(3)).unwrap();
        assert_eq!(slot.try_snapshot_body().unwrap(), BodySnapshot::EMPTY);
        slot.try_publish_head(sample_head_update(1)).unwrap();
        assert_eq!(slot.try_snapshot_body().unwrap().count, 3);
    }

    #[test]
    fn unknown_request_versions_are_rejected() {
        for version in [1, 6, 0xffff] {
            let mut req = encode_request(
                PoseV2RequestKind::GetLatest(PoseCursor::EMPTY),
                PROTOCOL_VERSION_V2,
            );
            put_u16(&mut req, 4, version);
            assert!(decode_request(&req).is_err(), "version {version}");
        }
    }

    #[test]
    fn haptic_ring_is_bounded_and_drops_oldest_on_overflow() {
        let slot = LatestPoseInputSlot::default();
        for i in 0..(MAX_HAPTIC_COMMANDS + 3) {
            slot.try_push_haptic(HapticPulseCmd {
                controller: 1,
                start_offset_s: 0.0,
                duration_s: (i as f32) + 1.0,
                frequency_hz: 120.0,
                amplitude: 0.5,
            })
            .unwrap();
        }
        let first = slot.try_pop_haptic().unwrap().unwrap();
        assert_eq!(first.duration_s, 4.0);
    }

    #[test]
    fn invalidate_drops_stale_body_even_when_body_mutex_is_contended() {
        let slot = LatestPoseInputSlot::default();
        slot.try_publish_head(sample_head_update(1)).unwrap();
        slot.try_publish_body(crate::body::sample_body(3)).unwrap();
        assert_eq!(slot.try_snapshot_body().unwrap().count, 3);

        // Hold the body lock while invalidating: invalidate() must not block and
        // the old body must not resurface once a new head sample is published.
        let held = slot.body.lock().unwrap();
        slot.invalidate(InvalidationReason::SessionEnded);
        drop(held);

        slot.try_publish_head(sample_head_update(2)).unwrap();
        assert_eq!(slot.try_snapshot_body().unwrap(), BodySnapshot::EMPTY);
    }

    #[test]
    fn v3_request_returns_busy_when_body_mutex_is_contended() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(11);
        slot.try_publish_head(sample_head_update(1)).unwrap();
        slot.try_publish_body(crate::body::sample_body(4)).unwrap();
        let (mut client, srv) = spawn_server(slot.clone(), epoch);

        let held = slot.body.lock().unwrap();
        let reply = client
            .request_latest_v3_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        drop(held);

        assert_eq!(reply.v2.head.state, PoseReplyState::Busy);
        assert_eq!(reply.body, BodySnapshot::EMPTY);

        let reply_after = client
            .request_latest_v3_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(
            reply_after.v2.head.state,
            PoseReplyState::Updated(_)
        ));
        assert_eq!(reply_after.body.count, 4);

        drop(client);
        let report = srv.join().unwrap().unwrap();
        assert_eq!(report.busy, 1);
    }

    #[test]
    fn v4_round_trips_hands_and_clears_on_invalidate() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(19);
        slot.try_publish_head(sample_head_update(1)).unwrap();
        let mut left = HandTrackingHand {
            flags: snail_core::HAND_FLAG_TRACKED | snail_core::HAND_FLAG_PINCH_VALID,
            pinch_strength: [240, 20, 0, 0],
            wrist_position: [-0.2, 1.1, -0.3],
            valid_joint_mask: snail_core::HAND_ALL_JOINTS_MASK,
            ..Default::default()
        };
        left.joints[5] =
            CompactHandJoint::encode([0.04, 0.01, -0.09], [0.0, 0.0, 0.0, 1.0]).unwrap();
        slot.try_publish_hands(HandPoseSnapshot {
            hands: [Some(left), None],
        })
        .unwrap();

        let (mut client, srv) = spawn_server(slot.clone(), epoch);
        let reply = client
            .request_latest_v4_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert_eq!(reply.hands.hands[0], Some(left));
        assert_eq!(reply.hands.hands[1], None);

        slot.invalidate(InvalidationReason::SessionEnded);
        slot.try_publish_head(sample_head_update(2)).unwrap();
        let cleared = client
            .request_latest_v4_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert_eq!(cleared.hands, HandPoseSnapshot::EMPTY);

        drop(client);
        srv.join().unwrap().unwrap();
    }

    #[test]
    fn v4_round_trips_user_absent_invalidation_reason() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(23);
        let (mut client, srv) = spawn_server(slot.clone(), epoch);

        slot.invalidate(InvalidationReason::UserAbsent);
        let reply = client
            .request_latest_v4_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert_eq!(
            reply.v3.v2.head.state,
            PoseReplyState::Invalidated(InvalidationReason::UserAbsent)
        );

        drop(client);
        srv.join().unwrap().unwrap();
    }

    #[test]
    fn idle_v2_connection_survives_read_timeout_and_stops_cleanly() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(29);
        slot.try_publish_head(sample_head_update(1)).unwrap();
        let (client_sock, server_sock) = UnixStream::pair().unwrap();
        server_sock
            .set_read_timeout(Some(Duration::from_millis(15)))
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let srv_slot = slot.clone();
        let srv_stop = stop.clone();
        let srv = std::thread::spawn(move || {
            serve_v2_connection_until(server_sock, epoch, &srv_slot, &srv_stop)
        });

        let mut client = PoseV2Client {
            stream: client_sock,
        };
        let r1 = client
            .request_latest_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(r1.head.state, PoseReplyState::Updated(_)));

        // Stay idle longer than the server's 15ms read_timeout: the connection must remain alive.
        std::thread::sleep(Duration::from_millis(45));
        let r2 = client
            .request_latest_timeout(PoseCursor::EMPTY.after(r1.head), Duration::from_secs(1))
            .unwrap();
        assert!(matches!(r2.head.state, PoseReplyState::Unchanged(_)));

        // Setting stop must terminate an idle connection cleanly without error.
        stop.store(true, Ordering::Release);
        let report = srv.join().unwrap().unwrap();
        assert_eq!(report.requests, 2);
        drop(client);
    }

    #[test]
    fn v5_round_trips_live_space_drag_scale_and_keeps_v4_compatible() {
        let slot = Arc::new(LatestPoseInputSlot::default());
        let epoch = ServerEpoch::from_u128(31);
        slot.try_publish_head(sample_head_update(1)).unwrap();

        let (mut client, srv) = spawn_server(slot.clone(), epoch);
        let r1 = client
            .request_latest_v5_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert_eq!(r1.space_drag_scale, 1.0);

        slot.set_space_drag_scale(4.5);
        let r2 = client
            .request_latest_v5_timeout(
                PoseCursor::EMPTY.after(r1.v4.v3.v2.head),
                Duration::from_secs(1),
            )
            .unwrap();
        assert_eq!(r2.space_drag_scale, 4.5);

        // Clamped to 1.0..=10.0 and older v4 requests still succeed on the same socket.
        slot.set_space_drag_scale(99.0);
        let r3 = client
            .request_latest_v5_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert_eq!(r3.space_drag_scale, 10.0);

        let r4 = client
            .request_latest_v4_timeout(PoseCursor::EMPTY, Duration::from_secs(1))
            .unwrap();
        assert!(matches!(r4.v3.v2.head.state, PoseReplyState::Updated(_)));

        drop(client);
        srv.join().unwrap().unwrap();
    }
}
