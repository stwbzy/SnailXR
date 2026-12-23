//! How many bytes each game frame gets (VQ-1, `docs/plans/VIDEO_QUALITY_BITRATE_PLAN.md`).
//!
//! The encoder splits the bitrate among `refresh` frames a second. A game that runs slower
//! leaves part of the bitrate unused exactly when it needs it most, so each frame gets
//! `bitrate / real fps` instead. Above some size, though, a frame only takes longer to decode:
//! the budget stops at a cap that follows the decode time the headset reports.
#![forbid(unsafe_code)]

use std::time::{Duration, Instant};

use snail_telemetry::{LatencySummary, LatencyWindow, MAX_LATENCY_SAMPLES};

/// Game frame intervals averaged into the real frame rate.
const GAPS: usize = 16;
/// A longer pause is a loading screen, not a frame rate.
const MAX_GAP_NS: u64 = 250_000_000;
/// Closer than this to the refresh rate counts as full rate.
const FULL_RATE: f32 = 0.97;
/// Smaller changes are not worth telling the encoder.
const DEADBAND: f32 = 0.05;
/// Minimum wait before a frame gets more bytes; less is applied at once.
const RAISE_HOLD: Duration = Duration::from_millis(500);

/// Decode p95 aimed for: this much of a refresh interval, and never over 10 ms.
const DECODE_GOAL_OF_INTERVAL: f32 = 0.72;
const DECODE_GOAL_MAX_MS: f32 = 10.0;
/// Decode p95 of an almost empty frame, and what each kB adds (Quest 3S, AV1 3200x1792,
/// 2026-12-21). Only the starting point: the headset's own numbers take over.
const DECODE_BASE_MS: f32 = 3.4;
const DECODE_MS_PER_KB: f32 = 0.0423;
/// The encoder goes over its target in busy scenes, so start a little lower.
const START_MARGIN: f32 = 0.9;
/// The cap never drops below the share of this bitrate at the full rate.
const FLOOR_BITRATE_BPS: f32 = 60_000_000.0;
const MAX_CAP_BYTES: f32 = 260_000.0;

/// State of the budget, for `TELEM` and `budget status`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameBudgetStats {
    /// Off, or an encoder without a separate rate control bitrate.
    pub active: bool,
    /// Rate the game delivers frames at, in millihertz.
    pub game_millifps: u32,
    /// Bytes the rate control aims for in each frame.
    pub budget_bytes: u32,
    pub cap_bytes: u32,
    /// The cap, not the bitrate, sets the budget.
    pub capped: bool,
    /// Sizes of the recent game frames, in bytes.
    pub frame_bytes: Option<LatencySummary>,
}

impl FrameBudgetStats {
    /// One short group for the telemetry line.
    pub fn summary(&self) -> String {
        let fps = f64::from(self.game_millifps) / 1_000.0;
        let kb = |bytes: i64| bytes as f64 / 1_000.0;
        let sizes = self.frame_bytes.map_or_else(
            || "kB=None".to_owned(),
            |s| {
                format!(
                    "kB={:.0}/{:.0}/{:.0}",
                    kb(s.p50_ns),
                    kb(s.p95_ns),
                    kb(s.maximum_ns)
                )
            },
        );
        let state = match (self.active, self.capped) {
            (false, _) => "off",
            (true, true) => "decode",
            (true, false) => "bitrate",
        };
        format!(
            "video=(fps={fps:.1} {sizes} budget={:.0} cap={:.0} limit={state})",
            kb(i64::from(self.budget_bytes)),
            kb(i64::from(self.cap_bytes)),
        )
    }
}

/// What the budget needs to know about the stream.
#[derive(Clone, Copy, Debug)]
pub struct StreamRate {
    pub bitrate_bps: u32,
    /// Frame rate the encoder was told (the headset's refresh rate).
    pub fps_num: u32,
    /// The game is held back on purpose (sleep mode): the frames it skips are saved, not
    /// spent on the others.
    pub saving: bool,
}

#[derive(Debug)]
pub struct FrameBudget {
    enabled: bool,
    gaps: [u64; GAPS],
    next_gap: usize,
    seen_gaps: usize,
    fps_num: u32,
    cap_bytes: f32,
    /// Headset decode count from which its window holds only frames of the current budget.
    fresh_decode_at: Option<u64>,
    last_decode_total: u64,
    changed_at: Option<Instant>,
    sizes: LatencyWindow,
    stats: FrameBudgetStats,
}

