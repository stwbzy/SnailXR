//! Whole-body posture: standing, crouching, sitting or lying.
//!
//! Stability rules: every posture has separate enter/exit thresholds
//! (hysteresis), a candidate must be requested continuously for a dwell time
//! before it is accepted, and the result carries blend weights so later stages
//! cross-fade instead of jumping.
//!
//! Sitting versus crouching is told apart by where the head goes while it
//! drops: sitting on a chair moves the head backwards from where it was while
//! upright; a squat lowers it roughly in place.

use crate::calibration::Calibration;
use crate::config::SitMode;
use crate::math::{smoothstep, unlerp, Transform, Vec3};
use crate::seat::SeatCue;

/// Posture of the whole body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Posture {
    Standing,
    Crouching,
    Sitting,
    Lying,
}

impl Posture {
    pub const ALL: [Self; 4] = [Self::Standing, Self::Crouching, Self::Sitting, Self::Lying];

    const fn index(self) -> usize {
        self as usize
    }

    /// Stable wire id (`BodyStatus.posture`).
    pub const fn id(self) -> u8 {
        match self {
            Self::Standing => 1,
            Self::Crouching => 2,
            Self::Sitting => 3,
            Self::Lying => 4,
        }
    }
}

const DEG: f32 = core::f32::consts::PI / 180.0;
/// Eye height / standing eye height thresholds.
const STAND_ENTER: f32 = 0.90;
const STAND_EXIT: f32 = 0.85;
/// Above this the head counts as upright (reference for "moved backwards").
const UPRIGHT: f32 = 0.95;
/// Below this the head is too low for a chair: crouching (or floor).
const CHAIR_MIN: f32 = 0.55;
/// On a known seat, leaning over (tying the shoes) may go this low.
const SEAT_LEAN_MIN: f32 = 0.35;
/// A head rolled far over a shoulder is a side lean: it lowers the eyes
/// without any crouch, so standing allows this much more drop, phased in over
/// the roll range.
const SIDE_LEAN_ROLL: (f32, f32) = (30.0 * DEG, 60.0 * DEG);
const SIDE_LEAN_ALLOWANCE: f32 = 0.08;
/// Lying: head low and its up axis far from vertical. Once lying, staying very
/// low (head on pillow/floor) keeps Lying even if the user lifts their chin or
/// their head to look at a mirror (sitting up reaches higher than this).
const LIE_ENTER_RATIO: f32 = 0.45;
const LIE_EXIT_RATIO: f32 = 0.55;
const LIE_HOLD_LOW_RATIO: f32 = 0.42;
const LIE_ENTER_TILT_COS: f32 = 0.574; // up axis > 55° from vertical
/// Lower than this the head cannot be sitting up, even propped up with the
/// chin raised to look at the feet or a mirror: lying, unless the face is
/// down (all fours, curled up) where the tilt rule above decides.
const LIE_RECLINED_RATIO: f32 = 0.28;
const LIE_FACE_DOWN_Y: f32 = -0.35;
/// Leaning back from the floor with the face level or forward (watching a
/// mirror): hips on the floor and the head well behind them is lying although
/// the head is neither tilted nor very low. A deep squat has the head in front
/// of the hips; an upright floor sit has it above them.
const LIE_BACK_RATIO: f32 = 0.35;
const LIE_BACK_BEHIND_M: f32 = 0.40;
const LIE_BACK_HIPS_M: f32 = 0.30;
/// On a bed or seat a head held upright this high is sitting up, also slumped
/// against the headboard: first ratio to lie down, second one to sit up,
/// third one to sit up from face down (propped on the elbows is lower).
const BED_SIT_RATIO: (f32, f32, f32) = (0.26, 0.285, 0.34);
const BED_SIT_TILT_COS: f32 = 0.87; // up axis < 30° from vertical
const LIE_EXIT_TILT_COS: f32 = 0.766; // up axis < 40° from vertical
/// Backwards head travel since upright that means sitting, metres. Leaving a
/// squat for a chair needs more, so a squatting user does not drift into it.
const SIT_BACK_M: f32 = 0.10;
const CROUCH_TO_SIT_BACK_M: f32 = 0.15;
const CROUCH_TO_SIT_MAX_RATIO: f32 = 0.82;
/// Leaving a squat for a chair needs at least this height ratio (a deep
/// squat that rises a little with the head back is not a seat).
const CROUCH_TO_SIT_MIN_RATIO: f32 = 0.62;
/// A head held still at chair height (vertical speed under
/// [`SIT_STEADY_MPS`] for [`SIT_STEADY_S`]) is sitting even without going
/// back: people often drop first and then shift onto the seat sideways.
const SIT_STEADY_MPS: f32 = 0.08;
const SIT_STEADY_S: f32 = 0.6;
const VERTICAL_TAU_S: f32 = 0.10;
/// Dwell before a new posture is accepted, seconds.
const DWELL_S: f32 = 0.25;
const DWELL_LYING_S: f32 = 0.5;
/// Cross-fade duration, seconds.
pub const BLEND_S: f32 = 0.36;

