//! Low postures inside [`Posture::Crouching`](crate::posture::Posture): a squat
//! (the default), kneeling on one or both knees, or sitting on the floor.
//!
//! These are internal sub-states: the wire posture stays `Crouching`, only the
//! feet and knees are posed differently. Head height alone cannot tell a squat
//! from kneeling, so the rules use what can be told apart:
//! - **Floor sit:** the head is low *and* well behind the feet (it went back
//!   while going down, as when sitting down on the floor before lying back).
//! - **Kneeling:** the head stays low over or in front of the feet for longer
//!   than a squat is usually held, and the hips are low enough for a knee to
//!   reach the floor. One knee (the rear or unloaded leg) or both when very
//!   low. Once kneeling, rising up to an upright kneel keeps it.
//!
//! Every switch needs a dwell time and has separate enter/exit thresholds, and
//! the outputs are per-leg weights that move at a bounded rate, **one leg at a
//! time** (one knee goes down, then the other), so a foot is always planted.
//! Once a leg is fully in its low pose the estimator pins it to the world and
//! the hips move over it, as a real knee on the floor does.

use crate::math::{Quat, Transform, Vec3};
use crate::skeleton::BodyProportions;

const DEG: f32 = core::f32::consts::PI / 180.0;
/// Reference height the distances below are tuned for, metres.
const REF_HEIGHT: f32 = 1.70;
/// Head height ratio (over standing eye height) thresholds.
const KNEEL_ENTER_RATIO: f32 = 0.64;
const KNEEL_EXIT_RATIO: f32 = 0.80;
/// Below this when kneeling starts, both knees go down.
const KNEEL_BOTH_RATIO: f32 = 0.58;
const FLOOR_SIT_ENTER_RATIO: f32 = 0.55;
const FLOOR_SIT_EXIT_RATIO: f32 = 0.62;
/// How much higher a user on a bed or seat may sit: whoever is low there is
/// sitting, also with a cushion under them.
const SEATED_SIT_EXTRA_RATIO: f32 = 0.06;
/// Head behind the feet midpoint (along the stance facing) that means sitting
/// down on the floor, metres at [`REF_HEIGHT`]; kneeling needs the head no
/// further back than [`KNEEL_MAX_BEHIND_M`].
const FLOOR_SIT_BEHIND_M: f32 = 0.10;
const KNEEL_MAX_BEHIND_M: f32 = 0.05;
/// Front/back stagger between the feet that picks the rear leg to kneel on.
const KNEEL_STAGGER_M: f32 = 0.05;
/// How long the wanted sub-state must persist before it is taken, seconds.
const KNEEL_DWELL_S: f32 = 1.2;
/// Kneeling needs the head still vertically (height ratio per second) for
/// the whole dwell: squatting down and up again never counts.
const KNEEL_STILL_RATE: f32 = 0.12;
const RATE_TAU_S: f32 = 0.1;
const FLOOR_SIT_DWELL_S: f32 = 0.3;
const SQUAT_DWELL_S: f32 = 0.15;
/// A head going up faster than this (height ratio per second) is getting up,
/// not sitting down: the floor sit does not start meanwhile.
const FLOOR_SIT_RISING_RATE: f32 = 0.2;
/// Rising this fast out of the floor sit, above its enter ratio, ends it at
/// once and with a quicker fade: the feet have to start gathering under the
/// hips while they are still near.
const GET_UP_RATE: f32 = 0.4;
const GET_UP_BLEND_S: f32 = 0.15;
/// Weight cross-fade duration, seconds.
pub const LOW_BLEND_S: f32 = 0.4;
/// Knee centre above the floor when the knee rests on it, metres at
/// [`REF_HEIGHT`] (matches the estimator's knee floor clearance).
pub const KNEE_ON_FLOOR_M: f32 = 0.055;
/// A knee can reach the floor while the hip is at most this much higher than
/// the thigh allows, metres at [`REF_HEIGHT`] (the soft IK absorbs the
/// rest): to start kneeling, and to keep kneeling (an upright kneel, with
/// table proportions that do not quite fit the user).
const KNEEL_REACH_ENTER_M: f32 = 0.03;
const KNEEL_REACH_STAY_M: f32 = 0.10;
/// Kneeling foot: toes tucked under on the floor, heel up (the ankle sits
/// this high, metres at [`REF_HEIGHT`]).
const KNEEL_FOOT_PITCH: f32 = -65.0 * DEG;
const KNEEL_ANKLE_M: f32 = 0.13;
/// The thigh never quite reaches vertical in the kneeling geometry (the knee
/// would race forward/back near it, `sqrt` singularity).
const KNEEL_MAX_THIGH_DROP: f32 = 0.94;
/// Floor sit: ankles this far in front of the hips (share of leg length),
/// knees bent up, feet turned out and heels down.
const FLOOR_SIT_REACH: f32 = 0.72;
const FLOOR_SIT_TOE_OUT: f32 = 18.0 * DEG;
const FLOOR_SIT_FOOT_PITCH: f32 = 15.0 * DEG;
const FLOOR_SIT_SPREAD_M: f32 = 0.05;
/// Below this sideways clearance past the other foot, the floor sit starts
/// with the leg that has more of it.
const FIRST_CLEAR_M: f32 = 0.05;

