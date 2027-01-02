//! The headset's real frame assembler behind a bad network (N3): is asking
//! again for lost shards as good as sending parity all the time?
//!
//! Everything runs in virtual time, so results repeat exactly. Print the
//! table (about half a minute) with
//! `cargo test -p snail-quest --lib link_sim_tests::table -- --ignored --nocapture`.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::time::{Duration, Instant};

use network_lab::link::{profile, Link};
use snail_core::{ClockDomain, DurationNs, FrameId, Pose, TimestampNs};
use snail_protocol::{
    encode_frame_metadata, fec, FrameFlags, FrameMetadata, Sequence, StreamId, VideoFeedback,
    VideoShardPacket, FRAME_METADATA_LEN, MAX_VIDEO_SHARD_BYTES,
};
use snail_server::{AbrController, Arrival, FecPolicy};
use snail_telemetry::LatencyWindow;

use crate::video::{AssemblerConfig, NackMode, SyntheticAssembler};

const MS: u64 = 1_000_000;
const FRAME_NS: u64 = 1_000 * MS / 72;
/// From leaving the encoder to the display time it is meant for.
const LEAD_NS: u64 = 25 * MS;
const TICK_NS: u64 = 250_000;
const FEEDBACK_NS: u64 = 200 * MS;

#[derive(Clone, Copy, Debug)]
struct Scenario {
    network: &'static str,
    seed: u64,
    frame_bytes: usize,
    frames: u64,
    nack: bool,
    /// Parity floor of 1 % instead of 5 %, trusting the resends. Tried and
    /// rejected: runs of losses break more frames than today, to save 4 %.
    lean_parity: bool,
    bitrate: Bitrate,
}

/// Who chooses the size of the frames.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Bitrate {
    Fixed,
    /// The server's controller, looking at losses alone.
    Losses,
    /// And at how long the frames take to arrive (N2).
    Arrival,
}

#[derive(Clone, Copy, Debug, Default)]
struct Outcome {
    whole: u64,
    /// Times the decoder would have lost its reference.
    breaks: u64,
    sent_mb: f64,
    p50_ms: f64,
    p99_ms: f64,
    /// Missing, or whole after the time they were meant to be shown.
    late: u64,
    mean_mbps: f64,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Event {
    /// Shard (or parity shard, past the data ones) leaves the PC.
    Send {
        frame: u64,
        shard: u16,
        again: bool,
    },
    Arrive {
        frame: u64,
        shard: u16,
        again: bool,
    },
    NackArrive {
        frame: u64,
        count: u8,
        shards: [u16; 4],
    },
    StartFrame {
        frame: u64,
    },
    Tick,
    Feedback,
}

fn headset(ns: u64) -> TimestampNs {
    TimestampNs::new(ClockDomain::Headset, ns)
}

fn run(scenario: Scenario) -> Outcome {
    let network = profile(scenario.network).expect("profile exists");
    let rtt_ns = 2 * network.base_delay_us * 1_000 + network.jitter_us * 1_000;
    let (mut down, mut up) = (
        Link::new(network, scenario.seed),
        Link::new(network, scenario.seed ^ 0x55),
    );
    let stream = StreamId::new(1).unwrap();
    let mut assembler = SyntheticAssembler::new(AssemblerConfig {
        maximum_frame_bytes: 1024 * 1024,
        exact_frame_bytes: None,
        stream_id: stream,
        config_revision: 1,
        initial_frame_id: FrameId::new(1),
        maximum_incomplete_age: DurationNs::new(50 * MS),
        presentation_safety_margin: DurationNs::new(2 * MS),
    })
    .unwrap();
    let mut policy = FecPolicy::new();
    // Only worth trying where an answer comes back in time.
    let parity_cut = if scenario.lean_parity && rtt_ns < 4 * MS {
        fec::MIN_FEC_RATIO_PERMILLE - 10
    } else {
        0
    };

    let bps_of = |bytes: usize| (bytes * 8 * 72) as u32;
    let mut abr = AbrController::for_initial_bitrate(bps_of(scenario.frame_bytes), true);
    let mut reassembly = LatencyWindow::default();
    let epoch = Instant::now();
    let mut bytes_sum = 0_u64;
    let mut size_of = vec![0_usize; scenario.frames as usize + 1];
    let shards_of = |total: usize| total.div_ceil(MAX_VIDEO_SHARD_BYTES) as u16;
    let start_of = |frame: u64| 5 * MS + (frame - 1) * FRAME_NS;
    let logical = |frame: u64, total: usize| {
        let mut bytes = vec![(frame % 251) as u8; total];
        let metadata = FrameMetadata {
            frame_id: FrameId::new(frame),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, start_of(frame)),
            target_display_time: headset(start_of(frame) + LEAD_NS),
            render_pose_time: headset(1),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags: FrameFlags::REFERENCE_FRAME,
        };
        encode_frame_metadata(metadata, &mut bytes[..FRAME_METADATA_LEN]).unwrap();
        bytes
    };
    let mut current = (0, Vec::new());
    let mut parity_of = vec![0_u16; scenario.frames as usize + 1];
    let mut resent = vec![false; scenario.frames as usize + 1];
    let mut latencies = Vec::new();
    // `VideoFeedback` counts unique shards, resent ones included.
    let (mut expected, mut lost, mut feedbacks) = (0_u64, 0_u64, 0_u32);
    let mut unresolved = std::collections::HashSet::new();

