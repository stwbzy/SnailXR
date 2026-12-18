//! Meta body source (plan `FBT_META_XR_PLAN.md`, MF-4): turns the joints the
//! headset sends into supervised trackers.
//!
//! [`crate::body::BodyService`] owns the [`MetaBodyDriver`] next to the
//! estimator and does everything both share: sessions, recenters, VRChat's
//! T-pose, status and the body block. The driver only knows the headset's
//! clock: the head pose and the joints of one frame carry the same time.
//!
//! When the headset cannot give a body for a while (the system menu is open)
//! or the space changes, the last body is frozen and hangs from the head
//! ([`HeadAnchor`]), hands included and feet on the floor, until live joints
//! are back. Kneeling or lying down meanwhile is guessed ([`BodyGuess`]).

use snail_body::{BodyGuess, Glide, HeadAnchor, LegLock, LegLockMode, TrackerRole, TrackerSet};
use snail_body::{MetaBody, MetaBodyInput, MetaSkeleton, SupervisedTracker, SupervisorProfile};
use snail_body::{Transform, Vec3};
use snail_core::{MetaBodyJointSample, Pose, META_BODY_JOINT_COUNT};
use snail_local_ipc::TouchPlusControllerState;
use snail_protocol::{
    tracker_place, BodyCalibration, BodyFidelity, BodyJointsPacket, BodySkeleton, TrackerEntry,
    TrackerHealth,
};

/// Without joints for this long the supervisor starts standing in for them;
/// until then the last block is still fresh.
const JOINTS_GRACE_NS: u64 = 35_000_000;
/// Without joints for this long nobody is being tracked any more and the
/// trackers disconnect, instead of holding a pose for ever.
const SILENCE_NS: u64 = 2_000_000_000;
/// The same with the supervisor off, when nothing stands in for them.
const SILENCE_RAW_NS: u64 = 500_000_000;

/// Settings of the Meta body source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MetaBodyConfig {
    pub trackers: TrackerSet,
    /// `None` publishes what Meta says, unsupervised: no calm hold either.
    pub profile: Option<SupervisorProfile>,
    pub leg_lock: LegLockMode,
}

/// What a head sample without new joints means for the body block.
#[derive(Clone, Debug, PartialEq)]
pub enum MetaTick {
    /// The last published trackers stand.
    Keep,
    /// The supervisor stands in for the missing joints.
    Hold(Vec<SupervisedTracker>),
    /// Nothing to publish.
    Lost,
}

/// Last head sample, the context joints are published in.
#[derive(Clone, Copy, Debug)]
pub struct MetaHead {
    pub pose: Option<Transform>,
    pub headset_ns: u64,
    pub pc_ns: u64,
    pub generation: u32,
    pub sequence: u32,
}

impl MetaHead {
    /// PC time of `headset_ns`, close to this sample.
    pub fn to_pc(&self, headset_ns: u64) -> u64 {
        if headset_ns >= self.headset_ns {
            self.pc_ns.saturating_add(headset_ns - self.headset_ns)
        } else {
            self.pc_ns.saturating_sub(self.headset_ns - headset_ns)
        }
    }
}

/// State for `body status` and the headset.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MetaBodyStatus {
    pub calibration: BodyCalibration,
    pub fidelity: BodyFidelity,
    /// Roles published, bit `TrackerRole::id() - 1`.
    pub active: u8,
    /// Of those, the ones the supervisor holds at their last good pose.
    pub held: u8,
}

impl MetaBodyStatus {
    /// The trackers as the headset lists them.
    pub fn entries(&self) -> Vec<TrackerEntry> {
        TrackerRole::ALL
            .into_iter()
            .filter(|role| self.active & bit(*role) != 0)
            .map(|role| TrackerEntry {
                role: place(role),
                health: if self.held & bit(role) != 0 {
                    TrackerHealth::Held
                } else {
                    TrackerHealth::Ok
                },
                battery_percent: None,
                tps: 0,
            })
            .collect()
    }
}

const fn bit(role: TrackerRole) -> u8 {
    1 << (role.id() - 1)
}

