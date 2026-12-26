//! Reflex-1 style Phase Sync frame pacer for PCVR and SSW.
//!
//! Instead of sleeping `prev_wake + paced_period` with an arbitrary phase
//! offset relative to the headset's VSync lattice, [`PhaseSyncPacer`] aligns
//! `WaitGetPoses` / `xrWaitFrame` wake-ups to `target_vsync - lead`, where
//! `lead` tracks `render_work + pipeline_tail (encode + downlink + decode) +
//! jitter + safety_margin + clock_uncertainty`.
//!
//! When no live headset VSync anchor is available (offline tests, or before
//! clock sync converges), it falls back cleanly to constant-period pacing.

/// Default stall threshold matching `ssw_pacing::STALL_GAP_NS` (150 ms).
/// Frames longer than this (world loads, shader compilation) do not poison the
/// EWMA lead estimate.
pub const DEFAULT_STALL_THRESHOLD_NS: u64 = 150_000_000;

/// Default safety margin before the headset's VSync scan-out (2.5 ms).
pub const DEFAULT_SAFETY_MARGIN_NS: u64 = 2_500_000;

/// Default initial render-time estimate before the first frame completes (8 ms).
pub const DEFAULT_INITIAL_RENDER_NS: u64 = 8_000_000;

/// Default initial PC-encode + downlink + Quest-decode tail before telemetry
/// reports a live measurement (10 ms).
pub const DEFAULT_INITIAL_TAIL_NS: u64 = 10_000_000;

/// Lower clamp on lead time (3 ms).
pub const MIN_LEAD_NS: u64 = 3_000_000;

/// Hard upper clamp on lead time (80 ms).
pub const MAX_LEAD_NS: u64 = 80_000_000;

/// Lateness above this threshold (1.5 ms) counts as a missed-vsync overrun,
/// matching `snail-vrclient`'s existing overrun heuristic.
const OVERRUN_THRESHOLD_NS: u64 = 1_500_000;

/// Tuning parameters for [`PhaseSyncPacer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PhaseSyncConfig {
    /// Minimum buffer kept before the target VSync (ns).
    pub safety_margin_ns: u64,
    /// Asymmetric EWMA attack weight when render time grows (`0.0..=1.0`).
    pub render_attack_alpha: f64,
    /// Asymmetric EWMA decay weight when render time shrinks (`0.0..=1.0`).
    pub render_decay_alpha: f64,
    /// Asymmetric EWMA attack weight when pipeline tail grows (`0.0..=1.0`).
    pub tail_attack_alpha: f64,
    /// Asymmetric EWMA decay weight when pipeline tail shrinks (`0.0..=1.0`).
    pub tail_decay_alpha: f64,
    /// Multiplier applied to the observed render-time jitter EWMA.
    pub jitter_gain: f64,
    /// Maximum lead expressed in headset refresh periods.
    pub max_lead_refreshes: u32,
    /// Frames exceeding this render duration are treated as loading stalls.
    pub stall_threshold_ns: u64,
}

impl Default for PhaseSyncConfig {
    fn default() -> Self {
        Self {
            safety_margin_ns: DEFAULT_SAFETY_MARGIN_NS,
            render_attack_alpha: 0.50,
            render_decay_alpha: 0.08,
            tail_attack_alpha: 0.35,
            tail_decay_alpha: 0.10,
            jitter_gain: 2.0,
            max_lead_refreshes: 4,
            stall_threshold_ns: DEFAULT_STALL_THRESHOLD_NS,
        }
    }
}

/// Inputs for one `WaitGetPoses` / `xrWaitFrame` pacing decision.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhaseSyncInput {
    /// Current PC monotonic timestamp (ns).
    pub now_pc_ns: u64,
    /// Display refresh period of the headset (ns), e.g. `13_888_889` at 72 Hz.
    pub refresh_period_ns: u64,
    /// SSW / sleep pace divisor (`1` = full rate, `2` = `locked_half`).
    pub pace_divisor: u8,
    /// Whether Phase Sync alignment is active (`false` = legacy unaligned sleep).
    pub phase_sync_enabled: bool,
    /// Any recent headset VSync timestamp mapped to PC monotonic ns
    /// (`PoseUpdate::pose_time_pc`), if clock sync is live.
    pub vsync_anchor_pc_ns: Option<u64>,
    /// Clock-mapping uncertainty bound (ns) added conservatively to lead.
    pub mapping_uncertainty_ns: u64,
    /// Live override for safety margin (ns); `0` uses `config.safety_margin_ns`.
    pub safety_margin_override_ns: u64,
}

