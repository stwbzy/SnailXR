//! Adaptive Bitrate Control (ABR) driven by live Quest [`VideoFeedback`] snapshots.

use std::time::{Duration, Instant};

use snail_protocol::VideoFeedback;
use snail_telemetry::{LatencySummary, MAX_LATENCY_SAMPLES};

/// Bounded ABR thresholds and step sizes for PCVR LAN streaming.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AbrConfig {
    pub min_bitrate_bps: u32,
    pub max_bitrate_bps: u32,
    /// Window packet shortfall (in ppm) that triggers an immediate step-down.
    pub step_down_loss_ppm: u32,
    /// Window packet shortfall ceiling (in ppm) required for a window to count as clean.
    pub clean_loss_ppm: u32,
    /// Number of consecutive clean windows required before stepping bitrate back up.
    pub clean_windows_for_recovery: u8,
    /// Percentage reduction applied on congestion (`1..=50`).
    pub step_down_pct: u32,
    /// Percentage increase applied on recovery (`1..=50`).
    pub step_up_pct: u32,
    /// Minimum wall-clock cooldown between successive encoder bitrate updates.
    pub min_adjust_interval: Duration,
    /// Minimum expected packet delta needed before judging loss ratio on a window.
    pub min_window_expected_packets: u64,
}

impl AbrConfig {
    pub fn for_ceiling(max_bitrate_bps: u32) -> Self {
        let max_clamped = max_bitrate_bps.clamp(4_000_000, 500_000_000);
        let min_bitrate_bps = (max_clamped / 4).clamp(4_000_000, max_clamped);
        Self {
            min_bitrate_bps,
            max_bitrate_bps: max_clamped,
            step_down_loss_ppm: 5_000,
            clean_loss_ppm: 1_000,
            clean_windows_for_recovery: 5,
            step_down_pct: 20,
            step_up_pct: 10,
            min_adjust_interval: Duration::from_secs(1),
            min_window_expected_packets: 16,
        }
    }
}

/// Loss alone that lowers the bitrate once fast NACK repairs small gaps.
const FAST_NACK_STEP_DOWN_LOSS_PPM: u32 = 30_000;

/// Share of a frame's interval that its packets may take to arrive (p95)
/// before the network counts as full. On a clean Wi-Fi link 5,516 samples of
/// one evening stayed at 0.25 (median) and under 0.72 in 99.9 % of them.
const FULL_OCCUPANCY: f32 = 0.8;
/// Where a cut aims, leaving room for the other traffic.
const GOAL_OCCUPANCY: f32 = 0.6;
/// Most that one cut may keep out, whatever the measure says.
const MIN_KEEP: f32 = 0.5;

/// How long the packets of a frame take to arrive, against the time between
/// frames. When a network fills up, this grows well before it loses packets.
#[derive(Clone, Copy, Debug)]
pub struct Arrival {
    /// First to last packet of the recent frames, from the headset.
    pub reassembly: LatencySummary,
    pub frame_interval_ns: u64,
    /// What is really being sent; often less than the bitrate asked for.
    pub sent_bps: u32,
}

impl Arrival {
    fn occupancy(&self) -> f32 {
        self.reassembly.p95_ns.max(0) as f32 / self.frame_interval_ns.max(1) as f32
    }
}

/// Outcome of observing one [`VideoFeedback`] window.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AbrDecision {
    Hold,
    StepDown {
        from_bps: u32,
        to_bps: u32,
        window_loss_ppm: u32,
        dropped_delta: u64,
    },
    StepUp {
        from_bps: u32,
        to_bps: u32,
        window_loss_ppm: u32,
    },
    /// Frames take most of their interval to arrive ([`Arrival`]).
    Full {
        from_bps: u32,
        to_bps: u32,
        occupancy_pct: u32,
    },
}

