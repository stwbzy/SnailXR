//! Feet: planted in the world, moved only by explicit, complete steps.
//!
//! Stability rules (the reason this module exists):
//! - A planted foot does not move at all, whatever the head does.
//! - A step starts only when a foot is clearly out of place (distance or
//!   rotation thresholds), never both feet in the air, and with a minimum gap
//!   after the previous landing.
//! - A step is a full arc from the planted pose to a target near where the
//!   body is going; it is never cancelled half way.
//! - Standing still for a while brings the feet back to a neutral stance with
//!   small settle steps, one foot at a time.
//!
//! Lying legs are posed from the pelvis instead; the posture weights
//! cross-fade between that pose and the stepping feet. Seated feet stay
//! planted on the floor where the person stood (the hips move over them when
//! sitting down and standing up), and slide only once out of reach. Once
//! fully seated or lying, the planted feet follow that pose, so standing up
//! starts from where the feet were.

use core::f32::consts::PI;

use crate::calibration::Calibration;
use crate::gait::{GaitDiagnostics, GaitMode, GaitReason};
use crate::lying::{LyingBody, LyingLegs};
use crate::math::{angle_diff, smoothstep, Quat, Transform, Vec3};
use crate::pelvis::{SupportFeedback, SwingCue, Torso};
use crate::posture::{Posture, PostureState};

mod dynamic;
mod hybrid;
mod predictor;
mod roll;

const DEG: f32 = PI / 180.0;
/// Reference height the distances below are tuned for, metres.
const REF_HEIGHT: f32 = 1.70;
/// Stance half width relative to the hip half width.
const STANCE_WIDTH: f32 = 1.15;
/// Extra stance half-width fraction while crouching for a balanced squat.
const CROUCH_STANCE_BONUS: f32 = 0.18;
/// Feet turn outwards this much.
const TOE_OUT: f32 = 7.0 * DEG;
/// Velocity look-ahead for step targets, seconds.
const LEAD_S: f32 = 0.24;
/// Velocity filter time constant, seconds.
const VELOCITY_TAU_S: f32 = 0.10;
/// Step triggers (at the reference height).
const TRIGGER_STILL_M: f32 = 0.12;
const TRIGGER_MOVING_M: f32 = 0.068;
const MOVING_SPEED: f32 = 0.20;
const TRIGGER_YAW: f32 = 25.0 * DEG;
/// Crouching makes steps slightly calmer without gluing the feet in place.
const CROUCH_TRIGGER_SCALE: f32 = 1.25;
/// Settle steps when still.
const STILL_SPEED: f32 = 0.05;
const SETTLE_AFTER_S: f32 = 0.55;
const SETTLE_M: f32 = 0.055;
/// The small settle thresholds only hold this long after the last step or
/// translation (torso turns do not count); standing longer, body sway must
/// not shuffle the feet, so only a larger offset or turn still settles.
const SETTLE_WINDOW_S: f32 = 2.0;
const SETTLE_HELD_M: f32 = 0.095;
const SETTLE_HELD_YAW: f32 = 16.0 * DEG;
const SETTLE_YAW: f32 = 9.0 * DEG;
/// The torso facing counts as still while it stays within this window.
const SETTLE_TORSO_WINDOW: f32 = 4.0 * DEG;
const SETTLE_GAP_S: f32 = 0.20;
/// Below this head height ratio (deep floor sit / getting down to lie) the
/// feet stay grounded without shuffling.
const ANCHOR_BELOW_RATIO: f32 = 0.45;
/// Minimum time on the ground between steps, seconds.
const LANDING_GAP_S: f32 = 0.035;
/// Feet never land closer than this to each other (reference height), metres.
const MIN_FEET_GAP_M: f32 = 0.16;
/// Longest look-ahead offset as a fraction of leg length.
const MAX_LEAD_OF_LEG: f32 = 0.45;
/// A body this far from its feet (recentre, teleport) re-plants instantly.
/// Wide enough to cover a tall user lying flat (~1.55 m head-to-ankle).
const SNAP_DISTANCE_M: f32 = 2.0;
/// Turn per metre moved by a foot brought under a low pose, radians.
const PIN_TURN_RAD_PER_M: f32 = 4.0;
/// While a step is in its first part, its target may still follow the body.
const RETARGET_UNTIL: f32 = 0.55;
const RETARGET_TAU_S: f32 = 0.045;
/// Fastest a foot moves (m/s) and turns (rad/s) while lying down and getting
/// up.
const LYING_FOOT_MPS: f32 = 3.2;
const LYING_FOOT_TURN: f32 = 9.0;
/// Locomotion weight under which the planted feet follow the seated/lying pose.
const FOLLOW_BELOW: f32 = 1.0e-4;
/// Minimum locomotion weight before initiating brand-new steps (prevents
/// stacking step velocity onto a posture exit cross-fade).
const STEP_START_MIN_LOCO: f32 = 0.85;
/// Peak ankle pitch angles during a forward step (push-off toes-down,
/// heel-strike toes-up), radians.
const STEP_TOE_OFF_PITCH: f32 = -16.0 * DEG;
const STEP_HEEL_STRIKE_PITCH: f32 = 11.0 * DEG;
const STEP_BACK_LIFT_PITCH: f32 = 7.0 * DEG;
/// Standing still, the neck pivot may drift this far sideways from the
/// feet midpoint as a weight shift onto one foot (contrapposto) without the
/// feet re-centring under it (reference height), metres.
const WEIGHT_SHIFT_FREE_M: f32 = 0.07;
/// Body speeds over which that allowance fades out (a real sideways step).
const WEIGHT_SHIFT_SPEED: (f32, f32) = (0.04, 0.14);
/// Widest a step may open the stance past the neutral width (reference
/// height), metres: sideways the lead foot opens at most this much and the
/// trailing foot then gathers, instead of the legs spreading into an "A".
const MAX_OPEN_M: f32 = 0.10;
/// Moving sideways (lateral share of the velocity above this), the foot on
/// the side of travel leads and the other one gathers with a quicker step.
const LATERAL_SHARE: f32 = 0.6;
const LEAD_FOOT_BONUS: f32 = 1.6;
const GATHER_DURATION: f32 = 0.8;
/// Turning in place: smaller, more frequent pivot steps.
const TRIGGER_PIVOT_YAW: f32 = 18.0 * DEG;
/// A settled stance keeps this much front/back stagger per foot (reference
/// height), metres: standing still is not two parallel feet.
const STAGGER_FREE_M: f32 = 0.05;
/// A seated foot stays planted while its distance from its hip is within
/// this share range of the leg length, it is at most [`SEAT_BEHIND`] (leg
/// lengths) behind the hip, on its own side of the pelvis and at most
/// [`SEAT_SPREAD`] (leg lengths) out from its hip, and turned at most
/// [`SEAT_TURN`] from the seated facing. Otherwise it slides towards its
/// seated pose at [`SEAT_SLIDE_MPS`], one foot at a time.
const SEAT_REACH: (f32, f32) = (0.40, 1.03);
const SEAT_BEHIND: f32 = 0.20;
const SEAT_SPREAD: f32 = 0.45;
const SEAT_TURN: f32 = 45.0 * DEG;
const SEAT_SLIDE_MPS: f32 = 0.8;
const SEAT_TURN_RAD_S: f32 = 2.0;
/// A seated foot this near the standing one is on it.
const SAME_SPOT_M: f32 = 0.002;
const SAME_SPOT_RAD: f32 = 0.02;
/// A seated foot may be this far past the middle of the hips (leg lengths).
const SEAT_CROSS: f32 = 0.08;
/// The sliding foot keeps its turn until it has rested this long, so the
/// planted flag does not flicker; it hands over to the other foot after
/// [`SEAT_HOLD_MAX_S`] if that one is waiting.
const SEAT_SETTLE_S: f32 = 0.25;
const SEAT_HOLD_MAX_S: f32 = 0.5;
/// A fresh seated foot is at most this share of the leg length from its hip
/// (hips high above the seat bring the feet under them, never dangling).
const SEAT_FRESH_REACH: f32 = 0.95;
/// No new steps while the neck pivot drops faster than this, more than
/// [`DESCENT_MIN_DROP_M`] (reference height) below its standing height
/// (sitting down or squatting: the feet stay where they are; a walking bob
/// stays above), nor for [`DESCENT_LATCH_S`] after, m/s.
const DESCENT_HOLD_MPS: f32 = 0.30;
const DESCENT_MIN_DROP_M: f32 = 0.08;
const DESCENT_LATCH_S: f32 = 0.30;
const VERTICAL_TAU_S: f32 = 0.08;
/// A back/sideways lean that may be starting ([`Torso::lean_hint`]) raises
/// the step triggers by up to this share (and uses the still trigger).
const LEAN_HINT_TRIGGER: f32 = 0.5;