impl FrameBudget {
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            gaps: [0; GAPS],
            next_gap: 0,
            seen_gaps: 0,
            fps_num: 0,
            cap_bytes: 0.0,
            fresh_decode_at: None,
            last_decode_total: 0,
            changed_at: None,
            sizes: LatencyWindow::default(),
            stats: FrameBudgetStats::default(),
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Time since the previous game frame (`None` for the first one).
    pub fn observe_gap(&mut self, gap_ns: Option<u64>) {
        match gap_ns {
            Some(gap) if gap <= MAX_GAP_NS => {
                self.gaps[self.next_gap] = gap;
                self.next_gap = (self.next_gap + 1) % GAPS;
                self.seen_gaps = (self.seen_gaps + 1).min(GAPS);
            }
            _ => (self.next_gap, self.seen_gaps) = (0, 0),
        }
    }

    pub fn observe_frame(&mut self, bytes: usize) {
        self.sizes.observe(i64::try_from(bytes).unwrap_or(i64::MAX));
    }

    /// Rate the encoder must work to for the next frame, or `None` to leave it at `current_bps`.
    pub fn next_rate(&mut self, stream: StreamRate, current_bps: u32, now: Instant) -> Option<u32> {
        let refresh = stream.fps_num.max(1) as f32;
        if self.fps_num != stream.fps_num {
            self.fps_num = stream.fps_num;
            self.cap_bytes = start_cap(refresh);
            self.wait_for_fresh_decode();
        }
        let fps = self.game_fps(refresh);
        let share = stream.bitrate_bps as f32 / 8.0 / if stream.saving { refresh } else { fps };
        let capped = self.enabled && share > self.cap_bytes;
        let budget = if capped { self.cap_bytes } else { share };
        let wanted =
            if !self.enabled || (budget * 8.0 * refresh).round() == stream.bitrate_bps as f32 {
                stream.bitrate_bps
            } else {
                (budget * 8.0 * refresh) as u32
            };
        self.stats.active = self.enabled;
        self.stats.game_millifps = (fps * 1_000.0) as u32;
        self.stats.cap_bytes = self.cap_bytes as u32;
        self.stats.capped = capped;
        let change = wanted as f32 / current_bps.max(1) as f32 - 1.0;
        // The nominal bitrate and the cap stay put, so they are reached exactly.
        let settle = wanted != current_bps && (capped || wanted == stream.bitrate_bps);
        let held = change > 0.0
            && self
                .changed_at
                .is_some_and(|at| now.saturating_duration_since(at) < RAISE_HOLD);
        let apply = (change.abs() >= DEADBAND || settle) && !held;
        let rate = if apply { wanted } else { current_bps };
        self.stats.budget_bytes = (rate as f32 / 8.0 / refresh) as u32;
        if !apply {
            return None;
        }
        self.changed_at = Some(now);
        self.wait_for_fresh_decode();
        Some(wanted)
    }

    /// Moves the cap towards the size the headset decodes within its goal. Its percentiles
    /// cover the last [`MAX_LATENCY_SAMPLES`] frames, so each step waits until all of them
    /// were sent under the current budget.
    pub fn observe_decode(&mut self, decode: LatencySummary) {
        let total = decode.total_observations;
        if total < self.last_decode_total {
            // A new session counts from zero.
            self.wait_for_fresh_decode();
        }
        self.last_decode_total = total;
        let fresh_at = *self
            .fresh_decode_at
            .get_or_insert(total + MAX_LATENCY_SAMPLES as u64);
        if !self.enabled || self.fps_num == 0 || total < fresh_at {
            return;
        }
        let refresh = self.fps_num as f32;
        let goal = decode_goal_ms(refresh);
        let p95 = decode.p95_ns as f32 / 1_000_000.0;
        let slow = p95 > goal * 1.05;
        // A fast decode says nothing about the cap unless the cap was in use.
        let room = p95 < goal * 0.9 && self.stats.capped;
        if !slow && !room {
            return;
        }
        let ratio = (goal - DECODE_BASE_MS) / (p95 - DECODE_BASE_MS).max(0.1);
        let floor = floor_bytes(refresh);
        self.cap_bytes =
            (self.cap_bytes * ratio.clamp(0.8, 1.1)).clamp(floor, MAX_CAP_BYTES.max(floor));
        self.wait_for_fresh_decode();
    }

