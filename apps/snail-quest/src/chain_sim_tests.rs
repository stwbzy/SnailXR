//! Keyframes, requests and references behind a bad network: does the picture
//! come back? The assembler, the parity and its policy are the real ones; the
//! rest follows `snail-server/src/synthetic` and `network/mod.rs`.
//!
//! Virtual time, so results repeat exactly. Print the table with
//! `cargo test -p snail-quest --lib chain_sim_tests::table -- --ignored --nocapture`.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use network_lab::link::{profile, Link};
use snail_core::{ClockDomain, DurationNs, FrameId, Pose, TimestampNs};
use snail_protocol::{
    encode_frame_metadata, fec, fec_rs, FrameFlags, FrameMetadata, Sequence, StreamId,
    VideoFeedback, VideoShardPacket, FRAME_METADATA_LEN, MAX_VIDEO_SHARD_BYTES,
};
use snail_server::{FecPolicy, LinkBrake};

use crate::video::{
    AssemblerConfig, AssemblyUpdate, NackMode, SyntheticAssembler, MAX_PCVR_FRAME_BYTES,
};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;
/// From leaving the encoder to the display time it is meant for.
const LEAD_NS: u64 = 25 * MS;
const TICK_NS: u64 = 250_000;
const FEEDBACK_NS: u64 = 200 * MS;
/// HEVC at 100 Mbps with the cap of the encoder (`vq_bench`).
const CAPPED_KEYFRAME: usize = 317_000;
/// The networks of the benchmark change here.
const LIMIT_AT_NS: u64 = 3 * SECOND;

/// As in the server and `network/mod.rs`.
const IDR_IN_FLIGHT_NS: u64 = 150 * MS;
const REQUEST_RETRY_NS: u64 = 250 * MS;
/// The same two for frames that recover without being keyframes.
const RECOVERY_IN_FLIGHT_NS: u64 = 60 * MS;
const RECOVERY_RETRY_NS: u64 = 80 * MS;
const MAXIMUM_INCOMPLETE_AGE_NS: u64 = 50 * MS;

/// Against loss.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Protection {
    Xor,
    ReedSolomon,
    /// And `FAST_NACK_V2`.
    Resend,
}

#[derive(Clone, Copy, Debug)]
struct Scenario {
    network: &'static str,
    /// Images per second the game makes.
    fps: u64,
    frame_bytes: usize,
    keyframe_bytes: usize,
    seconds: u64,
    /// Drops this frame whole, to see whether the picture comes back.
    lost_frame: Option<u64>,
    seed: u64,
    brake: bool,
    protection: Protection,
    encoder: EncoderModel,
    desktop: Desktop,
    recovery: Recovery,
}

/// What answers a lost frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Recovery {
    /// A keyframe, and one every [`GOP_FRAMES`] besides.
    Keyframe,
    /// Those only without the brake.
    NoPeriodic,
    /// And this many frames in a row that predict from the last good one
    /// (`FRAME_RECOVERY_V1`).
    LastGood(u8),
}

const GOP_FRAMES: u64 = 240;

/// The video of the desktop window, on the same network: 1080p AV1 at 8 Mbps
/// (`vq_bench`), opened at [`DESKTOP_OPENED_NS`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Desktop {
    Closed,
    /// All of it at once, whatever the brake says.
    Heedless,
    /// Under the brake, as `snail-server/src/desktop_layer.rs`.
    Braked,
}

const DESKTOP_OPENED_NS: [u64; 2] = [14 * SECOND, 18 * SECOND];
const DESKTOP_FRAME: usize = 14_000;
const DESKTOP_KEYFRAME: usize = 320_000;
const DESKTOP_BRAKED_KEYFRAME: usize = 200_000;
/// A lost frame is noticed and a keyframe asked for.
const DESKTOP_REQUEST_NS: u64 = 150 * MS;

/// How the sizes follow the brake (`vq_bench`, Arc A750, 2027-01-01).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum EncoderModel {
    /// Keyframes shrink as much as the other frames.
    Even,
    /// AV1 without a cap: a tenth of the way each frame, keyframes too.
    SlowAv1,
    /// AV1 told that the network is narrow: a keyframe is at most four frames.
    NarrowAv1,
}