/// One output foot (the ankle; foot trackers are worn there).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FootPose {
    pub transform: Transform,
    /// On the ground and not moving: published with zero velocity.
    pub planted: bool,
}

/// Both feet, `[left, right]`.
pub type Feet = [FootPose; 2];

#[derive(Clone, Copy, Debug)]
struct Step {
    /// Realised pose for a feedback-controlled swing.
    sample: Option<Transform>,
    from: Transform,
    to: Transform,
    elapsed: f32,
    duration: f32,
    lift: f32,
    fast: bool,
}

impl Step {
    fn progress(&self) -> f32 {
        (self.elapsed / self.duration).clamp(0.0, 1.0)
    }

    /// Turn of the foot without its pitch.
    fn level_rotation(&self) -> Quat {
        self.sample.map_or_else(
            || {
                let e = smoothstep(self.progress());
                self.from.rotation.slerp(self.to.rotation, e)
            },
            |pose| pose.rotation,
        )
    }

    /// Pitch of [`Self::pose`], toes up positive.
    fn pitch(&self) -> f32 {
        self.pose().rotation.forward().y.clamp(-1.0, 1.0).asin()
    }

    fn pose(&self) -> Transform {
        if let Some(pose) = self.sample {
            // The controller owns yaw. Roll off the toes, then lift the
            // forefoot for landing. Limit pitch by actual ground clearance.
            let rise = (pose.position.y - self.from.position.y).max(0.0);
            let travel = (pose.position - self.from.position).horizontal();
            let forward = travel.dot(self.from.rotation.forward());
            let forward_pitch = {
                let t = smoothstep((self.elapsed - 0.10) / 0.18);
                (1.0 - t) * STEP_TOE_OFF_PITCH + t * STEP_HEEL_STRIKE_PITCH
            };
            let pitch = STEP_BACK_LIFT_PITCH
                + (forward_pitch - STEP_BACK_LIFT_PITCH) * smoothstep(forward / 0.18);
            let pitch = (pitch * (travel.length() / 0.19).min(1.0)).clamp(-rise * 3.0, rise * 3.0);
            return Transform::new(
                pose.position,
                pose.rotation * Quat::from_axis_angle(Vec3::RIGHT, pitch),
            );
        }
        let s = self.progress();
        let e = if self.fast {
            // Short acceleration and braking ramps with a constant-speed
            // middle. The peak is 1/(1-ramp) times the mean, versus 1.5
            // for smoothstep. Both ends are still stationary.
            let ramp = 0.16;
            let x = s.min(1.0 - s);
            let half = if x < ramp {
                0.5 * x * x / ramp
            } else {
                x - 0.5 * ramp
            };
            let eased = half / (1.0 - ramp);
            if s < 0.5 {
                eased
            } else {
                1.0 - eased
            }
        } else {
            smoothstep(s)
        };
        // Smooth, slightly front-loaded lift arc with bounded derivative at s=0
        // and s=1: crisp takeoff, controlled landing, never exceeds velocity cap.
        let arc_shape = (PI * s).sin() * (1.0 + 0.10 * (1.0 - 2.0 * s));
        let arc = Vec3::UP * (self.lift * arc_shape.max(0.0));
        let base_rot = self.from.rotation.slerp(self.to.rotation, e);

        // Natural ankle pitch during swing (zero at s=0 and s=1 so takeoff and
        // landing are C1-continuous): forward steps roll toe-off → heel-strike;
        // side/backward steps lift toes gently for clearance.
        let disp = (self.to.position - self.from.position).horizontal();
        let dist = disp.length();
        let pitch_scale = (dist / 0.25).clamp(0.0, 1.0);
        let rot = if pitch_scale > 1.0e-3 {
            let fwd = base_rot.forward().horizontal().normalize_or(Vec3::FORWARD);
            let fwd_align = disp.normalize_or(fwd).dot(fwd);
            let pitch = if fwd_align >= 0.0 {
                let env = (PI * s).sin();
                // Push-off peaks around s=0.22 (toes down), heel-strike around s=0.78 (toes up).
                let push = STEP_TOE_OFF_PITCH * (1.0 - smoothstep((s - 0.15) / 0.45));
                let strike = STEP_HEEL_STRIKE_PITCH * smoothstep((s - 0.35) / 0.45);
                (push + strike) * env * fwd_align * pitch_scale
            } else {
                STEP_BACK_LIFT_PITCH * (PI * s).sin() * pitch_scale
            };
            base_rot * Quat::from_axis_angle(Vec3::RIGHT, pitch)
        } else {
            base_rot
        };

        Transform::new(self.from.position.lerp(self.to.position, e) + arc, rot)
    }
}

#[derive(Clone, Copy, Debug)]
struct Foot {
    planted: Transform,
    step: Option<Step>,
}

/// Side sign: left `-1`, right `+1`.
const SIDES: [f32; 2] = [-1.0, 1.0];

/// Turn of one sliding seated foot (see [`SEAT_SETTLE_S`]).
#[derive(Clone, Copy, Debug)]
struct SeatTurn {
    foot: usize,
    held: f32,
    rested: f32,
}

/// Stepping feet state.
#[derive(Clone, Debug, Default)]
pub struct Locomotion {
    dynamic: dynamic::Planner,
    hybrid: Option<Box<hybrid::Controller>>,
    roll: roll::Roll,
    pub(crate) diagnostics: GaitDiagnostics,
    feet: Option<[Foot; 2]>,
    last_side: Option<usize>,
    since_landing: f32,
    still_for: f32,
    /// Time since the last step or translation (ignores torso turns).
    quiet_for: f32,
    torso_anchor: f32,
    velocity: Vec3,
    last_neck: Option<Vec3>,
    steps_taken: u64,
    /// No new steps (kneeling or sitting on the floor).
    hold: bool,
    /// Seated feet pinned to the floor (see [`Self::update_seat`]).
    seat: [Option<Transform>; 2],
    lying: LyingLegs,
    /// Feet of the previous update while lying down or getting up from it
    /// (see [`Self::calm_feet`]).
    calmed: [Option<Transform>; 2],
    /// The seated foot whose turn it is to slide.
    seat_turn: Option<SeatTurn>,
    /// Filtered vertical speed of the neck pivot, m/s.
    vertical: f32,
    last_c1_y: Option<f32>,
    /// Time since the neck pivot last dropped fast, seconds.
    since_descent: f32,
}

