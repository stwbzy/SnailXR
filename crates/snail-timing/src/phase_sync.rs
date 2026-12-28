//! Phase Sync: a frame pacer that lines the game up with the headset.
//!
//! The headset picks the newest decoded frame once per refresh. A frame that is
//! ready just after a pick waits almost a whole refresh. [`PhaseSyncPacer`]
//! paces the game exactly like the plain pacer (`previous wake + period`, no
//! sleep when the game is late) and, only while the game keeps up, moves the
//! phase a little per frame until frames are ready shortly before a pick.
//!
//! Aligning must never cost frame rate, so:
//! - a late game is never made to wait;
//! - one frame is delayed by at most [`MAX_DELAY_PPM`] of the period;
//! - with more jitter than alignment can win back, it paces plainly.

/// Frames longer than this (world loads, shader compilation) are not learnt from.
pub const DEFAULT_STALL_THRESHOLD_NS: u64 = 150_000_000;

/// Default time a frame should be ready before the headset picks one (2.5 ms).
pub const DEFAULT_SAFETY_MARGIN_NS: u64 = 2_500_000;

/// Longest believable time from submit to a decoded frame.
const MAX_TAIL_NS: u64 = 200_000_000;

/// Most a frame is delayed to align it, in millionths of the paced period: the
/// frame rate can never drop by more than this.
pub const MAX_DELAY_PPM: u64 = 8_000;

/// Most a frame is brought forward, in millionths of the paced period.
const MAX_ADVANCE_PPM: u64 = 30_000;

/// Lateness above this (1.5 ms) counts as an overrun, as in the plain pacer.
const OVERRUN_THRESHOLD_NS: u64 = 1_500_000;

/// Tuning of [`PhaseSyncPacer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhaseSyncConfig {
    /// Time kept before the pick (ns).
    pub safety_margin_ns: u64,
    /// Weight of a new sample in the averages (`0.0..=1.0`).
    pub alpha: f64,
    /// Average render-time deviations added to the margin.
    pub jitter_gain: f64,
    /// Frames longer than this are not learnt from.
    pub stall_threshold_ns: u64,
}

impl Default for PhaseSyncConfig {
    fn default() -> Self {
        Self {
            safety_margin_ns: DEFAULT_SAFETY_MARGIN_NS,
            alpha: 0.1,
            jitter_gain: 2.0,
            stall_threshold_ns: DEFAULT_STALL_THRESHOLD_NS,
        }
    }
}

/// Inputs of one `WaitGetPoses` / `xrWaitFrame` decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhaseSyncInput {
    /// Current PC monotonic time (ns).
    pub now_pc_ns: u64,
    /// Refresh period of the headset (ns).
    pub refresh_period_ns: u64,
    /// The game draws one frame out of this many refreshes.
    pub pace_divisor: u8,
    /// `false` paces plainly.
    pub phase_sync_enabled: bool,
    /// Any recent time at which the headset picked a frame, on the PC clock.
    pub pick_anchor_pc_ns: Option<u64>,
    /// Clock-mapping uncertainty (ns), part of the margin.
    pub mapping_uncertainty_ns: u64,
    /// Safety margin (ns) instead of the configured one; `0` keeps that.
    pub safety_margin_override_ns: u64,
}

/// Result of one [`PhaseSyncPacer::plan_wake`] call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhaseSyncDecision {
    /// Time to sleep before sampling poses (ns).
    pub sleep_ns: u64,
    /// PC time of the wake-up (ns).
    pub wake_at_pc_ns: u64,
    /// Phase correction in this wake-up (ns): positive delays the frame.
    pub correction_ns: i64,
    /// Whether the phase is being held to the headset's picks.
    pub phase_aligned: bool,
    /// The game came back 1.5 ms to two periods after its scheduled wake-up.
    pub overrun: bool,
}

