//! Torso: neck, spine, pelvis (waist tracker) and chest from the head and hands.
//!
//! The chain hangs from the upper neck pivot (C1), which sits behind and below
//! the eyes: looking around rotates the head about it, so the torso barely
//! moves when only the head turns.
//!
//! Torso yaw ([`TorsoYaw`]): glancing around only turns the torso enough to keep
//! the head-torso twist under [`SOFT_TWIST`]; the torso aligns fully with the
//! head only once the head has settled in a new direction, or while walking.
//! It is never more than [`MAX_TWIST`] away from the head.
//!
//! Hip hinge ([`HipHinge`]): bending forward to reach something moves the
//! head forward and down while the hips stay over the feet. The pelvis then
//! stays where it was and the spine leans, and the support point the feet
//! step under ([`Torso::support`]) does not move. Leaning back or sideways
//! works the same way: the neck pivot travels on an arc about the hips
//! (down as it goes out, unlike a step) and the head tips with the trunk.

use core::f32::consts::PI;
use std::collections::VecDeque;

use crate::calibration::Calibration;
use crate::config::BodyConfig;
use crate::estimator::GRIP_TO_WRIST;
use crate::filter::{OneEuroParams, OneEuroQuat, OneEuroVec3};
use crate::lying::{breath, sideness, Arms, HandsAside, LyingRoll, Rolls, BREATH_S};
use crate::math::{angle_diff, smoothstep, unlerp, wrap_angle, Quat, Transform, Vec3};
use crate::posture::{Posture, PostureState};
use crate::seat::{Seat, SeatCue, SeatInput};

const DEG: f32 = PI / 180.0;
/// Largest head-to-torso yaw twist, radians.
pub const MAX_TWIST: f32 = 70.0 * DEG;
/// Twist the torso tolerates without full alignment, radians.
pub const SOFT_TWIST: f32 = 50.0 * DEG;
/// Beyond this head-to-stance angle the user is turning, not glancing.
const TURN_TWIST: f32 = 85.0 * DEG;
/// Largest torso-to-stance twist.
const MAX_STANCE_TWIST: f32 = 40.0 * DEG;
/// Hips turn this share of the torso glance twist.
const PELVIS_TWIST_SHARE: f32 = 0.5;
/// Full alignment starts beyond this twist and stops within the release.
const ALIGN_DEADBAND: f32 = 20.0 * DEG;
const ALIGN_RELEASE: f32 = 4.0 * DEG;
/// The head counts as settled after staying within this window this long.
const SETTLE_WINDOW: f32 = 10.0 * DEG;
const SETTLE_S: f32 = 1.5;
/// Shorter settle time when both hands agree with the head direction (body turn,
/// not a head-only glance).
const BODY_TURN_SETTLE_S: f32 = 0.35;
/// Neck pivot speed above which the user is walking (torso faces the head).
const WALKING_SPEED: f32 = 0.18;
const WALK_SPEED_TAU_S: f32 = 0.16;
/// Chase rates: proportional gain 1/s and minimum speed rad/s.
const SOFT_GAIN: f32 = 8.0;
const SOFT_MIN_SPEED: f32 = 1.0;
const ALIGN_GAIN: f32 = 5.0;
const ALIGN_MIN_SPEED: f32 = 1.2;
/// How much the hands may pull the torso yaw away from the head.
const HAND_YAW_SHARE: f32 = 0.6;
const HAND_YAW_LIMIT: f32 = 60.0 * DEG;
/// Hands within this angle of the head confirm a whole-body turn.
const HAND_BODY_TURN_AGREE: f32 = 22.0 * DEG;
/// Hands closer than this (horizontal) say nothing about the torso; full
/// weight from the second value.
const HAND_SPREAD_MIN_M: f32 = 0.20;
const HAND_SPREAD_FULL_M: f32 = 0.45;
/// Chest yaw follows this share of the head-torso twist.
const CHEST_TWIST_SHARE: f32 = 0.35;
/// Pelvis stays at or slightly below standing hip height so VRChat IK never
/// hyper-extends legs into tiptoes.
const HIP_HEADROOM_M: f32 = 0.0;
/// Lowest pelvis height above the floor (at 1.70 m reference height): keeps
/// hip bone above the floor plane while sitting/kneeling (`0.16 m`) or lying
/// (`0.12 m`).
const PELVIS_MIN_UPRIGHT_Y_M: f32 = 0.16;
const PELVIS_MIN_LYING_Y_M: f32 = 0.12;
const REF_HEIGHT: f32 = 1.70;
/// Time constant for rotating the horizontal lying spine axis, seconds.
/// Lying, the body axis ignores head roll and turns within this angle of
/// it (looking around, tilting the head), and follows the rest with
/// [`LYING_AXIS_TAU_S`].
const LYING_AXIS_DEADBAND: f32 = 35.0 * DEG;
const LYING_AXIS_TAU_S: f32 = 0.6;
/// Resting on a side the hips are this much higher than on the back (at
/// 1.70 m reference height).
const LYING_SIDE_RISE_M: f32 = 0.045;
/// Rolling over, the hips settle back in line with the neck: this much per
/// radian rolled, at most this fast (1/s).
const ROLL_RESEAT: f32 = 0.9;
const ROLL_RESEAT_MAX: f32 = 2.0;
/// Lying, a neck bent further than this (cosine) does not tell which way the
/// body faces.
const NECK_FOLDED_COS: f32 = -0.80;
/// Lying down, the body lies between the feet and the head when they are at
/// least this far apart (horizontal), metres.
const LYING_FEET_MIN_M: f32 = 0.25;
/// Maximum pelvis translation speed (m/s) and rotation speed (rad/s); keeps
/// floor-clamp and posture transitions silky smooth without 1-frame snaps.
const MAX_PELVIS_SPEED_MPS: f32 = 3.2;
const MAX_TORSO_TURN_RAD_S: f32 = 10.0;
/// Smoothing `beta` for positions (Hz per m/s) and rotations (Hz per rad/s).
const POSITION_BETA: f32 = 1.0;
const ROTATION_BETA: f32 = 0.6;
/// The neck pivot counts as upright (the hinge reference follows it) while
/// it is no more than this below its upright height, metres.
const HINGE_UPRIGHT_DROP_M: f32 = 0.008;
const HINGE_DROP_M: (f32, f32) = (0.006, 0.020);
const HINGE_REACH_M: (f32, f32) = (0.02, 0.06);
const HINGE_PITCH: (f32, f32) = (5.0 * DEG, 15.0 * DEG);
/// Forward travel beyond these fractions of the pelvis-to-C1 length cannot be
/// a hinge: the hinge fades out and the feet step again.
const HINGE_MAX_REACH: (f32, f32) = (0.85, 0.70);
/// Extra downward head pitch since upright, radians.
const HINGE_TIP: (f32, f32) = (3.0 * DEG, 10.0 * DEG);
/// Neck pivot farther than the pelvis-to-C1 length from hips right under
/// the upright reference:
/// ramps the hinge out between these, metres.
const HINGE_BEYOND_M: (f32, f32) = (0.02, 0.0);
/// Sideways travel ramps the hinge out between these, metres.
const HINGE_SIDEWAYS_M: (f32, f32) = (0.15, 0.08);
/// Without a hinge, the upright reference height and pitch settle with this
/// time constant, seconds.
const HINGE_SETTLE_TAU_S: f32 = 2.0;
/// The hinge reference is the upright neck pivot this long ago, seconds.
const HINGE_LOOKBACK_S: f32 = 0.25;
/// Fastest release and engagement of the hinge amount, per second.
const HINGE_RELEASE_PER_S: f32 = 2.5;
const HINGE_ENGAGE_PER_S: f32 = 5.0;
/// The neck pivot this far outside its reach from the reference hips moved
/// level (walking): the reference starts over, metres.
const HINGE_WALKED_M: f32 = 0.02;
/// Fastest the support point moves to a new hinge reference, m/s.
const HINGE_ANCHOR_MPS: f32 = 2.5;
/// While upright, the reference pitch lags the head pitch by this time
/// constant, seconds.
const HINGE_PITCH_TAU_S: f32 = 0.3;
/// The hips go back this share of the forward head travel.
const HINGE_HIPS_BACK: f32 = 0.3;
/// Leaning back or sideways (see [`HipHinge`]): the neck pivot travel ramps
/// the lean in between these, metres.
const LEAN_REACH_M: (f32, f32) = (0.03, 0.08);
/// Travel more forward than this share (head facing) is the forward hinge's;
/// the lean fades out between these shares.
const LEAN_FORWARD_SHARE: (f32, f32) = (0.5, 0.85);
/// The neck pivot stays on the arc about the hips: farther out than this
/// (level travel: a step) or this far inside it (dropping: a squat, sitting
/// down) ramps the lean out, metres.
const LEAN_BEYOND_M: (f32, f32) = (0.008, 0.0);
const LEAN_INSIDE_M: (f32, f32) = (-0.07, -0.035);
/// The head tips towards the lean (since upright) by at least this much,
/// radians; sliding the head over without tipping it is not a lean.
const LEAN_TIP: (f32, f32) = (2.0 * DEG, 5.0 * DEG);
/// Travel that ramps [`HingeState::hint`] in, metres.
const LEAN_HINT_M: (f32, f32) = (0.01, 0.04);
/// A lean may only start while the travel is under these (ramps out), metres.
const LEAN_LATE_M: (f32, f32) = (0.18, 0.12);
/// Once the hips are this much into a lean it may grow at any travel.
const LEAN_STARTED: f32 = 0.25;
/// The hips go the other way this share of a back/sideways head travel.
const LEAN_HIPS_SHARE: f32 = 0.15;
/// Balance over the feet while standing (Standable-style weight shift).
/// How strongly the head's position between the feet maps to the load on the
/// right foot (`0.5` = centred): `1 + gain * offset`.
const WEIGHT_GAIN: f32 = 1.8;
/// Weight transfer time constant, seconds.
const WEIGHT_TAU_S: f32 = 0.18;
/// Share of the gap between the plumb-line pelvis and the balance point the
/// hips actually travel, sideways and forward/back.
const BALANCE_LATERAL: f32 = 0.55;
const BALANCE_FORWARD: f32 = 0.35;
/// Largest balance shift of the pelvis, metres at [`REF_HEIGHT`].
const BALANCE_MAX_LATERAL_M: f32 = 0.07;
const BALANCE_MAX_FORWARD_M: f32 = 0.06;
/// Where the loaded hip sits between the feet midpoint (`0`) and the loaded
/// foot (`1`), plus a small "hip pop" past it.
const LOAD_SHARE: f32 = 0.6;
const HIP_POP_M: f32 = 0.025;
/// Pelvic roll at full weight on one foot: the loaded hip rises.
const PELVIC_ROLL: f32 = 6.0 * DEG;
/// Body speeds over which the balance shift fades to its walking share: it
/// is a standing behaviour, and the feet alternate ahead of and behind the
/// head while walking (the hips would rock with every step).
const BALANCE_SPEED: (f32, f32) = (0.04, 0.14);
const BALANCE_WALKING_LATERAL: f32 = 0.4;
/// Time constant of the balance shift itself, seconds.
const BALANCE_TAU_S: f32 = 0.12;
/// Pelvic rotation with the stride: the hip of the swinging leg goes forward
/// with it, peaking mid-swing for a step of [`GAIT_FULL_STEP_M`] (reference
/// height); the chest turns back a share of it.
const GAIT_PELVIS_YAW: f32 = 6.0 * DEG;
const GAIT_FULL_STEP_M: f32 = 0.30;
const GAIT_CHEST_COUNTER: f32 = 0.4;
/// Weight transfer is quicker while walking, so the pelvis is over the stance
/// foot before the step is half done.
const WEIGHT_WALKING_TAU_S: f32 = 0.10;
/// Pelvic roll while walking, as a share of [`PELVIC_ROLL`].
const WALKING_ROLL_SHARE: f32 = 0.65;
/// Sitting on the floor the spine reclines back this much (leaning on the
/// hands): the hips are in front of the head, as when lying down next.
const FLOOR_SIT_RECLINE: f32 = 20.0 * DEG;
/// Share of the head's sideways tilt passed on to the chest.
const CHEST_HEAD_ROLL_SHARE: f32 = 0.2;
/// One-arm reach (Etapa 7 phase 1.4): the shoulder of the reaching arm comes
/// forward, so the chest turns away from it this much at full asymmetry and
/// the hips follow a share of it; the stance never turns for it.
const REACH_TWIST: f32 = 15.0 * DEG;
const REACH_PELVIS_SHARE: f32 = 0.25;
/// Forward wrist reach from the shoulder, in arm lengths, where the shoulder
/// starts and ends coming forward (protraction).
const REACH_FORWARD: (f32, f32) = (0.30, 0.95);
/// Reaching across the body (past the shoulder towards the other side), arm
/// lengths, and how much it adds to the protraction.
const REACH_ACROSS: (f32, f32) = (0.05, 0.60);
const REACH_ACROSS_SHARE: f32 = 0.6;
/// Reaching back (behind the shoulder) retracts that shoulder.
const REACH_BACK: (f32, f32) = (-0.10, -0.60);
const REACH_BACK_SHARE: f32 = 0.5;
/// Raising one hand over the shoulder bends the chest away from it.
const REACH_RAISE: (f32, f32) = (0.20, 0.70);
const REACH_SIDE_BEND: f32 = 5.0 * DEG;
const REACH_TAU_S: f32 = 0.18;
/// One arm reaching (the higher hand is also the one further forward, the
/// other hangs) says nothing about the body facing: the body-turn hand cue
/// fades out over this height difference between the hands, arm lengths.
const ONE_ARM_HEIGHT_GAP: (f32, f32) = (0.25, 0.55);
/// ...when the higher hand is at least this much further forward, or raised
/// this far over its shoulder.
const ONE_ARM_FORWARD_GAP: (f32, f32) = (0.10, 0.30);
const ONE_ARM_RAISED: (f32, f32) = (0.0, 0.30);