/// Per-frame inputs that do not change inside one update.
struct Frame<'a> {
    torso: &'a Torso,
    cal: &'a Calibration,
    scale: f32,
    step_scale: f32,
    crouch: f32,
    /// Midpoint of the planted feet (horizontal), when both are planted.
    planted_mid: Option<Vec3>,
    /// Sideways weight-shift allowance, metres (see [`WEIGHT_SHIFT_FREE_M`]).
    shift_free: f32,
}

impl Locomotion {
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops all state; the next update plants the feet at rest.
    /// Restarts from nothing; the step counter keeps counting.
    pub fn reset(&mut self) {
        *self = Self {
            steps_taken: self.steps_taken,
            ..Self::new()
        };
    }

    /// Steps completed since creation (diagnostics, tests).
    pub fn steps_taken(&self) -> u64 {
        self.steps_taken
    }

    /// Filtered horizontal body velocity, m/s.
    pub fn velocity(&self) -> Vec3 {
        self.velocity
    }

    pub fn update(
        &mut self,
        torso: &Torso,
        posture: &PostureState,
        cal: &Calibration,
        step_length_scale: f32,
        dt: f32,
    ) -> Feet {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        self.track_velocity(torso.support, dt);
        self.track_descent(torso.c1.y, cal, dt);
        let scale = cal.proportions.height / REF_HEIGHT;
        let crouch = posture.weight(Posture::Crouching);
        let planted_mid = self.feet.as_ref().and_then(|f| {
            (f[0].step.is_none() && f[1].step.is_none())
                .then(|| ((f[0].planted.position + f[1].planted.position) * 0.5).horizontal())
        });
        let calm = 1.0
            - smoothstep(
                (self.velocity.length() - WEIGHT_SHIFT_SPEED.0)
                    / (WEIGHT_SHIFT_SPEED.1 - WEIGHT_SHIFT_SPEED.0),
            );
        let frame = Frame {
            torso,
            cal,
            scale,
            step_scale: step_length_scale.clamp(0.5, 1.5),
            crouch,
            planted_mid,
            shift_free: WEIGHT_SHIFT_FREE_M
                * scale
                * calm
                * posture.weight(Posture::Standing)
                * (1.0 - torso.hinge),
        };

        let rest = [frame.rest(0, Vec3::ZERO), frame.rest(1, Vec3::ZERO)];
        let feet = self.feet.get_or_insert([
            Foot {
                planted: rest[0],
                step: None,
            },
            Foot {
                planted: rest[1],
                step: None,
            },
        ]);
        let far = feet.iter().zip(&rest).any(|(f, r)| {
            f.planted
                .position
                .horizontal()
                .distance(r.position.horizontal())
                > SNAP_DISTANCE_M * frame.scale
        });
        // In dynamic mode only a discontinuity of the measured head can
        // reset the solver. Accumulated lag must be stepped out of.
        if far && self.dynamic.mode == GaitMode::Original {
            *feet = [
                Foot {
                    planted: rest[0],
                    step: None,
                },
                Foot {
                    planted: rest[1],
                    step: None,
                },
            ];
        }

        let w_loco = posture.weight(Posture::Standing) + posture.weight(Posture::Crouching);
        if self.dynamic.mode != GaitMode::Original {
            self.advance_dynamic(&frame, posture, dt);
        } else if w_loco >= 0.5 {
            self.advance_steps(&frame, posture, dt);
            if far || dt == 0.0 {
                self.diagnostics.reason = GaitReason::Reset;
            }
        }
        let loco = self.stepping_feet();
        let unsettled = self.update_seat(&frame, posture, dt);
        let lie = self.update_lying(&frame, posture, &loco, dt);
        let mut walked = loco;
        if let (true, Some(feet)) = (self.dynamic.mode != GaitMode::Original, &self.feet) {
            let p = &cal.proportions;
            let input = roll::RollInput {
                hips: [0, 1].map(|i| hip_joint(torso, cal, i)),
                velocity: self.velocity,
                forward: frame.forward(),
                leg: p.leg_length().max(0.1),
                height: p.height,
                sole: p.sole(),
                walking: !self.dynamic.locked,
            };
            self.roll.apply(feet, &mut walked, &input, dt);
        }
        let mut out = blend_feet(&frame, posture, walked, &self.seat, &lie, unsettled);
        self.calm_feet(&mut out, posture.weight(Posture::Lying) > 0.0, dt);
        if w_loco <= FOLLOW_BELOW {
            // Fully seated or lying: the output is the seated/lying pose
            // alone, so the planted feet can follow it invisibly.
            let lying = posture.weight(Posture::Lying) > posture.weight(Posture::Sitting);
            self.follow(&frame, &out, lying);
        }
        out
    }

    /// Lying down and getting up the feet cross poses that may point opposite
    /// ways: they turn and move there at the pace of a leg, and carry on
    /// until they have arrived.
    fn calm_feet(&mut self, feet: &mut Feet, lying: bool, dt: f32) {
        for (foot, calmed) in feet.iter_mut().zip(&mut self.calmed) {
            let Some(prev) = calmed.filter(|_| dt > 0.0) else {
                *calmed = lying.then_some(foot.transform);
                continue;
            };
            let to = foot.transform;
            let step = to.position - prev.position;
            let turn = prev.rotation.angle_to(to.rotation);
            let (reach, reach_turn) = (LYING_FOOT_MPS * dt, LYING_FOOT_TURN * dt);
            if step.length() <= reach && turn <= reach_turn {
                *calmed = lying.then_some(to);
                continue;
            }
            foot.transform = Transform::new(
                prev.position + step.clamp_length(reach),
                prev.rotation
                    .slerp(to.rotation, (reach_turn / turn.max(1.0e-5)).min(1.0)),
            );
            foot.planted = false;
            *calmed = Some(foot.transform);
        }
    }

    /// Lying legs. They start where the feet were.
    fn update_lying(
        &mut self,
        frame: &Frame,
        posture: &PostureState,
        loco: &Feet,
        dt: f32,
    ) -> [Transform; 2] {
        if posture.weight(Posture::Lying) <= 0.0 {
            self.lying.reset();
            return [loco[0].transform, loco[1].transform];
        }
        let from = [0, 1].map(|i| {
            let stand = posture.weight(Posture::Standing) + posture.weight(Posture::Crouching);
            let sit = posture.weight(Posture::Sitting);
            let foot = loco[i].transform.position;
            match self.seat[i] {
                Some(seat) if sit > 0.0 => foot.lerp(seat.position, sit / (sit + stand)),
                _ => foot,
            }
        });
        let body = LyingBody {
            hips: [0, 1].map(|i| hip_joint(frame.torso, frame.cal, i)),
            axis: frame.torso.lying_axis,
            rolls: frame.torso.rolls,
            floor_y: frame.cal.floor_y,
            p: &frame.cal.proportions,
        };
        self.lying.update(&body, from, dt)
    }