/// Where the headset's tracker list shows `role`.
const fn place(role: TrackerRole) -> u8 {
    match role {
        TrackerRole::Waist => tracker_place::WAIST,
        TrackerRole::Chest => tracker_place::CHEST,
        TrackerRole::LeftFoot => tracker_place::LEFT_FOOT,
        TrackerRole::RightFoot => tracker_place::RIGHT_FOOT,
        TrackerRole::LeftKnee => tracker_place::LEFT_UPPER_LEG,
        TrackerRole::RightKnee => tracker_place::RIGHT_UPPER_LEG,
        TrackerRole::LeftElbow => tracker_place::LEFT_UPPER_ARM,
        TrackerRole::RightElbow => tracker_place::RIGHT_UPPER_ARM,
    }
}

/// The body frozen while there is no live one.
#[derive(Clone, Debug)]
struct Frozen {
    /// Poses as they were, in the current space.
    trackers: Vec<SupervisedTracker>,
    anchor: HeadAnchor,
    /// What the head alone says of the posture since then.
    guess: Option<BodyGuess>,
    /// Controllers as they were when the system menu opened.
    hands: Option<[TouchPlusControllerState; 2]>,
}

impl Frozen {
    /// Returns what carries the old space into the new one.
    fn change_space(&mut self, head: Transform) -> Transform {
        let space = self.anchor.change_space(head);
        for t in &mut self.trackers {
            t.tracker.pose = space * t.tracker.pose;
        }
        for hand in self.hands.iter_mut().flatten() {
            let moved = space * Transform::from_pose(&hand.sample.pose);
            put(hand, &moved);
        }
        if let Some(guess) = &mut self.guess {
            guess.change_space(&space);
        }
        space
    }

    /// The trackers where the head takes them.
    fn shown(&self) -> Vec<SupervisedTracker> {
        let mut trackers = self.trackers.clone();
        self.anchor
            .place(&mut trackers, &mut [], self.guess.as_ref());
        trackers
    }

    /// The controllers, with them.
    fn shown_hands(&self) -> Option<[TouchPlusControllerState; 2]> {
        let mut hands = self.hands?;
        let mut poses = hands.map(|hand| Transform::from_pose(&hand.sample.pose));
        self.anchor
            .place(&mut self.trackers.clone(), &mut poses, self.guess.as_ref());
        for (hand, pose) in hands.iter_mut().zip(&poses) {
            put(hand, pose);
        }
        Some(hands)
    }
}

/// Moves a controller, which stays still.
fn put(hand: &mut TouchPlusControllerState, moved: &Transform) {
    hand.sample.pose = Pose {
        position: moved.position.to_array(),
        orientation: moved.rotation.normalize().to_array(),
        ..Pose::IDENTITY
    };
}

#[derive(Debug)]
pub struct MetaBodyDriver {
    config: MetaBodyConfig,
    body: MetaBody,
    /// Cleared while the user is away: joints wait for the next head sample.
    head: Option<MetaHead>,
    last_joints_ns: Option<u64>,
    /// Reference space of `last` and `frozen`.
    space: Option<u32>,
    /// Last trackers published from live joints, and the head they went with.
    last: Vec<SupervisedTracker>,
    last_head: Option<Transform>,
    /// The headset says another app has the focus.
    paused: bool,
    frozen: Option<Frozen>,
    /// From where the body was when the live one came back.
    returning: Option<Glide>,
    leg_lock: LegLock,
    /// Latest controllers with the app in focus.
    live_hands: Option<[TouchPlusControllerState; 2]>,
    status: MetaBodyStatus,
}

impl MetaBodyDriver {
    pub fn new(config: MetaBodyConfig, skeleton: Option<MetaSkeleton>) -> Self {
        let mut body = MetaBody::new(config.trackers, config.profile);
        if let Some(skeleton) = skeleton {
            body.set_skeleton(skeleton);
        }
        let mut leg_lock = LegLock::new(config.leg_lock);
        leg_lock.set_calm(config.profile.is_some());
        Self {
            config,
            body,
            head: None,
            last_joints_ns: None,
            space: None,
            last: Vec::new(),
            last_head: None,
            paused: false,
            frozen: None,
            returning: None,
            leg_lock,
            live_hands: None,
            status: MetaBodyStatus::default(),
        }
    }

    pub const fn config(&self) -> &MetaBodyConfig {
        &self.config
    }

    pub const fn status(&self) -> MetaBodyStatus {
        self.status
    }

    pub const fn head(&self) -> Option<&MetaHead> {
        self.head.as_ref()
    }