/// Hips on the floor stay where they touched it: the neck may be this far
/// from them (in spine lengths) before they are dragged along, or, higher
/// than that, let go (standing up).
/// Lying orientation takes over as the spine's share along the lying axis
/// (sine of its angle from vertical) goes through this range.
const LYING_FACE_FLAT: (f32, f32) = (0.25, 0.60);
pub(crate) const FLOOR_HIPS_MAX_SPINE: f32 = 1.12;
/// Shortest trunk while lying (in spine lengths) and how fast it gets there.
const LYING_MIN_SPINE: f32 = 0.75;
const LYING_LAY_TAU_S: f32 = 0.20;
/// Neck over the lowest hips (metres) where that stops: sitting up is still
/// lying for a while, with the hips where they are.
const LYING_FLAT: (f32, f32) = (0.06, 0.18);
/// How fast the floor anchor is let go of (and taken back).
const FLOOR_HIPS_TAU_S: f32 = 0.15;

/// Solved torso.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Torso {
    /// Upper neck pivot.
    pub c1: Vec3,
    /// Base of the neck.
    pub neck_base: Vec3,
    /// Hip joint centre; the waist tracker.
    pub pelvis: Transform,
    /// Mid-sternum on the spine; the chest tracker.
    pub chest: Transform,
    /// Facing of the pelvis (stance plus half the glance twist).
    pub yaw: f32,
    /// Facing of the body/feet; changes only by deliberate alignment.
    pub stance_yaw: f32,
    /// Unit direction from pelvis to neck base.
    pub spine_up: Vec3,
    /// Horizontal pelvis→head axis used while lying on the floor (unit length,
    /// never crosses zero during sit-up/lie-down transitions).
    pub lying_axis: Vec3,
    /// Lying: roll of the chest and the hips about `lying_axis`.
    pub rolls: Rolls,
    /// Point over which the body balances, the feet stand under it: the neck
    /// pivot, or where it was before a hip hinge.
    pub support: Vec3,
    /// How much of the pose is a hip hinge or lean, `0..=1`.
    pub hinge: f32,
    /// A back/sideways lean may be starting, `0..=1` (see [`HingeState::hint`]).
    pub lean_hint: f32,
    /// Share of the body weight on the right foot, `0..=1` (`0.5` centred).
    pub weight_right: f32,
}

/// The feet of the previous update, fed back to [`TorsoSolver`] so the hips
/// balance over them (weight shift, contrapposto) instead of hanging as a
/// plumb line under the head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SupportFeedback {
    /// Ankles, `[left, right]`.
    pub feet: [Vec3; 2],
    /// `false` while that foot swings.
    pub planted: [bool; 2],
    /// Horizontal body speed, m/s.
    pub speed: f32,
    /// The step in progress, if any.
    pub swing: Option<SwingCue>,
}

/// A step in progress, for the pelvis to move with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwingCue {
    /// `0` left, `1` right.
    pub foot: usize,
    /// `0..=1`.
    pub progress: f32,
    /// Horizontal displacement of the whole step, metres.
    pub travel: Vec3,
}

/// Hip hinge detector: the neck pivot went forward *and* down from where it
/// was while upright, with the head tipping down. Walking moves it forward
/// without dropping it or tipping the head; a squat drops it without moving
/// it forward.
#[derive(Clone, Debug, Default)]
pub struct HipHinge {
    /// Recent upright neck pivot positions (time, position), oldest first,
    /// covering [`HINGE_LOOKBACK_S`]. Frozen while the head tips or the
    /// neck drops.
    history: VecDeque<(f32, Vec3)>,
    clock: f32,
    /// Upright neck pivot height: follows it up at once, down slowly.
    upright_y: Option<f32>,
    /// Head pitch (down) while upright, lagging behind.
    upright_pitch: f32,
    /// Horizontal part of the head's up axis while upright, lagging behind
    /// (the head tipping towards a back/sideways lean).
    upright_tilt: Vec3,
    /// A hinge was fully recognised: the head gates no longer apply, so
    /// lifting the head on the way back does not release the hips early.
    engaged: bool,
    /// Last output amount (the release is rate limited).
    amount: f32,
    /// Last anchor while `amount > 0`, kept while releasing smoothly back to `c1`.
    last_anchor: Vec3,
}

/// Output of [`HipHinge::update`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HingeState {
    /// `0..=1`.
    pub amount: f32,
    /// Neck pivot while upright (the support point during the hinge).
    pub anchor: Vec3,
    /// Horizontal forward travel of the neck pivot from `anchor`, metres.
    pub reach: f32,
    /// Horizontal travel of the neck pivot from `anchor` that is not forward
    /// (a back or sideways lean), metres.
    pub lean: Vec3,
    /// `0..=1`: the neck pivot moving back or sideways with the head tipping
    /// the same way, which may be a lean starting (steps wait a little).
    pub hint: f32,
}

impl HipHinge {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// `head`: the head pose (its rotation; `c1` is the neck pivot);
    /// `reach_len`: pelvis to C1 length; `w`: weight of the upright postures
    /// (standing, crouching); `lean_w`: of standing (back/sideways leans).
    pub fn update(
        &mut self,
        c1: Vec3,
        head: Quat,
        reach_len: f32,
        w: f32,
        lean_w: f32,
        dt: f32,
    ) -> HingeState {
        self.update_with_yaw(c1, head, head.robust_yaw(), reach_len, w, lean_w, dt)
    }