    /// While set, no new steps start (a step in the air still lands).
    pub fn set_hold(&mut self, hold: bool) {
        self.hold = hold;
    }

    /// Plants foot `i` where a low pose put it (heel on the floor, facing its
    /// yaw), so leaving that pose starts from there. It goes there at most
    /// `reach` metres this update ([`f32::INFINITY`]: at once), for while
    /// this foot still shows through the low pose.
    pub fn pin_foot(&mut self, i: usize, pose: &Transform, ankle_y: f32, reach: f32) {
        if let Some(feet) = self.feet.as_mut() {
            let from = feet[i].step.map_or(feet[i].planted, |s| s.pose());
            let mut p = pose.position;
            p.y = ankle_y;
            let to = Quat::from_yaw(pose.rotation.robust_yaw());
            let reach = reach.max(0.0);
            let turn = from.rotation.angle_to(to);
            let share = if turn > 1.0e-4 {
                (reach * PIN_TURN_RAD_PER_M / turn).min(1.0)
            } else {
                1.0
            };
            let at = if from.position.distance(p) <= reach {
                p
            } else {
                from.position + (p - from.position).clamp_length(reach)
            };
            feet[i].planted = Transform::new(at, from.rotation.slerp(to, share));
            feet[i].step = None;
        }
    }

    /// Feet for the torso to balance over (the previous update's).
    pub fn support(&self) -> Option<SupportFeedback> {
        let feet = self.feet.as_ref()?;
        Some(SupportFeedback {
            feet: [0, 1].map(|i| feet[i].step.map_or(feet[i].planted, |s| s.pose()).position),
            planted: [0, 1].map(|i| feet[i].step.is_none()),
            speed: self.velocity.length(),
            swing: (0..2).find_map(|i| {
                feet[i].step.map(|s| SwingCue {
                    foot: i,
                    progress: s.progress(),
                    travel: (s.to.position - s.from.position).horizontal(),
                })
            }),
        })
    }

    /// Body velocity from the support point: it barely moves when only the
    /// head turns, and not at all in a squat or a hip hinge.
    fn track_velocity(&mut self, neck: Vec3, dt: f32) {
        if let (Some(prev), true) = (self.last_neck, dt > 0.0) {
            let raw = ((neck - prev) / dt).horizontal();
            if raw.is_finite() {
                let a = 1.0 - (-dt / VELOCITY_TAU_S).exp();
                self.velocity = self.velocity.lerp(raw.clamp_length(5.0), a);
            }
        }
        self.last_neck = Some(neck);
    }

    /// Tracks how fast the neck pivot drops (see [`DESCENT_HOLD_MPS`]).
    fn track_descent(&mut self, c1_y: f32, cal: &Calibration, dt: f32) {
        if let (Some(prev), true) = (self.last_c1_y, dt > 0.0) {
            let raw = (c1_y - prev) / dt;
            if raw.is_finite() {
                let a = 1.0 - (-dt / VERTICAL_TAU_S).exp();
                self.vertical += (raw.clamp(-5.0, 5.0) - self.vertical) * a;
            }
        }
        self.last_c1_y = Some(c1_y);
        let standing_c1 = cal.floor_y + cal.eye_height() + cal.proportions.eye_to_c1.y;
        let drop = standing_c1 - c1_y;
        let min_drop = DESCENT_MIN_DROP_M * cal.proportions.height / REF_HEIGHT;
        if self.vertical < -DESCENT_HOLD_MPS && drop > min_drop {
            self.since_descent = 0.0;
        } else {
            self.since_descent += dt;
        }
    }

    /// Seated feet: planted on the floor where the stepping feet were when
    /// sitting down began, so the hips move over them (knees bend sitting
    /// down, legs straighten standing up) instead of the feet hanging from
    /// the hips. A foot out of reach of its hip, or turned far from the
    /// seated facing, slides towards its seated pose, one foot at a time.
    /// Frozen while leaving the seat. Returns which foot holds the slide
    /// turn (published unplanted).
    fn update_seat(&mut self, frame: &Frame, posture: &PostureState, dt: f32) -> [bool; 2] {
        if posture.weight(Posture::Sitting) <= 0.0 {
            self.seat = [None; 2];
            self.seat_turn = None;
            return [false; 2];
        }
        let feet = self.feet.as_ref().expect("feet initialised in update");
        let p = &frame.cal.proportions;
        let leg = p.leg_length().max(0.1);
        let (fwd, right) = (frame.forward(), frame.right());
        let floor = frame.ankle_y();
        let mut wanted = [None; 2];
        for i in 0..2 {
            let fresh = seated_foot(frame, i);
            let pin = self.seat[i].get_or_insert_with(|| {
                // A foot in the air is pinned where it was going to land.
                let Some(step) = feet[i].step else {
                    return feet[i].planted;
                };
                let from = step.to;
                let mut at = from.position;
                at.y = floor;
                Transform::new(at, Quat::from_yaw(from.rotation.robust_yaw()))
            });
            if posture.current != Posture::Sitting || dt <= 0.0 {
                continue;
            }
            let hip = hip_joint(frame.torso, frame.cal, i);
            let to = pin.position - hip;
            let reach = to.length() / leg;
            let ahead = to.horizontal().dot(fwd) / leg;
            let spread = to.horizontal().dot(right).abs() / leg;
            let own_side = (pin.position - frame.torso.pelvis.position)
                .horizontal()
                .dot(right)
                * SIDES[i]
                >= -SEAT_CROSS * leg;
            let turn = pin.rotation.angle_to(fresh.rotation);
            let ok = (SEAT_REACH.0..=SEAT_REACH.1).contains(&reach)
                && ahead >= -SEAT_BEHIND
                && spread <= SEAT_SPREAD
                && own_side
                && turn <= SEAT_TURN;
            if !ok {
                wanted[i] = Some((fresh, turn));
            }
        }
        self.pass_seat_turn([0, 1].map(|i| wanted[i].is_some()), dt);
        let slider = self.seat_turn.map(|t| t.foot);
        if let Some((i, (fresh, turn))) = slider.and_then(|i| Some((i, wanted[i]?))) {
            let pin = self.seat[i].as_mut().expect("pinned above");
            let gap = fresh.position - pin.position;
            let len = gap.length();
            let push = len.min(SEAT_SLIDE_MPS * dt);
            pin.position += gap.normalize_or(Vec3::ZERO) * push;
            let along = if len > 1.0e-4 { push / len } else { 1.0 };
            let spin = if turn > 1.0e-4 {
                (SEAT_TURN_RAD_S * dt / turn).min(1.0)
            } else {
                1.0
            };
            pin.rotation = pin.rotation.slerp(fresh.rotation, along.max(spin));
        }
        [0, 1].map(|i| slider == Some(i))
    }