    /// Current state; sorts the recent frame sizes, so not for every frame.
    pub fn stats(&self) -> FrameBudgetStats {
        FrameBudgetStats {
            frame_bytes: self.sizes.summary(),
            ..self.stats
        }
    }

    fn wait_for_fresh_decode(&mut self) {
        self.fresh_decode_at = None;
    }

    fn game_fps(&self, refresh: f32) -> f32 {
        if self.seen_gaps < GAPS / 2 {
            return refresh;
        }
        let total: u64 = self.gaps[..self.seen_gaps].iter().sum();
        let fps = self.seen_gaps as f32 * 1e9 / total.max(1) as f32;
        if fps >= refresh * FULL_RATE {
            refresh
        } else {
            fps
        }
    }
}

fn decode_goal_ms(refresh: f32) -> f32 {
    (DECODE_GOAL_OF_INTERVAL * 1_000.0 / refresh).min(DECODE_GOAL_MAX_MS)
}

fn floor_bytes(refresh: f32) -> f32 {
    FLOOR_BITRATE_BPS / 8.0 / refresh
}

fn start_cap(refresh: f32) -> f32 {
    let bytes = (decode_goal_ms(refresh) - DECODE_BASE_MS) / DECODE_MS_PER_KB * 1_000.0;
    let floor = floor_bytes(refresh);
    (bytes * START_MARGIN).clamp(floor, MAX_CAP_BYTES.max(floor))
}

