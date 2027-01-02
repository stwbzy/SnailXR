//! Emergency brake: sends less as soon as the network cannot carry the video.
//!
//! A full network queues packets before it drops them, and once the queue is
//! full no frame arrives whole any more. The server knows when it sent each
//! packet and the headset says how far it has received (`VideoFeedback`): the
//! age of the oldest packet still missing is the time spent in the queue.
//!
//! The brake works with the automatic bitrate on or off. It never changes the
//! bitrate that was asked for, only limits the encoder below it, and lets go by
//! itself. Loss alone does not count: sending less does not cure a bad radio.
//! Times are nanoseconds of any steady clock.

use std::collections::VecDeque;

use snail_protocol::VideoFeedback;

const MS: u64 = 1_000_000;
/// Queue that means trouble if it lasts two reports, and at once.
const QUEUE_HIGH_NS: u64 = 45 * MS;
const QUEUE_VERY_HIGH_NS: u64 = 90 * MS;
/// The queue counts as empty below this.
const QUEUE_LOW_NS: u64 = 20 * MS;
/// Packets in flight that one report cannot be wrong about.
const MIN_BACKLOG: u64 = 16;
/// Share of what arrives that is sent while the queue empties, and after.
const DRAIN_SHARE: f32 = 0.5;
const CRUISE_SHARE: f32 = 0.7;
/// The network is measured again during this much of the draining.
const MEASURE_NS: u64 = 450 * MS;
/// After this much, a delay with no more arriving than is sent is no queue:
/// the way got longer.
const DRAIN_CHECK_NS: u64 = 800 * MS;
const NO_QUEUE_SHARE: f32 = 0.75;
/// The shortest delay of this long is the trip without a queue.
const BASE_WINDOW_NS: u64 = 10_000 * MS;
/// Growth each report, and how close to the last limit it goes freely.
const GROWTH: f32 = 1.06;
const KNOWN_SHARE: f32 = 0.85;
/// On a narrow network many reports catch a frame halfway. This many in a row
/// without one mean it is wide again, and the limit goes up at once. It takes
/// twice as many each time the network gets full again soon after.
const CLEAR_REPORTS: u8 = 10;
const MOST_CLEAR_REPORTS: u8 = 80;
const CLEAR_NS: u64 = 5 * MS;
const CLEAR_BACKLOG: u64 = 4;
/// Without that sign, wait before trying past the last limit; doubles each
/// time that fails.
const FIRST_PROBE_NS: u64 = 4_000 * MS;
const LAST_PROBE_NS: u64 = 30_000 * MS;
/// Otherwise one step at a time: after each the encoder makes frames
/// too big for a while, which would look like a full network.
const STEP_NS: u64 = 600 * MS;
/// A single report with this queue ends the try.
const QUEUE_PROBE_NS: u64 = 30 * MS;
/// Well past the last limit without a queue the network is another one.
const NEW_NETWORK_SHARE: f32 = 1.25;
const FAST_GROWTH: f32 = 1.15;
/// After this long without a full network the next one starts afresh.
const FORGET_NS: u64 = 30_000 * MS;
const MIN_LIMIT_BPS: f32 = 5_000_000.0;
/// Reports the delivered rate is the best of, so one short cut does not count.
const DELIVERED_REPORTS: usize = 2;
const MAX_FRAMES: usize = 512;

#[derive(Clone, Copy, Debug)]
struct SentFrame {
    at_ns: u64,
    /// Packets of the stream sent up to the end of this frame.
    packets: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Off {
        since_ns: u64,
    },
    /// Well below what arrives, until the queue is empty.
    Drain {
        since_ns: u64,
    },
    /// Growing back.
    Cruise,
}

/// `SNAILXR_LINK_BRAKE=off` never goes below the bitrate asked for.
pub(crate) fn enabled_from_env() -> bool {
    !matches!(
        std::env::var("SNAILXR_LINK_BRAKE")
            .as_deref()
            .map(str::trim),
        Ok("0" | "off" | "false" | "no")
    )
}

/// One change of the limit, for the log.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrakeEvent {
    On { limit_bps: u32, queue_ms: u32 },
    Off,
}