/// Result of one [`PhaseSyncPacer::plan_wake`] call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhaseSyncDecision {
    /// Duration to sleep before sampling poses (ns).
    pub sleep_ns: u64,
    /// Target PC monotonic wake time (ns).
    pub wake_at_pc_ns: u64,
    /// Target headset VSync mapped to PC monotonic time (ns), or `0` in fallback mode.
    pub target_vsync_pc_ns: u64,
    /// Total lead time before `target_vsync_pc_ns` (ns).
    pub lead_ns: u64,
    /// True when the wake-up used the headset VSync lattice.
    pub phase_aligned: bool,
    /// True when the game arrived past its scheduled wake by 1.5 ms..2×period.
    pub overrun: bool,
}

/// Diagnostic snapshot of [`PhaseSyncPacer`] state.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PhaseSyncSnapshot {
    pub frames: u64,
    pub aligned_frames: u64,
    pub overruns: u64,
    pub render_ewma_ns: u64,
    pub tail_ewma_ns: u64,
    pub jitter_ewma_ns: u64,
    pub last_lead_ns: u64,
    pub last_sleep_ns: u64,
}

/// Stateful, lock-free-friendly Reflex-1 Phase Sync pacer.
#[derive(Clone, Debug)]
pub struct PhaseSyncPacer {
    config: PhaseSyncConfig,
    render_ewma_ns: f64,
    tail_ewma_ns: f64,
    jitter_ewma_ns: f64,
    miss_boost_ns: f64,
    has_render_sample: bool,
    has_tail_sample: bool,
    last_wake_pc_ns: Option<u64>,
    last_target_vsync_pc_ns: Option<u64>,
    last_paced_period_ns: u64,
    last_lead_ns: u64,
    last_sleep_ns: u64,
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
    /// Creates a pacer with the given tuning parameters.
    pub fn new(config: PhaseSyncConfig) -> Self {
        Self {
            config,
            render_ewma_ns: DEFAULT_INITIAL_RENDER_NS as f64,
            tail_ewma_ns: DEFAULT_INITIAL_TAIL_NS as f64,
            jitter_ewma_ns: 500_000.0,
            miss_boost_ns: 0.0,
            has_render_sample: false,
            has_tail_sample: false,
            last_wake_pc_ns: None,
            last_target_vsync_pc_ns: None,
            last_paced_period_ns: 0,
            last_lead_ns: DEFAULT_INITIAL_RENDER_NS
                + DEFAULT_INITIAL_TAIL_NS
                + config.safety_margin_ns,
            last_sleep_ns: 0,
            frames: 0,
            aligned_frames: 0,
            overruns: 0,
        }
    }

    /// Resets anchor history (e.g. after a headset reconnect or long suspend).
    pub fn reset_phase(&mut self) {
        self.last_wake_pc_ns = None;
        self.last_target_vsync_pc_ns = None;
        self.miss_boost_ns = 0.0;
    }

    /// Feeds one completed game frame's render duration (`WaitGetPoses` -> `Submit`).
    pub fn observe_render(&mut self, render_work_ns: u64, missed_deadline: bool) {
        if render_work_ns == 0 || render_work_ns > self.config.stall_threshold_ns {
            return;
        }
        let sample = render_work_ns as f64;
        if !self.has_render_sample {
            self.render_ewma_ns = sample;
            self.jitter_ewma_ns = (sample * 0.05).min(1_500_000.0);
            self.has_render_sample = true;
        } else {
            let delta = (sample - self.render_ewma_ns).abs();
            let alpha = if sample >= self.render_ewma_ns {
                self.config.render_attack_alpha
            } else {
                self.config.render_decay_alpha
            };
            self.render_ewma_ns += alpha * (sample - self.render_ewma_ns);
            let jitter_alpha = if delta >= self.jitter_ewma_ns {
                self.config.render_attack_alpha
            } else {
                self.config.render_decay_alpha
            };
            self.jitter_ewma_ns += jitter_alpha * (delta - self.jitter_ewma_ns);
        }

        if missed_deadline {
            self.miss_boost_ns = (self.miss_boost_ns + 1_500_000.0).min(15_000_000.0);
        } else {
            self.miss_boost_ns *= 0.75;
            if self.miss_boost_ns < 50_000.0 {
                self.miss_boost_ns = 0.0;
            }
        }
    }

