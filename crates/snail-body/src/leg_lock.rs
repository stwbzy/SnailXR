//! Keeps the lower body still against a guessed body that moves on its own.
//!
//! Meta sees the head and the hands; the hips and the legs are guessed from
//! them. With the head still the guess wanders and, when the arms move, hops
//! from one pose to another: the feet do 30-65 cm/s while the head does not
//! move (recordings of 2026-12-17). Each tracker alone looks believable, so
//! the supervisor lets it pass.
//!
//! Two things hold waist, knees and feet where they were:
//! - the **calm** hold, on its own, from when the neck rests until it moves
//!   away or the head turns: without that nothing says the legs moved;
//! - the **lock** the user asks for ([`LegLockMode`]), which outlasts it.
//!
//! Either way the chest stops listening to Meta too: it swings between the
//! held waist and the live neck. Elbows stay live.
//!
//! Standing, only the feet are still. Nobody stands like a post: a minute in
//! one place is weight going from leg to leg, and over a nailed waist all of
//! it bent the chest (VRChat test of 2026-12-18). The waist goes part of the
//! way with the neck, at the length of the torso, and the knees give.
//!
//! The torso has one length. Lying, a neck that goes away drags the locked
//! legs along past a small slack. With [`LegLockMode::Always`] a user who
//! walks, crouches or leans far is let go, and locked again in the new pose
//! once the neck rests: pinning the waist there squashed the chest (VRChat
//! test of 2026-12-17).

use std::collections::VecDeque;

use crate::anchor::{neck, turn, Glide, Legs};
use crate::config::TrackerRole;
use crate::math::{Quat, Transform, Vec3};
use crate::meta::SupervisedTracker;

const MS: u64 = 1_000_000;
const DEGREE: f32 = core::f32::consts::PI / 180.0;

/// Torso further from the vertical than this is lying or reclined, and it is
/// upright again under the second one. The recording has 1–26° sitting and
/// 35–70° reclined.
const LIE_DOWN: f32 = 42.0 * DEGREE;
const SIT_UP: f32 = 30.0 * DEGREE;
const LIE_DOWN_NS: u64 = 1_000 * MS;
const SIT_UP_NS: u64 = 300 * MS;
/// The waist is settled when it stays this close for this long.
const SETTLED: Near = Near(0.05, 8.0 * DEGREE);
const SETTLE_NS: u64 = 700 * MS;
/// The head is still under these limits.
const HEAD_STILL: Near = Near(0.04, 8.0 * DEGREE);
const HEAD_STILL_NS: u64 = 1_000 * MS;
/// The user rolls over: the live waist goes this far while the head moves.
const ROLLED: Near = Near(0.25, 25.0 * DEGREE);
const ROLLED_NS: u64 = 300 * MS;
/// The neck rests, and the calm hold starts, under these limits.
const CALM: Near = Near(0.025, 10.0 * DEGREE);
const CALM_NS: u64 = 700 * MS;
/// The user really moved: past this from where the neck rested.
const MOVED: Near = Near(0.06, 45.0 * DEGREE);
/// How much the torso may stretch before the legs are dragged.
const SLACK_M: f32 = 0.06;
/// With `Always`, the neck this far from where it was locked, or this much
/// nearer to or further from the waist, is the user going away. Leaning about
/// the hips up to ~25° stays locked.
const LEFT_M: f32 = 0.25;
const SQUASHED_M: f32 = 0.08;
/// A neck this fast is walking off, not leaning (49 cm/s at most in the
/// recording of 2026-12-18, against 120-130 setting off): no need to wait for
/// [`LEFT_M`], which left the waist behind and then whipped it along.
const SET_OFF_M: f32 = 0.08;
const SET_OFF_M_S: f32 = 0.6;
/// Backwards nobody leans that fast, so it takes less. A user setting off
/// dips ahead first: it counts from the furthest point ahead of the last
/// [`DIP_NS`], unless that was a lean, further than [`DIP_M`].
const BACK_M: f32 = 0.04;
const BACK_M_S: f32 = 0.35;
const DIP_M: f32 = 0.08;
const DIP_NS: u64 = 500 * MS;
/// The speed of the neck is measured over this long.
const PACE_NS: u64 = 100 * MS;
/// After a walk `Always` waits this long; a shorter stop only gets the calm
/// hold, which lets go sooner.
const STOPPED_NS: u64 = 1_500 * MS;
/// Upright, the body turns when the head is this far around.
const NECK_YAW: f32 = 60.0 * DEGREE;

/// How much of the neck's way the waist goes while standing, to the sides and
/// ahead. Live with the feet still it is 0.4-0.7 and 0.1-0.5.
const SWAY_SIDE: f32 = 0.6;
const SWAY_AHEAD: f32 = 0.3;
/// Breathing and nodding stay under this, and the waist hardly notices them:
/// a straight knee shows every millimetre.
const SWAY_FROM_M: f32 = 0.02;

