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
    encode_frame_metadata, fec, FrameFlags, FrameMetadata, Sequence, StreamId, VideoFeedback,
    VideoShardPacket, FRAME_METADATA_LEN, MAX_VIDEO_SHARD_BYTES,
};
use snail_server::FecPolicy;

use crate::video::{AssemblerConfig, AssemblyUpdate, SyntheticAssembler, MAX_PCVR_FRAME_BYTES};

const MS: u64 = 1_000_000;
const SECOND: u64 = 1_000 * MS;
const FRAME_NS: u64 = SECOND / 72;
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
const MAXIMUM_INCOMPLETE_AGE_NS: u64 = 50 * MS;

#[derive(Clone, Copy, Debug)]
struct Scenario {
    network: &'static str,
    frame_bytes: usize,
    keyframe_bytes: usize,
    seconds: u64,
    /// Drops this frame whole, to see whether the picture comes back.
    lost_frame: Option<u64>,
    seed: u64,
}

/// Everything after [`LIMIT_AT_NS`].
#[derive(Clone, Copy, Debug)]
struct Outcome {
    shown_per_second: f64,
    longest_freeze_ms: u64,
    keyframes: u64,
    sent_mbps: f64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Event {
    StartFrame(u64),
    Send { frame: u64, shard: u16 },
    Arrive { frame: u64, shard: u16 },
    Request { last_good: u64 },
    Tick,
    Feedback,
}

#[derive(Clone, Copy, Debug, Default)]
struct Sent {
    keyframe: bool,
    total: usize,
    data: u16,
    parity: u16,
}

/// The reference chain as the network thread of the headset follows it.
#[derive(Debug, Default)]
struct Decoder {
    awaiting_keyframe: bool,
    outstanding: bool,
    requested_at: u64,
    last_completed: u64,
    last_good: u64,
    shown_at: Vec<u64>,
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
            let keyframe = frame.metadata.flags.contains(FrameFlags::KEYFRAME);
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
            }
        }
        let retry =
            self.outstanding && now - self.requested_at >= REQUEST_RETRY_NS && !keyframe_arriving;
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

fn start_of(frame: u64) -> u64 {
    5 * MS + (frame - 1) * FRAME_NS
}