    /// Gives, keeps or ends the slide turn; `wanted`: feet that need to slide.
    fn pass_seat_turn(&mut self, wanted: [bool; 2], dt: f32) {
        let dt = dt.max(0.0);
        let mut next = wanted.iter().position(|&w| w);
        if let Some(turn) = self.seat_turn.as_mut() {
            turn.held += dt;
            turn.rested = if wanted[turn.foot] {
                0.0
            } else {
                turn.rested + dt
            };
            let other = 1 - turn.foot;
            let done = turn.rested >= SEAT_SETTLE_S;
            if !done && !(wanted[other] && turn.held >= SEAT_HOLD_MAX_S) {
                return;
            }
            if wanted[other] {
                next = Some(other);
            }
        }
        self.seat_turn = next.map(|foot| SeatTurn {
            foot,
            held: 0.0,
            rested: 0.0,
        });
    }

    fn stepping_feet(&self) -> Feet {
        let feet = self.feet.as_ref().expect("feet initialised in update");
        let pose = |f: &Foot| FootPose {
            transform: f.step.map_or(f.planted, |s| s.pose()),
            planted: f.step.is_none(),
        };
        [pose(&feet[0]), pose(&feet[1])]
    }

    /// `lying`: the feet point anywhere (backwards face down); they will stand
    /// facing with the body.
    fn follow(&mut self, frame: &Frame, out: &Feet, lying: bool) {
        let floor = frame.cal.floor_y + frame.cal.proportions.ankle_height;
        if let Some(feet) = self.feet.as_mut() {
            for (i, (foot, pose)) in feet.iter_mut().zip(out).enumerate() {
                let yaw = if lying {
                    frame.torso.stance_yaw - SIDES[i] * TOE_OUT
                } else {
                    pose.transform.rotation.robust_yaw()
                };
                let mut p = pose.transform.position;
                p.y = floor;
                foot.planted = Transform::new(p, Quat::from_yaw(yaw));
                // Getting up they are still on the very same spot.
                if let Some(pin) = self.seat[i].filter(|pin| {
                    !lying
                        && pin.position.distance(p) < SAME_SPOT_M
                        && pin.rotation.angle_to(foot.planted.rotation) < SAME_SPOT_RAD
                }) {
                    foot.planted = pin;
                }
                foot.step = None;
            }
        }
        self.still_for = 0.0;
        self.quiet_for = 0.0;
    }

    fn advance_steps(&mut self, frame: &Frame, posture: &PostureState, dt: f32) {
        if self
            .feet
            .is_none_or(|f| f.iter().all(|foot| foot.step.is_none()))
        {
            self.diagnostics.reason = GaitReason::Idle;
        }
        let speed = self.velocity.length();
        let velocity = self.velocity;
        self.since_landing += dt;
        // "Still" = not translating and the torso not turning.
        let torso_turned =
            angle_diff(self.torso_anchor, frame.torso.stance_yaw).abs() > SETTLE_TORSO_WINDOW;
        if torso_turned {
            self.torso_anchor = frame.torso.stance_yaw;
        }
        if speed < STILL_SPEED && !torso_turned {
            self.still_for += dt;
        } else {
            self.still_for = 0.0;
        }
        if speed < STILL_SPEED {
            self.quiet_for += dt;
        } else {
            self.quiet_for = 0.0;
        }

        let feet = self.feet.as_mut().expect("feet initialised in update");
        // Advance an active step (at most one foot is ever in the air).
        let mut landed = None;
        for i in 0..2 {
            let other = feet[1 - i].planted.position;
            if let Some(step) = feet[i].step.as_mut() {
                if step.progress() < RETARGET_UNTIL {
                    let target = frame.keep_apart(i, frame.target(i, velocity), other);
                    let a = 1.0 - (-dt / RETARGET_TAU_S).exp();
                    step.to = Transform::new(
                        step.to.position.lerp(target.position, a),
                        step.to.rotation.slerp(target.rotation, a),
                    );
                }
                step.elapsed += dt;
                if step.progress() >= 1.0 {
                    feet[i].planted = step.to;
                    feet[i].step = None;
                    landed = Some(i);
                }
            }
        }
        if let Some(i) = landed {
            self.last_side = Some(i);
            self.since_landing = 0.0;
            self.steps_taken += 1;
        }
        let w_loco = posture.weight(Posture::Standing) + posture.weight(Posture::Crouching);
        if self.hold
            || feet.iter().any(|f| f.step.is_some())
            || self.since_landing < LANDING_GAP_S
            || w_loco < STEP_START_MIN_LOCO
            || posture.height_ratio < ANCHOR_BELOW_RATIO
            || self.since_descent < DESCENT_LATCH_S
        {
            return;
        }

        // Pick the foot that is most out of place.
        let crouch = posture.weight(Posture::Crouching);
        let hinge = frame.torso.hinge;
        // A lean that may be starting makes steps wait a little longer.
        let hint = frame.torso.lean_hint * (1.0 - hinge);
        let trigger_scale = frame.scale
            * (1.0 + (CROUCH_TRIGGER_SCALE - 1.0) * crouch)
            * (1.0 + 1.5 * hinge)
            * (1.0 + LEAN_HINT_TRIGGER * hint);
        let trigger = if speed > MOVING_SPEED && hinge <= 0.0 && hint <= 0.0 {
            TRIGGER_MOVING_M
        } else {
            TRIGGER_STILL_M
        } * trigger_scale;
        // Settle steps only when standing upright (never in a squat or hip hinge).
        let settle = self.still_for > SETTLE_AFTER_S
            && self.since_landing > SETTLE_GAP_S
            && posture.is_settled()
            && posture.current == Posture::Standing
            && hinge < 0.05;
        let (settle_m, settle_yaw) = if self.quiet_for < SETTLE_AFTER_S + SETTLE_WINDOW_S {
            (SETTLE_M * frame.scale, SETTLE_YAW)
        } else {
            (SETTLE_HELD_M * frame.scale, SETTLE_HELD_YAW)
        };
        let trigger_yaw = if speed < MOVING_SPEED {
            TRIGGER_PIVOT_YAW
        } else {
            TRIGGER_YAW
        };
        // Sideways travel: which foot leads (`Some(side index)`).
        let lateral_v = velocity.dot(frame.right());
        let lead_foot = (speed > MOVING_SPEED * 0.75 && lateral_v.abs() > LATERAL_SHARE * speed)
            .then_some(if lateral_v > 0.0 { 1 } else { 0 });
        let targets = [frame.target(0, velocity), frame.target(1, velocity)];
        let settle_err = frame.settle_errors(
            [feet[0].planted.position, feet[1].planted.position],
            [targets[0].position, targets[1].position],
        );
        let mut best: Option<(usize, f32)> = None;
        for (i, foot) in feet.iter().enumerate() {
            let target = targets[i];
            let dist = foot
                .planted
                .position
                .horizontal()
                .distance(target.position.horizontal());
            let yaw_err = angle_diff(
                foot.planted.rotation.robust_yaw(),
                target.rotation.robust_yaw(),
            )
            .abs();
            let needed = dist > trigger
                || yaw_err > trigger_yaw
                || (settle && (settle_err[i] > settle_m || yaw_err > settle_yaw));
            if !needed {
                continue;
            }
            let mut score = dist + yaw_err * 0.15;
            if Some(i) != self.last_side {
                // Alternate feet when both are comparably out of place.
                score *= 1.4;
            }
            if lead_foot == Some(i) && feet[1 - i].step.is_none() && self.last_side != Some(i) {
                // Sideways, the foot on the side of travel opens first.
                score *= LEAD_FOOT_BONUS;
            }
            if best.is_none_or(|(_, s)| score > s) {
                best = Some((i, score));
            }
        }
        let Some((i, _)) = best else {
            return;
        };
        self.diagnostics.reason = if settle {
            GaitReason::Settle
        } else if lead_foot.is_some() {
            GaitReason::Lateral
        } else if angle_diff(
            feet[i].planted.rotation.robust_yaw(),
            targets[i].rotation.robust_yaw(),
        )
        .abs()
            > trigger_yaw
        {
            GaitReason::Turn
        } else {
            GaitReason::Walk
        };
        let other = feet[1 - i].planted.position;
        let to = frame.keep_apart(i, frame.target(i, velocity), other);
        let from = feet[i].planted;
        let gather = lead_foot.is_some_and(|lead| lead != i);
        let dist = from
            .position
            .horizontal()
            .distance(to.position.horizontal());
        let base_duration =
            (0.35 - 0.06 * speed).clamp(0.25, 0.35) * (0.72 + 0.28 * (dist / 0.35).min(1.0));
        // Long recovery steps (e.g. rising from lying) scale duration with
        // distance so foot swing speed stays within realistic human limits.
        let base_duration = if gather {
            base_duration * GATHER_DURATION
        } else {
            base_duration
        };
        let duration = base_duration.max(dist / 1.85);
        let lift = (0.045 + 0.04 * (dist / 0.4).min(1.0)) * frame.scale;
        feet[i].step = Some(Step {
            sample: None,
            fast: false,
            from,
            to,
            elapsed: 0.0,
            duration,
            lift,
        });
        self.still_for = 0.0;
        self.quiet_for = 0.0;
    }
}