/// When the legs are locked (setting 47).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum LegLockMode {
    #[default]
    Off,
    /// While lying down or reclined; rolling over moves them.
    Lying,
    /// Whatever the posture, until the user goes somewhere else; they lock
    /// again there.
    Always,
}

/// Metres and radians.
struct Near(f32, f32);

impl Near {
    fn holds(&self, a: &Transform, b: &Transform) -> bool {
        a.position.distance(b.position) <= self.0 && a.rotation.angle_to(b.rotation) <= self.1
    }
}

/// A pose and since when it has stayed near it.
#[derive(Clone, Copy, Debug)]
struct Rest {
    pose: Transform,
    since_ns: u64,
}

impl Rest {
    fn follow(rest: &mut Option<Self>, pose: &Transform, near: &Near, now: u64) -> u64 {
        match rest {
            Some(rest) if near.holds(&rest.pose, pose) => now.saturating_sub(rest.since_ns),
            _ => {
                *rest = Some(Self {
                    pose: *pose,
                    since_ns: now,
                });
                0
            }
        }
    }
}

#[derive(Clone, Debug)]
struct Locked {
    /// Waist first, then the legs and the chest.
    poses: Vec<(TrackerRole, Transform)>,
    /// Waist to neck when it locked.
    torso: Vec3,
    /// The user asked for it; otherwise it is the calm hold.
    asked: bool,
    /// Head the legs face, for turning around upright.
    facing: Quat,
    /// Neck and live waist the last time the head was still: what they have
    /// moved since then is the user, not the guess.
    neck: Transform,
    live: Transform,
    rolled_since: Option<u64>,
    /// Locked standing: the waist sways over the feet.
    standing: bool,
}

impl Locked {
    fn carry(&mut self, motion: &Transform) {
        for (_, pose) in &mut self.poses {
            *pose = *motion * *pose;
        }
        self.torso = motion.rotation.rotate(self.torso);
    }

    fn waist(&self) -> Vec3 {
        self.poses[0].1.position
    }

    /// The neck is where these legs cannot be.
    fn left(&self, neck: Vec3, speed: f32) -> bool {
        let length = neck.distance(self.waist()) - self.torso.length();
        let gone = neck.distance(self.neck.position);
        gone > LEFT_M
            || (gone > SET_OFF_M && speed > SET_OFF_M_S)
            || !(-SQUASHED_M..=SLACK_M).contains(&length)
    }

    /// Where the waist goes with the neck at `neck` and the feet still.
    fn sway(&self, neck: Vec3, legs: &Legs) -> Vec3 {
        let hip = self.poses[0].1;
        let moved = (neck - hip.position - self.torso).horizontal();
        let moved = moved * calmed(moved.length());
        let ahead = hip.rotation.forward().horizontal();
        let ahead = ahead.normalize_or(Vec3::FORWARD);
        let ahead = ahead * moved.dot(ahead);
        let mut waist = hip.position + (moved - ahead) * SWAY_SIDE + ahead * SWAY_AHEAD;
        // As far under the neck as it was, if the legs reach.
        let off = (neck - waist).horizontal().length();
        let under = (self.torso.length().powi(2) - off * off).max(0.0).sqrt();
        let up = neck.y - under - waist.y;
        waist.y = (waist.y + up * calmed(up)).min(legs.reach(&Transform::IDENTITY, waist));
        waist
    }

    /// The poses with the neck at `neck`: the chest bends with the torso.
    fn shown(&self, neck: Vec3) -> Vec<(TrackerRole, Transform)> {
        let mut poses = self.poses.clone();
        let legs = Legs::of(&poses).filter(|_| self.standing);
        if let Some(legs) = legs {
            let (hip, mut waist) = (self.poses[0].1, self.poses[0].1);
            waist.position = self.sway(neck, &legs);
            poses[0].1 = waist;
            legs.stand(&mut poses, &Transform::IDENTITY, &hip, &waist);
        }
        let (held, waist) = (self.waist(), poses[0].1.position);
        let torso = neck - waist;
        for (_, pose) in poses.iter_mut().filter(|(r, _)| *r == TrackerRole::Chest) {
            let bend = Quat::from_rotation_arc(
                self.torso.normalize_or(Vec3::UP),
                torso.normalize_or(Vec3::UP),
            );
            *pose = Transform::new(
                waist + bend.rotate(pose.position - held),
                (bend * pose.rotation).normalize(),
            );
        }
        poses
    }
}

/// See the module documentation. Times are nanoseconds of the samples.
#[derive(Clone, Debug, Default)]
pub struct LegLock {
    mode: LegLockMode,
    calm: bool,
    lying: bool,
    /// Since when the torso says the opposite of `lying`.
    changing_since: Option<u64>,
    waist: Option<Rest>,
    head: Option<Rest>,
    neck: Option<Rest>,
    /// Where the neck was during the last [`DIP_NS`].
    pace: VecDeque<(u64, Vec3)>,
    /// `Always` let go of a user on the move: it waits for the neck to rest.
    moving: bool,
    locked: Option<Locked>,
    glide: Option<Glide>,
}