/// Everything after [`LIMIT_AT_NS`].
#[derive(Clone, Copy, Debug, PartialEq)]
struct Outcome {
    shown_per_second: f64,
    longest_freeze_ms: u64,
    /// Of more than 100 ms.
    freezes: usize,
    /// Last moment with the brake on.
    braked_until_ms: u64,
    keyframes: u64,
    /// With parity and what is sent again.
    sent_mbps: f64,
    /// Source to shown, 95 % of the frames.
    p95_ms: u64,
    /// Packets of the desktop window that were lost.
    desktop_losses: usize,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Event {
    StartFrame(u64),
    Send {
        frame: u64,
        shard: u16,
    },
    Arrive {
        frame: u64,
        shard: u16,
    },
    Request {
        last_good: u64,
    },
    Resend {
        frame: u64,
        shard: u16,
    },
    DesktopFrame,
    DesktopPacket {
        keyframe: bool,
    },
    DesktopLoss,
    Tick,
    Feedback,
    Report {
        expected: u64,
        received: u64,
        at: u64,
        number: u32,
    },
}

#[derive(Clone, Copy, Debug, Default)]
struct Sent {
    keyframe: bool,
    recovery: bool,
    total: usize,
    data: u16,
    parity: u16,
    /// Packets sent before this frame.
    first_packet: u64,
}

/// The encoder as `vq_bench` shows it: after each change of bitrate the frames
/// are up to half again too big for a while, and always a little. Raises wait
/// as in `frame_host/budget.rs`.
struct Encoder {
    fps: u64,
    rate_bps: f32,
    changed_at: u64,
    /// Share that [`EncoderModel::SlowAv1`] has reached.
    reached: f32,
}

impl Encoder {
    /// Bytes of the next frame.
    fn next_bytes(
        &mut self,
        scenario: &Scenario,
        keyframe: bool,
        limit: Option<u32>,
        now: u64,
    ) -> usize {
        let wanted_bps = (scenario.frame_bytes * 8 * scenario.fps as usize) as f32;
        let share = self.next(wanted_bps, limit, now);
        self.reached = if share < self.reached {
            self.reached + (share - self.reached) * 0.1
        } else {
            share
        };
        let share = match scenario.encoder {
            EncoderModel::SlowAv1 => self.reached,
            _ => share,
        };
        let frame = scenario.frame_bytes as f32 * share;
        let bytes = match (keyframe, scenario.encoder) {
            (false, _) => frame,
            (true, EncoderModel::NarrowAv1) => (scenario.frame_bytes as f32 * 3.8 * self.rate_bps
                / wanted_bps)
                .min(scenario.keyframe_bytes as f32),
            (true, _) => scenario.keyframe_bytes as f32 * share,
        };
        bytes as usize
    }

    /// Share of the full size that the next frame has.
    fn next(&mut self, wanted_bps: f32, limit_bps: Option<u32>, now: u64) -> f32 {
        let rate = limit_bps.map_or(wanted_bps, |limit| wanted_bps.min(limit as f32));
        let change = rate / self.rate_bps - 1.0;
        let held = change > 0.0 && now - self.changed_at < 500 * MS;
        if (change.abs() >= 0.05 || (change != 0.0 && rate == wanted_bps)) && !held {
            self.rate_bps = rate;
            self.changed_at = now;
        }
        let limited = self.rate_bps < wanted_bps || self.changed_at > 0;
        let excess = if limited {
            let frames = (now - self.changed_at) as f32 / (SECOND / self.fps) as f32;
            0.1 + 0.4 * (1.0 - frames / 20.0).max(0.0)
        } else {
            0.0
        };
        self.rate_bps / wanted_bps * (1.0 + excess)
    }
}

/// The reference pictures of AV1 (`av1_history_advance` in `snail-gpu`).
#[derive(Debug, Default)]
struct History {
    frames: [u64; 8],
    to: usize,
}

impl History {
    fn encoded(&mut self, frame: u64, keyframe: bool) {
        if keyframe {
            (self.frames, self.to) = ([frame; 8], 1);
        } else {
            self.frames[self.to] = frame;
            self.to = (self.to + 1) % 8;
        }
    }

    /// Until the next frame, which no longer fits beside them.
    fn can_recover_from(&self, last_good: u64) -> bool {
        last_good > 0 && self.frames.iter().any(|frame| *frame <= last_good)
    }