    let mut events = BinaryHeap::new();
    let mut order = 0_u64;
    let push = |events: &mut BinaryHeap<_>, order: &mut u64, at: u64, event: Event| {
        *order += 1;
        events.push(Reverse((at, *order, event)));
    };
    for frame in 1..=scenario.frames {
        push(
            &mut events,
            &mut order,
            start_of(frame),
            Event::StartFrame { frame },
        );
    }
    let end = start_of(scenario.frames) + 100 * MS;
    push(&mut events, &mut order, 0, Event::Tick);
    push(&mut events, &mut order, FEEDBACK_NS, Event::Feedback);

    while let Some(Reverse((now, _, event))) = events.pop() {
        match event {
            Event::StartFrame { frame } => {
                let bytes = if scenario.bitrate == Bitrate::Fixed {
                    scenario.frame_bytes
                } else {
                    abr.current_bitrate_bps() as usize / 8 / 72
                };
                let total = FRAME_METADATA_LEN + bytes;
                let data_shards = shards_of(total);
                let parity =
                    fec::parity_count_for(data_shards, policy.ratio_permille() - parity_cut);
                parity_of[frame as usize] = parity;
                size_of[frame as usize] = total;
                bytes_sum += total as u64;
                let count = data_shards + parity;
                // As the server's pacer: batches of 8 over at most 2 ms.
                let batches = u64::from((count - 1) / 8).max(1);
                let gap = (2 * MS / batches).min(350_000);
                for shard in 0..count {
                    let at = now + u64::from(shard / 8) * gap + u64::from(shard % 8) * 2_000;
                    push(
                        &mut events,
                        &mut order,
                        at,
                        Event::Send {
                            frame,
                            shard,
                            again: false,
                        },
                    );
                }
            }
            Event::Send {
                frame,
                shard,
                again,
            } => {
                if !again {
                    expected += 1;
                }
                match down.send(now, MAX_VIDEO_SHARD_BYTES + 100) {
                    Some(at) => push(
                        &mut events,
                        &mut order,
                        at,
                        Event::Arrive {
                            frame,
                            shard,
                            again,
                        },
                    ),
                    None if !again => {
                        lost += 1;
                        unresolved.insert((frame, shard));
                    }
                    None => {}
                }
            }
            Event::NackArrive {
                frame,
                count,
                shards,
            } => {
                if !std::mem::replace(&mut resent[frame as usize], true) {
                    for (index, shard) in shards[..usize::from(count)].iter().enumerate() {
                        push(
                            &mut events,
                            &mut order,
                            now + index as u64 * 2_000,
                            Event::Send {
                                frame,
                                shard: *shard,
                                again: true,
                            },
                        );
                    }
                }
            }
            Event::Arrive {
                frame,
                shard,
                again,
            } => {
                if again && unresolved.remove(&(frame, shard)) {
                    lost -= 1;
                }
                let total = size_of[frame as usize];
                let data_shards = shards_of(total);
                if current.0 != frame {
                    current = (frame, logical(frame, total));
                }
                let bytes = &current.1;
                let parity = parity_of[frame as usize];
                let slice = |index: u16| {
                    let from = usize::from(index) * MAX_VIDEO_SHARD_BYTES;
                    &bytes[from..(from + MAX_VIDEO_SHARD_BYTES).min(bytes.len())]
                };
                let mut xor = [0_u8; MAX_VIDEO_SHARD_BYTES];
                let payload = if shard < data_shards {
                    slice(shard)
                } else {
                    for index in (shard - data_shards..data_shards).step_by(usize::from(parity)) {
                        fec::xor_into(&mut xor, slice(index));
                    }
                    &xor[..]
                };
                let update = assembler
                    .push_shard(
                        VideoShardPacket {
                            sequence: Sequence::new(u32::from(shard)),
                            stream_id: stream,
                            frame_id: FrameId::new(frame),
                            config_revision: 1,
                            target_display_time: headset(start_of(frame) + LEAD_NS),
                            flags: FrameFlags::REFERENCE_FRAME,
                            payload_total_len: total as u32,
                            shard_bytes: MAX_VIDEO_SHARD_BYTES as u16,
                            data_shards,
                            parity_shards: parity,
                            group_size: fec::max_group_size(data_shards, parity),
                            shard_index: shard,
                            payload,
                        },
                        headset(now),
                    )
                    .expect("valid shard");
                if let Some(ns) = update.reassembly_ns {
                    reassembly.observe(ns as i64);
                }
                if let Some(done) = update.completed {
                    let id = done.metadata.frame_id.get();
                    assert_eq!(done.bytes.last(), Some(&((id % 251) as u8)));
                    latencies.push(now - start_of(id));
                }
            }
            Event::Tick => {
                assembler.expire(headset(now)).unwrap();
                if now < end {
                    push(&mut events, &mut order, now + TICK_NS, Event::Tick);
                }
            }
            Event::Feedback => {
                feedbacks += 1;
                let feedback = VideoFeedback {
                    sequence: Sequence::new(feedbacks),
                    stream_id: stream,
                    observed_time: headset(now),
                    expected_packets: expected,
                    received_packets: expected - lost,
                    packet_shortfall: lost,
                    duplicate_packets: 0,
                    reordered_packets: 0,
                    completed_frames: 0,
                    dropped_frames: assembler.report().reference_loss_events,
                    maximum_sequence_gap: 0,
                };
                policy.observe(feedback);
                let clock = epoch + Duration::from_nanos(now);
                if scenario.bitrate == Bitrate::Arrival {
                    if let Some(summary) = reassembly.summary() {
                        abr.observe_arrival(
                            Arrival {
                                reassembly: summary,
                                frame_interval_ns: FRAME_NS,
                                sent_bps: abr.current_bitrate_bps(),
                            },
                            clock,
                        );
                    }
                }
                abr.observe(feedback, clock);
                if now < end {
                    push(&mut events, &mut order, now + FEEDBACK_NS, Event::Feedback);
                }
            }
        }
        if scenario.nack && matches!(event, Event::Tick | Event::Arrive { .. }) {
            assembler.set_nack(NackMode::List, rtt_ns);
            while let Some(update) = assembler.take_released(headset(now), true) {
                if let Some(ns) = update.reassembly_ns {
                    reassembly.observe(ns as i64);
                }
                if let Some(done) = update.completed {
                    latencies.push(now - start_of(done.metadata.frame_id.get()));
                }
            }
            while let Some((frame, asked)) = assembler.poll_nack(headset(now)) {
                let mut shards = [0; 4];
                shards[..asked.len()].copy_from_slice(&asked);
                let count = asked.len() as u8;
                if let Some(at) = up.send(now, 60) {
                    push(
                        &mut events,
                        &mut order,
                        at,
                        Event::NackArrive {
                            frame: frame.get(),
                            count,
                            shards,
                        },
                    );
                }
            }
        }
    }