const fn locks(role: TrackerRole) -> bool {
    use TrackerRole as T;
    matches!(
        role,
        T::Waist | T::LeftFoot | T::RightFoot | T::LeftKnee | T::RightKnee | T::Chest
    )
}

impl LegLock {
    pub fn new(mode: LegLockMode) -> Self {
        Self {
            mode,
            ..Self::default()
        }
    }

    /// The legs ease out of the lock if the new mode does not want it.
    pub fn set_mode(&mut self, mode: LegLockMode) {
        self.mode = mode;
    }

    /// Whether the lower body rests while the neck does.
    pub fn set_calm(&mut self, calm: bool) {
        self.calm = calm;
    }

    /// The lock of the user is on.
    pub fn is_locked(&self) -> bool {
        self.locked.as_ref().is_some_and(|locked| locked.asked)
    }

    /// The lower body stands still, locked or just calm.
    pub const fn is_holding(&self) -> bool {
        self.locked.is_some()
    }

    /// Forgets the locked pose (new session, the game calibrates).
    pub fn reset(&mut self) {
        let calm = self.calm;
        *self = Self::new(self.mode);
        self.calm = calm;
    }

    /// The body was shown elsewhere for a while and is back under `head`: a
    /// hold that is out of date goes, and whoever shows the body eases it.
    pub fn resume(&mut self, head: &Transform) {
        let always = self.mode == LegLockMode::Always;
        if let Some(locked) = &self.locked {
            let left = always && locked.left(neck(head), 0.0);
            if left || !locked.asked {
                self.moving = always;
                self.locked = None;
            }
        }
        self.neck = None;
    }

    /// The reference space changed: `space` carries the old one into the new
    /// one. Heights stay, both spaces are on the floor.
    pub fn change_space(&mut self, mut space: Transform) {
        space.position.y = 0.0;
        if let Some(locked) = &mut self.locked {
            locked.carry(&space);
            locked.live = space * locked.live;
            locked.neck = space * locked.neck;
            locked.facing = space.rotation * locked.facing;
        }
        self.waist = None;
        self.head = None;
        self.neck = None;
        self.pace.clear();
        self.glide = None;
    }

    /// Replaces the poses of the held trackers. `head` is the pose of the
    /// eyes of the same sample.
    pub fn apply(&mut self, trackers: &mut [SupervisedTracker], head: &Transform, now: u64) {
        let live = trackers
            .iter()
            .find(|t| t.tracker.role == TrackerRole::Waist)
            .map(|t| t.tracker.pose);
        let on = self.calm || self.mode != LegLockMode::Off || self.locked.is_some();
        let Some(live) = live.filter(|_| on) else {
            self.ease(trackers, now);
            return;
        };
        let neck = Transform::new(neck(head), head.rotation);
        self.watch_posture(neck.position - live.position, now);
        let settled = Rest::follow(&mut self.waist, &live, &SETTLED, now) >= SETTLE_NS;
        let still = Rest::follow(&mut self.head, &neck, &HEAD_STILL, now) >= HEAD_STILL_NS;
        let rest = Rest::follow(&mut self.neck, &neck, &CALM, now);
        let calm = rest >= CALM_NS && self.calm;
        let stopped = !self.moving || rest >= STOPPED_NS;
        let speed = self.speed(neck.position, now);

        let wanted = match self.mode {
            LegLockMode::Off => false,
            LegLockMode::Lying => self.lying,
            LegLockMode::Always => true,
        };
        self.moving &= self.mode == LegLockMode::Always;
        let rolled = self.mode == LegLockMode::Lying && self.rolled(&live, &neck, still, now);
        if let Some(locked) = &mut self.locked {
            if wanted && stopped && !locked.asked {
                // What is on show is what gets locked.
                locked.asked = true;
                locked.facing = head.rotation;
                locked.neck = neck;
                locked.live = live;
                locked.rolled_since = None;
                self.moving = false;
            }
            let back = !self.lying && backs_off(&self.pace, locked, &neck);
            let left =
                self.mode == LegLockMode::Always && (back || locked.left(neck.position, speed));
            let release = if locked.asked {
                self.moving |= left;
                !wanted || rolled || left
            } else {
                !self.calm || back || !MOVED.holds(&locked.neck, &neck)
            };
            if release {
                let glide = Glide::new(locked.shown(neck.position), now);
                self.glide = Some(glide.along(trackers));
                self.locked = None;
                // They settle again before holding.
                self.waist = None;
                self.neck = None;
            }
        }
        self.ease(trackers, now);
        let ready = match self.mode {
            LegLockMode::Always => stopped,
            _ => settled,
        };
        let lock = wanted && !rolled && ready;
        if (lock || calm) && self.locked.is_none() && self.glide.is_none() {
            let mut poses: Vec<_> = trackers
                .iter()
                .filter(|t| locks(t.tracker.role))
                .map(|t| (t.tracker.role, t.tracker.pose))
                .collect();
            poses.sort_by_key(|(role, _)| role.id());
            self.moving &= !lock;
            let standing = !self.lying && Legs::of(&poses).is_some_and(|legs| legs.straight());
            self.locked = Some(Locked {
                standing,
                poses,
                torso: neck.position - live.position,
                asked: lock,
                facing: head.rotation,
                neck,
                live,
                rolled_since: None,
            });
        }
        let Some(locked) = &mut self.locked else {
            return;
        };
        if locked.asked && self.mode == LegLockMode::Always {
            turn_around(locked, head);
        }
        let torso = neck.position - locked.waist();
        let over = torso.length() - locked.torso.length() - SLACK_M;
        if over > 0.0 {
            let drag = torso.normalize_or(Vec3::UP) * over;
            locked.carry(&Transform::new(drag, Quat::IDENTITY));
        }
        let shown = locked.shown(neck.position);
        for t in trackers {
            if let Some((_, pose)) = shown.iter().find(|(role, _)| *role == t.tracker.role) {
                t.tracker.pose = *pose;
                t.tracker.linear_velocity = Vec3::ZERO;
                t.tracker.angular_velocity = Vec3::ZERO;
                t.tracker.planted = t.tracker.role != TrackerRole::Chest;
                if locked.asked {
                    // Still on purpose, whatever its supervisor says.
                    t.held = false;
                    t.stale = false;
                }
            }
        }
    }