/// Stateful AIMD-style bitrate controller reacting to cumulative [`VideoFeedback`] deltas.
#[derive(Clone, Debug)]
pub struct AbrController {
    config: AbrConfig,
    initial_bitrate_bps: u32,
    current_bitrate_bps: u32,
    enabled: bool,
    last_feedback: Option<VideoFeedback>,
    clean_streak: u8,
    last_adjustment: Option<Instant>,
    fast_nack: bool,
    /// Occupancy last measured, while it holds only frames of this bitrate.
    occupancy: Option<f32>,
    /// Headset frame count from which its window has forgotten the last cut.
    fresh_at: u64,
}

impl AbrController {
    pub fn new(config: AbrConfig, initial_bitrate_bps: u32, enabled: bool) -> Self {
        let clamped = initial_bitrate_bps.clamp(config.min_bitrate_bps, config.max_bitrate_bps);
        Self {
            config,
            initial_bitrate_bps: clamped,
            current_bitrate_bps: clamped,
            enabled,
            last_feedback: None,
            clean_streak: 0,
            last_adjustment: None,
            fast_nack: false,
            occupancy: None,
            fresh_at: 0,
        }
    }

    pub fn for_initial_bitrate(initial_bitrate_bps: u32, enabled: bool) -> Self {
        let config = AbrConfig::for_ceiling(initial_bitrate_bps);
        Self::new(config, initial_bitrate_bps, enabled)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.clean_streak = 0;
    }

    pub fn current_bitrate_bps(&self) -> u32 {
        self.current_bitrate_bps
    }

    pub fn config(&self) -> AbrConfig {
        self.config
    }

    /// Re-anchors the controller after an explicit operator bitrate or resolution reconfigure.
    pub fn rebase(&mut self, new_ceiling_bps: u32) {
        self.config = AbrConfig::for_ceiling(new_ceiling_bps);
        let clamped =
            new_ceiling_bps.clamp(self.config.min_bitrate_bps, self.config.max_bitrate_bps);
        self.initial_bitrate_bps = clamped;
        self.current_bitrate_bps = clamped;
        self.clean_streak = 0;
        self.last_adjustment = None;
    }

    /// Resets transient session state on disconnect/reconnect so a previous
    /// congested link does not cap a fresh session (e.g. switching Wi-Fi -> USB).
    pub fn reset_for_session(&mut self) {
        self.current_bitrate_bps = self
            .initial_bitrate_bps
            .clamp(self.config.min_bitrate_bps, self.config.max_bitrate_bps);
        self.last_feedback = None;
        self.clean_streak = 0;
        self.last_adjustment = None;
    }

    /// Applies an explicit manual bitrate within bounds without resetting the ceiling.
    pub fn set_manual_bitrate(&mut self, bitrate_bps: u32) {
        self.current_bitrate_bps =
            bitrate_bps.clamp(self.config.min_bitrate_bps, self.config.max_bitrate_bps);
        self.clean_streak = 0;
    }

    /// With `FAST_NACK_V1`, shards sent again are no longer missing from the
    /// feedback and isolated loss costs little, so only a dropped frame or
    /// heavy loss lowers the bitrate.
    pub fn set_fast_nack(&mut self, fast_nack: bool) {
        self.fast_nack = fast_nack;
    }

    /// Lowers the bitrate when frames take most of their interval to arrive,
    /// before packets are lost. The headset's numbers cover its last frames,
    /// so after a cut they are ignored until those frames are gone; loss still
    /// counts meanwhile.
    pub fn observe_arrival(&mut self, arrival: Arrival, now: Instant) -> AbrDecision {
        let total = arrival.reassembly.total_observations;
        let retained = u64::from(arrival.reassembly.retained_observations);
        if total < retained.max(1) || self.fresh_at > total + MAX_LATENCY_SAMPLES as u64 {
            // The headset started counting again.
            self.fresh_at = 0;
        }
        self.occupancy = None;
        if !self.enabled || total < self.fresh_at || arrival.sent_bps == 0 {
            return AbrDecision::Hold;
        }
        let occupancy = arrival.occupancy();
        self.occupancy = Some(occupancy);
        let from_bps = self.current_bitrate_bps;
        if occupancy < FULL_OCCUPANCY || from_bps <= self.config.min_bitrate_bps {
            return AbrDecision::Hold;
        }
        self.clean_streak = 0;
        let keep = (GOAL_OCCUPANCY / occupancy).max(MIN_KEEP);
        let to_bps = ((from_bps.min(arrival.sent_bps) as f32 * keep) as u32)
            .max(self.config.min_bitrate_bps);
        if to_bps >= from_bps {
            return AbrDecision::Hold;
        }
        self.current_bitrate_bps = to_bps;
        self.last_adjustment = Some(now);
        self.fresh_at = total + MAX_LATENCY_SAMPLES as u64;
        AbrDecision::Full {
            from_bps,
            to_bps,
            occupancy_pct: (occupancy * 100.0) as u32,
        }
    }