    /// Feeds the server-measured post-submit pipeline tail
    /// (`compose + encode + downlink + decode + convert`, ns).
    pub fn observe_pipeline_tail(&mut self, tail_ns: u64) {
        if tail_ns == 0 || tail_ns > 100_000_000 {
            return;
        }
        let sample = tail_ns as f64;
        if !self.has_tail_sample {
            self.tail_ewma_ns = sample;
            self.has_tail_sample = true;
        } else {
            let alpha = if sample >= self.tail_ewma_ns {
                self.config.tail_attack_alpha
            } else {
                self.config.tail_decay_alpha
            };
            self.tail_ewma_ns += alpha * (sample - self.tail_ewma_ns);
        }
    }

    /// Computes the current total lead time before VSync (ns).
    pub fn current_lead_ns(
        &self,
        refresh_period_ns: u64,
        pace_divisor: u8,
        mapping_uncertainty_ns: u64,
        safety_margin_override_ns: u64,
    ) -> u64 {
        let margin = if safety_margin_override_ns > 0 {
            safety_margin_override_ns
        } else {
            self.config.safety_margin_ns
        };
        // Bound mapping uncertainty so a brief network jitter spike cannot lock
        // the pacer into multi-frame latency.
        let bounded_uncertainty = mapping_uncertainty_ns.min(5_000_000);
        let raw = self.render_ewma_ns
            + self.tail_ewma_ns
            + self.config.jitter_gain * self.jitter_ewma_ns
            + self.miss_boost_ns
            + margin as f64
            + bounded_uncertainty as f64;
        let max_by_refresh = refresh_period_ns
            .saturating_mul(u64::from(
                self.config
                    .max_lead_refreshes
                    .max(u32::from(pace_divisor.max(1)).saturating_mul(2)),
            ))
            .clamp(MIN_LEAD_NS, MAX_LEAD_NS);
        (raw.round() as u64).clamp(MIN_LEAD_NS, max_by_refresh)
    }

    /// Plans how long to sleep at the entry of `WaitGetPoses` / `xrWaitFrame`.
    pub fn plan_wake(&mut self, input: PhaseSyncInput) -> PhaseSyncDecision {
        let refresh = input.refresh_period_ns.max(1_000_000);
        let divisor = input.pace_divisor.max(1);
        let paced_period = refresh.saturating_mul(u64::from(divisor));
        let lead = self.current_lead_ns(
            refresh,
            divisor,
            input.mapping_uncertainty_ns,
            input.safety_margin_override_ns,
        );
        self.frames = self.frames.saturating_add(1);

        let anchor = input
            .phase_sync_enabled
            .then_some(input.vsync_anchor_pc_ns)
            .flatten()
            .filter(|&a| a > 0);

        let decision = match anchor {
            Some(anchor_pc_ns) => {
                self.plan_aligned(input.now_pc_ns, anchor_pc_ns, refresh, paced_period, lead)
            }
            None => self.plan_unaligned(input.now_pc_ns, paced_period, lead),
        };

        self.last_paced_period_ns = paced_period;
        self.last_lead_ns = decision.lead_ns;
        self.last_sleep_ns = decision.sleep_ns;
        if decision.phase_aligned {
            self.aligned_frames = self.aligned_frames.saturating_add(1);
        }
        if decision.overrun {
            self.overruns = self.overruns.saturating_add(1);
        }
        decision
    }

    /// Notes the actual PC monotonic timestamp when the sleep completed and
    /// poses were snapshotted.
    pub fn record_wake(&mut self, actual_wake_pc_ns: u64) {
        self.last_wake_pc_ns = Some(actual_wake_pc_ns);
    }

