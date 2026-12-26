//! Moves the controllers the game gets to where they will be when its picture
//! is seen (M1). Off by default: `SNAILXR_HAND_PREDICT_MS=28` turns it on.
//!
//! The headset sends each pose for the refresh it was measured in, but the
//! picture drawn with it shows one to four refreshes later. The headset turns
//! the picture to the real head when it shows it; the hands stay where they
//! were. Over 23 recordings of real movement a hand faster than 0.5 m/s was
//! 24 mm behind after 28 ms, and about 6 mm off following its speed with this
//! gain. The price is going some 4 cm too far when it stops dead.
//!
//! Only the game gets the moved pose: body tracking, SlimeVR and recordings
//! keep the measured one. With SSW on nothing is moved, because the headset
//! already carries the hands from the pose of the picture to the display time.

use std::time::Duration;

use snail_core::{PoseComponentState, PoseSample};

/// Longer than this the guess is worse than the delay.
const MAX_HORIZON_MS: u64 = 60;
/// Under 1: a little behind looks better than going past.
const GAIN: f32 = 0.8;
/// Furthest and widest it may move a hand.
const MAX_MOVE_M: f32 = 0.12;
const MAX_TURN_RAD: f32 = 0.6;
/// A still hand is left alone; between these speeds the effect grows.
const LINEAR_RAMP_M_S: (f32, f32) = (0.05, 0.20);
const ANGULAR_RAMP_RAD_S: (f32, f32) = (0.1, 0.4);

/// `SNAILXR_HAND_PREDICT_MS`, 1 to 60; anything else is off.
pub fn horizon_from_env() -> Option<Duration> {
    parse_horizon(&std::env::var("SNAILXR_HAND_PREDICT_MS").ok()?)
}

fn parse_horizon(text: &str) -> Option<Duration> {
    let ms = text.trim().parse::<u64>().ok()?;
    (1..=MAX_HORIZON_MS)
        .contains(&ms)
        .then(|| Duration::from_millis(ms))
}

/// The displacement of `velocity` over `seconds`, or `None` when still.
fn step(velocity: [f32; 3], seconds: f32, ramp: (f32, f32), limit: f32) -> Option<[f32; 3]> {
    let speed = velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
    if !speed.is_finite() || speed <= ramp.0 {
        return None;
    }
    let share = ((speed - ramp.0) / (ramp.1 - ramp.0)).min(1.0);
    let length = (speed * seconds * GAIN * share).min(limit);
    Some(velocity.map(|v| v / speed * length))
}

/// `sample` moved `horizon` ahead at its own speed. A controller that is not
/// tracked, or without a valid speed, stays as it is.
pub fn predict(mut sample: PoseSample, horizon: Duration) -> PoseSample {
    let seconds = horizon.as_secs_f32();
    let validity = sample.validity;
    if validity.position == PoseComponentState::Tracked && validity.linear_velocity_valid {
        let velocity = sample.pose.linear_velocity;
        if let Some(by) = step(velocity, seconds, LINEAR_RAMP_M_S, MAX_MOVE_M) {
            for (axis, by) in sample.pose.position.iter_mut().zip(by) {
                *axis += by;
            }
            sample.predicted = true;
        }
    }
    if validity.orientation == PoseComponentState::Tracked && validity.angular_velocity_valid {
        let velocity = sample.pose.angular_velocity;
        if let Some(turn) = step(velocity, seconds, ANGULAR_RAMP_RAD_S, MAX_TURN_RAD) {
            sample.pose.orientation = turned(sample.pose.orientation, turn);
            sample.predicted = true;
        }
    }
    sample
}

/// `orientation` turned by the rotation vector `turn`, given in the space the
/// pose is in (as OpenXR gives angular velocity).
fn turned([x, y, z, w]: [f32; 4], turn: [f32; 3]) -> [f32; 4] {
    let angle = turn.iter().map(|v| v * v).sum::<f32>().sqrt();
    let (sin, c) = (angle / 2.0).sin_cos();
    let [a, b, d] = turn.map(|v| v / angle * sin);
    let out = [
        c * x + a * w + b * z - d * y,
        c * y - a * z + b * w + d * x,
        c * z + a * y - b * x + d * w,
        c * w - a * x - b * y - d * z,
    ];
    let norm = out.iter().map(|v| v * v).sum::<f32>().sqrt();
    out.map(|v| v / norm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::{Pose, PoseValidity};

    const AHEAD: Duration = Duration::from_millis(28);

    fn moving(linear: [f32; 3], angular: [f32; 3]) -> PoseSample {
        PoseSample {
            pose: Pose {
                position: [0.1, 1.2, -0.3],
                linear_velocity: linear,
                angular_velocity: angular,
                ..Pose::IDENTITY
            },
            validity: PoseValidity {
                position: PoseComponentState::Tracked,
                orientation: PoseComponentState::Tracked,
                linear_velocity_valid: true,
                angular_velocity_valid: true,
            },
            predicted: false,
        }
    }

    #[test]
    fn a_fast_hand_goes_ahead_and_a_still_one_does_not_shake() {
        let fast = predict(moving([1.0, 0.0, 0.0], [0.0; 3]), AHEAD);
        assert!((fast.pose.position[0] - 0.1 - 0.0224).abs() < 1e-5);
        assert_eq!(fast.pose.position[1..], [1.2, -0.3]);
        assert_eq!(fast.pose.linear_velocity, [1.0, 0.0, 0.0]);
        let still = moving([0.03, 0.02, 0.0], [0.05, 0.0, 0.0]);
        assert_eq!(predict(still, AHEAD), still);
    }

    #[test]
    fn it_turns_about_the_axis_of_the_room() {
        // A quarter turn about X, then a turn about the room's Y.
        let half = std::f32::consts::FRAC_1_SQRT_2;
        let mut sample = moving([0.0; 3], [0.0, 10.0, 0.0]);
        sample.pose.orientation = [half, 0.0, 0.0, half];
        let [x, y, z, w] = predict(sample, AHEAD).pose.orientation;
        let (sin, cos) = (0.224_f32 / 2.0).sin_cos();
        for (got, want) in [
            (x, cos * half),
            (y, sin * half),
            (z, -sin * half),
            (w, cos * half),
        ] {
            assert!((got - want).abs() < 1e-5, "{got} {want}");
        }
    }

    #[test]
    fn it_never_throws_a_hand_away() {
        let wild = predict(moving([30.0, 0.0, 0.0], [0.0, 0.0, 90.0]), AHEAD);
        assert!((wild.pose.position[0] - 0.1 - MAX_MOVE_M).abs() < 1e-5);
        assert!((2.0 * wild.pose.orientation[3].acos() - MAX_TURN_RAD).abs() < 1e-3);
        let broken = moving([f32::NAN, 0.0, 0.0], [f32::INFINITY, 0.0, 0.0]);
        assert_eq!(predict(broken, AHEAD).pose.position, broken.pose.position);
        let mut lost = moving([3.0, 0.0, 0.0], [0.0; 3]);
        lost.validity.position = PoseComponentState::Valid;
        assert_eq!(predict(lost, AHEAD), lost);
        let mut held = moving([3.0, 0.0, 0.0], [0.0; 3]);
        held.validity.linear_velocity_valid = false;
        assert_eq!(predict(held, AHEAD), held);
    }

    #[test]
    fn only_a_sane_horizon_turns_it_on() {
        assert_eq!(parse_horizon(" 28 "), Some(AHEAD));
        for off in ["", "0", "61", "-5", "auto"] {
            assert_eq!(parse_horizon(off), None);
        }
    }
}