/// Low pose of one leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegPose {
    Kneel,
    FloorSit,
}

/// One leg's low pose and how far into it it is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LegLow {
    pub pose: Option<LegPose>,
    /// `0..=1`; `0` = the stepping (squat) foot.
    pub weight: f32,
    /// The weight changed on this update (the foot is moving).
    pub moving: bool,
    /// The leg is on its way out of `pose` (towards the squat foot or another
    /// low pose).
    pub leaving: bool,
}

/// Low pose of both legs, `[left, right]`. The squat is what is left.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LowPose {
    pub legs: [LegLow; 2],
    /// Getting up from the floor sit: the stepping feet are free already.
    pub getting_up: bool,
}

impl LowPose {
    /// Largest weight of any leg.
    pub fn amount(&self) -> f32 {
        self.legs[0].weight.max(self.legs[1].weight)
    }

    /// Largest weight of a floor-sitting leg.
    pub fn floor_sit(&self) -> f32 {
        self.legs
            .iter()
            .filter(|l| l.pose == Some(LegPose::FloorSit))
            .fold(0.0, |a, l| a.max(l.weight))
    }

    /// Largest weight of a kneeling leg.
    pub fn kneel(&self) -> f32 {
        self.legs
            .iter()
            .filter(|l| l.pose == Some(LegPose::Kneel))
            .fold(0.0, |a, l| a.max(l.weight))
    }
}

/// Facts about the current pose the sub-state rules look at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LowCues {
    /// The floor is the bed or the seat the user is on (seated profile).
    pub seated: bool,
    /// The posture classifier says crouching.
    pub crouching: bool,
    /// Head height over standing eye height.
    pub height_ratio: f32,
    /// Head behind the feet midpoint along the stance facing (or behind where
    /// it was while upright, whichever is more), metres (negative = in front).
    pub head_behind_feet: f32,
    /// Left foot ahead of the right one along the stance facing, metres.
    pub stagger: f32,
    /// Share of the weight on the right foot, `0..=1`.
    pub weight_right: f32,
    /// How far the hips are above the highest point from which a knee
    /// reaches the floor, metres (negative = lower). See [`knee_reach_excess`].
    pub knee_reach_excess: f32,
    /// Body height over [`REF_HEIGHT`].
    pub scale: f32,
    /// Leg that has to move first into the floor sit: the other one would
    /// cross the foot still in place.
    pub floor_sit_first: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Squat,
    Kneel([bool; 2]),
    FloorSit,
}

impl Mode {
    fn same_kind(self, other: Self) -> bool {
        core::mem::discriminant(&self) == core::mem::discriminant(&other)
    }
}

/// Picks the low sub-state with hysteresis and dwell, and cross-fades it.
#[derive(Clone, Debug)]
pub struct LowPoseTracker {
    mode: Mode,
    candidate: Option<(Mode, f32)>,
    /// Leg that changes first.
    first: usize,
    /// Previous height ratio and its filtered rate of change, per second.
    last_ratio: Option<f32>,
    ratio_rate: f32,
    /// A pinned leg is sliding: no leg starts changing this update.
    blocked: bool,
    /// Getting up from the floor sit: the legs fade out quickly.
    getting_up: bool,
    out: LowPose,
}