    fn recover_from(&mut self, last_good: u64) -> bool {
        for frame in &mut self.frames {
            if *frame > last_good {
                *frame = u64::MAX;
            }
        }
        let known = (0..8).filter(|i| self.frames[*i] != u64::MAX);
        let Some(best) = known.max_by_key(|i| self.frames[*i]) else {
            return false;
        };
        if self.to == best {
            self.to = (best + 1) % 8;
        }
        last_good > 0
    }
}

/// The reference chain as the network thread of the headset follows it.
#[derive(Debug, Default)]
struct Decoder {
    frame_ns: u64,
    awaiting_keyframe: bool,
    outstanding: bool,
    requested_at: u64,
    retry_ns: u64,
    last_completed: u64,
    last_good: u64,
    shown_at: Vec<u64>,
    delays: Vec<u64>,
}

impl Decoder {
    /// True when a keyframe has to be asked for.
    fn follow(
        &mut self,
        now: u64,
        update: Option<AssemblyUpdate>,
        lost_reference: bool,
        keyframe_arriving: bool,
    ) -> bool {
        let mut drops = lost_reference;
        self.awaiting_keyframe |= lost_reference;
        if let Some(frame) = update.and_then(|update| update.completed) {
            let id = frame.metadata.frame_id.get();
            let flags = frame.metadata.flags;
            let keyframe =
                flags.contains(FrameFlags::KEYFRAME) || flags.contains(FrameFlags::RECOVERY);
            if !keyframe && self.last_completed != 0 && id > self.last_completed + 1 {
                self.awaiting_keyframe = true;
                drops = true;
            }
            self.last_completed = id;
            if keyframe {
                self.awaiting_keyframe = false;
                self.outstanding = false;
            }
            if self.awaiting_keyframe {
                drops |= !self.outstanding;
            } else {
                self.last_good = id;
                self.shown_at.push(now);
                if now >= LIMIT_AT_NS {
                    self.delays.push(now - start_of(id, self.frame_ns));
                }
            }
        }
        let retry =
            self.outstanding && now - self.requested_at >= self.retry_ns && !keyframe_arriving;
        if retry || (drops && !self.outstanding) {
            self.outstanding = true;
            self.requested_at = now;
            return true;
        }
        false
    }
}

fn headset(ns: u64) -> TimestampNs {
    TimestampNs::new(ClockDomain::Headset, ns)
}

fn start_of(frame: u64, frame_ns: u64) -> u64 {
    5 * MS + (frame - 1) * frame_ns
}

fn first_shard(frame: u64, started: u64, flags: FrameFlags) -> [u8; MAX_VIDEO_SHARD_BYTES] {
    let mut shard = [0; MAX_VIDEO_SHARD_BYTES];
    let metadata = FrameMetadata {
        frame_id: FrameId::new(frame),
        config_revision: 1,
        source_time: TimestampNs::new(ClockDomain::Pc, started),
        target_display_time: headset(started + LEAD_NS),
        render_pose_time: headset(1),
        render_pose: Pose::IDENTITY,
        reference_space_generation: 1,
        flags,
    };
    encode_frame_metadata(metadata, &mut shard[..FRAME_METADATA_LEN]).unwrap();
    shard
}

fn flags_of(keyframe: bool, recovery: bool) -> FrameFlags {
    if recovery {
        FrameFlags::RECOVERY.union(FrameFlags::REFERENCE_FRAME)
    } else if keyframe {
        FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME)
    } else {
        FrameFlags::REFERENCE_FRAME
    }
}

