//! The body estimator: input samples in, virtual trackers out.
//!
//! Orchestrates calibration, posture, torso, feet and joint IK, and enforces
//! the stability rules at the output:
//! - a planted foot is published with zero velocity, so runtime extrapolation
//!   cannot make it vibrate;
//! - when the headset is lost the last good body is held (confidence decaying)
//!   for [`HOLD_S`], then the trackers disappear; when tracking returns close
//!   to where it was lost the body carries on (feet stay planted), otherwise
//!   the solvers restart from the new pose instead of chasing it;
//! - a missing controller freezes its elbow relative to the chest instead of
//!   guessing.

use crate::calibration::{Calibration, CalibrationStatus, Calibrator};
use crate::config::{BodyConfig, ConfigError, SitMode, TrackerRole};
use crate::filter::{OneEuroParams, OneEuroQuat, OneEuroVec3};
use crate::gait::{GaitDiagnostics, GaitMode};
use crate::ik::solve_two_bone;
use crate::input::BodyInput;
use crate::locomotion::{hip_joint, Feet, Locomotion};
use crate::lowpose::{
    floor_sit_first, floor_sit_foot, knee_reach_excess, kneeling_leg, LegPose, LowCues, LowPose,
    LowPoseTracker,
};
use crate::lying::{LyingBody, RestingArm};
use crate::math::{angle_diff, smoothstep, Quat, Transform, Vec3};
use crate::pelvis::{Torso, TorsoSolver};
use crate::posture::{Posture, PostureState, PostureTracker};
use crate::seat::SeatCue;

/// How long the last body is held after the headset is lost, seconds.
pub const HOLD_S: f64 = 1.0;
/// Height assumed until the first calibration when none is configured.
pub const DEFAULT_HEIGHT_M: f32 = 1.70;
/// Samples [`BodyEstimator::t_pose`] runs for its filters to settle (2 s).
const T_POSE_SAMPLES: u32 = 180;
/// Velocity limits on published trackers.
const MAX_LINEAR_SPEED: f32 = 6.0;
const MAX_ANGULAR_SPEED: f32 = 12.0;
/// Larger time steps are treated as a gap (no velocity, filters restart).
const MAX_DT_S: f64 = 0.25;
/// After a loss or a gap the body carries on only if the head came back
/// within these limits of its last good pose; otherwise it restarts.
const RESUME_MAX_MOVE_M: f32 = 0.20;
const RESUME_MAX_DROP_M: f32 = 0.15;
const RESUME_MAX_TURN_RAD: f32 = 0.5;
/// Grip pose origin to wrist, in controller space (Quest Touch: the wrist is
/// behind and slightly below the grip centre).
pub(crate) const GRIP_TO_WRIST: Vec3 = Vec3::new(0.0, -0.01, 0.07);
/// Light position smoothing on elbows (damps controller occlusion/re-acquire
/// pops while staying responsive during fast gestures).
const ELBOW_BETA: f32 = 2.0;
/// Maximum elbow/knee tracker speed (m/s) and angular speed (rad/s); prevents
/// 1-frame Quest controller teleports or near-collinear posture transitions
/// from popping the avatar's limbs.
const MAX_ELBOW_SPEED_MPS: f32 = 3.6;
const MAX_ELBOW_TURN_RAD_S: f32 = 12.0;
const MAX_KNEE_SPEED_MPS: f32 = 4.0;
/// The cap while a leg kneels, sits on the floor or changes between those: a
/// folded leg turns small ankle moves into large knee swings.
const LOW_KNEE_SPEED_MPS: f32 = 1.8;
/// After the pose ends that cap holds until the knee has caught up (so it
/// does not jump the rest of the way), at most this long, seconds.
const LOW_KNEE_HOLD_S: f32 = 0.8;
const MAX_KNEE_TURN_RAD_S: f32 = 11.0;
const KNEE_MIN_FLOOR_CLEARANCE_M: f32 = 0.055;
/// Knee pole: share of the foot's own facing (the rest is the pelvis facing),
/// so knees track over the toes instead of the hips.
const KNEE_FOOT_SHARE: f32 = 0.6;
/// Wrist → elbow direction in controller space for the left hand (mirror `x`
/// for the right). Measured on the real Quest 3S recordings (Etapa 6b): with
/// the arm straight the elbow lies on the shoulder→wrist line, and in that
/// frame the line is this axis with a resultant of 0.98 over ~40k samples.
const FOREARM_AXIS_LEFT: Vec3 = Vec3::new(-0.25, 0.95, 0.15);
/// Share of the elbow swivel taken from the controller (the rest is the
/// comfortable anatomical prior: back, out and down).
const ELBOW_SWIVEL_SHARE: f32 = 0.75;
/// The measured swivel fades out between these angles from the prior, so an
/// impossible wrist pose (or a flip across) never drives the elbow.
const ELBOW_SWIVEL_FADE: (f32, f32) = (100.0 * DEG, 150.0 * DEG);
/// A hand at the face (wrist this close to the neck pivot, metres, and in
/// front of it) has the wrist bent: the controller no longer tells where the
/// forearm goes, so the swivel fades out to the prior.
const ELBOW_FACE_DISTANCE_M: (f32, f32) = (0.40, 0.26);
const ELBOW_FACE_FRONT_M: (f32, f32) = (0.0, 0.08);
const DEG: f32 = core::f32::consts::PI / 180.0;
/// A pinned low-pose leg stays put while the hips are over it (a kneeling
/// knee at most this share of the thigh away horizontally — rising off it is
/// the kneel ending, not a reason to move it; a sitting foot within this
/// share range of the leg length); otherwise it slides towards its fresh pose
/// at most at [`LOW_PIN_SLIDE_MPS`], one leg at a time.
const LOW_PIN_KNEE_REACH: f32 = 0.9;
const LOW_PIN_SIT_REACH: (f32, f32) = (0.30, 0.98);
const LOW_PIN_SIT_AHEAD: f32 = 0.25;
const LOW_PIN_SLIDE_MPS: f32 = 0.5;
/// A pinned low-pose foot never stays on the other leg's side of the hips
/// (pelvis midline), which would cross the legs; it slides back faster.
const LOW_PIN_CROSS_M: f32 = 0.0;
const LOW_PIN_UNCROSS_MPS: f32 = 1.5;
/// A pin that slid stays unplanted until it has rested this long (while the
/// other foot is planted), and the other pin waits to slide: hips drifting at the edge of its reach would
/// otherwise flip the flag every other frame.
const LOW_PIN_SETTLE_S: f32 = 0.2;
/// Speed of the stepping foot going under a low pose it still shows through.
const LOW_PIN_SYNC_MPS: f32 = 2.5;
/// Filter on the elbow pole direction (chest space, unit vector): controller
/// rotation noise would otherwise reach the elbow through the swivel.
const ELBOW_POLE_FILTER: OneEuroParams = OneEuroParams {
    min_cutoff: 1.2,
    beta: 1.5,
    d_cutoff: 1.0,
    enabled: true,
};
/// Elbow tracker over the bed, at least, metres.
const ELBOW_OVER_BED_M: f32 = 0.05;
/// Fastest turn of the elbow pole about the shoulder, rad/s: a controller
/// rotation glitch (re-acquire, occlusion) cannot swing the elbow.
const MAX_ELBOW_POLE_TURN_RAD_S: f32 = 6.0;

/// One published virtual tracker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackerPose {
    pub role: TrackerRole,
    pub pose: Transform,
    /// m/s, world space.
    pub linear_velocity: Vec3,
    /// rad/s, world space.
    pub angular_velocity: Vec3,
    /// `1` = fresh estimate, decays to `0` while held after tracking loss.
    pub confidence: f32,
    /// A foot on the ground (velocity is exactly zero).
    pub planted: bool,
}

/// One estimator output.
#[derive(Clone, Debug, PartialEq)]
pub struct BodyFrame {
    pub time_s: f64,
    /// Bumped on every recalibration and configuration change.
    pub revision: u32,
    pub calibrated: bool,
    pub posture: PostureState,
    /// Only the roles of the configured tracker set, in role id order.
    pub trackers: Vec<TrackerPose>,
    /// `true` while holding the last body after tracking loss.
    pub held: bool,
}

impl BodyFrame {
    pub fn tracker(&self, role: TrackerRole) -> Option<&TrackerPose> {
        self.trackers.iter().find(|t| t.role == role)
    }

    /// Project a solved frame into avatar metres about the fixed calibration
    /// origin on the floor. Use the same transform for head and controllers.
    /// The SteamVR driver publishes physical metres and leaves this conversion
    /// to the game. Never apply both conversions.
    pub fn for_avatar(&self, cal: &Calibration, height_m: f32) -> Option<Self> {
        let user = cal.proportions.height;
        if !(0.80..=2.20).contains(&height_m) || !user.is_finite() || user <= 0.0 {
            return None;
        }
        let origin = cal.head_position.horizontal() + Vec3::UP * cal.floor_y;
        let scale = height_m / user;
        if !origin.is_finite() || !scale.is_finite() {
            return None;
        }
        let mut frame = self.clone();
        for tracker in &mut frame.trackers {
            tracker.pose.position = origin + (tracker.pose.position - origin) * scale;
            tracker.linear_velocity = tracker.linear_velocity * scale;
        }
        Some(frame)
    }
}

/// Result of [`BodyEstimator::update`].
#[derive(Clone, Debug, PartialEq)]
pub struct BodyUpdate {
    /// `None` once the trackers should be reported disconnected.
    pub frame: Option<BodyFrame>,
    /// Set while a calibration is running and on the update that ends it.
    pub calibration: Option<CalibrationStatus>,
}

/// Every solved joint of one update, before selection by tracker set.
#[derive(Clone, Copy, Debug)]
struct Solved {
    torso: Torso,
    feet: Feet,
    knees: [Transform; 2],
    elbows: [Option<Transform>; 2],
}

/// Full-body estimator. Deterministic: the same input sequence always gives
/// the same output sequence.
#[derive(Clone, Debug)]
pub struct BodyEstimator {
    config: BodyConfig,
    calibration: Calibration,
    calibrated: bool,
    calibrator: Option<Calibrator>,
    revision: u32,
    posture: PostureTracker,
    torso: TorsoSolver,
    locomotion: Locomotion,
    gait_mode: GaitMode,
    /// Squat / kneeling / floor sit inside the crouching posture.
    low: LowPoseTracker,
    /// Legs leaving the floor sit whose foot already steps again.
    low_released: [bool; 2],
    /// Time left on the low-pose knee speed cap, per leg.
    low_knee_s: [f32; 2],
    /// Low-pose legs pinned to the world once fully in: ankle, kneeling knee.
    low_pins: [Option<(Transform, Option<Vec3>)>; 2],
    /// Pin that slid last and how long it has rested, until settled.
    low_slid: Option<(usize, f32)>,
    /// Previous knee bend directions and poses for continuity across transitions.
    prev_knee_bend: [Option<Vec3>; 2],
    /// Pelvis position and stance facing of the previous update.
    last_hips: Option<(Vec3, Vec3)>,
    last_knee_pos: [Option<Vec3>; 2],
    last_knee_rot: [Option<Quat>; 2],
    /// Light smoothing filters and slew-rate state on solved elbow poses.
    elbow_pos: [OneEuroVec3; 2],
    elbow_rot: [OneEuroQuat; 2],
    last_elbow_pos: [Option<Vec3>; 2],
    last_elbow_rot: [Option<Quat>; 2],
    /// Elbows in chest space, kept while a controller is lost.
    elbow_in_chest: [Option<Transform>; 2],
    /// Smoothed elbow pole directions, chest space.
    elbow_pole: [OneEuroVec3; 2],
    last_elbow_pole: [Option<Vec3>; 2],
    last_time: Option<f64>,
    last_frame: Option<BodyFrame>,
    /// Head of the last solved frame.
    last_head: Option<Transform>,
    lost_since: Option<f64>,
    needs_reset: bool,
}

impl BodyEstimator {
    /// Validated configuration; until calibrated, the configured height (or
    /// [`DEFAULT_HEIGHT_M`]) and the first head yaw are assumed.
    pub fn new(config: BodyConfig) -> Result<Self, ConfigError> {
        config.validate()?;
        let height = config.user_height_m.unwrap_or(DEFAULT_HEIGHT_M);
        let mut calibration = Calibration::assumed(height, config.floor_y, 0.0);
        calibration.proportions =
            crate::skeleton::BodyProportions::for_user(height, &config.proportions);
        let elbow_params = elbow_filter_params(config.smoothing);
        Ok(Self {
            config,
            calibration,
            calibrated: false,
            calibrator: None,
            revision: 1,
            posture: PostureTracker::new(),
            torso: TorsoSolver::new(&config),
            locomotion: Locomotion::new(),
            gait_mode: GaitMode::Original,
            low: LowPoseTracker::new(),
            low_released: [false; 2],
            low_knee_s: [0.0; 2],
            low_pins: [None; 2],
            low_slid: None,
            prev_knee_bend: [None; 2],
            last_hips: None,
            last_knee_pos: [None; 2],
            last_knee_rot: [None; 2],
            elbow_pos: [
                OneEuroVec3::new(elbow_params),
                OneEuroVec3::new(elbow_params),
            ],
            elbow_rot: [
                OneEuroQuat::new(elbow_params),
                OneEuroQuat::new(elbow_params),
            ],
            last_elbow_pos: [None; 2],
            last_elbow_rot: [None; 2],
            elbow_in_chest: [None; 2],
            elbow_pole: [OneEuroVec3::new(ELBOW_POLE_FILTER); 2],
            last_elbow_pole: [None; 2],
            last_time: None,
            last_frame: None,
            last_head: None,
            lost_since: None,
            needs_reset: true,
        })
    }

