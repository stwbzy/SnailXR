//! Native SlimeVR driver bridge over Linux Unix domain socket (`SlimeVRDriver`).
//!
//! Feeds live Quest HMD and Touch Plus controller poses into `slimevr-server`
//! using SlimeVR's 4-byte little-endian length-prefixed `ProtobufMessages`
//! wire protocol (`PROTOCOL_VERSION = 2`) and publishes received FBT tracker
//! poses into Canal A v3 (`LatestPoseInputSlot::try_publish_body`).

use std::collections::{BTreeMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::{Pose, PoseSample};

use crate::body_source::{BodySource, BodySourceGate};
use snail_local_ipc::{
    body_flags, body_roles, BodySnapshot, BodyTrackerState, LatestPoseInputSlot,
    TouchPlusControllerState, MAX_BODY_TRACKERS,
};

const SLIME_PROTO_VERSION: i32 = 2;
const HMD_TRACKER_ID: i32 = 0;
const LEFT_CTRL_TRACKER_ID: i32 = 1;
const RIGHT_CTRL_TRACKER_ID: i32 = 2;

// Matches SlimeVR `TrackerRole` enum ids.
const SLIME_ROLE_LEFT_CONTROLLER: i32 = 13;
const SLIME_ROLE_RIGHT_CONTROLLER: i32 = 14;
const SLIME_ROLE_HMD: i32 = 19;

// Matches SlimeVR `TrackerStatus.Status` enum ids.
const SLIME_STATUS_DISCONNECTED: i32 = 0;
const SLIME_STATUS_OK: i32 = 1;
const SLIME_STATUS_ERROR: i32 = 3;

// Matches SlimeVR `Position.DataSource` enum ids.
const SLIME_DATA_SOURCE_NONE: i32 = 0;
const SLIME_DATA_SOURCE_IMU: i32 = 1;
const SLIME_DATA_SOURCE_FULL: i32 = 3;

const MAX_INCOMING_FRAME_LEN: usize = 4096;
const MAX_OUTGOING_FRAME_LEN: usize = 1024;
const MAX_READ_BUFFER_LEN: usize = 32 * 1024;
const RECONNECT_BACKOFF: Duration = Duration::from_millis(500);

/// Maps SlimeVR `TrackerRole` IDs to SnailXR's `snail_local_ipc::body_roles`.
pub fn map_slimevr_role(slime_role: i32) -> Option<u8> {
    match slime_role {
        1 => Some(body_roles::WAIST),
        2 => Some(body_roles::LEFT_FOOT),
        3 => Some(body_roles::RIGHT_FOOT),
        // Note: SlimeVR assigns 4=CHEST, 5=LEFT_KNEE, 6=RIGHT_KNEE while
        // SnailXR assigns 4=LEFT_KNEE, 5=RIGHT_KNEE, 6=CHEST.
        4 => Some(body_roles::CHEST),
        5 => Some(body_roles::LEFT_KNEE),
        6 => Some(body_roles::RIGHT_KNEE),
        7 => Some(body_roles::LEFT_ELBOW),
        8 => Some(body_roles::RIGHT_ELBOW),
        _ => None,
    }
}

/// Whether the native SlimeVR bridge is enabled (`SNAILXR_SLIMEVR=0` disables it).
pub fn slimevr_enabled() -> bool {
    std::env::var("SNAILXR_SLIMEVR").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// Candidate `SlimeVRDriver` Unix socket paths in priority order.
pub fn socket_candidates() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(explicit) = std::env::var_os("SNAILXR_SLIMEVR_SOCKET") {
        if !explicit.is_empty() {
            paths.push(PathBuf::from(explicit));
            return paths;
        }
    }
    if let Some(dir) = std::env::var_os("SLIMEVR_SOCKET_DIR") {
        if !dir.is_empty() {
            paths.push(PathBuf::from(dir).join("SlimeVRDriver"));
        }
    }
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        if !xdg.is_empty() {
            paths.push(PathBuf::from(xdg).join("SlimeVRDriver"));
        }
    }
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME") {
        if !data_home.is_empty() {
            paths.push(
                PathBuf::from(data_home)
                    .join("dev.slimevr.SlimeVR")
                    .join("SlimeVRDriver"),
            );
        }
    } else if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() {
            paths.push(PathBuf::from(home).join(".local/share/dev.slimevr.SlimeVR/SlimeVRDriver"));
        }
    }
    paths.push(PathBuf::from("/tmp/SlimeVRDriver"));
    paths
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SlimeVrInputState {
    pub(crate) revision: u64,
    pub(crate) pose_seq: u32,
    pub(crate) pose_time_pc_ns: u64,
    pub(crate) active: bool,
    pub(crate) head: PoseSample,
    pub(crate) controllers: [TouchPlusControllerState; 2],
}

impl Default for SlimeVrInputState {
    fn default() -> Self {
        Self {
            revision: 0,
            pose_seq: 0,
            pose_time_pc_ns: 0,
            active: false,
            head: PoseSample {
                pose: Pose::IDENTITY,
                validity: snail_core::PoseValidity::INVALID,
                predicted: false,
            },
            controllers: [TouchPlusControllerState::DISCONNECTED; 2],
        }
    }
}

/// Nonblocking handle used by `PoseInputTrackingSink` to push Quest poses into the bridge.
#[derive(Clone)]
pub struct SlimeVrInputHandle {
    slot: Arc<LatestPoseInputSlot>,
    input: Arc<Mutex<SlimeVrInputState>>,
    tracker_count: Arc<AtomicU8>,
    gate: Option<Arc<BodySourceGate>>,
    source: BodySource,
}

/// Writes the body block for a bridge's [`BodySource`]: always without a gate,
/// else only while that source is active.
#[derive(Clone, Copy)]
pub(crate) struct BodyOut<'a> {
    pub(crate) slot: &'a LatestPoseInputSlot,
    pub(crate) gate: Option<&'a BodySourceGate>,
    pub(crate) source: BodySource,
    pub(crate) exit_when_unselected: bool,
}

impl BodyOut<'_> {
    fn publish(self, body: BodySnapshot) -> bool {
        publish_body(self.slot, self.gate, self.source, body)
    }

    fn gate_generation(self) -> Option<u32> {
        self.gate.map(BodySourceGate::generation)
    }
}

pub(crate) fn publish_body(
    slot: &LatestPoseInputSlot,
    gate: Option<&BodySourceGate>,
    source: BodySource,
    body: BodySnapshot,
) -> bool {
    match gate {
        Some(gate) => matches!(gate.publish(source, slot, body), Ok(true)),
        None => slot.try_publish_body(body).is_ok(),
    }
}