fn run(scenario: Scenario) -> Outcome {
    let network = profile(scenario.network).expect("profile exists");
    let (mut down, mut up) = (
        Link::new(network, scenario.seed),
        Link::new(network, scenario.seed ^ 0x55),
    );
    let frame_ns = SECOND / scenario.fps;
    let start_of = |frame| start_of(frame, frame_ns);
    let stream = StreamId::new(1).unwrap();
    let mut assembler = SyntheticAssembler::new(AssemblerConfig {
        maximum_frame_bytes: MAX_PCVR_FRAME_BYTES,
        exact_frame_bytes: None,
        stream_id: stream,
        config_revision: 1,
        initial_frame_id: FrameId::new(1),
        maximum_incomplete_age: DurationNs::new(MAXIMUM_INCOMPLETE_AGE_NS),
        presentation_safety_margin: DurationNs::new(2 * MS),
    })
    .unwrap();
    if scenario.protection != Protection::Xor {
        assembler.use_reed_solomon();
    }
    let rtt_ns = 2 * network.base_delay_us * 1_000;
    // Real parity of the metadata shard; the rest of a frame is zeros.
    let mut parities: Vec<Vec<u8>> =
        vec![Vec::new(); (scenario.seconds * scenario.fps) as usize + 1];
    let mut policy = FecPolicy::new();
    let frames = scenario.seconds * scenario.fps;
    let end = start_of(frames);
    let mut sent = vec![Sent::default(); frames as usize + 1];
    let mut decoder = Decoder {
        frame_ns,
        retry_ns: match scenario.recovery {
            Recovery::LastGood(_) => RECOVERY_RETRY_NS,
            _ => REQUEST_RETRY_NS,
        },
        ..Decoder::default()
    };
    let mut force_keyframe = true;
    let mut last_keyframe: Option<(u64, u64)> = None;
    let mut history = History::default();
    let (mut recover_from, mut gop_start) = (None, 0);
    let mut brake = LinkBrake::default();
    let mut encoder = Encoder {
        fps: scenario.fps,
        rate_bps: (scenario.frame_bytes * 8 * scenario.fps as usize) as f32,
        changed_at: 0,
        reached: 1.0,
    };
    // As the headset counts them: up to the newest packet it has seen.
    let (mut expected, mut received, mut feedbacks) = (0_u64, 0_u64, 0_u32);
    let mut seen = std::collections::HashSet::new();
    let mut packets_sent = 0_u64;
    let mut braked_until = 0;
    let (mut keyframes, mut bytes_after) = (0_u64, 0_u64);

    let mut events = BinaryHeap::new();
    let mut order = 0_u64;
    let mut push = |events: &mut BinaryHeap<_>, at: u64, event: Event| {
        order += 1;
        events.push(Reverse((at, order, event)));
    };
    for frame in 1..=frames {
        push(&mut events, start_of(frame), Event::StartFrame(frame));
    }
    push(&mut events, 0, Event::Tick);
    let (mut desktop_keyframe, mut desktop_busy_until) = (false, 0);
    let (mut desktop_asked_at, mut desktop_losses) = (0, 0_usize);
    if scenario.desktop != Desktop::Closed {
        push(&mut events, DESKTOP_OPENED_NS[0], Event::DesktopFrame);
    }
    push(&mut events, FEEDBACK_NS, Event::Feedback);

    while let Some(Reverse((now, _, event))) = events.pop() {
        if now > end {
            break;
        }
        let losses_before = assembler.report().reference_loss_events;
        let mut update = None;
        match event {
            Event::StartFrame(frame) => {
                let braked = scenario.brake && brake.limit_bps().is_some();
                let periodic = frame - gop_start >= GOP_FRAMES
                    && (scenario.recovery == Recovery::Keyframe || !braked);
                let recovery = recover_from
                    .take_if(|(_, left)| {
                        *left -= 1;
                        *left == 0
                    })
                    .or(recover_from)
                    .is_some_and(|(last_good, _)| history.recover_from(last_good));
                let keyframe = std::mem::take(&mut force_keyframe) || periodic;
                let recovery = recovery && !keyframe;
                history.encoded(frame, keyframe);
                if keyframe {
                    gop_start = frame;
                }
                if keyframe || recovery {
                    last_keyframe = Some((frame, now));
                }
                let limit = brake.limit_bps().filter(|_| scenario.brake);
                let mut bytes = encoder.next_bytes(&scenario, keyframe, limit, now);
                if recovery {
                    bytes = bytes * 13 / 10;
                }
                let total = FRAME_METADATA_LEN + bytes;
                let data = total.div_ceil(MAX_VIDEO_SHARD_BYTES) as u16;
                let (parity, blocks) = policy
                    .plan(scenario.protection != Protection::Xor)
                    .for_frame(data, u16::MAX);
                parities[frame as usize] = vec![0; usize::from(parity) * MAX_VIDEO_SHARD_BYTES];
                let first = first_shard(frame, start_of(frame), flags_of(keyframe, recovery));
                match blocks {
                    Some(blocks) => fec_rs::add_to_parity(
                        &mut parities[frame as usize],
                        MAX_VIDEO_SHARD_BYTES,
                        (blocks, parity),
                        0,
                        &first,
                    ),
                    None => parities[frame as usize][..first.len()].copy_from_slice(&first),
                }
                sent[frame as usize] = Sent {
                    keyframe,
                    recovery,
                    total,
                    data,
                    parity,
                    first_packet: packets_sent,
                };
                packets_sent += u64::from(data + parity);
                brake.sent(1, u64::from(data + parity), total, now);
                if now >= LIMIT_AT_NS {
                    keyframes += u64::from(keyframe);
                    bytes_after += (total + usize::from(parity) * MAX_VIDEO_SHARD_BYTES) as u64;
                }
                // As the server's pacer: batches of 8 over 2 ms, and none at
                // all when that leaves less than 40 us for each.
                let batches = u64::from((data + parity - 1) / 8).max(1);
                let window = if keyframe { 4 * MS } else { 2 * MS };
                let gap = match window / batches {
                    gap if gap < 40_000 => 0,
                    gap => gap.min(350_000),
                };
                for shard in 0..data + parity {
                    let at = now + u64::from(shard / 8) * gap + u64::from(shard) * 4_000;
                    push(&mut events, at, Event::Send { frame, shard });
                }
            }
            Event::Send { frame, shard } | Event::Resend { frame, shard } => {
                if matches!(event, Event::Resend { .. }) && now >= LIMIT_AT_NS {
                    bytes_after += MAX_VIDEO_SHARD_BYTES as u64;
                }
                let arrival = down
                    .send(now, MAX_VIDEO_SHARD_BYTES + 100)
                    .filter(|_| scenario.lost_frame != Some(frame));
                if let Some(at) = arrival {
                    push(&mut events, at, Event::Arrive { frame, shard });
                }
            }
            Event::Arrive { frame, shard } => {
                let Sent {
                    recovery,
                    keyframe,
                    total,
                    data,
                    parity,
                    first_packet,
                } = sent[frame as usize];
                expected = expected.max(first_packet + u64::from(shard) + 1);
                // As the headset does: a late one and its resend count once.
                received += u64::from(seen.insert((frame, shard)));
                let parity_from = usize::from(shard.saturating_sub(data)) * MAX_VIDEO_SHARD_BYTES;
                let flags = flags_of(keyframe, recovery);
                let first;
                let zeros = [0_u8; MAX_VIDEO_SHARD_BYTES];
                let payload: &[u8] = if shard == 0 {
                    first = first_shard(frame, start_of(frame), flags_of(keyframe, recovery));
                    &first
                } else if shard >= data {
                    &parities[frame as usize][parity_from..][..MAX_VIDEO_SHARD_BYTES]
                } else {
                    &zeros
                };
                let length = if shard + 1 == data {
                    total - usize::from(shard) * MAX_VIDEO_SHARD_BYTES
                } else {
                    MAX_VIDEO_SHARD_BYTES
                };
                update = Some(
                    assembler
                        .push_shard(
                            VideoShardPacket {
                                sequence: Sequence::new(u32::from(shard)),
                                stream_id: stream,
                                frame_id: FrameId::new(frame),
                                config_revision: 1,
                                target_display_time: headset(start_of(frame) + LEAD_NS),
                                flags,
                                payload_total_len: total as u32,
                                shard_bytes: MAX_VIDEO_SHARD_BYTES as u16,
                                data_shards: data,
                                parity_shards: parity,
                                group_size: fec::max_group_size(data, parity),
                                shard_index: shard,
                                payload: &payload[..length],
                            },
                            headset(now),
                        )
                        .expect("valid shard"),
                );
            }
            Event::Request { last_good } => {
                let in_flight = last_keyframe.is_some_and(|(id, at)| {
                    let window = if sent[id as usize].recovery {
                        RECOVERY_IN_FLIGHT_NS
                    } else if matches!(scenario.recovery, Recovery::LastGood(_)) {
                        REQUEST_RETRY_NS
                    } else {
                        IDR_IN_FLIGHT_NS
                    };
                    last_good < id && now - at < window
                });
                match scenario.recovery {
                    Recovery::LastGood(frames) if history.can_recover_from(last_good) => {
                        if !in_flight {
                            recover_from = Some((last_good, frames));
                        }
                    }
                    _ => force_keyframe |= !in_flight,
                }
            }
            Event::DesktopFrame => {
                let limit = brake
                    .limit_bps()
                    .filter(|_| scenario.brake && scenario.desktop == Desktop::Braked);
                let interval = SECOND / limit.map_or(72, |_| 24);
                push(&mut events, now + interval, Event::DesktopFrame);
                desktop_keyframe |= DESKTOP_OPENED_NS
                    .iter()
                    .any(|at| (*at..at + interval).contains(&now));
                if now >= desktop_busy_until {
                    let keyframe = std::mem::take(&mut desktop_keyframe);
                    let (bytes, spread) = match (keyframe, limit) {
                        (true, None) => (DESKTOP_KEYFRAME, 4 * MS),
                        (true, Some(_)) => (DESKTOP_BRAKED_KEYFRAME, 200 * MS),
                        (false, None) => (DESKTOP_FRAME, MS),
                        (false, Some(limit)) => {
                            (DESKTOP_FRAME.min(limit as usize / 5 / 24 / 8), MS)
                        }
                    };
                    let packets = bytes.div_ceil(MAX_VIDEO_SHARD_BYTES) as u64;
                    if keyframe {
                        desktop_busy_until = now + spread;
                    }
                    for packet in 0..packets {
                        let at = now + packet * spread / packets;
                        push(&mut events, at, Event::DesktopPacket { keyframe });
                    }
                }
            }
            Event::DesktopPacket { keyframe } => {
                if down.send(now, MAX_VIDEO_SHARD_BYTES + 100).is_none() {
                    desktop_losses += 1;
                    let wait = if keyframe { 2 } else { 1 } * DESKTOP_REQUEST_NS;
                    push(&mut events, now + wait, Event::DesktopLoss);
                }
            }
            Event::DesktopLoss => {
                // One request for all that was lost together.
                if now >= desktop_asked_at + DESKTOP_REQUEST_NS {
                    desktop_asked_at = now;
                    desktop_keyframe = true;
                }
            }
            Event::Tick => {
                assembler.expire(headset(now)).unwrap();
                push(&mut events, now + TICK_NS, Event::Tick);
            }
            Event::Feedback => {
                feedbacks += 1;
                if let Some(at) = up.send(now, 100) {
                    let report = Event::Report {
                        expected,
                        received,
                        at: now,
                        number: feedbacks,
                    };
                    push(&mut events, at, report);
                }
                push(&mut events, now + FEEDBACK_NS, Event::Feedback);
            }
            Event::Report {
                expected,
                received,
                at,
                number,
            } => {
                let feedback = VideoFeedback {
                    sequence: Sequence::new(number),
                    stream_id: stream,
                    observed_time: headset(at),
                    expected_packets: expected,
                    received_packets: received,
                    packet_shortfall: expected - received,
                    duplicate_packets: 0,
                    reordered_packets: 0,
                    completed_frames: 0,
                    dropped_frames: 0,
                    maximum_sequence_gap: 0,
                };
                let wanted_bps = (scenario.frame_bytes * 8 * scenario.fps as usize) as u32;
                let before = brake.limit_bps();
                brake.observe(feedback, wanted_bps, now);
                if scenario.brake && brake.was_full() {
                    policy.skip(feedback);
                } else {
                    policy.observe(feedback);
                }
                if before.is_some() {
                    braked_until = now;
                }
                if std::env::var_os("TRAZA").is_some() && before != brake.limit_bps() {
                    println!(
                        "{:>6} ms queue {:>3} ms limit {:?}",
                        now / MS,
                        brake.queue_ns() / MS,
                        brake.limit_bps().map(|bps| bps / 1_000_000)
                    );
                }
            }
        }
        if scenario.protection == Protection::Resend {
            assembler.set_nack(NackMode::Map, rtt_ns);
            // At most one frame per turn, like the loop of the headset.
            update = update
                .filter(|update| update.completed.is_some())
                .or_else(|| assembler.take_released(headset(now), true));
            while let Some((frame, shards)) = assembler.poll_nack(headset(now)) {
                if let Some(at) = up.send(now, 100) {
                    for (n, shard) in (0_u64..).zip(shards) {
                        let frame = frame.get();
                        push(&mut events, at + n * 4_000, Event::Resend { frame, shard });
                    }
                }
            }
        }
        let lost_reference = assembler.report().reference_loss_events > losses_before;
        let arriving = assembler.keyframe_arriving();
        if decoder.follow(now, update, lost_reference, arriving) {
            // TCP: a lost request is sent again a little later.
            let mut at = now;
            let arrival = loop {
                match up.send(at, 100) {
                    Some(arrival) => break arrival,
                    None => at += 20 * MS,
                }
            };
            let last_good = decoder.last_good;
            push(&mut events, arrival, Event::Request { last_good });
        }
    }

    decoder.delays.sort_unstable();
    let p95 = decoder.delays.len().saturating_sub(1) * 95 / 100;
    let after = (end - LIMIT_AT_NS) as f64 / 1e9;
    let shown: Vec<u64> = std::iter::once(LIMIT_AT_NS)
        .chain(decoder.shown_at.into_iter().filter(|at| *at > LIMIT_AT_NS))
        .chain([end])
        .collect();
    if std::env::var_os("TRAZA").is_some() {
        for w in shown.windows(2).filter(|w| w[1] - w[0] > 100 * MS) {
            println!("PARADA {} ms durante {} ms", w[0] / MS, (w[1] - w[0]) / MS);
        }
    }
    Outcome {
        shown_per_second: (shown.len() - 2) as f64 / after,
        longest_freeze_ms: shown.windows(2).map(|w| w[1] - w[0]).max().unwrap() / MS,
        freezes: shown.windows(2).filter(|w| w[1] - w[0] > 100 * MS).count(),
        braked_until_ms: braked_until / MS,
        keyframes,
        sent_mbps: bytes_after as f64 * 8.0 / 1e6 / after,
        p95_ms: decoder.delays.get(p95).map_or(0, |ns| ns / MS),
        desktop_losses,
    }
}