    /// Returns a diagnostic snapshot of the pacer's internal state.
    pub fn snapshot(&self) -> PhaseSyncSnapshot {
        PhaseSyncSnapshot {
            frames: self.frames,
            aligned_frames: self.aligned_frames,
            overruns: self.overruns,
            render_ewma_ns: self.render_ewma_ns.round() as u64,
            tail_ewma_ns: self.tail_ewma_ns.round() as u64,
            jitter_ewma_ns: self.jitter_ewma_ns.round() as u64,
            last_lead_ns: self.last_lead_ns,
            last_sleep_ns: self.last_sleep_ns,
        }
    }

    fn plan_unaligned(
        &mut self,
        now_pc_ns: u64,
        paced_period: u64,
        lead: u64,
    ) -> PhaseSyncDecision {
        self.last_target_vsync_pc_ns = None;
        let (sleep_ns, wake_at_pc_ns, overrun) = match self.last_wake_pc_ns {
            Some(prev) => {
                let target = prev.saturating_add(paced_period);
                if target > now_pc_ns {
                    let sleep = (target - now_pc_ns).min(paced_period);
                    (sleep, now_pc_ns.saturating_add(sleep), false)
                } else {
                    let late = now_pc_ns.saturating_sub(target);
                    let overrun =
                        late > OVERRUN_THRESHOLD_NS && late <= paced_period.saturating_mul(2);
                    (0, now_pc_ns, overrun)
                }
            }
            None => (0, now_pc_ns, false),
        };
        PhaseSyncDecision {
            sleep_ns,
            wake_at_pc_ns,
            target_vsync_pc_ns: 0,
            lead_ns: lead,
            phase_aligned: false,
            overrun,
        }
    }

    fn plan_aligned(
        &mut self,
        now_pc_ns: u64,
        anchor_pc_ns: u64,
        refresh: u64,
        paced_period: u64,
        lead: u64,
    ) -> PhaseSyncDecision {
        let now_i = i128::from(now_pc_ns);
        let anchor_i = i128::from(anchor_pc_ns);
        let refresh_i = i128::from(refresh);
        let paced_i = i128::from(paced_period);
        let lead_i = i128::from(lead);

        let earliest_vsync = now_i + lead_i;
        let mut overrun = false;

        let target_vsync = match self.last_target_vsync_pc_ns {
            Some(prev_vsync) => {
                let nominal_next = i128::from(prev_vsync) + paced_i;
                // Snap nominal_next to the nearest point on the current VSync
                // lattice (absorbs small clock-sync offset refinements smoothly).
                let snapped = snap_to_lattice(nominal_next, anchor_i, refresh_i);
                let expected_wake = snapped - lead_i;
                if now_i > expected_wake {
                    let late = (now_i - expected_wake) as u64;
                    if late > OVERRUN_THRESHOLD_NS && late <= paced_period.saturating_mul(2) {
                        overrun = true;
                    }
                }
                // After a long stall (loading screen) or if we ran past this
                // VSync, jump to the earliest reachable VSync on the lattice.
                if snapped < earliest_vsync {
                    first_lattice_at_or_after(earliest_vsync, anchor_i, refresh_i)
                } else {
                    snapped
                }
            }
            None => first_lattice_at_or_after(earliest_vsync, anchor_i, refresh_i),
        };

        let raw_wake = target_vsync - lead_i;
        let sleep_ns = if raw_wake > now_i {
            u64::try_from(raw_wake - now_i)
                .unwrap_or(paced_period)
                .min(paced_period)
        } else {
            0
        };
        let wake_at_pc_ns = now_pc_ns.saturating_add(sleep_ns);
        let target_vsync_pc_ns = u64::try_from(target_vsync.max(0)).unwrap_or(u64::MAX);
        self.last_target_vsync_pc_ns = Some(target_vsync_pc_ns);

        PhaseSyncDecision {
            sleep_ns,
            wake_at_pc_ns,
            target_vsync_pc_ns,
            lead_ns: lead,
            phase_aligned: true,
            overrun,
        }
    }
}