impl Frame<'_> {
    fn forward(&self) -> Vec3 {
        Vec3::from_yaw(self.torso.stance_yaw)
    }

    fn right(&self) -> Vec3 {
        self.forward().cross(Vec3::UP)
    }

    fn ankle_y(&self) -> f32 {
        self.cal.floor_y + self.cal.proportions.ankle_height
    }

    /// Neutral stance pose of foot `i`, shifted by `offset`.
    fn rest(&self, i: usize, offset: Vec3) -> Transform {
        // Support centre: under the neck pivot (over the feet in a squat
        // too), or where it was before a hip hinge.
        let mut centre = self.torso.support.horizontal();
        // A small sideways drift while standing still is a weight shift onto
        // one foot, not a reason to move the feet.
        if let (Some(mid), true) = (self.planted_mid, self.shift_free > 0.0) {
            let right = self.right();
            let lateral = (centre - mid).dot(right);
            centre -= right * lateral.clamp(-self.shift_free, self.shift_free);
        }
        let side = SIDES[i];
        let mut pos = centre + self.right() * (side * self.half_width()) + offset;
        pos.y = self.ankle_y();
        Transform::new(pos, Quat::from_yaw(self.torso.stance_yaw - side * TOE_OUT))
    }

    /// Where a step of foot `i` should land, looking ahead along `velocity`.
    /// Velocity look-ahead fades out during a hip hinge so bending over a
    /// table does not project a false walking target.
    fn target(&self, i: usize, velocity: Vec3) -> Transform {
        let max_lead = self.cal.proportions.leg_length() * MAX_LEAD_OF_LEG * self.step_scale;
        let lead = (velocity * (LEAD_S * self.step_scale * (1.0 - self.torso.hinge)))
            .clamp_length(max_lead);
        self.rest(i, lead)
    }

    /// Pushes a landing spot outwards so the feet never cross or overlap.
    fn keep_apart(&self, i: usize, mut to: Transform, other: Vec3) -> Transform {
        let right = self.right();
        let side = SIDES[i];
        let min_gap = MIN_FEET_GAP_M * self.scale;
        // Lateral position of the landing spot relative to the other foot,
        // positive = on its own side.
        let lateral = (to.position - other).horizontal().dot(right) * side;
        if lateral < min_gap {
            to.position += right * (side * (min_gap - lateral));
        }
        // Nor further apart than the neutral stance plus [`MAX_OPEN_M`].
        let max_gap = 2.0 * self.half_width() + MAX_OPEN_M * self.scale;
        if lateral > max_gap {
            to.position -= right * (side * (lateral - max_gap));
        }
        to
    }

    /// Neutral distance from the stance centre to each foot, sideways.
    fn half_width(&self) -> f32 {
        self.cal.proportions.hip_half_width
            * STANCE_WIDTH
            * (1.0 + CROUCH_STANCE_BONUS * self.crouch)
    }

    /// How far each planted foot is from its target for settle steps: the
    /// part of a front/back stagger between the feet within
    /// [`STAGGER_FREE_M`] does not count.
    fn settle_errors(&self, feet: [Vec3; 2], targets: [Vec3; 2]) -> [f32; 2] {
        let fwd = self.forward();
        let right = self.right();
        let d = [0, 1].map(|i| (feet[i] - targets[i]).horizontal());
        let fore = [d[0].dot(fwd), d[1].dot(fwd)];
        let common = (fore[0] + fore[1]) * 0.5;
        let stagger = (fore[0] - fore[1]) * 0.5;
        let free = STAGGER_FREE_M * self.scale;
        let excess = stagger.signum() * (stagger.abs() - free).max(0.0);
        [0, 1].map(|i| {
            let f = common + if i == 0 { excess } else { -excess };
            (d[i].dot(right).powi(2) + f * f).sqrt()
        })
    }
}

/// Seated and lying leg poses, blended with the stepping feet. `seat`: the
/// pinned seated feet (`unsettled`: which of them is sliding).
fn blend_feet(
    frame: &Frame,
    posture: &PostureState,
    loco: Feet,
    seat: &[Option<Transform>; 2],
    lie: &[Transform; 2],
    unsettled: [bool; 2],
) -> Feet {
    let w_loco = posture.weight(Posture::Standing) + posture.weight(Posture::Crouching);
    let w_sit = posture.weight(Posture::Sitting);
    let w_lie = posture.weight(Posture::Lying);
    if w_loco >= 1.0 {
        return loco;
    }
    let mut out = loco;
    for (i, foot) in out.iter_mut().enumerate() {
        let sit = seat[i].unwrap_or_else(|| seated_foot(frame, i));
        let pos =
            loco[i].transform.position * w_loco + sit.position * w_sit + lie[i].position * w_lie;
        let mut rot = loco[i].transform.rotation;
        if w_loco + w_sit > 0.0 {
            rot = rot.slerp(sit.rotation, w_sit / (w_loco + w_sit));
        }
        rot = rot.slerp(lie[i].rotation, w_lie);
        // Sitting down on a foot that stays where it stood.
        if w_lie <= 0.0 && loco[i].planted && !unsettled[i] && seat[i] == Some(loco[i].transform) {
            continue;
        }
        *foot = FootPose {
            transform: Transform::new(pos, rot),
            planted: w_sit >= 1.0 && seat[i].is_some() && !unsettled[i],
        };
    }
    out
}

/// Hip joint `i` in world space.
pub(crate) fn hip_joint(torso: &Torso, cal: &Calibration, i: usize) -> Vec3 {
    torso.pelvis.transform_point(Vec3::new(
        SIDES[i] * cal.proportions.hip_half_width,
        0.0,
        0.0,
    ))
}