fn benchmark(network: &'static str) -> Scenario {
    Scenario {
        network,
        fps: 72,
        frame_bytes: 170_000,
        keyframe_bytes: 1_190_000,
        seconds: 10,
        lost_frame: None,
        seed: 7,
        brake: true,
        protection: Protection::Xor,
        encoder: EncoderModel::Even,
        desktop: Desktop::Closed,
        recovery: Recovery::Keyframe,
    }
}

#[test]
fn a_clean_network_shows_every_frame() {
    let outcome = run(Scenario {
        seconds: 5,
        ..benchmark("limpia")
    });
    assert!(outcome.shown_per_second > 71.0, "{outcome:?}");
    // The periodic one.
    assert_eq!(outcome.keyframes, 1, "{outcome:?}");
}

/// A network narrower than the video recovers from a loss as soon as there is
/// room for the keyframe. It used to stay frozen for good.
#[test]
fn a_lost_frame_on_a_narrow_network_is_a_blink() {
    for keyframe_bytes in [1_190_000, CAPPED_KEYFRAME] {
        let outcome = run(Scenario {
            lost_frame: Some(300),
            keyframe_bytes,
            ..benchmark("ancho-150")
        });
        assert!(outcome.longest_freeze_ms <= 120, "{outcome:?}");
        // The answer to the loss and two periodic ones.
        assert_eq!(outcome.keyframes, 3, "{outcome:?}");
    }
}