    pub fn config(&self) -> &BodyConfig {
        &self.config
    }

    pub fn calibration(&self) -> Option<&Calibration> {
        self.calibrated.then_some(&self.calibration)
    }

    pub fn revision(&self) -> u32 {
        self.revision
    }

    pub fn is_calibrating(&self) -> bool {
        self.calibrator.is_some()
    }

    /// Steps completed so far (diagnostics).
    pub fn steps_taken(&self) -> u64 {
        self.locomotion.steps_taken()
    }

    pub fn gait_mode(&self) -> GaitMode {
        self.gait_mode
    }

    /// Select before the first sample. A live change starts a fresh pose.
    pub fn set_gait_mode(&mut self, mode: GaitMode) {
        if self.gait_mode != mode {
            self.gait_mode = mode;
            if self.last_time.is_some() {
                self.reset_pose();
            }
        }
    }

    pub fn gait_diagnostics(&self) -> GaitDiagnostics {
        self.locomotion.diagnostics
    }

    /// Applies new settings live. A height change rescales the body at once;
    /// other changes keep all state.
    pub fn set_config(&mut self, config: BodyConfig) -> Result<(), ConfigError> {
        config.validate()?;
        if config == self.config {
            return Ok(());
        }
        let height_changed =
            config.user_height_m != self.config.user_height_m && config.user_height_m.is_some();
        if height_changed || config.proportions != self.config.proportions {
            let height = config
                .user_height_m
                .unwrap_or(self.calibration.proportions.height);
            self.calibration = Calibration {
                proportions: crate::skeleton::BodyProportions::for_user(
                    height,
                    &config.proportions,
                ),
                ..self.calibration
            };
            self.needs_reset = true;
        }
        // Only a new floor moves it: one measured live stays meanwhile, and
        // storing that one does not restart the pose.
        if config.floor_y != self.config.floor_y && config.floor_y != self.floor_y() {
            self.set_floor_y(config.floor_y);
        }
        self.torso.set_config(&config);
        let elbow_params = elbow_filter_params(config.smoothing);
        for f in &mut self.elbow_pos {
            f.params = elbow_params;
        }
        for f in &mut self.elbow_rot {
            f.params = elbow_params;
        }
        self.config = config;
        self.bump_revision();
        Ok(())
    }

    /// Starts "stand straight, look ahead"; progress arrives in
    /// [`BodyUpdate::calibration`]. Restarts a running calibration.
    pub fn start_calibration(&mut self) {
        // On the bed the eye height says nothing about the user: only what is
        // already known does.
        let known =
            (self.config.seated && self.calibrated).then_some(self.calibration.proportions.height);
        self.calibrator = Some(Calibrator::new(
            self.calibration.floor_y,
            self.config.user_height_m.or(known),
        ));
    }

    pub fn cancel_calibration(&mut self) {
        self.calibrator = None;
    }

    /// Installs a calibration (e.g. restored from disk).
    pub fn set_calibration(&mut self, calibration: Calibration) {
        let mut calibration = calibration;
        calibration.proportions = crate::skeleton::BodyProportions::for_user(
            calibration.proportions.height,
            &self.config.proportions,
        );
        self.calibration = calibration;
        self.calibrated = true;
        self.needs_reset = true;
        self.bump_revision();
    }

    /// Restarts posture, torso and feet from the next head sample ("reset
    /// feet"): the feet land under the body at once instead of stepping there.
    pub fn reset_pose(&mut self) {
        self.needs_reset = true;
        self.bump_revision();
    }

    /// Moves the tracking floor (e.g. from a controller held on the ground).
    pub fn set_floor_y(&mut self, floor_y: f32) {
        if !floor_y.is_finite() || floor_y == self.calibration.floor_y {
            return;
        }
        self.calibration.floor_y = floor_y;
        self.needs_reset = true;
        self.bump_revision();
    }

    /// Calibrated or, until then, assumed.
    pub fn proportions(&self) -> &crate::BodyProportions {
        &self.calibration.proportions
    }

    pub fn floor_y(&self) -> f32 {
        self.calibration.floor_y
    }

    fn bump_revision(&mut self) {
        self.revision = self.revision.wrapping_add(1).max(1);
    }

    /// Where this estimator puts the trackers of a user in a perfect T-pose:
    /// upright, looking ahead, legs straight, arms out level.
    ///
    /// The poses are relative to the eyes: eye midpoint at the origin, facing
    /// -Z. They come from running the estimator itself on an ideal T-pose, so
    /// a game that binds its avatar to them gets the offsets of the neutral
    /// standing body, whatever the real user is doing meanwhile.
    pub fn t_pose(&self) -> Vec<TrackerPose> {
        let config = BodyConfig {
            sit_mode: SitMode::ForceStanding,
            seated: false,
            ..self.config
        };
        let Ok(mut est) = Self::new(config) else {
            return Vec::new();
        };
        let p = self.calibration.proportions;
        est.calibration = Calibration {
            proportions: p,
            floor_y: -p.eye_height,
            reference_yaw: 0.0,
            head_position: Vec3::ZERO,
        };
        est.calibrated = true;
        let hand = |side: f32| {
            // The forearm runs from the wrist back towards the shoulder.
            let axis = Vec3::new(
                FOREARM_AXIS_LEFT.x * -side,
                FOREARM_AXIS_LEFT.y,
                FOREARM_AXIS_LEFT.z,
            );
            let rotation =
                Quat::from_rotation_arc(axis.normalize_or(Vec3::UP), Vec3::new(-side, 0.0, 0.0));
            let neck_base = p.eye_to_c1 - Vec3::UP * p.neck_length;
            let wrist = neck_base - Vec3::UP * p.shoulder_drop
                + Vec3::new(side * (p.shoulder_half_width + p.arm_length()), 0.0, 0.0);
            Transform::new(wrist - rotation.rotate(GRIP_TO_WRIST), rotation)
        };
        let mut trackers = Vec::new();
        for i in 0..T_POSE_SAMPLES {
            let update = est.update(&BodyInput {
                time_s: f64::from(i) / 90.0,
                head: Some(Transform::IDENTITY),
                left_hand: Some(hand(-1.0)),
                right_hand: Some(hand(1.0)),
            });
            if let Some(frame) = update.frame {
                trackers = frame.trackers;
            }
        }
        for t in &mut trackers {
            t.linear_velocity = Vec3::ZERO;
            t.angular_velocity = Vec3::ZERO;
        }
        trackers
    }

    pub fn update(&mut self, input: &BodyInput) -> BodyUpdate {
        self.update_with_motion(
            input,
            crate::MotionHints {
                head_velocity: None,
                tracked_hands: [true; 2],
            },
        )
    }

    /// Update with optional device motion measured at the same pose time.
    pub fn update_with_motion(
        &mut self,
        input: &BodyInput,
        motion: crate::MotionHints,
    ) -> BodyUpdate {
        if !input.time_s.is_finite() {
            return BodyUpdate {
                frame: self.last_frame.clone(),
                calibration: None,
            };
        }
        let input = input.sanitized();
        let dynamic = self.gait_mode != GaitMode::Original;
        if dynamic && self.last_time.is_some_and(|t| input.time_s <= t) {
            // Never differentiate across a clock restart or learn from duplicates.
            if self.last_time == Some(input.time_s) {
                return BodyUpdate {
                    frame: self.last_frame.clone(),
                    calibration: None,
                };
            }
            self.reset_pose();
            self.last_time = None;
        }
        let calibration = self.run_calibration(&input);

        let dt = match self.last_time {
            Some(prev) if input.time_s > prev => input.time_s - prev,
            Some(_) => 0.0,
            None => 0.0,
        };
        let gap = dt > MAX_DT_S;
        if self.last_time.is_none_or(|prev| input.time_s > prev) {
            self.last_time = Some(input.time_s);
        }

        let Some(head) = input.head else {
            if dynamic {
                self.locomotion.interrupt_gait();
            }
            return BodyUpdate {
                frame: self.hold(input.time_s),
                calibration,
            };
        };
        // A loss or a gap restarts filters (no velocity across it); the body
        // itself only restarts when the head did not come back close by.
        let interrupted = self.lost_since.take().is_some() || gap;
        let jumped = dynamic
            && self.last_head.is_some_and(|last| {
                head.position.distance(last.position)
                    > self.calibration.proportions.leg_length().max(0.45) + 5.0 * dt as f32
            });
        if jumped || (interrupted && !self.resumes_close(&head)) {
            self.needs_reset = true;
            self.bump_revision();
        }
        let restart = self.needs_reset;
        if restart {
            self.reset_solvers(&head);
        } else if dynamic && interrupted {
            self.locomotion.interrupt_gait();
        }
        self.last_head = Some(head);
        let dt = if interrupted || (dynamic && restart) {
            0.0
        } else {
            dt as f32
        };

        // Kneeling or sitting on the floor, there is no chair: getting up
        // from the floor (head rising while still behind) is not sitting
        // down. Lying is still detected.
        let sit_mode = match self.config.sit_mode {
            SitMode::Auto if self.low.pose().amount() > 0.0 => SitMode::ForceStanding,
            mode => mode,
        };
        self.posture.set_hips(self.last_hips);
        let bed = self.config.seated.then(|| self.torso.is_face_down());
        self.posture.set_bed(bed);
        // On a bed the feet are up there too: sitting is told by height.
        let seat = if self.config.seated {
            SeatCue::default()
        } else {
            self.torso.seat()
        };
        self.posture.set_seat(seat);
        let was_lying = self.posture.state().current == Posture::Lying;
        let posture = self.posture.update(&head, &self.calibration, sit_mode, dt);
        if was_lying && bed.is_some() && posture.current == Posture::Crouching {
            // Sitting up in bed: the legs go straight to where they lie
            // sitting, with the cross-fade out of lying.
            self.low.start_seated(posture.height_ratio);
        }
        let hands = [input.left_hand, input.right_hand];
        let support = self.locomotion.support();
        let crouch_w = posture.weight(Posture::Crouching);
        self.torso.set_support(support);
        self.torso.dynamic_gait = dynamic;
        let previous_low = self.low.pose();
        self.torso.set_low_pose(
            previous_low.kneel() * crouch_w,
            previous_low.floor_sit() * crouch_w,
        );
        let mut torso = self
            .torso
            .update(&head, hands, &self.calibration, &posture, dt);
        let low = self.update_low_pose(&torso, &posture, support.map(|s| s.feet), dt);
        // Getting up from the floor sit, a foot that was fully in it stands
        // where the stepping foot is: it may step while the pose fades.
        for i in 0..2 {
            let leg = low.legs[i];
            self.low_released[i] = leg.weight > 0.0
                && (self.low_released[i] || (low.getting_up && previous_low.legs[i].weight >= 1.0));
        }
        let held = (0..2).any(|i| low.legs[i].weight > 0.0 && !self.low_released[i]);
        let to_seat = self.torso.seat().feet_still && low.amount() <= 0.0;
        self.locomotion.set_hold(held || to_seat);
        self.locomotion.prepare_gait(
            self.gait_mode,
            hands.map(|hand| hand.map(|h| h.position)),
            self.calibrator.is_some(),
            (self.gait_mode == GaitMode::Hybrid).then_some((head, motion)),
        );
        let mut feet = self.locomotion.update(
            &torso,
            &posture,
            &self.calibration,
            self.config.step_length_scale,
            dt,
        );
        let knee_targets = self.pose_low_legs(&torso, low, crouch_w, &mut feet, dt);
        self.locomotion
            .finish_gait(&mut torso, &feet, &self.calibration, dt);
        self.last_hips = Some((torso.pelvis.position, Vec3::from_yaw(torso.stance_yaw)));
        let knees = self.solve_knees(&torso, &posture, &feet, knee_targets, dt);
        let elbows = self.solve_elbows(&torso, hands, posture.weight(Posture::Lying), dt);
        let solved = Solved {
            torso,
            feet,
            knees,
            elbows,
        };
        let frame = self.publish(input.time_s, dt, posture, &solved);
        self.last_frame = Some(frame.clone());
        BodyUpdate {
            frame: Some(frame),
            calibration,
        }
    }

    fn run_calibration(&mut self, input: &BodyInput) -> Option<CalibrationStatus> {
        let calibrator = self.calibrator.as_mut()?;
        let status = calibrator.push(input);
        match status {
            CalibrationStatus::Collecting { .. } => {}
            CalibrationStatus::Done(cal) => {
                self.calibrator = None;
                self.set_calibration(cal);
            }
            CalibrationStatus::Failed(_) => self.calibrator = None,
        }
        Some(status)
    }