/// Snaps `value` to the nearest point `anchor + k * period`.
fn snap_to_lattice(value: i128, anchor: i128, period: i128) -> i128 {
    let diff = value - anchor;
    let half = period / 2;
    let k = if diff >= 0 {
        (diff + half) / period
    } else {
        (diff - half) / period
    };
    anchor + k * period
}

/// Returns the smallest `anchor + k * period >= target`.
fn first_lattice_at_or_after(target: i128, anchor: i128, period: i128) -> i128 {
    let diff = target - anchor;
    let k = diff.div_euclid(period) + i128::from(diff.rem_euclid(period) != 0);
    anchor + k * period
}

#[cfg(test)]
mod tests {
    use super::*;

    const HZ72_NS: u64 = 13_888_889;

    /// Simulates an end-to-end PCVR + SSW pipeline across one phase offset and
    /// returns `(median_action_latency_ms, mean_quest_queue_ms, misses)`.
    fn simulate_locked_half(phase_offset_ns: u64, phase_sync: bool) -> (f64, f64, u64) {
        let mut pacer = PhaseSyncPacer::default();
        let render_ns = 15_000_000_u64;
        let tail_ns = 14_000_000_u64; // encode + net + decode
        let vsync_anchor = 1_000_000_000_u64;
        let mut now = vsync_anchor + phase_offset_ns;
        let mut action_latencies_ms = Vec::new();
        let mut queue_waits_ms = Vec::new();
        let mut misses = 0_u64;

        for frame in 0..80 {
            // Small ±0.3 ms deterministic jitter
            let jitter = ((frame % 5) as i64 - 2) * 150_000;
            let actual_render = (render_ns as i64 + jitter) as u64;
            let actual_tail = (tail_ns as i64 + jitter / 2) as u64;
            let decision = pacer.plan_wake(PhaseSyncInput {
                now_pc_ns: now,
                refresh_period_ns: HZ72_NS,
                pace_divisor: 2,
                phase_sync_enabled: phase_sync,
                vsync_anchor_pc_ns: Some(vsync_anchor),
                mapping_uncertainty_ns: 400_000,
                safety_margin_override_ns: 0,
            });
            now = now.saturating_add(decision.sleep_ns);
            pacer.record_wake(now);
            let sample_time = now;

            // Game renders & submits, then encode+net+decode arrives at Quest.
            let submit_time = sample_time + actual_render;
            let decoded_at = submit_time + actual_tail;
            // First Quest VSync strictly after decoded_at
            let presented_vsync = first_lattice_at_or_after(
                i128::from(decoded_at),
                i128::from(vsync_anchor),
                i128::from(HZ72_NS),
            ) as u64;
            let queue_wait = presented_vsync.saturating_sub(decoded_at);
            let missed = decision.phase_aligned && presented_vsync > decision.target_vsync_pc_ns;

            pacer.observe_render(actual_render, missed || decision.overrun);
            pacer.observe_pipeline_tail(actual_tail);
            now = submit_time;

            // Measure steady state after warmup
            if frame >= 20 {
                // Action sampled at WaitGetPoses is shown at presented_vsync and
                // held across the synthesized refresh (mean +0.5 refresh).
                let action_ms = (presented_vsync - sample_time) as f64 / 1e6;
                action_latencies_ms.push(action_ms);
                queue_waits_ms.push(queue_wait as f64 / 1e6);
                if missed {
                    misses += 1;
                }
            }
        }
        action_latencies_ms.sort_by(|a, b| a.total_cmp(b));
        let p50 = action_latencies_ms[action_latencies_ms.len() / 2];
        let mean_q = queue_waits_ms.iter().sum::<f64>() / queue_waits_ms.len() as f64;
        (p50, mean_q, misses)
    }

