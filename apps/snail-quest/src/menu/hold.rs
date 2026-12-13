//! Right-stick gesture: holding the right thumbstick click for the threshold
//! (1 s by default) toggles the menu; a tap released within [`TAP_NS`] is a
//! short press (desktop mode when the menu is closed, close when it is open).
//!
//! While the overlay is supported the click never reaches the PC ([`super::gate`]
//! hides it), so nothing here has to consume it. Without the overlay it keeps
//! reaching the game until the gesture fires.

/// A click released before this is a tap, not the start of a hold.
pub(crate) const TAP_NS: u64 = 250_000_000;

/// Timing of the gesture, in nanoseconds of headset monotonic time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct HoldTiming {
    /// Hold time that toggles the menu (0.5–3 s, default 1 s).
    pub threshold_ns: u64,
    /// The progress ring appears only after this, so a tap shows nothing.
    pub ring_delay_ns: u64,
    /// A press released before this counts as a short press.
    pub short_press_ns: u64,
}

impl HoldTiming {
    pub(crate) const fn with_threshold(threshold_ns: u64) -> Self {
        Self {
            threshold_ns,
            ring_delay_ns: TAP_NS,
            short_press_ns: TAP_NS,
        }
    }
}

/// What one update observed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct HoldUpdate {
    /// Fill of the progress ring in [0, 1] while it is visible.
    pub ring: Option<f32>,
    /// The threshold was reached on this update: toggle the menu.
    pub fired: bool,
    /// The stick was released quickly (before `short_press_ns`, without firing).
    pub short_press: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HoldGesture {
    pressed_at: Option<u64>,
    fired: bool,
}

impl HoldGesture {
    /// Forgets the current press (input lost focus or the hand went away).
    /// A press still held afterwards starts counting again from zero.
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn update(&mut self, now_ns: u64, pressed: bool, timing: HoldTiming) -> HoldUpdate {
        let mut update = HoldUpdate::default();
        match (self.pressed_at, pressed) {
            (None, true) => {
                self.pressed_at = Some(now_ns);
                self.fired = false;
            }
            (Some(since), true) => {
                let held = now_ns.saturating_sub(since);
                if !self.fired && held >= timing.threshold_ns {
                    self.fired = true;
                    update.fired = true;
                } else if !self.fired && held >= timing.ring_delay_ns {
                    update.ring = Some((held as f64 / timing.threshold_ns as f64) as f32);
                }
            }
            (Some(since), false) => {
                let held = now_ns.saturating_sub(since);
                update.short_press = !self.fired && held < timing.short_press_ns;
                self.reset();
            }
            (None, false) => {}
        }
        update
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;
    const TIMING: HoldTiming = HoldTiming::with_threshold(1_000 * MS);

    /// Feeds `pressed` at 10 ms steps from `start` to `end` (milliseconds).
    fn run(
        gesture: &mut HoldGesture,
        start: u64,
        end: u64,
        pressed: bool,
    ) -> Vec<(u64, HoldUpdate)> {
        (start / 10..=end / 10)
            .map(|step| {
                let now = step * 10 * MS;
                (now, gesture.update(now, pressed, TIMING))
            })
            .collect()
    }

    #[test]
    fn fires_once_at_the_threshold_with_a_ring_after_a_tap() {
        let mut gesture = HoldGesture::default();
        let updates = run(&mut gesture, 0, 2_000, true);
        let fired: Vec<u64> = updates
            .iter()
            .filter(|(_, update)| update.fired)
            .map(|(now, _)| *now / MS)
            .collect();
        assert_eq!(fired, [1_000]);
        let first_ring = updates
            .iter()
            .find(|(_, update)| update.ring.is_some())
            .unwrap();
        assert_eq!(first_ring.0 / MS, 250);
        assert!((first_ring.1.ring.unwrap() - 0.25).abs() < 1e-3);
        let last_ring = updates
            .iter()
            .rev()
            .find(|(_, update)| update.ring.is_some())
            .unwrap();
        assert_eq!(last_ring.0 / MS, 990);
        assert!(updates[101..]
            .iter()
            .all(|(_, update)| *update == HoldUpdate::default()));
        // Releasing after firing is not a short press.
        let release = gesture.update(2_010 * MS, false, TIMING);
        assert_eq!(release, HoldUpdate::default());
    }

    #[test]
    fn taps_never_fire_and_report_short_presses() {
        let mut gesture = HoldGesture::default();
        for start in [0_u64, 1_000, 2_000] {
            let updates = run(&mut gesture, start, start + 240, true);
            assert!(updates.iter().all(|(_, u)| !u.fired && u.ring.is_none()));
            let release = gesture.update((start + 250) * MS - 1, false, TIMING);
            assert!(release.short_press);
        }
        // A click held a little longer is neither a tap nor a hold: ring, no
        // fire, no short press.
        let updates = run(&mut gesture, 10_000, 10_600, true);
        assert!(updates.iter().all(|(_, u)| !u.fired));
        assert!(updates.last().unwrap().1.ring.is_some());
        let release = gesture.update(10_610 * MS, false, TIMING);
        assert_eq!(release, HoldUpdate::default());
    }

    #[test]
    fn threshold_is_configurable_and_reset_restarts_counting() {
        let timing = HoldTiming::with_threshold(2_000 * MS);
        let mut gesture = HoldGesture::default();
        assert!(!gesture.update(0, true, timing).fired);
        assert!(!gesture.update(1_500 * MS, true, timing).fired);
        gesture.reset();
        assert!(!gesture.update(1_600 * MS, true, timing).fired);
        assert!(!gesture.update(3_500 * MS, true, timing).fired);
        assert!(gesture.update(3_600 * MS, true, timing).fired);
    }

    #[test]
    fn clock_going_backwards_does_not_fire() {
        let mut gesture = HoldGesture::default();
        gesture.update(5_000 * MS, true, TIMING);
        let update = gesture.update(1_000 * MS, true, TIMING);
        assert_eq!(update, HoldUpdate::default());
    }
}
