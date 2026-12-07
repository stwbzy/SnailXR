//! FPS cap for VR games.
//!
//! The cap paces the *game* (the frames the OpenVR runtime asks the application
//! for). It never touches the desktop capture / monitor path: a [`FrameLimiter`]
//! asked about [`FrameSource::Desktop`] always answers "no delay" and keeps no state.
//!
//! The limiter returns a *delay* instead of dropping frames: holding the game back
//! before it starts rendering saves the GPU work, which is the point of the cap.

/// Lowest cap accepted.
pub const MIN_FPS_CAP: u16 = 10;
/// Highest cap accepted (Quest 3S top refresh rate).
pub const MAX_FPS_CAP: u16 = 144;

/// A validated frame-rate cap in hertz.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FpsCap(u16);

impl FpsCap {
    /// Creates a cap in [`MIN_FPS_CAP`]..=[`MAX_FPS_CAP`].
    pub const fn new(hz: u16) -> Option<Self> {
        if hz < MIN_FPS_CAP || hz > MAX_FPS_CAP {
            None
        } else {
            Some(Self(hz))
        }
    }

    /// The cap in hertz.
    pub const fn hz(self) -> u16 {
        self.0
    }

    /// Frame interval in nanoseconds (rounded to nearest).
    pub const fn interval_ns(self) -> u64 {
        (1_000_000_000 + (self.0 as u64) / 2) / (self.0 as u64)
    }

    /// Smallest whole number of display refreshes per game frame that does not
    /// exceed the cap, e.g. 90 Hz with a 30 fps cap → 3 (locked-third pacing).
    /// A cap at or above the refresh rate gives 1.
    pub const fn display_divisor(self, refresh_hz: u16) -> u16 {
        if refresh_hz == 0 || self.0 >= refresh_hz {
            1
        } else {
            refresh_hz.div_ceil(self.0)
        }
    }

    /// The frame rate the game actually runs at when paced in whole display
    /// refreshes (`refresh_hz / divisor`, rounded down).
    pub const fn effective_hz(self, refresh_hz: u16) -> u16 {
        if refresh_hz == 0 {
            self.0
        } else {
            refresh_hz / self.display_divisor(refresh_hz)
        }
    }
}

/// Where a frame comes from.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FrameSource {
    /// A frame requested by a VR game. Subject to the cap.
    VrGame,
    /// A frame of the desktop / monitor stream. Never limited.
    Desktop,
}

/// Deadline-based frame pacer.
///
/// Call [`FrameLimiter::delay_before_frame`] once per frame, right before the game
/// is allowed to start it, and sleep for the returned time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameLimiter {
    cap: Option<FpsCap>,
    next_start_ns: u64,
}

impl FrameLimiter {
    /// An uncapped limiter.
    pub const fn new() -> Self {
        Self {
            cap: None,
            next_start_ns: 0,
        }
    }

    /// The active cap, if any.
    pub const fn cap(&self) -> Option<FpsCap> {
        self.cap
    }

    /// Sets or clears the cap. The pacing restarts at `now_ns`: the next frame is
    /// not delayed.
    pub fn set_cap(&mut self, cap: Option<FpsCap>, now_ns: u64) {
        self.cap = cap;
        self.next_start_ns = now_ns;
    }

    /// How long to hold the next frame of `source` so that frame starts are at
    /// least one cap interval apart. Zero when there is no cap, for the desktop,
    /// and when the game is already slower than the cap (no burst to catch up).
    pub fn delay_before_frame(&mut self, source: FrameSource, now_ns: u64) -> u64 {
        if source == FrameSource::Desktop {
            return 0;
        }
        let Some(cap) = self.cap else {
            return 0;
        };
        let start = now_ns.max(self.next_start_ns);
        self.next_start_ns = start.saturating_add(cap.interval_ns());
        start - now_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cap(hz: u16) -> FpsCap {
        FpsCap::new(hz).unwrap()
    }

    #[test]
    fn cap_range_is_checked() {
        assert!(FpsCap::new(MIN_FPS_CAP - 1).is_none());
        assert!(FpsCap::new(MAX_FPS_CAP + 1).is_none());
        assert_eq!(cap(MIN_FPS_CAP).hz(), MIN_FPS_CAP);
        assert_eq!(cap(MAX_FPS_CAP).hz(), MAX_FPS_CAP);
    }

    #[test]
    fn display_divisor_never_exceeds_the_cap() {
        assert_eq!(cap(30).display_divisor(90), 3);
        assert_eq!(cap(30).effective_hz(90), 30);
        assert_eq!(cap(45).display_divisor(90), 2);
        assert_eq!(cap(40).display_divisor(90), 3); // 90/2 = 45 > 40
        assert_eq!(cap(40).effective_hz(90), 30);
        assert_eq!(cap(60).display_divisor(60), 1);
        assert_eq!(cap(120).display_divisor(72), 1);
        assert_eq!(cap(120).effective_hz(72), 72);
        assert_eq!(cap(30).display_divisor(0), 1);
    }

    #[test]
    fn game_frames_are_spaced_by_the_cap_interval() {
        let mut limiter = FrameLimiter::new();
        limiter.set_cap(Some(cap(30)), 0);
        let interval = cap(30).interval_ns();
        assert_eq!(limiter.cap(), Some(cap(30)));

        // The game asks for frames instantly after finishing the previous one.
        let mut now = 0;
        let mut starts = Vec::new();
        for _ in 0..5 {
            now += limiter.delay_before_frame(FrameSource::VrGame, now);
            starts.push(now);
            now += 2_000_000; // 2 ms of work
        }
        for pair in starts.windows(2) {
            assert_eq!(pair[1] - pair[0], interval);
        }
    }

    #[test]
    fn slow_game_is_not_delayed_and_does_not_burst_afterwards() {
        let mut limiter = FrameLimiter::new();
        limiter.set_cap(Some(cap(30)), 0);
        let interval = cap(30).interval_ns();
        assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, 0), 0);
        // The next frame is requested 5 intervals late: no delay…
        let late = 5 * interval;
        assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, late), 0);
        // …and the one right after still waits a full interval (no catch-up burst).
        assert_eq!(
            limiter.delay_before_frame(FrameSource::VrGame, late),
            interval
        );
    }

    #[test]
    fn desktop_frames_are_never_limited_and_do_not_disturb_the_game_pacing() {
        let mut limiter = FrameLimiter::new();
        limiter.set_cap(Some(cap(10)), 0);
        assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, 0), 0);
        let expected = limiter.delay_before_frame(FrameSource::VrGame, 1);
        // Reset to the same point and interleave desktop frames.
        limiter.set_cap(Some(cap(10)), 0);
        assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, 0), 0);
        for t in 0..50 {
            assert_eq!(limiter.delay_before_frame(FrameSource::Desktop, t), 0);
        }
        assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, 1), expected);
    }

    #[test]
    fn no_cap_means_no_delay() {
        let mut limiter = FrameLimiter::new();
        for t in 0..10 {
            assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, t), 0);
        }
        assert_eq!(limiter.cap(), None);
        limiter.set_cap(Some(cap(30)), 100);
        limiter.set_cap(None, 200);
        assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, 200), 0);
    }
}