impl SlimeVrInputHandle {
    pub(crate) fn new(
        slot: Arc<LatestPoseInputSlot>,
        gate: Option<Arc<BodySourceGate>>,
        source: BodySource,
    ) -> (Self, Arc<Mutex<SlimeVrInputState>>, Arc<AtomicU8>) {
        let input = Arc::new(Mutex::new(SlimeVrInputState::default()));
        let tracker_count = Arc::new(AtomicU8::new(0));
        let handle = Self {
            slot,
            input: Arc::clone(&input),
            tracker_count: Arc::clone(&tracker_count),
            gate,
            source,
        };
        (handle, input, tracker_count)
    }

    /// Nonblocking pose publish from the real-time tracking sink (`try_lock` only).
    pub fn update(
        &self,
        pose_seq: u32,
        pose_time_pc_ns: u64,
        head: PoseSample,
        controllers: [TouchPlusControllerState; 2],
    ) {
        if let Ok(mut guard) = self.input.try_lock() {
            guard.revision = guard.revision.wrapping_add(1);
            guard.pose_seq = pose_seq;
            guard.pose_time_pc_ns = pose_time_pc_ns;
            guard.active = true;
            guard.head = head;
            guard.controllers = controllers;
        }
    }

    /// Nonblocking clear when tracking is lost or the headset session ends.
    pub fn clear(&self) {
        if let Ok(mut guard) = self.input.try_lock() {
            if guard.active {
                guard.revision = guard.revision.wrapping_add(1);
                guard.active = false;
                guard.controllers = [TouchPlusControllerState::DISCONNECTED; 2];
            }
        }
        publish_body(
            &self.slot,
            self.gate.as_deref(),
            self.source,
            BodySnapshot::EMPTY,
        );
        self.tracker_count.store(0, Ordering::Relaxed);
    }
}

/// Background service bridging SnailXR Canal A v3 and SlimeVR's `SlimeVRDriver` socket.
pub struct SlimeVrBridge {
    stop: Arc<AtomicBool>,
    /// The `SlimeVRDriver` socket is connected (poses flow both ways).
    connected: Arc<AtomicBool>,
    handle: SlimeVrInputHandle,
    thread: Option<JoinHandle<()>>,
}

impl SlimeVrBridge {
    /// Starts the bridge using SlimeVR's default Unix socket search order.
    pub fn start_default(slot: Arc<LatestPoseInputSlot>) -> Self {
        Self::start_with_candidates(slot, socket_candidates())
    }

    /// Like [`Self::start_default`], writing trackers only while SlimeVR is
    /// the active source of `gate` (tracking plan §1). The bridge keeps
    /// feeding SlimeVR the headset and controllers either way.
    pub fn start_gated(slot: Arc<LatestPoseInputSlot>, gate: Arc<BodySourceGate>) -> Self {
        Self::start_inner(slot, socket_candidates(), Some(gate))
    }

    /// [`Self::start_gated`] with explicit candidate socket paths.
    pub fn start_gated_with_candidates(
        slot: Arc<LatestPoseInputSlot>,
        gate: Arc<BodySourceGate>,
        candidates: Vec<PathBuf>,
    ) -> Self {
        Self::start_inner(slot, candidates, Some(gate))
    }

    /// Starts the bridge connecting to the first existing candidate socket path.
    pub fn start_with_candidates(slot: Arc<LatestPoseInputSlot>, candidates: Vec<PathBuf>) -> Self {
        Self::start_inner(slot, candidates, None)
    }

    fn start_inner(
        slot: Arc<LatestPoseInputSlot>,
        candidates: Vec<PathBuf>,
        gate: Option<Arc<BodySourceGate>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (handle, input, tracker_count) =
            SlimeVrInputHandle::new(Arc::clone(&slot), gate.clone(), BodySource::SlimeVr);
        let worker_stop = Arc::clone(&stop);
        let worker_count = Arc::clone(&tracker_count);
        let connected = Arc::new(AtomicBool::new(false));
        let worker_connected = Arc::clone(&connected);
        let thread = thread::Builder::new()
            .name("snailxr-slimevr-bridge".into())
            .spawn(move || {
                run_slimevr_worker(
                    slot,
                    input,
                    candidates,
                    worker_stop,
                    worker_count,
                    gate.as_deref(),
                    &worker_connected,
                )
            })
            .ok();
        Self {
            stop,
            connected,
            handle,
            thread,
        }
    }

    pub fn input_handle(&self) -> SlimeVrInputHandle {
        self.handle.clone()
    }

    /// Whether SlimeVR's driver socket is connected right now.
    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub fn tracker_count(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.handle.tracker_count)
    }

    pub fn shutdown(mut self) {
        self.stop_worker();
    }

    fn stop_worker(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        publish_body(
            &self.handle.slot,
            self.handle.gate.as_deref(),
            BodySource::SlimeVr,
            BodySnapshot::EMPTY,
        );
    }
}

