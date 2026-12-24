//! Rolls the foot over its heel and toes on top of the planned steps.
//!
//! The planner moves flat feet: planted, then a swing. People do not lift a
//! flat foot: the heel leaves the floor first while the toes stay, the foot
//! hangs toes down as it comes forward, and it lands on the heel. Here the
//! planned foot keeps deciding *where* and *when*; this adds how the ankle
//! turns about the part that touches the floor. The profiles are averages of
//! public recordings of people walking at about 1.1 m/s, scaled by speed.

use super::{Foot, FootPose};
use crate::math::{smoothstep, Quat, Transform, Vec3};

const DEG: f32 = core::f32::consts::PI / 180.0;
/// Pitch of the foot (degrees, toes up positive) and clearance under it
/// (over the body height), from lift-off to landing.
const SWING_PITCH: [f32; 11] = [
    -33.0, -52.0, -60.0, -55.0, -45.0, -28.0, -12.0, 0.0, 11.0, 17.0, 15.0,
];
const SWING_CLEAR: [f32; 11] = [
    0.0, 0.017, 0.032, 0.046, 0.046, 0.036, 0.027, 0.022, 0.008, 0.003, 0.0,
];
/// Backwards the toes come up first and touch first.
const BACK_PITCH: (f32, f32) = (8.0 * DEG, -11.0 * DEG);
/// The ankle relative to the hip along the swing, `0..=1`.
const SWING_ADVANCE: [f32; 11] = [
    0.0, 0.01, 0.063, 0.143, 0.244, 0.38, 0.54, 0.73, 0.88, 0.97, 1.0,
];
/// Hip ahead of the ankle (leg lengths) over which the heel comes up, and
/// how far up it goes by itself and to reach a hip that is too far.
const HEEL_OFF: (f32, f32) = (0.05, 0.36);
const HEEL_OFF_PITCH: f32 = 38.0 * DEG;
const HEEL_OFF_MAX: f32 = 46.0 * DEG;
/// Forward speed (leg lengths per second) from none to a full roll.
const FORWARD: (f32, f32) = (0.22, 1.15);
const BACKWARD: (f32, f32) = (0.15, 0.80);
const ROLL_TAU_S: f32 = 0.12;
/// Usual swing time at an easy and at a fast walk, seconds.
const SWING_S: (f32, f32) = (0.54, 0.40);
/// The planner has committed to a landing when it is this close, seconds.
const LANDING_S: f32 = 0.105;
/// The planner starts a swing at full speed; the foot takes this long, and
/// goes at most at this many times the speed of the body, plus this (m/s).
const TAKE_OFF_S: f32 = 0.10;
const AIR_SPEED: f32 = 2.6;
const AIR_SPEED_MPS: f32 = 1.0;
/// Short of running, no foot goes faster than this.
const WALK_FOOT_MPS: f32 = 4.0;
/// Fastest the foot turns on the floor (rad/s) and drops the last of its
/// clearance (m/s).
const FLOOR_TURN: f32 = 5.0;
const FLOOR_DROP_MPS: f32 = 0.9;
/// Fastest in the air (rad/s).
const AIR_TURN: f32 = 11.0;
/// Pitch taken as flat, radians.
const FLAT: f32 = 0.004;

#[derive(Clone, Copy, Debug, Default)]
struct RollFoot {
    pitch: f32,
    clear: f32,
    /// Share of the shift of turning about the toes, `0..=1`.
    pivot: f32,
    /// Phase of the swing, and the ankle ahead of the hip as it began.
    phase: f32,
    lifted: Option<f32>,
    /// The ankle while it is off its planned place.
    at: Option<Vec3>,
}

/// See the module documentation.
#[derive(Clone, Debug, Default)]
pub(super) struct Roll {
    /// Signed share of a full roll: forwards, backwards.
    amount: f32,
    feet: [RollFoot; 2],
}

/// One update.
pub(super) struct RollInput {
    pub hips: [Vec3; 2],
    /// Horizontal velocity of the body, m/s.
    pub velocity: Vec3,
    /// Horizontal body facing.
    pub forward: Vec3,
    pub leg: f32,
    pub height: f32,
    /// Ball and heel in the space of the foot.
    pub sole: [Vec3; 2],
    /// On its feet and free to step.
    pub walking: bool,
}

fn curve(points: &[f32; 11], s: f32) -> f32 {
    let x = s.clamp(0.0, 1.0) * 10.0;
    let i = (x as usize).min(9);
    points[i] + (points[i + 1] - points[i]) * (x - i as f32)
}

/// Where [`SWING_ADVANCE`] reaches `share`.
fn phase_of(share: f32) -> f32 {
    let i = (0..10)
        .find(|&i| SWING_ADVANCE[i + 1] >= share)
        .unwrap_or(9);
    let (a, b) = (SWING_ADVANCE[i], SWING_ADVANCE[i + 1]);
    ((i as f32 + (share - a) / (b - a)) / 10.0).clamp(0.0, 1.0)
}

fn arrived(at: Vec3, to: Vec3) -> bool {
    (at - to).horizontal().length() < 1.0e-4
}

fn towards(from: f32, to: f32, step: f32) -> f32 {
    from + (to - from).clamp(-step, step)
}

impl Roll {
    /// Turns the planned `feet` over heel and toes. A foot that turns on the
    /// floor is not still, so it is not planted for the runtime.
    pub fn apply(&mut self, feet: &[Foot; 2], out: &mut [FootPose; 2], input: &RollInput, dt: f32) {
        if dt <= 0.0 {
            *self = Self::default();
            return;
        }
        let speed = input.velocity.dot(input.forward) / input.leg;
        let ramp = |(from, to): (f32, f32), v: f32| ((v - from) / (to - from)).clamp(0.0, 1.0);
        let amount = if input.walking {
            ramp(FORWARD, speed) - ramp(BACKWARD, -speed)
        } else {
            0.0
        };
        self.amount += (amount - self.amount) * (1.0 - (-dt / ROLL_TAU_S).exp());
        if amount == 0.0 && self.amount.abs() < 0.02 {
            self.amount = 0.0;
        }
        for i in 0..2 {
            self.foot(i, &feet[i], &mut out[i], input, dt);
        }
    }