    fn ease(&mut self, trackers: &mut [SupervisedTracker], now: u64) {
        if self.glide.as_ref().is_some_and(|g| !g.apply(trackers, now)) {
            self.glide = None;
        }
    }

    /// Speed of the neck, m/s.
    fn speed(&mut self, neck: Vec3, now: u64) -> f32 {
        while self
            .pace
            .front()
            .is_some_and(|(t, _)| now.saturating_sub(*t) > DIP_NS)
        {
            self.pace.pop_front();
        }
        self.pace.push_back((now, neck));
        pace(&self.pace).length()
    }

    fn watch_posture(&mut self, torso: Vec3, now: u64) {
        let tilt = torso.normalize_or(Vec3::UP).y.clamp(-1.0, 1.0).acos();
        let (change, after) = if self.lying {
            (tilt < SIT_UP, SIT_UP_NS)
        } else {
            (tilt > LIE_DOWN, LIE_DOWN_NS)
        };
        if !change {
            self.changing_since = None;
        } else if now.saturating_sub(*self.changing_since.get_or_insert(now)) >= after {
            self.lying = !self.lying;
            self.changing_since = None;
        }
    }

    /// The live waist went away together with the head.
    fn rolled(&mut self, live: &Transform, neck: &Transform, head_still: bool, now: u64) -> bool {
        let Some(locked) = self.locked.as_mut().filter(|l| l.asked) else {
            return false;
        };
        if head_still {
            locked.live = *live;
            locked.neck = *neck;
        }
        if ROLLED.holds(&locked.live, live) || MOVED.holds(&locked.neck, neck) {
            locked.rolled_since = None;
            return false;
        }
        now.saturating_sub(*locked.rolled_since.get_or_insert(now)) >= ROLLED_NS
    }
}

/// Velocity of the neck over the last [`PACE_NS`].
fn pace(necks: &VecDeque<(u64, Vec3)>) -> Vec3 {
    let Some((now, neck)) = necks.back() else {
        return Vec3::ZERO;
    };
    let recent = |(t, _): &&(u64, Vec3)| now.saturating_sub(*t) <= PACE_NS;
    let Some((since, from)) = necks.iter().find(recent) else {
        return Vec3::ZERO;
    };
    let elapsed = now.saturating_sub(*since);
    // Two or three samples say nothing.
    if elapsed < PACE_NS / 2 {
        return Vec3::ZERO;
    }
    (*neck - *from) * (1.0 / (elapsed as f32 * 1e-9))
}

/// The user sets off backwards.
fn backs_off(necks: &VecDeque<(u64, Vec3)>, locked: &Locked, neck: &Transform) -> bool {
    let ahead = Vec3::from_yaw(neck.rotation.robust_yaw());
    let from_lock = |at: Vec3| (at - locked.neck.position).dot(ahead);
    let dip = necks.iter().map(|(_, at)| from_lock(*at));
    let dip = dip.fold(f32::NEG_INFINITY, f32::max);
    dip < DIP_M && dip - from_lock(neck.position) > BACK_M && pace(necks).dot(ahead) < -BACK_M_S
}