    latencies.sort_unstable();
    let at = |percent: usize| latencies[(latencies.len() - 1) * percent / 100] as f64 / 1e6;
    Outcome {
        whole: latencies.len() as u64,
        breaks: assembler.report().reference_loss_events,
        sent_mb: down.report().sent_bytes as f64 / 1e6,
        p50_ms: at(50),
        p99_ms: at(99),
        late: scenario.frames
            - latencies
                .iter()
                .filter(|&&latency| latency <= LEAD_NS)
                .count() as u64,
        mean_mbps: bytes_sum as f64 * 8.0 * 72.0 / scenario.frames as f64 / 1e6,
    }
}

#[test]
fn resending_saves_frames_that_parity_loses_and_costs_nothing_when_clean() {
    let try_one = |network, nack| {
        run(Scenario {
            network,
            seed: 7,
            frame_bytes: 85_000,
            frames: 288,
            nack,
            lean_parity: false,
            bitrate: Bitrate::Fixed,
        })
    };
    let (parity, resend) = (try_one("perdida-1", false), try_one("perdida-1", true));
    assert!(parity.breaks >= 3, "{parity:?}");
    assert_eq!((resend.whole, resend.breaks), (288, 0), "{resend:?}");
    let (parity, resend) = (try_one("limpia", false), try_one("limpia", true));
    assert_eq!((parity.whole, resend.whole), (288, 288));
    assert_eq!(parity.p99_ms, resend.p99_ms);
    assert_eq!(parity.sent_mb, resend.sent_mb);
}