    /// Like [`Self::update`], with an explicit fallback yaw for looking straight down.
    #[allow(clippy::too_many_arguments)]
    pub fn update_with_yaw(
        &mut self,
        c1: Vec3,
        head: Quat,
        head_yaw: f32,
        reach_len: f32,
        w: f32,
        lean_w: f32,
        dt: f32,
    ) -> HingeState {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        let head_fwd = head.forward();
        let tilt = head.up().horizontal();
        let idle = HingeState {
            amount: 0.0,
            anchor: c1,
            reach: 0.0,
            lean: Vec3::ZERO,
            hint: 0.0,
        };
        if !c1.is_finite() {
            self.reset();
            return idle;
        }
        self.clock += dt;
        let pitch_down = (-head_fwd.y).clamp(-1.0, 1.0).asin();
        let upright_y = *self.upright_y.get_or_insert_with(|| {
            self.upright_pitch = pitch_down;
            self.upright_tilt = tilt;
            c1.y
        });
        // The reference is where the neck pivot was a moment ago: a hinge
        // starts with it moving almost level (the start of an arc), before
        // the head has tipped enough to tell.
        let anchor = self.history.front().map_or(c1, |&(_, p)| p);
        let anchor = Vec3::new(anchor.x, upright_y, anchor.z);
        let offset = (c1 - anchor).horizontal();
        let tip = pitch_down - self.upright_pitch;
        let level = c1.y >= upright_y - HINGE_UPRIGHT_DROP_M;
        let along = head_fwd.horizontal().normalize_or(Vec3::from_yaw(head_yaw));
        // Back or sideways travel with the head tipping the same way may be
        // the start of a lean, before the arc drops the neck pivot enough to
        // tell (see [`HingeState::hint`]).
        let travel = offset.length();
        let dir = offset.normalize_or(along);
        let not_forward = 1.0
            - smoothstep(
                (dir.dot(along) - LEAN_FORWARD_SHARE.0)
                    / (LEAN_FORWARD_SHARE.1 - LEAN_FORWARD_SHARE.0),
            );
        let lean_tip = (tilt - self.upright_tilt).dot(dir);
        let lean_head = unlerp(LEAN_TIP.0.sin(), LEAN_TIP.1.sin(), lean_tip);
        let hint = lean_head
            * not_forward
            * unlerp(LEAN_HINT_M.0, LEAN_HINT_M.1, travel)
            * lean_w.clamp(0.0, 1.0);
        // The neck pivot must stay within reach of hips that did not move
        // (walking carries it further at the same height).
        let hips = anchor + Vec3::DOWN * reach_len;
        let beyond = c1.distance(hips) - reach_len;
        // Walked off while bent, looking down or with the head tipped: not
        // a hinge or a lean, start over.
        let gone = offset.length() > reach_len * HINGE_MAX_REACH.0 || beyond > HINGE_WALKED_M;
        if gone || (level && tip < HINGE_TIP.0) {
            // Upright: the reference follows. Its height never goes down
            // here, so the start of a hinge cannot drag it along; its pitch
            // lags, so only quick tipping stands out.
            if gone {
                self.history.clear();
                self.upright_y = Some(c1.y);
                self.upright_pitch = pitch_down;
                self.upright_tilt = tilt;
            } else {
                self.upright_y = Some(upright_y.max(c1.y));
                self.upright_pitch =
                    approach(self.upright_pitch, pitch_down, HINGE_PITCH_TAU_S, dt);
                self.upright_tilt = approach_vec(self.upright_tilt, tilt, HINGE_PITCH_TAU_S, dt);
            }
            if dt > 0.0 || self.history.is_empty() {
                self.history.push_back((self.clock, c1));
            }
            while self
                .history
                .get(1)
                .is_some_and(|&(t, _)| self.clock - t >= HINGE_LOOKBACK_S)
            {
                self.history.pop_front();
            }
            self.engaged = false;
            if self.amount > 0.0 {
                let amount = (self.amount - HINGE_RELEASE_PER_S * dt).max(0.0);
                self.amount = amount;
                let offset = (c1 - self.last_anchor).horizontal();
                let reach = offset.dot(along).max(0.0);
                return HingeState {
                    amount,
                    anchor: self.last_anchor,
                    reach,
                    lean: offset - along * reach,
                    hint,
                };
            }
            return HingeState { hint, ..idle };
        }
        let reach = offset.dot(along);
        let drop = upright_y - c1.y;
        let sideways = (offset - along * reach).length();
        let body = unlerp(HINGE_DROP_M.0, HINGE_DROP_M.1, drop)
            * unlerp(HINGE_REACH_M.0, HINGE_REACH_M.1, reach)
            * unlerp(
                reach_len * HINGE_MAX_REACH.0,
                reach_len * HINGE_MAX_REACH.1,
                reach,
            )
            * unlerp(HINGE_BEYOND_M.0, HINGE_BEYOND_M.1, beyond)
            // Sideways travel is a lean or a step, not a hinge.
            * unlerp(HINGE_SIDEWAYS_M.0, HINGE_SIDEWAYS_M.1, sideways)
            * w.clamp(0.0, 1.0);
        // Bending tips the head down further; walking while looking at the
        // floor keeps the same pitch.
        let head = unlerp(HINGE_PITCH.0, HINGE_PITCH.1, pitch_down)
            * unlerp(HINGE_TIP.0, HINGE_TIP.1, tip);
        // Leaning back or sideways: the neck pivot goes out and down on the
        // arc about the hips (a step keeps it level, a squat drops it
        // inside), and the head tips the same way.
        let lean_body = unlerp(LEAN_REACH_M.0, LEAN_REACH_M.1, travel)
            * unlerp(HINGE_DROP_M.0, HINGE_DROP_M.1, drop)
            * unlerp(
                reach_len * HINGE_MAX_REACH.0,
                reach_len * HINGE_MAX_REACH.1,
                travel,
            )
            * unlerp(LEAN_BEYOND_M.0, LEAN_BEYOND_M.1, beyond)
            * unlerp(LEAN_INSIDE_M.0, LEAN_INSIDE_M.1, beyond)
            * not_forward
            * lean_w.clamp(0.0, 1.0);
        // A lean starts near the reference: one recognised late (the neck
        // pivot already far out) would pull the hips across at once.
        let started = self.amount >= LEAN_STARTED;
        let lean_body = if started {
            lean_body
        } else {
            lean_body.min(unlerp(LEAN_LATE_M.0, LEAN_LATE_M.1, travel))
        };
        let body = body.max(lean_body);
        let head = if lean_body > body * 0.999 && lean_body > 0.0 {
            lean_head
        } else {
            head
        };
        if body <= 0.0 {
            self.engaged = false;
        }
        let wanted = if self.engaged { body } else { body * head };
        if wanted >= 1.0 {
            self.engaged = true;
        }
        // Released gradually, so the hips and the support point catch up
        // with the neck at walking pace instead of jumping.
        let held = self.amount > 0.0;
        let amount = if wanted > self.amount {
            (self.amount + HINGE_ENGAGE_PER_S * dt).min(wanted)
        } else {
            wanted.max(self.amount - HINGE_RELEASE_PER_S * dt)
        };
        self.amount = amount;
        if amount > 0.0 {
            // A new reference while the hips are still held: releasing,
            // they stay with the old one; held again, the support point moves
            // over to the new one. It never jumps.
            if !held {
                self.last_anchor = anchor;
            } else if wanted >= amount {
                self.last_anchor += (anchor - self.last_anchor).clamp_length(HINGE_ANCHOR_MPS * dt);
            }
        } else {
            // Standing a little lower (relaxed knees) or just looking down is
            // not a hinge: the reference settles to it.
            self.upright_y = Some(approach(upright_y, c1.y, HINGE_SETTLE_TAU_S, dt));
            self.upright_pitch = approach(self.upright_pitch, pitch_down, HINGE_SETTLE_TAU_S, dt);
            self.upright_tilt = approach_vec(self.upright_tilt, tilt, HINGE_SETTLE_TAU_S, dt);
        }
        let anchor = if amount > 0.0 {
            self.last_anchor
        } else {
            anchor
        };
        let offset = (c1 - anchor).horizontal();
        let reach = offset.dot(along).max(0.0);
        HingeState {
            amount,
            anchor,
            reach,
            lean: offset - along * reach,
            hint,
        }
    }
}

/// [`approach`] for vectors.
fn approach_vec(from: Vec3, to: Vec3, tau: f32, dt: f32) -> Vec3 {
    if dt > 0.0 {
        from.lerp(to, 1.0 - (-dt / tau).exp())
    } else {
        from
    }
}

/// Exponential approach of `from` towards `to` with time constant `tau`.
fn approach(from: f32, to: f32, tau: f32, dt: f32) -> f32 {
    if dt > 0.0 {
        from + (to - from) * (1.0 - (-dt / tau).exp())
    } else {
        from
    }
}

/// Torso facing, decoupled from quick head turns.
///
/// Two angles: the **stance** (where the body and feet face) changes only by
/// deliberate alignment; the **torso** adds a temporary glance twist on top,
/// which returns to zero when the head comes back.
#[derive(Clone, Debug, Default)]
pub struct TorsoYaw {
    stance: Option<f32>,
    torso: f32,
    anchor: f32,
    settled_for: f32,
    aligning: bool,
    last_neck: Option<Vec3>,
    neck_speed: f32,
}

/// Output of [`TorsoYaw::update`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct YawOutput {
    /// Shoulders/torso facing (stance + glance twist).
    pub torso: f32,
    /// Body/feet facing.
    pub stance: f32,
}

impl TorsoYaw {
    pub fn snap(&mut self, yaw: f32) {
        let yaw = wrap_angle(yaw);
        *self = Self {
            stance: Some(yaw),
            torso: yaw,
            anchor: yaw,
            ..Self::default()
        };
    }

    /// `target`: where the torso would face if fully aligned; `head_yaw`:
    /// raw head facing (settling, turn detection, hard twist limit); `neck`:
    /// neck pivot position (walking detection).
    pub fn update(&mut self, target: f32, head_yaw: f32, neck: Vec3, dt: f32) -> YawOutput {
        self.update_with_settle(target, head_yaw, neck, SETTLE_S, dt)
    }

    pub fn update_with_settle(
        &mut self,
        target: f32,
        head_yaw: f32,
        neck: Vec3,
        settle_s: f32,
        dt: f32,
    ) -> YawOutput {
        let Some(mut stance) = self.stance else {
            self.snap(target);
            self.last_neck = Some(neck);
            return YawOutput {
                torso: self.torso,
                stance: self.torso,
            };
        };
        let mut torso = self.torso;
        if !(dt.is_finite() && dt > 0.0 && target.is_finite() && head_yaw.is_finite()) {
            return YawOutput { torso, stance };
        }
        if let Some(prev) = self.last_neck {
            let v = (neck - prev).horizontal().length() / dt;
            if v.is_finite() {
                let a = 1.0 - (-dt / WALK_SPEED_TAU_S).exp();
                self.neck_speed += (v.min(5.0) - self.neck_speed) * a;
            }
        }
        self.last_neck = Some(neck);
        if angle_diff(self.anchor, head_yaw).abs() > SETTLE_WINDOW {
            self.anchor = head_yaw;
            self.settled_for = 0.0;
        } else {
            self.settled_for += dt;
        }
        let walking = self.neck_speed > WALKING_SPEED;

        // Stance: aligns only on purpose.
        let diff = angle_diff(stance, target);
        if !self.aligning
            && diff.abs() > ALIGN_DEADBAND
            && (walking || self.settled_for >= settle_s || diff.abs() > TURN_TWIST)
        {
            self.aligning = true;
        }
        if self.aligning {
            stance = chase(stance, diff, ALIGN_GAIN, ALIGN_MIN_SPEED, dt);
            if angle_diff(stance, target).abs() <= ALIGN_RELEASE {
                self.aligning = false;
            }
        }

        // Torso: stance plus whatever twist exceeds the soft limit.
        let diff = angle_diff(stance, target);
        let glance = if diff.abs() > SOFT_TWIST {
            diff - SOFT_TWIST * diff.signum()
        } else {
            0.0
        };
        let desired = wrap_angle(stance + glance);
        torso = chase(
            torso,
            angle_diff(torso, desired),
            SOFT_GAIN,
            SOFT_MIN_SPEED,
            dt,
        );
        // Hard limits: torso near the head, stance near the torso.
        let twist = angle_diff(head_yaw, torso);
        if twist.abs() > MAX_TWIST {
            torso = wrap_angle(head_yaw + MAX_TWIST * twist.signum());
        }
        let twist = angle_diff(torso, stance);
        if twist.abs() > MAX_STANCE_TWIST {
            stance = wrap_angle(torso + MAX_STANCE_TWIST * twist.signum());
        }
        self.stance = Some(stance);
        self.torso = torso;
        YawOutput { torso, stance }
    }
}

/// Moves `yaw` by up to `diff` (signed), proportional with a minimum speed.
fn chase(yaw: f32, diff: f32, gain: f32, min_speed: f32, dt: f32) -> f32 {
    let speed = (diff.abs() * gain).max(min_speed);
    wrap_angle(yaw + (speed * dt).min(diff.abs()) * diff.signum())
}

/// Stateful torso solver (yaw + smoothing).
#[derive(Clone, Debug)]
pub struct TorsoSolver {
    pub(crate) dynamic_gait: bool,
    yaw: TorsoYaw,
    hinge: HipHinge,
    /// Horizontal pelvis→head spine direction used while lying on the floor,
    /// so lifting the chin to look at a mirror never shoots the legs upwards.
    lying_axis: Vec3,
    /// Lying: roll of the torso about `lying_axis`.
    lying_roll: LyingRoll,
    /// Time in the current breath, seconds.
    breath: f32,
    /// Whether the last update had any lying weight.
    was_lying: bool,
    /// Last horizontal direction used by the floor guard, kept continuous so
    /// passing through vertical never flips pelvis across the body.
    floor_back_dir: Option<Vec3>,
    /// Where the hips sit on the floor, and how much that holds, `0..=1`.
    floor_hips: Option<(Vec3, f32)>,
    last_pelvis_pos: Option<Vec3>,
    last_pelvis_rot: Option<Quat>,
    last_chest_rot: Option<Quat>,
    pelvis_pos: OneEuroVec3,
    pelvis_rot: OneEuroQuat,
    chest_rot: OneEuroQuat,
    /// Feet of the previous update (see [`Self::set_support`]).
    support: Option<SupportFeedback>,
    /// Smoothed share of the weight on the right foot.
    weight_right: f32,
    /// Smoothed balance shift of the pelvis (horizontal), metres.
    balance_shift: Vec3,
    /// How much of the crouch is kneeling (upright torso, no squat lean).
    kneel: f32,
    /// How much of the crouch is sitting on the floor (spine reclined back,
    /// hips in front of the head, on the way to lying on the back).
    floor_sit: f32,
    /// Smoothed one-arm reach twist (yaw, radians) and side bend (radians).
    reach: ReachTwist,
    seat: Seat,
}

/// Chest twist and side bend from the hands, see [`reach_cue`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct ReachTwist {
    yaw: f32,
    bend: f32,
}