    fn reset_solvers(&mut self, head: &Transform) {
        let eye = self.calibration.eye_height().max(0.5);
        let ratio = (head.position.y - self.calibration.floor_y) / eye;
        let initial_posture = match self.config.sit_mode {
            crate::config::SitMode::ForceSitting => Posture::Sitting,
            crate::config::SitMode::ForceStanding => {
                if ratio < 0.85 {
                    Posture::Crouching
                } else {
                    Posture::Standing
                }
            }
            crate::config::SitMode::Auto => {
                if ratio < 0.50 && head.rotation.up().y < 0.5 {
                    Posture::Lying
                } else if ratio < 0.85 {
                    Posture::Crouching
                } else {
                    Posture::Standing
                }
            }
        };
        self.posture.reset(initial_posture);
        self.torso.reset(head.rotation.robust_yaw());
        self.locomotion.reset();
        self.low.reset();
        if self.config.seated && initial_posture == Posture::Crouching {
            self.low.start_seated(ratio);
        }
        self.low_released = [false; 2];
        self.low_knee_s = [0.0; 2];
        self.low_pins = [None; 2];
        self.low_slid = None;
        self.prev_knee_bend = [None; 2];
        self.last_hips = None;
        self.last_knee_pos = [None; 2];
        self.last_knee_rot = [None; 2];
        for f in &mut self.elbow_pos {
            f.reset();
        }
        for f in &mut self.elbow_rot {
            f.reset();
        }
        self.last_elbow_pos = [None; 2];
        self.last_elbow_rot = [None; 2];
        self.elbow_in_chest = [None; 2];
        for f in &mut self.elbow_pole {
            f.reset();
        }
        self.last_elbow_pole = [None; 2];
        self.needs_reset = false;
    }

    /// `true` when `head` is close enough to the last solved head (and that
    /// body is still held) for the body to carry on after an interruption.
    fn resumes_close(&self, head: &Transform) -> bool {
        let (Some(_), Some(last)) = (&self.last_frame, &self.last_head) else {
            return false;
        };
        let d = head.position - last.position;
        let turn = angle_diff(head.rotation.robust_yaw(), last.rotation.robust_yaw());
        Vec3::new(d.x, 0.0, d.z).length() <= RESUME_MAX_MOVE_M
            && d.y.abs() <= RESUME_MAX_DROP_M
            && turn.abs() <= RESUME_MAX_TURN_RAD
    }

    fn hold(&mut self, now: f64) -> Option<BodyFrame> {
        // Count from the last good sample, not from the first lost one.
        let last_good = self.last_frame.as_ref().map_or(now, |f| f.time_s);
        let since = *self.lost_since.get_or_insert(last_good);
        let held_for = now - since;
        if held_for > HOLD_S {
            self.last_frame = None;
            return None;
        }
        let mut frame = self.last_frame.clone()?;
        let confidence = (1.0 - held_for / HOLD_S).clamp(0.0, 1.0) as f32;
        frame.time_s = now;
        frame.held = true;
        for t in &mut frame.trackers {
            t.linear_velocity = Vec3::ZERO;
            t.angular_velocity = Vec3::ZERO;
            t.confidence = t.confidence.min(confidence);
        }
        Some(frame)
    }

    /// Runs the low sub-state rules on this update's torso and the previous
    /// feet.
    fn update_low_pose(
        &mut self,
        torso: &Torso,
        posture: &PostureState,
        feet: Option<[Vec3; 2]>,
        dt: f32,
    ) -> LowPose {
        let p = &self.calibration.proportions;
        let fwd = Vec3::from_yaw(torso.stance_yaw);
        let (head_behind_feet, stagger) = feet.map_or((0.0, 0.0), |f| {
            let mid = ((f[0] + f[1]) * 0.5).horizontal();
            (
                -(torso.c1.horizontal() - mid).dot(fwd),
                (f[0] - f[1]).horizontal().dot(fwd),
            )
        });
        // Going into the floor sit one foot at a time, the first one must not
        // end up past the one still in place (the body may have turned).
        let floor_sit_first = feet.and_then(|f| {
            let across = torso
                .pelvis
                .rotation
                .right()
                .horizontal()
                .normalize_or(fwd.cross(Vec3::UP));
            let to = [0, 1].map(|i| {
                let side = if i == 0 { -1.0 } else { 1.0 };
                let hip = hip_joint(torso, &self.calibration, i);
                floor_sit_foot(hip, fwd, side, self.calibration.floor_y, p).position
            });
            floor_sit_first(to, f, across)
        });
        let cues = LowCues {
            seated: self.config.seated,
            floor_sit_first,
            crouching: posture.current == Posture::Crouching,
            height_ratio: posture.height_ratio,
            // The feet may have stepped back under a head going back; how far
            // it went back since upright tells the same thing.
            head_behind_feet: head_behind_feet.max(posture.back_travel),
            stagger,
            weight_right: torso.weight_right,
            knee_reach_excess: knee_reach_excess(
                torso.pelvis.position,
                self.calibration.floor_y,
                p,
            ),
            scale: p.height / DEFAULT_HEIGHT_M,
        };
        self.low.update(&cues, dt)
    }

    /// Poses kneeling and floor-sitting legs over the stepping feet (weights
    /// scaled by the crouching weight `crouch_w`); returns the kneeling knee
    /// targets with their weights.
    ///
    /// A leg fully in its low pose is pinned to the world (the hips move over
    /// it) and published planted; it slides after the hips only once they are
    /// far from it.
    fn pose_low_legs(
        &mut self,
        torso: &Torso,
        low: LowPose,
        crouch_w: f32,
        feet: &mut Feet,
        dt: f32,
    ) -> [Option<(Vec3, f32)>; 2] {
        let mut knees = [None; 2];
        let p = self.calibration.proportions;
        let floor_y = self.calibration.floor_y;
        let facing = Vec3::from_yaw(torso.stance_yaw);
        let across = torso
            .pelvis
            .rotation
            .right()
            .horizontal()
            .normalize_or(facing.cross(Vec3::UP));
        // A pinned foot slides only while the other leg is not moving.
        let changing = low.legs.iter().any(|l| l.moving);
        let mut any_sliding = false;
        self.low_slid = self
            .low_slid
            .map(|(i, rested)| (i, rested + dt))
            .filter(|&(_, rested)| rested < LOW_PIN_SETTLE_S);
        for (i, foot) in feet.iter_mut().enumerate() {
            let leg = low.legs[i];
            let (Some(kind), true) = (leg.pose, leg.weight > 0.0) else {
                self.low_pins[i] = None;
                continue;
            };
            let side = if i == 0 { -1.0 } else { 1.0 };
            let hip = hip_joint(torso, &self.calibration, i);
            let fresh = match kind {
                LegPose::Kneel => {
                    let (knee, ankle) = kneeling_leg(hip, facing, floor_y, &p);
                    (ankle, Some(knee))
                }
                LegPose::FloorSit => (floor_sit_foot(hip, facing, side, floor_y, &p), None),
            };
            if leg.weight >= 1.0 && self.low_pins[i].is_none() {
                self.low_pins[i] = Some(fresh);
            }
            let mut sliding = false;
            let turn = self.low_slid.is_none_or(|(slid, _)| slid == i);
            if let (Some(pin), false) = (self.low_pins[i].as_mut(), self.low_released[i]) {
                let reachable = match pin.1 {
                    Some(knee) => {
                        (hip - knee).horizontal().length() <= p.thigh * LOW_PIN_KNEE_REACH
                    }
                    None => {
                        // Within reach, and in front of the hips.
                        let to_foot = pin.0.position - hip;
                        let d = to_foot.length() / p.leg_length();
                        (LOW_PIN_SIT_REACH.0..=LOW_PIN_SIT_REACH.1).contains(&d)
                            && to_foot.horizontal().dot(facing)
                                >= LOW_PIN_SIT_AHEAD * p.leg_length()
                    }
                };
                let own_side =
                    (pin.0.position - torso.pelvis.position).dot(across) * side >= LOW_PIN_CROSS_M;
                let reachable = reachable && own_side;
                let gap = fresh.0.position - pin.0.position;
                if !reachable && !changing && !leg.leaving && !any_sliding && turn && dt > 0.0 {
                    let speed = if own_side {
                        LOW_PIN_SLIDE_MPS
                    } else {
                        LOW_PIN_UNCROSS_MPS
                    };
                    let push = gap.length().min(speed * dt);
                    let shift = gap.normalize_or(Vec3::ZERO) * push;
                    pin.0.position += shift;
                    pin.1 = pin.1.map(|k| k + shift);
                    sliding = true;
                    any_sliding = true;
                    self.low_slid = Some((i, 0.0));
                }
            }
            let (ankle, knee) = self.low_pins[i].unwrap_or(fresh);
            let w = leg.weight * crouch_w;
            if self.low_released[i] {
                // Only the heel-down turn fades; the position (and whether
                // it is planted) is the stepping foot's.
                foot.transform.rotation = foot.transform.rotation.slerp(ankle.rotation, w);
                continue;
            }
            foot.transform = blend(&foot.transform, &ankle, w);
            foot.planted = w >= 1.0 && !leg.moving && !sliding;
            if let Some(knee) = knee {
                knees[i] = Some((knee, w));
            }
            if leg.weight >= 1.0 {
                // The stepping foot underneath goes where the leg is: at once
                // while the low pose covers it whole, gradually while a
                // posture cross-fade still shows it (it would jump).
                let reach = if w >= 1.0 {
                    f32::INFINITY
                } else {
                    LOW_PIN_SYNC_MPS * dt
                };
                self.locomotion
                    .pin_foot(i, &ankle, floor_y + p.ankle_height, reach);
            }
        }
        // Still settling, as long as that leaves the other foot to stand on.
        if let Some((i, _)) = self.low_slid {
            if feet[1 - i].planted {
                feet[i].planted = false;
            }
        }
        self.low.set_blocked(any_sliding);
        knees
    }

    fn solve_knees(
        &mut self,
        torso: &Torso,
        posture: &PostureState,
        feet: &Feet,
        knee_targets: [Option<(Vec3, f32)>; 2],
        dt: f32,
    ) -> [Transform; 2] {
        let p = &self.calibration.proportions;
        let scale = p.height / DEFAULT_HEIGHT_M;
        let fwd_h = torso
            .pelvis
            .rotation
            .forward()
            .horizontal()
            .normalize_or(Vec3::from_yaw(torso.yaw));
        let right = torso.pelvis.rotation.right();
        let lying = posture.weight(Posture::Lying);
        let foot_share = KNEE_FOOT_SHARE * (1.0 - lying);
        let floor_min_y = self.calibration.floor_y + KNEE_MIN_FLOOR_CLEARANCE_M * scale;
        [0, 1].map(|i| {
            let side = if i == 0 { -1.0 } else { 1.0 };
            let hip = hip_joint(torso, &self.calibration, i);
            let ankle = feet[i].transform.position;
            // Always bias knees forward (horizontally) and world-UP, with subtle
            // 6% outward alignment (avoids spider splay AND prevents the pole
            // from dipping underground during deep crouches or flipping during
            // Crouching -> Lying).
            // Knees go over the toes: mostly the foot's facing, some pelvis.
            let foot_fwd = feet[i]
                .transform
                .rotation
                .forward()
                .horizontal()
                .normalize_or(fwd_h);
            let knee_fwd = fwd_h.lerp(foot_fwd, foot_share).normalize_or(fwd_h);
            // Lying they bend to where the hips face (sitting up, the pelvis
            // itself faces along the legs).
            let upright = knee_fwd + Vec3::UP * 0.75;
            let bed = LyingBody {
                hips: [hip; 2],
                axis: torso.lying_axis,
                rolls: torso.rolls,
                floor_y: self.calibration.floor_y,
                p,
            };
            let mut pole_dir = (upright.lerp(bed.knee_facing(i), lying) + right * (side * 0.06))
                .normalize_or(Vec3::UP);
            // Kneeling: the thigh points at the knee resting on the floor.
            let kneel = knee_targets[i].map(|(knee, w)| {
                let to_knee = (knee - hip).normalize_or(pole_dir);
                pole_dir = pole_dir.lerp(to_knee, w).normalize_or(to_knee);
                (hip + to_knee * p.thigh, w)
            });
            let mut leg = solve_two_bone(hip, ankle, p.thigh, p.shin, hip + pole_dir);
            if let Some(prev) = self.prev_knee_bend[i] {
                if leg.bend.dot(prev) < 0.0 {
                    pole_dir = (pole_dir + prev * 1.5).normalize_or(prev);
                    leg = solve_two_bone(hip, ankle, p.thigh, p.shin, hip + pole_dir);
                }
            }
            self.prev_knee_bend[i] = Some(leg.bend);
            let mut mid = leg.mid;
            if let Some((rest, w)) = kneel {
                // Sitting on the heels the ankle is right at the hip: the two
                // bones no longer say which way the knee goes (a few
                // centimetres swing it from the floor to hip height), so the
                // thigh alone places it.
                mid = mid.lerp(rest, w);
            }
            // A leg folded so far that the bones point under the floor slides
            // its knee along it: as touchy as the low poses.
            let sunk = mid.y < floor_min_y;
            if sunk {
                mid.y = floor_min_y;
            }
            if let (Some(prev), true) = (self.last_knee_pos[i], dt > 0.0) {
                let folded = sunk || self.low.pose().legs[i].pose.is_some();
                self.low_knee_s[i] = if folded {
                    LOW_KNEE_HOLD_S
                } else {
                    self.low_knee_s[i] - dt
                };
                let speed = if self.low_knee_s[i] > 0.0 {
                    LOW_KNEE_SPEED_MPS
                } else {
                    MAX_KNEE_SPEED_MPS
                };
                if !folded && (mid - prev).length() <= speed * dt {
                    self.low_knee_s[i] = 0.0;
                }
                mid = prev + (mid - prev).clamp_length(speed * dt);
            }
            self.last_knee_pos[i] = Some(mid);
            let dir = (ankle - hip).normalize_or(Vec3::DOWN);
            let along = (hip - mid).normalize_or(Vec3::UP);
            let hinge_right = dir.cross(leg.bend).normalize_or(right);
            let knee_facing = along.cross(hinge_right).normalize_or(leg.bend);
            let raw_rot = Quat::from_up_forward(along, knee_facing, hinge_right);
            let rot = if let (Some(prev), true) = (self.last_knee_rot[i], dt > 0.0) {
                let ang = prev.angle_to(raw_rot);
                let max_ang = MAX_KNEE_TURN_RAD_S * dt;
                if ang > max_ang && ang > 1.0e-5 {
                    prev.slerp(raw_rot, (max_ang / ang).clamp(0.0, 1.0))
                } else {
                    raw_rot
                }
            } else {
                raw_rot
            };
            self.last_knee_rot[i] = Some(rot);
            Transform::new(mid, rot)
        })
    }

