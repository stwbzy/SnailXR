//! Virtual trackers from the Meta body joints (`XR_FB_body_tracking`).
//!
//! The local axes of the Meta joints are not the ones of our trackers (+Y up
//! the bone, -Z ahead). Instead of hard-coding a rotation per joint, the
//! [`MetaSkeleton`] works it out from the rest pose the headset sends
//! (`xrGetBodySkeletonFB`): the joint *positions* of that T-pose say where up
//! and ahead are, whatever the axes. Without a skeleton there are no trackers.
//!
//! | Tracker | Position | Turns with |
//! |---|---|---|
//! | Waist | `HIPS` | `HIPS` |
//! | Chest | `CHEST` | `CHEST` |
//! | Feet | `FOOT_ANKLE` | `FOOT_ANKLE`, pointing at `FOOT_BALL` |
//! | Knees | `LOWER_LEG` | `UPPER_LEG`, like [`crate::BodyEstimator`] |
//! | Elbows | `ARM_LOWER` | `ARM_UPPER`, like [`crate::BodyEstimator`] |
//!
//! Every tracker then goes through its own [`Supervisor`].

use snail_core::{
    MetaBodyJoint as J, MetaBodyJointSample, BODY_JOINT_ORIENTATION_TRACKED,
    BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_TRACKED, BODY_JOINT_POSITION_VALID,
    META_BODY_JOINT_COUNT,
};

use crate::config::{TrackerRole, TrackerSet};
use crate::estimator::{velocities, TrackerPose};
use crate::math::{Quat, Transform, Vec3};
use crate::supervisor::{
    Supervised, Supervisor, SupervisorMetrics, SupervisorProfile, SupervisorReason,
    SupervisorSample, SupervisorState,
};

const ROLES: usize = TrackerRole::ALL.len();
/// A tracker further from the waist than its bones allow, by this factor, is
/// an anomaly.
const REACH_FACTOR: f32 = 1.25;
/// A foot or knee this far under the floor is an anomaly, metres.
const FLOOR_SLACK_M: f32 = 0.05;
/// Shortest believable hip width and hips to neck in a rest pose, metres.
const MIN_REST_SPAN_M: f32 = 0.02;
/// Longer steps between frames give no velocity.
const MAX_VELOCITY_GAP_NS: u64 = 250_000_000;
/// From the head joint of the rest pose to the midpoint of the eyes, body axes.
const HEAD_TO_EYES: Vec3 = Vec3::new(0.0, 0.08, -0.09);
const ORIENTATION_FLAGS: u8 = BODY_JOINT_ORIENTATION_VALID | BODY_JOINT_ORIENTATION_TRACKED;
const POSITION_FLAGS: u8 = BODY_JOINT_POSITION_VALID | BODY_JOINT_POSITION_TRACKED;

/// Joint giving the position of the tracker and joint it turns with.
const fn sources(role: TrackerRole) -> (J, J) {
    match role {
        TrackerRole::Waist => (J::Hips, J::Hips),
        TrackerRole::Chest => (J::Chest, J::Chest),
        TrackerRole::LeftFoot => (J::LeftFootAnkle, J::LeftFootAnkle),
        TrackerRole::RightFoot => (J::RightFootAnkle, J::RightFootAnkle),
        TrackerRole::LeftKnee => (J::LeftLowerLeg, J::LeftUpperLeg),
        TrackerRole::RightKnee => (J::RightLowerLeg, J::RightUpperLeg),
        TrackerRole::LeftElbow => (J::LeftArmLower, J::LeftArmUpper),
        TrackerRole::RightElbow => (J::RightArmLower, J::RightArmUpper),
    }
}

/// Bones from the hips to the tracker.
const fn chain(role: TrackerRole) -> &'static [J] {
    match role {
        TrackerRole::Waist => &[J::Hips],
        TrackerRole::Chest => &[J::Hips, J::SpineMiddle, J::Chest],
        TrackerRole::LeftKnee => &[J::Hips, J::LeftUpperLeg, J::LeftLowerLeg],
        TrackerRole::RightKnee => &[J::Hips, J::RightUpperLeg, J::RightLowerLeg],
        TrackerRole::LeftFoot => &[J::Hips, J::LeftUpperLeg, J::LeftLowerLeg, J::LeftFootAnkle],
        TrackerRole::RightFoot => &[
            J::Hips,
            J::RightUpperLeg,
            J::RightLowerLeg,
            J::RightFootAnkle,
        ],
        TrackerRole::LeftElbow => &[
            J::Hips,
            J::SpineMiddle,
            J::Chest,
            J::LeftArmUpper,
            J::LeftArmLower,
        ],
        TrackerRole::RightElbow => &[
            J::Hips,
            J::SpineMiddle,
            J::Chest,
            J::RightArmUpper,
            J::RightArmLower,
        ],
    }
}