    #[test]
    fn phase_sync_eliminates_worst_phase_vsync_queue_wait_under_locked_half() {
        let mut unaligned_worst = 0.0_f64;
        let mut aligned_worst = 0.0_f64;
        let mut unaligned_sum = 0.0_f64;
        let mut aligned_sum = 0.0_f64;

        for phase_ms in 0..14 {
            let phase_ns = phase_ms * 1_000_000;
            let (un_p50, _, _) = simulate_locked_half(phase_ns, false);
            let (al_p50, al_q, misses) = simulate_locked_half(phase_ns, true);
            assert_eq!(misses, 0, "phase {phase_ms}ms missed VSync");
            assert!(
                al_q < 5.5,
                "phase {phase_ms}ms left excessive Quest queue wait: {al_q:.2} ms"
            );
            unaligned_worst = unaligned_worst.max(un_p50);
            aligned_worst = aligned_worst.max(al_p50);
            unaligned_sum += un_p50;
            aligned_sum += al_p50;
        }

        let unaligned_mean = unaligned_sum / 14.0;
        let aligned_mean = aligned_sum / 14.0;
        assert!(
            unaligned_worst - aligned_worst > 5.0,
            "expected >5 ms worst-phase latency win, got unaligned={unaligned_worst:.2}ms vs aligned={aligned_worst:.2}ms"
        );
        assert!(
            aligned_mean < unaligned_mean,
            "expected lower average latency: aligned={aligned_mean:.2}ms vs unaligned={unaligned_mean:.2}ms"
        );
    }

    #[test]
    fn phase_sync_reacts_quickly_to_gpu_spike_and_recovers_without_oscillation() {
        let mut pacer = PhaseSyncPacer::default();
        pacer.observe_pipeline_tail(10_000_000);
        for _ in 0..20 {
            pacer.observe_render(8_000_000, false);
        }
        let baseline_lead = pacer.current_lead_ns(HZ72_NS, 1, 0, 0);
        assert!(baseline_lead < 23_000_000, "baseline={baseline_lead}");

        // Sudden GPU load spike from 8 ms -> 16 ms
        for _ in 0..3 {
            pacer.observe_render(16_000_000, false);
        }
        let spike_lead = pacer.current_lead_ns(HZ72_NS, 1, 0, 0);
        assert!(
            spike_lead > baseline_lead + 5_000_000,
            "lead did not react fast enough: {baseline_lead} -> {spike_lead}"
        );

        // Smooth decay once load returns to 8 ms
        for _ in 0..60 {
            pacer.observe_render(8_000_000, false);
        }
        let recovered_lead = pacer.current_lead_ns(HZ72_NS, 1, 0, 0);
        assert!(
            recovered_lead < 23_500_000,
            "lead failed to recover: {recovered_lead}"
        );
    }

    #[test]
    fn stalls_do_not_poison_phase_sync_ewma() {
        let mut pacer = PhaseSyncPacer::default();
        pacer.observe_pipeline_tail(10_000_000);
        for _ in 0..15 {
            pacer.observe_render(9_000_000, false);
        }
        let before = pacer.current_lead_ns(HZ72_NS, 1, 0, 0);
        // 300 ms world-load hitch
        pacer.observe_render(300_000_000, true);
        let after = pacer.current_lead_ns(HZ72_NS, 1, 0, 0);
        assert_eq!(before, after);
    }

    #[test]
    fn fallback_without_anchor_matches_constant_period_pacing() {
        let mut pacer = PhaseSyncPacer::default();
        let d0 = pacer.plan_wake(PhaseSyncInput {
            now_pc_ns: 100_000_000,
            refresh_period_ns: HZ72_NS,
            pace_divisor: 2,
            phase_sync_enabled: true,
            vsync_anchor_pc_ns: None,
            mapping_uncertainty_ns: 0,
            safety_margin_override_ns: 0,
        });
        assert!(!d0.phase_aligned);
        assert_eq!(d0.sleep_ns, 0);
        pacer.record_wake(100_000_000);

        let d1 = pacer.plan_wake(PhaseSyncInput {
            now_pc_ns: 110_000_000,
            refresh_period_ns: HZ72_NS,
            pace_divisor: 2,
            phase_sync_enabled: true,
            vsync_anchor_pc_ns: None,
            mapping_uncertainty_ns: 0,
            safety_margin_override_ns: 0,
        });
        assert!(!d1.phase_aligned);
        assert_eq!(d1.sleep_ns, HZ72_NS * 2 - 10_000_000);
        assert!(!d1.overrun);
    }
}