fn run(scenario: Scenario) -> Outcome {
    let network = profile(scenario.network).expect("profile exists");
    let (mut down, mut up) = (
        Link::new(network, scenario.seed),
        Link::new(network, scenario.seed ^ 0x55),
    );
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
    let mut policy = FecPolicy::new();
    let frames = scenario.seconds * 72;
    let end = start_of(frames);
    let mut sent = vec![Sent::default(); frames as usize + 1];
    let mut decoder = Decoder::default();
    let mut force_keyframe = true;
    let mut last_keyframe: Option<(u64, u64)> = None;
    let (mut expected, mut lost, mut feedbacks) = (0_u64, 0_u64, 0_u32);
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
    push(&mut events, FEEDBACK_NS, Event::Feedback);

    while let Some(Reverse((now, _, event))) = events.pop() {
        if now > end {
            break;
        }
        let losses_before = assembler.report().reference_loss_events;
        let mut update = None;
        match event {
            Event::StartFrame(frame) => {
                let keyframe = std::mem::take(&mut force_keyframe);
                let total = FRAME_METADATA_LEN
                    + if keyframe {
                        last_keyframe = Some((frame, now));
                        scenario.keyframe_bytes
                    } else {
                        scenario.frame_bytes
                    };
                let data = total.div_ceil(MAX_VIDEO_SHARD_BYTES) as u16;
                let parity = fec::parity_count_for(data, policy.ratio_permille());
                sent[frame as usize] = Sent {
                    keyframe,
                    total,
                    data,
                    parity,
                };
                if now >= LIMIT_AT_NS {
                    keyframes += u64::from(keyframe);
                    bytes_after += total as u64;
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
            Event::Send { frame, shard } => {
                expected += 1;
                let arrival = down
                    .send(now, MAX_VIDEO_SHARD_BYTES + 100)
                    .filter(|_| scenario.lost_frame != Some(frame));
                match arrival {
                    Some(at) => push(&mut events, at, Event::Arrive { frame, shard }),
                    None => lost += 1,
                }
            }
            Event::Arrive { frame, shard } => {
                let Sent {
                    keyframe,
                    total,
                    data,
                    parity,
                } = sent[frame as usize];
                let flags = if keyframe {
                    FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME)
                } else {
                    FrameFlags::REFERENCE_FRAME
                };
                // Zeros past the metadata, so parity group 0 repeats shard 0.
                let mut payload = [0_u8; MAX_VIDEO_SHARD_BYTES];
                if shard == 0 || shard == data {
                    let metadata = FrameMetadata {
                        frame_id: FrameId::new(frame),
                        config_revision: 1,
                        source_time: TimestampNs::new(ClockDomain::Pc, start_of(frame)),
                        target_display_time: headset(start_of(frame) + LEAD_NS),
                        render_pose_time: headset(1),
                        render_pose: Pose::IDENTITY,
                        reference_space_generation: 1,
                        flags,
                    };
                    encode_frame_metadata(metadata, &mut payload[..FRAME_METADATA_LEN]).unwrap();
                }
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
                let in_flight = last_keyframe
                    .is_some_and(|(id, at)| last_good < id && now - at < IDR_IN_FLIGHT_NS);
                force_keyframe |= !in_flight;
            }
            Event::Tick => {
                assembler.expire(headset(now)).unwrap();
                push(&mut events, now + TICK_NS, Event::Tick);
            }
            Event::Feedback => {
                feedbacks += 1;
                policy.observe(VideoFeedback {
                    sequence: Sequence::new(feedbacks),
                    stream_id: stream,
                    observed_time: headset(now),
                    expected_packets: expected,
                    received_packets: expected - lost,
                    packet_shortfall: lost,
                    duplicate_packets: 0,
                    reordered_packets: 0,
                    completed_frames: 0,
                    dropped_frames: 0,
                    maximum_sequence_gap: 0,
                });
                push(&mut events, now + FEEDBACK_NS, Event::Feedback);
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

    let after = (end - LIMIT_AT_NS) as f64 / 1e9;
    let shown: Vec<u64> = std::iter::once(LIMIT_AT_NS)
        .chain(decoder.shown_at.into_iter().filter(|at| *at > LIMIT_AT_NS))
        .chain([end])
        .collect();
    Outcome {
        shown_per_second: (shown.len() - 2) as f64 / after,
        longest_freeze_ms: shown.windows(2).map(|w| w[1] - w[0]).max().unwrap() / MS,
        keyframes,
        sent_mbps: bytes_after as f64 * 8.0 / 1e6 / after,
    }
}

fn benchmark(network: &'static str) -> Scenario {
    Scenario {
        network,
        frame_bytes: 170_000,
        keyframe_bytes: 1_190_000,
        seconds: 10,
        lost_frame: None,
        seed: 7,
    }
}

#[test]
fn a_clean_network_shows_every_frame() {
    let outcome = run(Scenario {
        seconds: 5,
        ..benchmark("limpia")
    });
    assert!(outcome.shown_per_second > 71.0, "{outcome:?}");
    assert_eq!(outcome.keyframes, 0, "{outcome:?}");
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
        assert_eq!(outcome.keyframes, 1, "{outcome:?}");
    }
}

#[test]
#[ignore = "prints a table"]
fn table() {
    println!("network     kB   lost   shown/s  freeze ms (mean)  keyframes  sent Mbps");
    for network in ["perdida-1", "rafagas", "ancho-150", "ancho-110", "ancho-60"] {
        for (keyframe_bytes, lost_frame) in [
            (1_190_000, None),
            (CAPPED_KEYFRAME, None),
            (1_190_000, Some(300)),
            (CAPPED_KEYFRAME, Some(300)),
        ] {
            let runs: Vec<Outcome> = (1..=6)
                .map(|seed| {
                    run(Scenario {
                        lost_frame,
                        keyframe_bytes,
                        seed,
                        ..benchmark(network)
                    })
                })
                .collect();
            let mean =
                |of: fn(&Outcome) -> f64| runs.iter().map(of).sum::<f64>() / runs.len() as f64;
            println!(
                "{network:<11} {:<4} {:<5} {:>8.1} {:>17.0} {:>10.1} {:>10.1}",
                keyframe_bytes / 1_000,
                lost_frame.is_some(),
                mean(|one| one.shown_per_second),
                mean(|one| one.longest_freeze_ms as f64),
                mean(|one| one.keyframes as f64),
                mean(|one| one.sent_mbps),
            );
        }
    }
}