    pub fn set_config(&mut self, config: MetaBodyConfig) {
        self.body.set_trackers(config.trackers);
        self.body.set_profile(config.profile);
        self.leg_lock.set_mode(config.leg_lock);
        self.leg_lock.set_calm(config.profile.is_some());
        self.last
            .retain(|t| config.trackers.contains(t.tracker.role));
        if let Some(frozen) = &mut self.frozen {
            frozen
                .trackers
                .retain(|t| config.trackers.contains(t.tracker.role));
        }
        self.config = config;
    }

    pub fn set_skeleton(&mut self, skeleton: MetaSkeleton) {
        self.body.set_skeleton(skeleton);
    }

    /// The T-pose of this user, from the eyes; `None` before the skeleton.
    pub fn t_pose(&self) -> Option<Vec<snail_body::TrackerPose>> {
        self.body
            .skeleton()
            .map(|skeleton| skeleton.t_pose(self.config.trackers))
    }

    /// Forgets every pose (new session): the supervisors start over and joints
    /// wait for a head sample.
    pub fn reset(&mut self) {
        self.body.reset();
        self.head = None;
        self.last_joints_ns = None;
        self.space = None;
        self.last.clear();
        self.last_head = None;
        self.paused = false;
        self.frozen = None;
        self.returning = None;
        self.leg_lock.reset();
        self.live_hands = None;
        self.status.active = 0;
        self.status.held = 0;
    }

    /// The tracking stops for a while (headset off, app in the background):
    /// the body waits, frozen, for the next head sample.
    pub fn suspend(&mut self) {
        self.freeze();
        self.head = None;
        self.last_joints_ns = None;
        self.paused = false;
        self.status.active = 0;
        self.status.held = 0;
    }

    /// The game measures the body: the legs go free.
    pub fn release_legs(&mut self) {
        self.leg_lock.reset();
    }

    /// Freezes the last body, if there is one.
    fn freeze(&mut self) {
        let Some(head) = self.last_head else { return };
        if self.frozen.is_some() || self.last.is_empty() {
            return;
        }
        let mut trackers = self.last.clone();
        for t in &mut trackers {
            t.held = true;
            t.stale = true;
            t.tracker.linear_velocity = Vec3::ZERO;
            t.tracker.angular_velocity = Vec3::ZERO;
        }
        self.frozen = Some(Frozen {
            trackers,
            anchor: HeadAnchor::new(head),
            guess: self.body.skeleton().and_then(|s| BodyGuess::new(s, &head)),
            hands: None,
        });
        self.returning = None;
        // What comes next may be anywhere.
        self.body.reset();
    }

    /// Takes the frozen body where `head` is.
    fn follow(&mut self, head: &MetaHead) {
        let Some(pose) = head.pose else { return };
        if self.space != Some(head.generation) {
            if self.space.is_some() {
                self.freeze();
            }
            self.space = Some(head.generation);
            if let Some(frozen) = &mut self.frozen {
                let space = frozen.change_space(pose);
                self.leg_lock.change_space(space);
            }
        } else if let Some(frozen) = &mut self.frozen {
            frozen.anchor.follow(pose);
        }
        if let Some(guess) = self.frozen.as_mut().and_then(|f| f.guess.as_mut()) {
            guess.follow(&pose, head.headset_ns);
        }
    }

    /// The controllers of the sample of `head`. Behind the system menu the
    /// headset repeats where they were: they go with the body instead, or the
    /// arms would stretch.
    pub fn hold_hands(&mut self, head: &MetaHead, controllers: &mut [TouchPlusControllerState; 2]) {
        self.follow(head);
        let Some(frozen) = self.frozen.as_ref().filter(|_| self.paused) else {
            self.live_hands = Some(*controllers);
            return;
        };
        let Some(hands) = frozen.shown_hands() else {
            return;
        };
        for (controller, held) in controllers.iter_mut().zip(hands) {
            if held.connected {
                controller.connected = true;
                controller.sample = held.sample;
            }
        }
    }