const fn slot(role: TrackerRole) -> usize {
    role.id() as usize - 1
}

/// What the rest pose of the user's skeleton says about each tracker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetaSkeleton {
    /// From the axes of the source joint to the ones of the tracker.
    axes: [Quat; ROLES],
    /// Length of the bones from the hips, metres.
    reach: [f32; ROLES],
    /// The trackers of the rest pose, from the eyes: upright, facing -Z.
    stance: [Transform; ROLES],
}

impl MetaSkeleton {
    /// From `(position, [x, y, z, w])` per joint of the rest pose (a T-pose),
    /// indexed by [`snail_core::MetaBodyJoint::index`]. `None` if it is not a
    /// body: not finite, or without hips or spine to tell up and ahead.
    pub fn from_rest_pose(joints: &[([f32; 3], [f32; 4]); META_BODY_JOINT_COUNT]) -> Option<Self> {
        let at = |j: J| Vec3::from_array(joints[j.index()].0);
        let rotation = |j: J| Quat::from_array(joints[j.index()].1);
        let sound = J::ALL.iter().all(|&j| {
            at(j).is_finite() && rotation(j).is_finite() && (rotation(j).length() - 1.0).abs() < 0.1
        });
        if !sound {
            return None;
        }
        let spine = at(J::Neck) - at(J::Hips);
        let up = spine.normalize_or(Vec3::UP);
        let across = at(J::RightUpperLeg) - at(J::LeftUpperLeg);
        let across = across - up * across.dot(up);
        if spine.length() < MIN_REST_SPAN_M || across.length() < MIN_REST_SPAN_M {
            return None;
        }
        let right = across.normalize_or(Vec3::RIGHT);
        let ahead = up.cross(right);
        let upright = Quat::from_up_forward(up, ahead, right);

        // How each tracker stands in the rest pose.
        let rest = |role: TrackerRole| match role {
            TrackerRole::Waist
            | TrackerRole::Chest
            | TrackerRole::LeftKnee
            | TrackerRole::RightKnee => upright,
            TrackerRole::LeftFoot | TrackerRole::RightFoot => {
                let (ankle, ball) = if role == TrackerRole::LeftFoot {
                    (J::LeftFootAnkle, J::LeftFootBall)
                } else {
                    (J::RightFootAnkle, J::RightFootBall)
                };
                let toes = at(ball) - at(ankle);
                let toes = (toes - up * toes.dot(up)).normalize_or(ahead);
                Quat::from_up_forward(up, toes, right)
            }
            TrackerRole::LeftElbow | TrackerRole::RightElbow => {
                let (shoulder, elbow) = if role == TrackerRole::LeftElbow {
                    (J::LeftArmUpper, J::LeftArmLower)
                } else {
                    (J::RightArmUpper, J::RightArmLower)
                };
                // Up the arm, facing the side the elbow bends to.
                let along = (at(shoulder) - at(elbow)).normalize_or(up);
                Quat::from_up_forward(along, -ahead, up)
            }
        };
        let mut axes = [Quat::IDENTITY; ROLES];
        let mut reach = [0.0; ROLES];
        let mut stance = [Transform::IDENTITY; ROLES];
        let level = upright.conjugate();
        for role in TrackerRole::ALL {
            let joint = rotation(sources(role).1).normalize();
            axes[slot(role)] = (joint.conjugate() * rest(role)).normalize();
            reach[slot(role)] = chain(role)
                .windows(2)
                .map(|bone| at(bone[0]).distance(at(bone[1])))
                .sum();
            let from_head = at(sources(role).0) - at(J::Head);
            stance[slot(role)] = Transform::new(
                level.rotate(from_head) - HEAD_TO_EYES,
                (level * rest(role)).normalize(),
            );
        }
        Some(Self {
            axes,
            reach,
            stance,
        })
    }

    /// The trackers of `set` for a user standing in T-pose, relative to the
    /// midpoint of the eyes and facing -Z, like [`crate::BodyEstimator::t_pose`].
    pub fn t_pose(&self, set: TrackerSet) -> Vec<TrackerPose> {
        set.roles()
            .iter()
            .map(|&role| TrackerPose {
                role,
                pose: self.stance[slot(role)],
                linear_velocity: Vec3::ZERO,
                angular_velocity: Vec3::ZERO,
                confidence: 1.0,
                planted: false,
            })
            .collect()
    }