/// Posture output with the cross-fade state.
///
/// Every posture has a weight; the weights always sum to one and only move by
/// `dt / BLEND_S` per update, so a switch (even in the middle of another
/// cross-fade) never makes anything downstream jump.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PostureState {
    pub current: Posture,
    /// Indexed in [`Posture::ALL`] order.
    weights: [f32; 4],
    /// Head height over standing eye height.
    pub height_ratio: f32,
    /// How far the head went backwards since it was last upright, metres.
    pub back_travel: f32,
}

impl PostureState {
    /// Fully settled in `posture`.
    pub fn settled(posture: Posture) -> Self {
        let mut weights = [0.0; 4];
        weights[posture.index()] = 1.0;
        Self {
            current: posture,
            weights,
            height_ratio: 1.0,
            back_travel: 0.0,
        }
    }

    /// Blend weight of `posture`, `0..=1`.
    pub fn weight(&self, posture: Posture) -> f32 {
        self.weights[posture.index()]
    }

    /// Whether the cross-fade into `current` has finished.
    pub fn is_settled(&self) -> bool {
        self.weight(self.current) >= 1.0
    }

    /// Weighted blend of one value per posture.
    pub fn mix<T>(&self, f: impl Fn(Posture) -> T) -> T
    where
        T: core::ops::Mul<f32, Output = T> + core::ops::Add<Output = T>,
    {
        let mut acc = f(self.current) * self.weight(self.current);
        for p in Posture::ALL {
            let w = self.weight(p);
            if p != self.current && w > 0.0 {
                acc = acc + f(p) * w;
            }
        }
        acc
    }