    /// New joints; `None` when they belong to another space or nobody's head
    /// is tracked.
    pub fn joints(&mut self, packet: &BodyJointsPacket) -> Option<Vec<SupervisedTracker>> {
        let head = self.head?;
        if packet.reference_space_generation != head.generation {
            return None;
        }
        if self.space != Some(head.generation) {
            return None;
        }
        let time_ns = packet.pose_time.as_nanos();
        self.paused = packet.paused;
        if packet.paused {
            self.freeze();
            if let Some(frozen) = &mut self.frozen {
                frozen.hands = frozen.hands.or(self.live_hands);
                self.last_joints_ns = Some(self.last_joints_ns.map_or(time_ns, |t| t.max(time_ns)));
            }
            // The head samples publish the frozen body.
            return None;
        }
        self.status.calibration = packet.calibration;
        self.status.fidelity = packet.fidelity;
        let frame = self.body.update(&MetaBodyInput {
            time_ns,
            active: packet.active,
            confidence: f32::from(packet.confidence) / 100.0,
            // The headset sends poses in its floor-level space.
            floor_y: Some(0.0),
            joints: samples(packet),
        })?;
        self.last_joints_ns = Some(self.last_joints_ns.map_or(time_ns, |t| t.max(time_ns)));
        let mut trackers = frame.trackers;
        if let Some(frozen) = &self.frozen {
            let back = |t: &SupervisedTracker| {
                trackers
                    .iter()
                    .any(|live| live.tracker.role == t.tracker.role && !live.held)
            };
            if !frozen.trackers.iter().all(back) {
                return None;
            }
            let from = frozen.shown();
            let from = from.iter().map(|t| (t.tracker.role, t.tracker.pose));
            self.returning = Some(Glide::new(from.collect(), time_ns));
            self.frozen = None;
            if let Some(pose) = &head.pose {
                self.leg_lock.resume(pose);
            }
        }
        if let Some(pose) = &head.pose {
            self.leg_lock.apply(&mut trackers, pose, time_ns);
        }
        let returning = self.returning.as_ref();
        if returning.is_some_and(|glide| !glide.apply(&mut trackers, time_ns)) {
            self.returning = None;
        }
        self.last.clone_from(&trackers);
        self.last_head = head.pose.or(self.last_head);
        Some(self.published(trackers))
    }

    /// A head sample: keeps the context and covers for missing joints.
    pub fn tick(&mut self, head: MetaHead) -> MetaTick {
        self.follow(&head);
        self.head = Some(head);
        if self.frozen.is_some() {
            // After a suspension the wait starts now.
            self.last_joints_ns.get_or_insert(head.headset_ns);
        }
        let Some(last) = self.last_joints_ns else {
            return MetaTick::Lost;
        };
        let silence = head.headset_ns.saturating_sub(last);
        let limit = if self.config.profile.is_some() || self.frozen.is_some() {
            SILENCE_NS
        } else {
            SILENCE_RAW_NS
        };
        if silence > limit {
            self.reset();
            self.head = Some(head);
            return MetaTick::Lost;
        }
        if let Some(frozen) = &self.frozen {
            let shown = frozen.shown();
            return MetaTick::Hold(self.published(shown));
        }
        if silence <= JOINTS_GRACE_NS {
            return MetaTick::Keep;
        }
        match self.body.tick(head.headset_ns) {
            Some(mut frame) => {
                if let Some(pose) = &head.pose {
                    self.leg_lock
                        .apply(&mut frame.trackers, pose, head.headset_ns);
                }
                MetaTick::Hold(self.published(frame.trackers))
            }
            None => MetaTick::Keep,
        }
    }

    fn published(&mut self, trackers: Vec<SupervisedTracker>) -> Vec<SupervisedTracker> {
        let mask = |held: bool| {
            trackers
                .iter()
                .filter(|t| t.held || !held)
                .fold(0, |mask, t| mask | bit(t.tracker.role))
        };
        self.status.active = mask(false);
        self.status.held = mask(true);
        trackers
    }
}

fn samples(packet: &BodyJointsPacket) -> [MetaBodyJointSample; META_BODY_JOINT_COUNT] {
    packet.joints.map(|joint| MetaBodyJointSample {
        position: joint.position,
        orientation: joint.orientation.to_xyzw(),
        flags: joint.flags,
    })
}

/// The rest pose of the headset as a skeleton; `None` for a broken one.
pub fn skeleton(message: &BodySkeleton) -> Option<MetaSkeleton> {
    MetaSkeleton::from_rest_pose(
        &message
            .joints
            .map(|joint| (joint.position, joint.orientation.to_xyzw())),
    )
}