/// The share that counts of a move of `m`: little ones fade out.
fn calmed(m: f32) -> f32 {
    m * m / (m * m + SWAY_FROM_M * SWAY_FROM_M)
}

/// Upright, the locked legs turn with the body once the neck cannot.
fn turn_around(locked: &mut Locked, head: &Transform) {
    if head.rotation.up().y < 0.7 {
        return;
    }
    let yaw = turn(locked.facing, head.rotation);
    if yaw.abs() <= NECK_YAW {
        return;
    }
    let rotation = Quat::from_axis_angle(Vec3::UP, yaw - NECK_YAW.copysign(yaw));
    let waist = locked.waist();
    locked.carry(&Transform::new(waist - rotation.rotate(waist), rotation));
    locked.facing = rotation * locked.facing;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimator::TrackerPose;
    use crate::supervisor::{SupervisorReason, SupervisorState};

    const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);
    const FRAME_NS: u64 = 13_888_889;

    /// A stiff body: `waist` places it, the head is 0.6 m up its spine.
    fn body(waist: Transform) -> (Vec<SupervisedTracker>, Transform) {
        use TrackerRole as T;
        let parts = [
            (T::Waist, [0.0, 0.0, 0.0]),
            (T::LeftFoot, [-0.1, -0.87, 0.0]),
            (T::RightFoot, [0.1, -0.87, 0.0]),
            (T::LeftKnee, [-0.1, -0.45, 0.0]),
            (T::RightKnee, [0.1, -0.45, 0.0]),
            (T::Chest, [0.0, 0.35, 0.0]),
        ];
        let trackers = parts
            .map(|(role, at)| SupervisedTracker {
                tracker: TrackerPose {
                    role,
                    pose: waist * Transform::new(Vec3::from_array(at), Quat::IDENTITY),
                    linear_velocity: Vec3::ZERO,
                    angular_velocity: Vec3::ZERO,
                    confidence: 1.0,
                    planted: false,
                },
                state: SupervisorState::Tracking,
                reason: SupervisorReason::Accepted,
                held: false,
                stale: false,
            })
            .to_vec();
        let head = waist * Transform::new(Vec3::new(0.0, 0.6, 0.0), Quat::IDENTITY);
        (trackers, head)
    }

    /// On the back on a bed, the spine turned `roll` about itself.
    fn lying(roll: f32) -> Transform {
        Transform::new(
            Vec3::new(0.0, 0.4, 0.0),
            Quat::from_axis_angle(X, 80.0 * DEGREE)
                * Quat::from_axis_angle(Vec3::UP, roll * DEGREE),
        )
    }

    struct Run {
        lock: LegLock,
        now: u64,
        shown: Vec<SupervisedTracker>,
    }

    impl Run {
        fn new(mode: LegLockMode) -> Self {
            Self {
                lock: LegLock::new(mode),
                now: 0,
                shown: Vec::new(),
            }
        }

        fn frame(&mut self, waist: Transform, head: Option<Transform>) {
            let (mut trackers, own) = body(waist);
            self.now += FRAME_NS;
            self.lock
                .apply(&mut trackers, &head.unwrap_or(own), self.now);
            self.shown = trackers;
        }

        fn seconds(&mut self, seconds: f32, waist: impl Fn(f32) -> Transform) {
            let frames = (seconds * 72.0) as u32;
            for i in 1..=frames {
                self.frame(waist(i as f32 / frames as f32), None);
            }
        }

        fn pose(&self, role: TrackerRole) -> Transform {
            let found = self.shown.iter().find(|t| t.tracker.role == role);
            found.unwrap().tracker.pose
        }
    }

    const FOOT: TrackerRole = TrackerRole::LeftFoot;

    #[test]
    fn drift_with_the_head_still_does_not_move_the_legs() {
        let mut run = Run::new(LegLockMode::Lying);
        run.seconds(3.0, |_| lying(0.0));
        assert!(run.lock.is_locked());
        let (foot, waist) = (run.pose(FOOT), run.pose(TrackerRole::Waist));
        let (_, head) = body(lying(0.0));
        for i in 0..7200 {
            // 60° and 30 cm in 100 s, more than ever seen.
            let t = i as f32 / 7200.0;
            let mut drift = lying(60.0 * t);
            drift.position += Z * (0.3 * t);
            run.frame(drift, Some(head));
        }
        assert_eq!(run.pose(FOOT), foot);
        assert_eq!(run.pose(TrackerRole::Waist), waist);
        // Looking around a little does not bring the drift in.
        for i in 0..200 {
            let mut look = head;
            look.rotation = Quat::from_axis_angle(Z, (i as f32 * 0.05).sin() * 0.4) * look.rotation;
            let mut drift = lying(60.0);
            drift.position += Z * 0.3;
            run.frame(drift, Some(look));
        }
        assert_eq!(run.pose(FOOT), foot);
    }

    #[test]
    fn rolling_over_is_followed_in_less_than_a_second() {
        let mut run = Run::new(LegLockMode::Lying);
        run.seconds(3.0, |_| lying(0.0));
        run.seconds(0.6, |t| lying(90.0 * t));
        run.seconds(0.5, |_| lying(90.0));
        let expected = body(lying(90.0)).0;
        assert!(
            run.pose(FOOT)
                .position
                .distance(expected[1].tracker.pose.position)
                < 0.01
        );
        // Settled, it locks there.
        run.seconds(1.0, |_| lying(90.0));
        assert!(run.lock.is_locked());
    }

    #[test]
    fn sitting_up_releases_the_legs_without_a_jump() {
        let mut run = Run::new(LegLockMode::Lying);
        run.seconds(3.0, |_| lying(0.0));
        assert!(run.lock.is_locked());
        let mut last = run.pose(FOOT).position;
        let up = |t: f32| {
            Transform::new(
                Vec3::new(0.0, 0.4, 0.0),
                Quat::from_axis_angle(X, 80.0 * DEGREE * (1.0 - t)),
            )
        };
        for i in 0..216 {
            run.frame(up((i as f32 / 72.0).min(1.0)), None);
            let now = run.pose(FOOT).position;
            assert!(now.distance(last) < 0.09, "{i}: {last:?} {now:?}");
            last = now;
        }
        assert!(!run.lock.is_locked());
        assert_eq!(run.pose(FOOT), body(up(1.0)).0[1].tracker.pose);
    }

    #[test]
    fn upright_and_off_change_nothing() {
        let stand =
            |t: f32| Transform::new(Vec3::new(t, 0.95, 0.0), Quat::from_axis_angle(Vec3::UP, t));
        for mode in [LegLockMode::Off, LegLockMode::Lying] {
            let mut run = Run::new(mode);
            run.seconds(3.0, stand);
            assert!(!run.lock.is_locked());
            assert_eq!(run.shown, body(stand(1.0)).0);
        }
        let mut run = Run::new(LegLockMode::Off);
        run.seconds(3.0, |_| lying(0.0));
        assert!(!run.lock.is_locked());
    }

    #[test]
    fn always_locks_the_pose_until_the_user_goes_away() {
        let stand = |x: f32, yaw: f32| {
            Transform::new(
                Vec3::new(x, 0.95, 0.0),
                Quat::from_axis_angle(Vec3::UP, yaw * DEGREE),
            )
        };
        let mut run = Run::new(LegLockMode::Always);
        run.frame(stand(0.0, 0.0), None);
        let foot = run.pose(FOOT);
        run.seconds(1.0, |t| stand(0.04 * t, 20.0 * t));
        assert_eq!(run.pose(FOOT), foot);
        // Walking away lets go at once, with the torso whole all the way.
        let whole = |run: &Run| {
            let chest = run.pose(TrackerRole::Chest).position;
            let length = chest.distance(run.pose(TrackerRole::Waist).position);
            assert!((length - 0.35).abs() < 0.03, "{length}");
        };
        for i in 1..=144 {
            run.frame(stand(0.04 + 1.5 * i as f32 / 144.0, 20.0), None);
            whole(&run);
            assert!(i < 80 || !run.lock.is_locked());
        }
        assert_eq!(run.shown, body(stand(1.54, 20.0)).0);
        // Standing still, they lock there.
        run.seconds(1.0, |_| stand(1.54, 20.0));
        assert!(!run.lock.is_locked());
        run.seconds(0.6, |_| stand(1.54, 20.0));
        assert!(run.lock.is_locked());
        let foot = run.pose(FOOT);
        // Turning around turns them.
        run.seconds(2.0, |t| stand(1.54, 20.0 + 160.0 * t));
        let turned = run.pose(FOOT).rotation.angle_to(foot.rotation) / DEGREE;
        assert!((turned - 100.0).abs() < 1.0, "{turned}");
        // Off: back to the live legs.
        run.lock.set_mode(LegLockMode::Off);
        run.seconds(1.0, |_| stand(1.54, 180.0));
        assert!(!run.lock.is_locked());
        assert_eq!(run.shown, body(stand(1.54, 180.0)).0);
    }

    const UP: Transform = Transform::new(Vec3::new(0.0, 0.95, 0.0), Quat::IDENTITY);

    fn calm() -> Run {
        let mut run = Run::new(LegLockMode::Off);
        run.lock.set_calm(true);
        run
    }

    #[test]
    fn a_hopping_guess_waits_until_the_neck_moves() {
        let mut run = calm();
        run.seconds(1.0, |_| UP);
        assert!(run.lock.is_holding() && !run.lock.is_locked());
        let rest = run.shown.clone();
        let (_, head) = body(UP);
        // Meta hops 20 cm and 20° every half second.
        let hop = |on: bool| {
            let k = f32::from(u8::from(on));
            Transform::new(
                UP.position + X * (0.2 * k),
                Quat::from_axis_angle(Vec3::UP, 20.0 * DEGREE * k),
            )
        };
        for i in 0..720 {
            run.frame(hop(i / 36 % 2 == 1), Some(head));
        }
        for (now, rest) in run.shown.iter().zip(&rest) {
            assert!(
                now.tracker
                    .pose
                    .position
                    .distance(rest.tracker.pose.position)
                    < 1e-4
            );
        }
        // The user walks: live in less than half a second, with no jump.
        let mut last = run.pose(FOOT).position;
        for i in 1..=72 {
            let mut at = UP;
            at.position += X * (i as f32 / 72.0);
            run.frame(at, None);
            let now = run.pose(FOOT).position;
            assert!(now.distance(last) < 0.06, "{i}");
            last = now;
            assert!(
                i < 40 || run.pose(FOOT) == body(at).0[1].tracker.pose,
                "{i}"
            );
        }
    }

    #[test]
    fn the_calm_hold_does_not_stutter_on_a_slow_walk() {
        let mut run = calm();
        run.seconds(10.0, |t| {
            let mut at = UP;
            at.position += X * (0.6 * t);
            at
        });
        assert!(!run.lock.is_holding());
        assert_eq!(run.shown, {
            let mut at = UP;
            at.position += X * 0.6;
            body(at).0
        });
    }

    #[test]
    fn the_chest_of_a_held_body_bends_with_the_neck_only() {
        let mut run = Run::new(LegLockMode::Always);
        run.frame(UP, None);
        let chest = run.pose(TrackerRole::Chest);
        let (_, head) = body(UP);
        let mut wild = UP;
        wild.rotation = Quat::from_axis_angle(Vec3::UP, 35.0 * DEGREE);
        wild.position += Z * 0.1;
        run.frame(wild, Some(head));
        assert!(
            run.pose(TrackerRole::Chest)
                .position
                .distance(chest.position)
                < 1e-4
        );
        assert!(
            run.pose(TrackerRole::Chest)
                .rotation
                .angle_to(chest.rotation)
                < 1e-3
        );
        // Leaning 20° about the waist takes it along.
        let lean = Quat::from_axis_angle(X, 20.0 * DEGREE);
        let about = Transform::new(UP.position - lean.rotate(UP.position), lean);
        let mut leant = about * head;
        // The eyes may look elsewhere; only the neck counts.
        let pivot = neck(&leant);
        leant.rotation = head.rotation;
        leant.position = pivot - leant.rotation.rotate(crate::anchor::EYES_TO_NECK);
        run.frame(wild, Some(leant));
        let bent = run.pose(TrackerRole::Chest);
        // The waist goes a little ahead too, and nothing stretches.
        let waist = run.pose(TrackerRole::Waist).position;
        assert!((0.01..0.07).contains(&waist.distance(UP.position)));
        assert!((bent.position.distance(waist) - 0.35).abs() < 0.01);
        let lean = bent.rotation.angle_to(chest.rotation) / DEGREE;
        assert!((12.0..20.0).contains(&lean), "{lean}");
        assert!(bent.position.distance((about * chest).position) < 0.03);
    }

    #[test]
    fn standing_for_long_the_waist_sways_with_the_neck_over_still_feet() {
        let mut run = Run::new(LegLockMode::Always);
        run.seconds(2.0, |_| UP);
        assert!(run.lock.is_locked());
        let foot = run.pose(FOOT);
        let rest = run.pose(TrackerRole::Waist).position;
        let (_, head) = body(UP);
        let mut last = run.shown.clone();
        for i in 0..1440 {
            // Weight from leg to leg, 14 cm each way, slouching 4 cm.
            let t = i as f32 / 72.0;
            let mut sway = head;
            sway.position += X * (0.14 * (t * 1.2).sin()) - Vec3::UP * (0.002 * t);
            run.frame(UP, Some(sway));
            assert!(run.lock.is_locked(), "{t}");
            assert_eq!(run.pose(FOOT), foot);
            let waist = run.pose(TrackerRole::Waist).position;
            let torso = neck(&sway).distance(waist);
            let was = neck(&head).distance(rest);
            assert!((torso - was).abs() < 0.015, "{t} {torso} {was}");
            let side = neck(&sway).x - waist.x;
            assert!(side.abs() < 0.07, "{t} {side}");
            let knee = run.pose(TrackerRole::LeftKnee).position;
            for (bone, end) in [(0.4610, waist), (0.42, foot.position)] {
                assert!((knee.distance(end) - bone).abs() < 0.01, "{t}");
            }
            for (now, last) in run.shown.iter().zip(&last) {
                let (now, last) = (&now.tracker.pose, &last.tracker.pose);
                assert!(now.position.distance(last.position) < 0.01, "{t}");
            }
            last.clone_from(&run.shown);
        }
        // A breath hardly shows.
        let mut breath = head;
        breath.position += Vec3::UP * -0.004;
        run.frame(UP, Some(breath));
        assert!(run.pose(TrackerRole::Waist).position.distance(rest) < 0.001);
    }

    #[test]
    fn a_calm_body_locks_where_it_is_shown() {
        let mut run = calm();
        run.seconds(1.0, |_| UP);
        let foot = run.pose(FOOT);
        let (_, head) = body(UP);
        let mut away = UP;
        away.position += X * 0.2;
        run.frame(away, Some(head));
        run.lock.set_mode(LegLockMode::Always);
        run.frame(away, Some(head));
        assert!(run.lock.is_locked());
        assert_eq!(run.pose(FOOT), foot);
    }

    #[test]
    fn always_lets_go_of_a_crouch_but_not_of_a_small_lean() {
        let mut run = Run::new(LegLockMode::Always);
        run.frame(UP, None);
        let foot = run.pose(FOOT);
        let (_, head) = body(UP);
        let leant = |degrees: f32| {
            let lean = Quat::from_axis_angle(X, degrees * DEGREE);
            Transform::new(UP.position - lean.rotate(UP.position), lean) * head
        };
        for i in 0..144 {
            run.frame(UP, Some(leant(18.0 * (i as f32 * 0.035).sin())));
            assert_eq!(run.pose(FOOT), foot);
        }
        // Down 40 cm in half a second, and up again.
        for i in 0..=72 {
            let mut at = UP;
            at.position.y -= 0.4 * (1.0 - (i as f32 / 36.0 - 1.0).abs());
            run.frame(at, None);
            let chest = run.pose(TrackerRole::Chest).position;
            let length = chest.distance(run.pose(TrackerRole::Waist).position);
            assert!((length - 0.35).abs() < 0.03, "{i}: {length}");
        }
        assert!(!run.lock.is_locked());
        run.seconds(1.8, |_| UP);
        assert!(run.lock.is_locked());
    }

    #[test]
    fn setting_off_backwards_takes_the_waist_along() {
        for still in [1.0, 3.0] {
            let mut run = Run::new(LegLockMode::Always);
            run.lock.set_calm(true);
            run.seconds(3.0, |_| UP);
            // Walk and stop again, for less or more than it takes to lock.
            run.seconds(1.0, |t| {
                let mut at = UP;
                at.position += X * t;
                at
            });
            run.seconds(still, |_| {
                let mut at = UP;
                at.position += X;
                at
            });
            assert!(run.lock.is_holding());
            // 5 cm ahead first, then back (+Z), as recorded on 2026-12-18.
            let mut z: f32 = 0.0;
            let mut last = run.pose(TrackerRole::Waist).position;
            for i in 0..90 {
                let speed = if i < 18 { -0.2 } else { (i - 18) as f32 * 0.07 };
                z += speed.min(1.1) / 72.0;
                let mut at = UP;
                at.position += X + Z * z;
                run.frame(at, None);
                let waist = run.pose(TrackerRole::Waist).position;
                assert!(at.position.distance(waist) < 0.07, "{i}");
                assert!(waist.distance(last) < 0.035, "{i}");
                last = waist;
            }
            assert!(!run.lock.is_holding());
        }
    }

    #[test]
    fn leaning_back_slowly_or_straightening_up_stays_locked() {
        let mut run = Run::new(LegLockMode::Always);
        run.frame(UP, None);
        let (_, head) = body(UP);
        // 20 cm ahead and back in a second and a half, 8 cm behind in one.
        for i in 0..180 {
            let z = if i < 108 {
                -0.2 * (i as f32 / 108.0 * core::f32::consts::PI).sin()
            } else {
                0.08 * ((i - 108) as f32 / 72.0)
            };
            let mut at = head;
            at.position += Z * z;
            run.frame(UP, Some(at));
            assert!(run.lock.is_locked(), "{i}");
        }
    }

    #[test]
    fn setting_off_fast_does_not_leave_the_waist_behind() {
        for supervised in [true, false] {
            let mut run = Run::new(LegLockMode::Always);
            run.lock.set_calm(supervised);
            run.seconds(3.0, |_| UP);
            assert!(run.lock.is_locked());
            let mut last = run.pose(TrackerRole::Waist).position;
            for i in 1..=72 {
                let mut at = UP;
                at.position += X * (1.3 * i as f32 / 72.0);
                run.frame(at, None);
                let waist = run.pose(TrackerRole::Waist).position;
                assert!(at.position.distance(waist) < 0.26, "{i}");
                assert!(waist.distance(last) < 0.04, "{i}");
                last = waist;
                assert!(i < 9 || !run.lock.is_holding(), "{i}");
            }
        }
    }
}