/// Half a second to notice and empty the queue, instead of never coming back.
#[test]
fn a_network_narrower_than_the_video_stops_it_once_and_briefly() {
    for (network, longest_ms) in [
        ("ancho-110", 50),
        ("ancho-90", 200),
        ("ancho-60", 700),
        ("ancho-30", 900),
        ("ancho-10", 1_000),
    ] {
        let outcome = run(Scenario {
            keyframe_bytes: CAPPED_KEYFRAME,
            seconds: 12,
            ..benchmark(network)
        });
        assert!(
            outcome.longest_freeze_ms <= longest_ms,
            "{network}: {outcome:?}"
        );
        assert!(outcome.shown_per_second > 60.0, "{network}: {outcome:?}");
    }
}

/// Loss without a queue, or distance, is not a reason to send less.
#[test]
fn the_brake_stays_off_on_a_wide_network() {
    for network in ["limpia", "perdida-1", "rafagas", "lejos", "retraso-60"] {
        let [with, without] = [true, false].map(|brake| {
            run(Scenario {
                brake,
                keyframe_bytes: CAPPED_KEYFRAME,
                ..benchmark(network)
            })
        });
        assert_eq!(with, without, "{network}");
    }
}

/// XOR parity shows 52, 24 and 2 images per second here.
#[test]
fn lost_packets_do_not_stop_the_picture() {
    for network in ["perdida-1", "perdida-2", "perdida-5"] {
        let outcome = run(Scenario {
            protection: Protection::ReedSolomon,
            keyframe_bytes: CAPPED_KEYFRAME,
            ..benchmark(network)
        });
        assert!(
            outcome.shown_per_second > 71.0 && outcome.longest_freeze_ms <= 60,
            "{network}: {outcome:?}"
        );
    }
}