    /// Moves the weights towards `current` by `step`, keeping their sum at one.
    fn advance(&mut self, step: f32) {
        let i = self.current.index();
        let old = self.weights[i];
        if old >= 1.0 {
            return;
        }
        let new = (old + step).min(1.0);
        let rest_old = 1.0 - old;
        let scale = if rest_old > 0.0 {
            (1.0 - new) / rest_old
        } else {
            0.0
        };
        for (j, w) in self.weights.iter_mut().enumerate() {
            *w = if j == i { new } else { *w * scale };
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Upright {
    position: Vec3,
    forward: Vec3,
}

/// Classifies posture from the head pose.
#[derive(Clone, Debug)]
pub struct PostureTracker {
    state: PostureState,
    candidate: Option<(Posture, f32)>,
    upright: Option<Upright>,
    /// Filtered vertical head speed, m/s.
    vertical: f32,
    last_y: Option<f32>,
    /// How long the head has been vertically still, seconds.
    steady_for: f32,
    /// Hips position and body facing, when known.
    hips: Option<(Vec3, Vec3)>,
    /// On a bed or seat (seated profile), and whether face down on it.
    bed: Option<bool>,
    seat: SeatCue,
}

impl PostureTracker {
    pub fn new() -> Self {
        Self {
            state: PostureState::settled(Posture::Standing),
            candidate: None,
            upright: None,
            vertical: 0.0,
            last_y: None,
            steady_for: 0.0,
            hips: None,
            bed: None,
            seat: SeatCue::default(),
        }
    }

    /// The floor is a bed or seat, and whether the user lies face down on it,
    /// for the next update.
    pub fn set_bed(&mut self, bed: Option<bool>) {
        self.bed = bed;
    }

    /// Whether something holds the hips up, for the next update.
    pub(crate) fn set_seat(&mut self, seat: SeatCue) {
        self.seat = seat;
    }

    /// Where the hips are and which way the body faces, for the next update.
    pub fn set_hips(&mut self, hips: Option<(Vec3, Vec3)>) {
        self.hips = hips;
    }

    pub fn state(&self) -> PostureState {
        self.state
    }

    /// Forgets history and jumps to `posture` (calibration, long tracking loss).
    pub fn reset(&mut self, posture: Posture) {
        *self = Self::new();
        self.state = PostureState::settled(posture);
    }

    pub fn update(
        &mut self,
        head: &Transform,
        calibration: &Calibration,
        sit_mode: SitMode,
        dt: f32,
    ) -> PostureState {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        let eye = calibration.eye_height().max(0.5);
        let ratio = (head.position.y - calibration.floor_y) / eye;
        self.state.height_ratio = ratio;
        self.track_vertical(head.position.y, dt);

        let refresh_upright = ratio >= UPRIGHT
            || (self.state.current == Posture::Standing
                && ratio >= STAND_EXIT
                && self
                    .upright
                    .is_none_or(|u| (head.position - u.position).horizontal().length() > 0.45));
        if refresh_upright {
            self.upright = Some(Upright {
                position: head.position,
                forward: Vec3::from_yaw(head.rotation.robust_yaw()),
            });
        }

        self.state.back_travel = self.backwards_travel(head);
        let wanted = self.classify(head, ratio, calibration, sit_mode);
        if wanted == self.state.current {
            self.candidate = None;
        } else {
            let dwell = if wanted == Posture::Lying {
                DWELL_LYING_S
            } else {
                DWELL_S
            };
            let held = match self.candidate {
                Some((p, t)) if p == wanted => t + dt,
                _ => 0.0,
            };
            if held >= dwell {
                self.state.current = wanted;
                self.candidate = None;
            } else {
                self.candidate = Some((wanted, held));
            }
        }
        self.state.advance(dt / BLEND_S);
        self.state
    }

    fn track_vertical(&mut self, y: f32, dt: f32) {
        if let (Some(prev), true) = (self.last_y, dt > 0.0) {
            let raw = (y - prev) / dt;
            if raw.is_finite() {
                let a = 1.0 - (-dt / VERTICAL_TAU_S).exp();
                self.vertical += (raw.clamp(-5.0, 5.0) - self.vertical) * a;
            }
        }
        self.last_y = Some(y);
        if self.vertical.abs() < SIT_STEADY_MPS {
            self.steady_for += dt;
        } else {
            self.steady_for = 0.0;
        }
    }

    fn backwards_travel(&self, head: &Transform) -> f32 {
        match self.upright {
            Some(u) => -(head.position - u.position).horizontal().dot(u.forward),
            None => 0.0,
        }
    }

    /// Hips on the floor with the head well behind them.
    fn leaning_back(&self, head: &Transform, calibration: &Calibration) -> bool {
        let scale = calibration.proportions.height / 1.70;
        self.hips.is_some_and(|(hips, facing)| {
            hips.y - calibration.floor_y < LIE_BACK_HIPS_M * scale
                && -(head.position - hips).horizontal().dot(facing) > LIE_BACK_BEHIND_M * scale
        })
    }

    fn classify(
        &self,
        head: &Transform,
        ratio: f32,
        calibration: &Calibration,
        sit_mode: SitMode,
    ) -> Posture {
        let current = self.state.current;
        let up_y = head.rotation.up().y;

        let sitting_up = self.bed.is_some_and(|face_down| {
            let from = match (current, face_down) {
                (Posture::Lying, true) => BED_SIT_RATIO.2,
                (Posture::Lying, false) => BED_SIT_RATIO.1,
                _ => BED_SIT_RATIO.0,
            };
            ratio > from && up_y > BED_SIT_TILT_COS
        });
        let lying = if sitting_up {
            false
        } else if current == Posture::Lying {
            ratio < LIE_HOLD_LOW_RATIO || (ratio < LIE_EXIT_RATIO && up_y < LIE_EXIT_TILT_COS)
        } else {
            (ratio < LIE_ENTER_RATIO && up_y < LIE_ENTER_TILT_COS)
                || (head.rotation.forward().y > LIE_FACE_DOWN_Y
                    && (ratio < LIE_RECLINED_RATIO
                        || (ratio < LIE_BACK_RATIO && self.leaning_back(head, calibration))))
        };
        if lying {
            return Posture::Lying;
        }
        if sit_mode == SitMode::ForceSitting {
            return Posture::Sitting;
        }
        let standing = if current == Posture::Standing {
            let roll = head.rotation.right().y.abs().min(1.0).asin();
            let lean = smoothstep(unlerp(SIDE_LEAN_ROLL.0, SIDE_LEAN_ROLL.1, roll));
            ratio + lean * SIDE_LEAN_ALLOWANCE >= STAND_EXIT
        } else {
            ratio >= STAND_ENTER
        };
        if standing {
            return Posture::Standing;
        }
        if sit_mode == SitMode::ForceStanding {
            return Posture::Crouching;
        }
        // The hips are held up by something at chair height.
        let low = if self.seat.seated {
            SEAT_LEAN_MIN
        } else {
            CHAIR_MIN
        };
        if ratio >= low && (self.seat.seated || self.seat.supported >= 1.0) {
            return Posture::Sitting;
        }
        let back = self.backwards_travel(head);
        // Normalise the travel thresholds to body size (tuned for 1.70 m).
        let scale = calibration.proportions.height / 1.70;
        match current {
            Posture::Sitting => {
                if ratio < CHAIR_MIN {
                    Posture::Crouching
                } else {
                    Posture::Sitting
                }
            }
            Posture::Crouching => {
                let chair = (CROUCH_TO_SIT_MIN_RATIO..=CROUCH_TO_SIT_MAX_RATIO).contains(&ratio);
                let settled = self.steady_for >= SIT_STEADY_S;
                if chair && (back >= CROUCH_TO_SIT_BACK_M * scale || settled) {
                    Posture::Sitting
                } else {
                    Posture::Crouching
                }
            }
            Posture::Standing | Posture::Lying => {
                if back >= SIT_BACK_M * scale && ratio >= CHAIR_MIN {
                    Posture::Sitting
                } else {
                    Posture::Crouching
                }
            }
        }
    }
}

impl Default for PostureTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Fraction of the way from standing to fully lowered, from the height ratio
/// (`0` upright, `1` at half eye height). Used to scale lean and knee bend.
pub fn lowering(ratio: f32) -> f32 {
    unlerp(1.0, 0.5, ratio)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Quat;

    const DT: f32 = 1.0 / 90.0;

    fn cal() -> Calibration {
        Calibration::assumed(1.70, 0.0, 0.0)
    }

    /// Feeds `secs` of a head path `f(t in 0..1)`, returns every state.
    fn drive(
        tracker: &mut PostureTracker,
        secs: f32,
        mode: SitMode,
        f: impl Fn(f32) -> Transform,
    ) -> Vec<PostureState> {
        let steps = (secs / DT) as usize;
        (0..=steps)
            .map(|i| tracker.update(&f(i as f32 / steps as f32), &cal(), mode, DT))
            .collect()
    }

    fn eye() -> f32 {
        cal().eye_height()
    }

    fn at(x: f32, ratio: f32, z: f32, rot: Quat) -> Transform {
        Transform::new(Vec3::new(x, ratio * eye(), z), rot)
    }

    fn switches(states: &[PostureState]) -> usize {
        states
            .windows(2)
            .filter(|w| w[0].current != w[1].current)
            .count()
    }

    #[test]
    fn standing_with_noise_never_switches() {
        let mut t = PostureTracker::new();
        let s = drive(&mut t, 10.0, SitMode::Auto, |u| {
            let n = (u * 900.0).sin() * 0.01;
            at(n, 1.0 + n, 0.0, Quat::IDENTITY)
        });
        assert_eq!(switches(&s), 0);
        assert_eq!(s.last().unwrap().current, Posture::Standing);
    }

    #[test]
    fn hovering_between_thresholds_does_not_flicker() {
        let mut t = PostureTracker::new();
        // Oscillates 0.86..0.89, inside the hysteresis band.
        let s = drive(&mut t, 10.0, SitMode::Auto, |u| {
            at(0.0, 0.875 + 0.015 * (u * 120.0).sin(), 0.0, Quat::IDENTITY)
        });
        assert_eq!(switches(&s), 0);
    }

    #[test]
    fn squat_straight_down_is_crouching() {
        let mut t = PostureTracker::new();
        drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        let s = drive(&mut t, 1.0, SitMode::Auto, |u| {
            at(0.0, 1.0 - 0.4 * u, -0.03 * u, Quat::IDENTITY)
        });
        let s2 = drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 0.6, -0.03, Quat::IDENTITY)
        });
        assert_eq!(s2.last().unwrap().current, Posture::Crouching);
        assert_eq!(switches(&s) + switches(&s2), 1);
        assert!(s2.last().unwrap().is_settled());
    }

