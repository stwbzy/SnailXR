//! Where the frames the headset shows come from, per second, for `ctl status --json`.
//!
//! The game's frames are counted here (encoded game frames, desktop excluded). The synthesized
//! ones are counted by the headset, which sends a running total about once a second
//! (`SswTelemetry`). What neither covers is a refresh that repeated the last frame; the reader
//! gets that by subtracting from the refresh rate.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How often the game's counter is worth reading.
pub const SAMPLE_EVERY: Duration = Duration::from_millis(200);
/// Length of the window the game's rate is measured over.
const WINDOW: Duration = Duration::from_millis(1_200);
/// Headset totals that stopped moving for this long mean nothing is being synthesized.
const STALE: Duration = Duration::from_secs(3);

/// Rates over the last second or so.
#[derive(Debug, Default)]
pub struct FrameRates {
    game: VecDeque<(Instant, u64)>,
    bytes: VecDeque<(Instant, u64)>,
    /// Last headset total, when it changed, and the rate since the one before.
    synth: Option<(Instant, u32, f32)>,
}

impl FrameRates {
    /// Takes the running totals: game frames encoded, and frames the headset synthesized (`None`
    /// without an SSW session).
    pub fn observe(&mut self, now: Instant, game_frames: u64, synthesized: Option<u32>) {
        if self
            .game
            .back()
            .is_some_and(|&(_, total)| game_frames < total)
        {
            self.game.clear();
        }
        self.game.push_back((now, game_frames));
        // Keep one sample older than the window, so the rate always spans all of it.
        while self.game.len() > 2 && now.duration_since(self.game[1].0) >= WINDOW {
            self.game.pop_front();
        }
        self.synth = match (synthesized, self.synth) {
            (None, _) => None,
            (Some(total), None) => Some((now, total, 0.0)),
            // A new session starts counting from zero again.
            (Some(total), Some((_, last, _))) if total < last => Some((now, total, 0.0)),
            (Some(total), Some((_, last, _))) if total == last => self.synth,
            (Some(total), Some((at, last, _))) => {
                let seconds = now.duration_since(at).as_secs_f32().max(0.5);
                // After a long quiet spell the total only says how many since then; the headset
                // reports every second, so they happened in the last one.
                let seconds = seconds.min(STALE.as_secs_f32()).min(1.5);
                Some((now, total, (total - last) as f32 / seconds))
            }
        };
    }

    /// Frames per second the game delivers.
    pub fn game_fps(&self) -> f32 {
        let (Some((from, first)), Some((to, last))) = (self.game.front(), self.game.back()) else {
            return 0.0;
        };
        let seconds = to.duration_since(*from).as_secs_f32();
        if seconds < 0.15 {
            return 0.0;
        }
        (last - first) as f32 / seconds
    }

    /// Records the running total of encoded bitstream bytes for live bitrate measurement.
    pub fn observe_bytes(&mut self, now: Instant, encoded_bytes: u64) {
        if self
            .bytes
            .back()
            .is_some_and(|&(_, total)| encoded_bytes < total)
        {
            self.bytes.clear();
        }
        self.bytes.push_back((now, encoded_bytes));
        while self.bytes.len() > 2 && now.duration_since(self.bytes[1].0) >= WINDOW {
            self.bytes.pop_front();
        }
    }

    /// Measured effective live video bitrate in megabits per second over the recent window.
    pub fn effective_bitrate_mbps(&self) -> f64 {
        let (Some((from, first)), Some((to, last))) = (self.bytes.front(), self.bytes.back())
        else {
            return 0.0;
        };
        let seconds = to.duration_since(*from).as_secs_f64();
        if seconds < 0.15 {
            return 0.0;
        }
        (last - first) as f64 * 8.0 / (seconds * 1_000_000.0)
    }

    /// Frames per second the headset synthesizes.
    pub fn synth_fps(&self, now: Instant) -> f32 {
        self.synth
            .filter(|(at, ..)| now.duration_since(*at) < STALE)
            .map_or(0.0, |(_, _, rate)| rate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 70 game frames and 2 synthesized per second, headset totals once a second.
    fn run(rates: &mut FrameRates, start: Instant, seconds: u32, game: u64, synth: u32) -> Instant {
        let mut now = start;
        for step in 0..=seconds * 5 {
            now = start + SAMPLE_EVERY * step;
            let total = game * u64::from(step) / 5;
            rates.observe(now, total, Some(synth * (step / 5)));
        }
        now
    }

    #[test]
    fn splits_a_72_hz_session_into_game_and_synthesized_frames() {
        let mut rates = FrameRates::default();
        let now = run(&mut rates, Instant::now(), 6, 70, 2);
        assert!(
            (rates.game_fps() - 70.0).abs() < 1.0,
            "{}",
            rates.game_fps()
        );
        assert!(
            (rates.synth_fps(now) - 2.0).abs() < 0.2,
            "{}",
            rates.synth_fps(now)
        );
    }

    #[test]
    fn a_game_that_stops_reads_zero_within_the_window() {
        let mut rates = FrameRates::default();
        let mut now = run(&mut rates, Instant::now(), 4, 90, 0);
        for _ in 0..8 {
            now += SAMPLE_EVERY;
            rates.observe(now, 360, Some(0));
        }
        assert_eq!(rates.game_fps(), 0.0);
    }

    #[test]
    fn totals_that_go_back_start_over_and_old_ones_expire() {
        let mut rates = FrameRates::default();
        let mut now = run(&mut rates, Instant::now(), 3, 72, 9);
        assert!(rates.synth_fps(now) > 8.0);
        // The headset reconnects: both counters restart.
        now += SAMPLE_EVERY;
        rates.observe(now, 3, Some(0));
        assert_eq!((rates.game_fps(), rates.synth_fps(now)), (0.0, 0.0));
        now += Duration::from_secs(1);
        rates.observe(now, 75, Some(5));
        assert!(rates.synth_fps(now) > 4.0);
        assert_eq!(rates.synth_fps(now + STALE), 0.0);
        rates.observe(now, 75, None);
        assert_eq!(rates.synth_fps(now), 0.0, "the session ended");
    }

    #[test]
    fn effective_bitrate_tracks_encoded_bytes_window() {
        let mut rates = FrameRates::default();
        let start = Instant::now();
        // 60 Mbps = 7.5 MB/s = 1.5 MB per 200 ms sample.
        let mut total = 0_u64;
        for step in 0..=10 {
            let now = start + SAMPLE_EVERY * step;
            rates.observe_bytes(now, total);
            total += 1_500_000;
        }
        assert!(
            (rates.effective_bitrate_mbps() - 60.0).abs() < 0.5,
            "{}",
            rates.effective_bitrate_mbps()
        );
    }
}