    fn solve_elbows(
        &mut self,
        torso: &Torso,
        hands: [Option<Transform>; 2],
        lying: f32,
        dt: f32,
    ) -> [Option<Transform>; 2] {
        let p = &self.calibration.proportions;
        let chest = torso.chest;
        let right = chest.rotation.right();
        let back = -chest.rotation.forward();
        let up = chest.rotation.up();
        let mut out = [None; 2];
        for (i, hand) in hands.iter().enumerate() {
            let side = if i == 0 { -1.0 } else { 1.0 };
            let shoulder =
                torso.neck_base + right * (side * p.shoulder_half_width) - up * p.shoulder_drop;
            out[i] = match hand {
                Some(hand) => {
                    let wrist = hand.transform_point(GRIP_TO_WRIST);
                    // Prior: elbows back, outward and slightly down — keeps the pole well
                    // away from hanging/back-swinging arms so it never flips 180°.
                    let prior = back * 0.85 + right * (side * 0.65) - up * 0.35;
                    let forearm = hand.rotation.rotate(Vec3::new(
                        FOREARM_AXIS_LEFT.x * -side,
                        FOREARM_AXIS_LEFT.y,
                        FOREARM_AXIS_LEFT.z,
                    ));
                    let to_wrist = wrist - torso.c1;
                    let at_face = smoothstep(
                        (to_wrist.length() - ELBOW_FACE_DISTANCE_M.0)
                            / (ELBOW_FACE_DISTANCE_M.1 - ELBOW_FACE_DISTANCE_M.0),
                    ) * smoothstep(
                        (to_wrist.dot(-back) - ELBOW_FACE_FRONT_M.0)
                            / (ELBOW_FACE_FRONT_M.1 - ELBOW_FACE_FRONT_M.0),
                    );
                    let pole_dir = elbow_swivel(
                        shoulder,
                        wrist,
                        prior,
                        forearm,
                        p.forearm,
                        up,
                        1.0 - at_face,
                    );
                    // Lying the wrists hang loose, so the controllers no
                    // longer tell the elbows; the body and the bed do.
                    let pole_dir = if lying > 0.0 {
                        let rest = RestingArm {
                            shoulder,
                            wrist,
                            chest: &chest,
                            spine: [torso.pelvis.position, torso.neck_base],
                            side,
                            rolls: torso.rolls,
                            bed: self.calibration.floor_y + ELBOW_OVER_BED_M,
                            last: self.last_elbow_pole[i],
                            p,
                        };
                        pole_dir.lerp(rest.elbow(), lying).normalize_or(pole_dir)
                    } else {
                        pole_dir
                    };
                    let local = chest.rotation.conjugate().rotate(pole_dir);
                    let local = match (self.last_elbow_pole[i], dt > 0.0) {
                        (Some(prev), true) => slew_dir(prev, local, MAX_ELBOW_POLE_TURN_RAD_S * dt),
                        _ => local,
                    };
                    self.last_elbow_pole[i] = Some(local);
                    let local = self.elbow_pole[i].update(local, dt);
                    let pole = shoulder + chest.rotation.rotate(local).normalize_or(pole_dir);
                    let arm = solve_two_bone(shoulder, wrist, p.upper_arm, p.forearm, pole);
                    let target = if let (Some(prev), true) = (self.last_elbow_pos[i], dt > 0.0) {
                        prev + (arm.mid - prev).clamp_length(MAX_ELBOW_SPEED_MPS * dt)
                    } else {
                        arm.mid
                    };
                    let smooth_mid = self.elbow_pos[i].update(target, dt);
                    self.last_elbow_pos[i] = Some(smooth_mid);
                    let dir = (wrist - shoulder).normalize_or(Vec3::DOWN);
                    let along = (shoulder - smooth_mid).normalize_or(Vec3::UP);
                    let hinge_right = dir.cross(arm.bend).normalize_or(right);
                    let elbow_facing = along.cross(hinge_right).normalize_or(arm.bend);
                    let raw_rot = Quat::from_up_forward(along, elbow_facing, hinge_right);
                    let rot_target = if let (Some(prev), true) = (self.last_elbow_rot[i], dt > 0.0)
                    {
                        let ang = prev.angle_to(raw_rot);
                        let max_ang = MAX_ELBOW_TURN_RAD_S * dt;
                        if ang > max_ang && ang > 1.0e-5 {
                            prev.slerp(raw_rot, (max_ang / ang).clamp(0.0, 1.0))
                        } else {
                            raw_rot
                        }
                    } else {
                        raw_rot
                    };
                    let smooth_rot = self.elbow_rot[i].update(rot_target, dt);
                    self.last_elbow_rot[i] = Some(smooth_rot);
                    let elbow = Transform::new(smooth_mid, smooth_rot);
                    self.elbow_in_chest[i] = Some(chest.inverse() * elbow);
                    Some(elbow)
                }
                None => self.elbow_in_chest[i].map(|local| {
                    self.elbow_pole[i].reset();
                    self.last_elbow_pole[i] = None;
                    let frozen = chest * local;
                    self.elbow_pos[i].reset();
                    self.elbow_rot[i].reset();
                    let _ = self.elbow_pos[i].update(frozen.position, 0.0);
                    let _ = self.elbow_rot[i].update(frozen.rotation, 0.0);
                    self.last_elbow_pos[i] = Some(frozen.position);
                    self.last_elbow_rot[i] = Some(frozen.rotation);
                    frozen
                }),
            };
        }
        out
    }

    fn publish(&self, time_s: f64, dt: f32, posture: PostureState, s: &Solved) -> BodyFrame {
        let prev = self.last_frame.as_ref();
        let trackers = self
            .config
            .trackers
            .roles()
            .iter()
            .filter_map(|&role| {
                let (pose, planted, confidence) = match role {
                    TrackerRole::Waist => (s.torso.pelvis, false, 1.0),
                    TrackerRole::Chest => (s.torso.chest, false, 1.0),
                    TrackerRole::LeftFoot => (s.feet[0].transform, s.feet[0].planted, 1.0),
                    TrackerRole::RightFoot => (s.feet[1].transform, s.feet[1].planted, 1.0),
                    TrackerRole::LeftKnee => (s.knees[0], false, 1.0),
                    TrackerRole::RightKnee => (s.knees[1], false, 1.0),
                    TrackerRole::LeftElbow => (s.elbows[0]?, false, 1.0),
                    TrackerRole::RightElbow => (s.elbows[1]?, false, 1.0),
                };
                let previous = prev.and_then(|f| f.tracker(role)).filter(|_| dt > 0.0);
                let (linear_velocity, angular_velocity) = match previous {
                    Some(p) if !planted => velocities(&p.pose, &pose, dt),
                    _ => (Vec3::ZERO, Vec3::ZERO),
                };
                Some(TrackerPose {
                    role,
                    pose,
                    linear_velocity,
                    angular_velocity,
                    confidence,
                    planted,
                })
            })
            .collect();
        BodyFrame {
            time_s,
            revision: self.revision,
            calibrated: self.calibrated,
            posture,
            trackers,
            held: false,
        }
    }
}

/// Lighter smoothing than the pelvis so hand gestures stay crisp while sudden
/// controller re-acquisition pops are smoothly damped.
/// Elbow pole direction (from the shoulder): the anatomical `prior` turned
/// about the shoulder→wrist axis towards where the controller says the
/// forearm points (`forearm`, unit, wrist → elbow).
///
/// The swivel is blended as an angle on the circle the elbow can lie on, so
/// it stays continuous; its weight drops when the measurement is weak (arm
/// straight, forearm along the arm line), implausible (pointing away from the
/// shoulder), far from the prior, or lifts the elbow over a low wrist.
fn elbow_swivel(
    shoulder: Vec3,
    wrist: Vec3,
    prior: Vec3,
    forearm: Vec3,
    forearm_len: f32,
    up: Vec3,
    trust: f32,
) -> Vec3 {
    let axis = (wrist - shoulder).normalize_or(Vec3::DOWN);
    let perp = |v: Vec3| v - axis * v.dot(axis);
    // The prior never lifts the elbow: with the arm raised forward, "back"
    // across the arm would point up (the chicken wing). Across the arm, its
    // upward part is mirrored down (fully with the arm level, not at all
    // with it vertical, where "up" across the arm means nothing).
    let down = perp(-up);
    let p = perp(prior);
    let e1 = (p + down * (2.0 * (-p.dot(down)).max(0.0)))
        .normalize_or(p.normalize_or(perp(Vec3::BACK).normalize_or(Vec3::BACK)));
    let e2 = axis.cross(e1);
    let measured = perp(wrist + forearm * forearm_len - shoulder);
    let angle = measured.dot(e2).atan2(measured.dot(e1));
    let strength = smoothstep(measured.length() / (0.35 * forearm_len));
    let plausible = smoothstep((forearm.dot(-axis) + 0.3) / 0.5);
    let near = 1.0
        - smoothstep(
            (angle.abs() - ELBOW_SWIVEL_FADE.0) / (ELBOW_SWIVEL_FADE.1 - ELBOW_SWIVEL_FADE.0),
        );
    let m_dir = measured.normalize_or(e1);
    let wrist_low = smoothstep((shoulder.y - wrist.y) / 0.15);
    let raised = smoothstep((m_dir.dot(up) - 0.35) / 0.4) * wrist_low;
    let w = ELBOW_SWIVEL_SHARE * strength * plausible * near * (1.0 - 0.85 * raised) * trust;
    let (s, c) = (angle * w).sin_cos();
    e1 * c + e2 * s
}

/// `from` moved towards `to` by `w`.
fn blend(from: &Transform, to: &Transform, w: f32) -> Transform {
    Transform::new(
        from.position.lerp(to.position, w),
        from.rotation.slerp(to.rotation, w),
    )
}

/// Turns unit vector `from` towards `to` by at most `max_angle` radians.
fn slew_dir(from: Vec3, to: Vec3, max_angle: f32) -> Vec3 {
    let cos = from.dot(to).clamp(-1.0, 1.0);
    let angle = cos.acos();
    if angle <= max_angle || angle < 1.0e-5 {
        return to;
    }
    let ortho = (to - from * cos).normalize_or(from.cross(Vec3::UP).normalize_or(Vec3::RIGHT));
    let (s, c) = max_angle.sin_cos();
    from * c + ortho * s
}

fn elbow_filter_params(smoothing: f32) -> OneEuroParams {
    OneEuroParams::from_smoothing(smoothing * 0.65, ELBOW_BETA)
}