#[derive(Clone, Debug)]
pub struct LinkBrake {
    stream: Option<u32>,
    frames: VecDeque<SentFrame>,
    packets: u64,
    video_bytes: u64,
    /// Both of them at the last report.
    reported: (u64, u64),
    last: Option<VideoFeedback>,
    /// Packets its count never includes: those lost before the first it saw.
    unseen: u64,
    /// Packets a second, parity included, as all that follows: parity changes
    /// with the loss, and what it takes the video cannot have.
    delivered: [f32; DELIVERED_REPORTS],
    /// Encoded video in each packet, parity left out, in bits.
    video_bits: f32,
    /// Shortest delays of the current and the previous half window.
    base: [u64; 2],
    base_since_ns: u64,
    high_reports: u8,
    clear_reports: u8,
    clear_needed: u8,
    /// Went up because of them since the network was last full.
    opened: bool,
    queue_ns: u64,
    queued: bool,
    phase: Phase,
    limit: f32,
    /// Where the network was last found full.
    ceiling: f32,
    probe_wait_ns: u64,
    probe_at_ns: u64,
    stepped_at_ns: u64,
}

impl Default for LinkBrake {
    fn default() -> Self {
        Self {
            stream: None,
            frames: VecDeque::new(),
            packets: 0,
            video_bytes: 0,
            reported: (0, 0),
            last: None,
            unseen: u64::MAX,
            delivered: [0.0; DELIVERED_REPORTS],
            video_bits: 0.0,
            base: [u64::MAX; 2],
            base_since_ns: 0,
            high_reports: 0,
            clear_reports: 0,
            clear_needed: CLEAR_REPORTS,
            opened: false,
            queue_ns: 0,
            queued: false,
            phase: Phase::Off { since_ns: 0 },
            limit: 0.0,
            ceiling: f32::INFINITY,
            probe_wait_ns: FIRST_PROBE_NS,
            probe_at_ns: 0,
            stepped_at_ns: 0,
        }
    }
}

impl LinkBrake {
    /// Most the encoder may use, if the brake is on.
    pub fn limit_bps(&self) -> Option<u32> {
        (!matches!(self.phase, Phase::Off { .. })).then(|| self.video_bps(self.limit))
    }

    fn video_bps(&self, packets: f32) -> u32 {
        (packets * self.video_bits).max(MIN_LIMIT_BPS) as u32
    }

    /// Time packets spend in the queue of the network, at the last report.
    pub fn queue_ns(&self) -> u64 {
        self.queue_ns
    }

    /// The network had a queue at one of the last two reports: what was lost
    /// in between did not fit.
    pub fn was_full(&self) -> bool {
        self.queued
    }

    /// A frame of `stream` left in `packets` packets, parity included.
    pub fn sent(&mut self, stream: u32, packets: u64, video_bytes: usize, now_ns: u64) {
        if self.stream != Some(stream) {
            // The counts of the headset start again; the network is the same.
            self.stream = Some(stream);
            self.frames.clear();
            (self.packets, self.video_bytes, self.unseen) = (0, 0, u64::MAX);
            self.reported = (0, 0);
            self.last = None;
        }
        self.packets += packets;
        self.video_bytes += video_bytes as u64;
        if self.frames.len() == MAX_FRAMES {
            self.frames.pop_front();
        }
        self.frames.push_back(SentFrame {
            at_ns: now_ns,
            packets: self.packets,
        });
    }

