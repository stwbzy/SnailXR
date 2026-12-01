//! "Stand straight, look ahead" calibration.
//!
//! The floor comes from the headset's standing space (Quest guardian), so it is
//! trusted. Calibration measures the user's eye height (→ body proportions) and
//! the facing direction, but only from a window in which the head is still and
//! level: a single bad frame must never become the reference for a whole
//! session.

use core::fmt;

use crate::config::USER_HEIGHT_RANGE_M;
use crate::input::BodyInput;
use crate::math::{Quat, Vec3};
use crate::skeleton::{BodyProportions, EYE_HEIGHT_RATIO};

/// How long the user must hold still, seconds.
pub const HOLD_S: f64 = 1.0;
/// Give up after this long without a valid hold, seconds.
pub const TIMEOUT_S: f64 = 10.0;
/// Head position may wander this far from the window mean, metres.
const MAX_POSITION_SPREAD_M: f32 = 0.02;
/// Head orientation may turn this far within the window, radians (~3°).
const MAX_ROTATION_SPREAD_RAD: f32 = 0.052;
/// Level-head limits: |sin(pitch)| and |sin(roll)|.
const MAX_SIN_PITCH: f32 = 0.342; // 20°
const MAX_SIN_ROLL: f32 = 0.259; // 15°
/// Upper bound on buffered samples (1 s at up to 240 Hz).
const MAX_SAMPLES: usize = 256;

/// Result of a successful calibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Calibration {
    pub proportions: BodyProportions,
    pub floor_y: f32,
    /// Facing direction while standing straight.
    pub reference_yaw: f32,
    /// Mean head position during the hold.
    pub head_position: Vec3,
}

impl Calibration {
    /// Calibration for a known height facing `yaw`, without measuring anything
    /// (tests, `server.conf` defaults before the first real calibration).
    pub fn assumed(height_m: f32, floor_y: f32, yaw: f32) -> Self {
        let proportions = BodyProportions::from_height(height_m);
        Self {
            proportions,
            floor_y,
            reference_yaw: yaw,
            head_position: Vec3::new(0.0, floor_y + proportions.eye_height, 0.0),
        }
    }

    /// Standing eye height above the floor.
    pub fn eye_height(&self) -> f32 {
        self.proportions.eye_height
    }
}

/// Why the current hold was restarted or calibration failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CalibrationProblem {
    /// The headset is not tracked.
    NoHead,
    /// The head moved or turned during the hold.
    Moving,
    /// The head is tilted (look straight ahead).
    HeadTilted,
    /// The measured eye height gives a height outside the supported range.
    ImplausibleHeight,
    /// No valid hold within [`TIMEOUT_S`].
    Timeout,
}

impl fmt::Display for CalibrationProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoHead => "headset not tracked",
            Self::Moving => "hold still",
            Self::HeadTilted => "look straight ahead",
            Self::ImplausibleHeight => "measured height out of range",
            Self::Timeout => "timed out",
        })
    }
}

/// Progress of a running calibration.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CalibrationStatus {
    /// Holding; `progress` in `0..=1`, `problem` is why the hold last restarted.
    Collecting {
        progress: f32,
        problem: Option<CalibrationProblem>,
    },
    Done(Calibration),
    Failed(CalibrationProblem),
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    time_s: f64,
    position: Vec3,
    rotation: Quat,
}

/// Collects samples until a still, level hold of [`HOLD_S`] is seen.
#[derive(Clone, Debug)]
pub struct Calibrator {
    floor_y: f32,
    user_height_m: Option<f32>,
    started_at: Option<f64>,
    window: Vec<Sample>,
    problem: Option<CalibrationProblem>,
    finished: Option<CalibrationStatus>,
}

impl Calibrator {
    /// `user_height_m` set: proportions come from it and only the facing is
    /// measured (works seated). `None`: height is derived from the eye height,
    /// so the user must stand.
    pub fn new(floor_y: f32, user_height_m: Option<f32>) -> Self {
        Self {
            floor_y,
            user_height_m,
            started_at: None,
            window: Vec::with_capacity(MAX_SAMPLES),
            problem: None,
            finished: None,
        }
    }

