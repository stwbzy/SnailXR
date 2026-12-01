//! SlimeVR control from the headset (plan `TRACKING_BUBBLE_PLAN.md` §3): a
//! SolarXR client on SlimeVR's GUI port (`ws://127.0.0.1:21110`) for the
//! tracker list, resets, pause and skeleton proportions.
//!
//! The pose bridge ([`crate::slimevr`]) is separate: trackers reach the game
//! even when this port is closed. This thread never touches the tracking
//! path; the main loop sends it [`SlimeCommand`]s and reads
//! [`SlimeSnapshot`]s and [`SlimeAnswer`]s.
//!
//! SlimeVR keeps the proportions: the headset only reads and edits them, so
//! SlimeVR's own GUI and the headset stay in sync.

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_protocol::{
    tracker_place, BodyPart, BodyProportions, ProportionEntry, ProportionSource, SlimeReset,
    TrackerEntry, TrackerHealth, TrackingResult, MAX_PROPORTION_MM,
};

use crate::solarxr::msgs::{self, bone, Incoming, Request, ResetType, Status};
use crate::solarxr::ws::{WsClient, WsEvent};

/// SlimeVR's GUI WebSocket port.
pub const DEFAULT_SOLARXR_PORT: u16 = 21110;
const RECONNECT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
/// A request with no answer by then is reported unsupported.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest a reset may run after its delay before it counts as failed.
const RESET_TIMEOUT: Duration = Duration::from_secs(12);
const FEED_INTERVAL_MS: u16 = 500;

/// Whether the control client runs (`SNAILXR_SOLARXR=0` disables it).
pub fn solarxr_enabled() -> bool {
    std::env::var("SNAILXR_SOLARXR").map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// The port (`SNAILXR_SOLARXR_PORT` overrides).
pub fn solarxr_port() -> u16 {
    std::env::var("SNAILXR_SOLARXR_PORT")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|p| *p != 0)
        .unwrap_or(DEFAULT_SOLARXR_PORT)
}

/// What the main loop asks for. `request` is the headset's sequence, echoed
/// in the answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SlimeCommand {
    Reset {
        request: u32,
        kind: SlimeReset,
        delay_s: u8,
    },
    Pause {
        request: u32,
        on: bool,
    },
    ProportionsGet {
        request: u32,
    },
    ProportionSet {
        request: u32,
        part: BodyPart,
        mm: i16,
    },
    ProportionsReset {
        request: u32,
    },
}

/// What came back for the headset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SlimeAnswer {
    Status {
        request: u32,
        result: TrackingResult,
    },
    /// `request == 0`: SlimeVR changed them on its own (its GUI).
    Proportions(BodyProportions),
}

/// What the bubble shows about SlimeVR.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SlimeSnapshot {
    /// The control port is connected.
    pub connected: bool,
    pub paused: bool,
    pub resetting: Option<(SlimeReset, u8)>,
    /// Physical trackers only (not the headset, controllers or computed ones).
    pub trackers: Vec<TrackerEntry>,
}

#[derive(Default)]
struct Shared {
    snapshot: SlimeSnapshot,
    answers: VecDeque<SlimeAnswer>,
}

/// The control thread's handle.
pub struct SlimeControl {
    commands: Sender<SlimeCommand>,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl SlimeControl {
    /// Starts the client for `127.0.0.1:port`.
    pub fn start(port: u16) -> Self {
        let (commands, receiver) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
            thread::Builder::new()
                .name("snailxr-slimevr-control".into())
                .spawn(move || run(addr, &receiver, &shared, &stop))
                .ok()
        };
        Self {
            commands,
            shared,
            stop,
            thread,
        }
    }