#[test]
fn watching_arrivals_cuts_the_late_frames_when_the_network_fills_up() {
    let try_one = |network, bitrate| {
        run(Scenario {
            network,
            seed: 7,
            frame_bytes: 95_000,
            frames: 1_440,
            nack: false,
            lean_parity: false,
            bitrate,
        })
    };
    let losses = try_one("congestion", Bitrate::Losses);
    let arrival = try_one("congestion", Bitrate::Arrival);
    assert!(losses.late > 100, "{losses:?}");
    assert!(arrival.late * 3 < losses.late * 2, "{losses:?} {arrival:?}");
    let clean = try_one("limpia", Bitrate::Arrival);
    assert_eq!((clean.late, clean.mean_mbps.round()), (0, 55.0));
}

#[test]
#[ignore = "prints a table; takes half a minute"]
fn table() {
    const FRAMES: u64 = 1_440;
    println!("network     kB  mode               whole/{FRAMES} breaks sent_MB  p50   p99 ms");
    for network in ["limpia", "perdida-1", "rafagas", "lejos", "congestion"] {
        for frame_bytes in [85_000, 165_000] {
            for (name, nack, lean_parity) in [
                ("parity (today)", false, false),
                ("parity + resend", true, false),
                ("resend, lean", true, true),
            ] {
                let mut sum = Outcome::default();
                for seed in [7, 8, 9] {
                    let one = run(Scenario {
                        network,
                        seed,
                        frame_bytes,
                        frames: FRAMES / 3,
                        nack,
                        lean_parity,
                        bitrate: Bitrate::Fixed,
                    });
                    sum.whole += one.whole;
                    sum.breaks += one.breaks;
                    sum.sent_mb += one.sent_mb;
                    sum.p50_ms += one.p50_ms / 3.0;
                    sum.p99_ms += one.p99_ms / 3.0;
                }
                println!(
                    "{network:<11} {:<3} {name:<18} {:>5}      {:>4}  {:>6.1} {:>5.2} {:>5.2}",
                    frame_bytes / 1_000,
                    sum.whole,
                    sum.breaks,
                    sum.sent_mb,
                    sum.p50_ms,
                    sum.p99_ms
                );
            }
        }
    }
}

#[test]
#[ignore = "prints a table; takes half a minute"]
fn bitrate_table() {
    const FRAMES: u64 = 2_160;
    println!("network     Mbps control   late/{FRAMES} breaks  mean_Mbps   p50    p99 ms");
    for (network, frame_bytes) in [
        ("limpia", 95_000),
        ("perdida-1", 95_000),
        ("rafagas", 95_000),
        ("lejos", 95_000),
        ("congestion", 60_000),
        ("congestion", 95_000),
        ("congestion", 170_000),
    ] {
        for bitrate in [Bitrate::Fixed, Bitrate::Losses, Bitrate::Arrival] {
            let one = run(Scenario {
                network,
                seed: 7,
                frame_bytes,
                frames: FRAMES,
                nack: false,
                lean_parity: false,
                bitrate,
            });
            println!(
                "{network:<11} {:<4} {:<8} {:>6}       {:>5}  {:>7.1} {:>7.2} {:>7.2}",
                frame_bytes * 8 * 72 / 1_000_000,
                format!("{bitrate:?}"),
                one.late,
                one.breaks,
                one.mean_mbps,
                one.p50_ms,
                one.p99_ms
            );
        }
    }
}
