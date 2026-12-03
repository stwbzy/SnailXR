//! The springs everything in the window moves on: the same physics as the approved prototype.

/// Longest integration step; a late frame is split.
const STEP: f32 = 0.006;
/// Frames later than this are treated as this late: a window that was hidden must not jump.
pub const MAX_DT: f32 = 0.05;

/// A number on its way to `target`.
#[derive(Clone, Copy, Debug)]
pub struct Spring {
    /// Where it is.
    pub x: f32,
    /// Its speed, per second.
    pub v: f32,
    /// Where it goes.
    pub target: f32,
    /// Oscillations per second.
    pub frequency: f32,
    /// 1 = no overshoot; less bounces.
    pub damping: f32,
}

impl Spring {
    /// At rest on `x`.
    pub const fn new(x: f32, frequency: f32, damping: f32) -> Self {
        Self {
            x,
            v: 0.0,
            target: x,
            frequency,
            damping,
        }
    }

    /// Moves it `dt` seconds. With `calm` (reduced motion) it eases to the target, never past it.
    pub fn step(&mut self, dt: f32, calm: bool) {
        if calm {
            self.x += (self.target - self.x) * (dt * 14.0).min(1.0);
            self.v = 0.0;
            if (self.target - self.x).abs() < 0.01 * (1.0 + self.target.abs()) {
                self.x = self.target;
            }
            return;
        }
        let steps = (dt / STEP).ceil().max(1.0);
        let h = dt / steps;
        let w = std::f32::consts::TAU * self.frequency;
        for _ in 0..steps as u32 {
            self.v += (w * w * (self.target - self.x) - 2.0 * self.damping * w * self.v) * h;
            self.x += self.v * h;
        }
    }

    /// It is there and still, within `tolerance`.
    pub fn settled(&self, tolerance: f32) -> bool {
        (self.target - self.x).abs() < tolerance && self.v.abs() < tolerance * 10.0
    }

    /// Puts it on its target at once.
    pub fn snap(&mut self) {
        self.x = self.target;
        self.v = 0.0;
    }

    /// Steps, and lands exactly once it is within `tolerance`. Returns whether it still moves.
    pub fn run(&mut self, dt: f32, calm: bool, tolerance: f32) -> bool {
        self.step(dt, calm);
        if self.settled(tolerance) {
            self.snap();
            return false;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_overshoots_and_lands_exactly_whatever_the_frame_rate() {
        for fps in [30.0, 60.0, 144.0] {
            let mut spring = Spring::new(0.0, 1.35, 0.5);
            spring.target = 100.0;
            let (mut peak, mut time) = (0.0_f32, 0.0);
            while spring.run(1.0 / fps, false, 0.05) {
                peak = peak.max(spring.x);
                time += 1.0 / fps;
                assert!(time < 4.0, "never lands at {fps} fps");
            }
            assert_eq!(spring.x, 100.0);
            assert!((108.0..125.0).contains(&peak), "{fps} fps: peak {peak}");
        }
    }

    #[test]
    fn a_calm_spring_never_passes_the_target() {
        let mut spring = Spring::new(0.0, 1.35, 0.2);
        spring.target = 10.0;
        for _ in 0..200 {
            spring.run(1.0 / 60.0, true, 0.01);
            assert!(spring.x <= 10.0);
        }
        assert_eq!(spring.x, 10.0);
    }
}