    pub fn send(&self, command: SlimeCommand) {
        let _ = self.commands.send(command);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> SlimeSnapshot {
        self.lock().snapshot.clone()
    }

    pub fn take_answers(&self) -> Vec<SlimeAnswer> {
        self.lock().answers.drain(..).collect()
    }

    pub fn shutdown(mut self) {
        self.stop_thread();
    }

    fn stop_thread(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for SlimeControl {
    fn drop(&mut self) {
        self.stop_thread();
    }
}

fn post(shared: &Mutex<Shared>, answer: SlimeAnswer) {
    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
    if shared.answers.len() >= 64 {
        shared.answers.pop_front();
    }
    shared.answers.push_back(answer);
}

fn run(
    addr: SocketAddr,
    commands: &Receiver<SlimeCommand>,
    shared: &Mutex<Shared>,
    stop: &AtomicBool,
) {
    let mut next_try = Instant::now();
    let mut logged_down = false;
    while !stop.load(Ordering::Acquire) {
        if Instant::now() < next_try {
            // Nothing can be done while disconnected: answer at once.
            refuse_all(commands, shared);
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        match WsClient::connect(addr, "/", CONNECT_TIMEOUT) {
            Ok(client) => {
                println!("SLIMEVR control connected ({addr}): resets, pause and proportions from the headset");
                logged_down = false;
                let mut session = Session::new(client);
                let ended = session.run(commands, shared, stop);
                {
                    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
                    shared.snapshot = SlimeSnapshot::default();
                }
                session.fail_pending(shared, TrackingResult::Unavailable);
                if let Err(error) = ended {
                    println!("SLIMEVR control disconnected ({error})");
                }
            }
            Err(error) => {
                if !logged_down {
                    // Quiet: SlimeVR simply is not running most of the time.
                    eprintln!("snail-server: SlimeVR control port {addr} not reachable ({error})");
                    logged_down = true;
                }
            }
        }
        next_try = Instant::now() + RECONNECT;
    }
}

fn refuse_all(commands: &Receiver<SlimeCommand>, shared: &Mutex<Shared>) {
    loop {
        match commands.try_recv() {
            Ok(command) => post(
                shared,
                refusal(
                    command_request(&command),
                    &command,
                    TrackingResult::Unavailable,
                ),
            ),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => return,
        }
    }
}

fn command_request(command: &SlimeCommand) -> u32 {
    match *command {
        SlimeCommand::Reset { request, .. }
        | SlimeCommand::Pause { request, .. }
        | SlimeCommand::ProportionsGet { request }
        | SlimeCommand::ProportionSet { request, .. }
        | SlimeCommand::ProportionsReset { request } => request,
    }
}

/// The answer for a request that could not run.
fn refusal(request: u32, command: &SlimeCommand, result: TrackingResult) -> SlimeAnswer {
    match command {
        SlimeCommand::ProportionsGet { .. }
        | SlimeCommand::ProportionSet { .. }
        | SlimeCommand::ProportionsReset { .. } => {
            SlimeAnswer::Proportions(BodyProportions::empty(
                snail_protocol::Sequence::new(request),
                result,
                ProportionSource::SlimeVr,
            ))
        }
        _ => SlimeAnswer::Status { request, result },
    }
}

/// SnailXR body part ↔ SolarXR `SkeletonBone`.
pub fn part_to_bone(part: BodyPart) -> Option<u8> {
    Some(match part {
        BodyPart::Head => bone::HEAD,
        BodyPart::Neck => bone::NECK,
        BodyPart::UpperChest => bone::UPPER_CHEST,
        BodyPart::Chest => bone::CHEST,
        BodyPart::Waist => bone::WAIST,
        BodyPart::Hip => bone::HIP,
        BodyPart::HipsWidth => bone::HIPS_WIDTH,
        BodyPart::UpperLeg => bone::UPPER_LEG,
        BodyPart::LowerLeg => bone::LOWER_LEG,
        BodyPart::FootLength => bone::FOOT_LENGTH,
        BodyPart::FootShift => bone::FOOT_SHIFT,
        BodyPart::SkeletonOffset => bone::SKELETON_OFFSET,
        BodyPart::ShouldersDistance => bone::SHOULDERS_DISTANCE,
        BodyPart::ShouldersWidth => bone::SHOULDERS_WIDTH,
        BodyPart::UpperArm => bone::UPPER_ARM,
        BodyPart::LowerArm => bone::LOWER_ARM,
        BodyPart::HandY => bone::HAND_Y,
        BodyPart::HandZ => bone::HAND_Z,
        BodyPart::ElbowOffset => bone::ELBOW_OFFSET,
        BodyPart::ChestOffset => bone::CHEST_OFFSET,
        BodyPart::HipOffset => bone::HIP_OFFSET,
        BodyPart::Spine
        | BodyPart::ChestAlongSpine
        | BodyPart::AnkleHeight
        | BodyPart::ShoulderDrop => return None,
    })
}

pub fn bone_to_part(bone: u8) -> Option<BodyPart> {
    BodyPart::ALL
        .into_iter()
        .find(|part| part_to_bone(*part) == Some(bone))
}

/// SolarXR `BodyPart` → [`tracker_place`].
pub fn place_of(body_part: u8) -> u8 {
    use tracker_place as p;
    match body_part {
        1 => p::HEAD,
        2 => p::NECK,
        3 => p::CHEST,
        4 => p::WAIST,
        5 => p::HIP,
        6 => p::LEFT_UPPER_LEG,
        7 => p::RIGHT_UPPER_LEG,
        8 => p::LEFT_LOWER_LEG,
        9 => p::RIGHT_LOWER_LEG,
        10 => p::LEFT_FOOT,
        11 => p::RIGHT_FOOT,
        14 => p::LEFT_LOWER_ARM,
        15 => p::RIGHT_LOWER_ARM,
        16 => p::LEFT_UPPER_ARM,
        17 => p::RIGHT_UPPER_ARM,
        18 => p::LEFT_HAND,
        19 => p::RIGHT_HAND,
        20 => p::LEFT_SHOULDER,
        21 => p::RIGHT_SHOULDER,
        22 => p::UPPER_CHEST,
        _ => p::NONE,
    }
}

fn health_of(status: Status) -> TrackerHealth {
    match status {
        Status::None | Status::Disconnected => TrackerHealth::Disconnected,
        Status::Ok => TrackerHealth::Ok,
        Status::Busy => TrackerHealth::Busy,
        Status::Error => TrackerHealth::Error,
        Status::Occluded => TrackerHealth::Occluded,
        Status::TimedOut => TrackerHealth::TimedOut,
    }
}

/// Physical trackers of a feed update, in a stable order.
pub fn physical_trackers(feed: &[msgs::FeedTracker]) -> Vec<TrackerEntry> {
    let mut physical: Vec<&msgs::FeedTracker> = feed
        .iter()
        .filter(|t| !t.is_hmd && !t.is_computed)
        .filter(|t| {
            t.is_imu
                || !t
                    .display_name
                    .as_deref()
                    .is_some_and(|name| name.starts_with("SnailXR"))
        })
        .collect();
    physical.sort_by_key(|t| {
        (
            place_of(t.body_part) == 0,
            place_of(t.body_part),
            t.device_id,
            t.tracker_num,
        )
    });
    physical
        .into_iter()
        .map(|t| TrackerEntry {
            role: place_of(t.body_part),
            health: health_of(t.status),
            battery_percent: t.battery_percent,
            tps: t.tps.unwrap_or(0),
        })
        .collect()
}

fn mm_of(meters: f32) -> i16 {
    let max = f32::from(MAX_PROPORTION_MM);
    (meters * 1000.0).round().clamp(-max, max) as i16
}

/// SlimeVR's skeleton as SnailXR proportions.
pub fn proportions_from(
    request: u32,
    parts: &[(u8, f32)],
    user_height_m: Option<f32>,
) -> BodyProportions {
    let mut out = BodyProportions::empty(
        snail_protocol::Sequence::new(request),
        if request == 0 {
            TrackingResult::Report
        } else {
            TrackingResult::Done
        },
        ProportionSource::SlimeVr,
    );
    out.height_mm = user_height_m.map_or(0, |h| (h * 1000.0).round().clamp(0.0, 3_000.0) as u16);
    let mut sorted: Vec<(BodyPart, f32)> = parts
        .iter()
        .filter_map(|&(bone, meters)| Some((bone_to_part(bone)?, meters)))
        .collect();
    sorted.sort_by_key(|(part, _)| *part);
    sorted.dedup_by_key(|(part, _)| *part);
    for (part, meters) in sorted {
        let mm = mm_of(meters);
        let mm = if part.signed() { mm } else { mm.max(0) };
        out.push(ProportionEntry {
            part,
            mm,
            derived: false,
        });
    }
    out
}

/// SlimeVR's skeleton: `(SkeletonBone, metres)` and the user height.
type Skeleton = (Vec<(u8, f32)>, Option<f32>);

/// One request waiting for SlimeVR.
#[derive(Clone, Copy, Debug)]
struct Waiting {
    command: SlimeCommand,
    deadline: Instant,
}

/// One connection's state.
struct Session {
    client: WsClient,
    tx_id: u32,
    waiting: Vec<Waiting>,
    /// Last skeleton seen, to notice changes made in SlimeVR's GUI.
    skeleton: Option<Skeleton>,
    last_heartbeat: Instant,
}

impl Session {
    fn new(client: WsClient) -> Self {
        Self {
            client,
            tx_id: 1,
            waiting: Vec::new(),
            skeleton: None,
            last_heartbeat: Instant::now(),
        }
    }

    fn rpc(&mut self, request: &Request) -> std::io::Result<()> {
        self.tx_id = self.tx_id.wrapping_add(1).max(1);
        self.client
            .send_binary(&msgs::encode_request(self.tx_id, request))
    }

    fn run(
        &mut self,
        commands: &Receiver<SlimeCommand>,
        shared: &Mutex<Shared>,
        stop: &AtomicBool,
    ) -> std::io::Result<()> {
        self.client
            .send_binary(&msgs::encode_start_feed(FEED_INTERVAL_MS))?;
        self.rpc(&Request::PauseState)?;
        self.rpc(&Request::SkeletonConfig)?;
        {
            let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.snapshot.connected = true;
        }
        while !stop.load(Ordering::Acquire) {
            loop {
                match commands.try_recv() {
                    Ok(command) => self.start(command, shared)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            let mut busy = false;
            while let WsEvent::Message(bytes) = self.client.poll()? {
                busy = true;
                for incoming in msgs::decode_bundle(&bytes) {
                    self.handle(incoming, shared)?;
                }
            }
            self.expire(shared);
            if self.last_heartbeat.elapsed() > Duration::from_secs(5) {
                self.rpc(&Request::Heartbeat)?;
                self.last_heartbeat = Instant::now();
            }
            if !busy {
                thread::sleep(Duration::from_millis(10));
            }
        }
        Ok(())
    }

    fn wait(&mut self, command: SlimeCommand, timeout: Duration) {
        self.waiting.push(Waiting {
            command,
            deadline: Instant::now() + timeout,
        });
    }

    fn start(&mut self, command: SlimeCommand, shared: &Mutex<Shared>) -> std::io::Result<()> {
        match command {
            SlimeCommand::Reset { kind, delay_s, .. } => {
                let kind_fx = match kind {
                    SlimeReset::Yaw => ResetType::Yaw,
                    SlimeReset::Full => ResetType::Full,
                    SlimeReset::Mounting => ResetType::Mounting,
                };
                self.rpc(&Request::Reset {
                    kind: kind_fx,
                    delay_s: f32::from(delay_s),
                })?;
                self.wait(
                    command,
                    Duration::from_secs(u64::from(delay_s)) + RESET_TIMEOUT,
                );
                let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
                shared.snapshot.resetting = Some((kind, 0));
            }
            SlimeCommand::Pause { on, .. } => {
                self.rpc(&Request::SetPause(on))?;
                self.rpc(&Request::PauseState)?;
                self.wait(command, ANSWER_TIMEOUT);
            }
            SlimeCommand::ProportionsGet { .. } => {
                self.rpc(&Request::SkeletonConfig)?;
                self.wait(command, ANSWER_TIMEOUT);
            }
            SlimeCommand::ProportionSet { request, part, mm } => {
                let Some(bone) = part_to_bone(part) else {
                    post(shared, refusal(request, &command, TrackingResult::Failed));
                    return Ok(());
                };
                self.rpc(&Request::ChangeSkeleton {
                    bone,
                    meters: f32::from(mm) / 1000.0,
                })?;
                self.rpc(&Request::SkeletonConfig)?;
                self.wait(command, ANSWER_TIMEOUT);
            }
            SlimeCommand::ProportionsReset { .. } => {
                self.rpc(&Request::SkeletonResetAll)?;
                self.rpc(&Request::SkeletonConfig)?;
                self.wait(command, ANSWER_TIMEOUT);
            }
        }
        Ok(())
    }

    fn handle(&mut self, incoming: Incoming, shared: &Mutex<Shared>) -> std::io::Result<()> {
        match incoming {
            Incoming::Trackers(feed) => {
                let trackers = physical_trackers(&feed);
                let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
                shared.snapshot.trackers = trackers;
            }
            Incoming::Paused { paused, .. } => {
                {
                    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
                    shared.snapshot.paused = paused;
                }
                self.finish(
                    shared,
                    |c| matches!(c, SlimeCommand::Pause { .. }),
                    |request, _| SlimeAnswer::Status {
                        request,
                        result: TrackingResult::Done,
                    },
                );
            }
            Incoming::Reset {
                kind,
                finished,
                progress,
                duration,
                ..
            } => {
                let kind = match kind {
                    0 => SlimeReset::Yaw,
                    2 => SlimeReset::Mounting,
                    _ => SlimeReset::Full,
                };
                let percent = if duration > 0 {
                    (progress.clamp(0, duration) * 100 / duration) as u8
                } else {
                    0
                };
                {
                    let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
                    shared.snapshot.resetting = (!finished).then_some((kind, percent));
                }
                if finished {
                    self.finish(
                        shared,
                        |c| matches!(c, SlimeCommand::Reset { kind: k, .. } if *k == kind),
                        |request, _| SlimeAnswer::Status {
                            request,
                            result: TrackingResult::Done,
                        },
                    );
                }
            }
            Incoming::Skeleton {
                parts,
                user_height_m,
                ..
            } => {
                let changed = self
                    .skeleton
                    .as_ref()
                    .is_some_and(|(old, height)| *old != parts || *height != user_height_m);
                let answered = self.finish(
                    shared,
                    |c| {
                        matches!(
                            c,
                            SlimeCommand::ProportionsGet { .. }
                                | SlimeCommand::ProportionSet { .. }
                                | SlimeCommand::ProportionsReset { .. }
                        )
                    },
                    |request, _| {
                        SlimeAnswer::Proportions(proportions_from(request, &parts, user_height_m))
                    },
                );
                if changed && !answered {
                    post(
                        shared,
                        SlimeAnswer::Proportions(proportions_from(0, &parts, user_height_m)),
                    );
                }
                self.skeleton = Some((parts, user_height_m));
            }
            Incoming::Heartbeat { .. } => {}
        }
        Ok(())
    }

    /// Answers every waiting request `matches` picks; `true` if any.
    fn finish(
        &mut self,
        shared: &Mutex<Shared>,
        matches: impl Fn(&SlimeCommand) -> bool,
        answer: impl Fn(u32, &SlimeCommand) -> SlimeAnswer,
    ) -> bool {
        let mut any = false;
        self.waiting.retain(|waiting| {
            if matches(&waiting.command) {
                post(
                    shared,
                    answer(command_request(&waiting.command), &waiting.command),
                );
                any = true;
                false
            } else {
                true
            }
        });
        any
    }

    fn expire(&mut self, shared: &Mutex<Shared>) {
        let now = Instant::now();
        let mut reset_expired = false;
        self.waiting.retain(|waiting| {
            if now < waiting.deadline {
                return true;
            }
            let result = match waiting.command {
                SlimeCommand::Reset { .. } => {
                    reset_expired = true;
                    TrackingResult::Failed
                }
                // No answer at all: this SlimeVR does not know the request.
                _ => TrackingResult::Unsupported,
            };
            post(
                shared,
                refusal(command_request(&waiting.command), &waiting.command, result),
            );
            false
        });
        if reset_expired {
            let mut shared = shared.lock().unwrap_or_else(|e| e.into_inner());
            shared.snapshot.resetting = None;
        }
    }

    fn fail_pending(&mut self, shared: &Mutex<Shared>, result: TrackingResult) {
        for waiting in self.waiting.drain(..) {
            post(
                shared,
                refusal(command_request(&waiting.command), &waiting.command, result),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::solarxr::fb::{Table, Value};
    use crate::solarxr::msgs::rpc;
    use crate::solarxr::msgs::tests::{server_rpc, server_update};
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn parts_and_bones_map_both_ways() {
        for part in BodyPart::ALL {
            if let Some(bone) = part_to_bone(part) {
                assert_eq!(bone_to_part(bone), Some(part));
            }
        }
        assert_eq!(part_to_bone(BodyPart::Spine), None);
        assert_eq!(bone_to_part(99), None);
        assert_eq!(place_of(10), tracker_place::LEFT_FOOT);
        assert_eq!(place_of(22), tracker_place::UPPER_CHEST);
        assert_eq!(place_of(30), tracker_place::NONE);
    }

    #[test]
    fn only_physical_trackers_are_listed() {
        let feed = vec![
            msgs::FeedTracker {
                body_part: 11,
                status: Status::Ok,
                is_imu: true,
                battery_percent: Some(40),
                tps: Some(100),
                ..Default::default()
            },
            msgs::FeedTracker {
                body_part: 1,
                is_hmd: true,
                ..Default::default()
            },
            msgs::FeedTracker {
                body_part: 4,
                is_computed: true,
                ..Default::default()
            },
            msgs::FeedTracker {
                display_name: Some("SnailXR CTRL-L".into()),
                ..Default::default()
            },
            msgs::FeedTracker {
                body_part: 4,
                status: Status::Occluded,
                is_imu: true,
                ..Default::default()
            },
        ];
        let listed = physical_trackers(&feed);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].role, tracker_place::WAIST);
        assert_eq!(listed[0].health, TrackerHealth::Occluded);
        assert_eq!(listed[1].role, tracker_place::RIGHT_FOOT);
        assert_eq!(listed[1].battery_percent, Some(40));
    }

    #[test]
    fn skeleton_becomes_millimetres() {
        let p = proportions_from(
            5,
            &[
                (bone::UPPER_LEG, 0.4804),
                (bone::FOOT_SHIFT, -0.05),
                (bone::NECK, -0.01),
                (77, 1.0),
            ],
            Some(1.745),
        );
        assert_eq!(p.result, TrackingResult::Done);
        assert_eq!(p.height_mm, 1_745);
        assert_eq!(p.get(BodyPart::UpperLeg).unwrap().mm, 480);
        assert_eq!(p.get(BodyPart::FootShift).unwrap().mm, -50);
        assert_eq!(
            p.get(BodyPart::Neck).unwrap().mm,
            0,
            "lengths never negative"
        );
        assert_eq!(p.count, 3);
        assert_eq!(
            proportions_from(0, &[], None).result,
            TrackingResult::Report
        );
    }

    /// A fake SlimeVR GUI port: answers a skeleton request, a pause, a reset
    /// and pushes a tracker update, with real WebSocket framing.
    #[test]
    fn talks_to_a_fake_slimevr() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut byte = [0_u8; 1];
            while !head.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                head.push(byte[0]);
            }
            socket
                .write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
                .unwrap();
            let send = |socket: &mut std::net::TcpStream, payload: &[u8]| {
                let mut frame = vec![0x82, 126];
                frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
                frame.extend_from_slice(payload);
                socket.write_all(&frame).unwrap();
            };
            let read_message = |socket: &mut std::net::TcpStream| -> Vec<u8> {
                let mut h = [0_u8; 2];
                socket.read_exact(&mut h).unwrap();
                let len = match h[1] & 0x7f {
                    126 => {
                        let mut l = [0_u8; 2];
                        socket.read_exact(&mut l).unwrap();
                        usize::from(u16::from_be_bytes(l))
                    }
                    l => usize::from(l),
                };
                let mut mask = [0_u8; 4];
                socket.read_exact(&mut mask).unwrap();
                let mut body = vec![0_u8; len];
                socket.read_exact(&mut body).unwrap();
                body.iter()
                    .enumerate()
                    .map(|(i, b)| b ^ mask[i % 4])
                    .collect()
            };
            let skeleton = |height: f32| {
                Table::new()
                    .with(
                        0,
                        Value::TableVector(vec![Table::new()
                            .with(0, Value::U8(bone::UPPER_LEG))
                            .with(1, Value::F32(0.5))]),
                    )
                    .with(1, Value::F32(height))
            };
            // Feed start, pause state, skeleton request on connect.
            for _ in 0..3 {
                read_message(&mut socket);
            }
            send(
                &mut socket,
                &server_rpc(1, rpc::SKELETON_CONFIG_RESPONSE, skeleton(1.7)),
            );
            send(&mut socket, &server_update(&[(1, 10, 2, Some(90), true)]));
            // The headset asks for the proportions.
            read_message(&mut socket);
            send(
                &mut socket,
                &server_rpc(2, rpc::SKELETON_CONFIG_RESPONSE, skeleton(1.7)),
            );
            // Pause: set + state.
            read_message(&mut socket);
            read_message(&mut socket);
            send(
                &mut socket,
                &server_rpc(
                    3,
                    rpc::TRACKING_PAUSE_STATE_RESPONSE,
                    Table::new().with(0, Value::Bool(true)),
                ),
            );
            // Reset: started then finished.
            read_message(&mut socket);
            send(
                &mut socket,
                &server_rpc(
                    4,
                    rpc::RESET_RESPONSE,
                    Table::new().with(0, Value::U8(0)).with(1, Value::U8(1)),
                ),
            );
            // SlimeVR's GUI changes the height: unsolicited.
            send(
                &mut socket,
                &server_rpc(5, rpc::SKELETON_CONFIG_RESPONSE, skeleton(1.8)),
            );
            thread::sleep(Duration::from_millis(300));
        });

        let control = SlimeControl::start(port);
        let wait = |what: &str, cond: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !cond() {
                assert!(started.elapsed() < Duration::from_secs(5), "{what}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait("trackers", &|| control.snapshot().trackers.len() == 1);
        let snapshot = control.snapshot();
        assert!(snapshot.connected);
        assert_eq!(snapshot.trackers[0].role, tracker_place::LEFT_FOOT);
        assert_eq!(snapshot.trackers[0].battery_percent, Some(90));

        control.send(SlimeCommand::ProportionsGet { request: 11 });
        let mut answers = Vec::new();
        let collect = |answers: &mut Vec<SlimeAnswer>, n: usize| {
            let started = Instant::now();
            while answers.len() < n {
                assert!(
                    started.elapsed() < Duration::from_secs(5),
                    "answers {answers:?}"
                );
                answers.extend(control.take_answers());
                thread::sleep(Duration::from_millis(5));
            }
        };
        collect(&mut answers, 1);
        let SlimeAnswer::Proportions(p) = answers[0] else {
            panic!("{answers:?}")
        };
        assert_eq!((p.sequence.get(), p.result), (11, TrackingResult::Done));
        assert_eq!(p.get(BodyPart::UpperLeg).unwrap().mm, 500);

        control.send(SlimeCommand::Pause {
            request: 12,
            on: true,
        });
        collect(&mut answers, 2);
        assert_eq!(
            answers[1],
            SlimeAnswer::Status {
                request: 12,
                result: TrackingResult::Done
            }
        );
        assert!(control.snapshot().paused);

        control.send(SlimeCommand::Reset {
            request: 13,
            kind: SlimeReset::Yaw,
            delay_s: 0,
        });
        collect(&mut answers, 4);
        assert_eq!(
            answers[2],
            SlimeAnswer::Status {
                request: 13,
                result: TrackingResult::Done
            }
        );
        let SlimeAnswer::Proportions(p) = answers[3] else {
            panic!("{answers:?}")
        };
        assert_eq!(
            (p.sequence.get(), p.height_mm),
            (0, 1_800),
            "GUI change pushed"
        );

        server.join().unwrap();
        // Server gone: requests fail fast instead of hanging.
        thread::sleep(Duration::from_millis(100));
        control.send(SlimeCommand::Pause {
            request: 14,
            on: false,
        });
        collect(&mut answers, 5);
        assert_eq!(
            answers[4],
            SlimeAnswer::Status {
                request: 14,
                result: TrackingResult::Unavailable
            }
        );
        control.shutdown();
    }
}