impl TorsoSolver {
    pub fn new(config: &BodyConfig) -> Self {
        let pos = OneEuroParams::from_smoothing(config.smoothing, POSITION_BETA);
        let rot = OneEuroParams::from_smoothing(config.smoothing, ROTATION_BETA);
        Self {
            yaw: TorsoYaw::default(),
            dynamic_gait: false,
            hinge: HipHinge::default(),
            lying_axis: Vec3::BACK,
            lying_roll: LyingRoll::default(),
            breath: 0.0,
            was_lying: false,
            floor_back_dir: None,
            floor_hips: None,
            last_pelvis_pos: None,
            last_pelvis_rot: None,
            last_chest_rot: None,
            pelvis_pos: OneEuroVec3::new(pos),
            pelvis_rot: OneEuroQuat::new(rot),
            chest_rot: OneEuroQuat::new(rot),
            support: None,
            weight_right: 0.5,
            balance_shift: Vec3::ZERO,
            kneel: 0.0,
            floor_sit: 0.0,
            reach: ReachTwist::default(),
            seat: Seat::default(),
        }
    }

    /// Feet of the previous update; `None` until there are any. The hips only
    /// balance over the feet while this is set.
    pub fn set_support(&mut self, support: Option<SupportFeedback>) {
        self.support = support.filter(|s| s.feet.iter().all(|f| f.is_finite()));
    }

    /// Applies new smoothing settings without dropping state.
    pub fn set_config(&mut self, config: &BodyConfig) {
        let pos = OneEuroParams::from_smoothing(config.smoothing, POSITION_BETA);
        let rot = OneEuroParams::from_smoothing(config.smoothing, ROTATION_BETA);
        self.pelvis_pos.params = pos;
        self.pelvis_rot.params = rot;
        self.chest_rot.params = rot;
    }

    /// Restarts from scratch facing `yaw` (calibration, long tracking loss).
    pub fn reset(&mut self, yaw: f32) {
        self.yaw.snap(yaw);
        self.hinge.reset();
        self.lying_axis = -Vec3::from_yaw(yaw);
        self.lying_roll = LyingRoll::default();
        self.breath = 0.0;
        self.was_lying = false;
        self.floor_back_dir = None;
        self.floor_hips = None;
        self.last_pelvis_pos = None;
        self.last_pelvis_rot = None;
        self.last_chest_rot = None;
        self.pelvis_pos.reset();
        self.pelvis_rot.reset();
        self.chest_rot.reset();
        self.support = None;
        self.weight_right = 0.5;
        self.balance_shift = Vec3::ZERO;
        self.kneel = 0.0;
        self.floor_sit = 0.0;
        self.reach = ReachTwist::default();
        self.seat.reset();
    }