/// State of a [`PhaseSyncPacer`], for logs.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PhaseSyncSnapshot {
    pub frames: u64,
    pub aligned_frames: u64,
    pub overruns: u64,
    pub render_avg_ns: u64,
    pub tail_avg_ns: u64,
    pub jitter_avg_ns: u64,
}

/// Paces the game and lines it up with the headset.
#[derive(Clone, Debug)]
pub struct PhaseSyncPacer {
    config: PhaseSyncConfig,
    render_avg_ns: Option<f64>,
    tail_avg_ns: Option<f64>,
    jitter_avg_ns: f64,
    last_wake_pc_ns: Option<u64>,
    frames: u64,
    aligned_frames: u64,
    overruns: u64,
}

impl Default for PhaseSyncPacer {
    fn default() -> Self {
        Self::new(PhaseSyncConfig::default())
    }
}

impl PhaseSyncPacer {
    /// Creates a pacer.
    pub fn new(config: PhaseSyncConfig) -> Self {
        Self {
            config,
            render_avg_ns: None,
            tail_avg_ns: None,
            jitter_avg_ns: 0.0,
            last_wake_pc_ns: None,
            frames: 0,
            aligned_frames: 0,
            overruns: 0,
        }
    }

    /// Feeds the render time of a finished frame (`WaitGetPoses` -> `Submit`).
    pub fn observe_render(&mut self, render_work_ns: u64) {
        if render_work_ns == 0 || render_work_ns > self.config.stall_threshold_ns {
            return;
        }
        let sample = render_work_ns as f64;
        let average = self.render_avg_ns.get_or_insert(sample);
        let off = sample - *average;
        *average += self.config.alpha * off;
        self.jitter_avg_ns += self.config.alpha * (off.abs() - self.jitter_avg_ns);
    }

    /// Feeds the measured time from submit to a frame ready on the headset.
    pub fn observe_pipeline_tail(&mut self, tail_ns: u64) {
        if tail_ns == 0 || tail_ns > MAX_TAIL_NS {
            return;
        }
        let average = self.tail_avg_ns.get_or_insert(tail_ns as f64);
        *average += self.config.alpha * (tail_ns as f64 - *average);
    }

    /// Plans the sleep at the entry of `WaitGetPoses` / `xrWaitFrame`.
    pub fn plan_wake(&mut self, input: PhaseSyncInput) -> PhaseSyncDecision {
        let refresh = input.refresh_period_ns.max(1_000_000);
        let period = refresh.saturating_mul(u64::from(input.pace_divisor.max(1)));
        let now = input.now_pc_ns;
        self.frames = self.frames.saturating_add(1);

        // The plain pacer. A late game goes on at once, aligned or not.
        let target = self
            .last_wake_pc_ns
            .map_or(now, |last| last.saturating_add(period));
        let late = now.saturating_sub(target);
        let overrun = late > OVERRUN_THRESHOLD_NS && late <= period.saturating_mul(2);
        self.overruns = self.overruns.saturating_add(u64::from(overrun));
        let mut sleep = target.saturating_sub(now).min(period);

        let error = self.phase_error(&input, refresh, now.saturating_add(sleep));
        let mut correction = 0_i64;
        if let (Some(error), true) = (error, sleep > 0) {
            let part = |ppm: u64| (period / 1_000_000 * ppm) as i64;
            correction = error
                .clamp(-part(MAX_ADVANCE_PPM), part(MAX_DELAY_PPM))
                .max(-(sleep as i64));
            sleep = sleep.saturating_add_signed(correction);
        }
        let phase_aligned = error.is_some();
        self.aligned_frames = self.aligned_frames.saturating_add(u64::from(phase_aligned));
        PhaseSyncDecision {
            sleep_ns: sleep,
            wake_at_pc_ns: now.saturating_add(sleep),
            correction_ns: correction,
            phase_aligned,
            overrun,
        }
    }