    fn foot(&mut self, i: usize, foot: &Foot, out: &mut FootPose, input: &RollInput, dt: f32) {
        let state = &mut self.feet[i];
        let (ahead, back) = (self.amount.max(0.0), (-self.amount).max(0.0));
        let flat = foot.step.map_or(foot.planted, |s| {
            Transform::new(s.pose().position, s.level_rotation())
        });
        let forward = flat.rotation.forward().horizontal();
        let forward = forward.normalize_or(input.forward);
        let relative = (flat.position - input.hips[i]).dot(input.forward) / input.leg;
        let [ball, heel] = input.sole;
        // How the ankle moves (ahead, up) turning about `sole`.
        let turned = |sole: Vec3, pitch: f32| {
            let v = Quat::from_axis_angle(Vec3::RIGHT, pitch).rotate(-sole) + sole;
            (-v.z, v.y)
        };

        if let Some(step) = foot.step {
            let start = *state.lifted.get_or_insert_with(|| {
                state.phase = 0.0;
                relative
            });
            // Time and place both tell the phase of the swing.
            let usual = SWING_S.0 + (SWING_S.1 - SWING_S.0) * ahead;
            let end = 0.18 + 0.14 * ahead;
            let place = phase_of((relative - start) / (end - start).max(0.2));
            let time = (step.elapsed / usual).min(0.8);
            let left = (step.duration - step.elapsed).max(0.0);
            let mut phase = 0.5 * (place + time);
            if step.sample.is_none() {
                phase = step.progress();
            }
            phase += (1.0 - phase) * (1.0 - smoothstep(left / LANDING_S));
            state.phase += (phase - state.phase).clamp(0.0, dt / 0.22);
            let s = state.phase;

            let (step_pitch, rise) = (
                step.pitch(),
                (flat.position.y - foot.planted.position.y).max(0.0),
            );
            let walk = (ahead + back).min(1.0);
            let share = (walk * 4.0).min(1.0);
            let pitch = if back > 0.0 {
                back * (BACK_PITCH.0 + (BACK_PITCH.1 - BACK_PITCH.0) * smoothstep(s))
            } else {
                curve(&SWING_PITCH, s) * DEG * ahead
            };
            let clear = curve(&SWING_CLEAR, s) * input.height * (0.35 + 0.65 * ahead + 0.35 * back);
            let pitch = step_pitch + (pitch - step_pitch) * share;
            state.pitch = towards(state.pitch, pitch, AIR_TURN * dt);
            state.clear = towards(state.clear, rise + (clear - rise) * share, 2.0 * dt);
            state.pivot = state.pivot.min(1.0 - smoothstep(s / 0.45));
        } else {
            state.lifted = None;
            // The hip passes over the foot and takes the heel with it...
            let passed = -relative;
            let ramp = |v: f32| smoothstep((v - HEEL_OFF.0) / (HEEL_OFF.1 - HEEL_OFF.0));
            let mut pitch = -HEEL_OFF_PITCH * ramp(passed) * ahead.sqrt();
            // ...further up if the leg would not reach otherwise.
            if ahead > 0.0 && passed > HEEL_OFF.0 {
                for _ in 0..4 {
                    let (x, y) = turned(ball, pitch);
                    let ankle = flat.position + forward * x + Vec3::UP * y;
                    let over = input.hips[i].distance(ankle) - input.leg;
                    if over <= 0.0 {
                        break;
                    }
                    pitch -= over / ball.z.abs().max(0.05) * 0.8;
                }
                pitch = pitch.max(-HEEL_OFF_MAX * ahead.sqrt());
            }
            if back > 0.0 {
                pitch = BACK_PITCH.0 * ramp(relative) * back;
            }
            state.pitch = towards(state.pitch, pitch, FLOOR_TURN * dt);
            if pitch == 0.0 && state.pitch.abs() < FLAT {
                state.pitch = 0.0;
            }
            state.clear = towards(state.clear, 0.0, FLOOR_DROP_MPS * dt);
            state.pivot = towards(state.pivot, 1.0, dt / 0.10);
        }

        if foot.step.is_none() && state.at.is_none_or(|at| arrived(at, flat.position)) {
            state.at = None;
        }
        if state.pitch == 0.0 && state.clear == 0.0 && foot.step.is_none() && state.at.is_none() {
            return;
        }
        let (x, y) = if state.pitch < 0.0 {
            let (x, y) = turned(ball, state.pitch);
            (x * state.pivot, y)
        } else {
            turned(heel, state.pitch)
        };
        let mut at = flat.position + forward * x;
        if let Some(from) = state.at {
            let start = foot
                .step
                .map_or(1.0, |s| (0.2 + s.elapsed / TAKE_OFF_S).min(1.0));
            let fast = AIR_SPEED * input.velocity.length();
            let speed = (fast + AIR_SPEED_MPS).min(fast.max(WALK_FOOT_MPS));
            at = from + (at - from).horizontal().clamp_length(speed * start * dt);
        }
        state.at = Some(at);
        at.y = foot.planted.position.y + y.max(0.0) + state.clear;
        out.transform = Transform::new(
            at,
            flat.rotation * Quat::from_axis_angle(Vec3::RIGHT, state.pitch),
        );
        out.planted = false;
    }
}
