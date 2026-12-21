//! Causal gait cues from the measured neck pivot and controllers. Contacts
//! are hypotheses, never observations of the feet animated by the solver.

use crate::math::Vec3;

// Time in seconds, distances in lengths of the calibrated leg. The extrema
// require a distinct reversal, which rejects millimetre-scale tracking noise.
const SMOOTH_S: f32 = 0.023;
const PERIOD_S: (f32, f32) = (0.30, 1.05);
const REVERSAL: f32 = 0.0045;
const BOB_MIN: f32 = 0.009;
const BOB_MAX: f32 = 0.095;
const SWAY_MIN: f32 = 0.006;
const SWAY_MAX: f32 = 0.095;
const PLACE_RADIUS: f32 = 0.085;

#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct RhythmSample {
    /// Contacts per second (two per stride), zero before a usable estimate.
    pub(crate) cadence_hz: f32,
    pub(crate) rhythm_confidence: f32,
    pub(crate) side_confidence: f32,
    /// Side of the next expected contact. Only meaningful with side confidence.
    pub(crate) next_right: bool,
    pub(crate) until_contact: f32,
    pub(crate) in_place: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Rhythm {
    previous: Option<Observation>,
    low: Observation,
    peak: Observation,
    valley: Observation,
    age: f32,
    peak_at: f32,
    valley_at: f32,
    falling: bool,
    period: f32,
    confidence: f32,
    side: Option<bool>,
    side_confidence: f32,
    last_sway: Option<bool>,
    in_place: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct Observation {
    neck: Vec3,
    // Positive when the right hand is behind the left in the stance frame.
    arms: Option<f32>,
}

impl Observation {
    fn smooth(self, prev: Self, dt: f32) -> Self {
        let a = 1.0 - (-dt / SMOOTH_S).exp();
        Self {
            neck: prev.neck.lerp(self.neck, a),
            arms: match (prev.arms, self.arms) {
                (Some(p), Some(q)) => Some(p + (q - p) * a),
                // Never treat a disconnected controller as a zero position.
                _ => self.arms,
            },
        }
    }
}

impl Rhythm {
    pub(crate) fn update(
        &mut self,
        head: Vec3,
        hands: [Option<Vec3>; 2],
        right: Vec3,
        leg_length: f32,
        dt: f32,
    ) -> RhythmSample {
        if !head.is_finite() || !(0.2..=2.0).contains(&leg_length) || !(0.0..=0.25).contains(&dt) {
            *self = Self::default();
            return RhythmSample::default();
        }
        let right = right.horizontal().normalize_or(Vec3::RIGHT);
        let arms = match hands {
            [Some(l), Some(r)] if l.is_finite() && r.is_finite() => {
                Some((r - l).dot(right.cross(Vec3::UP)) / leg_length)
            }
            _ => None,
        };
        let raw = Observation {
            neck: head / leg_length,
            arms,
        };
        let Some(prev) = self.previous.filter(|_| dt > 0.0) else {
            return self.restart(raw);
        };
        let obs = raw.smooth(prev, dt);
        self.previous = Some(obs);
        self.age += dt;

        let rise = obs.neck.y - self.low.neck.y;
        if self.age > PERIOD_S.1 + 0.20 || rise.abs() > BOB_MAX {
            return self.restart(obs);
        }
        if !self.falling {
            // Before take-off, keep the latest local minimum. Otherwise a
            // millimetre of quiet jitter could extend the first interval by
            // the entire time spent standing still.
            if rise <= 0.0 || (self.period == 0.0 && rise < REVERSAL && obs.neck.y <= prev.neck.y) {
                return self.restart(obs);
            }
            if obs.neck.y > self.peak.neck.y {
                self.peak = obs;
                self.peak_at = self.age;
            }
            if self.peak.neck.y - obs.neck.y >= REVERSAL {
                if self.peak.neck.y - self.low.neck.y < BOB_MIN {
                    return self.restart(obs);
                }
                self.falling = true;
                self.valley = obs;
                self.valley_at = self.age;
            }
        } else if obs.neck.y < self.valley.neck.y {
            self.valley = obs;
            self.valley_at = self.age;
        } else if obs.neck.y - self.valley.neck.y >= REVERSAL {
            self.complete_wave(right, obs);
        }
        self.sample(obs, right, dt)
    }

    fn restart(&mut self, obs: Observation) -> RhythmSample {
        *self = Self {
            previous: Some(obs),
            low: obs,
            peak: obs,
            ..Self::default()
        };
        RhythmSample::default()
    }

    // A measured low-high-low wave is one contact interval. Backdate the
    // contact to the minimum, not the later frame confirming the reversal.
    fn complete_wave(&mut self, right: Vec3, obs: Observation) {
        let t = self.valley_at;
        let fraction = self.peak_at / t;
        let good = (PERIOD_S.0..=PERIOD_S.1).contains(&t)
            && (0.22..=0.78).contains(&fraction)
            && (BOB_MIN..=BOB_MAX).contains(&(self.peak.neck.y - self.valley.neck.y));
        if !good {
            self.restart(obs);
            return;
        }
        // Subtract linear travel between the two low points. A steady
        // strafe must not look like the person repeatedly loading one foot.
        let line = self.low.neck.lerp(self.valley.neck, fraction);
        let sway = (self.peak.neck - line).dot(right);
        let by_neck = (SWAY_MIN..=SWAY_MAX)
            .contains(&sway.abs())
            .then_some(sway < 0.0);
        let by_hand = self
            .valley
            .arms
            .zip(self.low.arms)
            .and_then(|(end, start)| {
                let swing = end - start;
                (swing.abs() >= 0.065 && swing.abs() < 1.25).then_some(swing > 0.0)
            });
        let consistent = self.period > 0.0 && (t - self.period).abs() < self.period * 0.28;
        self.period = if consistent {
            0.60 * self.period + 0.40 * t
        } else {
            t
        };
        self.confidence = if consistent {
            (self.confidence + 0.24).min(0.96)
        } else if by_hand.is_some() || by_neck.is_some() {
            0.60
        } else {
            0.34
        };
        // In a clean swing, the arm opposite the landing foot is forward.
        // Conflicting evidence is common when changing direction.
        let (landed, certainty) = match (by_neck, by_hand) {
            (Some(a), Some(b)) if a == b => (Some(a), 0.95),
            (Some(_), Some(b)) => (Some(b), 0.38),
            (Some(a), None) => (Some(a), 0.70),
            (None, Some(b)) => (Some(b), 0.62),
            _ => (self.side, self.side_confidence * 0.45),
        };
        self.side = landed.map(|s| !s);
        self.side_confidence = certainty;
        let stationary = (self.valley.neck - self.low.neck).horizontal().length() < PLACE_RADIUS;
        self.last_sway = by_neck.filter(|_| stationary && certainty >= 0.45);
        self.in_place = false;
        self.low = self.valley;
        self.age -= t;
        self.peak = obs;
        self.peak_at = self.age;
        self.falling = false;
    }

    fn sample(&mut self, obs: Observation, right: Vec3, dt: f32) -> RhythmSample {
        let displacement = obs.neck - self.low.neck;
        let lateral = displacement.dot(right);
        // On departure the loaded shoulder moves towards the stance foot.
        // Latch this early hint before the arms pass through neutral.
        if self.period == 0.0 && self.side.is_none() && displacement.y >= 0.0015 {
            let arm = obs.arms.zip(self.low.arms).map_or(0.0, |(a, b)| {
                // A recording can start mid-stride, with arms returning
                // towards neutral instead of starting at rest.
                if a.abs() > 0.06 && (a - b).abs() > 0.012 {
                    a
                } else {
                    a - b
                }
            });
            if arm.abs() > 0.024 || lateral.abs() > 0.004 {
                self.side = Some(if arm.abs() > 0.024 {
                    arm < 0.0
                } else {
                    lateral < 0.0
                });
                self.side_confidence = if arm * lateral > 0.0 { 0.78 } else { 0.50 };
            }
        }
        // In place requires a complete bob and an opposite weight shift on
        // the following rise. Hand gestures alone can never start a step.
        if !self.falling
            && self.last_sway == Some(lateral > 0.0)
            && (SWAY_MIN..=SWAY_MAX).contains(&lateral.abs())
            && displacement.y >= BOB_MIN
            && displacement.horizontal().length() < PLACE_RADIUS
        {
            self.in_place = true;
        }
        let mut sample = RhythmSample {
            side_confidence: if obs.arms.is_none() {
                self.side_confidence.min(0.70)
            } else {
                self.side_confidence
            },
            next_right: self.side.unwrap_or(false),
            ..RhythmSample::default()
        };
        let (period, confidence) = if self.period > 0.0 {
            (self.period, self.confidence)
        } else if self.falling && (PERIOD_S.0..=PERIOD_S.1).contains(&(2.0 * self.peak_at)) {
            (2.0 * self.peak_at, 0.32)
        } else {
            return sample;
        };
        let elapsed = self.age + (SMOOTH_S - dt * 0.5).max(0.0);
        if elapsed > period * 1.35 {
            return self.restart(obs);
        }
        sample.cadence_hz = 1.0 / period;
        sample.rhythm_confidence = confidence;
        sample.until_contact = period - elapsed;
        sample.in_place = self.in_place && displacement.horizontal().length() < PLACE_RADIUS;
        if sample.until_contact <= 0.0 {
            sample.until_contact += period;
            sample.next_right = !sample.next_right;
            // A further step in place requires a new measured rise.
            sample.in_place = false;
        }
        sample
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::PI;

    // Cadence and the first swinging leg are independent of velocity and size.
    fn walk(t: f32, hz: f32, first_right: bool, h: f32, travel: Vec3) -> (Vec3, [Option<Vec3>; 2]) {
        let t = t.max(0.0);
        let gain = (2.0 * t).min(1.0);
        let s = if first_right { gain } else { -gain };
        let phase = PI * hz * t;
        let neck = Vec3::new(
            -s * 0.014 * phase.sin(),
            0.89 + gain * 0.008 * (1.0 - (2.0 * phase).cos()),
            0.0,
        ) * h
            + travel * t;
        let arms = [-1.0, 1.0].map(|side| {
            Some(neck + Vec3::new(side * 0.147, -0.25, -0.17 - s * side * 0.067 * phase.cos()) * h)
        });
        (neck, arms)
    }

    #[test]
    fn onset_side_precedes_first_crest_and_phase_predicts_following_contacts() {
        for (rate, height) in [(72, 1.20), (90, 1.70), (120, 2.20)] {
            let dt = 1.0 / rate as f32;
            for first in [false, true] {
                for hz in [1.4, 2., 2.5] {
                    for velocity in [Vec3::ZERO, Vec3::FORWARD * 0.8, Vec3::RIGHT * 0.8] {
                        let mut rhythm = Rhythm::default();
                        let mut predicted = [false; 9];
                        let mut early = false;
                        for i in -rate..(9.0 / hz / dt) as i32 {
                            let t = i as f32 * dt;
                            let (neck, hands) = walk(t, hz, first, height, velocity);
                            let r = rhythm.update(neck, hands, Vec3::RIGHT, 0.481 * height, dt);
                            if t < 0.18 && r.side_confidence > 0.45 && r.next_right == first {
                                early = true;
                            }
                            if t < 0.0 || r.rhythm_confidence < 0.45 || r.side_confidence < 0.45 {
                                continue;
                            }
                            if velocity == Vec3::ZERO && !r.in_place {
                                continue;
                            }
                            let next = (t * hz).floor() as usize;
                            let target = (next + 1) as f32 / hz;
                            if target - t > 0.18
                                && next < 9
                                && (t + r.until_contact - target).abs() < 0.07
                                && (r.cadence_hz - hz).abs() < 0.18
                                && r.next_right == (first ^ !next.is_multiple_of(2))
                            {
                                predicted[next] = true;
                            }
                        }
                        assert!(
                            early,
                            "wrong first side, {rate} Hz, {velocity:?}, {hz}, {first}"
                        );
                        assert!(
                            predicted[1..].iter().all(|x| *x),
                            "missed contact, {rate} Hz, {velocity:?}, {hz}, {first}, {predicted:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn controller_loss_reduces_certainty_without_breaking_neck_tracking() {
        let mut rhythm = Rhythm::default();
        let mut with_hands = 0.0;
        let mut without = 0.0;
        let mut in_place = false;
        for i in 0..400 {
            let t = i as f32 / 90.0;
            let (neck, mut hands) = walk(t, 1.8, false, 1.65, Vec3::ZERO);
            if i >= 180 {
                hands[1] = None;
            }
            let r = rhythm.update(neck, hands, Vec3::RIGHT, 0.79, 1. / 90.);
            if i == 179 {
                with_hands = r.side_confidence;
            }
            if i > 300 {
                assert!((r.cadence_hz - 1.8).abs() < 0.08);
                without = r.side_confidence;
                in_place |= r.in_place;
            }
        }
        assert!(in_place && without > 0.45 && without < with_hands);
        let gap = rhythm.update(Vec3::UP, [None; 2], Vec3::RIGHT, 0.79, 1.0);
        assert_eq!(gap.cadence_hz, 0.0);
        assert!(!gap.in_place);
    }

    #[test]
    fn rest_gestures_looks_and_squats_do_not_walk() {
        for case in 0..5 {
            let mut rhythm = Rhythm::default();
            for i in 0..900 {
                let t = i as f32 / 90.0;
                let (p, hands) = walk(t, 2.0, true, 1.70, Vec3::ZERO);
                let neck = match case {
                    0 => Vec3::UP * 1.5,
                    1 => Vec3::new((t * 1.8).sin() * 0.015, 1.5 + 0.002 * (90.0 * t).sin(), 0.0),
                    2 => Vec3::new(0.0, p.y, 0.0), // nodding with moving hands
                    3 => Vec3::new(0.02 * (t * PI).sin(), 1.25 + 0.25 * (t * PI).cos(), 0.0),
                    _ => Vec3::new(p.x, 1.5, 0.0), // lateral sway alone
                };
                let r = rhythm.update(neck, hands, Vec3::RIGHT, 0.82, 1. / 90.);
                assert!(!r.in_place, "case {case}, {t} s");
            }
        }
    }
}