    /// How much later (or earlier, negative) than `wake` this frame should start,
    /// within half a refresh; `None` when it cannot or should not be aligned.
    fn phase_error(&self, input: &PhaseSyncInput, refresh: u64, wake: u64) -> Option<i64> {
        if !input.phase_sync_enabled {
            return None;
        }
        let anchor = input.pick_anchor_pc_ns.filter(|&at| at > 0)?;
        let lead = self.render_avg_ns? + self.tail_avg_ns?;
        let safety = match input.safety_margin_override_ns {
            0 => self.config.safety_margin_ns,
            margin => margin,
        };
        let margin = safety
            .saturating_add(input.mapping_uncertainty_ns)
            .saturating_add((self.config.jitter_gain * self.jitter_avg_ns) as u64);
        // At a random phase a frame waits half a refresh on average.
        if margin >= refresh / 2 {
            return None;
        }
        let refresh = i128::from(refresh);
        let ready = i128::from(wake) + lead as i128 + i128::from(margin);
        let error = (i128::from(anchor) - ready).rem_euclid(refresh);
        let error = if error > refresh / 2 {
            error - refresh
        } else {
            error
        };
        i64::try_from(error).ok()
    }

    /// Notes when the sleep really ended and the poses were sampled.
    pub fn record_wake(&mut self, actual_wake_pc_ns: u64) {
        self.last_wake_pc_ns = Some(actual_wake_pc_ns);
    }