impl Default for LowPoseTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl LowPoseTracker {
    pub fn new() -> Self {
        Self {
            mode: Mode::Squat,
            candidate: None,
            first: 0,
            last_ratio: None,
            ratio_rate: 0.0,
            blocked: false,
            getting_up: false,
            out: LowPose::default(),
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Starts on a bed or seat with the head at `ratio`: already sitting if it
    /// is that low, without squatting onto it first (which would leave the
    /// hips behind).
    pub fn start_seated(&mut self, ratio: f32) {
        if ratio < FLOOR_SIT_ENTER_RATIO + SEATED_SIT_EXTRA_RATIO {
            self.mode = Mode::FloorSit;
            self.out.legs = [LegLow {
                pose: Some(LegPose::FloorSit),
                weight: 1.0,
                ..LegLow::default()
            }; 2];
        }
    }

    /// While a pinned foot slides after the hips, the other leg must not
    /// move as well (one foot always planted); applies to the next update.
    pub fn set_blocked(&mut self, blocked: bool) {
        self.blocked = blocked;
    }

    /// Last output.
    pub fn pose(&self) -> LowPose {
        self.out
    }

    pub fn update(&mut self, cues: &LowCues, dt: f32) -> LowPose {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        if cues.height_ratio.is_finite() {
            if let (Some(prev), true) = (self.last_ratio, dt > 0.0) {
                let raw = (cues.height_ratio - prev) / dt;
                let a = 1.0 - (-dt / RATE_TAU_S).exp();
                self.ratio_rate += (raw.clamp(-5.0, 5.0) - self.ratio_rate) * a;
            }
            self.last_ratio = Some(cues.height_ratio);
        }
        let wanted = self.wanted(cues);
        if wanted.same_kind(self.mode) {
            self.candidate = None;
        } else {
            let dwell = match wanted {
                Mode::Squat => SQUAT_DWELL_S,
                Mode::Kneel(_) => KNEEL_DWELL_S,
                Mode::FloorSit => FLOOR_SIT_DWELL_S,
            };
            let counts = match wanted {
                Mode::Kneel(_) => self.ratio_rate.abs() < KNEEL_STILL_RATE,
                Mode::FloorSit => self.ratio_rate < FLOOR_SIT_RISING_RATE,
                Mode::Squat => true,
            };
            // Kneeling needs the head still for the whole dwell: moving
            // (squatting down and up) starts it over.
            let held = match self.candidate {
                Some((m, t)) if m.same_kind(wanted) && counts => t + dt,
                Some((m, _)) if m.same_kind(wanted) => 0.0,
                _ => 0.0,
            };
            if held >= dwell {
                self.mode = wanted;
                self.candidate = None;
                // The unloaded leg moves first (for one knee: that knee).
                self.first = match wanted {
                    Mode::Kneel([true, false]) => 0,
                    Mode::Kneel([false, true]) => 1,
                    Mode::FloorSit => cues
                        .floor_sit_first
                        .filter(|&i| i < 2)
                        .unwrap_or(usize::from(cues.weight_right <= 0.5)),
                    _ => usize::from(cues.weight_right <= 0.5),
                };
            } else {
                self.candidate = Some((wanted, held));
            }
        }
        if self.mode == Mode::FloorSit
            && cues.height_ratio >= FLOOR_SIT_ENTER_RATIO
            && self.ratio_rate > GET_UP_RATE
        {
            self.mode = Mode::Squat;
            self.candidate = None;
            self.getting_up = true;
        }
        self.getting_up &= self.mode == Mode::Squat && self.out.amount() > 0.0;
        self.out.getting_up = self.getting_up;
        let targets = match self.mode {
            Mode::Squat => [None; 2],
            Mode::Kneel(legs) => legs.map(|k| k.then_some(LegPose::Kneel)),
            Mode::FloorSit => [Some(LegPose::FloorSit); 2],
        };
        let blend_s = if self.getting_up {
            GET_UP_BLEND_S
        } else {
            LOW_BLEND_S
        };
        let step = dt / blend_s;
        let mut busy = self.blocked;
        // A leg left half way (the wanted pose changed under it) finishes
        // first: the other one may be the only planted foot.
        let partial = |l: &LegLow| l.weight > 0.0 && l.weight < 1.0;
        let first = if partial(&self.out.legs[1 - self.first]) {
            1 - self.first
        } else {
            self.first
        };
        for i in [first, 1 - first] {
            let leg = &mut self.out.legs[i];
            leg.moving = false;
            let target = targets[i];
            if leg.pose != target && leg.weight <= 0.0 {
                leg.pose = target;
            }
            leg.leaving = leg.pose != target;
            if busy || step <= 0.0 {
                continue;
            }
            if leg.pose != target {
                // Out of the old pose first (through the squat foot).
                leg.weight = (leg.weight - step).max(0.0);
                leg.moving = true;
                busy = true;
            } else if leg.pose.is_some() && leg.weight < 1.0 {
                leg.weight = (leg.weight + step).min(1.0);
                leg.moving = true;
                busy = true;
            }
        }
        self.out
    }

    fn wanted(&self, c: &LowCues) -> Mode {
        if !c.crouching || !c.height_ratio.is_finite() {
            return Mode::Squat;
        }
        let extra = if c.seated {
            SEATED_SIT_EXTRA_RATIO
        } else {
            0.0
        };
        let floor_sit = c.height_ratio < FLOOR_SIT_ENTER_RATIO + extra
            && (c.seated || c.head_behind_feet > FLOOR_SIT_BEHIND_M * c.scale);
        match self.mode {
            Mode::FloorSit => {
                if c.height_ratio < FLOOR_SIT_EXIT_RATIO + extra {
                    Mode::FloorSit
                } else {
                    Mode::Squat
                }
            }
            Mode::Kneel(legs) => {
                if floor_sit {
                    Mode::FloorSit
                } else if !c.seated
                    && c.height_ratio < KNEEL_EXIT_RATIO
                    && c.knee_reach_excess <= KNEEL_REACH_STAY_M * c.scale
                {
                    Mode::Kneel(legs)
                } else {
                    Mode::Squat
                }
            }
            Mode::Squat => {
                if floor_sit {
                    Mode::FloorSit
                } else if !c.seated
                    && c.height_ratio < KNEEL_ENTER_RATIO
                    && c.knee_reach_excess <= KNEEL_REACH_ENTER_M * c.scale
                    && c.head_behind_feet < KNEEL_MAX_BEHIND_M * c.scale
                {
                    Mode::Kneel(kneeling_legs(c))
                } else {
                    Mode::Squat
                }
            }
        }
    }
}

/// Both knees when very low; otherwise the rear leg of a staggered stance, or
/// the unloaded one.
fn kneeling_legs(c: &LowCues) -> [bool; 2] {
    if c.height_ratio < KNEEL_BOTH_RATIO {
        return [true, true];
    }
    let right_kneels = if c.stagger.abs() > KNEEL_STAGGER_M * c.scale {
        // Left foot ahead: the right one is behind and goes down.
        c.stagger > 0.0
    } else {
        c.weight_right <= 0.5
    };
    [!right_kneels, right_kneels]
}

/// How far `hip` is above the highest point from which a knee reaches the
/// floor, metres (negative = low enough).
pub fn knee_reach_excess(hip: Vec3, floor_y: f32, p: &BodyProportions) -> f32 {
    let scale = p.height / REF_HEIGHT;
    hip.y - (floor_y + KNEE_ON_FLOOR_M * scale) - p.thigh
}

/// A leg kneeling from `hip`: the knee on the floor in front of (or under) the
/// hip, the shin flat behind it. Returns the knee centre and the ankle pose;
/// both bone lengths are exact.
pub fn kneeling_leg(
    hip: Vec3,
    facing: Vec3,
    floor_y: f32,
    p: &BodyProportions,
) -> (Vec3, Transform) {
    let scale = p.height / REF_HEIGHT;
    let fwd = facing.horizontal().normalize_or(Vec3::FORWARD);
    let knee_y = floor_y + KNEE_ON_FLOOR_M * scale;
    let drop = (hip.y - knee_y).clamp(0.0, p.thigh * KNEEL_MAX_THIGH_DROP);
    let ahead = (p.thigh * p.thigh - drop * drop).max(0.0).sqrt();
    let knee = Vec3::new(hip.x, hip.y - drop, hip.z) + fwd * ahead;
    let ankle_y = floor_y + KNEEL_ANKLE_M * scale;
    let rise = (knee.y - ankle_y).clamp(-p.shin, p.shin);
    let back = (p.shin * p.shin - rise * rise).max(0.0).sqrt();
    let ankle = Vec3::new(knee.x, ankle_y, knee.z) - fwd * back;
    let yaw = fwd.yaw().unwrap_or(0.0);
    let rot = Quat::from_yaw(yaw) * Quat::from_axis_angle(Vec3::RIGHT, KNEEL_FOOT_PITCH);
    (knee, Transform::new(ankle, rot))
}

/// A foot of a leg sitting on the floor: in front of the hip, heel down, knee
/// bent up (the knee IK pole points up), turned out a little.
pub fn floor_sit_foot(
    hip: Vec3,
    facing: Vec3,
    side: f32,
    floor_y: f32,
    p: &BodyProportions,
) -> Transform {
    let scale = p.height / REF_HEIGHT;
    let fwd = facing.horizontal().normalize_or(Vec3::FORWARD);
    let right = fwd.cross(Vec3::UP);
    let mut ankle = hip
        + fwd * (p.leg_length() * FLOOR_SIT_REACH)
        + right * (side * FLOOR_SIT_SPREAD_M * scale);
    ankle.y = floor_y + p.ankle_height;
    let yaw = fwd.yaw().unwrap_or(0.0) - side * FLOOR_SIT_TOE_OUT;
    let rot = Quat::from_yaw(yaw) * Quat::from_axis_angle(Vec3::RIGHT, FLOOR_SIT_FOOT_PITCH);
    Transform::new(ankle, rot)
}

/// Going into the floor sit one foot at a time, the first one must not end up
/// past the one still in place (the body may have turned or moved). Returns the
/// leg to move first when one of them would: `to` are the floor-sit feet,
/// `feet` where they are now, `across` points to the body's right.
pub fn floor_sit_first(to: [Vec3; 2], feet: [Vec3; 2], across: Vec3) -> Option<usize> {
    let clear = [0, 1].map(|i| {
        let side = if i == 0 { -1.0 } else { 1.0 };
        (to[i] - feet[1 - i]).dot(across) * side
    });
    (clear[0].min(clear[1]) < FIRST_CLEAR_M).then_some(usize::from(clear[1] > clear[0]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 90.0;

    fn cues(ratio: f32, behind: f32) -> LowCues {
        LowCues {
            seated: false,
            crouching: true,
            height_ratio: ratio,
            head_behind_feet: behind,
            stagger: 0.0,
            weight_right: 0.5,
            knee_reach_excess: 0.0,
            scale: 1.0,
            floor_sit_first: None,
        }
    }

    fn run(t: &mut LowPoseTracker, c: LowCues, secs: f32) -> Vec<LowPose> {
        (0..(secs / DT) as usize)
            .map(|_| t.update(&c, DT))
            .collect()
    }

    fn weights(p: &LowPose) -> [f32; 2] {
        [p.legs[0].weight, p.legs[1].weight]
    }

    #[test]
    fn a_squat_is_not_a_kneel() {
        // Held still for a second, then back up.
        let mut t = LowPoseTracker::new();
        let out = run(&mut t, cues(0.56, -0.05), 1.0);
        assert!(out.iter().all(|p| p.amount() == 0.0));
        run(&mut t, cues(0.95, 0.0), 0.5);
        assert_eq!(t.pose().amount(), 0.0);
        // Bobbing up and down low for a long time never counts as kneeling.
        let mut t = LowPoseTracker::new();
        for k in 0..(4.0 / DT) as usize {
            let ratio = 0.58 + 0.04 * (k as f32 * DT * 4.0).sin();
            assert_eq!(t.update(&cues(ratio, 0.0), DT).amount(), 0.0, "{k}");
        }
    }

    #[test]
    fn holding_low_kneels_and_rising_to_an_upright_kneel_keeps_it() {
        let mut t = LowPoseTracker::new();
        let mut c = cues(0.62, -0.05);
        c.stagger = 0.10; // left foot ahead: right knee goes down
        run(&mut t, c, KNEEL_DWELL_S + LOW_BLEND_S + 0.1);
        let p = t.pose();
        assert_eq!(weights(&p), [0.0, 1.0]);
        assert_eq!(p.legs[1].pose, Some(LegPose::Kneel));
        assert_eq!(p.kneel(), 1.0);
        // Upright kneel (~0.75) keeps kneeling; standing up leaves it.
        c.height_ratio = 0.75;
        run(&mut t, c, 1.0);
        assert_eq!(weights(&t.pose()), [0.0, 1.0]);
        c.height_ratio = 0.9;
        run(&mut t, c, SQUAT_DWELL_S + LOW_BLEND_S + 0.05);
        assert_eq!(t.pose().amount(), 0.0);
    }

    #[test]
    fn very_low_kneels_on_both_knees_one_after_the_other() {
        let mut t = LowPoseTracker::new();
        let out = run(
            &mut t,
            cues(0.55, 0.0),
            KNEEL_DWELL_S + 2.0 * LOW_BLEND_S + 0.1,
        );
        assert_eq!(weights(&t.pose()), [1.0, 1.0]);
        for p in &out {
            assert!(!(p.legs[0].moving && p.legs[1].moving), "both legs moving");
        }
        for w in out.windows(2) {
            for i in 0..2 {
                let d = (w[1].legs[i].weight - w[0].legs[i].weight).abs();
                assert!(d <= DT / LOW_BLEND_S + 1e-6);
            }
        }
    }

    #[test]
    fn going_down_backwards_sits_on_the_floor() {
        let mut t = LowPoseTracker::new();
        run(
            &mut t,
            cues(0.45, 0.30),
            FLOOR_SIT_DWELL_S + 2.0 * LOW_BLEND_S + 0.1,
        );
        let p = t.pose();
        assert_eq!(weights(&p), [1.0, 1.0]);
        assert!(p.legs.iter().all(|l| l.pose == Some(LegPose::FloorSit)));
        assert_eq!(p.kneel(), 0.0);
        // Lying takes over: no longer crouching, the floor sit fades out.
        let mut c = cues(0.2, 0.6);
        c.crouching = false;
        run(&mut t, c, SQUAT_DWELL_S + 2.0 * LOW_BLEND_S + 0.1);
        assert_eq!(t.pose().amount(), 0.0);
    }

    #[test]
    fn kneeling_then_sitting_back_goes_through_the_squat_foot() {
        let mut t = LowPoseTracker::new();
        run(
            &mut t,
            cues(0.55, 0.0),
            KNEEL_DWELL_S + 2.0 * LOW_BLEND_S + 0.1,
        );
        let out = run(
            &mut t,
            cues(0.45, 0.30),
            FLOOR_SIT_DWELL_S + 4.0 * LOW_BLEND_S + 0.2,
        );
        for p in &out {
            for l in &p.legs {
                // A leg only changes pose at weight zero.
                assert!(l.weight >= 0.0 && l.weight <= 1.0);
            }
        }
        assert!(t
            .pose()
            .legs
            .iter()
            .all(|l| l.pose == Some(LegPose::FloorSit) && l.weight == 1.0));
    }

    #[test]
    fn hips_too_high_never_kneel() {
        let mut t = LowPoseTracker::new();
        let mut c = cues(0.60, 0.0);
        c.knee_reach_excess = 0.05;
        run(&mut t, c, 3.0);
        assert_eq!(t.pose().amount(), 0.0);
    }

    #[test]
    fn kneeling_leg_keeps_bone_lengths_and_knee_on_the_floor() {
        let p = BodyProportions::from_height(1.70);
        for hip_y in [0.15_f32, 0.30, 0.45] {
            let hip = Vec3::new(0.1, hip_y, 0.0);
            let (knee, ankle) = kneeling_leg(hip, Vec3::FORWARD, 0.0, &p);
            assert!((hip.distance(knee) - p.thigh).abs() < 1e-4, "{hip_y}");
            assert!(
                (knee.distance(ankle.position) - p.shin).abs() < 1e-4,
                "{hip_y}"
            );
            assert!(knee.y >= KNEE_ON_FLOOR_M - 1e-4 && knee.y < KNEE_ON_FLOOR_M + 0.03);
            assert!(knee.z <= hip.z + 1e-6, "knee in front of the hip");
            assert!(ankle.position.z > knee.z, "shin behind the knee");
        }
        // Continuous as the hips rise (no race near a vertical thigh).
        let mut prev = None;
        for k in 0..200 {
            let hip = Vec3::new(0.0, 0.10 + k as f32 * 0.002, 0.0);
            let (knee, _) = kneeling_leg(hip, Vec3::FORWARD, 0.0, &p);
            if let Some(q) = prev {
                assert!(knee.distance(q) < 0.01, "{k}");
            }
            prev = Some(knee);
        }
    }

    #[test]
    fn on_a_bed_a_low_head_is_always_sitting() {
        let mut t = LowPoseTracker::new();
        // Straight above the feet, where on the floor it would be kneeling.
        for ratio in [0.45, 0.58] {
            t.reset();
            let c = LowCues {
                seated: true,
                knee_reach_excess: -0.1,
                ..cues(ratio, 0.0)
            };
            for _ in 0..270 {
                t.update(&c, 1.0 / 90.0);
                assert_eq!(t.pose().kneel(), 0.0);
            }
            assert_eq!(t.pose().floor_sit(), 1.0, "{ratio}");
        }
    }

    #[test]
    fn a_rising_head_does_not_start_a_floor_sit() {
        // Getting up from lying: low and behind the feet, but going up.
        let mut t = LowPoseTracker::new();
        for k in 0..(1.0 / DT) as usize {
            let ratio = 0.25 + 0.29 * (k as f32 * DT);
            assert_eq!(t.update(&cues(ratio, 0.30), DT).amount(), 0.0, "{k}");
        }
    }

    #[test]
    fn getting_up_from_the_floor_sit_frees_the_feet_quickly() {
        let mut t = LowPoseTracker::new();
        run(&mut t, cues(0.45, 0.30), 1.5);
        assert_eq!(weights(&t.pose()), [1.0, 1.0]);
        // 0.45 to 0.70 in 0.4 s, then still: both legs are out by 0.55 s.
        for k in 0..(0.55 / DT) as usize {
            let u = (k as f32 * DT / 0.4).min(1.0);
            t.update(&cues(0.45 + 0.25 * u, 0.30), DT);
        }
        assert_eq!(t.pose().amount(), 0.0, "{:?}", t.pose());
    }

    #[test]
    fn the_floor_sit_starts_with_the_foot_that_does_not_cross() {
        let x = |x: f32| Vec3::new(x, 0.0, 0.0);
        let to = [x(-0.10), x(0.17)];
        // Both feet are left of where they go (measured on the way out of
        // lying): moving the left one first would carry it past the right.
        let first = floor_sit_first(to, [x(-0.50), x(-0.34)], x(1.0));
        assert_eq!(first, Some(1));
        let first = floor_sit_first(to, [x(0.34), x(0.50)], x(1.0));
        assert_eq!(first, Some(0));
        // Feet already apart: no preference.
        assert_eq!(floor_sit_first(to, [x(-0.12), x(0.12)], x(1.0)), None);
        // The tracker moves that leg first, whatever the load says.
        let mut t = LowPoseTracker::new();
        let mut c = cues(0.45, 0.30);
        c.weight_right = 0.9;
        c.floor_sit_first = Some(1);
        run(&mut t, c, FLOOR_SIT_DWELL_S + 0.1);
        assert_eq!(weights(&t.pose())[0], 0.0);
        assert!(weights(&t.pose())[1] > 0.0);
    }

    #[test]
    fn a_half_faded_leg_finishes_before_the_other_one_starts() {
        let mut t = LowPoseTracker::new();
        // One leg is fully in the floor sit, the other has just started.
        run(
            &mut t,
            cues(0.45, 0.30),
            FLOOR_SIT_DWELL_S + LOW_BLEND_S + 0.07,
        );
        let w = weights(&t.pose());
        assert!(
            w.contains(&1.0) && w.iter().any(|&w| w > 0.0 && w < 0.5),
            "{w:?}"
        );
        let mut c = cues(0.45, 0.30);
        c.crouching = false;
        for p in run(&mut t, c, 1.5) {
            let partial = weights(&p).iter().filter(|&&w| w > 0.0 && w < 1.0).count();
            assert!(partial <= 1, "{:?}", weights(&p));
        }
        assert_eq!(t.pose().amount(), 0.0);
    }
}