    /// Takes one report of the headset. `wanted_bps` is the bitrate asked for.
    pub fn observe(
        &mut self,
        feedback: VideoFeedback,
        wanted_bps: u32,
        now_ns: u64,
    ) -> Option<BrakeEvent> {
        if self.stream != Some(feedback.stream_id.get()) {
            return None;
        }
        self.unseen = self
            .unseen
            .min(self.packets.saturating_sub(feedback.expected_packets));
        let last = self.last.replace(feedback)?;
        let elapsed_ns = feedback
            .observed_time
            .as_nanos()
            .saturating_sub(last.observed_time.as_nanos());
        if elapsed_ns == 0 || feedback.expected_packets < last.expected_packets {
            return None;
        }
        let waiting_ns = self.oldest_missing_ns(feedback.expected_packets, CLEAR_BACKLOG, now_ns);
        let delay_ns = self.oldest_missing_ns(feedback.expected_packets, MIN_BACKLOG, now_ns);
        self.learn_base(delay_ns, now_ns);
        self.clear_reports = if waiting_ns < self.base_ns() + CLEAR_NS {
            self.clear_reports.saturating_add(1)
        } else {
            0
        };

        let received = feedback
            .received_packets
            .saturating_sub(last.received_packets);
        self.delivered.rotate_right(1);
        self.delivered[0] = received as f32 * 1e9 / elapsed_ns as f32;
        // Only the packets since the last report: parity follows the loss.
        let (packets, video_bytes) = self.reported;
        if self.packets > packets {
            let bits =
                (self.video_bytes - video_bytes) as f32 * 8.0 / (self.packets - packets) as f32;
            self.video_bits = if self.video_bits > 0.0 {
                (self.video_bits + bits) / 2.0
            } else {
                bits
            };
        }
        self.reported = (self.packets, self.video_bytes);
        if self.video_bits <= 0.0 {
            return None;
        }

        let queued_before = self.queue_ns >= QUEUE_LOW_NS;
        self.queue_ns = delay_ns.saturating_sub(self.base_ns());
        self.queued = queued_before || self.queue_ns >= QUEUE_LOW_NS;
        if self.queue_ns >= QUEUE_HIGH_NS {
            self.high_reports = self.high_reports.saturating_add(1);
        } else {
            self.high_reports = 0;
        }
        let full = self.high_reports >= 2 || self.queue_ns >= QUEUE_VERY_HIGH_NS;
        let wanted = wanted_bps as f32 / self.video_bits;
        self.step(full, queued_before, wanted, now_ns)
    }

    fn step(
        &mut self,
        full: bool,
        queued_before: bool,
        wanted: f32,
        now_ns: u64,
    ) -> Option<BrakeEvent> {
        let least = MIN_LIMIT_BPS / self.video_bits;
        let arrives = self.delivered.iter().copied().fold(0.0, f32::max);
        match self.phase {
            Phase::Off { .. } | Phase::Cruise if full => {
                let was_off = matches!(self.phase, Phase::Off { .. });
                let before = if was_off { wanted } else { self.limit };
                self.ceiling = arrives.min(before);
                self.phase = Phase::Drain { since_ns: now_ns };
                self.limit = (self.ceiling * DRAIN_SHARE).max(least);
                self.wait_longer(now_ns);
                return was_off.then_some(BrakeEvent::On {
                    limit_bps: self.video_bps(self.limit),
                    queue_ms: (self.queue_ns / MS) as u32,
                });
            }
            Phase::Off { since_ns } => {
                if now_ns.saturating_sub(since_ns) >= FORGET_NS {
                    self.probe_wait_ns = FIRST_PROBE_NS;
                    self.clear_needed = CLEAR_REPORTS;
                    self.opened = false;
                    self.probe_at_ns = 0;
                }
            }
            Phase::Drain { since_ns } => {
                let drained_ns = now_ns.saturating_sub(since_ns);
                // A real queue keeps delivering all the network can carry.
                let longer_way = drained_ns >= DRAIN_CHECK_NS
                    && self.delivered[0] < self.ceiling * NO_QUEUE_SHARE;
                if self.queue_ns >= QUEUE_LOW_NS && !longer_way {
                    if drained_ns <= MEASURE_NS {
                        // The first measure may hold frames of a better network.
                        self.ceiling = self.ceiling.min(arrives);
                        self.limit = (self.ceiling * DRAIN_SHARE).max(least);
                    }
                    return None;
                }
                if longer_way {
                    let delay_ns = self.queue_ns.saturating_add(self.base_ns());
                    self.base = [delay_ns; 2];
                    self.base_since_ns = now_ns;
                    self.queue_ns = 0;
                }
                self.high_reports = 0;
                self.phase = Phase::Cruise;
                self.stepped_at_ns = now_ns;
                self.limit = (self.ceiling * CRUISE_SHARE).max(least);
                self.probe_at_ns = now_ns + self.probe_wait_ns;
            }
            Phase::Cruise => {
                let known = (self.ceiling * KNOWN_SHARE).max(least);
                if self.queue_ns >= QUEUE_LOW_NS {
                    // Too far: back to what fitted, before anything is lost.
                    if self.limit > known && (queued_before || self.queue_ns >= QUEUE_PROBE_NS) {
                        self.wait_longer(now_ns);
                        let fitted = self.limit / (GROWTH * GROWTH);
                        self.ceiling = if queued_before {
                            fitted.max(self.delivered[0].min(self.limit))
                        } else {
                            fitted
                        };
                        self.limit = (self.ceiling * CRUISE_SHARE).max(least);
                        self.probe_at_ns = now_ns + self.probe_wait_ns;
                    }
                    return None;
                }
                let clear = self.clear_reports >= self.clear_needed;
                self.opened |= clear;
                if clear || self.limit >= self.ceiling * NEW_NETWORK_SHARE {
                    self.limit *= FAST_GROWTH;
                } else if (self.limit * GROWTH <= known || now_ns >= self.probe_at_ns)
                    && now_ns.saturating_sub(self.stepped_at_ns) >= STEP_NS
                {
                    self.limit *= GROWTH;
                    self.stepped_at_ns = now_ns;
                }
                if self.limit >= wanted {
                    self.phase = Phase::Off { since_ns: now_ns };
                    self.ceiling = f32::INFINITY;
                    return Some(BrakeEvent::Off);
                }
            }
        }
        None
    }