    /// State for logs.
    pub fn snapshot(&self) -> PhaseSyncSnapshot {
        let ns = |average: Option<f64>| average.map_or(0, |v| v.round() as u64);
        PhaseSyncSnapshot {
            frames: self.frames,
            aligned_frames: self.aligned_frames,
            overruns: self.overruns,
            render_avg_ns: ns(self.render_avg_ns),
            tail_avg_ns: ns(self.tail_avg_ns),
            jitter_avg_ns: self.jitter_avg_ns.round() as u64,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ72_NS: u64 = 13_888_889;
    const MS: u64 = 1_000_000;

    struct Run {
        fps: f64,
        /// Pose sampled -> picked by the headset, mean ms.
        latency_ms: f64,
        /// Ready -> picked, mean ms.
        wait_ms: f64,
    }

    /// A game that takes `work_ns` ± `jitter_ns` per frame, started at `phase_ns`.
    fn play(work_ns: u64, jitter_ns: u64, divisor: u8, phase_ns: u64, sync: bool) -> Run {
        const FRAMES: u64 = 1_500;
        const WARM_UP: u64 = 300;
        let tail = 41 * MS;
        let anchor = 1_000 * MS;
        let mut pacer = PhaseSyncPacer::default();
        let mut now = anchor + phase_ns;
        let (mut seed, mut start) = (phase_ns | 1, 0);
        let (mut latency, mut wait) = (0, 0);
        for frame in 0..FRAMES {
            let decision = pacer.plan_wake(PhaseSyncInput {
                now_pc_ns: now,
                refresh_period_ns: HZ72_NS,
                pace_divisor: divisor,
                phase_sync_enabled: sync,
                pick_anchor_pc_ns: Some(anchor),
                mapping_uncertainty_ns: 400_000,
                safety_margin_override_ns: 0,
            });
            now += decision.sleep_ns;
            pacer.record_wake(now);
            if frame == WARM_UP {
                start = now;
            }
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let work = work_ns - jitter_ns + seed % (2 * jitter_ns + 1);
            let ready = now + work + tail;
            let picked = anchor + (ready - anchor).div_ceil(HZ72_NS) * HZ72_NS;
            if frame >= WARM_UP {
                latency += picked - now;
                wait += picked - ready;
            }
            pacer.observe_render(work);
            pacer.observe_pipeline_tail(tail);
            now += work;
        }
        let frames = (FRAMES - WARM_UP) as f64;
        Run {
            fps: frames * 1e9 / (now - start) as f64,
            latency_ms: latency as f64 / frames / 1e6,
            wait_ms: wait as f64 / frames / 1e6,
        }
    }

    /// Mean over every starting phase.
    fn mean(work: u64, jitter: u64, divisor: u8, sync: bool) -> Run {
        let runs: Vec<Run> = (0..14)
            .map(|ms| play(work, jitter, divisor, ms * MS, sync))
            .collect();
        let mean = |f: fn(&Run) -> f64| runs.iter().map(f).sum::<f64>() / runs.len() as f64;
        Run {
            fps: mean(|r| r.fps),
            latency_ms: mean(|r| r.latency_ms),
            wait_ms: mean(|r| r.wait_ms),
        }
    }

    #[test]
    fn it_never_costs_frame_rate_or_latency() {
        for divisor in [1, 2] {
            for work in 8..=35 {
                for jitter in [200_000, 1_500_000, 4_000_000] {
                    let plain = mean(work * MS, jitter, divisor, false);
                    let sync = mean(work * MS, jitter, divisor, true);
                    let case = format!("{work} ms ± {jitter} ns, 1/{divisor}");
                    assert!(
                        sync.fps >= 0.99 * plain.fps,
                        "{case}: {:.1} fps, plain {:.1}",
                        sync.fps,
                        plain.fps
                    );
                    assert!(
                        sync.latency_ms <= plain.latency_ms + 0.3,
                        "{case}: {:.2} ms, plain {:.2}",
                        sync.latency_ms,
                        plain.latency_ms
                    );
                }
            }
        }
    }

    #[test]
    fn a_steady_game_waits_little_for_the_headset() {
        for (work, divisor) in [(8, 1), (11, 1), (14, 2), (22, 2)] {
            for phase in 0..14 {
                let run = play(work * MS, 300_000, divisor, phase * MS, true);
                assert!(run.wait_ms < 4.0, "{work} ms: waits {:.2} ms", run.wait_ms);
            }
        }
    }

    fn input(now: u64) -> PhaseSyncInput {
        PhaseSyncInput {
            now_pc_ns: now,
            refresh_period_ns: HZ72_NS,
            pace_divisor: 2,
            phase_sync_enabled: true,
            pick_anchor_pc_ns: None,
            mapping_uncertainty_ns: 0,
            safety_margin_override_ns: 0,
        }
    }

    #[test]
    fn a_late_game_never_waits() {
        let mut pacer = PhaseSyncPacer::default();
        pacer.observe_render(29 * MS);
        pacer.observe_pipeline_tail(40 * MS);
        pacer.record_wake(100 * MS);
        for anchor in 0..14 {
            let decision = pacer.plan_wake(PhaseSyncInput {
                pick_anchor_pc_ns: Some(1 + anchor * MS),
                ..input(130 * MS)
            });
            assert_eq!(decision.sleep_ns, 0);
            assert!(decision.overrun);
        }
    }

    #[test]
    fn without_an_anchor_it_is_the_plain_pacer() {
        let mut pacer = PhaseSyncPacer::default();
        assert_eq!(pacer.plan_wake(input(100 * MS)).sleep_ns, 0);
        pacer.record_wake(100 * MS);
        let decision = pacer.plan_wake(input(110 * MS));
        assert!(!decision.phase_aligned && !decision.overrun);
        assert_eq!(decision.sleep_ns, HZ72_NS * 2 - 10 * MS);
    }

    #[test]
    fn stalls_and_nonsense_are_not_learnt() {
        let mut pacer = PhaseSyncPacer::default();
        pacer.observe_render(9 * MS);
        pacer.observe_pipeline_tail(30 * MS);
        let before = pacer.snapshot();
        pacer.observe_render(300 * MS);
        pacer.observe_pipeline_tail(0);
        pacer.observe_pipeline_tail(900 * MS);
        assert_eq!(pacer.snapshot(), before);
    }
}