    pub fn push(&mut self, input: &BodyInput) -> CalibrationStatus {
        if let Some(done) = self.finished {
            return done;
        }
        let now = input.time_s;
        if !now.is_finite() {
            return self.collecting(self.started_at.unwrap_or(0.0));
        }
        let started = *self.started_at.get_or_insert(now);
        if now - started > TIMEOUT_S {
            return self.finish(CalibrationStatus::Failed(Self::timeout_reason(
                self.problem,
            )));
        }
        let Some(head) = input.sanitized().head else {
            self.restart(CalibrationProblem::NoHead);
            return self.collecting(now);
        };
        let sample = Sample {
            time_s: now,
            position: head.position,
            rotation: head.rotation,
        };
        if !Self::is_level(sample.rotation) {
            self.restart(CalibrationProblem::HeadTilted);
            return self.collecting(now);
        }
        if self.window.len() == MAX_SAMPLES {
            self.window.remove(0);
        }
        self.window.push(sample);
        if !self.window_is_still() {
            self.restart(CalibrationProblem::Moving);
            self.window.push(sample);
            return self.collecting(now);
        }
        let span = now - self.window[0].time_s;
        if span < HOLD_S {
            return self.collecting(now);
        }
        match self.solve() {
            Ok(cal) => self.finish(CalibrationStatus::Done(cal)),
            Err(p) => self.finish(CalibrationStatus::Failed(p)),
        }
    }

    fn timeout_reason(problem: Option<CalibrationProblem>) -> CalibrationProblem {
        match problem {
            Some(CalibrationProblem::NoHead) => CalibrationProblem::NoHead,
            _ => CalibrationProblem::Timeout,
        }
    }

    fn finish(&mut self, status: CalibrationStatus) -> CalibrationStatus {
        self.finished = Some(status);
        status
    }

    fn restart(&mut self, problem: CalibrationProblem) {
        self.window.clear();
        self.problem = Some(problem);
    }

    fn collecting(&self, now: f64) -> CalibrationStatus {
        let progress = self
            .window
            .first()
            .map(|s| ((now - s.time_s) / HOLD_S).clamp(0.0, 1.0) as f32)
            .unwrap_or(0.0);
        CalibrationStatus::Collecting {
            progress,
            problem: self.problem,
        }
    }

    fn is_level(rotation: Quat) -> bool {
        rotation.up().y > 0.0
            && rotation.forward().y.abs() <= MAX_SIN_PITCH
            && rotation.right().y.abs() <= MAX_SIN_ROLL
    }

    fn mean_position(&self) -> Vec3 {
        let sum = self
            .window
            .iter()
            .fold(Vec3::ZERO, |acc, s| acc + s.position);
        sum / self.window.len() as f32
    }

    fn window_is_still(&self) -> bool {
        let Some(first) = self.window.first() else {
            return true;
        };
        let mean = self.mean_position();
        self.window.iter().all(|s| {
            s.position.distance(mean) <= MAX_POSITION_SPREAD_M
                && s.rotation.angle_to(first.rotation) <= MAX_ROTATION_SPREAD_RAD
        })
    }