/// A burst longer than the parity needs the resends.
#[test]
fn resends_repair_bursts() {
    let [parity, resend] = [Protection::ReedSolomon, Protection::Resend].map(|protection| {
        run(Scenario {
            protection,
            keyframe_bytes: CAPPED_KEYFRAME,
            ..benchmark("rafagas")
        })
    });
    assert!(resend.shown_per_second > 70.0, "{resend:?}");
    assert!(resend.keyframes < parity.keyframes, "{resend:?} {parity:?}");
}

/// What was on the headset in the test of 2027-01-01.
fn headset_test(seed: u64) -> Scenario {
    Scenario {
        fps: 33,
        frame_bytes: 117_000,
        keyframe_bytes: 242_000,
        seconds: 50,
        seed,
        protection: Protection::ReedSolomon,
        ..benchmark("prueba-20")
    }
}

/// The brake used to go past the limit every few seconds (6 or 7 stops) and
/// took 10 s to let go once the network was back.
#[test]
fn a_network_that_stays_narrow_stops_the_picture_once() {
    for seed in 1..=3 {
        let outcome = run(headset_test(seed));
        assert!(outcome.freezes <= 4, "{outcome:?}");
        assert!(outcome.longest_freeze_ms <= 700, "{outcome:?}");
        assert!(outcome.braked_until_ms <= 33_000 + 4_500, "{outcome:?}");
    }
}

/// The next one that day: a slower game, so bigger frames, and AV1.
fn slow_game_test(seed: u64, encoder: EncoderModel) -> Scenario {
    Scenario {
        fps: 24,
        frame_bytes: 150_000,
        keyframe_bytes: 540_000,
        encoder,
        ..headset_test(seed)
    }
}

/// Keyframes of half a megabyte do not fit in the queue of a narrow network:
/// each one was lost and asked for again (1.6 s here, 3 long stops on the
/// headset).
#[test]
fn keyframes_that_fit_end_the_stop_sooner() {
    for seed in 1..=3 {
        let [slow, narrow] = [EncoderModel::SlowAv1, EncoderModel::NarrowAv1]
            .map(|encoder| run(slow_game_test(seed, encoder)));
        assert!(slow.longest_freeze_ms > 1_500, "{slow:?}");
        assert!(narrow.longest_freeze_ms <= 900, "{narrow:?}");
        assert!(narrow.keyframes < slow.keyframes, "{narrow:?} {slow:?}");
    }
}