    /// Shares of the crouch that are kneeling and sitting on the floor,
    /// `0..=1` each (previous update's).
    pub fn set_low_pose(&mut self, kneel: f32, floor_sit: f32) {
        let unit = |v: f32| {
            if v.is_finite() {
                v.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        self.kneel = unit(kneel);
        self.floor_sit = unit(floor_sit);
    }

    /// Whether something holds the hips up (previous update's).
    pub fn seat(&self) -> SeatCue {
        self.seat.cue()
    }

    /// The body lies face down.
    pub fn is_face_down(&self) -> bool {
        self.was_lying && self.lying_roll.is_front()
    }

    pub fn update(
        &mut self,
        head: &Transform,
        hands: [Option<Transform>; 2],
        calibration: &Calibration,
        posture: &PostureState,
        dt: f32,
    ) -> Torso {
        let p = &calibration.proportions;
        let scale = p.height / REF_HEIGHT;
        let head_yaw = head.rotation.robust_yaw();
        let head_fwd = head.rotation.forward();
        let head_up = head.rotation.up();

        let c1 = head.transform_point(p.eye_to_c1);
        let upright_w = posture.weight(Posture::Standing) + posture.weight(Posture::Crouching);
        let hinge = self.hinge.update_with_yaw(
            c1,
            head.rotation,
            head_yaw,
            p.spine_length + p.neck_length,
            upright_w,
            posture.weight(Posture::Standing),
            dt,
        );
        let support = c1.lerp(hinge.anchor, hinge.amount);

        // Torso yaw: head yaw pulled towards the hands, see `TorsoYaw`.
        let shoulders = ShoulderFrame {
            neck_base: c1 - Vec3::UP * p.neck_length,
            half_width: p.shoulder_half_width,
            drop: p.shoulder_drop,
            arm: arm_length(p),
        };
        let (hand_offset, hands_agree) = hand_yaw_cue(head_yaw, hands);
        let both = one_arm_reach(hands, head_yaw, &shoulders);
        let (hand_offset, hands_agree) = (hand_offset * (1.0 - both), hands_agree && both <= 0.0);
        let target = head_yaw + hand_offset;
        let settle_s = if hands_agree {
            BODY_TURN_SETTLE_S
        } else {
            SETTLE_S
        };
        let yaws = self
            .yaw
            .update_with_settle(target, head_yaw, support, settle_s, dt);
        let yaw =
            wrap_angle(yaws.stance + angle_diff(yaws.stance, yaws.torso) * PELVIS_TWIST_SHARE);
        let fwd = Vec3::from_yaw(yaw);
        let lying = posture.weight(Posture::Lying);
        let reach_target = reach_cue(hands, yaws.torso, &shoulders);
        let reach_w = 1.0 - lying;
        self.reach = ReachTwist {
            yaw: approach(self.reach.yaw, reach_target.yaw * reach_w, REACH_TAU_S, dt),
            bend: approach(
                self.reach.bend,
                reach_target.bend * reach_w,
                REACH_TAU_S,
                dt,
            ),
        };

        // Grounded lying spine axis, never letting a raised chin point the
        // spine downward into the floor. Before lying: the horizontal
        // projection of head_up. Lying down: the body lies between the feet
        // and the head (on the back or face down alike). Lying: the head
        // rolling or turning does not turn the body; only a large, held
        // change does, slowly.
        let horiz_up = head_up.horizontal();
        let entering = lying > 0.0 && !self.was_lying;
        if entering {
            let feet = self.support.map(|sup| (sup.feet[0] + sup.feet[1]) * 0.5);
            let along = feet.map_or(Vec3::ZERO, |mid| (c1 - mid).horizontal());
            if along.length() >= LYING_FEET_MIN_M * scale {
                self.lying_axis = along.normalize_or(self.lying_axis);
            } else if horiz_up.length_squared() > 0.09 {
                self.lying_axis = horiz_up.normalize_or(self.lying_axis);
            }
        } else if lying > 0.0 {
            if horiz_up.length_squared() > 0.09 && dt > 0.0 {
                let dir = horiz_up.normalize_or(self.lying_axis);
                let turn = self.lying_axis.cross(dir).y.atan2(self.lying_axis.dot(dir));
                let excess = turn.signum() * (turn.abs() - LYING_AXIS_DEADBAND).max(0.0);
                let a = 1.0 - (-dt / LYING_AXIS_TAU_S).exp();
                self.lying_axis = Quat::from_axis_angle(Vec3::UP, excess * a)
                    .rotate(self.lying_axis)
                    .horizontal()
                    .normalize_or(self.lying_axis);
            }
        } else if horiz_up.length_squared() > 0.09 {
            self.lying_axis = horiz_up.normalize_or(self.lying_axis);
        } else {
            self.lying_axis = -fwd;
        }
        // Torso roll about the lying axis from the head's facing (see
        // [`LyingRoll`]).
        let lying_side = self.lying_axis.cross(Vec3::UP).normalize_or(right_of(fwd));
        // Nodding does not count: the face is looked at with the neck laid
        // straight along the body. Sitting up from the back with the chin
        // down is not face down, nor is looking ahead face down on the back.
        let facing = (head_up.dot(self.lying_axis) > NECK_FOLDED_COS).then(|| {
            let face = Quat::from_rotation_arc(head_up, self.lying_axis).rotate(head_fwd);
            face.dot(lying_side).atan2(face.dot(Vec3::UP))
        });
        let wrists = hands.map(|hand| hand.map(|h| h.transform_point(GRIP_TO_WRIST)));
        let aside = HandsAside::of(wrists, c1, lying_side);
        if entering {
            self.lying_roll.enter(facing.unwrap_or(0.0), aside);
        } else if lying > 0.0 {
            let arms = Arms {
                neck: c1 - self.lying_axis * p.neck_length,
                axis: self.lying_axis,
                wrists,
                p,
            };
            self.lying_roll.update(facing, aside, Some(&arms), dt);
        } else {
            self.lying_roll = LyingRoll::default();
        }
        self.was_lying = lying > 0.0;
        let rolls = self.lying_roll.rolls();
        let roll_face = |roll: f32| Vec3::UP * roll.cos() + lying_side * roll.sin();
        let lying_min = PELVIS_MIN_LYING_Y_M + LYING_SIDE_RISE_M * sideness(rolls.hips).0;
        let min_y_lying = calibration.floor_y + lying_min * scale;
        let lying_rise = ((c1.y - min_y_lying) / p.spine_length.max(0.2)).clamp(0.0, 0.30);
        let lying_spine = (self.lying_axis * (1.0 - lying_rise * lying_rise).sqrt()
            + Vec3::UP * lying_rise)
            .normalize_or(self.lying_axis);

        // Spine direction: posture-dependent forward lean. In a squat/crouch,
        // lean scales naturally with depth so hips shift back instead of
        // dropping straight down like a piston.
        let pitch_down = (-head_fwd.y).clamp(-1.0, 1.0).asin();
        let lean = |deg_base: f32, share: f32, deg_max: f32| {
            (deg_base * DEG + pitch_down * share).clamp(-5.0 * DEG, deg_max * DEG)
        };
        let crouch_depth = crate::posture::lowering(posture.height_ratio);
        let crouch_lean = (12.0 * DEG + 18.0 * DEG * crouch_depth + pitch_down * 0.25)
            .clamp(5.0 * DEG, 45.0 * DEG);
        let spine_up = posture
            .mix(|posture| match posture {
                Posture::Standing => tilt(fwd, lean(0.0, 0.15, 10.0)),
                // Kneeling keeps the torso upright like standing.
                Posture::Crouching => tilt(
                    fwd,
                    crouch_lean
                        + (lean(0.0, 0.15, 10.0) - crouch_lean) * self.kneel
                        + (-FLOOR_SIT_RECLINE - crouch_lean) * self.floor_sit,
                ),
                Posture::Sitting => tilt(fwd, lean(0.0, 0.25, 28.0)),
                Posture::Lying => lying_spine,
            })
            .normalize_or(Vec3::UP);
        // Going down to a seat, on it and getting up from it.
        let (lean, lean_w) = self.seat.lean(
            &SeatInput {
                neck: c1,
                ankles: self.support.map(|sup| (sup.feet[0] + sup.feet[1]) * 0.5),
                planted: self.support.is_some_and(|sup| sup.planted == [true; 2]),
                forward: Vec3::from_yaw(yaws.stance),
                depth: 1.0
                    - (c1.y - calibration.floor_y)
                        / (calibration.eye_height() + p.eye_to_c1.y).max(0.5),
                height: p.height,
                straight: (c1.y - p.neck_length - calibration.floor_y - p.hip_height)
                    / p.spine_length.max(0.2),
            },
            dt,
        );
        let low = posture.weight(Posture::Crouching) * self.kneel.max(self.floor_sit);
        let lean_w = lean_w * (1.0 - lying) * (1.0 - low);
        let spine_up = spine_up
            .lerp(tilt(fwd, lean), lean_w)
            .normalize_or(spine_up);

        // Chain: eyes → C1 → neck base → pelvis.
        let neck_dir = (spine_up + head_up.lerp(lying_spine, lying)).normalize_or(spine_up);
        let neck_base = c1 - neck_dir * p.neck_length;
        let mut pelvis = neck_base - spine_up * p.spine_length;
        let mut spine_up = spine_up;
        if hinge.amount > 0.0 {
            // Hips stay over the feet (a little back), the spine reaches
            // forward to the neck.
            let mut hips =
                hinge.anchor - fwd * (hinge.reach * HINGE_HIPS_BACK) - hinge.lean * LEAN_HIPS_SHARE;
            let flat = (neck_base - hips).horizontal().length();
            let rise = (p.spine_length * p.spine_length - flat * flat)
                .max(0.0)
                .sqrt();
            hips.y = neck_base.y - rise;
            let hinged_up = (neck_base - hips).normalize_or(spine_up);
            // Low, the lean above already balances the hips over the feet.
            let amount = hinge.amount * (1.0 - lean_w);
            pelvis = pelvis.lerp(hips, amount);
            spine_up = spine_up.lerp(hinged_up, amount).normalize_or(spine_up);
        }
        // Balance over the feet (standing, not hinged): the hips move towards
        // the loaded foot and stay over the feet while the head sways, so the
        // spine leans instead of the pelvis hanging as a plumb line.
        let right_axis = fwd.cross(Vec3::UP);
        let balance_w = posture.weight(Posture::Standing) * (1.0 - hinge.amount);
        let load = self.balance(c1, right_axis, dt);
        let calm = self.support.map_or(1.0, |sup| {
            1.0 - smoothstep((sup.speed - BALANCE_SPEED.0) / (BALANCE_SPEED.1 - BALANCE_SPEED.0))
        });
        let target_shift = match load {
            Some(target) if balance_w > 0.0 => {
                let delta = (target - pelvis).horizontal();
                let lateral = (delta.dot(right_axis) * BALANCE_LATERAL).clamp(
                    -BALANCE_MAX_LATERAL_M * scale,
                    BALANCE_MAX_LATERAL_M * scale,
                );
                let forward = (delta.dot(fwd) * BALANCE_FORWARD).clamp(
                    -BALANCE_MAX_FORWARD_M * scale,
                    BALANCE_MAX_FORWARD_M * scale,
                );
                let lateral_w = BALANCE_WALKING_LATERAL + (1.0 - BALANCE_WALKING_LATERAL) * calm;
                (right_axis * (lateral * lateral_w) + fwd * (forward * calm)) * balance_w
            }
            _ => Vec3::ZERO,
        };
        self.balance_shift = if dt > 0.0 {
            let a = 1.0 - (-dt / BALANCE_TAU_S).exp();
            self.balance_shift.lerp(target_shift, a)
        } else {
            target_shift
        };
        if self.balance_shift.length_squared() > 1.0e-10 {
            let mut shifted = pelvis + self.balance_shift;
            let flat = (neck_base - shifted)
                .horizontal()
                .length()
                .min(p.spine_length);
            shifted.y = neck_base.y - (p.spine_length * p.spine_length - flat * flat).sqrt();
            pelvis = shifted;
        }
        let roll_share = WALKING_ROLL_SHARE + (1.0 - WALKING_ROLL_SHARE) * calm;
        let roll = (self.weight_right - 0.5) * 2.0 * PELVIC_ROLL * roll_share * balance_w;
        // Stride rotation: the swinging leg's hip goes forward with it.
        let gait_yaw = self.support.and_then(|sup| sup.swing).map_or(0.0, |sw| {
            let side = if sw.foot == 0 { -1.0 } else { 1.0 };
            let stride = (sw.travel.dot(fwd) / (GAIT_FULL_STEP_M * scale)).clamp(-1.0, 1.0);
            side * GAIT_PELVIS_YAW * stride * (PI * sw.progress).sin()
        }) * posture.weight(Posture::Standing);

        let max_y = calibration.floor_y + p.hip_height + HIP_HEADROOM_M;
        let min_y = calibration.floor_y
            + (PELVIS_MIN_UPRIGHT_Y_M * (1.0 - lying) + lying_min * lying) * scale;
        let raw_back = (pelvis - neck_base).horizontal();
        if raw_back.length_squared() > 0.04 * 0.04 {
            let dir = raw_back.normalize_or(-fwd);
            self.floor_back_dir = Some(match (self.floor_back_dir, dt > 0.0) {
                (Some(prev), true) => {
                    let a = 1.0 - (-dt / 0.12).exp();
                    let blended = prev.lerp(dir, a);
                    if blended.length_squared() > 1.0e-4 {
                        blended.normalize_or(dir)
                    } else {
                        // Opposite horizontal directions: rotate via right axis.
                        (prev + Vec3::UP.cross(prev) * 0.25).normalize_or(dir)
                    }
                }
                _ => dir,
            });
        }
        let back_dir = self.floor_back_dir.unwrap_or(-fwd);
        if pelvis.y < min_y {
            // Keep the pelvis above the floor while preserving full spine length:
            // push hips horizontally along the continuous back direction so
            // VRChat IK does not shove the avatar's rigid spine underground.
            pelvis.y = min_y;
            let dy = (neck_base.y - pelvis.y).clamp(0.0, p.spine_length);
            let needed_horiz = (p.spine_length * p.spine_length - dy * dy).max(0.0).sqrt();
            let cur_horiz = raw_back.length();
            if cur_horiz < needed_horiz {
                pelvis = Vec3::new(
                    neck_base.x + back_dir.x * needed_horiz,
                    min_y,
                    neck_base.z + back_dir.z * needed_horiz,
                );
            }
        } else if pelvis.y > max_y.max(min_y) {
            pelvis.y = max_y.max(min_y);
        }
        let reseat = (rolls.hips_speed.abs() * ROLL_RESEAT).min(ROLL_RESEAT_MAX) * lying;
        if let Some((anchor, _)) = self.floor_hips.as_mut() {
            *anchor = anchor.lerp(pelvis, 1.0 - (-reseat * dt).exp());
        }
        let pelvis = self.hold_floor_hips(pelvis, neck_base, min_y, p.spine_length, posture, dt);
        let sitting = posture.current == Posture::Sitting && self.floor_hips.is_none();
        let pelvis = self
            .seat
            .keep(pelvis, neck_base, p.spine_length, fwd, sitting, dt);

        let limit = |target: Vec3| match (self.last_pelvis_pos, dt > 0.0) {
            (Some(prev), true) => prev + (target - prev).clamp_length(MAX_PELVIS_SPEED_MPS * dt),
            _ => target,
        };
        // Slew-limit the filtered position during dynamic gait. Filtering
        // an already clipped displacement multiplies the achievable walking
        // speed by the low-pass coefficient, especially at higher frame rates.
        let pelvis = if self.dynamic_gait {
            limit(self.pelvis_pos.update(pelvis, dt))
        } else {
            self.pelvis_pos.update(limit(pelvis), dt)
        };
        // Smoothing and the held floor hips never leave the pelvis further
        // from the neck than the spine stretches (getting up fast).
        let pelvis =
            neck_base + (pelvis - neck_base).clamp_length(p.spine_length * FLOOR_HIPS_MAX_SPINE);
        self.last_pelvis_pos = Some(pelvis);

        // Derive the final spine direction from the smoothed pelvis so torso
        // rotations stay locked to the actual pelvis-to-neck line without snaps.
        let spine_up = (neck_base - pelvis).normalize_or(spine_up);

        // Orientations. Upright, the pelvis tilts half as much as the spine;
        // lying, it follows the horizontal spine and faces towards the chest
        // (upwards when supine) without whipping when glancing left/right.
        // The sideways spine lean (from the balance shift) does not tilt the
        // pelvis; it rolls with the weight instead (loaded hip up).
        let mut pelvis_up = spine_up.lerp(Vec3::UP, 0.5 * (1.0 - lying));
        pelvis_up -= right_axis * (pelvis_up.dot(right_axis) * balance_w);
        let pelvis_up =
            (pelvis_up.normalize_or(Vec3::UP) - right_axis * roll.tan()).normalize_or(Vec3::UP);
        // Lying, "facing up" only means something while the spine is laid
        // along the body: sitting up over still hips it passes the vertical,
        // where projecting it on the spine would face backwards.
        let flat = spine_up.dot(self.lying_axis);
        let face_up = lying * smoothstep(unlerp(LYING_FACE_FLAT.0, LYING_FACE_FLAT.1, flat));
        let face = Vec3::from_yaw(yaw + gait_yaw + self.reach.yaw * REACH_PELVIS_SHARE)
            .lerp(roll_face(rolls.hips), face_up);
        let raw_pelvis_rot = Quat::from_up_forward(pelvis_up, face, head.rotation.right());
        let chest_yaw = yaws.torso + angle_diff(yaws.torso, head_yaw) * CHEST_TWIST_SHARE
            - gait_yaw * GAIT_CHEST_COUNTER
            + self.reach.yaw;
        let chest_face = Vec3::from_yaw(chest_yaw).lerp(roll_face(rolls.chest), face_up);
        let head_tilt = head_up.dot(right_axis) * CHEST_HEAD_ROLL_SHARE * (1.0 - lying);
        let chest_up =
            (spine_up + right_axis * (head_tilt - self.reach.bend.tan())).normalize_or(spine_up);
        let raw_chest_rot = Quat::from_up_forward(chest_up, chest_face, head.rotation.right());

        let pelvis_rot_target = slew_quat(self.last_pelvis_rot, raw_pelvis_rot, dt);
        let chest_rot_target = slew_quat(self.last_chest_rot, raw_chest_rot, dt);
        let pelvis_rot = self.pelvis_rot.update(pelvis_rot_target, dt);
        let chest_rot = self.chest_rot.update(chest_rot_target, dt);
        self.last_pelvis_rot = Some(pelvis_rot);
        self.last_chest_rot = Some(chest_rot);
        self.breath = (self.breath + dt.max(0.0)) % BREATH_S;
        let chest_pos = pelvis
            + (neck_base - pelvis) * p.chest_along_spine
            + chest_rot.forward() * (breath(self.breath) * face_up);

        Torso {
            c1,
            neck_base,
            pelvis: Transform::new(pelvis, pelvis_rot),
            chest: Transform::new(chest_pos, chest_rot),
            yaw,
            stance_yaw: yaws.stance,
            spine_up,
            lying_axis: self.lying_axis,
            rolls,
            support,
            hinge: hinge.amount,
            lean_hint: hinge.hint,
            weight_right: self.weight_right,
        }
    }

    /// Sitting down on the floor and lying back from there, the head travels
    /// about a metre while the hips stay put. Once the solved `pelvis`
    /// touches the floor (not kneeling), it is held there; the spine reaches
    /// from it to the neck.
    fn hold_floor_hips(
        &mut self,
        pelvis: Vec3,
        neck_base: Vec3,
        min_y: f32,
        spine: f32,
        posture: &PostureState,
        dt: f32,
    ) -> Vec3 {
        let dy = neck_base.y - min_y;
        let reach = spine * FLOOR_HIPS_MAX_SPINE;
        let grounded = posture.weight(Posture::Standing) <= 0.0 && self.kneel < 0.5 && dy <= reach;
        if self.floor_hips.is_none() && grounded && pelvis.y <= min_y + 0.005 {
            self.floor_hips = Some((pelvis, 1.0));
        }
        let Some((mut anchor, mut held)) = self.floor_hips else {
            return pelvis;
        };
        if grounded {
            // Dragged along (scooting) only when out of the spine's reach.
            let max_flat = (reach * reach - dy * dy).max(0.0).sqrt();
            let off = (anchor - neck_base).horizontal().clamp_length(max_flat);
            anchor = neck_base + off;
        }
        // Lying, the trunk is laid out: hips that touched the floor under
        // the neck go on towards the feet.
        let lying = posture.weight(Posture::Lying);
        let laid = (neck_base - anchor).dot(self.lying_axis);
        let flat = 1.0 - smoothstep(unlerp(LYING_FLAT.0, LYING_FLAT.1, dy));
        let short = (spine * LYING_MIN_SPINE - laid).max(0.0) * lying * flat;
        if short > 0.0 && dt > 0.0 {
            anchor -= self.lying_axis * (short * (1.0 - (-dt / LYING_LAY_TAU_S).exp()));
        }
        anchor.y = min_y;
        let target = if grounded { 1.0 } else { 0.0 };
        held = if dt > 0.0 {
            approach(held, target, FLOOR_HIPS_TAU_S, dt)
        } else {
            target
        };
        self.floor_hips = (grounded || held > 0.01).then_some((anchor, held));
        pelvis.lerp(anchor, held)
    }

    /// Updates the weight split between the feet from where the neck pivot is
    /// over them, and returns the point the hips balance over (horizontal),
    /// or `None` without feet.
    fn balance(&mut self, c1: Vec3, right_axis: Vec3, dt: f32) -> Option<Vec3> {
        let Some(sup) = self.support else {
            self.weight_right = 0.5;
            return None;
        };
        let left = sup.feet[0].horizontal();
        let right = sup.feet[1].horizontal();
        let across = right - left;
        let len2 = across.length_squared();
        let t = if len2 > 1.0e-4 {
            (c1.horizontal() - left).dot(across) / len2
        } else {
            0.5
        };
        let target = match sup.planted {
            [true, false] => 0.0,
            [false, true] => 1.0,
            _ => (0.5 + (t - 0.5) * WEIGHT_GAIN).clamp(0.0, 1.0),
        };
        self.weight_right = if dt > 0.0 {
            let calm = 1.0
                - smoothstep((sup.speed - BALANCE_SPEED.0) / (BALANCE_SPEED.1 - BALANCE_SPEED.0));
            let tau = WEIGHT_WALKING_TAU_S + (WEIGHT_TAU_S - WEIGHT_WALKING_TAU_S) * calm;
            approach(self.weight_right, target, tau, dt)
        } else {
            target
        };
        let mid = (left + right) * 0.5;
        let load = left + across * self.weight_right;
        let pop = (self.weight_right - 0.5) * 2.0 * HIP_POP_M;
        Some(mid + (load - mid) * LOAD_SHARE + right_axis * pop)
    }
}

/// Right of a horizontal facing.
fn right_of(fwd: Vec3) -> Vec3 {
    fwd.cross(Vec3::UP)
}

/// Slew-rate limits a quaternion step to [`MAX_TORSO_TURN_RAD_S`].
fn slew_quat(prev: Option<Quat>, target: Quat, dt: f32) -> Quat {
    let Some(prev) = prev else {
        return target;
    };
    if dt <= 0.0 {
        return target;
    }
    let ang = prev.angle_to(target);
    let max_ang = MAX_TORSO_TURN_RAD_S * dt;
    if ang > max_ang && ang > 1.0e-5 {
        prev.slerp(target, (max_ang / ang).clamp(0.0, 1.0))
    } else {
        target
    }
}

/// Up vector leaned forward (towards `fwd`) by `angle`.
fn tilt(fwd: Vec3, angle: f32) -> Vec3 {
    let (s, c) = angle.sin_cos();
    Vec3::UP * c + fwd * s
}

/// Where the shoulders are, for reading the hands (no chest rotation: the cue
/// must not feed back on itself).
#[derive(Clone, Copy, Debug)]
struct ShoulderFrame {
    neck_base: Vec3,
    half_width: f32,
    drop: f32,
    /// Shoulder to grip, metres.
    arm: f32,
}

impl ShoulderFrame {
    /// Hand `i` (`0` left) relative to its shoulder for a torso facing
    /// `yaw`, in arm lengths: (forward, outward, up).
    fn local(&self, i: usize, hand: &Transform, yaw: f32) -> (f32, f32, f32) {
        let fwd = Vec3::from_yaw(yaw);
        let right = fwd.cross(Vec3::UP);
        let side = if i == 0 { -1.0 } else { 1.0 };
        let shoulder = self.neck_base + right * (side * self.half_width) - Vec3::UP * self.drop;
        let d = (hand.position - shoulder) / self.arm.max(0.1);
        (d.dot(fwd), d.dot(right) * side, d.y)
    }
}

/// Shoulder to grip at reference proportions.
fn arm_length(p: &crate::skeleton::BodyProportions) -> f32 {
    p.upper_arm + p.forearm
}

/// How much the hands look like one arm reaching or raised while the other
/// hangs, `0..=1` (in the frame of `yaw`, the head): then their spread is no
/// cue for the body facing.
fn one_arm_reach(hands: [Option<Transform>; 2], yaw: f32, shoulders: &ShoulderFrame) -> f32 {
    let [Some(left), Some(right)] = hands else {
        return 0.0;
    };
    let (lf, _, lu) = shoulders.local(0, &left, yaw);
    let (rf, _, ru) = shoulders.local(1, &right, yaw);
    let (forward_gap, height_gap, high) = if ru >= lu {
        (rf - lf, ru - lu, ru)
    } else {
        (lf - rf, lu - ru, lu)
    };
    let w = unlerp(ONE_ARM_HEIGHT_GAP.0, ONE_ARM_HEIGHT_GAP.1, height_gap)
        * unlerp(ONE_ARM_FORWARD_GAP.0, ONE_ARM_FORWARD_GAP.1, forward_gap).max(unlerp(
            ONE_ARM_RAISED.0,
            ONE_ARM_RAISED.1,
            high,
        ));
    if w.is_finite() {
        w
    } else {
        0.0
    }
}

/// How far each shoulder comes forward from the hand: reaching forward or
/// across the body protracts it, reaching back retracts it (`-0.5..=1.2`).
fn protraction(forward: f32, outward: f32) -> f32 {
    let reach = unlerp(REACH_FORWARD.0, REACH_FORWARD.1, forward);
    let across = unlerp(REACH_ACROSS.0, REACH_ACROSS.1, -outward) * unlerp(-0.1, 0.2, forward);
    let back = unlerp(REACH_BACK.0, REACH_BACK.1, forward);
    (reach + across * REACH_ACROSS_SHARE - back * REACH_BACK_SHARE).clamp(-0.5, 1.2)
}

/// Chest twist and side bend the hands ask for (unsmoothed): the chest turns
/// away from the shoulder that comes further forward and bends away from a
/// hand raised alone. Symmetric poses (both arms forward, both up) ask for
/// nothing; a missing hand counts as resting.
fn reach_cue(
    hands: [Option<Transform>; 2],
    torso_yaw: f32,
    shoulders: &ShoulderFrame,
) -> ReachTwist {
    let mut pro = [0.0; 2];
    let mut raise = [0.0; 2];
    for (i, hand) in hands.iter().enumerate() {
        if let Some(hand) = hand {
            let (forward, outward, up) = shoulders.local(i, hand, torso_yaw);
            if forward.is_finite() && outward.is_finite() && up.is_finite() {
                pro[i] = protraction(forward, outward);
                raise[i] = unlerp(REACH_RAISE.0, REACH_RAISE.1, up);
            }
        }
    }
    // Right shoulder forward turns the chest left (positive yaw).
    ReachTwist {
        yaw: REACH_TWIST * (pro[1] - pro[0]).clamp(-1.0, 1.0),
        bend: REACH_SIDE_BEND * (raise[1] - raise[0]),
    }
}

/// Yaw offset the hands suggest for the torso, plus whether both hands agree
/// with the head direction (confirming a whole-body turn rather than a glance).
fn hand_yaw_cue(head_yaw: f32, hands: [Option<Transform>; 2]) -> (f32, bool) {
    let [Some(left), Some(right)] = hands else {
        return (0.0, false);
    };
    let across = (right.position - left.position).horizontal();
    let weight = unlerp(HAND_SPREAD_MIN_M, HAND_SPREAD_FULL_M, across.length());
    if weight <= 0.0 {
        return (0.0, false);
    }
    let Some(hands_yaw) = Vec3::UP.cross(across).yaw() else {
        return (0.0, false);
    };
    let offset = angle_diff(head_yaw, hands_yaw);
    let agrees = weight >= 0.5 && offset.abs() <= HAND_BODY_TURN_AGREE;
    // Keep full cue up to HAND_YAW_LIMIT (60°), then taper smoothly to 0 by 80°
    // so crossing the limit never jerks the torso yaw target.
    let limit_weight = unlerp(HAND_YAW_LIMIT + 20.0 * DEG, HAND_YAW_LIMIT, offset.abs());
    if limit_weight <= 0.0 {
        return (0.0, false);
    }
    (offset * HAND_YAW_SHARE * weight * limit_weight, agrees)
}

#[cfg(test)]
fn hand_yaw_offset(head_yaw: f32, hands: [Option<Transform>; 2]) -> f32 {
    hand_yaw_cue(head_yaw, hands).0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::posture::PostureTracker;
    use core::f32::consts::TAU;

    const DT: f32 = 1.0 / 90.0;

    fn cal() -> Calibration {
        Calibration::assumed(1.70, 0.0, 0.0)
    }

    fn standing() -> PostureState {
        PostureTracker::new().state()
    }

    fn fixed(posture: Posture) -> PostureState {
        PostureState::settled(posture)
    }

    fn solver() -> TorsoSolver {
        TorsoSolver::new(&BodyConfig::default())
    }

    fn head_at(y: f32, yaw: f32, pitch: f32) -> Transform {
        Transform::new(
            Vec3::new(0.0, y, 0.0),
            Quat::from_yaw(yaw) * Quat::from_axis_angle(Vec3::RIGHT, pitch),
        )
    }

    #[test]
    fn neutral_standing_puts_pelvis_at_hip_height_under_the_neck() {
        let c = cal();
        let mut s = solver();
        let head = head_at(c.eye_height(), 0.0, 0.0);
        let mut t = s.update(&head, [None, None], &c, &standing(), DT);
        for _ in 0..90 {
            t = s.update(&head, [None, None], &c, &standing(), DT);
        }
        assert!((t.pelvis.position.y - c.proportions.hip_height).abs() < 0.02);
        let h = (t.pelvis.position - t.c1).horizontal().length();
        assert!(h < 0.03, "pelvis {h} m off the neck line");
        assert!(t.pelvis.rotation.up().y > 0.99);
        assert!(t.pelvis.rotation.forward().dot(Vec3::FORWARD) > 0.99);
        assert!(t.chest.position.y > t.pelvis.position.y && t.chest.position.y < t.neck_base.y);
    }

    #[test]
    fn small_head_turns_leave_the_waist_untouched() {
        let c = cal();
        let mut s = solver();
        let first = s.update(
            &head_at(c.eye_height(), 0.0, 0.0),
            [None, None],
            &c,
            &standing(),
            DT,
        );
        for i in 0..900 {
            let yaw = 0.3 * (i as f32 * 0.03).sin(); // ±17°
            let t = s.update(
                &head_at(c.eye_height(), yaw, 0.0),
                [None, None],
                &c,
                &standing(),
                DT,
            );
            assert_eq!(t.yaw, first.yaw);
        }
    }

    #[test]
    fn large_turn_is_followed_and_twist_is_limited() {
        let c = cal();
        let mut s = solver();
        s.update(
            &head_at(c.eye_height(), 0.0, 0.0),
            [None, None],
            &c,
            &standing(),
            DT,
        );
        // Instant 120° head turn: the shoulders stay within the hard twist
        // limit at once, and the whole body follows.
        let mut y = TorsoYaw::default();
        y.snap(0.0);
        let out = y.update(120.0 * DEG, 120.0 * DEG, Vec3::ZERO, DT);
        assert!(angle_diff(out.torso, 120.0 * DEG).abs() <= MAX_TWIST + 1e-4);
        assert!(angle_diff(out.torso, out.stance).abs() <= MAX_STANCE_TWIST + 1e-4);
        let t = s.update(
            &head_at(c.eye_height(), 120.0 * DEG, 0.0),
            [None, None],
            &c,
            &standing(),
            DT,
        );
        let mut t = t;
        for _ in 0..270 {
            t = s.update(
                &head_at(c.eye_height(), 120.0 * DEG, 0.0),
                [None, None],
                &c,
                &standing(),
                DT,
            );
        }
        // Beyond the turn threshold: the whole body aligns.
        assert!(angle_diff(t.stance_yaw, 120.0 * DEG).abs() <= ALIGN_RELEASE + 1e-3);
        assert!(angle_diff(t.yaw, 120.0 * DEG).abs() <= ALIGN_RELEASE + 1e-3);
    }

    #[test]
    fn glances_return_the_torso_and_never_move_the_stance() {
        let mut y = TorsoYaw::default();
        y.snap(0.0);
        let mut max_torso = 0.0_f32;
        for i in 0..(20.0 / DT) as usize {
            let t = i as f32 * DT;
            // ±80° glances, never held.
            let head = 80.0 * DEG * (t * TAU * 0.15).sin();
            let out = y.update(head, head, Vec3::ZERO, DT);
            assert_eq!(out.stance, 0.0, "stance moved at {t}");
            max_torso = max_torso.max(out.torso.abs());
        }
        assert!(max_torso <= 80.0 * DEG - SOFT_TWIST + 0.02);
        // Head back to centre: torso back to the stance.
        let mut out = y.update(0.0, 0.0, Vec3::ZERO, DT);
        for _ in 0..90 {
            out = y.update(0.0, 0.0, Vec3::ZERO, DT);
        }
        assert!(out.torso.abs() < 1e-3);
    }

    #[test]
    fn held_head_turn_and_walking_align_the_stance() {
        let mut y = TorsoYaw::default();
        y.snap(0.0);
        let mut out = y.update(0.6, 0.6, Vec3::ZERO, DT);
        for _ in 0..(1.0 / DT) as usize {
            out = y.update(0.6, 0.6, Vec3::ZERO, DT);
        }
        assert_eq!(out.stance, 0.0, "aligned before the head settled");
        for _ in 0..(2.0 / DT) as usize {
            out = y.update(0.6, 0.6, Vec3::ZERO, DT);
        }
        assert!((out.stance - 0.6).abs() <= ALIGN_RELEASE + 1e-3);
        // Walking with the head turned 30°: aligns without waiting.
        let mut y = TorsoYaw::default();
        y.snap(0.0);
        for i in 0..(1.0 / DT) as usize {
            let neck = Vec3::new(0.0, 1.5, -0.8 * i as f32 * DT);
            out = y.update(0.5, 0.5, neck, DT);
        }
        assert!(
            (out.stance - 0.5).abs() < 0.1,
            "walking did not align: {out:?}"
        );
    }

    #[test]
    fn looking_down_keeps_the_facing() {
        let c = cal();
        let mut s = solver();
        s.update(
            &head_at(c.eye_height(), 0.5, 0.0),
            [None, None],
            &c,
            &standing(),
            DT,
        );
        for i in 0..180 {
            let pitch = -(i as f32 / 180.0) * 89.0 * DEG;
            let t = s.update(
                &head_at(c.eye_height(), 0.5, pitch),
                [None, None],
                &c,
                &standing(),
                DT,
            );
            assert!(angle_diff(t.yaw, 0.5).abs() < 1e-3);
        }
    }

    #[test]
    fn hands_pull_the_torso_but_crossed_hands_do_not() {
        let hand = |x: f32, z: f32| Some(Transform::new(Vec3::new(x, 1.0, z), Quat::IDENTITY));
        // Hands spread along a line rotated 40° (torso facing 40° left).
        let a = 40.0 * DEG;
        let right = Vec3::new(a.cos(), 0.0, -a.sin()) * 0.25;
        let offset = hand_yaw_offset(
            0.0,
            [
                Some(Transform::new(-right, Quat::IDENTITY)),
                Some(Transform::new(right, Quat::IDENTITY)),
            ],
        );
        assert!(
            (offset - a * HAND_YAW_SHARE).abs() < 1e-3,
            "offset {offset}"
        );
        // Crossed (left hand on the right): ignored.
        assert_eq!(
            hand_yaw_offset(0.0, [hand(0.3, -0.3), hand(-0.3, -0.3)]),
            0.0
        );
        // Close together: ignored.
        assert_eq!(
            hand_yaw_offset(0.0, [hand(-0.05, -0.3), hand(0.05, -0.3)]),
            0.0
        );
    }

    #[test]
    fn crouch_lowers_and_leans_and_sitting_stays_above_floor() {
        let c = cal();
        let mut s = solver();
        let head = head_at(0.6 * c.eye_height(), 0.0, -0.4);
        let mut t = s.update(&head, [None, None], &c, &fixed(Posture::Crouching), DT);
        for _ in 0..90 {
            t = s.update(&head, [None, None], &c, &fixed(Posture::Crouching), DT);
        }
        assert!(t.pelvis.position.y < c.proportions.hip_height - 0.2);
        assert!(t.pelvis.position.y >= PELVIS_MIN_UPRIGHT_Y_M - 1e-4);
        // Leaning forward: pelvis behind the neck (+Z when facing -Z).
        assert!(t.pelvis.position.z > t.neck_base.z + 0.1);
        assert!(t.spine_up.dot(Vec3::FORWARD) > 0.2);
    }

    /// Runs `secs` of `head(t)` while standing and returns every torso.
    fn run_standing(secs: f32, head: impl Fn(f32) -> Transform) -> Vec<Torso> {
        let c = cal();
        let mut s = solver();
        let mut posture = PostureTracker::new();
        (0..(secs / DT) as usize)
            .map(|i| {
                let h = head(i as f32 * DT);
                let p = posture.update(&h, &c, crate::config::SitMode::Auto, DT);
                s.update(&h, [None, None], &c, &p, DT)
            })
            .collect()
    }

    /// Runs `secs` standing still facing -Z with `hands(t)` and returns every
    /// torso.
    fn run_with_hands(secs: f32, hands: impl Fn(f32) -> [Option<Transform>; 2]) -> Vec<Torso> {
        let c = cal();
        let mut s = solver();
        let mut posture = PostureTracker::new();
        let head = head_at(c.eye_height(), 0.0, 0.0);
        (0..(secs / DT) as usize)
            .map(|i| {
                let p = posture.update(&head, &c, crate::config::SitMode::Auto, DT);
                s.update(&head, hands(i as f32 * DT), &c, &p, DT)
            })
            .collect()
    }

    fn grip(x: f32, y: f32, z: f32) -> Option<Transform> {
        Some(Transform::new(Vec3::new(x, y, z), Quat::IDENTITY))
    }

    /// Left hand hanging at the side.
    const HANGING_LEFT: (f32, f32, f32) = (-0.22, 0.88, 0.0);

    #[test]
    fn one_arm_reach_twists_the_chest_and_never_turns_the_stance() {
        let (lx, ly, lz) = HANGING_LEFT;
        // The right arm comes up and reaches straight ahead, held 4 s (well
        // past the head settle time that aligns the stance).
        let torsos = run_with_hands(5.0, |t| {
            let u = crate::math::smoothstep(((t - 0.5) / 0.5).clamp(0.0, 1.0));
            [
                grip(lx, ly, lz),
                grip(0.22 - 0.02 * u, 0.88 + 0.47 * u, -0.55 * u),
            ]
        });
        let end = torsos.last().unwrap();
        let chest = end.chest.rotation.robust_yaw();
        let pelvis = end.pelvis.rotation.robust_yaw();
        // Right shoulder forward: the chest turns left (positive yaw).
        assert!(chest > 8.0 * DEG, "chest {}°", chest.to_degrees());
        assert!(
            pelvis > 1.0 * DEG && pelvis < chest * 0.5,
            "pelvis {}° chest {}°",
            pelvis.to_degrees(),
            chest.to_degrees()
        );
        for t in &torsos {
            assert!(
                t.stance_yaw.abs() < 3.0 * DEG,
                "stance turned {}°",
                t.stance_yaw.to_degrees()
            );
        }
        // Mirrored: the left arm turns it right.
        let torsos = run_with_hands(3.0, |t| {
            let u = crate::math::smoothstep(((t - 0.5) / 0.5).clamp(0.0, 1.0));
            [
                grip(-0.22 + 0.02 * u, 0.88 + 0.47 * u, -0.55 * u),
                grip(-lx, ly, lz),
            ]
        });
        let chest = torsos.last().unwrap().chest.rotation.robust_yaw();
        assert!(chest < -8.0 * DEG, "chest {}°", chest.to_degrees());
    }

    #[test]
    fn both_arms_forward_do_not_twist_and_one_raised_arm_bends_the_chest_away() {
        let torsos = run_with_hands(2.0, |_| [grip(-0.2, 1.3, -0.5), grip(0.2, 1.3, -0.5)]);
        let chest = torsos.last().unwrap().chest.rotation.robust_yaw();
        assert!(chest.abs() < 1.0 * DEG, "chest {}°", chest.to_degrees());

        let (lx, ly, lz) = HANGING_LEFT;
        let still = run_with_hands(2.0, |_| [grip(lx, ly, lz), grip(-lx, ly, lz)]);
        let still = still.last().unwrap().chest.rotation.up().dot(Vec3::RIGHT);
        // Right hand straight up over the shoulder.
        let raised = run_with_hands(2.0, |_| [grip(lx, ly, lz), grip(0.24, 2.0, -0.05)]);
        let end = raised.last().unwrap();
        let tilt = end.chest.rotation.up().dot(Vec3::RIGHT);
        assert!(tilt < still - 0.05, "chest up·right {tilt} (still {still})");
        let chest = end.chest.rotation.robust_yaw();
        assert!(chest.abs() < 2.0 * DEG, "chest {}°", chest.to_degrees());
    }

    #[test]
    fn hip_hinge_keeps_the_support_and_hips_over_the_feet() {
        let eye = cal().eye_height();
        // 1 s bending: head 25 cm forward and 12 cm down, pitch 5° → 50°.
        let torsos = run_standing(3.0, |t| {
            let u = crate::math::smoothstep((t - 0.5).clamp(0.0, 1.0));
            let mut h = head_at(eye - 0.12 * u, 0.0, -(5.0 + 45.0 * u) * DEG);
            h.position.z -= 0.25 * u;
            h
        });
        let start = torsos[30];
        let bent = torsos.last().unwrap();
        assert!(bent.hinge > 0.99, "hinge {}", bent.hinge);
        let support = (bent.support - start.support).horizontal().length();
        assert!(support < 0.04, "support moved {support} m");
        for t in &torsos {
            let moved = (t.support - start.support).horizontal().length();
            assert!(moved < 0.05, "support moved {moved} m mid-bend");
        }
        // Hips no further forward than before, spine leaning forward.
        assert!(bent.pelvis.position.z > start.pelvis.position.z - 0.01);
        assert!(bent.spine_up.dot(Vec3::FORWARD) > 0.3);
        assert!(bent.neck_base.z < bent.pelvis.position.z - 0.2);
    }

    /// Standing head whose neck pivot travels as far as a `deg` swing
    /// (eased over 1 s, then held) about the hips towards horizontal `dir`,
    /// the head tipping `tip_share` of it the same way. It swings about a
    /// pivot `pivot` times as far below (`1` the hips, `~2.5` the ankles: the
    /// whole body sways; infinite: it slides level).
    fn lean_head(dir: Vec3, deg: f32, tip_share: f32, pivot: f32) -> impl Fn(f32) -> Transform {
        let p = cal().proportions;
        let reach = p.spine_length + p.neck_length;
        let c1_up = Vec3::new(0.0, cal().eye_height(), 0.0) + p.eye_to_c1;
        move |t: f32| {
            let a = (deg * DEG) * smoothstep(t - 1.0);
            let s = a.sin() / pivot;
            let drop = pivot * reach * (1.0 - (1.0 - s * s).max(0.0).sqrt());
            let c1 = c1_up + dir * (reach * a.sin()) + Vec3::DOWN * drop;
            let rot = Quat::from_axis_angle(Vec3::UP.cross(dir), a * tip_share);
            Transform::new(c1 - rot.rotate(p.eye_to_c1), rot)
        }
    }

    #[test]
    fn leaning_back_or_sideways_tilts_the_spine_over_still_hips() {
        // Facing -Z: back is +Z, right is +X.
        for dir in [Vec3::BACK, Vec3::RIGHT, -Vec3::RIGHT] {
            let frames = run_standing(3.0, lean_head(dir, 20.0, 0.5, 1.0));
            let (first, last) = (frames[0], *frames.last().unwrap());
            let lean = last.spine_up.dot(dir).asin() / DEG;
            assert!(lean > 14.0, "{dir:?}: spine leans {lean}°");
            let moved = (last.pelvis.position - first.pelvis.position).horizontal();
            assert!(moved.length() < 0.06, "{dir:?}: hips moved {moved:?}");
            // ...a little the other way from where the body stood, as the
            // trunk tips over them.
            let shift = (last.pelvis.position - last.support).horizontal().dot(dir);
            assert!(shift < -0.015, "{dir:?}: hips {shift} m towards the lean");
            // The feet keep standing under the hips, not under the head.
            assert!((last.support - first.support).horizontal().length() < 0.03);
        }
        // Sliding the head over level (a step) or moving on the arc without
        // the head tipping is not a lean. (Swaying the whole body from the
        // ankles, `pivot` ~2.5, engages part of one: in between, on purpose.)
        for (tip, pivot) in [(0.5, f32::INFINITY), (0.0, 1.0)] {
            let frames = run_standing(4.0, lean_head(Vec3::RIGHT, 20.0, tip, pivot));
            let last = *frames.last().unwrap();
            let lean = last.spine_up.dot(Vec3::RIGHT).asin() / DEG;
            assert!(lean < 9.0, "tip {tip} pivot {pivot}: spine leans {lean}°");
            assert!(
                last.hinge < 0.05,
                "tip {tip} pivot {pivot}: hinge {}",
                last.hinge
            );
        }
    }

    #[test]
    fn walking_while_looking_down_is_not_a_hinge() {
        let eye = cal().eye_height();
        // 0.6 m/s at a steady 35° down, slightly hunched, with walking bob.
        let torsos = run_standing(5.0, |t| {
            let mut h = head_at(eye - 0.03 + 0.025 * (t * TAU * 1.8).sin(), 0.0, -35.0 * DEG);
            h.position.z -= 0.6 * t;
            h
        });
        for t in &torsos[45..] {
            assert!(t.hinge < 0.05, "hinge {} while walking", t.hinge);
            assert!((t.support - t.c1).horizontal().length() < 0.01);
        }
    }

    #[test]
    fn lying_on_the_back_lays_the_spine_flat() {
        let c = cal();
        let mut s = solver();
        // On the back, looking at the ceiling, head 20 cm above the floor.
        let head = head_at(0.2, 0.0, 90.0 * DEG);
        let mut t = s.update(&head, [None, None], &c, &fixed(Posture::Lying), DT);
        for _ in 0..90 {
            t = s.update(&head, [None, None], &c, &fixed(Posture::Lying), DT);
        }
        assert!(t.spine_up.y.abs() < 0.1);
        assert!(t.pelvis.position.y >= PELVIS_MIN_LYING_Y_M - 1e-4 && t.pelvis.position.y < 0.3);
        // Chest normal points at the ceiling.
        assert!(t.pelvis.rotation.forward().y > 0.9);
        assert!((t.pelvis.position - t.c1).length() > c.proportions.spine_length * 0.9);
    }

    /// Lying on the back looking at the ceiling, head 18 cm up, with the
    /// head turned `deg` towards its right about the body axis.
    fn supine(deg: f32) -> Transform {
        let rot = Quat::from_axis_angle(Vec3::BACK, -deg * DEG)
            * Quat::from_axis_angle(Vec3::RIGHT, 90.0 * DEG);
        Transform::new(Vec3::new(0.0, 0.18, 0.0), rot)
    }

    fn face_up_angle(t: &Torso) -> f32 {
        t.chest
            .rotation
            .forward()
            .dot(Vec3::UP)
            .clamp(-1.0, 1.0)
            .acos()
            / DEG
    }

    #[test]
    fn lying_still_the_body_ignores_glances_and_rolls_only_with_a_held_turn() {
        let c = cal();
        let mut s = solver();
        let lying = fixed(Posture::Lying);
        let mut run = |secs: f32, head: &dyn Fn(f32) -> Transform| {
            (0..(secs / DT) as usize)
                .map(|i| s.update(&head(i as f32 * DT), [None, None], &c, &lying, DT))
                .collect::<Vec<_>>()
        };
        let still = run(1.0, &|_| supine(0.0));
        let axis = still.last().unwrap().lying_axis;
        let turned = |t: &Torso| t.lying_axis.dot(axis).clamp(-1.0, 1.0).acos() / DEG;
        // A quick look to the side (60° in 0.4 s, back after 0.3 s).
        let glance = run(1.6, &|t| {
            supine(60.0 * (smoothstep(t / 0.4) - smoothstep((t - 0.7) / 0.4)))
        });
        for t in &glance {
            assert!(turned(t) < 3.0, "body axis turned {}°", turned(t));
            assert!(
                face_up_angle(t) < 12.0,
                "torso rolled {}°",
                face_up_angle(t)
            );
        }
        // Tilting the head (ear to the shoulder) does not turn the body.
        let tilted = run(1.5, &|t| {
            let mut h = supine(0.0);
            h.rotation =
                Quat::from_axis_angle(Vec3::UP, 30.0 * DEG * smoothstep(t / 0.4)) * h.rotation;
            h
        });
        let last = tilted.last().unwrap();
        assert!(
            turned(last) < 3.0,
            "head tilt turned the body {}°",
            turned(last)
        );
        run(1.0, &|_| supine(0.0));
        // Looking that way for a while (lying on the side): the torso rolls.
        let held = run(3.0, &|t| supine(90.0 * smoothstep(t / 0.4)));
        let last = held.last().unwrap();
        assert!(
            face_up_angle(last) > 45.0,
            "torso rolled {}°",
            face_up_angle(last)
        );
        assert!(turned(last) < 3.0);
    }

    #[test]
    fn lying_down_face_first_puts_the_body_behind_the_head_face_down() {
        let c = cal();
        let mut s = solver();
        // The feet stand 0.9 m behind (+Z) the head.
        let feet = Vec3::new(0.0, c.proportions.ankle_height, 0.9);
        s.set_support(Some(SupportFeedback {
            feet: [feet - Vec3::RIGHT * 0.1, feet + Vec3::RIGHT * 0.1],
            planted: [true, true],
            speed: 0.0,
            swing: None,
        }));
        // On the elbows, looking ahead and a little up at a mirror.
        let head = Transform::new(
            Vec3::new(0.0, 0.3, 0.0),
            Quat::from_axis_angle(Vec3::RIGHT, 10.0 * DEG),
        );
        let mut t = s.update(&head, [None, None], &c, &fixed(Posture::Lying), DT);
        for _ in 0..180 {
            t = s.update(&head, [None, None], &c, &fixed(Posture::Lying), DT);
        }
        // Pelvis -> head points forward (-Z), the pelvis lies towards the feet.
        assert!(t.lying_axis.z < -0.95, "axis {:?}", t.lying_axis);
        assert!(t.pelvis.position.z > t.c1.z + 0.3);
        assert!(
            t.chest.rotation.forward().y < -0.7,
            "chest faces {:?}",
            t.chest.rotation.forward()
        );
    }

    #[test]
    fn sitting_down_and_standing_up_never_jumps() {
        let c = cal();
        let mut s = solver();
        let mut postures = PostureTracker::new();
        let eye = c.eye_height();
        // 1 s standing, 1.2 s sitting down (back and down), 2 s seated,
        // 1.5 s standing up, 1 s standing. Head looks down while moving.
        let path = |t: f32| -> Transform {
            let (ratio, back, pitch) = if t < 1.0 {
                (1.0, 0.0, 0.0)
            } else if t < 2.2 {
                let u = (t - 1.0) / 1.2;
                (1.0 - 0.28 * u, 0.25 * u, -0.3 * u)
            } else if t < 4.2 {
                (0.72, 0.25, -0.3)
            } else if t < 5.7 {
                let u = (t - 4.2) / 1.5;
                (0.72 + 0.28 * u, 0.25 - 0.25 * u, -0.3 + 0.3 * u)
            } else {
                (1.0, 0.0, 0.0)
            };
            Transform::new(
                Vec3::new(0.0, ratio * eye, back),
                Quat::from_axis_angle(Vec3::RIGHT, pitch),
            )
        };
        let mut prev: Option<Torso> = None;
        let mut seen_sitting = false;
        for i in 0..(6.7 / DT) as usize {
            let head = path(i as f32 * DT);
            let st = postures.update(&head, &c, crate::config::SitMode::Auto, DT);
            seen_sitting |= st.current == Posture::Sitting;
            let t = s.update(&head, [None, None], &c, &st, DT);
            if let Some(p) = prev {
                let step = t.pelvis.position.distance(p.pelvis.position);
                let turn = t.pelvis.rotation.angle_to(p.pelvis.rotation);
                // 2 cm and ~2° per 11 ms frame.
                assert!(step < 0.02, "pelvis jumped {step} m at frame {i}");
                assert!(turn < 0.035, "pelvis turned {turn} rad at frame {i}");
            }
            prev = Some(t);
        }
        assert!(seen_sitting);
        assert_eq!(postures.state().current, Posture::Standing);
    }

    #[test]
    fn extreme_inputs_stay_finite() {
        let c = cal();
        let mut s = solver();
        let heads = [
            head_at(5.0, 0.0, 0.0),
            head_at(-1.0, 3.0, 0.0),
            Transform::new(
                Vec3::new(0.0, 1.0, 0.0),
                Quat::from_axis_angle(Vec3::RIGHT, PI),
            ),
            Transform::new(
                Vec3::new(0.0, 1.0, 0.0),
                Quat::from_axis_angle(Vec3::BACK, PI),
            ),
        ];
        for posture in Posture::ALL {
            for h in &heads {
                let t = s.update(h, [Some(*h), Some(*h)], &c, &fixed(posture), DT);
                assert!(
                    t.pelvis.is_finite() && t.chest.is_finite(),
                    "{posture:?} {h:?}"
                );
                assert!((t.pelvis.rotation.length() - 1.0).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn deterministic() {
        let c = cal();
        let run = || {
            let mut s = solver();
            let mut out = Vec::new();
            for i in 0..300 {
                let f = i as f32 * 0.02;
                let head = head_at(c.eye_height() - 0.3 * f.sin().abs(), f, -0.2 * f.cos());
                out.push(s.update(&head, [None, None], &c, &standing(), DT));
            }
            out
        };
        assert_eq!(run(), run());
    }
}