/// `SNAILXR_FRAME_BUDGET=off` keeps the encoder at an even share of the bitrate.
pub(super) fn enabled_from_env() -> bool {
    !matches!(
        std::env::var("SNAILXR_FRAME_BUDGET")
            .as_deref()
            .map(str::trim),
        Ok("0" | "off" | "false" | "no")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    fn stream(mbps: u32) -> StreamRate {
        StreamRate {
            bitrate_bps: mbps * 1_000_000,
            fps_num: 72,
            saving: false,
        }
    }

    fn decode(total: u64, p95_ms: f64) -> LatencySummary {
        LatencySummary {
            total_observations: total,
            retained_observations: 512,
            p95_ns: (p95_ms * 1e6) as i64,
            ..LatencySummary::default()
        }
    }

    /// Runs `frames` game frames `gap_ms` apart and returns the rate the encoder ends at.
    fn play(
        budget: &mut FrameBudget,
        rate: StreamRate,
        gap_ms: f64,
        frames: u32,
        now: &mut Instant,
        mut current: u32,
    ) -> u32 {
        for _ in 0..frames {
            *now += Duration::from_nanos((gap_ms * 1e6) as u64);
            budget.observe_gap(Some((gap_ms * 1e6) as u64));
            current = budget.next_rate(rate, current, *now).unwrap_or(current);
        }
        current
    }

    fn kb(rate: u32) -> u32 {
        rate / 8 / 72 / 1_000
    }

    #[test]
    fn at_full_rate_and_normal_bitrate_nothing_changes() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        let rate = play(&mut budget, stream(61), 13.9, 300, &mut now, 61_000_000);
        assert_eq!(rate, 61_000_000);
        assert!(!budget.stats().capped);
    }

    #[test]
    fn a_slow_game_gets_the_bitrate_its_missing_frames_leave() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        // 61 Mbps at 60 fps: 127 kB a frame instead of 106.
        let rate = play(&mut budget, stream(61), 16.67, 120, &mut now, 61_000_000);
        assert_eq!(kb(rate), 127);
        // At 30 fps it would be 254 kB: the cap holds it.
        let rate = play(&mut budget, stream(61), 33.3, 120, &mut now, rate);
        assert_eq!(kb(rate), 140);
        assert!(budget.stats().capped);
        // Back at full rate, back to the exact bitrate.
        let rate = play(&mut budget, stream(61), 13.9, 120, &mut now, rate);
        assert_eq!(rate, 61_000_000);
    }

    #[test]
    fn a_huge_bitrate_stops_at_the_cap_and_the_decode_time_moves_it() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        let rate = play(&mut budget, stream(200), 13.9, 120, &mut now, 200_000_000);
        assert_eq!(kb(rate), 140);
        // Old samples in the headset's window do not count.
        budget.observe_decode(decode(1_000, 13.0));
        budget.observe_decode(decode(1_500, 13.0));
        assert_eq!(budget.cap_bytes as u32, start_cap(72.0) as u32);
        budget.observe_decode(decode(1_512, 13.0));
        let rate = play(&mut budget, stream(200), 13.9, 120, &mut now, rate);
        assert_eq!(kb(rate), 112);
        // Always slow: never under the share of 60 Mbps.
        for step in 2..40 {
            budget.observe_decode(decode(step * 1_000, 20.0));
        }
        assert_eq!(budget.cap_bytes as u32, floor_bytes(72.0) as u32);
        let rate = play(&mut budget, stream(200), 13.9, 120, &mut now, rate);
        // A fast headset gets more, up to the limit.
        for step in 40..200 {
            budget.observe_decode(decode(step * 1_000, 5.0));
        }
        let rate = play(&mut budget, stream(400), 13.9, 120, &mut now, rate);
        assert_eq!(kb(rate), 260);
    }

    #[test]
    fn a_fast_decode_does_not_raise_a_cap_nobody_reaches() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        play(&mut budget, stream(61), 13.9, 120, &mut now, 61_000_000);
        for step in 1..20 {
            budget.observe_decode(decode(step * 1_000, 5.0));
        }
        assert_eq!(budget.cap_bytes as u32, start_cap(72.0) as u32);
    }

    #[test]
    fn a_new_headset_session_starts_its_window_again() {
        let mut budget = FrameBudget::new(true);
        budget.next_rate(stream(200), 200_000_000, Instant::now());
        budget.observe_decode(decode(90_000, 13.0));
        budget.observe_decode(decode(100, 13.0));
        budget.observe_decode(decode(600, 13.0));
        assert_eq!(budget.cap_bytes as u32, start_cap(72.0) as u32);
        budget.observe_decode(decode(612, 13.0));
        assert!((budget.cap_bytes as u32) < start_cap(72.0) as u32);
    }

    #[test]
    fn an_uneven_game_does_not_flood_the_encoder_with_changes() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        let (mut current, mut changes) = (61_000_000, 0);
        // Ten seconds alternating one and two refresh intervals.
        for frame in 0..480_u64 {
            let gap = if frame % 2 == 0 {
                13_900_000
            } else {
                27_800_000
            };
            now += Duration::from_nanos(gap);
            budget.observe_gap(Some(gap));
            if let Some(rate) = budget.next_rate(stream(61), current, now) {
                (current, changes) = (rate, changes + 1);
            }
        }
        assert!(changes <= 2, "{changes} changes");
    }

    #[test]
    fn loading_sleep_mode_and_off_keep_the_even_share() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        // A pause of a second is not one frame per second.
        let rate = play(&mut budget, stream(61), 13.9, 60, &mut now, 61_000_000);
        budget.observe_gap(Some(1_000 * MS));
        assert_eq!(budget.next_rate(stream(61), rate, now), None);

        let sleeping = StreamRate {
            saving: true,
            ..stream(61)
        };
        let rate = play(&mut budget, sleeping, 41.7, 120, &mut now, rate);
        assert_eq!(rate, 61_000_000);

        let rate = play(&mut budget, stream(61), 33.3, 120, &mut now, rate);
        assert_eq!(kb(rate), 140);
        budget.set_enabled(false);
        now += RAISE_HOLD;
        assert_eq!(budget.next_rate(stream(61), rate, now), Some(61_000_000));
        assert!(!budget.stats().active);
    }

    #[test]
    fn faster_displays_get_smaller_frames() {
        assert_eq!(decode_goal_ms(72.0), 10.0);
        assert!(start_cap(120.0) < start_cap(90.0) && start_cap(90.0) < start_cap(72.0));
        assert!(start_cap(120.0) >= floor_bytes(120.0));
    }

    #[test]
    fn the_summary_names_what_limits_the_frame() {
        let (mut budget, mut now) = (FrameBudget::new(true), Instant::now());
        play(&mut budget, stream(61), 33.3, 120, &mut now, 61_000_000);
        budget.observe_frame(138_000);
        assert_eq!(
            budget.stats().summary(),
            "video=(fps=30.0 kB=138/138/138 budget=140 cap=140 limit=decode)"
        );
        assert!(FrameBudgetStats::default()
            .summary()
            .ends_with("limit=off)"));
    }
}