    /// Evaluates one [`VideoFeedback`] snapshot using deltas from the previous snapshot.
    pub fn observe(&mut self, feedback: VideoFeedback, now: Instant) -> AbrDecision {
        let Some(prev) = self.last_feedback else {
            self.last_feedback = Some(feedback);
            return AbrDecision::Hold;
        };

        // Ignore duplicate polling of the same feedback snapshot.
        if feedback.stream_id == prev.stream_id && feedback.sequence == prev.sequence {
            return AbrDecision::Hold;
        }

        // Reset baseline on stream switch or counter restart.
        if feedback.stream_id != prev.stream_id
            || feedback.expected_packets < prev.expected_packets
            || feedback.packet_shortfall < prev.packet_shortfall
            || feedback.dropped_frames < prev.dropped_frames
        {
            self.last_feedback = Some(feedback);
            self.clean_streak = 0;
            return AbrDecision::Hold;
        }

        let delta_expected = feedback.expected_packets - prev.expected_packets;
        let delta_shortfall = feedback.packet_shortfall - prev.packet_shortfall;
        let delta_dropped = feedback.dropped_frames - prev.dropped_frames;
        self.last_feedback = Some(feedback);

        if !self.enabled {
            return AbrDecision::Hold;
        }

        if delta_expected < self.config.min_window_expected_packets && delta_dropped == 0 {
            return AbrDecision::Hold;
        }

        let window_loss_ppm = if delta_expected == 0 {
            0
        } else {
            u32::try_from(u128::from(delta_shortfall) * 1_000_000 / u128::from(delta_expected))
                .unwrap_or(u32::MAX)
        };

        let in_cooldown = self
            .last_adjustment
            .is_some_and(|t| now.saturating_duration_since(t) < self.config.min_adjust_interval);

        let step_down_loss_ppm = if self.fast_nack {
            FAST_NACK_STEP_DOWN_LOSS_PPM
        } else {
            self.config.step_down_loss_ppm
        };
        if window_loss_ppm >= step_down_loss_ppm || delta_dropped > 0 {
            self.clean_streak = 0;
            if in_cooldown || self.current_bitrate_bps <= self.config.min_bitrate_bps {
                return AbrDecision::Hold;
            }
            let from_bps = self.current_bitrate_bps;
            let keep_pct = 100_u64.saturating_sub(u64::from(self.config.step_down_pct.min(50)));
            let scaled = (u64::from(from_bps) * keep_pct / 100) as u32;
            let to_bps = scaled
                .min(from_bps.saturating_sub(500_000))
                .max(self.config.min_bitrate_bps);
            if to_bps < from_bps {
                self.current_bitrate_bps = to_bps;
                self.last_adjustment = Some(now);
                return AbrDecision::StepDown {
                    from_bps,
                    to_bps,
                    window_loss_ppm,
                    dropped_delta: delta_dropped,
                };
            }
            return AbrDecision::Hold;
        }

        if window_loss_ppm < self.config.clean_loss_ppm && delta_dropped == 0 {
            self.clean_streak = self.clean_streak.saturating_add(1);
            if self.clean_streak >= self.config.clean_windows_for_recovery
                && !in_cooldown
                && self.current_bitrate_bps < self.config.max_bitrate_bps
                && self.occupancy.is_none_or(|share| share < GOAL_OCCUPANCY)
            {
                self.clean_streak = 0;
                let from_bps = self.current_bitrate_bps;
                let grow_pct = 100_u64.saturating_add(u64::from(self.config.step_up_pct.min(50)));
                let scaled = (u64::from(from_bps) * grow_pct / 100) as u32;
                let to_bps = scaled
                    .max(from_bps.saturating_add(500_000))
                    .min(self.config.max_bitrate_bps);
                if to_bps > from_bps {
                    self.current_bitrate_bps = to_bps;
                    self.last_adjustment = Some(now);
                    return AbrDecision::StepUp {
                        from_bps,
                        to_bps,
                        window_loss_ppm,
                    };
                }
            }
            return AbrDecision::Hold;
        }

        // Mild loss band between clean_loss_ppm and step_down_loss_ppm: hold steady.
        self.clean_streak = 0;
        AbrDecision::Hold
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::{ClockDomain, TimestampNs};
    use snail_protocol::{Sequence, StreamId};

    fn fb(stream: u32, seq: u32, expected: u64, shortfall: u64, dropped: u64) -> VideoFeedback {
        VideoFeedback {
            sequence: Sequence::new(seq),
            stream_id: StreamId::new(stream).unwrap(),
            observed_time: TimestampNs::new(ClockDomain::Headset, u64::from(seq) * 200_000_000),
            expected_packets: expected,
            received_packets: expected.saturating_sub(shortfall),
            packet_shortfall: shortfall,
            duplicate_packets: 0,
            reordered_packets: 0,
            completed_frames: expected / 10,
            dropped_frames: dropped,
            maximum_sequence_gap: 0,
        }
    }

    #[test]
    fn fast_nack_tolerates_light_loss_but_not_dropped_frames() {
        let mut abr = AbrController::for_initial_bitrate(50_000_000, true);
        abr.set_fast_nack(true);
        let t0 = Instant::now();
        assert_eq!(abr.observe(fb(1, 1, 100, 0, 0), t0), AbrDecision::Hold);
        assert_eq!(
            abr.observe(fb(1, 2, 300, 2, 0), t0 + Duration::from_secs(1)),
            AbrDecision::Hold
        );
        assert!(matches!(
            abr.observe(fb(1, 3, 500, 2, 1), t0 + Duration::from_secs(2)),
            AbrDecision::StepDown { .. }
        ));
    }

    #[test]
    fn step_down_on_loss_and_frame_drops_with_cooldown() {
        let mut abr = AbrController::for_initial_bitrate(50_000_000, true);
        let t0 = Instant::now();

        // Baseline snapshot -> Hold.
        assert_eq!(abr.observe(fb(1, 1, 100, 0, 0), t0), AbrDecision::Hold);
        // Duplicate poll -> Hold.
        assert_eq!(abr.observe(fb(1, 1, 100, 0, 0), t0), AbrDecision::Hold);

        // 1% packet loss in window (10_000 ppm >= 5_000 ppm) -> -20% (50M -> 40M).
        assert_eq!(
            abr.observe(fb(1, 2, 300, 2, 0), t0 + Duration::from_millis(250)),
            AbrDecision::StepDown {
                from_bps: 50_000_000,
                to_bps: 40_000_000,
                window_loss_ppm: 10_000,
                dropped_delta: 0,
            }
        );
        assert_eq!(abr.current_bitrate_bps(), 40_000_000);

        // Immediate follow-up frame drop inside 1s cooldown -> Hold.
        assert_eq!(
            abr.observe(fb(1, 3, 500, 2, 1), t0 + Duration::from_millis(500)),
            AbrDecision::Hold
        );

        // After cooldown expires, a dropped frame triggers another -20% (40M -> 32M).
        assert_eq!(
            abr.observe(fb(1, 4, 700, 2, 2), t0 + Duration::from_millis(1_300)),
            AbrDecision::StepDown {
                from_bps: 40_000_000,
                to_bps: 32_000_000,
                window_loss_ppm: 0,
                dropped_delta: 1,
            }
        );
        assert_eq!(abr.current_bitrate_bps(), 32_000_000);
    }

    #[test]
    fn recovers_after_five_clean_windows_and_respects_bounds() {
        let mut abr = AbrController::for_initial_bitrate(40_000_000, true);
        let t0 = Instant::now();
        abr.observe(fb(1, 1, 100, 0, 0), t0);
        // Step down once (40M -> 32M).
        let _ = abr.observe(fb(1, 2, 200, 2, 0), t0 + Duration::from_millis(200));
        assert_eq!(abr.current_bitrate_bps(), 32_000_000);

        // 4 clean windows -> Hold.
        for i in 1..=4_u32 {
            assert_eq!(
                abr.observe(
                    fb(1, 2 + i, 200 + u64::from(i) * 100, 2, 0),
                    t0 + Duration::from_secs(u64::from(i) + 1),
                ),
                AbrDecision::Hold
            );
        }
        // 5th clean window -> +10% (32M -> 35.2M).
        assert_eq!(
            abr.observe(fb(1, 7, 700, 2, 0), t0 + Duration::from_secs(6)),
            AbrDecision::StepUp {
                from_bps: 32_000_000,
                to_bps: 35_200_000,
                window_loss_ppm: 0,
            }
        );
        assert_eq!(abr.current_bitrate_bps(), 35_200_000);
    }

    #[test]
    fn stream_id_change_resets_window_baseline_without_false_drop() {
        let mut abr = AbrController::for_initial_bitrate(40_000_000, true);
        let t0 = Instant::now();
        abr.observe(fb(1, 1, 500, 0, 0), t0);
        // Stream changes to StreamId(2) with fresh counters -> baseline reset, Hold.
        assert_eq!(
            abr.observe(fb(2, 1, 50, 2, 1), t0 + Duration::from_secs(2)),
            AbrDecision::Hold
        );
        assert_eq!(abr.current_bitrate_bps(), 40_000_000);
    }

    fn arrival(total: u64, p95_ms: f32) -> Arrival {
        let p95_ns = (p95_ms * 1e6) as i64;
        Arrival {
            reassembly: LatencySummary {
                total_observations: total,
                retained_observations: total.min(MAX_LATENCY_SAMPLES as u64) as u16,
                minimum_ns: 0,
                p50_ns: p95_ns / 2,
                p95_ns,
                maximum_ns: p95_ns * 2,
            },
            frame_interval_ns: 13_888_889,
            sent_bps: 50_000_000,
        }
    }

    #[test]
    fn a_full_network_lowers_the_bitrate_before_any_loss() {
        let mut abr = AbrController::for_initial_bitrate(80_000_000, true);
        let now = Instant::now();
        // The worst of an evening on a clean link: 0.72 of the interval.
        assert_eq!(
            abr.observe_arrival(arrival(1_000, 10.0), now),
            AbrDecision::Hold
        );
        // 15 ms of 13.9: aims at 0.6 of the interval, from what is sent.
        assert!(matches!(
            abr.observe_arrival(arrival(1_100, 15.0), now),
            AbrDecision::Full { from_bps: 80_000_000, to_bps, occupancy_pct: 108 }
                if (27_000_000..28_500_000).contains(&to_bps)
        ));
        // The same frames are still in the headset's window: no second cut.
        assert_eq!(
            abr.observe_arrival(arrival(1_500, 15.0), now),
            AbrDecision::Hold
        );
        assert!(matches!(
            abr.observe_arrival(arrival(1_612, 15.0), now),
            AbrDecision::Full { .. }
        ));
        // A new session counts from zero.
        assert_eq!(
            abr.observe_arrival(arrival(10, 3.0), now),
            AbrDecision::Hold
        );
        assert_eq!(abr.fresh_at, 0);
    }

    #[test]
    fn disabled_abr_holds_without_mutating_bitrate() {
        let mut abr = AbrController::for_initial_bitrate(40_000_000, false);
        let t0 = Instant::now();
        abr.observe(fb(1, 1, 100, 0, 0), t0);
        assert_eq!(
            abr.observe(fb(1, 2, 300, 50, 5), t0 + Duration::from_secs(2)),
            AbrDecision::Hold
        );
        assert_eq!(abr.current_bitrate_bps(), 40_000_000);
    }
}