/// Thighs forward and slightly down, shins down to the floor. Always on the
/// floor and within reach: hips higher than a seat (standing up while still
/// seated) bring the feet in under them instead of leaving them dangling.
fn seated_foot(frame: &Frame, i: usize) -> Transform {
    let p = &frame.cal.proportions;
    let fwd = frame.forward();
    let hip = hip_joint(frame.torso, frame.cal, i);
    let (s, c) = (10.0 * DEG).sin_cos();
    let knee_y = hip.y - p.thigh * s;
    let floor = frame.ankle_y();
    let drop = (knee_y - floor).clamp(0.0, p.shin);
    let reach = (p.shin * p.shin - drop * drop).max(0.0).sqrt();
    let ahead = p.thigh * c + reach.min(0.15 * frame.scale);
    let rise = (hip.y - floor).max(0.0);
    let max_ahead = ((SEAT_FRESH_REACH * p.leg_length()).powi(2) - rise * rise)
        .max(0.0)
        .sqrt();
    let mut ankle = hip + fwd * ahead.min(max_ahead);
    ankle.y = floor;
    Transform::new(
        ankle,
        Quat::from_yaw(frame.torso.stance_yaw - SIDES[i] * TOE_OUT),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::BodyConfig;
    use crate::pelvis::TorsoSolver;
    use crate::posture::PostureTracker;

    const DT: f32 = 1.0 / 90.0;

    struct Rig {
        cal: Calibration,
        torso: TorsoSolver,
        posture: PostureTracker,
        loco: Locomotion,
    }

    impl Rig {
        fn new() -> Self {
            Self {
                cal: Calibration::assumed(1.70, 0.0, 0.0),
                torso: TorsoSolver::new(&BodyConfig::default()),
                posture: PostureTracker::new(),
                loco: Locomotion::new(),
            }
        }

        fn eye(&self) -> f32 {
            self.cal.eye_height()
        }

        fn tick(&mut self, head: Transform) -> Feet {
            let st = self
                .posture
                .update(&head, &self.cal, crate::config::SitMode::Auto, DT);
            self.torso.set_support(self.loco.support());
            let t = self.torso.update(&head, [None, None], &self.cal, &st, DT);
            self.loco.update(&t, &st, &self.cal, 1.0, DT)
        }

        fn run(&mut self, secs: f32, f: impl Fn(f32) -> Transform) -> Vec<Feet> {
            let n = (secs / DT) as usize;
            (0..n).map(|i| self.tick(f(i as f32 * DT))).collect()
        }
    }

    fn head(x: f32, y: f32, z: f32, yaw: f32) -> Transform {
        Transform::new(Vec3::new(x, y, z), Quat::from_yaw(yaw))
    }

    /// Largest movement of a foot between two frames in which it was planted.
    fn planted_slip(frames: &[Feet]) -> f32 {
        frames
            .windows(2)
            .flat_map(|w| {
                (0..2)
                    .filter(move |&i| w[0][i].planted && w[1][i].planted)
                    .map(move |i| {
                        w[0][i]
                            .transform
                            .position
                            .distance(w[1][i].transform.position)
                    })
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn standing_with_head_jitter_never_steps() {
        let mut r = Rig::new();
        let eye = r.eye();
        let frames = r.run(30.0, |t| {
            // 1 cm sway at 0.3 Hz plus 2 mm jitter, ±15° look-around.
            let sway = 0.01 * (t * 1.9).sin();
            let n = 0.002 * (t * 97.0).sin();
            head(sway + n, eye + n, n, 0.26 * (t * 0.7).sin())
        });
        assert_eq!(r.loco.steps_taken(), 0);
        assert_eq!(planted_slip(&frames), 0.0);
        assert!(frames.iter().all(|f| f[0].planted && f[1].planted));
    }

    #[test]
    fn a_pinned_foot_goes_there_gradually_while_it_shows() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        let planted = |r: &Rig| r.loco.feet.as_ref().unwrap()[0].planted;
        let from = planted(&r);
        let to = head(0.5, 0.0, -0.5, 2.0);
        r.loco.pin_foot(0, &to, from.position.y, 0.03);
        let moved = from.position.distance(planted(&r).position);
        let turned = from.rotation.angle_to(planted(&r).rotation);
        assert!((moved - 0.03).abs() < 1.0e-4, "moved {moved}");
        assert!((turned - 0.12).abs() < 1.0e-3, "turned {turned}");
        r.loco.pin_foot(0, &to, from.position.y, f32::INFINITY);
        let at = planted(&r);
        assert!((at.position.x - 0.5).abs() < 1.0e-4, "{at:?}");
        assert!(at.rotation.angle_to(to.rotation) < 1.0e-3, "{at:?}");
    }

    #[test]
    fn moving_30_cm_takes_few_steps_and_feet_end_under_the_body() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        // Shift 30 cm sideways over 0.6 s, then hold 3 s.
        let frames = r.run(3.6, |t| head(0.3 * (t / 0.6).min(1.0), eye, 0.0, 0.0));
        let steps = r.loco.steps_taken();
        assert!((1..=4).contains(&steps), "steps = {steps}");
        assert_eq!(planted_slip(&frames), 0.0);
        let last = frames.last().unwrap();
        assert!(last[0].planted && last[1].planted);
        let mid = (last[0].transform.position + last[1].transform.position) * 0.5;
        assert!((mid.x - 0.3).abs() < 0.08, "feet centre {mid:?}");
        // Never both feet in the air.
        assert!(frames.iter().all(|f| f[0].planted || f[1].planted));
    }

    #[test]
    fn walking_alternates_feet_and_keeps_up() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        // Walk forward (-Z) at 0.8 m/s for 4 s.
        let frames = r.run(4.0, |t| head(0.0, eye, -0.8 * t, 0.0));
        let steps = r.loco.steps_taken();
        assert!(steps >= 6, "only {steps} steps for 3.2 m");
        assert!(frames.iter().all(|f| f[0].planted || f[1].planted));
        let last = frames.last().unwrap();
        let mid = (last[0].transform.position + last[1].transform.position) * 0.5;
        assert!((mid.z + 3.2).abs() < 0.6, "feet lag: {mid:?}");
        // Feet never cross.
        for f in &frames {
            assert!(f[0].transform.position.x < f[1].transform.position.x);
        }
    }

    #[test]
    fn turning_in_place_reorients_the_feet() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        // The torso aligns once the head has settled (1.5 s), then the feet settle.
        let frames = r.run(7.0, |t| head(0.0, eye, 0.0, (t / 2.0).min(1.0) * 1.6));
        let last = frames.last().unwrap();
        for f in last {
            assert!(angle_diff(f.transform.rotation.robust_yaw(), 1.6).abs() < 0.35);
            assert!(f.planted);
        }
        assert_eq!(planted_slip(&frames), 0.0);
    }

    #[test]
    fn squatting_keeps_feet_planted() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        let frames = r.run(4.0, |t| {
            let u = (t * PI / 2.0).sin().abs();
            head(0.0, eye * (1.0 - 0.4 * u), -0.03 * u, 0.0)
        });
        assert_eq!(r.loco.steps_taken(), 0);
        assert_eq!(planted_slip(&frames), 0.0);
    }

    #[test]
    fn sitting_down_and_standing_up_keep_the_feet_planted_on_the_floor() {
        let mut r = Rig::new();
        let eye = r.eye();
        let ankle = r.cal.proportions.ankle_height;
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        let start = r.run(0.1, |_| head(0.0, eye, 0.0, 0.0));
        let stood = start.last().unwrap().map(|f| f.transform.position);
        // Sits down onto a chair behind (head back 25 cm), stays, then
        // stands up quickly (0.6 s) and stays.
        let mut frames = r.run(1.2, |t| {
            let u = smoothstep(t / 1.2);
            head(0.0, eye * (1.0 - 0.28 * u), 0.25 * u, 0.0)
        });
        assert_eq!(r.loco.steps_taken(), 0, "stepped while sitting down");
        let seated = r.run(2.0, |_| head(0.0, eye * 0.72, 0.25, 0.0));
        assert_eq!(r.posture.state().current, Posture::Sitting);
        // The feet stayed where the person stood, planted and still.
        for f in seated.last().unwrap().iter().zip(stood) {
            assert!(f.0.planted);
            assert!(f.0.transform.position.distance(f.1) < 0.03);
        }
        assert_eq!(planted_slip(&seated), 0.0);
        frames.extend(seated);
        frames.extend(r.run(0.6, |t| {
            let u = smoothstep(t / 0.6);
            head(0.0, eye * (0.72 + 0.28 * u), 0.25 - 0.25 * u, 0.0)
        }));
        let up = r.run(2.0, |_| head(0.0, eye, 0.0, 0.0));
        assert_eq!(r.posture.state().current, Posture::Standing);
        // Never dangling: on the floor until standing takes over (a step
        // after that may lift a foot).
        for (k, f) in frames.iter().enumerate() {
            for foot in f {
                let y = foot.transform.position.y;
                assert!((y - ankle).abs() < 0.02, "foot at {y} m in frame {k}");
            }
        }
        frames.extend(up);
        for (k, w) in frames.windows(2).enumerate() {
            for (i, (a, b)) in w[0].iter().zip(&w[1]).enumerate() {
                let d = a.transform.position.distance(b.transform.position);
                assert!(d < 0.03, "foot {i} jumped {d} at frame {k}");
            }
        }
        let last = frames.last().unwrap();
        assert!(last[0].planted && last[1].planted);
        let mid = (last[0].transform.position + last[1].transform.position) * 0.5;
        assert!(
            mid.horizontal().length() < 0.15,
            "feet not under the body: {mid:?}"
        );
    }

    #[test]
    fn seated_feet_out_of_reach_slide_one_at_a_time() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        r.run(1.2, |t| {
            let u = smoothstep(t / 1.2);
            head(0.0, eye * (1.0 - 0.28 * u), 0.25 * u, 0.0)
        });
        r.run(1.0, |_| head(0.0, eye * 0.72, 0.25, 0.0));
        // Scoots the chair 60 cm back: the feet cannot stay.
        let frames = r.run(3.0, |t| {
            head(0.0, eye * 0.72, 0.25 + 0.6 * smoothstep(t / 1.0), 0.0)
        });
        assert_eq!(r.posture.state().current, Posture::Sitting);
        assert!(frames.iter().all(|f| f[0].planted || f[1].planted));
        let hip_z = 0.25 + 0.6 + 0.08;
        for f in frames.last().unwrap() {
            assert!(f.planted);
            let ahead = hip_z - f.transform.position.z;
            assert!(ahead > 0.2 && ahead < 0.8, "seated foot {ahead} m ahead");
        }
    }

    #[test]
    fn seated_planted_flag_does_not_flicker_while_scooting_slowly() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        r.run(1.2, |t| {
            let u = smoothstep(t / 1.2);
            head(0.0, eye * (1.0 - 0.28 * u), 0.25 * u, 0.0)
        });
        r.run(1.0, |_| head(0.0, eye * 0.72, 0.25, 0.0));
        // The chair creeps back: both feet keep falling just out of reach.
        let frames = r.run(6.0, |t| {
            head(0.0, eye * 0.72, 0.25 + 0.8 * (t / 5.0).min(1.0), 0.0)
        });
        let mut slid = false;
        for i in 0..2 {
            let flags: Vec<bool> = frames.iter().map(|f| f[i].planted).collect();
            slid |= flags.contains(&false);
            let runs: Vec<usize> = flags.chunk_by(|a, b| a == b).map(<[bool]>::len).collect();
            // The first and last runs are cut off by the recording.
            for len in runs.iter().skip(1).take(runs.len().saturating_sub(2)) {
                assert!(*len as f32 * DT >= 0.2, "foot {i} runs {runs:?}");
            }
        }
        assert!(slid, "the feet never had to slide");
    }

    #[test]
    fn a_fresh_seated_foot_never_dangles_under_high_hips() {
        let mut r = Rig::new();
        let eye = r.eye();
        let seated = PostureState::settled(Posture::Sitting);
        // Hips at standing height while seated (forced sitting mode).
        let torso = r.torso.update(
            &head(0.0, eye, 0.0, 0.0),
            [None, None],
            &r.cal,
            &seated,
            0.0,
        );
        let frame = Frame {
            torso: &torso,
            cal: &r.cal,
            scale: 1.0,
            step_scale: 1.0,
            crouch: 0.0,
            planted_mid: None,
            shift_free: 0.0,
        };
        let p = r.cal.proportions;
        for i in 0..2 {
            let foot = seated_foot(&frame, i).position;
            let hip = hip_joint(&torso, &r.cal, i);
            assert!((foot.y - p.ankle_height).abs() < 1.0e-4);
            // Straight under the hip: the shins cannot reach the floor ahead.
            let ahead = (foot - hip).horizontal().length();
            assert!(ahead < 0.05, "seated foot {ahead} m ahead of high hips");
        }
    }

    #[test]
    fn far_jump_replants_instead_of_walking() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(0.5, |_| head(0.0, eye, 0.0, 0.0));
        let frames = r.run(0.5, |_| head(5.0, eye, 0.0, 0.0));
        let f = frames.last().unwrap();
        assert!((f[0].transform.position.x - 5.0).abs() < 0.3);
        assert!(f[0].planted && f[1].planted);
    }

    #[test]
    fn side_stepping_leads_with_the_travel_side_and_never_spreads_into_an_a() {
        let mut r = Rig::new();
        let eye = r.eye();
        r.run(1.0, |_| head(0.0, eye, 0.0, 0.0));
        // Quick sideways lurch to the right (+X): 45 cm in 0.5 s, then hold.
        let frames = r.run(2.0, |t| head(0.45 * smoothstep(t / 0.5), eye, 0.0, 0.0));
        let first = frames
            .iter()
            .find(|f| !f[0].planted || !f[1].planted)
            .expect("strafing steps");
        assert!(!first[1].planted, "right foot should open first");
        let p = r.cal.proportions;
        // Neutral stance plus at most 10 cm.
        let max_gap = 2.0 * p.hip_half_width * STANCE_WIDTH + 0.10 * p.height / REF_HEIGHT;
        for f in &frames {
            let gap = f[1].transform.position.x - f[0].transform.position.x;
            assert!(gap <= max_gap + 1e-3, "stance {gap} > {max_gap}");
            assert!(gap > 0.0);
        }
        assert!(frames.iter().all(|f| f[0].planted || f[1].planted));
        assert_eq!(planted_slip(&frames), 0.0);
    }
}