/// Finite-difference velocities, clamped.
pub(crate) fn velocities(from: &Transform, to: &Transform, dt: f32) -> (Vec3, Vec3) {
    let linear = ((to.position - from.position) / dt).clamp_length(MAX_LINEAR_SPEED);
    let mut delta = to.rotation * from.rotation.conjugate();
    if delta.w < 0.0 {
        delta = Quat::new(-delta.x, -delta.y, -delta.z, -delta.w);
    }
    let axis = Vec3::new(delta.x, delta.y, delta.z);
    let sin_half = axis.length();
    let angle = 2.0 * sin_half.atan2(delta.w);
    let angular = if sin_half > 1.0e-7 {
        (axis / sin_half * (angle / dt)).clamp_length(MAX_ANGULAR_SPEED)
    } else {
        Vec3::ZERO
    };
    if linear.is_finite() && angular.is_finite() {
        (linear, angular)
    } else {
        (Vec3::ZERO, Vec3::ZERO)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calibration::CalibrationProblem;
    use crate::config::TrackerSet;

    const DT: f64 = 1.0 / 90.0;

    fn est(trackers: TrackerSet) -> BodyEstimator {
        BodyEstimator::new(BodyConfig {
            trackers,
            ..BodyConfig::default()
        })
        .unwrap()
    }

    fn standing(t: f64, eye: f32) -> BodyInput {
        BodyInput {
            time_s: t,
            head: Some(Transform::new(Vec3::new(0.0, eye, 0.0), Quat::IDENTITY)),
            left_hand: Some(Transform::new(
                Vec3::new(-0.25, 0.85, -0.05),
                Quat::IDENTITY,
            )),
            right_hand: Some(Transform::new(Vec3::new(0.25, 0.85, -0.05), Quat::IDENTITY)),
        }
    }

    #[test]
    fn default_publishes_six_trackers_in_role_order() {
        let mut e = est(TrackerSet::Six);
        let f = e.update(&standing(0.0, 1.6)).frame.unwrap();
        let roles: Vec<_> = f.trackers.iter().map(|t| t.role).collect();
        assert_eq!(roles, TrackerSet::Six.roles());
        assert!(!f.calibrated);
        let mut e = est(TrackerSet::Eight);
        assert_eq!(
            e.update(&standing(0.0, 1.6)).frame.unwrap().trackers.len(),
            8
        );
    }

    #[test]
    fn standing_pose_is_anatomically_ordered() {
        let mut e = est(TrackerSet::Eight);
        let mut f = None;
        for i in 0..180 {
            f = e.update(&standing(i as f64 * DT, 1.6)).frame;
        }
        let f = f.unwrap();
        let y = |r| f.tracker(r).unwrap().pose.position.y;
        assert!(y(TrackerRole::Chest) > y(TrackerRole::Waist));
        assert!(y(TrackerRole::Waist) > y(TrackerRole::LeftKnee));
        assert!(y(TrackerRole::LeftKnee) > y(TrackerRole::LeftFoot));
        assert!(y(TrackerRole::LeftElbow) < y(TrackerRole::Chest) + 0.3);
        let x = |r| f.tracker(r).unwrap().pose.position.x;
        assert!(x(TrackerRole::LeftFoot) < 0.0 && x(TrackerRole::RightFoot) > 0.0);
        assert!(x(TrackerRole::LeftElbow) < x(TrackerRole::RightElbow));
        for t in &f.trackers {
            assert!(t.pose.is_finite());
            assert_eq!(t.confidence, 1.0);
        }
        let foot = f.tracker(TrackerRole::LeftFoot).unwrap();
        assert!(foot.planted);
        assert_eq!(foot.linear_velocity, Vec3::ZERO);
    }

    #[test]
    fn knees_point_forward_when_crouching() {
        let mut e = est(TrackerSet::Six);
        for i in 0..90 {
            e.update(&standing(i as f64 * DT, 1.6));
        }
        let mut f = None;
        for i in 90..270 {
            let u = ((i - 90) as f32 / 90.0).min(1.0);
            f = e.update(&standing(i as f64 * DT, 1.6 - 0.6 * u)).frame;
        }
        let f = f.unwrap();
        let knee = f.tracker(TrackerRole::LeftKnee).unwrap().pose.position;
        let foot = f.tracker(TrackerRole::LeftFoot).unwrap().pose.position;
        assert!(knee.z < foot.z - 0.05, "knee {knee:?} foot {foot:?}");
        assert_eq!(f.posture.current, Posture::Crouching);
    }

    #[test]
    fn tracking_loss_holds_then_disconnects_then_recovers() {
        let mut e = est(TrackerSet::Three);
        for i in 0..90 {
            e.update(&standing(i as f64 * DT, 1.6));
        }
        let before = e.update(&standing(1.0, 1.6)).frame.unwrap();
        let lost = |t: f64| BodyInput {
            time_s: t,
            head: None,
            left_hand: None,
            right_hand: None,
        };
        let held = e.update(&lost(1.5)).frame.unwrap();
        assert!(held.held);
        assert_eq!(held.trackers[0].pose, before.trackers[0].pose);
        assert!(held.trackers[0].confidence < 1.0);
        assert!(held
            .trackers
            .iter()
            .all(|t| t.linear_velocity == Vec3::ZERO));
        assert!(e.update(&lost(2.2)).frame.is_none());
        // Comes back 3 m away: restarts there, no walking across the room.
        let mut back = standing(3.0, 1.6);
        back.head = Some(Transform::new(Vec3::new(3.0, 1.6, 0.0), Quat::IDENTITY));
        let f = e.update(&back).frame.unwrap();
        let foot = f.tracker(TrackerRole::LeftFoot).unwrap();
        assert!((foot.pose.position.x - 3.0).abs() < 0.3);
        assert!(foot.planted);
    }

    #[test]
    fn short_loss_close_by_keeps_the_feet_planted() {
        let mut e = est(TrackerSet::Six);
        for i in 0..=90 {
            e.update(&standing(i as f64 * DT, 1.6));
        }
        let before = e.update(&standing(1.0 + DT, 1.6)).frame.unwrap();
        let steps = e.steps_taken();
        let lost = BodyInput {
            time_s: 1.3,
            head: None,
            left_hand: None,
            right_hand: None,
        };
        assert!(e.update(&lost).frame.unwrap().held);
        // Back 5 cm away after 0.5 s: same body, no re-placement.
        let mut back = standing(1.5, 1.6);
        back.head = Some(Transform::new(Vec3::new(0.05, 1.6, 0.0), Quat::IDENTITY));
        let f = e.update(&back).frame.unwrap();
        for role in [TrackerRole::LeftFoot, TrackerRole::RightFoot] {
            let a = before.tracker(role).unwrap();
            let b = f.tracker(role).unwrap();
            assert_eq!(a.pose.position, b.pose.position, "{role:?}");
            assert!(b.planted);
        }
        assert_eq!(e.steps_taken(), steps);
    }

    #[test]
    fn missing_controller_freezes_elbow_relative_to_chest() {
        let mut e = est(TrackerSet::Eight);
        for i in 0..90 {
            e.update(&standing(i as f64 * DT, 1.6));
        }
        let f0 = e.update(&standing(1.0, 1.6)).frame.unwrap();
        let mut no_left = standing(1.0 + DT, 1.6);
        no_left.left_hand = None;
        let f1 = e.update(&no_left).frame.unwrap();
        let a = f0.tracker(TrackerRole::LeftElbow).unwrap().pose.position;
        let b = f1.tracker(TrackerRole::LeftElbow).unwrap().pose.position;
        assert!(a.distance(b) < 0.005);
    }

    #[test]
    fn calibration_flow_bumps_revision_and_rescales() {
        let mut e = est(TrackerSet::Six);
        let rev = e.revision();
        e.start_calibration();
        let eye = crate::skeleton::BodyProportions::from_height(1.85).eye_height;
        let mut last = None;
        for i in 0..200 {
            let u = e.update(&standing(i as f64 * DT, eye));
            if let Some(c) = u.calibration {
                last = Some(c);
            }
        }
        assert!(matches!(last, Some(CalibrationStatus::Done(_))));
        assert!(!e.is_calibrating());
        assert!(e.revision() > rev);
        let cal = e.calibration().unwrap();
        assert!((cal.proportions.height - 1.85).abs() < 0.01);
        let f = e.update(&standing(3.0, eye)).frame.unwrap();
        assert!(f.calibrated);

        // A failing calibration keeps the previous one.
        e.start_calibration();
        let mut status = None;
        for i in 0..1200 {
            let mut inp = standing(4.0 + i as f64 * DT, eye);
            inp.head = None;
            if let Some(c) = e.update(&inp).calibration {
                status = Some(c);
            }
        }
        assert_eq!(
            status,
            Some(CalibrationStatus::Failed(CalibrationProblem::NoHead))
        );
        assert!((e.calibration().unwrap().proportions.height - 1.85).abs() < 0.01);
    }

    #[test]
    fn config_changes_apply_live() {
        let mut e = est(TrackerSet::Six);
        e.update(&standing(0.0, 1.6));
        let rev = e.revision();
        let cfg = BodyConfig {
            trackers: TrackerSet::Three,
            ..*e.config()
        };
        e.set_config(cfg).unwrap();
        assert!(e.revision() > rev);
        let f = e.update(&standing(DT, 1.6)).frame.unwrap();
        assert_eq!(f.trackers.len(), 3);
        assert!(e
            .set_config(BodyConfig {
                smoothing: 3.0,
                ..cfg
            })
            .is_err());
    }

    #[test]
    fn non_monotonic_time_does_not_move_anything() {
        let mut e = est(TrackerSet::Six);
        for i in 0..90 {
            e.update(&standing(i as f64 * DT, 1.6));
        }
        let a = e.update(&standing(1.0, 1.6)).frame.unwrap();
        let b = e.update(&standing(0.5, 1.6)).frame.unwrap();
        for (x, y) in a.trackers.iter().zip(&b.trackers) {
            assert!(x.pose.position.distance(y.pose.position) < 1e-6);
        }
    }

    #[test]
    fn dynamic_strafe_keeps_up_without_sliding_or_resetting() {
        for (set, height, sign) in [
            (TrackerSet::Three, 1.2, -1.0),
            (TrackerSet::Six, 1.7, 1.0),
            (TrackerSet::Eight, 2.2, -1.0),
        ] {
            let mut e = BodyEstimator::new(BodyConfig {
                user_height_m: Some(height),
                trackers: set,
                ..Default::default()
            })
            .unwrap();
            e.set_gait_mode(GaitMode::Dynamic);
            let revision = e.revision();
            let mut prev: Option<[TrackerPose; 2]> = None;
            for i in 0..900 {
                let t = i as f64 * DT;
                let x = (t as f32 - 1.0).clamp(0.0, 8.0) * 0.8 * sign;
                let head = Transform::new(Vec3::new(x, height * 0.936, 0.0), Quat::IDENTITY);
                let f = e.update(&BodyInput::head_only(t, head)).frame.unwrap();
                let feet = [TrackerRole::LeftFoot, TrackerRole::RightFoot]
                    .map(|role| *f.tracker(role).unwrap());
                assert_eq!(f.revision, revision);
                // On the floor: planted, or turning on the heel or the toes.
                let sole = e.proportions().sole();
                assert!(feet.iter().any(|foot| foot.planted
                    || sole.iter().any(|&s| foot.pose.transform_point(s).y < 0.02)));
                assert!(feet[0].pose.position.x < feet[1].pose.position.x);
                if let Some(last) = prev {
                    for (a, b) in feet.iter().zip(last) {
                        assert!(a.pose.position.distance(b.pose.position) < 0.05);
                        if a.planted && b.planted {
                            assert_eq!(a.pose, b.pose);
                        }
                    }
                }
                prev = Some(feet);
            }
            assert!(e.steps_taken() > 10);
            assert!(e.gait_diagnostics().lag < 0.10 * height);
        }
    }

    #[test]
    fn dynamic_reset_and_head_loss_clear_motion_history() {
        let mut e = est(TrackerSet::Six);
        let t_pose = e.t_pose();
        e.set_gait_mode(GaitMode::DynamicInPlace);
        assert_eq!(e.t_pose(), t_pose);
        let update = |i: usize, x: f32| {
            BodyInput::head_only(
                i as f64 * DT,
                Transform::new(Vec3::new(x, 1.59, 0.0), Quat::IDENTITY),
            )
        };
        for i in 0..90 {
            e.update(&update(i, i as f32 * 0.01));
        }
        assert!(e.gait_diagnostics().speed > 0.5);
        let rev = e.revision();
        let f = e.update(&update(90, 4.0)).frame.unwrap();
        assert!(f.revision > rev);
        assert!(f.trackers.iter().all(|t| t.linear_velocity == Vec3::ZERO));
        assert_eq!(e.gait_diagnostics().speed, 0.0);
        e.update(&BodyInput {
            head: None,
            ..update(91, 4.0)
        });
        e.update(&update(92, 4.05));
        assert_eq!(e.gait_diagnostics().speed, 0.0);
        assert_eq!(e.gait_mode(), GaitMode::DynamicInPlace);
    }

    #[test]
    fn hybrid_avatar_scale_preserves_contacts_and_floor_origin() {
        let mut e = est(TrackerSet::Six);
        let mut cal = Calibration::assumed(1.7, 0.20, 0.0);
        cal.head_position.x = 2.0;
        e.set_calibration(cal);
        e.set_gait_mode(GaitMode::Hybrid);
        let origin = Vec3::new(2.0, 0.20, 0.0);
        for i in 0..270 {
            let mut input = standing(i as f64 * DT, 1.59);
            input.head.as_mut().unwrap().position += origin + Vec3::FORWARD * (i as f32 * 0.01);
            input.left_hand = None;
            input.right_hand = None;
            let f = e.update(&input).frame.unwrap();
            for height in [0.80, 1.70, 2.20] {
                let projected = f.for_avatar(&cal, height).unwrap();
                for (real, avatar) in f.trackers.iter().zip(projected.trackers) {
                    let p = (real.pose.position - origin) / 1.70;
                    assert!(p.distance((avatar.pose.position - origin) / height) < 1e-5);
                    assert_eq!(real.planted, avatar.planted);
                    assert_eq!(real.pose.rotation, avatar.pose.rotation);
                }
            }
            assert!(f.for_avatar(&cal, f32::NAN).is_none());
        }
        assert!(e.steps_taken() > 2);
    }

    #[test]
    fn hybrid_recovers_from_lost_head_during_a_pivot() {
        let mut e = est(TrackerSet::Six);
        e.set_gait_mode(GaitMode::Hybrid);
        let mut interrupted = false;
        for i in 0..450 {
            let mut input = standing(i as f64 * DT, 1.59);
            input.left_hand = None;
            input.right_hand = None;
            input.head.as_mut().unwrap().rotation = Quat::from_yaw((i as f32 * 0.015).min(2.8));
            if !interrupted && e.gait_diagnostics().reason == crate::GaitReason::Turn {
                input.head = None;
                interrupted = true;
            }
            e.update(&input).frame.unwrap();
        }
        assert!(interrupted && e.steps_taken() > 0);
    }

    #[test]
    fn floor_change_and_reset_pose_restart_the_feet() {
        let mut e = est(TrackerSet::Three);
        for i in 0..90 {
            e.update(&standing(i as f64 * DT, 1.6));
        }
        let rev = e.revision();
        e.set_floor_y(0.10);
        assert_eq!(e.floor_y(), 0.10);
        assert!(e.revision() > rev);
        e.set_floor_y(f32::NAN);
        assert_eq!(e.floor_y(), 0.10, "non-finite floors are ignored");
        let f = e.update(&standing(1.0, 1.6)).frame.unwrap();
        let foot = f.tracker(TrackerRole::LeftFoot).unwrap();
        assert!(foot.pose.position.y > 0.10, "feet stand on the new floor");
        assert!(foot.planted);
        // A reset re-plants the feet under the head at once.
        e.reset_pose();
        let moved = BodyInput {
            head: Some(Transform::new(Vec3::new(1.0, 1.6, 0.0), Quat::IDENTITY)),
            ..standing(1.0 + DT, 1.6)
        };
        let f = e.update(&moved).frame.unwrap();
        let foot = f.tracker(TrackerRole::LeftFoot).unwrap();
        assert!((foot.pose.position.x - 1.0).abs() < 0.3, "{foot:?}");
    }

    #[test]
    fn velocities_match_motion() {
        let from = Transform::new(Vec3::ZERO, Quat::IDENTITY);
        let to = Transform::new(Vec3::new(0.01, 0.0, 0.0), Quat::from_yaw(0.01));
        let (l, a) = velocities(&from, &to, 0.01);
        assert!((l.x - 1.0).abs() < 1e-4);
        assert!((a.y - 1.0).abs() < 1e-3);
    }

    #[test]
    fn lying_chin_lift_keeps_feet_on_floor_and_knees_continuous() {
        let mut e = est(TrackerSet::Eight);
        // Stand briefly, then lie down on back, then tilt chin up/down as if
        // looking at a VRChat mirror while lying.
        for i in 0..45 {
            e.update(&standing(i as f64 * DT, 1.59));
        }
        let mut prev_knee: Option<Transform> = None;
        for i in 45..450 {
            let t = i as f64 * DT;
            let u = ((i - 45) as f32 / 90.0).min(1.0);
            // Pitch goes 0 -> +90° (ceiling), then oscillates +55°..+115° (chin lift / tilt back).
            let pitch = if i < 180 {
                u * core::f32::consts::FRAC_PI_2
            } else {
                let phase = (i - 180) as f32 * 0.04;
                core::f32::consts::FRAC_PI_2 + 0.45 * phase.sin()
            };
            let head = Transform::new(
                Vec3::new(0.0, 1.59 * (1.0 - u) + 0.22 * u, 0.8 * u),
                Quat::from_axis_angle(Vec3::RIGHT, pitch),
            );
            let frame = e
                .update(&BodyInput {
                    time_s: t,
                    head: Some(head),
                    left_hand: None,
                    right_hand: None,
                })
                .frame
                .unwrap();
            let lf = frame.tracker(TrackerRole::LeftFoot).unwrap().pose.position;
            let rk = frame.tracker(TrackerRole::RightKnee).unwrap().pose;
            assert!(lf.y < 0.16, "lying foot floated to y={}", lf.y);
            if let Some(pk) = prev_knee {
                assert!(
                    pk.rotation.angle_to(rk.rotation) < 0.25,
                    "knee flipped {:.2} rad at i={i}",
                    pk.rotation.angle_to(rk.rotation)
                );
            }
            prev_knee = Some(rk);
        }
    }

    #[test]
    fn hands_at_the_face_keep_the_elbows_below_the_shoulders() {
        // Eyes at 1.6 m: shoulders at ~1.38 m. Both hands come up to the
        // visor holding the controllers forward, down, up or up and turned
        // (wrists bent).
        for rot in [
            Quat::IDENTITY,
            Quat::from_axis_angle(Vec3::RIGHT, -0.8),
            Quat::from_axis_angle(Vec3::RIGHT, 1.57),
            Quat::from_axis_angle(Vec3::UP, 0.9) * Quat::from_axis_angle(Vec3::RIGHT, 1.0),
        ] {
            let mut e = est(TrackerSet::Eight);
            let mut frame = None;
            for i in 0..180 {
                let mut s = standing(i as f64 * DT, 1.6);
                let u = (i as f32 / 60.0).min(1.0);
                for (hand, side) in [(&mut s.left_hand, -1.0), (&mut s.right_hand, 1.0)] {
                    let from = Vec3::new(0.25 * side, 0.85, -0.05);
                    let to = Vec3::new(0.08 * side, 1.52, -0.17);
                    *hand = Some(Transform::new(
                        from.lerp(to, u),
                        Quat::IDENTITY.slerp(rot, u),
                    ));
                }
                frame = e.update(&s).frame;
            }
            let f = frame.unwrap();
            for role in [TrackerRole::LeftElbow, TrackerRole::RightElbow] {
                let y = f.tracker(role).unwrap().pose.position.y;
                assert!(y < 1.45 && y > 1.15, "{role:?} at {y} m with {rot:?}");
            }
        }
    }

    #[test]
    fn elbow_swivel_follows_the_forearm_and_ignores_impossible_wrists() {
        // Right arm, chest facing -Z: wrist in front and below the shoulder.
        let shoulder = Vec3::new(0.18, 1.40, 0.0);
        let wrist = Vec3::new(0.25, 1.10, -0.30);
        let prior = Vec3::new(0.65, -0.35, 0.85);
        let up = Vec3::UP;
        let len = 0.25;
        let towards = |elbow: Vec3| (elbow - wrist).normalize_or(Vec3::UP);
        let wing = elbow_swivel(
            shoulder,
            wrist,
            prior,
            towards(Vec3::new(0.45, 1.25, -0.08)),
            len,
            up,
            1.0,
        );
        let tucked = elbow_swivel(
            shoulder,
            wrist,
            prior,
            towards(Vec3::new(0.12, 1.15, -0.05)),
            len,
            up,
            1.0,
        );
        assert!(wing.x > tucked.x + 0.3, "wing {wing:?} tucked {tucked:?}");
        // Forearm pointing away from the shoulder: the prior is kept.
        let away = elbow_swivel(
            shoulder,
            wrist,
            prior,
            (wrist - shoulder).normalize_or(Vec3::DOWN),
            len,
            up,
            1.0,
        );
        let axis = (wrist - shoulder).normalize_or(Vec3::DOWN);
        let prior_perp = (prior - axis * prior.dot(axis)).normalize_or(prior);
        assert!(away.dot(prior_perp) > 0.99, "{away:?} vs {prior_perp:?}");
        for v in [wing, tucked, away] {
            assert!((v.length() - 1.0).abs() < 1e-4 && v.dot(axis).abs() < 1e-4);
        }
    }

    #[test]
    fn weight_shift_rolls_the_pelvis_without_moving_the_feet() {
        let mut e = est(TrackerSet::Eight);
        let mut t = 0.0;
        let mut frame = None;
        let at = |t: f64, x: f32| {
            let mut s = standing(t, 1.6);
            s.head = Some(Transform::new(Vec3::new(x, 1.6, 0.0), Quat::IDENTITY));
            s
        };
        for _ in 0..270 {
            frame = e.update(&at(t, 0.0)).frame;
            t += DT;
        }
        let centred = frame.clone().unwrap();
        let waist0 = centred.tracker(TrackerRole::Waist).unwrap().pose;
        assert!(
            waist0.rotation.right().y.abs() < 0.01,
            "{:?}",
            waist0.rotation.right()
        );
        let steps = e.steps_taken();
        // Shift 5 cm onto the right foot over half a second, then hold.
        for i in 0..270 {
            let x = 0.05 * (i as f32 / 45.0).min(1.0);
            frame = e.update(&at(t, x)).frame;
            t += DT;
        }
        let f = frame.unwrap();
        assert_eq!(e.steps_taken(), steps, "a weight shift is not a step");
        let waist = f.tracker(TrackerRole::Waist).unwrap().pose;
        let rf = f.tracker(TrackerRole::RightFoot).unwrap().pose.position;
        let lf = f.tracker(TrackerRole::LeftFoot).unwrap().pose.position;
        // Loaded (right) hip up, hips over the right foot more than the head.
        assert!(
            waist.rotation.right().y > (3.0 * DEG).sin(),
            "{:?}",
            waist.rotation.right()
        );
        assert!(
            waist.position.x - waist0.position.x > 0.05,
            "{:?}",
            waist.position
        );
        assert!(
            rf.distance(
                centred
                    .tracker(TrackerRole::RightFoot)
                    .unwrap()
                    .pose
                    .position
            ) < 1e-4
        );
        assert!(
            lf.distance(
                centred
                    .tracker(TrackerRole::LeftFoot)
                    .unwrap()
                    .pose
                    .position
            ) < 1e-4
        );
        // The chest leans back towards the head (S curve): it is not further
        // right than the waist.
        let chest = f.tracker(TrackerRole::Chest).unwrap().pose.position;
        assert!(
            chest.x < waist.position.x,
            "chest {chest:?} waist {:?}",
            waist.position
        );
    }

    #[test]
    fn walking_swings_the_pelvis_with_the_stride_and_stops_square() {
        let mut e = est(TrackerSet::Eight);
        let mut t = 0.0;
        let at = |t: f64, z: f32| {
            let mut s = standing(t, 1.6);
            s.head = Some(Transform::new(Vec3::new(0.0, 1.6, z), Quat::IDENTITY));
            s
        };
        for _ in 0..180 {
            e.update(&at(t, 0.0));
            t += DT;
        }
        let (mut min_yaw, mut max_yaw) = (0.0_f32, 0.0_f32);
        let mut z = 0.0;
        for _ in 0..270 {
            z -= 0.8 * DT as f32;
            let f = e.update(&at(t, z)).frame.unwrap();
            let yaw = f
                .tracker(TrackerRole::Waist)
                .unwrap()
                .pose
                .rotation
                .robust_yaw();
            min_yaw = min_yaw.min(yaw);
            max_yaw = max_yaw.max(yaw);
            t += DT;
        }
        // Each hip goes forward in turn: the pelvis yaws both ways.
        assert!(
            max_yaw > 2.0 * DEG && min_yaw < -2.0 * DEG,
            "{min_yaw} {max_yaw}"
        );
        assert!(
            max_yaw < 9.0 * DEG && min_yaw > -9.0 * DEG,
            "{min_yaw} {max_yaw}"
        );
        let mut f = None;
        for _ in 0..270 {
            f = e.update(&at(t, z)).frame;
            t += DT;
        }
        let yaw = f
            .unwrap()
            .tracker(TrackerRole::Waist)
            .unwrap()
            .pose
            .rotation
            .robust_yaw();
        assert!(yaw.abs() < 1.0 * DEG, "{yaw}");
    }

    /// Head straight down to `ratio` of the standing eye height (1.6 m),
    /// `back` metres behind, over 1.5 s, then held still for `hold` s.
    fn go_low(
        e: &mut BodyEstimator,
        t: &mut f64,
        ratio: f32,
        back: f32,
        hold: f64,
    ) -> Vec<BodyFrame> {
        let mut out = Vec::new();
        let n = ((1.5 + hold) / DT) as usize;
        for k in 0..n {
            let u = smoothstep((k as f32 * DT as f32) / 1.5);
            let mut s = standing(*t, 1.6);
            let y = 1.6 * (1.0 - (1.0 - ratio) * u);
            s.head = Some(Transform::new(Vec3::new(0.0, y, back * u), Quat::IDENTITY));
            out.push(e.update(&s).frame.unwrap());
            *t += DT;
        }
        out
    }

    fn settle(e: &mut BodyEstimator, t: &mut f64) {
        for _ in 0..180 {
            e.update(&standing(*t, 1.6));
            *t += DT;
        }
    }

    #[test]
    fn staying_low_kneels_with_a_knee_on_the_floor() {
        let mut e = est(TrackerSet::Eight);
        let mut t = 0.0;
        settle(&mut e, &mut t);
        let frames = go_low(&mut e, &mut t, 0.57, 0.0, 3.5);
        let f = frames.last().unwrap();
        let knee = |r| f.tracker(r).unwrap().pose.position;
        let low_knee = knee(TrackerRole::LeftKnee)
            .y
            .min(knee(TrackerRole::RightKnee).y);
        assert!(low_knee < 0.10, "no knee on the floor: {low_knee}");
        for (k, a) in [
            (TrackerRole::LeftKnee, TrackerRole::LeftFoot),
            (TrackerRole::RightKnee, TrackerRole::RightFoot),
        ] {
            if knee(k).y < 0.10 {
                // Shin flat behind the knee (+Z is behind).
                assert!(knee(a).z > knee(k).z + 0.2, "{:?} {:?}", knee(a), knee(k));
            }
        }
        for f in &frames {
            let planted = |r| f.tracker(r).unwrap().planted;
            assert!(planted(TrackerRole::LeftFoot) || planted(TrackerRole::RightFoot));
        }
    }

    #[test]
    fn sitting_down_backwards_puts_the_feet_out_in_front() {
        // No chair detection, so only the floor sit can move the feet.
        let mut e = BodyEstimator::new(BodyConfig {
            trackers: TrackerSet::Eight,
            sit_mode: SitMode::ForceStanding,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut t = 0.0;
        settle(&mut e, &mut t);
        let frames = go_low(&mut e, &mut t, 0.42, 0.35, 2.0);
        let f = frames.last().unwrap();
        // In a squat the feet stand under the head; sitting on the floor they
        // are out in front of it (-Z is forward; the head is at z = 0.35).
        for r in [TrackerRole::LeftFoot, TrackerRole::RightFoot] {
            let foot = f.tracker(r).unwrap().pose.position;
            assert!(foot.z < 0.35 - 0.05, "{r:?} {foot:?}");
        }
    }

    #[test]
    fn hips_sliding_sideways_on_the_floor_never_leave_the_legs_crossed() {
        let mut e = BodyEstimator::new(BodyConfig {
            trackers: TrackerSet::Eight,
            sit_mode: SitMode::ForceStanding,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut t = 0.0;
        settle(&mut e, &mut t);
        go_low(&mut e, &mut t, 0.42, 0.35, 2.0);
        // Sitting on the floor, the body shifts 45 cm to the right: the right
        // foot, pinned, would end up left of the hips.
        let low = 1.6 * 0.42;
        let mut last = None;
        for k in 0..((0.4 + 2.0) / DT) as usize {
            let u = smoothstep((k as f32 * DT as f32) / 0.4);
            let mut s = standing(t, 1.6);
            s.head = Some(Transform::new(
                Vec3::new(0.45 * u, low, 0.35),
                Quat::IDENTITY,
            ));
            last = e.update(&s).frame;
            t += DT;
        }
        let f = last.unwrap();
        let waist = f.tracker(TrackerRole::Waist).unwrap().pose;
        let right = waist.rotation.right().horizontal();
        for (r, side) in [(TrackerRole::LeftFoot, -1.0), (TrackerRole::RightFoot, 1.0)] {
            let foot = f.tracker(r).unwrap().pose.position;
            let lateral = (foot - waist.position).dot(right) * side;
            assert!(lateral > 0.0, "{r:?} on the wrong side: {lateral}");
        }
    }

    #[test]
    fn hand_set_proportions_apply_live_and_survive_a_new_calibration() {
        use crate::skeleton::ProportionOverrides;
        let mut est = BodyEstimator::new(BodyConfig::default()).unwrap();
        est.set_calibration(Calibration::assumed(1.75, 0.03, 0.4));
        let before = est.calibration().unwrap().proportions;
        let overrides = ProportionOverrides {
            thigh: Some(before.thigh + 0.03),
            upper_arm: Some(0.32),
            ..ProportionOverrides::default()
        };
        est.set_config(BodyConfig {
            proportions: overrides,
            ..BodyConfig::default()
        })
        .unwrap();
        let cal = *est.calibration().unwrap();
        assert_eq!(cal.floor_y, 0.03, "floor kept");
        assert_eq!(cal.reference_yaw, 0.4);
        assert!((cal.proportions.thigh - (before.thigh + 0.03)).abs() < 1e-6);
        assert_eq!(cal.proportions.upper_arm, 0.32);
        assert_eq!(cal.proportions.eye_height, before.eye_height);
        // A later calibration keeps the hand-set parts.
        est.set_calibration(Calibration::assumed(1.80, 0.0, 0.0));
        let cal = est.calibration().unwrap();
        assert_eq!(cal.proportions.upper_arm, 0.32);
        assert!((cal.proportions.height - 1.80).abs() < 1e-6);
        // Out-of-range overrides are refused by the config check.
        assert!(est
            .set_config(BodyConfig {
                proportions: ProportionOverrides {
                    forearm: Some(2.0),
                    ..ProportionOverrides::default()
                },
                ..BodyConfig::default()
            })
            .is_err());
    }

    #[test]
    fn uncalibrated_estimator_starts_with_hand_set_proportions() {
        use crate::skeleton::ProportionOverrides;
        let est = BodyEstimator::new(BodyConfig {
            user_height_m: Some(1.75),
            proportions: ProportionOverrides {
                thigh: Some(0.49),
                chest_from_hips: Some(0.38),
                ..ProportionOverrides::default()
            },
            ..BodyConfig::default()
        })
        .unwrap();
        let mut plain = BodyEstimator::new(BodyConfig {
            user_height_m: Some(1.75),
            ..BodyConfig::default()
        })
        .unwrap();
        let mut with_props = est;
        let input = standing(0.0, 1.75 * crate::skeleton::EYE_HEIGHT_RATIO);
        let a = plain.update(&input).frame.unwrap();
        let b = with_props.update(&input).frame.unwrap();
        // Longer thighs lift the hip joint above the floor, shifting chest vs hip.
        let waist_a = a.tracker(TrackerRole::Waist).unwrap().pose.position.y;
        let waist_b = b.tracker(TrackerRole::Waist).unwrap().pose.position.y;
        assert!(waist_b > waist_a + 0.02, "{waist_a} vs {waist_b}");
    }

    #[test]
    fn hips_on_the_floor_stay_put_while_lying_back_and_sitting_up() {
        let mut e = est(TrackerSet::Eight);
        let mut t = 0.0;
        settle(&mut e, &mut t);
        // Facing -Z. Sits down on the floor...
        let down = go_low(&mut e, &mut t, 0.47, 0.10, 1.0);
        let pos = |f: &BodyFrame, r| f.tracker(r).unwrap().pose.position;
        let seat = pos(down.last().unwrap(), TrackerRole::Waist);
        assert!(seat.y < 0.2, "hips not on the floor: {seat:?}");
        // ...lies back (the head goes 85 cm further), looks, sits up again.
        let mut frames = vec![down.last().unwrap().clone()];
        let mut lay = false;
        for k in 0..(7.0 / DT) as usize {
            let s = k as f32 * DT as f32;
            let u = smoothstep(s / 2.0) - smoothstep((s - 4.0) / 2.0);
            let mut input = standing(t, 1.6);
            input.head = Some(Transform::new(
                Vec3::new(0.0, 1.6 * (0.47 - 0.25 * u), 0.10 + 0.85 * u),
                Quat::from_axis_angle(Vec3::RIGHT, 1.0 * u),
            ));
            let frame = e.update(&input).frame.unwrap();
            lay |= frame.posture.current == Posture::Lying;
            frames.push(frame);
            t += DT;
        }
        assert!(lay);
        for f in &frames {
            let waist = pos(f, TrackerRole::Waist);
            let drift = (waist - seat).horizontal().length();
            assert!(drift < 0.2, "hips moved {drift} m: {waist:?}");
            // Never turns round, also when sitting up over the still hips.
            let right = f.tracker(TrackerRole::Waist).unwrap().pose.rotation.right();
            assert!(right.x > 0.9, "waist turned: right {right:?}");
        }
        for w in frames.windows(2) {
            for r in [TrackerRole::LeftFoot, TrackerRole::RightFoot] {
                let d = pos(&w[0], r).distance(pos(&w[1], r));
                assert!(d < 0.035, "{r:?} jumped {d} m");
            }
        }
        // Standing up lets the hips go.
        let mut prev = pos(frames.last().unwrap(), TrackerRole::Waist);
        for k in 0..(3.0 / DT) as usize {
            let u = smoothstep(k as f32 * DT as f32 / 1.5);
            let mut input = standing(t, 1.6);
            input.head = Some(Transform::new(
                Vec3::new(0.0, 1.6 * (0.47 + 0.53 * u), 0.10 * (1.0 - u)),
                Quat::IDENTITY,
            ));
            let waist = pos(&e.update(&input).frame.unwrap(), TrackerRole::Waist);
            let d = waist.distance(prev);
            assert!(d < 0.05, "waist jumped {d} m");
            prev = waist;
            t += DT;
        }
        assert!(
            prev.y > 0.8 && prev.horizontal().length() < 0.15,
            "{prev:?}"
        );
    }

    #[test]
    fn hips_on_the_floor_are_dragged_along_when_scooting_away() {
        let mut e = est(TrackerSet::Eight);
        let mut t = 0.0;
        settle(&mut e, &mut t);
        go_low(&mut e, &mut t, 0.47, 0.10, 1.0);
        let mut last = None;
        for k in 0..(5.0 / DT) as usize {
            let u = smoothstep(k as f32 * DT as f32 / 3.0);
            let mut input = standing(t, 1.6);
            let head = Vec3::new(1.5 * u, 1.6 * 0.47, 0.10);
            input.head = Some(Transform::new(head, Quat::IDENTITY));
            last = e.update(&input).frame.map(|f| (f, head));
            t += DT;
        }
        let (f, head) = last.unwrap();
        let waist = f.tracker(TrackerRole::Waist).unwrap().pose.position;
        let away = (waist - head).horizontal().length();
        assert!(away < 0.7, "hips left {away} m behind: {waist:?}");
    }

    #[test]
    fn planted_does_not_flicker_while_floor_sitting_hips_creep() {
        let mut e = est(TrackerSet::Eight);
        let mut t = 0.0;
        settle(&mut e, &mut t);
        go_low(&mut e, &mut t, 0.47, 0.10, 1.0);
        let mut flags = [Vec::new(), Vec::new()];
        for k in 0..(14.0 / DT) as usize {
            let u = (k as f32 * DT as f32 / 12.0).min(1.0);
            let mut input = standing(t, 1.6);
            let head = Vec3::new(0.0, 1.6 * 0.47, 0.10 + 1.2 * u);
            input.head = Some(Transform::new(head, Quat::IDENTITY));
            let f = e.update(&input).frame.unwrap();
            for (i, r) in [TrackerRole::LeftFoot, TrackerRole::RightFoot]
                .into_iter()
                .enumerate()
            {
                flags[i].push(f.tracker(r).unwrap().planted);
            }
            t += DT;
        }
        assert!(flags.iter().any(|f| f.contains(&false)), "never slid");
        for (i, f) in flags.iter().enumerate() {
            let runs: Vec<usize> = f.chunk_by(|a, b| a == b).map(<[bool]>::len).collect();
            for len in runs.iter().skip(1).take(runs.len().saturating_sub(2)) {
                assert!(*len as f64 * DT >= 0.15, "foot {i} runs {runs:?}");
            }
        }
    }

    /// Kneels at `from`, then moves the head back to `(to, back)` in `secs`;
    /// returns both knees on every frame.
    fn sit_back_from_a_kneel(from: f32, to: f32, back: f32, secs: f32) -> Vec<[Vec3; 2]> {
        let mut e = BodyEstimator::new(BodyConfig {
            trackers: TrackerSet::Eight,
            sit_mode: SitMode::ForceStanding,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut t = 0.0;
        settle(&mut e, &mut t);
        let knees = |f: &BodyFrame| {
            [TrackerRole::LeftKnee, TrackerRole::RightKnee]
                .map(|r| f.tracker(r).unwrap().pose.position)
        };
        let down = go_low(&mut e, &mut t, from, 0.0, 3.5);
        let mut out = vec![knees(down.last().unwrap())];
        for k in 0..(3.0 / DT) as usize {
            let u = smoothstep(k as f32 * DT as f32 / secs);
            let mut input = standing(t, 1.6);
            let head = Vec3::new(0.0, 1.6 * (from + (to - from) * u), back * u);
            input.head = Some(Transform::new(head, Quat::IDENTITY));
            out.push(knees(&e.update(&input).frame.unwrap()));
            t += DT;
        }
        out
    }

    #[test]
    fn sitting_back_past_the_ankles_keeps_the_knees_low() {
        // Still kneeling, the knees stay down as the hips pass the ankles.
        let frames = sit_back_from_a_kneel(0.55, 0.43, 0.40, 1.0);
        for k in &frames[..(0.6 / DT) as usize] {
            assert!(k.iter().all(|k| k.y < 0.15), "{k:?}");
        }
    }

    #[test]
    fn a_folded_leg_leaving_the_kneel_moves_its_knee_gradually() {
        let frames = sit_back_from_a_kneel(0.57, 0.45, 0.30, 0.3);
        for w in frames.windows(2) {
            for (a, b) in w[0].iter().zip(&w[1]) {
                assert!(a.distance(*b) < 0.022, "{a:?} {b:?}");
            }
        }
    }

    /// Head samples going linearly (eased) from `from` to `to`, then held.
    fn move_head(
        e: &mut BodyEstimator,
        t: &mut f64,
        from: Vec3,
        to: Vec3,
        secs: f32,
        hold: f32,
    ) -> Vec<BodyFrame> {
        (0..((secs + hold) / DT as f32) as usize)
            .map(|k| {
                let u = smoothstep(k as f32 * DT as f32 / secs);
                let mut input = standing(*t, 1.6);
                input.head = Some(Transform::new(from.lerp(to, u), Quat::IDENTITY));
                *t += DT;
                e.update(&input).frame.unwrap()
            })
            .collect()
    }

    fn floor_sitting() -> (BodyEstimator, f64) {
        let mut e = BodyEstimator::new(BodyConfig {
            trackers: TrackerSet::Eight,
            sit_mode: SitMode::ForceStanding,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut t = 0.0;
        settle(&mut e, &mut t);
        go_low(&mut e, &mut t, 0.42, 0.35, 2.0);
        (e, t)
    }

    /// Sitting on a bed 80 cm high whose top is the floor of the profile.
    #[test]
    fn a_bed_as_the_floor_seats_the_user_on_it() {
        const BED: f32 = 0.8;
        let mut e = BodyEstimator::new(BodyConfig {
            user_height_m: Some(1.70),
            seated: true,
            floor_y: BED,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut t = 0.0;
        let at =
            |t, y: f32, rot| BodyInput::head_only(t, Transform::new(Vec3::new(0.0, y, 0.0), rot));
        let mut last = None;
        for _ in 0..270 {
            last = e.update(&at(t, BED + 0.76, Quat::IDENTITY)).frame;
            t += DT;
        }
        let frame = last.take().unwrap();
        for tracker in &frame.trackers {
            let y = tracker.pose.position.y - BED;
            assert!(y > 0.0 && y < 0.76, "{:?} at {y}", tracker.role);
        }
        let of = |role| frame.tracker(role).unwrap().pose.position;
        assert!(of(TrackerRole::Waist).y - BED < 0.30);
        let legs = of(TrackerRole::Waist).z - of(TrackerRole::LeftFoot).z;
        assert!(legs > 0.4, "legs out in front of the hips: {legs}");
        let hips = of(TrackerRole::Waist).z;
        assert!(hips.abs() < 0.3, "sitting upright, not bent over: {hips}");
        // Lying back on the pillow.
        let up = Quat::from_axis_angle(Vec3::RIGHT, 1.4);
        for _ in 0..180 {
            last = e.update(&at(t, BED + 0.18, up)).frame;
            t += DT;
        }
        let frame = last.unwrap();
        assert_eq!(frame.posture.current, Posture::Lying);
        for tracker in &frame.trackers {
            let y = tracker.pose.position.y - BED;
            assert!((0.0..0.6).contains(&y), "{:?} at {y}", tracker.role);
        }
    }

    /// On a bed: lying on the back (head towards +Z) or face down for a
    /// while, then the head moves to `to` in a second and stays.
    fn from_lying_in_bed(from: Transform, to: Transform) -> BodyFrame {
        const BED: f32 = 0.5;
        let mut e = BodyEstimator::new(BodyConfig {
            user_height_m: Some(1.70),
            seated: true,
            floor_y: BED,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut last: Option<BodyFrame> = None;
        for i in 0..450 {
            let u = crate::math::smoothstep((i as f32 - 180.0) / 90.0);
            let mut head = Transform::new(
                from.position.lerp(to.position, u),
                from.rotation.slerp(to.rotation, u),
            );
            head.position.y += BED;
            let input = BodyInput::head_only(f64::from(i) * DT, head);
            let mut frame = e.update(&input).frame.unwrap();
            for tracker in &mut frame.trackers {
                tracker.pose.position.y -= BED;
            }
            if let Some(last) = &last {
                for (a, b) in last.trackers.iter().zip(&frame.trackers) {
                    let step = a.pose.position.distance(b.pose.position);
                    assert!(step < 0.06, "{:?} jumps {step} at {i}", b.role);
                }
            }
            last = Some(frame);
        }
        last.unwrap()
    }

    #[test]
    fn sitting_up_slumped_in_bed_with_the_chin_down_is_sitting() {
        let pitch = |deg: f32| Quat::from_axis_angle(Vec3::RIGHT, deg.to_radians());
        let back = Transform::new(Vec3::new(0.0, 0.29, 0.0), pitch(70.0));
        // Recording of 2026-12-24: against the headboard, eyes half a metre
        // over the bed, looking down at the lap.
        for chin in [-10.0, -28.0] {
            let sitting = Transform::new(Vec3::new(0.0, 0.52, -0.15), pitch(chin));
            let f = from_lying_in_bed(back, sitting);
            assert_eq!(f.posture.current, Posture::Crouching, "chin {chin}");
            let of = |role| f.tracker(role).unwrap().pose;
            let hips = of(TrackerRole::Waist);
            assert!(hips.rotation.forward().y > -0.1, "{hips:?}");
            for foot in [TrackerRole::LeftFoot, TrackerRole::RightFoot] {
                let ahead = hips.position.z - of(foot).position.z;
                assert!(ahead > 0.4, "{foot:?} in front of the hips: {ahead}");
            }
        }
    }

    #[test]
    fn propped_on_the_elbows_face_down_in_bed_is_still_lying() {
        let pitch = |deg: f32| Quat::from_axis_angle(Vec3::RIGHT, deg.to_radians());
        // Face down with the head towards -Z.
        let down = Transform::new(Vec3::new(0.0, 0.20, 0.0), pitch(-75.0));
        let propped = Transform::new(Vec3::new(0.0, 0.43, 0.1), pitch(-15.0));
        let f = from_lying_in_bed(down, propped);
        assert_eq!(f.posture.current, Posture::Lying);
        let hips = f.tracker(TrackerRole::Waist).unwrap().pose;
        assert!(hips.rotation.forward().y < -0.8, "{hips:?}");
    }

    #[test]
    fn calibrating_on_the_bed_keeps_the_known_height() {
        let mut e = est(TrackerSet::Six);
        e.set_calibration(Calibration::assumed(1.82, 0.0, 0.0));
        e.set_config(BodyConfig {
            seated: true,
            floor_y: 0.8,
            ..BodyConfig::default()
        })
        .unwrap();
        assert_eq!(e.floor_y(), 0.8);
        e.start_calibration();
        let mut done = false;
        for k in 0..200 {
            let head = Transform::new(Vec3::new(0.0, 1.55, 0.0), Quat::IDENTITY);
            let update = e.update(&BodyInput::head_only(f64::from(k) * DT, head));
            done |= matches!(update.calibration, Some(CalibrationStatus::Done(_)));
        }
        assert!(done);
        let cal = e.calibration().unwrap();
        assert!((cal.proportions.height - 1.82).abs() < 1e-5);
        assert_eq!(cal.floor_y, 0.8);
    }

    #[test]
    fn getting_up_fast_from_the_floor_steps_at_once_without_stretching() {
        let (mut e, mut t) = floor_sitting();
        let low = Vec3::new(0.0, 1.6 * 0.42, 0.35);
        let up = Vec3::new(0.0, 1.6, -0.10);
        let frames = move_head(&mut e, &mut t, low, up, 0.7, 1.5);
        let pose = |f: &BodyFrame, r| f.tracker(r).unwrap().pose;
        let feet = [TrackerRole::LeftFoot, TrackerRole::RightFoot];
        // A foot is swinging (off the floor) soon after the head starts up.
        let floor_y = pose(&frames[0], feet[0]).position.y;
        let first_lift = frames
            .iter()
            .position(|f| feet.iter().any(|&r| pose(f, r).position.y > floor_y + 0.02))
            .unwrap();
        assert!(first_lift as f64 * DT < 0.40, "{first_lift}");
        for (k, f) in frames.iter().enumerate() {
            let head = low.lerp(up, smoothstep(k as f32 * DT as f32 / 0.7));
            let stretch = head.distance(pose(f, TrackerRole::Waist).position);
            assert!(stretch < 0.80, "waist left behind: {stretch} at {k}");
            assert!(feet.iter().any(|&r| f.tracker(r).unwrap().planted), "{k}");
        }
        for w in frames.windows(2) {
            for r in feet {
                let turn = pose(&w[0], r).rotation.angle_to(pose(&w[1], r).rotation);
                assert!(turn < 0.12, "foot snapped round: {turn}");
            }
        }
    }

    #[test]
    fn sitting_down_off_to_one_side_does_not_cross_the_feet() {
        let mut e = BodyEstimator::new(BodyConfig {
            trackers: TrackerSet::Eight,
            sit_mode: SitMode::ForceStanding,
            ..BodyConfig::default()
        })
        .unwrap();
        let mut t = 0.0;
        settle(&mut e, &mut t);
        let from = Vec3::new(0.0, 1.6, 0.0);
        let to = Vec3::new(0.60, 1.6 * 0.42, 0.35);
        for f in move_head(&mut e, &mut t, from, to, 0.8, 2.0) {
            let pose = |r| f.tracker(r).unwrap().pose;
            let right = pose(TrackerRole::Waist).rotation.right().horizontal();
            let across = (pose(TrackerRole::RightFoot).position
                - pose(TrackerRole::LeftFoot).position)
                .dot(right);
            assert!(across > 0.0, "crossed: {across}");
        }
    }

    #[test]
    fn lying_back_while_the_legs_still_fold_does_not_snap_a_foot() {
        let low = Vec3::new(0.0, 1.6 * 0.42, 0.35);
        let flat = Vec3::new(0.0, 1.6 * 0.22, 1.20);
        // Lies back at every moment of sitting down on the floor.
        for step in 0..30 {
            let wait = step as f32 * 0.1;
            let mut e = est(TrackerSet::Eight);
            let mut t = 0.0;
            settle(&mut e, &mut t);
            let mut frames = Vec::new();
            for k in 0..((wait + 5.0) / DT as f32) as usize {
                let s = k as f32 * DT as f32;
                let down = smoothstep(s / 1.0);
                let back = smoothstep((s - wait) / 1.2);
                let head = Vec3::new(0.0, 1.6, 0.0).lerp(low, down);
                let mut input = standing(t, 1.6);
                input.head = Some(Transform::new(
                    head.lerp(flat, back),
                    Quat::from_axis_angle(Vec3::RIGHT, 1.0 * back),
                ));
                frames.push(e.update(&input).frame.unwrap());
                t += DT;
            }
            let mut worst = 0.0f32;
            for w in frames.windows(2) {
                for r in [TrackerRole::LeftFoot, TrackerRole::RightFoot] {
                    let at = |f: &BodyFrame| f.tracker(r).unwrap().pose.position;
                    worst = worst.max(at(&w[0]).distance(at(&w[1])));
                }
            }
            assert!(frames.iter().any(|f| f.posture.current == Posture::Lying));
            assert!(worst < 0.04, "after {wait} s a foot jumped {worst} m");
        }
    }

    #[test]
    fn a_knee_pressed_to_the_floor_slides_gradually() {
        // Leaning forward out of a high kneel, the bones point under the floor
        // and the knee on it slides along: no faster than in a low pose.
        let frames = sit_back_from_a_kneel(0.62, 0.55, -0.30, 0.6);
        for w in frames.windows(2) {
            for (a, b) in w[0].iter().zip(&w[1]) {
                assert!(a.distance(*b) < 0.025, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn standing_up_from_a_kneel_moves_the_knees_gradually() {
        let frames = sit_back_from_a_kneel(0.57, 1.0, 0.0, 0.6);
        for w in frames.windows(2) {
            for (a, b) in w[0].iter().zip(&w[1]) {
                assert!(a.distance(*b) < 0.025, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn t_pose_is_upright_symmetric_and_hangs_from_the_eyes() {
        let config = BodyConfig {
            trackers: crate::config::TrackerSet::Eight,
            sit_mode: SitMode::ForceSitting,
            ..BodyConfig::default()
        };
        let mut est = BodyEstimator::new(config).unwrap();
        est.set_calibration(Calibration::assumed(1.62, 0.3, 1.2));
        let p = est.calibration().unwrap().proportions;
        let trackers = est.t_pose();
        assert_eq!(trackers.len(), 8);
        let at = |role| {
            trackers
                .iter()
                .find(|t| t.role == role)
                .unwrap()
                .pose
                .position
        };
        use TrackerRole::*;
        for (l, r) in [
            (LeftFoot, RightFoot),
            (LeftKnee, RightKnee),
            (LeftElbow, RightElbow),
        ] {
            let (l, r) = (at(l), at(r));
            assert!(l.x < -0.03 && r.x > 0.03, "{l:?} {r:?}");
            assert!((l.x + r.x).abs() < 0.01, "{l:?} {r:?}");
            assert!((l.y - r.y).abs() < 0.01, "{l:?} {r:?}");
            assert!((l.z - r.z).abs() < 0.02, "{l:?} {r:?}");
        }
        assert!(at(Waist).x.abs() < 0.01 && at(Chest).x.abs() < 0.01);
        // Feet on the floor, below the eyes by the standing eye height.
        let feet = at(LeftFoot).y + p.eye_height;
        assert!((0.0..0.12).contains(&feet), "{feet}");
        // Arms out level: the elbow is an upper arm away from the shoulder.
        let elbow = at(RightElbow);
        assert!(
            (elbow.x - p.shoulder_half_width - p.upper_arm).abs() < 0.03,
            "{elbow:?}"
        );
        let shoulder_y = p.eye_to_c1.y - p.neck_length - p.shoulder_drop;
        assert!((elbow.y - shoulder_y).abs() < 0.03, "{elbow:?}");
        assert!(trackers
            .iter()
            .all(|t| t.linear_velocity == Vec3::ZERO && t.pose.is_finite()));
    }

    #[test]
    fn t_pose_legs_match_the_neutral_standing_body() {
        let mut est = BodyEstimator::new(BodyConfig::default()).unwrap();
        est.set_calibration(Calibration::assumed(1.75, 0.0, 0.0));
        let t_pose = est.t_pose();
        let eye = Vec3::new(0.0, est.calibration().unwrap().eye_height(), 0.0);
        let mut frame = None;
        for i in 0..180 {
            let head = Transform::new(eye, Quat::IDENTITY);
            frame = est
                .update(&BodyInput::head_only(f64::from(i) / 90.0, head))
                .frame;
        }
        let frame = frame.unwrap();
        for t in &t_pose {
            let live = frame.tracker(t.role).unwrap().pose;
            let moved = (t.pose.position + eye).distance(live.position);
            assert!(moved < 0.02, "{:?} {moved}", t.role);
            let turned = t.pose.rotation.angle_to(live.rotation).to_degrees();
            assert!(turned < 4.0, "{:?} {turned}", t.role);
        }
    }
}