impl Drop for SlimeVrBridge {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[derive(Clone, Debug)]
struct RemoteTracker {
    body_role: Option<u8>,
    status_ok: bool,
    has_pose: bool,
    pose: Pose,
}

fn run_slimevr_worker(
    slot: Arc<LatestPoseInputSlot>,
    input: Arc<Mutex<SlimeVrInputState>>,
    candidates: Vec<PathBuf>,
    stop: Arc<AtomicBool>,
    tracker_count: Arc<AtomicU8>,
    gate: Option<&BodySourceGate>,
    connected: &AtomicBool,
) {
    let mut next_connect = Instant::now();
    let mut connected_logged = false;
    let mut body_revision = 0_u32;

    while !stop.load(Ordering::Acquire) {
        if Instant::now() < next_connect {
            thread::sleep(Duration::from_millis(20));
            continue;
        }
        let Some(socket_path) = candidates.iter().find(|p| p.exists()) else {
            tracker_count.store(0, Ordering::Relaxed);
            next_connect = Instant::now() + RECONNECT_BACKOFF;
            continue;
        };
        let stream = match UnixStream::connect(socket_path) {
            Ok(s) => s,
            Err(err) => {
                if connected_logged {
                    eprintln!(
                        "snail-server: SlimeVR reconnect error ({}): {err}",
                        socket_path.display()
                    );
                }
                next_connect = Instant::now() + RECONNECT_BACKOFF;
                continue;
            }
        };
        if let Err(err) = snail_local_ipc::verify_same_user(&stream) {
            eprintln!(
                "snail-server: refusing SlimeVR socket {} owned by another user: {err}",
                socket_path.display()
            );
            next_connect = Instant::now() + RECONNECT_BACKOFF;
            continue;
        }
        if stream.set_nonblocking(true).is_err() {
            next_connect = Instant::now() + RECONNECT_BACKOFF;
            continue;
        }

        println!(
            "SLIMEVR connected to {} (OpenVR GenericTracker bridge active)",
            socket_path.display()
        );
        connected_logged = true;
        connected.store(true, Ordering::Release);

        run_connected_session(
            stream,
            socket_path,
            BodyOut {
                slot: &slot,
                gate,
                source: BodySource::SlimeVr,
                exit_when_unselected: false,
            },
            &input,
            &stop,
            &tracker_count,
            &mut body_revision,
        );

        connected.store(false, Ordering::Release);
        tracker_count.store(0, Ordering::Relaxed);
        publish_body(&slot, gate, BodySource::SlimeVr, BodySnapshot::EMPTY);
        if !stop.load(Ordering::Acquire) {
            println!(
                "SLIMEVR disconnected from {} (waiting for SlimeVR Server...)",
                socket_path.display()
            );
            next_connect = Instant::now() + RECONNECT_BACKOFF;
        }
    }
}

pub(crate) fn run_connected_session(
    mut stream: UnixStream,
    socket_path: &std::path::Path,
    out: BodyOut<'_>,
    input: &Mutex<SlimeVrInputState>,
    stop: &AtomicBool,
    tracker_count: &AtomicU8,
    body_revision: &mut u32,
) {
    let mut write_buf = VecDeque::with_capacity(1024);
    // A source switch to SlimeVR must republish the trackers we already have.
    let mut seen_gate_generation = out.gate_generation();
    let mut read_buf = Vec::with_capacity(4096);
    let mut remote_trackers: BTreeMap<i32, RemoteTracker> = BTreeMap::new();
    let mut last_role_mask = 0_u32;
    let mut last_sent_rev = u64::MAX;
    let mut last_pose_seq = 0_u32;
    let mut last_pose_time_pc_ns = 0_u64;
    let mut session_active = false;
    let mut hmd_sent_ok = false;
    let mut ctrl_sent_ok = [false; 2];
    let mut world_y_offset_m = 0.0_f32;

    queue_frame(&mut write_buf, &encode_version(SLIME_PROTO_VERSION));
    queue_frame(
        &mut write_buf,
        &encode_tracker_added(
            HMD_TRACKER_ID,
            "SNAILXR-HMD-001",
            "SnailXR HMD",
            SLIME_ROLE_HMD,
            "SnailXR",
        ),
    );
    queue_frame(
        &mut write_buf,
        &encode_tracker_added(
            LEFT_CTRL_TRACKER_ID,
            "SNAILXR-CTRL-L",
            "SnailXR Left Controller",
            SLIME_ROLE_LEFT_CONTROLLER,
            "SnailXR",
        ),
    );
    queue_frame(
        &mut write_buf,
        &encode_tracker_added(
            RIGHT_CTRL_TRACKER_ID,
            "SNAILXR-CTRL-R",
            "SnailXR Right Controller",
            SLIME_ROLE_RIGHT_CONTROLLER,
            "SnailXR",
        ),
    );
    queue_frame(
        &mut write_buf,
        &encode_tracker_status(HMD_TRACKER_ID, SLIME_STATUS_DISCONNECTED),
    );

    let mut tmp = [0_u8; 2048];
    while !stop.load(Ordering::Acquire) {
        if out.exit_when_unselected && out.gate.is_some_and(|g| g.active() != out.source) {
            return;
        }
        let mut progressed = false;
        let mut trackers_dirty = false;
        let gate_generation = out.gate_generation();
        if gate_generation != seen_gate_generation {
            seen_gate_generation = gate_generation;
            trackers_dirty = true;
        }

        if let Some(snapshot) = input.try_lock().ok().map(|g| *g) {
            let was_active = session_active;
            session_active = snapshot.active;
            if snapshot.revision != last_sent_rev {
                last_sent_rev = snapshot.revision;
                last_pose_seq = snapshot.pose_seq;
                last_pose_time_pc_ns = snapshot.pose_time_pc_ns;
                if snapshot.active {
                    if !was_active && !remote_trackers.is_empty() {
                        trackers_dirty = true;
                    }
                    if !hmd_sent_ok {
                        queue_frame(
                            &mut write_buf,
                            &encode_tracker_status(HMD_TRACKER_ID, SLIME_STATUS_OK),
                        );
                        hmd_sent_ok = true;
                    }
                    let head_src = if snapshot.head.validity.position.is_valid() {
                        SLIME_DATA_SOURCE_FULL
                    } else if snapshot.head.validity.orientation.is_valid() {
                        SLIME_DATA_SOURCE_IMU
                    } else {
                        SLIME_DATA_SOURCE_NONE
                    };
                    if head_src != SLIME_DATA_SOURCE_NONE {
                        queue_frame(
                            &mut write_buf,
                            &encode_position(HMD_TRACKER_ID, &snapshot.head.pose, head_src),
                        );
                    }
                    for (idx, (tracker_id, ctrl)) in [
                        (LEFT_CTRL_TRACKER_ID, snapshot.controllers[0]),
                        (RIGHT_CTRL_TRACKER_ID, snapshot.controllers[1]),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        if ctrl.connected != ctrl_sent_ok[idx] {
                            queue_frame(
                                &mut write_buf,
                                &encode_tracker_status(
                                    tracker_id,
                                    if ctrl.connected {
                                        SLIME_STATUS_OK
                                    } else {
                                        SLIME_STATUS_DISCONNECTED
                                    },
                                ),
                            );
                            ctrl_sent_ok[idx] = ctrl.connected;
                        }
                        if ctrl.connected {
                            let ctrl_src = if ctrl.sample.validity.position.is_valid() {
                                SLIME_DATA_SOURCE_FULL
                            } else if ctrl.sample.validity.orientation.is_valid() {
                                SLIME_DATA_SOURCE_IMU
                            } else {
                                SLIME_DATA_SOURCE_NONE
                            };
                            if ctrl_src != SLIME_DATA_SOURCE_NONE {
                                queue_frame(
                                    &mut write_buf,
                                    &encode_position(tracker_id, &ctrl.sample.pose, ctrl_src),
                                );
                            }
                        }
                    }
                } else {
                    if hmd_sent_ok {
                        queue_frame(
                            &mut write_buf,
                            &encode_tracker_status(HMD_TRACKER_ID, SLIME_STATUS_DISCONNECTED),
                        );
                        hmd_sent_ok = false;
                    }
                    for (idx, tracker_id) in [(0, LEFT_CTRL_TRACKER_ID), (1, RIGHT_CTRL_TRACKER_ID)]
                    {
                        if ctrl_sent_ok[idx] {
                            queue_frame(
                                &mut write_buf,
                                &encode_tracker_status(tracker_id, SLIME_STATUS_DISCONNECTED),
                            );
                            ctrl_sent_ok[idx] = false;
                        }
                    }
                    tracker_count.store(0, Ordering::Relaxed);
                    out.publish(BodySnapshot::EMPTY);
                }
            }
        }

        match flush_write_queue(&mut stream, &mut write_buf) {
            Ok(wrote_any) => progressed |= wrote_any,
            Err(_) => return,
        }

        loop {
            match stream.read(&mut tmp) {
                Ok(0) => return,
                Ok(n) => {
                    progressed = true;
                    if read_buf.len() + n > MAX_READ_BUFFER_LEN {
                        eprintln!(
                            "snail-server: SlimeVR read buffer overflow on {}",
                            socket_path.display()
                        );
                        return;
                    }
                    read_buf.extend_from_slice(&tmp[..n]);
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return,
            }
        }

        let mut read_pos = 0usize;
        while read_buf.len() - read_pos >= 4 {
            let frame_len = u32::from_le_bytes([
                read_buf[read_pos],
                read_buf[read_pos + 1],
                read_buf[read_pos + 2],
                read_buf[read_pos + 3],
            ]) as usize;
            if !(4..=MAX_INCOMING_FRAME_LEN).contains(&frame_len) {
                eprintln!(
                    "snail-server: invalid SlimeVR frame length {} from {}",
                    frame_len,
                    socket_path.display()
                );
                return;
            }
            if read_buf.len() - read_pos < frame_len {
                break;
            }
            if let Ok(msg) = decode_protobuf_message(&read_buf[read_pos + 4..read_pos + frame_len])
            {
                if out.source == BodySource::Standable {
                    if let SlimeIncomingMsg::Position(ref pos) = msg {
                        if pos.tracker_id == HMD_TRACKER_ID {
                            if pos.y.is_finite()
                                && pos.y.abs() <= 10.0
                                && (pos.y - world_y_offset_m).abs() > 1e-5
                            {
                                world_y_offset_m = pos.y;
                                trackers_dirty = true;
                            }
                            read_pos += frame_len;
                            continue;
                        }
                    }
                }
                trackers_dirty |= apply_incoming_message(msg, &mut remote_trackers);
            }
            read_pos += frame_len;
        }
        if read_pos > 0 {
            if read_pos >= read_buf.len() {
                read_buf.clear();
            } else {
                read_buf.drain(..read_pos);
            }
        }

        if trackers_dirty && session_active {
            let still_active = input.try_lock().map_or(session_active, |g| g.active);
            if still_active {
                let (mut snapshot, role_mask) = build_body_snapshot(
                    &remote_trackers,
                    body_revision,
                    &mut last_role_mask,
                    last_pose_seq,
                    last_pose_time_pc_ns,
                );
                snapshot.world_y_offset_m = world_y_offset_m;
                if role_mask != 0 || snapshot.count == 0 {
                    tracker_count.store(snapshot.count, Ordering::Relaxed);
                    if !out.publish(snapshot) && out.gate.is_some_and(|g| g.active() == out.source)
                    {
                        // Gate lock was contended (`WouldBlock`): retry on the next iteration.
                        seen_gate_generation = None;
                    }
                }
            }
        }

        if !progressed {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

fn queue_frame(queue: &mut VecDeque<u8>, frame: &[u8]) {
    const MAX_QUEUED_BYTES: usize = 16 * 1024;
    if frame.len() > MAX_OUTGOING_FRAME_LEN || queue.len() + frame.len() > MAX_QUEUED_BYTES {
        return;
    }
    queue.extend(frame);
}

fn flush_write_queue(stream: &mut UnixStream, queue: &mut VecDeque<u8>) -> io::Result<bool> {
    let mut wrote_any = false;
    while !queue.is_empty() {
        let slice = queue.as_slices().0;
        match stream.write(slice) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "slimevr socket write returned zero",
                ));
            }
            Ok(n) => {
                wrote_any = true;
                queue.drain(..n);
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(wrote_any)
}

const MAX_REMOTE_TRACKERS: usize = 64;

fn apply_incoming_message(
    msg: SlimeIncomingMsg,
    trackers: &mut BTreeMap<i32, RemoteTracker>,
) -> bool {
    match msg {
        SlimeIncomingMsg::TrackerAdded(added) => {
            if !trackers.contains_key(&added.tracker_id) && trackers.len() >= MAX_REMOTE_TRACKERS {
                return false;
            }
            let body_role = map_slimevr_role(added.tracker_role);
            let entry = trackers
                .entry(added.tracker_id)
                .or_insert_with(|| RemoteTracker {
                    body_role,
                    status_ok: true,
                    has_pose: false,
                    pose: Pose::IDENTITY,
                });
            entry.body_role = body_role;
            entry.status_ok = true;
            true
        }
        SlimeIncomingMsg::TrackerStatus(status) => {
            if let Some(entry) = trackers.get_mut(&status.tracker_id) {
                entry.status_ok = !matches!(
                    status.status,
                    SLIME_STATUS_DISCONNECTED | SLIME_STATUS_ERROR
                );
                return true;
            }
            false
        }
        SlimeIncomingMsg::Position(pos) => {
            if let Some(entry) = trackers.get_mut(&pos.tracker_id) {
                entry.pose = sanitize_slime_pose(&pos);
                entry.has_pose = true;
                entry.status_ok = true;
                return entry.body_role.is_some();
            }
            false
        }
        SlimeIncomingMsg::Version(_) | SlimeIncomingMsg::Ignored => false,
    }
}

fn sanitize_slime_pose(pos: &SlimePosition) -> Pose {
    let clean_f = |v: f32| if v.is_finite() { v } else { 0.0 };
    let mut ori = [
        clean_f(pos.qx),
        clean_f(pos.qy),
        clean_f(pos.qz),
        clean_f(pos.qw),
    ];
    let norm_sq = ori[0] * ori[0] + ori[1] * ori[1] + ori[2] * ori[2] + ori[3] * ori[3];
    if norm_sq > 1e-6 && norm_sq.is_finite() {
        let inv = norm_sq.sqrt().recip();
        for c in &mut ori {
            *c *= inv;
        }
    } else {
        ori = [0.0, 0.0, 0.0, 1.0];
    }
    Pose {
        position: [clean_f(pos.x), clean_f(pos.y), clean_f(pos.z)],
        orientation: ori,
        linear_velocity: [clean_f(pos.vx), clean_f(pos.vy), clean_f(pos.vz)],
        angular_velocity: [0.0; 3],
    }
}

fn build_body_snapshot(
    trackers: &BTreeMap<i32, RemoteTracker>,
    body_revision: &mut u32,
    last_role_mask: &mut u32,
    source_sequence: u32,
    pose_time_pc_ns: u64,
) -> (BodySnapshot, u32) {
    let mut by_role: [Option<Pose>; MAX_BODY_TRACKERS] = [None; MAX_BODY_TRACKERS];
    for tracker in trackers.values() {
        let Some(role) = tracker.body_role else {
            continue;
        };
        if !tracker.status_ok || !tracker.has_pose {
            continue;
        }
        if let Some(slot) = usize::from(role)
            .checked_sub(1)
            .and_then(|i| by_role.get_mut(i))
        {
            *slot = Some(tracker.pose);
        }
    }

    let mut mask = 0_u32;
    let mut snapshot = BodySnapshot::EMPTY;
    let mut count = 0_usize;
    for (idx, maybe_pose) in by_role.into_iter().enumerate() {
        let Some(pose) = maybe_pose else { continue };
        let role = (idx + 1) as u8;
        mask |= 1_u32 << idx;
        snapshot.trackers[count] = BodyTrackerState {
            role,
            flags: body_flags::VALID,
            pose,
            confidence: 1.0,
        };
        count += 1;
    }

    if mask != *last_role_mask {
        *body_revision = body_revision.wrapping_add(1).max(1);
        *last_role_mask = mask;
    }

    snapshot.revision = *body_revision;
    snapshot.source_sequence = source_sequence;
    snapshot.pose_time_pc_ns = pose_time_pc_ns;
    snapshot.calibrated = count > 0;
    snapshot.posture = if count > 0 { 1 } else { 0 };
    snapshot.count = count as u8;
    (snapshot, mask)
}

// --- Minimal zero-dependency Protobuf3 wire codec for SlimeVR `ProtobufMessages.proto` ---

struct ProtoWriter {
    buf: Vec<u8>,
}

impl ProtoWriter {
    fn new() -> Self {
        Self {
            buf: Vec::with_capacity(96),
        }
    }

    fn write_varint_u64(&mut self, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                self.buf.push(byte);
                break;
            } else {
                self.buf.push(byte | 0x80);
            }
        }
    }

    fn write_tag(&mut self, field: u32, wire_type: u8) {
        self.write_varint_u64(u64::from((field << 3) | u32::from(wire_type)));
    }

    fn write_i32_field(&mut self, field: u32, val: i32) {
        self.write_tag(field, 0);
        self.write_varint_u64(val as i64 as u64);
    }

    fn write_f32_field(&mut self, field: u32, val: f32) {
        self.write_tag(field, 5);
        self.buf.extend_from_slice(&val.to_le_bytes());
    }

    fn write_str_field(&mut self, field: u32, s: &str) {
        self.write_tag(field, 2);
        self.write_varint_u64(s.len() as u64);
        self.buf.extend_from_slice(s.as_bytes());
    }

    fn write_submessage(&mut self, field: u32, payload: &[u8]) {
        self.write_tag(field, 2);
        self.write_varint_u64(payload.len() as u64);
        self.buf.extend_from_slice(payload);
    }

    fn into_framed_packet(self) -> Vec<u8> {
        let total_len = (4 + self.buf.len()) as u32;
        let mut out = Vec::with_capacity(total_len as usize);
        out.extend_from_slice(&total_len.to_le_bytes());
        out.extend_from_slice(&self.buf);
        out
    }
}

fn wrap_envelope(oneof_field: u32, inner: Vec<u8>) -> Vec<u8> {
    let mut env = ProtoWriter::new();
    env.write_submessage(oneof_field, &inner);
    env.into_framed_packet()
}

fn encode_version(protocol_version: i32) -> Vec<u8> {
    let mut msg = ProtoWriter::new();
    msg.write_i32_field(1, protocol_version);
    wrap_envelope(6, msg.buf)
}

fn encode_tracker_added(
    tracker_id: i32,
    serial: &str,
    name: &str,
    role: i32,
    manufacturer: &str,
) -> Vec<u8> {
    let mut msg = ProtoWriter::new();
    msg.write_i32_field(1, tracker_id);
    msg.write_str_field(2, serial);
    msg.write_str_field(3, name);
    msg.write_i32_field(4, role);
    msg.write_str_field(5, manufacturer);
    wrap_envelope(3, msg.buf)
}

fn encode_tracker_status(tracker_id: i32, status: i32) -> Vec<u8> {
    let mut msg = ProtoWriter::new();
    msg.write_i32_field(1, tracker_id);
    msg.write_i32_field(2, status);
    wrap_envelope(4, msg.buf)
}

fn encode_position(tracker_id: i32, pose: &Pose, data_source: i32) -> Vec<u8> {
    let mut msg = ProtoWriter::new();
    msg.write_i32_field(1, tracker_id);
    if data_source == SLIME_DATA_SOURCE_FULL && pose.position.iter().all(|v| v.is_finite()) {
        msg.write_f32_field(2, pose.position[0]);
        msg.write_f32_field(3, pose.position[1]);
        msg.write_f32_field(4, pose.position[2]);
    }
    let ori = if pose.orientation.iter().all(|v| v.is_finite()) {
        pose.orientation
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    msg.write_f32_field(5, ori[0]);
    msg.write_f32_field(6, ori[1]);
    msg.write_f32_field(7, ori[2]);
    msg.write_f32_field(8, ori[3]);
    msg.write_i32_field(9, data_source);
    if data_source == SLIME_DATA_SOURCE_FULL && pose.linear_velocity.iter().all(|v| v.is_finite()) {
        msg.write_f32_field(10, pose.linear_velocity[0]);
        msg.write_f32_field(11, pose.linear_velocity[1]);
        msg.write_f32_field(12, pose.linear_velocity[2]);
    }
    wrap_envelope(1, msg.buf)
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SlimePosition {
    tracker_id: i32,
    x: f32,
    y: f32,
    z: f32,
    qx: f32,
    qy: f32,
    qz: f32,
    qw: f32,
    vx: f32,
    vy: f32,
    vz: f32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SlimeTrackerAdded {
    tracker_id: i32,
    tracker_role: i32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SlimeTrackerStatus {
    tracker_id: i32,
    status: i32,
}

#[derive(Clone, Debug, PartialEq)]
enum SlimeIncomingMsg {
    Position(SlimePosition),
    TrackerAdded(SlimeTrackerAdded),
    TrackerStatus(SlimeTrackerStatus),
    Version(i32),
    Ignored,
}

struct ProtoReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ProtoReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn read_varint(&mut self) -> Result<u64, ()> {
        let mut out = 0_u64;
        for shift in (0..64).step_by(7) {
            let b = *self.bytes.get(self.pos).ok_or(())?;
            self.pos += 1;
            out |= u64::from(b & 0x7f) << shift;
            if (b & 0x80) == 0 {
                return Ok(out);
            }
        }
        Err(())
    }

    fn read_tag(&mut self) -> Result<(u32, u8), ()> {
        let v = self.read_varint()?;
        let wire_type = (v & 0x07) as u8;
        let field = u32::try_from(v >> 3).map_err(|_| ())?;
        if field == 0 {
            return Err(());
        }
        Ok((field, wire_type))
    }

    fn read_f32(&mut self) -> Result<f32, ()> {
        let end = self.pos.checked_add(4).ok_or(())?;
        let slice = self.bytes.get(self.pos..end).ok_or(())?;
        self.pos = end;
        Ok(f32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn read_bytes(&mut self) -> Result<&'a [u8], ()> {
        let len = usize::try_from(self.read_varint()?).map_err(|_| ())?;
        let end = self.pos.checked_add(len).ok_or(())?;
        let slice = self.bytes.get(self.pos..end).ok_or(())?;
        self.pos = end;
        Ok(slice)
    }

    fn skip_field(&mut self, wire_type: u8) -> Result<(), ()> {
        match wire_type {
            0 => {
                self.read_varint()?;
                Ok(())
            }
            1 => {
                let end = self.pos.checked_add(8).ok_or(())?;
                if end > self.bytes.len() {
                    return Err(());
                }
                self.pos = end;
                Ok(())
            }
            2 => {
                self.read_bytes()?;
                Ok(())
            }
            5 => {
                let end = self.pos.checked_add(4).ok_or(())?;
                if end > self.bytes.len() {
                    return Err(());
                }
                self.pos = end;
                Ok(())
            }
            _ => Err(()),
        }
    }
}

fn decode_protobuf_message(bytes: &[u8]) -> Result<SlimeIncomingMsg, ()> {
    let mut reader = ProtoReader::new(bytes);
    let mut out = SlimeIncomingMsg::Ignored;
    while !reader.is_eof() {
        let (field, wire_type) = reader.read_tag()?;
        if wire_type != 2 {
            reader.skip_field(wire_type)?;
            continue;
        }
        let inner = reader.read_bytes()?;
        out = match field {
            1 => SlimeIncomingMsg::Position(decode_position(inner)?),
            3 => SlimeIncomingMsg::TrackerAdded(decode_tracker_added(inner)?),
            4 => SlimeIncomingMsg::TrackerStatus(decode_tracker_status(inner)?),
            6 => SlimeIncomingMsg::Version(decode_version(inner)?),
            _ => SlimeIncomingMsg::Ignored,
        };
    }
    Ok(out)
}

fn decode_version(bytes: &[u8]) -> Result<i32, ()> {
    let mut reader = ProtoReader::new(bytes);
    let mut ver = 0;
    while !reader.is_eof() {
        let (field, wire_type) = reader.read_tag()?;
        match (field, wire_type) {
            (1, 0) => ver = reader.read_varint()? as i32,
            _ => reader.skip_field(wire_type)?,
        }
    }
    Ok(ver)
}

fn decode_tracker_added(bytes: &[u8]) -> Result<SlimeTrackerAdded, ()> {
    let mut reader = ProtoReader::new(bytes);
    let mut out = SlimeTrackerAdded::default();
    while !reader.is_eof() {
        let (field, wire_type) = reader.read_tag()?;
        match (field, wire_type) {
            (1, 0) => out.tracker_id = reader.read_varint()? as i32,
            (4, 0) => out.tracker_role = reader.read_varint()? as i32,
            _ => reader.skip_field(wire_type)?,
        }
    }
    Ok(out)
}

fn decode_tracker_status(bytes: &[u8]) -> Result<SlimeTrackerStatus, ()> {
    let mut reader = ProtoReader::new(bytes);
    let mut out = SlimeTrackerStatus::default();
    while !reader.is_eof() {
        let (field, wire_type) = reader.read_tag()?;
        match (field, wire_type) {
            (1, 0) => out.tracker_id = reader.read_varint()? as i32,
            (2, 0) => out.status = reader.read_varint()? as i32,
            _ => reader.skip_field(wire_type)?,
        }
    }
    Ok(out)
}

fn decode_position(bytes: &[u8]) -> Result<SlimePosition, ()> {
    let mut reader = ProtoReader::new(bytes);
    let mut out = SlimePosition::default();
    while !reader.is_eof() {
        let (field, wire_type) = reader.read_tag()?;
        match (field, wire_type) {
            (1, 0) => out.tracker_id = reader.read_varint()? as i32,
            (2, 5) => out.x = reader.read_f32()?,
            (3, 5) => out.y = reader.read_f32()?,
            (4, 5) => out.z = reader.read_f32()?,
            (5, 5) => out.qx = reader.read_f32()?,
            (6, 5) => out.qy = reader.read_f32()?,
            (7, 5) => out.qz = reader.read_f32()?,
            (8, 5) => out.qw = reader.read_f32()?,
            (10, 5) => out.vx = reader.read_f32()?,
            (11, 5) => out.vy = reader.read_f32()?,
            (12, 5) => out.vz = reader.read_f32()?,
            _ => reader.skip_field(wire_type)?,
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::{
        ClockDomain, DurationNs, PoseComponentState, PoseValidity, ReferenceSpaceGeneration,
        SessionId, TimestampNs,
    };
    use snail_local_ipc::{PoseSource, PoseUpdate};
    use std::os::unix::net::UnixListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn read_framed(stream: &mut UnixStream) -> Vec<u8> {
        let mut len_buf = [0_u8; 4];
        stream.read_exact(&mut len_buf).unwrap();
        let total = u32::from_le_bytes(len_buf) as usize;
        assert!(total >= 4);
        let mut payload = vec![0_u8; total - 4];
        stream.read_exact(&mut payload).unwrap();
        payload
    }

    #[test]
    fn maps_slimevr_roles_accurately_including_chest_and_knees() {
        assert_eq!(map_slimevr_role(1), Some(body_roles::WAIST));
        assert_eq!(map_slimevr_role(2), Some(body_roles::LEFT_FOOT));
        assert_eq!(map_slimevr_role(3), Some(body_roles::RIGHT_FOOT));
        assert_eq!(map_slimevr_role(4), Some(body_roles::CHEST));
        assert_eq!(map_slimevr_role(5), Some(body_roles::LEFT_KNEE));
        assert_eq!(map_slimevr_role(6), Some(body_roles::RIGHT_KNEE));
        assert_eq!(map_slimevr_role(7), Some(body_roles::LEFT_ELBOW));
        assert_eq!(map_slimevr_role(8), Some(body_roles::RIGHT_ELBOW));
        assert_eq!(map_slimevr_role(0), None);
        assert_eq!(map_slimevr_role(19), None);
    }

    #[test]
    fn protobuf_roundtrips_and_skips_unknown_fields() {
        let ver_frame = encode_version(SLIME_PROTO_VERSION);
        let len = u32::from_le_bytes(ver_frame[..4].try_into().unwrap()) as usize;
        assert_eq!(len, ver_frame.len());
        assert_eq!(
            decode_protobuf_message(&ver_frame[4..]).unwrap(),
            SlimeIncomingMsg::Version(2)
        );

        let pose = Pose {
            position: [0.1, 1.2, -0.3],
            orientation: [0.0, 0.70710677, 0.0, 0.70710677],
            linear_velocity: [0.5, 0.0, -0.25],
            angular_velocity: [0.0; 3],
        };
        let mut pos_frame = encode_position(9, &pose, SLIME_DATA_SOURCE_FULL);
        let decoded = decode_protobuf_message(&pos_frame[4..]).unwrap();
        assert_eq!(
            decoded,
            SlimeIncomingMsg::Position(SlimePosition {
                tracker_id: 9,
                x: 0.1,
                y: 1.2,
                z: -0.3,
                qx: 0.0,
                qy: 0.70710677,
                qz: 0.0,
                qw: 0.70710677,
                vx: 0.5,
                vy: 0.0,
                vz: -0.25,
            })
        );

        // Append an unknown field inside the outer message to verify skipping.
        pos_frame.extend_from_slice(&[0xf8, 0x05, 0x01]);
        assert!(matches!(
            decode_protobuf_message(&pos_frame[4..]).unwrap(),
            SlimeIncomingMsg::Position(_)
        ));
    }

    #[test]
    fn bridge_exchanges_hmd_pose_and_publishes_slimevr_trackers_into_slot() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sock_path = std::env::temp_dir().join(format!(
            "snailxr_slimevr_test_{}_{}.sock",
            std::process::id(),
            suffix
        ));
        let _ = std::fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let slot = Arc::new(LatestPoseInputSlot::default());
        let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
        slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: SessionId::new(1),
            sequence: 1,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: TimestampNs::new(ClockDomain::Headset, 1_000_000),
            pose_time_headset: TimestampNs::new(ClockDomain::Headset, 1_000_000),
            target_display_time_headset: TimestampNs::new(ClockDomain::Headset, 12_000_000),
            received_at_pc: ts,
            observed_at_pc: ts,
            pose_time_pc: ts,
            target_display_time_pc: TimestampNs::new(ClockDomain::Pc, 12_000_000),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose::IDENTITY,
                validity: PoseValidity {
                    position: PoseComponentState::Tracked,
                    orientation: PoseComponentState::Tracked,
                    linear_velocity_valid: true,
                    angular_velocity_valid: false,
                },
                predicted: false,
            },
        })
        .unwrap();

        let server_thread = thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            conn.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            assert_eq!(
                decode_protobuf_message(&read_framed(&mut conn)).unwrap(),
                SlimeIncomingMsg::Version(2)
            );
            // Expect HMD + 2 controller TrackerAdded + initial disconnected status.
            for _ in 0..4 {
                let _ = decode_protobuf_message(&read_framed(&mut conn)).unwrap();
            }

            // Wait until the bridge forwards a live HMD Position update.
            loop {
                let msg = decode_protobuf_message(&read_framed(&mut conn)).unwrap();
                if let SlimeIncomingMsg::Position(pos) = msg {
                    if pos.tracker_id == HMD_TRACKER_ID {
                        assert!((pos.y - 1.65).abs() < 1e-5);
                        break;
                    }
                }
            }

            // Publish SlimeVR waist (role=1) and chest (SlimeVR role=4 -> CHEST=6).
            conn.write_all(&encode_tracker_added(
                100,
                "SlimeVR-Waist",
                "Waist",
                1,
                "SlimeVR",
            ))
            .unwrap();
            conn.write_all(&encode_tracker_added(
                101,
                "SlimeVR-Chest",
                "Chest",
                4,
                "SlimeVR",
            ))
            .unwrap();
            conn.write_all(&encode_position(
                100,
                &Pose {
                    position: [0.05, 0.95, -0.02],
                    ..Pose::IDENTITY
                },
                SLIME_DATA_SOURCE_FULL,
            ))
            .unwrap();
            conn.write_all(&encode_position(
                101,
                &Pose {
                    position: [0.0, 1.32, 0.0],
                    ..Pose::IDENTITY
                },
                SLIME_DATA_SOURCE_FULL,
            ))
            .unwrap();

            // Keep socket open briefly until bridge exits.
            let mut drain = [0_u8; 256];
            let _ = conn.read(&mut drain);
        });

        let bridge =
            SlimeVrBridge::start_with_candidates(Arc::clone(&slot), vec![sock_path.clone()]);
        let handle = bridge.input_handle();
        handle.update(
            7,
            42_000,
            PoseSample {
                pose: Pose {
                    position: [0.0, 1.65, 0.0],
                    ..Pose::IDENTITY
                },
                validity: PoseValidity {
                    position: PoseComponentState::Tracked,
                    orientation: PoseComponentState::Tracked,
                    linear_velocity_valid: true,
                    angular_velocity_valid: false,
                },
                predicted: false,
            },
            [TouchPlusControllerState::DISCONNECTED; 2],
        );

        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let body = slot.try_snapshot_body().unwrap();
            if body.count == 2 {
                assert_eq!(body.source_sequence, 7);
                let waist = body.tracker(body_roles::WAIST).unwrap();
                assert!((waist.pose.position[1] - 0.95).abs() < 1e-5);
                let chest = body.tracker(body_roles::CHEST).unwrap();
                assert!((chest.pose.position[1] - 1.32).abs() < 1e-5);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for SlimeVR trackers"
            );
            thread::sleep(Duration::from_millis(5));
        }

        bridge.shutdown();
        assert_eq!(slot.try_snapshot_body().unwrap(), BodySnapshot::EMPTY);
        let _ = server_thread.join();
        let _ = std::fs::remove_file(&sock_path);
    }

    #[test]
    fn proto_reader_rejects_overflowing_length_varint() {
        // Field 1, wire type 2 (length-delimited), followed by varint u64::MAX.
        let mut payload = vec![0x0a];
        payload.extend_from_slice(&[0xff; 9]);
        payload.push(0x01);
        assert_eq!(decode_protobuf_message(&payload), Err(()));
    }

    #[test]
    fn inactive_headset_does_not_publish_body_or_increment_tracker_count() {
        let (worker_stream, mut peer_stream) = UnixStream::pair().unwrap();
        worker_stream.set_nonblocking(true).unwrap();

        let slot = Arc::new(LatestPoseInputSlot::default());
        let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
        slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: SessionId::new(1),
            sequence: 1,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: TimestampNs::new(ClockDomain::Headset, 1_000_000),
            pose_time_headset: TimestampNs::new(ClockDomain::Headset, 1_000_000),
            target_display_time_headset: TimestampNs::new(ClockDomain::Headset, 12_000_000),
            received_at_pc: ts,
            observed_at_pc: ts,
            pose_time_pc: ts,
            target_display_time_pc: TimestampNs::new(ClockDomain::Pc, 12_000_000),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose::IDENTITY,
                validity: PoseValidity {
                    position: PoseComponentState::Tracked,
                    orientation: PoseComponentState::Tracked,
                    linear_velocity_valid: true,
                    angular_velocity_valid: false,
                },
                predicted: false,
            },
        })
        .unwrap();

        let input = Arc::new(Mutex::new(SlimeVrInputState::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let tracker_count = Arc::new(AtomicU8::new(0));
        let handle = SlimeVrInputHandle {
            slot: Arc::clone(&slot),
            input: Arc::clone(&input),
            tracker_count: Arc::clone(&tracker_count),
            gate: None,
            source: BodySource::SlimeVr,
        };

        let w_slot = Arc::clone(&slot);
        let w_input = Arc::clone(&input);
        let w_stop = Arc::clone(&stop);
        let w_count = Arc::clone(&tracker_count);
        let worker = thread::spawn(move || {
            let mut body_revision = 0_u32;
            run_connected_session(
                worker_stream,
                std::path::Path::new("test-pair"),
                BodyOut {
                    slot: &w_slot,
                    gate: None,
                    source: BodySource::SlimeVr,
                    exit_when_unselected: false,
                },
                &w_input,
                &w_stop,
                &w_count,
                &mut body_revision,
            );
        });

        // While active == false, incoming TrackerAdded + Position must not publish
        // or increment tracker_count.
        peer_stream
            .write_all(&encode_tracker_added(
                100,
                "SlimeVR-Waist",
                "Waist",
                1,
                "SlimeVR",
            ))
            .unwrap();
        peer_stream
            .write_all(&encode_position(
                100,
                &Pose {
                    position: [0.0, 0.95, 0.0],
                    ..Pose::IDENTITY
                },
                SLIME_DATA_SOURCE_FULL,
            ))
            .unwrap();
        thread::sleep(Duration::from_millis(40));
        assert_eq!(tracker_count.load(Ordering::Relaxed), 0);
        assert_eq!(slot.try_snapshot_body().unwrap(), BodySnapshot::EMPTY);

        // Activating tracking publishes the waist tracker.
        handle.update(
            2,
            2_000_000,
            PoseSample {
                pose: Pose {
                    position: [0.0, 1.65, 0.0],
                    ..Pose::IDENTITY
                },
                validity: PoseValidity {
                    position: PoseComponentState::Tracked,
                    orientation: PoseComponentState::Tracked,
                    linear_velocity_valid: true,
                    angular_velocity_valid: false,
                },
                predicted: false,
            },
            [TouchPlusControllerState::DISCONNECTED; 2],
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while tracker_count.load(Ordering::Relaxed) != 1 {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for active tracker publish"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(slot.try_snapshot_body().unwrap().count, 1);

        // Clearing tracking drops the body and suppresses subsequent Position packets.
        handle.clear();
        peer_stream
            .write_all(&encode_position(
                100,
                &Pose {
                    position: [0.1, 0.95, 0.0],
                    ..Pose::IDENTITY
                },
                SLIME_DATA_SOURCE_FULL,
            ))
            .unwrap();
        thread::sleep(Duration::from_millis(40));
        assert_eq!(tracker_count.load(Ordering::Relaxed), 0);
        assert_eq!(slot.try_snapshot_body().unwrap(), BodySnapshot::EMPTY);

        stop.store(true, Ordering::Release);
        drop(peer_stream);
        worker.join().unwrap();
    }

    #[test]
    fn standable_session_propagates_world_y_offset_and_disconnect_resets() {
        for (source, expected_y) in [
            (BodySource::Standable, -0.53_f32),
            (BodySource::SlimeVr, 0.0_f32),
        ] {
            let (worker_stream, mut peer_stream) = UnixStream::pair().unwrap();
            worker_stream.set_nonblocking(true).unwrap();

            let slot = Arc::new(LatestPoseInputSlot::default());
            let ts = TimestampNs::new(ClockDomain::Pc, 1_000_000);
            slot.try_publish_head(PoseUpdate {
                source: PoseSource::QuestM6,
                source_space_id: 1,
                session_id: SessionId::new(1),
                sequence: 1,
                reference_space_generation: ReferenceSpaceGeneration::INITIAL,
                clock_mapping_revision: 1,
                spatial_transform_revision: 1,
                observed_at_headset: TimestampNs::new(ClockDomain::Headset, 1_000_000),
                pose_time_headset: TimestampNs::new(ClockDomain::Headset, 1_000_000),
                target_display_time_headset: TimestampNs::new(ClockDomain::Headset, 12_000_000),
                received_at_pc: ts,
                observed_at_pc: ts,
                pose_time_pc: ts,
                target_display_time_pc: TimestampNs::new(ClockDomain::Pc, 12_000_000),
                mapping_uncertainty: DurationNs::new(100_000),
                head: PoseSample {
                    pose: Pose::IDENTITY,
                    validity: PoseValidity {
                        position: PoseComponentState::Tracked,
                        orientation: PoseComponentState::Tracked,
                        linear_velocity_valid: true,
                        angular_velocity_valid: false,
                    },
                    predicted: false,
                },
            })
            .unwrap();

            let input = Arc::new(Mutex::new(SlimeVrInputState::default()));
            let stop = Arc::new(AtomicBool::new(false));
            let tracker_count = Arc::new(AtomicU8::new(0));
            let handle = SlimeVrInputHandle {
                slot: Arc::clone(&slot),
                input: Arc::clone(&input),
                tracker_count: Arc::clone(&tracker_count),
                gate: None,
                source,
            };

            let w_slot = Arc::clone(&slot);
            let w_input = Arc::clone(&input);
            let w_stop = Arc::clone(&stop);
            let w_count = Arc::clone(&tracker_count);
            let worker = thread::spawn(move || {
                let mut body_revision = 0_u32;
                run_connected_session(
                    worker_stream,
                    std::path::Path::new("test-pair"),
                    BodyOut {
                        slot: &w_slot,
                        gate: None,
                        source,
                        exit_when_unselected: false,
                    },
                    &w_input,
                    &w_stop,
                    &w_count,
                    &mut body_revision,
                );
            });

            handle.update(
                2,
                2_000_000,
                PoseSample {
                    pose: Pose {
                        position: [0.0, 1.65, 0.0],
                        ..Pose::IDENTITY
                    },
                    validity: PoseValidity {
                        position: PoseComponentState::Tracked,
                        orientation: PoseComponentState::Tracked,
                        linear_velocity_valid: true,
                        angular_velocity_valid: false,
                    },
                    predicted: false,
                },
                [TouchPlusControllerState::DISCONNECTED; 2],
            );

            peer_stream
                .write_all(&encode_tracker_added(103, "Hips", "Hips", 1, "Standable"))
                .unwrap();
            peer_stream
                .write_all(&encode_position(
                    103,
                    &Pose {
                        position: [0.0, 0.42, 0.0],
                        ..Pose::IDENTITY
                    },
                    SLIME_DATA_SOURCE_FULL,
                ))
                .unwrap();
            peer_stream
                .write_all(&encode_position(
                    HMD_TRACKER_ID,
                    &Pose {
                        position: [0.0, -0.53, 0.0],
                        ..Pose::IDENTITY
                    },
                    SLIME_DATA_SOURCE_FULL,
                ))
                .unwrap();

            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let body = slot.try_snapshot_body().unwrap();
                if body.count == 1
                    && (source != BodySource::Standable
                        || (body.world_y_offset_m - expected_y).abs() < 1e-5)
                {
                    assert!((body.world_y_offset_m - expected_y).abs() < 1e-5);
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for world_y_offset_m on {source:?}: {body:?}"
                );
                thread::sleep(Duration::from_millis(5));
            }

            stop.store(true, Ordering::Release);
            drop(peer_stream);
            worker.join().unwrap();

            publish_body(&slot, None, source, BodySnapshot::EMPTY);
            assert_eq!(slot.try_snapshot_body().unwrap().world_y_offset_m, 0.0);
        }
    }
}