/// Opening the desktop window while the network is full stopped the game for
/// good: its keyframes did not fit either and were sent again and again.
#[test]
fn the_desktop_window_does_not_stop_the_game() {
    let [closed, heedless, braked] =
        [Desktop::Closed, Desktop::Heedless, Desktop::Braked].map(|desktop| {
            run(Scenario {
                desktop,
                ..slow_game_test(1, EncoderModel::NarrowAv1)
            })
        });
    assert!(heedless.longest_freeze_ms > 5_000, "{heedless:?}");
    assert!(
        braked.longest_freeze_ms <= closed.longest_freeze_ms + 50,
        "{braked:?} {closed:?}"
    );
    assert!(braked.freezes <= closed.freezes + 1, "{braked:?}");
    assert_eq!(braked.desktop_losses, 0);
}

/// Answering a loss with a frame that predicts from the last good one (and not
/// sending keyframes nobody asked for): shorter stops, hardly any keyframes.
#[test]
fn recovering_from_the_last_good_frame_is_quicker_than_a_keyframe() {
    for seed in 1..=3 {
        let [keyframe, light] = [Recovery::Keyframe, Recovery::LastGood(2)].map(|recovery| {
            run(Scenario {
                recovery,
                ..slow_game_test(seed, EncoderModel::NarrowAv1)
            })
        });
        assert!(
            light.keyframes * 2 < keyframe.keyframes,
            "{light:?} {keyframe:?}"
        );
        assert!(
            light.longest_freeze_ms + 100 < keyframe.longest_freeze_ms,
            "{light:?} {keyframe:?}"
        );
    }
}

#[test]
#[ignore = "prints a table"]
fn recovery_table() {
    let slow = slow_game_test(1, EncoderModel::NarrowAv1);
    let fast = Scenario {
        fps: 38,
        frame_bytes: 98_000,
        keyframe_bytes: 405_000,
        ..slow
    };
    let wide = |network| Scenario {
        protection: Protection::ReedSolomon,
        keyframe_bytes: CAPPED_KEYFRAME,
        ..benchmark(network)
    };
    let cases = [
        ("24 img/s", slow),
        ("38 img/s", fast),
        ("rafagas", wide("rafagas")),
        ("perdida-5", wide("perdida-5")),
        ("lejos", wide("lejos")),
    ];
    for (name, scenario) in cases {
        for recovery in [
            Recovery::Keyframe,
            Recovery::NoPeriodic,
            Recovery::LastGood(2),
        ] {
            for seed in 1..=4 {
                println!(
                    "{name} {recovery:?} {:?}",
                    run(Scenario {
                        recovery,
                        seed,
                        ..scenario
                    })
                );
            }
        }
    }
}

#[test]
#[ignore = "prints"]
fn headset_test_table() {
    for seed in 1..=5 {
        println!("{:?}", run(headset_test(seed)));
    }
    for encoder in [EncoderModel::SlowAv1, EncoderModel::NarrowAv1] {
        for seed in 1..=5 {
            println!("{encoder:?} {:?}", run(slow_game_test(seed, encoder)));
        }
    }
}

#[test]
#[ignore = "prints a table"]
fn table() {
    println!("network       brake parity  shown/s  freeze ms (mean, worst)  keyframes  sent Mbps  p95 ms");
    let networks: Vec<String> = std::env::var("REDES").map_or_else(
        |_| {
            network_lab::link::PROFILES
                .iter()
                .map(|profile| profile.name.to_owned())
                .collect()
        },
        |names| names.split(',').map(str::to_owned).collect(),
    );
    for network in &networks {
        for (brake, protection) in [
            (false, Protection::Xor),
            (true, Protection::Xor),
            (true, Protection::ReedSolomon),
            (true, Protection::Resend),
        ] {
            let runs: Vec<Outcome> = (1..=3)
                .map(|seed| {
                    run(Scenario {
                        seed,
                        brake,
                        protection,
                        keyframe_bytes: CAPPED_KEYFRAME,
                        seconds: 20,
                        ..benchmark(profile(network).expect("profile exists").name)
                    })
                })
                .collect();
            let mean =
                |of: fn(&Outcome) -> f64| runs.iter().map(of).sum::<f64>() / runs.len() as f64;
            println!(
                "{network:<14} {:<3} {:<12} {:>7.1} {:>12.0} {:>6} {:>14.1} {:>10.1} {:>7.0}",
                if brake { "si" } else { "no" },
                format!("{protection:?}"),
                mean(|one| one.shown_per_second),
                mean(|one| one.longest_freeze_ms as f64),
                runs.iter().map(|one| one.longest_freeze_ms).max().unwrap(),
                mean(|one| one.keyframes as f64),
                mean(|one| one.sent_mbps),
                mean(|one| one.p95_ms as f64),
            );
        }
    }
}