    /// The last try past the limit failed.
    fn wait_longer(&mut self, now_ns: u64) {
        if std::mem::take(&mut self.opened) {
            self.clear_needed = (self.clear_needed * 2).min(MOST_CLEAR_REPORTS);
        }
        if self.probe_at_ns > 0 && now_ns >= self.probe_at_ns {
            self.probe_wait_ns = (self.probe_wait_ns * 2).min(LAST_PROBE_NS);
        }
    }

    /// Age of the oldest packet sent that the headset has not seen pass.
    fn oldest_missing_ns(&mut self, expected: u64, backlog: u64, now_ns: u64) -> u64 {
        let seen = expected + self.unseen;
        while self.frames.front().is_some_and(|f| f.packets <= seen) {
            self.frames.pop_front();
        }
        if self.packets.saturating_sub(seen) < backlog {
            return 0;
        }
        self.frames
            .front()
            .map_or(0, |frame| now_ns.saturating_sub(frame.at_ns))
    }

    fn base_ns(&self) -> u64 {
        self.base[0].min(self.base[1])
    }

    fn learn_base(&mut self, delay_ns: u64, now_ns: u64) {
        if now_ns.saturating_sub(self.base_since_ns) >= BASE_WINDOW_NS / 2 {
            self.base = [delay_ns, self.base[0]];
            self.base_since_ns = now_ns;
        }
        self.base[0] = self.base[0].min(delay_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::{ClockDomain, TimestampNs};
    use snail_protocol::{Sequence, StreamId};

    const WANTED: u32 = 100_000_000;
    const PACKET: f64 = 1_200.0;

    /// A network that carries `mbps` and takes `trip_ms`, 72 fps of video as
    /// the brake allows, and a report every 200 ms.
    struct Net {
        brake: LinkBrake,
        now_ms: u64,
        sent: f64,
        arrived: f64,
        /// (time, packets sent until then), to delay what the headset sees.
        seen: VecDeque<(u64, f64)>,
        reports: u32,
        events: Vec<BrakeEvent>,
    }

    impl Net {
        fn new() -> Self {
            Self {
                brake: LinkBrake::default(),
                now_ms: 0,
                sent: 0.0,
                arrived: 0.0,
                seen: VecDeque::new(),
                reports: 0,
                events: Vec::new(),
            }
        }

        fn queue_ms(&self, mbps: f64) -> f64 {
            (self.sent - self.arrived) * PACKET * 8.0 / mbps / 1e3
        }

        fn run(&mut self, ms: u64, mbps: f64, trip_ms: u64) {
            for _ in 0..ms {
                self.now_ms += 1;
                if self.now_ms.is_multiple_of(14) {
                    let bps = f64::from(self.brake.limit_bps().unwrap_or(WANTED).min(WANTED));
                    let packets = (bps * 0.014 / 8.0 / PACKET).round();
                    self.sent += packets;
                    let bytes = (packets * PACKET) as usize;
                    self.brake.sent(1, packets as u64, bytes, self.now_ms * MS);
                }
                self.arrived = (self.arrived + mbps * 1e3 / 8.0 / PACKET).min(self.sent);
                self.seen.push_back((self.now_ms, self.arrived));
                while self
                    .seen
                    .get(1)
                    .is_some_and(|(at, _)| at + trip_ms <= self.now_ms)
                {
                    self.seen.pop_front();
                }
                if self.now_ms.is_multiple_of(200) {
                    self.reports += 1;
                    let count = self.seen[0].1 as u64;
                    let feedback = VideoFeedback {
                        sequence: Sequence::new(self.reports),
                        stream_id: StreamId::new(1).unwrap(),
                        observed_time: TimestampNs::new(ClockDomain::Headset, self.now_ms * MS),
                        expected_packets: count,
                        received_packets: count,
                        packet_shortfall: 0,
                        duplicate_packets: 0,
                        reordered_packets: 0,
                        completed_frames: 0,
                        dropped_frames: 0,
                        maximum_sequence_gap: 0,
                    };
                    let event = self.brake.observe(feedback, WANTED, self.now_ms * MS);
                    self.events.extend(event);
                }
            }
        }
    }

    #[test]
    fn a_good_network_is_left_alone() {
        for trip_ms in [1, 20, 80] {
            let mut net = Net::new();
            net.run(20_000, 400.0, trip_ms);
            net.run(20_000, 115.0, trip_ms);
            assert_eq!(net.events, [], "{trip_ms} ms");
        }
    }

    #[test]
    fn a_full_network_gets_what_it_can_carry_and_no_queue() {
        for mbps in [90.0, 60.0, 30.0, 10.0] {
            let mut net = Net::new();
            net.run(3_000, 400.0, 2);
            // The queue of this test has no end: it takes a while to empty.
            net.run(12_000, mbps, 2);
            let mut worst: f64 = 0.0;
            for _ in 0..300 {
                net.run(100, mbps, 2);
                worst = worst.max(net.queue_ms(mbps));
                let limit = f64::from(net.brake.limit_bps().unwrap_or(WANTED)) / 1e6;
                assert!(limit < mbps * 1.5, "{mbps}: {limit}");
            }
            assert!(worst < 150.0, "{mbps} Mbps: {worst} ms of queue");
        }
    }

    #[test]
    fn it_lets_go_when_the_network_is_back() {
        let mut net = Net::new();
        net.run(3_000, 400.0, 2);
        net.run(4_000, 30.0, 2);
        assert!(net.brake.limit_bps().is_some());
        net.run(12_000, 400.0, 2);
        assert_eq!(net.brake.limit_bps(), None);
        assert_eq!(net.events.len(), 2, "{:?}", net.events);
    }

    /// A network that keeps coming and going is not trusted as fast each time.
    #[test]
    fn a_relapse_makes_it_wait_longer() {
        let mut net = Net::new();
        net.run(3_000, 400.0, 2);
        let mut waits = Vec::new();
        for _ in 0..3 {
            net.run(3_000, 30.0, 2);
            assert!(net.brake.limit_bps().is_some());
            let back = net.now_ms;
            while net.brake.limit_bps().is_some() {
                net.run(200, 400.0, 2);
                assert!(net.now_ms - back < 20_000);
            }
            waits.push(net.now_ms - back);
        }
        assert!(waits[0] < 5_500, "{waits:?}");
        assert!(waits[2] > waits[0] + 2_000, "{waits:?}");
    }

    /// Farther away is not full: after a check the bitrate comes back.
    #[test]
    fn a_longer_way_is_not_a_queue() {
        let mut net = Net::new();
        net.run(5_000, 400.0, 2);
        net.run(12_000, 400.0, 70);
        assert_eq!(net.brake.limit_bps(), None, "{:?}", net.events);
        let checks = net.events.len();
        net.run(30_000, 400.0, 70);
        assert_eq!(net.events.len(), checks, "only checked once");
    }

    /// Nothing to send (menu, loading) leaves no packet waiting.
    #[test]
    fn a_pause_is_not_a_queue() {
        let mut net = Net::new();
        net.run(2_000, 400.0, 2);
        net.now_ms += 5_000;
        net.run(3_000, 400.0, 2);
        assert_eq!(net.events, []);
    }
}