    /// Raw pose of the tracker, with the flags of the joints it comes from.
    fn tracker(
        &self,
        role: TrackerRole,
        joints: &[MetaBodyJointSample; META_BODY_JOINT_COUNT],
    ) -> (Transform, u8) {
        let (position, rotation) = sources(role);
        let (position, rotation) = (&joints[position.index()], &joints[rotation.index()]);
        (
            Transform::new(
                Vec3::from_array(position.position),
                Quat::from_array(rotation.orientation) * self.axes[slot(role)],
            ),
            (position.flags & POSITION_FLAGS) | (rotation.flags & ORIENTATION_FLAGS),
        )
    }
}

/// One body sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetaBodyInput {
    /// Time the joints were located at, nanoseconds.
    pub time_ns: u64,
    /// The runtime is tracking a body.
    pub active: bool,
    /// Confidence in the whole body, `0..=1`.
    pub confidence: f32,
    /// Height of the floor in the space of the joints, when known.
    pub floor_y: Option<f32>,
    /// Indexed by [`snail_core::MetaBodyJoint::index`].
    pub joints: [MetaBodyJointSample; META_BODY_JOINT_COUNT],
}

/// One tracker after its supervisor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SupervisedTracker {
    pub tracker: TrackerPose,
    pub state: SupervisorState,
    pub reason: SupervisorReason,
    /// The pose is the last good one, not the live one.
    pub held: bool,
    /// Held for longer than a blip (worth showing to the user).
    pub stale: bool,
}

/// Trackers to publish at a time.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MetaBodyFrame {
    pub time_ns: u64,
    /// The roles of the configured set that have had a good pose, in role id
    /// order.
    pub trackers: Vec<SupervisedTracker>,
}

impl MetaBodyFrame {
    pub fn tracker(&self, role: TrackerRole) -> Option<&SupervisedTracker> {
        self.trackers.iter().find(|t| t.tracker.role == role)
    }
}

/// Meta joints in, supervised trackers out. Deterministic, like
/// [`crate::BodyEstimator`].
///
/// A held tracker stays held for as long as samples or [`Self::tick`]s come:
/// the caller decides when the whole body is gone (session over, other
/// source) and calls [`Self::reset`].
#[derive(Clone, Debug)]
pub struct MetaBody {
    set: TrackerSet,
    profile: Option<SupervisorProfile>,
    skeleton_checks: bool,
    skeleton: Option<MetaSkeleton>,
    supervisors: [Supervisor; ROLES],
    confidence: f32,
    /// Last published poses, for the velocities.
    published: [Option<Transform>; ROLES],
    published_ns: u64,
}

impl MetaBody {
    /// `profile` is setting 46; `None` publishes the raw poses.
    pub fn new(set: TrackerSet, profile: Option<SupervisorProfile>) -> Self {
        Self {
            set,
            profile,
            skeleton_checks: true,
            skeleton: None,
            supervisors: core::array::from_fn(|_| {
                Supervisor::new(profile.unwrap_or_default().config())
            }),
            confidence: 0.0,
            published: [None; ROLES],
            published_ns: 0,
        }
    }

    /// Every role is supervised all the time, so a tracker added here comes
    /// out right away.
    pub fn set_trackers(&mut self, set: TrackerSet) {
        self.set = set;
    }

    /// Changes the profile; the held poses carry on. Turning the supervisor
    /// on starts it clean, because it was not seeing the samples.
    pub fn set_profile(&mut self, profile: Option<SupervisorProfile>) {
        if self.profile == profile {
            return;
        }
        let was_off = self.profile.is_none();
        self.profile = profile;
        if let Some(profile) = profile {
            for s in &mut self.supervisors {
                s.reconfigure(profile.config());
                if was_off {
                    s.reset();
                }
            }
        }
    }

    /// Reach and floor checks, on by default.
    pub fn set_skeleton_checks(&mut self, on: bool) {
        self.skeleton_checks = on;
    }

    /// The trackers carry on when the skeleton changes: the axes are the same
    /// and only the lengths are new.
    pub fn set_skeleton(&mut self, skeleton: MetaSkeleton) {
        self.skeleton = Some(skeleton);
    }

    pub const fn skeleton(&self) -> Option<&MetaSkeleton> {
        self.skeleton.as_ref()
    }

    /// Drops the poses (new session or reference space); keeps the settings
    /// and the skeleton.
    pub fn reset(&mut self) {
        for s in &mut self.supervisors {
            s.reset();
        }
        self.published = [None; ROLES];
        self.published_ns = 0;
    }

    pub const fn metrics(&self, role: TrackerRole) -> &SupervisorMetrics {
        self.supervisors[slot(role)].metrics()
    }