    fn solve(&self) -> Result<Calibration, CalibrationProblem> {
        let head = self.mean_position();
        let facing = self
            .window
            .iter()
            .fold(Vec3::ZERO, |acc, s| acc + s.rotation.forward().horizontal());
        let reference_yaw = facing.yaw().unwrap_or(0.0);
        let height = match self.user_height_m {
            Some(h) => h,
            None => {
                let eye = head.y - self.floor_y;
                let h = eye / EYE_HEIGHT_RATIO;
                if !(USER_HEIGHT_RANGE_M.0..=USER_HEIGHT_RANGE_M.1).contains(&h) {
                    return Err(CalibrationProblem::ImplausibleHeight);
                }
                h
            }
        };
        Ok(Calibration {
            proportions: BodyProportions::from_height(height),
            floor_y: self.floor_y,
            reference_yaw,
            head_position: head,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Transform;

    const DT: f64 = 1.0 / 90.0;

    fn head(t: f64, pos: Vec3, rot: Quat) -> BodyInput {
        BodyInput::head_only(t, Transform::new(pos, rot))
    }

    fn run(
        cal: &mut Calibrator,
        from: f64,
        secs: f64,
        f: impl Fn(f64) -> BodyInput,
    ) -> (f64, CalibrationStatus) {
        let mut t = from;
        let mut last = CalibrationStatus::Collecting {
            progress: 0.0,
            problem: None,
        };
        while t < from + secs {
            last = cal.push(&f(t));
            if !matches!(last, CalibrationStatus::Collecting { .. }) {
                break;
            }
            t += DT;
        }
        (t, last)
    }

    #[test]
    fn still_standing_user_calibrates_height_and_yaw() {
        let mut cal = Calibrator::new(0.0, None);
        let eye = BodyProportions::from_height(1.78).eye_height;
        let rot = Quat::from_yaw(0.4);
        let (t, status) = run(&mut cal, 5.0, 3.0, |t| {
            // 3 mm of sensor noise.
            let n = ((t * 37.0).sin() * 0.003) as f32;
            head(t, Vec3::new(0.5 + n, eye, -0.2), rot)
        });
        let CalibrationStatus::Done(c) = status else {
            panic!("expected done, got {status:?}");
        };
        assert!(t - 5.0 < HOLD_S + 0.05);
        assert!((c.proportions.height - 1.78).abs() < 0.01);
        assert!((c.reference_yaw - 0.4).abs() < 1e-3);
        // Finished calibrators keep reporting the result.
        assert_eq!(cal.push(&head(t + 1.0, Vec3::ZERO, rot)), status);
    }

    #[test]
    fn moving_restarts_the_hold() {
        let mut cal = Calibrator::new(0.0, None);
        let eye = 1.6;
        // Walks for 2 s, then stands still.
        let (t, status) = run(&mut cal, 0.0, 5.0, |t| {
            let x = (t.min(2.0) * 0.5) as f32;
            head(t, Vec3::new(x, eye, 0.0), Quat::IDENTITY)
        });
        assert!(matches!(status, CalibrationStatus::Done(_)));
        assert!(t >= 2.0 + HOLD_S - 0.15, "finished too early at {t}");
    }

    #[test]
    fn tilted_head_is_reported_and_never_accepted() {
        let mut cal = Calibrator::new(0.0, None);
        let down = Quat::from_axis_angle(Vec3::RIGHT, -0.6);
        let (_, status) = run(&mut cal, 0.0, 2.0, |t| {
            head(t, Vec3::new(0.0, 1.6, 0.0), down)
        });
        assert_eq!(
            status,
            CalibrationStatus::Collecting {
                progress: 0.0,
                problem: Some(CalibrationProblem::HeadTilted)
            }
        );
        let (_, status) = run(&mut cal, 2.0, 20.0, |t| {
            head(t, Vec3::new(0.0, 1.6, 0.0), down)
        });
        assert_eq!(
            status,
            CalibrationStatus::Failed(CalibrationProblem::Timeout)
        );
    }

    #[test]
    fn implausible_height_fails() {
        // Kneeling at 0.9 m eye height without a configured height.
        let mut cal = Calibrator::new(0.0, None);
        let (_, status) = run(&mut cal, 0.0, 3.0, |t| {
            head(t, Vec3::new(0.0, 0.9, 0.0), Quat::IDENTITY)
        });
        assert_eq!(
            status,
            CalibrationStatus::Failed(CalibrationProblem::ImplausibleHeight)
        );
    }

    #[test]
    fn configured_height_allows_seated_calibration() {
        let mut cal = Calibrator::new(0.0, Some(1.70));
        let (_, status) = run(&mut cal, 0.0, 3.0, |t| {
            head(t, Vec3::new(0.0, 1.15, 0.0), Quat::IDENTITY)
        });
        let CalibrationStatus::Done(c) = status else {
            panic!("{status:?}");
        };
        assert_eq!(c.proportions.height, 1.70);
        assert_eq!(c.floor_y, 0.0);
    }

    #[test]
    fn lost_tracking_fails_with_no_head() {
        let mut cal = Calibrator::new(0.0, None);
        let (_, status) = run(&mut cal, 0.0, 12.0, |t| BodyInput {
            time_s: t,
            head: None,
            left_hand: None,
            right_hand: None,
        });
        assert_eq!(
            status,
            CalibrationStatus::Failed(CalibrationProblem::NoHead)
        );
    }
}