    #[test]
    fn sitting_down_backwards_is_sitting_and_standing_up_returns() {
        let mut t = PostureTracker::new();
        drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        // Facing -Z: backwards is +Z. Head goes 25 cm back and down to 0.72.
        drive(&mut t, 1.2, SitMode::Auto, |u| {
            at(0.0, 1.0 - 0.28 * u, 0.25 * u, Quat::IDENTITY)
        });
        let s = drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 0.72, 0.25, Quat::IDENTITY)
        });
        assert_eq!(s.last().unwrap().current, Posture::Sitting);
        // Leaning forward on the chair stays seated.
        let s = drive(&mut t, 1.0, SitMode::Auto, |u| {
            at(0.0, 0.72 - 0.1 * u, 0.25 - 0.3 * u, Quat::IDENTITY)
        });
        assert_eq!(s.last().unwrap().current, Posture::Sitting);
        let s = drive(&mut t, 1.5, SitMode::Auto, |u| {
            at(0.0, 0.62 + 0.38 * u, -0.05, Quat::IDENTITY)
        });
        let s2 = drive(&mut t, 0.5, SitMode::Auto, |_| {
            at(0.0, 1.0, -0.05, Quat::IDENTITY)
        });
        assert_eq!(s2.last().unwrap().current, Posture::Standing);
        assert_eq!(switches(&s) + switches(&s2), 1);
    }

    #[test]
    fn dropping_onto_a_seat_and_holding_still_is_sitting_without_going_back() {
        let mut t = PostureTracker::new();
        drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        // Straight down to chair height, then shifts sideways onto the seat.
        drive(&mut t, 0.8, SitMode::Auto, |u| {
            at(0.0, 1.0 - 0.28 * u, 0.0, Quat::IDENTITY)
        });
        let s = drive(&mut t, 0.4, SitMode::Auto, |u| {
            at(0.3 * u, 0.72, 0.0, Quat::IDENTITY)
        });
        assert_eq!(s.last().unwrap().current, Posture::Crouching);
        let s = drive(&mut t, 1.2, SitMode::Auto, |_| {
            at(0.3, 0.72, 0.0, Quat::IDENTITY)
        });
        let at_s = s.iter().position(|st| st.current == Posture::Sitting);
        let at_s = at_s.expect("held still at chair height is sitting") as f32 * DT;
        assert!(at_s > 0.6 && at_s < 1.0, "sat after {at_s} s");
        // A deep squat held as long stays a squat.
        let mut t = PostureTracker::new();
        drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        drive(&mut t, 0.8, SitMode::Auto, |u| {
            at(0.0, 1.0 - 0.42 * u, -0.03 * u, Quat::IDENTITY)
        });
        let s = drive(&mut t, 2.0, SitMode::Auto, |_| {
            at(0.0, 0.58, -0.03, Quat::IDENTITY)
        });
        assert!(s.iter().all(|st| st.current == Posture::Crouching));
    }

    #[test]
    fn lying_needs_low_head_and_tilt() {
        let mut t = PostureTracker::new();
        let on_back = Quat::from_axis_angle(Vec3::RIGHT, core::f32::consts::FRAC_PI_2);
        // Low but level head (floor sitting / deep squat): not lying.
        let s = drive(&mut t, 2.0, SitMode::Auto, |_| {
            at(0.0, 0.3, 0.0, Quat::IDENTITY)
        });
        assert_ne!(s.last().unwrap().current, Posture::Lying);
        let s = drive(&mut t, 2.0, SitMode::Auto, |_| at(0.0, 0.15, 0.0, on_back));
        assert_eq!(s.last().unwrap().current, Posture::Lying);
        // Lifting the head a little while lying stays lying.
        let s = drive(&mut t, 2.0, SitMode::Auto, |_| {
            at(0.0, 0.5, 0.0, Quat::from_axis_angle(Vec3::RIGHT, 1.0))
        });
        assert_eq!(s.last().unwrap().current, Posture::Lying);
    }

    #[test]
    fn propped_up_low_is_lying_unless_the_face_is_down() {
        let level = Quat::IDENTITY;
        let chin_up = Quat::from_axis_angle(Vec3::RIGHT, 0.6);
        let face_down = Quat::from_axis_angle(Vec3::RIGHT, -0.45);
        // (ratio, head, lying?)
        for (ratio, rot, want) in [
            (0.24, chin_up, true),
            (0.26, level, true),
            (0.30, level, false),
            (0.26, face_down, false),
        ] {
            let mut t = PostureTracker::new();
            drive(&mut t, 0.5, SitMode::Auto, |_| at(0.0, 1.0, 0.0, level));
            drive(&mut t, 1.5, SitMode::Auto, |u| {
                at(0.0, 1.0 - (1.0 - ratio) * u, 0.3 * u, level.slerp(rot, u))
            });
            let s = drive(&mut t, 1.5, SitMode::Auto, |_| at(0.0, ratio, 0.3, rot));
            let lying = s.last().unwrap().current == Posture::Lying;
            assert_eq!(lying, want, "ratio {ratio}, head {rot:?}");
        }
    }

    #[test]
    fn peeking_from_lying_stays_lying_and_sitting_up_leaves() {
        let mut t = PostureTracker::new();
        let on_back = Quat::from_axis_angle(Vec3::RIGHT, core::f32::consts::FRAC_PI_2);
        drive(&mut t, 2.0, SitMode::Auto, |_| at(0.0, 0.2, 0.0, on_back));
        // Head lifted to look at a mirror, held level.
        let s = drive(&mut t, 2.0, SitMode::Auto, |_| {
            at(0.0, 0.39, 0.0, Quat::IDENTITY)
        });
        assert!(s.iter().all(|st| st.current == Posture::Lying));
        let s = drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 0.46, 0.0, Quat::IDENTITY)
        });
        assert_ne!(s.last().unwrap().current, Posture::Lying);
    }

    #[test]
    fn a_side_lean_with_the_head_rolled_over_stays_standing() {
        // (ratio, roll degrees, still standing?)
        for (ratio, roll, want) in [
            (0.81_f32, 70.0_f32, true),
            (0.81, -70.0, true),
            (0.81, 10.0, false),
            (0.65, 70.0, false),
        ] {
            let mut t = PostureTracker::new();
            drive(&mut t, 0.5, SitMode::Auto, |_| {
                at(0.0, 1.0, 0.0, Quat::IDENTITY)
            });
            let rolled = |u: f32| Quat::from_axis_angle(Vec3::BACK, roll.to_radians() * u);
            drive(&mut t, 1.0, SitMode::Auto, |u| {
                at(0.25 * u, 1.0 - (1.0 - ratio) * u, 0.0, rolled(u))
            });
            let s = drive(&mut t, 1.0, SitMode::Auto, |_| {
                at(0.25, ratio, 0.0, rolled(1.0))
            });
            let standing = s.last().unwrap().current == Posture::Standing;
            assert_eq!(standing, want, "ratio {ratio}, roll {roll}");
        }
    }

    #[test]
    fn short_dips_are_ignored() {
        let mut t = PostureTracker::new();
        drive(&mut t, 0.5, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        // 0.15 s dip, shorter than the dwell.
        let s = drive(&mut t, 0.15, SitMode::Auto, |_| {
            at(0.0, 0.7, 0.0, Quat::IDENTITY)
        });
        let s2 = drive(&mut t, 0.5, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        assert_eq!(switches(&s) + switches(&s2), 0);
    }

    #[test]
    fn forced_modes() {
        let mut t = PostureTracker::new();
        let s = drive(&mut t, 1.0, SitMode::ForceSitting, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        assert_eq!(s.last().unwrap().current, Posture::Sitting);
        let mut t = PostureTracker::new();
        drive(&mut t, 0.5, SitMode::ForceStanding, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        let s = drive(&mut t, 1.0, SitMode::ForceStanding, |_| {
            at(0.0, 0.7, 0.3, Quat::IDENTITY)
        });
        assert_eq!(s.last().unwrap().current, Posture::Crouching);
    }

    #[test]
    fn switching_mid_blend_keeps_weights_continuous() {
        let mut st = PostureState::settled(Posture::Standing);
        st.current = Posture::Crouching;
        st.advance(0.4);
        let before = st;
        st.current = Posture::Sitting;
        st.advance(0.05);
        for p in Posture::ALL {
            assert!((st.weight(p) - before.weight(p)).abs() <= 0.05 + 1e-6);
        }
        let sum: f32 = Posture::ALL.iter().map(|p| st.weight(*p)).sum();
        assert!((sum - 1.0).abs() < 1e-6);
        for _ in 0..30 {
            st.advance(0.05);
        }
        assert!(st.is_settled());
        assert_eq!(st.weight(Posture::Crouching), 0.0);
    }

    #[test]
    fn blend_weights_sum_to_one_and_rise_monotonically() {
        let mut t = PostureTracker::new();
        drive(&mut t, 0.5, SitMode::Auto, |_| {
            at(0.0, 1.0, 0.0, Quat::IDENTITY)
        });
        let s = drive(&mut t, 1.0, SitMode::Auto, |_| {
            at(0.0, 0.6, 0.0, Quat::IDENTITY)
        });
        let mut prev = 0.0;
        for st in s.iter().filter(|st| st.current == Posture::Crouching) {
            let sum: f32 = Posture::ALL.iter().map(|p| st.weight(*p)).sum();
            assert!((sum - 1.0).abs() < 1e-6);
            let w = st.weight(Posture::Crouching);
            assert!(w >= prev);
            prev = w;
        }
        assert_eq!(prev, 1.0);
    }

    #[test]
    fn leaning_far_back_over_hips_on_the_floor_is_lying() {
        // (ratio, head behind the hips m, hips height m, lying?)
        for (ratio, behind, hips_y, want) in [
            (0.32_f32, 0.55_f32, 0.12_f32, true),
            // Upright floor sit: the head is above the hips.
            (0.32, 0.15, 0.12, false),
            // Deep squat leaning forward: the head is ahead of the hips.
            (0.32, -0.30, 0.20, false),
            // Hips off the floor, or the head still high.
            (0.32, 0.55, 0.45, false),
            (0.38, 0.55, 0.12, false),
        ] {
            let mut t = PostureTracker::new();
            drive(&mut t, 0.5, SitMode::Auto, |_| {
                at(0.0, 1.0, 0.0, Quat::IDENTITY)
            });
            // Facing -Z: behind is +Z.
            t.set_hips(Some((
                Vec3::new(0.0, hips_y, 0.0),
                Vec3::new(0.0, 0.0, -1.0),
            )));
            drive(&mut t, 1.0, SitMode::Auto, |u| {
                at(0.0, 1.0 - (1.0 - ratio) * u, behind * u, Quat::IDENTITY)
            });
            let s = drive(&mut t, 1.5, SitMode::Auto, |_| {
                at(0.0, ratio, behind, Quat::IDENTITY)
            });
            let lying = s.last().unwrap().current == Posture::Lying;
            assert_eq!(lying, want, "{ratio} {behind} {hips_y}");
        }
    }
}