    /// Takes one sample. `None` without a skeleton.
    pub fn update(&mut self, input: &MetaBodyInput) -> Option<MetaBodyFrame> {
        let skeleton = self.skeleton?;
        let mut samples = TrackerRole::ALL.map(|role| {
            let (pose, flags) = skeleton.tracker(role, &input.joints);
            SupervisorSample {
                pose,
                flags: if input.active { flags } else { 0 },
                confidence: input.confidence,
                implausible: None,
            }
        });
        if self.profile.is_none() {
            return Some(self.raw_frame(input, &samples));
        }

        // The waist goes first: the others are measured from it, unless it is
        // the one that fails.
        let waist = samples[slot(TrackerRole::Waist)];
        let first = self.supervisors[slot(TrackerRole::Waist)].update(input.time_ns, &waist);
        if first.reason == SupervisorReason::Reordered {
            // The whole sample is old.
            return Some(self.tick_frame());
        }
        if self.skeleton_checks {
            let waist = (!first.held && first.pose.is_some()).then_some(waist.pose.position);
            check_body(&skeleton, &mut samples, waist, input.floor_y);
        }
        self.confidence = if input.confidence.is_finite() {
            input.confidence.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let supervisors = &mut self.supervisors;
        let results = TrackerRole::ALL.map(|role| {
            if role == TrackerRole::Waist {
                first
            } else {
                supervisors[slot(role)].update(input.time_ns, &samples[slot(role)])
            }
        });
        Some(self.frame(input.time_ns, &results))
    }

    /// The trackers at `time_ns` (same clock as the samples) when no sample
    /// came: after a few frames they count as held. `None` without a skeleton
    /// or with the supervisor off, when nothing stands in for a missing pose.
    pub fn tick(&mut self, time_ns: u64) -> Option<MetaBodyFrame> {
        if self.skeleton.is_none() || self.profile.is_none() {
            return None;
        }
        let time_ns = time_ns.max(self.published_ns);
        let supervisors = &mut self.supervisors;
        let results = TrackerRole::ALL.map(|role| supervisors[slot(role)].tick(time_ns));
        Some(self.frame(time_ns, &results))
    }

    fn tick_frame(&mut self) -> MetaBodyFrame {
        let now = self.published_ns;
        let supervisors = &mut self.supervisors;
        let results = TrackerRole::ALL.map(|role| supervisors[slot(role)].tick(now));
        self.frame(now, &results)
    }

    /// Supervisor off: what Meta says, as long as it is a pose.
    fn raw_frame(
        &mut self,
        input: &MetaBodyInput,
        samples: &[SupervisorSample; ROLES],
    ) -> MetaBodyFrame {
        let valid = BODY_JOINT_ORIENTATION_VALID | BODY_JOINT_POSITION_VALID;
        self.confidence = input.confidence;
        let results = samples.map(|s| {
            let good = s.flags & valid == valid
                && s.pose.is_finite()
                && (s.pose.rotation.length() - 1.0).abs() < 0.1;
            Supervised {
                state: if good {
                    SupervisorState::Tracking
                } else {
                    SupervisorState::WarmingUp
                },
                reason: if good {
                    SupervisorReason::Accepted
                } else {
                    SupervisorReason::InvalidFlags
                },
                pose: good.then(|| Transform::new(s.pose.position, s.pose.rotation.normalize())),
                held: false,
                stale: false,
            }
        });
        self.frame(input.time_ns, &results)
    }

    fn frame(&mut self, time_ns: u64, results: &[Supervised; ROLES]) -> MetaBodyFrame {
        let gap = time_ns.saturating_sub(self.published_ns);
        let dt = (gap > 0 && gap <= MAX_VELOCITY_GAP_NS).then_some(gap as f32 * 1.0e-9);
        let mut trackers = Vec::with_capacity(usize::from(self.set.count()));
        for role in TrackerRole::ALL {
            let result = &results[slot(role)];
            let previous = core::mem::replace(&mut self.published[slot(role)], result.pose);
            let Some(pose) = result.pose.filter(|_| self.set.contains(role)) else {
                continue;
            };
            let (linear_velocity, angular_velocity) = match (previous, dt) {
                // A held tracker must not drift with the extrapolation of the
                // game.
                (Some(previous), Some(dt)) if !result.held => velocities(&previous, &pose, dt),
                _ => (Vec3::ZERO, Vec3::ZERO),
            };
            trackers.push(SupervisedTracker {
                tracker: TrackerPose {
                    role,
                    pose,
                    linear_velocity,
                    angular_velocity,
                    confidence: self.confidence,
                    planted: false,
                },
                state: result.state,
                reason: result.reason,
                held: result.held,
                stale: result.stale,
            });
        }
        self.published_ns = time_ns;
        MetaBodyFrame { time_ns, trackers }
    }
}

/// Flags the samples that cannot belong to this body. `waist` is the live
/// waist, when it can be trusted.
fn check_body(
    skeleton: &MetaSkeleton,
    samples: &mut [SupervisorSample; ROLES],
    waist: Option<Vec3>,
    floor_y: Option<f32>,
) {
    use TrackerRole::*;
    let under = |s: &SupervisorSample, floor: f32| s.pose.position.y < floor - FLOOR_SLACK_M;
    // Both feet under the floor: it is the floor that is wrong (recentred, a
    // step down), and holding both legs would freeze them for good.
    let floor_y = floor_y.filter(|&floor| {
        !(under(&samples[slot(LeftFoot)], floor) && under(&samples[slot(RightFoot)], floor))
    });
    for role in TrackerRole::ALL {
        let sample = &mut samples[slot(role)];
        let too_far = waist.is_some_and(|waist| {
            role != Waist
                && sample.pose.position.distance(waist) > skeleton.reach[slot(role)] * REACH_FACTOR
        });
        let leg = matches!(role, LeftFoot | RightFoot | LeftKnee | RightKnee);
        if too_far {
            sample.implausible = Some(SupervisorReason::OutOfReach);
        } else if leg && floor_y.is_some_and(|floor| under(sample, floor)) {
            sample.implausible = Some(SupervisorReason::BelowFloor);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use snail_core::BODY_JOINT_KNOWN_FLAGS;
    use TrackerRole::*;

    const FRAME_NS: u64 = 11_000_000;
    type Rest = [([f32; 3], [f32; 4]); META_BODY_JOINT_COUNT];

    /// Standing T-pose positions, facing -Z.
    fn t_pose_position(joint: J) -> Vec3 {
        let (x, y, z) = match joint {
            J::Hips => (0.0, 0.95, 0.0),
            J::SpineMiddle => (0.0, 1.15, 0.0),
            J::Chest => (0.0, 1.30, 0.0),
            J::Neck => (0.0, 1.48, 0.0),
            J::Head => (0.0, 1.58, 0.0),
            J::LeftArmUpper => (-0.18, 1.42, 0.0),
            J::LeftArmLower => (-0.46, 1.42, 0.0),
            J::RightArmUpper => (0.18, 1.42, 0.0),
            J::RightArmLower => (0.46, 1.42, 0.0),
            J::LeftUpperLeg => (-0.09, 0.90, 0.0),
            J::LeftLowerLeg => (-0.09, 0.50, 0.0),
            J::LeftFootAnkle => (-0.09, 0.08, 0.0),
            J::LeftFootBall => (-0.09, 0.02, -0.13),
            J::RightUpperLeg => (0.09, 0.90, 0.0),
            J::RightLowerLeg => (0.09, 0.50, 0.0),
            J::RightFootAnkle => (0.09, 0.08, 0.0),
            J::RightFootBall => (0.09, 0.02, -0.13),
        };
        Vec3::new(x, y, z)
    }

    /// Joint axes as arbitrary as they get: a different one per joint.
    fn joint_axes(joint: J) -> Quat {
        let i = joint.index() as f32;
        Quat::from_axis_angle(Vec3::new(i.sin(), 1.0 - 0.1 * i, i.cos()), 0.4 + i)
    }

    /// The rest pose, in a skeleton space turned by `space`.
    fn rest_in(space: Quat) -> Rest {
        J::ALL.map(|j| {
            (
                space.rotate(t_pose_position(j)).to_array(),
                (space * joint_axes(j)).to_array(),
            )
        })
    }

    #[test]
    fn t_pose_hangs_from_the_eyes_whatever_the_skeleton_space() {
        for space in [
            Quat::IDENTITY,
            Quat::from_axis_angle(Vec3::new(1.0, 0.3, -0.2), 1.9),
        ] {
            let skeleton = MetaSkeleton::from_rest_pose(&rest_in(space)).unwrap();
            let pose = skeleton.t_pose(TrackerSet::Eight);
            assert_eq!(pose.len(), 8);
            for tracker in &pose {
                let joint = sources(tracker.role).0;
                let expected = t_pose_position(joint) - t_pose_position(J::Head) - HEAD_TO_EYES;
                assert!(
                    tracker.pose.position.distance(expected) < 1e-3,
                    "{:?}: {:?} vs {expected:?}",
                    tracker.role,
                    tracker.pose.position
                );
                assert_eq!(tracker.linear_velocity, Vec3::ZERO);
            }
            let waist = pose.iter().find(|t| t.role == TrackerRole::Waist).unwrap();
            let up = waist.pose.rotation.rotate(Vec3::UP);
            assert!(up.distance(Vec3::UP) < 1e-3, "{up:?}");
            assert_eq!(skeleton.t_pose(TrackerSet::Three).len(), 3);
        }
    }

    pub(crate) fn skeleton() -> MetaSkeleton {
        MetaSkeleton::from_rest_pose(&rest_in(Quat::IDENTITY)).unwrap()
    }

    /// A live body: each bone turned from the T-pose by `turn(joint)` (world
    /// axes), positions chained from the hips at `hips`.
    fn body(hips: Vec3, turn: impl Fn(J) -> Quat) -> [MetaBodyJointSample; META_BODY_JOINT_COUNT] {
        let parent = |j: J| match j {
            J::Hips => None,
            J::SpineMiddle | J::LeftUpperLeg | J::RightUpperLeg => Some(J::Hips),
            J::Chest => Some(J::SpineMiddle),
            J::Neck | J::LeftArmUpper | J::RightArmUpper => Some(J::Chest),
            J::Head => Some(J::Neck),
            J::LeftArmLower => Some(J::LeftArmUpper),
            J::RightArmLower => Some(J::RightArmUpper),
            J::LeftLowerLeg => Some(J::LeftUpperLeg),
            J::RightLowerLeg => Some(J::RightUpperLeg),
            J::LeftFootAnkle => Some(J::LeftLowerLeg),
            J::RightFootAnkle => Some(J::RightLowerLeg),
            J::LeftFootBall => Some(J::LeftFootAnkle),
            J::RightFootBall => Some(J::RightFootAnkle),
        };
        let mut at = [Vec3::ZERO; META_BODY_JOINT_COUNT];
        J::ALL.map(|j| {
            let position = parent(j).map_or(hips, |p| {
                at[p.index()] + turn(p).rotate(t_pose_position(j) - t_pose_position(p))
            });
            at[j.index()] = position;
            MetaBodyJointSample {
                position: position.to_array(),
                orientation: (turn(j) * joint_axes(j)).to_array(),
                flags: BODY_JOINT_KNOWN_FLAGS,
            }
        })
    }

    fn standing() -> [MetaBodyJointSample; META_BODY_JOINT_COUNT] {
        body(Vec3::new(0.0, 0.95, 0.0), |_| Quat::IDENTITY)
    }

    fn pitch(degrees: f32) -> Quat {
        Quat::from_axis_angle(Vec3::RIGHT, degrees.to_radians())
    }

    fn input(frame: u64, joints: [MetaBodyJointSample; META_BODY_JOINT_COUNT]) -> MetaBodyInput {
        MetaBodyInput {
            time_ns: (100 + frame) * FRAME_NS,
            active: true,
            confidence: 1.0,
            floor_y: Some(0.0),
            joints,
        }
    }

    fn meta(set: TrackerSet) -> MetaBody {
        let mut m = MetaBody::new(set, Some(SupervisorProfile::Balanced));
        m.set_skeleton(skeleton());
        m
    }

    fn first_frame(joints: [MetaBodyJointSample; META_BODY_JOINT_COUNT]) -> MetaBodyFrame {
        let frame = meta(TrackerSet::Eight).update(&input(0, joints)).unwrap();
        assert_eq!(frame.trackers.len(), 8);
        assert!(frame.trackers.iter().all(|t| !t.held), "{frame:?}");
        frame
    }

    fn pose(frame: &MetaBodyFrame, role: TrackerRole) -> Transform {
        frame.tracker(role).unwrap().tracker.pose
    }

    #[track_caller]
    fn near(a: Vec3, b: Vec3) {
        assert!(a.distance(b) < 1.0e-3, "{a:?} {b:?}");
    }

    #[test]
    fn standing_trackers_are_upright_whatever_the_joint_axes() {
        let frame = first_frame(standing());
        for role in [Waist, Chest, LeftFoot, RightFoot, LeftKnee, RightKnee] {
            let q = pose(&frame, role).rotation;
            near(q.up(), Vec3::UP);
            near(q.forward(), Vec3::FORWARD);
        }
        near(pose(&frame, LeftElbow).rotation.up(), Vec3::RIGHT);
        near(pose(&frame, RightElbow).rotation.up(), -Vec3::RIGHT);
        near(pose(&frame, LeftElbow).rotation.forward(), Vec3::BACK);
        near(pose(&frame, Waist).position, t_pose_position(J::Hips));
        near(pose(&frame, Chest).position, t_pose_position(J::Chest));
        near(
            pose(&frame, LeftKnee).position,
            t_pose_position(J::LeftLowerLeg),
        );
        near(
            pose(&frame, RightFoot).position,
            t_pose_position(J::RightFootAnkle),
        );
        near(
            pose(&frame, RightElbow).position,
            t_pose_position(J::RightArmLower),
        );
    }

    #[test]
    fn the_skeleton_space_does_not_matter() {
        let space = Quat::from_axis_angle(Vec3::new(1.0, 0.3, -0.5), 1.9);
        let turned = MetaSkeleton::from_rest_pose(&rest_in(space)).unwrap();
        let mut m = meta(TrackerSet::Eight);
        m.set_skeleton(turned);
        // Live poses are in the world: the joint axes there are the rest ones
        // turned back.
        let mut joints = standing();
        for (joint, rest) in joints.iter_mut().zip(rest_in(space)) {
            joint.orientation = (space.conjugate() * Quat::from_array(rest.1)).to_array();
        }
        let frame = m.update(&input(0, joints)).unwrap();
        near(pose(&frame, Waist).rotation.forward(), Vec3::FORWARD);
        near(pose(&frame, LeftFoot).rotation.up(), Vec3::UP);
    }

    #[test]
    fn turned_body_turns_every_tracker() {
        let yaw = Quat::from_yaw(1.2);
        let frame = first_frame(body(Vec3::new(1.0, 0.95, -2.0), |_| yaw));
        for role in [Waist, Chest, LeftFoot, RightKnee] {
            near(pose(&frame, role).rotation.forward(), Vec3::from_yaw(1.2));
        }
    }

    #[test]
    fn sitting_thighs_are_level_and_feet_flat() {
        let frame = first_frame(body(Vec3::new(0.0, 0.50, 0.0), |j| match j {
            J::LeftUpperLeg | J::RightUpperLeg => pitch(90.0),
            _ => Quat::IDENTITY,
        }));
        for role in [LeftKnee, RightKnee] {
            // Up the thigh: from the knee back to the hip.
            near(pose(&frame, role).rotation.up(), Vec3::BACK);
            near(pose(&frame, role).rotation.forward(), Vec3::UP);
        }
        near(pose(&frame, LeftFoot).rotation.up(), Vec3::UP);
        near(pose(&frame, Waist).rotation.up(), Vec3::UP);
        assert!(pose(&frame, LeftKnee).position.z < -0.35);
    }

    #[test]
    fn lying_on_the_back_turns_the_trackers_up() {
        let frame = first_frame(body(Vec3::new(0.0, 0.12, 0.0), |_| pitch(90.0)));
        for role in [Waist, Chest, LeftFoot, LeftKnee] {
            near(pose(&frame, role).rotation.forward(), Vec3::UP);
            near(pose(&frame, role).rotation.up(), Vec3::BACK);
        }
    }

    #[test]
    fn kneeling_keeps_the_thighs_upright_and_the_toes_back() {
        let frame = first_frame(body(Vec3::new(0.0, 0.52, 0.0), |j| match j {
            J::LeftLowerLeg | J::RightLowerLeg => pitch(-90.0),
            J::LeftFootAnkle | J::RightFootAnkle => pitch(-170.0),
            _ => Quat::IDENTITY,
        }));
        near(pose(&frame, LeftKnee).rotation.up(), Vec3::UP);
        assert!(pose(&frame, LeftKnee).position.y < 0.15);
        assert!(pose(&frame, LeftFoot).rotation.up().y < -0.9);
        assert!(pose(&frame, LeftFoot).position.z > 0.3);
    }

    #[test]
    fn each_set_publishes_its_roles_and_changing_it_needs_no_warm_up() {
        let mut m = meta(TrackerSet::Three);
        for (i, set) in [TrackerSet::Three, TrackerSet::Six, TrackerSet::Eight]
            .into_iter()
            .enumerate()
        {
            m.set_trackers(set);
            let frame = m.update(&input(i as u64, standing())).unwrap();
            assert_eq!(frame.trackers.len(), usize::from(set.count()));
            assert!(set.roles().iter().all(|r| frame.tracker(*r).is_some()));
        }
    }

    #[test]
    fn nothing_comes_out_without_a_skeleton() {
        let mut m = MetaBody::new(TrackerSet::Eight, None);
        assert_eq!(m.update(&input(0, standing())), None);
        assert_eq!(m.tick(0), None);
        let mut flat = rest_in(Quat::IDENTITY);
        assert!(MetaSkeleton::from_rest_pose(&flat).is_some());
        flat[J::RightUpperLeg.index()] = flat[J::LeftUpperLeg.index()];
        assert_eq!(MetaSkeleton::from_rest_pose(&flat), None);
        let mut broken = rest_in(Quat::IDENTITY);
        broken[J::Head.index()].0[1] = f32::NAN;
        assert_eq!(MetaSkeleton::from_rest_pose(&broken), None);
    }

    #[test]
    fn one_bad_foot_is_held_and_the_rest_stay_live() {
        let mut m = meta(TrackerSet::Eight);
        m.update(&input(0, standing()));
        for i in 1..60 {
            // The body walks ahead; the left foot flies off.
            let hips = Vec3::new(0.0, 0.95, -0.01 * i as f32);
            let mut joints = body(hips, |_| Quat::IDENTITY);
            joints[J::LeftFootAnkle.index()].position = [-3.0, 1.5, 2.0];
            let frame = m.update(&input(i, joints)).unwrap();
            for t in &frame.trackers {
                let foot = t.tracker.role == LeftFoot;
                assert_eq!(t.held, foot, "{:?}", t.tracker.role);
            }
            let foot = frame.tracker(LeftFoot).unwrap();
            near(
                foot.tracker.pose.position,
                t_pose_position(J::LeftFootAnkle),
            );
            assert_eq!(foot.tracker.linear_velocity, Vec3::ZERO);
            assert_eq!(foot.reason, SupervisorReason::OutOfReach);
        }
        assert!(pose(&m.tick(0).unwrap(), Waist).position.z < -0.5);
    }

    #[test]
    fn a_foot_through_the_floor_is_held_but_a_wrong_floor_is_ignored() {
        let mut m = meta(TrackerSet::Three);
        m.update(&input(0, standing()));
        let mut joints = standing();
        joints[J::LeftFootAnkle.index()].position[1] = -0.06;
        let frame = m.update(&input(20, joints)).unwrap();
        assert_eq!(
            frame.tracker(LeftFoot).unwrap().reason,
            SupervisorReason::BelowFloor
        );
        assert!(!frame.tracker(RightFoot).unwrap().held);

        let mut m = meta(TrackerSet::Three);
        let mut wrong = input(0, standing());
        wrong.floor_y = Some(0.5);
        let frame = m.update(&wrong).unwrap();
        assert_eq!(frame.trackers.len(), 3);
    }

    #[test]
    fn a_bad_waist_does_not_take_the_others_with_it() {
        let mut m = meta(TrackerSet::Six);
        m.update(&input(0, standing()));
        let mut joints = standing();
        joints[J::Hips.index()].position = [5.0, 0.95, 0.0];
        let frame = m.update(&input(1, joints)).unwrap();
        for t in &frame.trackers {
            assert_eq!(t.held, t.tracker.role == Waist, "{:?}", t.tracker.role);
        }
    }

    #[test]
    fn inactive_body_and_silence_hold_every_tracker() {
        let mut m = meta(TrackerSet::Six);
        m.update(&input(0, standing()));
        let mut off = input(1, standing());
        off.active = false;
        let frame = m.update(&off).unwrap();
        assert!(frame.trackers.len() == 6 && frame.trackers.iter().all(|t| t.held && !t.stale));
        let frame = m.tick(200 * FRAME_NS).unwrap();
        assert!(frame.trackers.len() == 6 && frame.trackers.iter().all(|t| t.stale));
        m.reset();
        assert!(m.tick(201 * FRAME_NS).unwrap().trackers.is_empty());
    }

    #[test]
    fn an_old_sample_is_ignored_whole() {
        let mut m = meta(TrackerSet::Six);
        let now = m.update(&input(5, standing())).unwrap();
        let frame = m
            .update(&input(
                4,
                body(Vec3::new(9.0, 0.95, 0.0), |_| Quat::IDENTITY),
            ))
            .unwrap();
        assert_eq!(frame.time_ns, now.time_ns);
        assert!(frame.trackers.iter().all(|t| !t.held));
        assert_eq!(pose(&frame, Waist), pose(&now, Waist));
        assert_eq!(m.metrics(LeftFoot).rejected, 0);
    }

    #[test]
    fn supervisor_off_passes_the_raw_pose_and_never_a_broken_one() {
        let mut m = MetaBody::new(TrackerSet::Three, None);
        m.set_skeleton(skeleton());
        m.update(&input(0, standing()));
        let mut joints = standing();
        joints[J::LeftFootAnkle.index()].position = [-3.0, 1.5, 2.0];
        joints[J::RightFootAnkle.index()].position[0] = f32::INFINITY;
        let frame = m.update(&input(1, joints)).unwrap();
        near(pose(&frame, LeftFoot).position, Vec3::new(-3.0, 1.5, 2.0));
        assert!(frame.tracker(RightFoot).is_none());
        // Back on: it starts from the live pose, not from an old one.
        m.set_profile(Some(SupervisorProfile::Stable));
        let frame = m.update(&input(2, standing())).unwrap();
        assert!(frame.trackers.iter().all(|t| !t.held));
    }

    #[test]
    fn velocities_follow_the_published_motion() {
        let mut m = meta(TrackerSet::Three);
        let mut last = MetaBodyFrame::default();
        for i in 0..90 {
            let hips = Vec3::new(0.0, 0.95, -0.011 * i as f32);
            last = m.update(&input(i, body(hips, |_| Quat::IDENTITY))).unwrap();
        }
        let v = last.tracker(Waist).unwrap().tracker.linear_velocity;
        assert!(v.distance(Vec3::new(0.0, 0.0, -1.0)) < 0.02, "{v:?}");
    }
}
