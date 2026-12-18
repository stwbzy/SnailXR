//! A frozen body that goes where the head goes.
//!
//! While the headset gives no body (the system menu is open) the head is
//! still live. Trackers frozen in the room would stretch the neck of the
//! avatar as soon as the user moves, so the whole frozen pose hangs from the
//! head as one rigid piece: it moves with it in the three axes and, once the
//! neck cannot turn further, turns with it. Nodding and looking around move
//! only the head.
//!
//! The legs are the limit ([`HeadAnchor::place`]): hips and chest go up and
//! down with the head, the feet stay at their height and the knees bend.
//! Where that would squash or lift the body (kneeling, lying down, getting up
//! from bed) it turns into the [`BodyGuess`], except lying back from a squat:
//! the hips go to the floor by the feet and the torso lies down about them.

use crate::config::TrackerRole;
use crate::guess::BodyGuess;
use crate::ik::solve_two_bone;
use crate::math::{smoothstep, unlerp, wrap_angle, Quat, Transform, Vec3};
use crate::meta::SupervisedTracker;

/// From the eyes to the top of the neck, head axes: what stays put when
/// nodding.
pub const EYES_TO_NECK: Vec3 = Vec3::new(0.0, -0.08, 0.09);
/// How far the neck turns before the body follows.
const NECK_YAW: f32 = 50.0 * core::f32::consts::PI / 180.0;

/// Nothing hanging from the head goes lower than this, unless it already was.
pub(crate) const FLOOR_M: f32 = 0.05;
/// The same for a waist over its feet: a deep squat.
const SQUAT_M: f32 = 0.30;
/// The guess starts taking over with the waist this low, and is alone at
/// [`SQUAT_M`].
const LOW_M: f32 = 0.50;
/// Never before going down this much: the user may have been sitting.
const LOWERED_M: f32 = 0.10;
/// Its legs come in while the neck goes down between these: sitting on the
/// floor or lying back, not squatting.
const LEGS_OUT_M: (f32, f32) = (0.60, 0.40);
/// A body frozen lying sits up over its hips. Sitting straight the neck gets
/// this much higher than a relaxed torso takes it.
const SITTING_TALL_M: f32 = 0.20;
/// Above that it gives way to the guess while the neck rises this much more,
/// less from a bed: half of its height.
const GOT_UP_M: f32 = 0.45;
/// How upright the torso gets over still hips, of its length. From there they
/// begin to rise too: the last of it would be a jerk under the neck.
const UPRIGHT: f32 = 0.8;
/// The feet of a standing body this far off the floor are not its feet: it was
/// frozen bent over, and the guess straightens it.
const FLOATING_M: f32 = 0.20;
/// Feet this far under the waist carry the body: standing, crouching or on a
/// chair, not lying.
const LEGS_DOWN_M: f32 = 0.25;
/// A waist this high for the length of its legs, or for this length if there
/// are no knees to tell, is standing.
const STANDING: f32 = 0.85;
const STANDING_M: f32 = 0.7;
/// How much the torso straightens before the feet leave the floor.
const STRETCH_M: f32 = 0.06;
/// The shortest a torso gets between sitting up and lying down.
const BENT: f32 = 0.85;
/// The longest, or sitting straight every sway would take the hips along.
const STRAIGHT: f32 = 1.08;
/// The neck over the hips of who lies on their back.
const LYING_M: f32 = 0.15;
/// From sitting on the heels to sitting on the floor.
const SIT_DOWN_M: f32 = 0.25;
/// The shortest a spine gets, curled up.
const CURLED: f32 = 0.7;
/// The neck of who sits down on the floor: the hips get there this far behind
/// it, and stay when it goes back over them and on down.
const SEAT_M: f32 = 0.65;
const SEAT_BACK_M: f32 = 0.20;
/// How far the neck goes back to be lying down, not squatting. The feet,
/// which may have a way to go, take longer.
const BACK_M: (f32, f32) = (0.10, 0.35);
const FEET_BACK_M: (f32, f32) = (0.10, 0.60);
/// Getting up again, the neck this much over [`SEAT_M`] leaves them.
const OFF_SEAT_M: (f32, f32) = (0.10, 0.50);
/// Sitting down the feet end up at least this far ahead of the hips.
const FEET_AHEAD_M: f32 = 0.45;
/// The neck over the hips, in torsos, from lying to sitting.
const SAT_UP: (f32, f32) = (0.35, 0.70);
/// The hips over what they rest on, sitting and lying, and the ankles.
const HIPS_M: f32 = 0.12;
const FLAT_M: f32 = 0.08;
const ANKLES_M: f32 = 0.06;

/// Top of the neck for a head (eyes) pose.
pub fn neck(head: &Transform) -> Vec3 {
    head.transform_point(EYES_TO_NECK)
}

/// Turn about the vertical from `from` to `to`, radians.
pub fn turn(from: Quat, to: Quat) -> f32 {
    let (_, twist) = (to * from.conjugate()).normalize().swing_twist(Vec3::UP);
    wrap_angle(2.0 * twist.y.atan2(twist.w))
}

/// The motion that takes `from` to `to` turning `yaw` about the vertical.
fn carry(from: Vec3, to: Vec3, yaw: f32) -> Transform {
    let rotation = Quat::from_axis_angle(Vec3::UP, yaw);
    Transform::new(to - rotation.rotate(from), rotation)
}

/// From a pose that stood still back to the live one.
const GLIDE_NS: u64 = 400_000_000;

/// Eases trackers out of the pose they were held at.
#[derive(Clone, Debug)]
pub struct Glide {
    from: Vec<(TrackerRole, Transform)>,
    /// Live positions when it began, if it goes along with them since.
    along: Vec<(TrackerRole, Vec3)>,
    start_ns: u64,
}

impl Glide {
    pub const fn new(from: Vec<(TrackerRole, Transform)>, start_ns: u64) -> Self {
        Self {
            from,
            along: Vec::new(),
            start_ns,
        }
    }

    /// For a user on the move: only what separates both poses fades, or the
    /// body would trail behind until the end.
    pub fn along(mut self, live: &[SupervisedTracker]) -> Self {
        let live = live.iter().map(|t| &t.tracker);
        self.along = live.map(|t| (t.role, t.pose.position)).collect();
        self
    }

    /// `false` once it is over and the trackers are left as they came.
    pub fn apply(&self, trackers: &mut [SupervisedTracker], now_ns: u64) -> bool {
        let elapsed = now_ns.saturating_sub(self.start_ns);
        if elapsed >= GLIDE_NS {
            return false;
        }
        let t = smoothstep(elapsed as f32 / GLIDE_NS as f32);
        for live in trackers {
            let live = &mut live.tracker;
            if let Some((_, from)) = self.from.iter().find(|(role, _)| *role == live.role) {
                let began = self.along.iter().find(|(role, _)| *role == live.role);
                let moved = began.map_or(Vec3::ZERO, |(_, at)| live.pose.position - *at);
                live.pose = Transform::new(
                    (from.position + moved).lerp(live.pose.position, t),
                    from.rotation.slerp(live.pose.rotation, t),
                );
                live.linear_velocity = Vec3::ZERO;
                live.angular_velocity = Vec3::ZERO;
            }
        }
        true
    }
}

/// See the module documentation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeadAnchor {
    /// Head the body was frozen with.
    frozen: Transform,
    /// Latest head.
    head: Transform,
    /// Turn of the body since it was frozen.
    yaw: f32,
    seat: Seat,
}

/// Where the user last was over their hips, high enough to be on their feet.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Seat {
    head: Transform,
    /// [`HeadAnchor::yaw`] then.
    yaw: f32,
    /// How surely they sat down there and lay back, `0..=1`: the torso and
    /// the legs.
    taken: (f32, f32),
}

impl Seat {
    const fn at(head: Transform, yaw: f32) -> Self {
        Self {
            head,
            yaw,
            taken: (0.0, 0.0),
        }
    }

    fn follow(&mut self, head: &Transform, yaw: f32) {
        let up = neck(head).y - SEAT_M;
        if up > OFF_SEAT_M.1 || (up >= 0.0 && self.taken.0 <= 0.0) {
            *self = Self::at(*head, yaw);
        } else if up < 0.0 {
            let gone = (neck(head) - neck(&self.head)).horizontal();
            let facing = Vec3::from_yaw(self.head.rotation.robust_yaw());
            let back = -gone.normalize_or(facing).dot(facing);
            // Forwards is bowing or crawling, and the hips stay behind.
            let back = smoothstep((back + 0.3) / 0.5);
            let far = |(from, to)| back * smoothstep(unlerp(from, to, gone.length()));
            self.taken.0 = self.taken.0.max(far(BACK_M));
            self.taken.1 = self.taken.1.max(far(FEET_BACK_M));
        }
    }

    /// How much of the torso and the legs sit there with the head where it is
    /// now.
    fn share(&self, head: &Transform) -> (f32, f32) {
        let up = neck(head).y - SEAT_M;
        let on = 1.0 - smoothstep(unlerp(OFF_SEAT_M.0, OFF_SEAT_M.1, up));
        (self.taken.0 * on, self.taken.1 * on)
    }
}

impl HeadAnchor {
    pub const fn new(head: Transform) -> Self {
        Self {
            frozen: head,
            head,
            yaw: 0.0,
            seat: Seat::at(head, 0.0),
        }
    }

    pub const fn head(&self) -> &Transform {
        &self.head
    }

    /// The head moved, in the same space.
    pub fn follow(&mut self, head: Transform) {
        let over = wrap_angle(turn(self.frozen.rotation, head.rotation) - self.yaw);
        if over.abs() > NECK_YAW {
            self.yaw = wrap_angle(self.yaw + over - NECK_YAW.copysign(over));
        }
        self.head = head;
        self.seat.follow(&head, self.yaw);
    }

    /// What carries a pose of the frozen body to where it is now.
    pub fn motion(&self) -> Transform {
        carry(neck(&self.frozen), neck(&self.head), self.yaw)
    }

    /// Takes the frozen body, and the hands frozen with it, where the head is.
    pub fn place(
        &self,
        trackers: &mut [SupervisedTracker],
        hands: &mut [Transform],
        guess: Option<&BodyGuess>,
    ) {
        let rest: Vec<_> = trackers
            .iter()
            .map(|t| (t.tracker.role, t.tracker.pose))
            .collect();
        let mut motion = self.motion();
        let drop = neck(&self.head).y - neck(&self.frozen).y;
        let legs = Legs::of(&rest);
        let lowest = rest.iter().map(|(_, pose)| pose.position.y);
        let lowest = lowest.fold(f32::INFINITY, f32::min);
        if legs.is_none() && drop < 0.0 {
            // Lying, or no legs to bend: the whole body stops at the floor.
            motion.position.y += (-drop).min((FLOOR_M - lowest - drop).max(0.0));
        }
        let mut body: Vec<_> = rest
            .iter()
            .map(|(role, pose)| (*role, above(FLOOR_M, &motion, pose)))
            .collect();
        let mut arms = motion;
        let mut lift = 0.0;
        if legs.is_none() {
            let sat = self.sit(&rest, &mut body, guess.is_some());
            (arms, lift) = sat.unwrap_or((motion, motion.position.y.max(0.0)));
        }
        if let Some(legs) = &legs {
            // Over the spot where the body is now, the feet as they were.
            let mut level = motion;
            level.position.y = 0.0;
            let mut waist = motion * legs.waist;
            let top = legs.reach(&level, waist.position);
            lift = (waist.position.y - top - STRETCH_M).max(0.0);
            waist.position.y = waist.position.y.min(top + lift);
            waist.position.y = waist.position.y.max(SQUAT_M.min(legs.waist.position.y));
            set(&mut body, TrackerRole::Waist, waist);
            // What the waist did not rise, the chest shares.
            let short = (motion * legs.waist).position.y - waist.position.y;
            if let Some((_, chest)) = body.iter_mut().find(|(r, _)| *r == TrackerRole::Chest) {
                let torso = neck(&self.frozen).y - legs.waist.position.y;
                let up = (chest.position.y - (motion * legs.waist).position.y) / torso.max(0.1);
                chest.position.y -= short.max(0.0) * (1.0 - up).clamp(0.0, 1.0);
            }
            level.position.y = lift;
            legs.stand(&mut body, &level, &(level * legs.waist), &waist);
        }
        if let Some(guess) = guess {
            let low = pose_of(&rest, TrackerRole::Waist).map_or(0.0, |hip| hip.position.y);
            let (torso, out) = self.give_way(legs.as_ref(), low, drop, lift, guess);
            if torso > 0.0 {
                self.become_guess(
                    &rest,
                    &mut body,
                    &mut arms,
                    legs.as_ref(),
                    guess,
                    torso,
                    out,
                );
            }
        }
        if let (Some(legs), Some(_)) = (&legs, guess) {
            self.sit_down(&rest, &mut body, &mut arms, legs);
        }
        for (t, (_, pose)) in trackers.iter_mut().zip(&body) {
            t.tracker.pose = *pose;
        }
        for hand in hands {
            *hand = above(FLOOR_M, &arms, hand);
        }
    }

    /// Who was on their feet and lies back sits down first: the hips go to the
    /// floor where the neck was over them, the feet stay ahead and only the
    /// torso lies down. The guess, which sees just a low head going away,
    /// could lay the body towards the wrong side (2026-12-18).
    fn sit_down(
        &self,
        rest: &[(TrackerRole, Transform)],
        body: &mut [(TrackerRole, Transform)],
        arms: &mut Transform,
        legs: &Legs,
    ) {
        use TrackerRole as T;
        let (torso, out) = self.seat.share(&self.head);
        if torso <= 0.0 {
            return;
        }
        let (was, over) = (neck(&self.frozen), neck(&self.seat.head));
        let then = carry(was, over, self.seat.yaw);
        // The torso as long as it was, the hips a little behind the neck.
        let hung = then.rotation.rotate(legs.waist.position - was);
        let long = hung.length().max(SEAT_BACK_M);
        let down = (long * long - SEAT_BACK_M * SEAT_BACK_M).sqrt();
        let back = -Vec3::from_yaw(self.seat.head.rotation.robust_yaw()) * SEAT_BACK_M;
        let leant = (back - Vec3::UP * down).normalize_or(-Vec3::UP);
        let lean = Quat::from_rotation_arc(hung.normalize_or(-Vec3::UP), leant);
        let rotation = (lean * then.rotation).normalize();
        let trunk = Transform::new(over - rotation.rotate(was), rotation);
        let mut seated: Vec<_> = rest.iter().map(|(r, pose)| (*r, trunk * *pose)).collect();
        let mut waist = trunk * legs.waist;
        waist.position.y = waist.position.y.max(HIPS_M);
        set(&mut seated, T::Waist, waist);
        let mut level = then;
        level.position.y = 0.0;
        legs.sit(&mut seated, &level, &waist);

        let now = Self {
            frozen: self.seat.head,
            yaw: wrap_angle(self.yaw - self.seat.yaw),
            ..*self
        };
        let mut lying = seated.clone();
        let Some((carried, _)) = now.sit(&seated, &mut lying, true) else {
            return;
        };
        let about = neck(&self.head);
        for ((role, pose), (_, to)) in body.iter_mut().zip(&lying) {
            let from = *pose;
            let leg = !matches!(role, T::Waist | T::Chest | T::LeftElbow | T::RightElbow);
            *pose = mix(&from, to, if leg { out } else { torso });
            if matches!(role, T::Waist | T::Chest) {
                let (from, to) = (from.position - about, to.position - about);
                pose.position = about + swing(from, to, torso);
                pose.position.y = pose.position.y.max(FLOOR_M);
            }
        }
        *arms = mix(arms, &(carried * trunk), torso);
    }

    /// A body on the floor or in bed sits up and lies down about its hips,
    /// which stay where they are in the room, and the legs with them, while
    /// the neck is within a torso of them; from further away it takes them
    /// along. Returns what carries the arms, and how much higher the neck is
    /// than sitting up takes it; the legs only rise with it if they have
    /// nothing better to become (`wait`).
    fn sit(
        &self,
        rest: &[(TrackerRole, Transform)],
        body: &mut [(TrackerRole, Transform)],
        wait: bool,
    ) -> Option<(Transform, f32)> {
        use TrackerRole as T;
        let hip = pose_of(rest, T::Waist)?.position;
        let (about, was) = (neck(&self.head), neck(&self.frozen));
        let turned = Quat::from_axis_angle(Vec3::UP, self.yaw);
        let then = turned.rotate(hip - was);
        let torso = then.length().max(0.1);
        let off = (hip - about).horizontal();
        // Lying back, the neck takes the hips down as far as the floor.
        let over = (was.y - hip.y).min(LYING_M);
        let lower = (hip.y + over - about.y).max(0.0);
        // Passing over them, curled up, they sit down.
        let curled = (torso * BENT).powi(2) - off.length_squared();
        let least = curled.max(0.0).sqrt() - (about.y - hip.y + lower).max(0.0);
        let sink = lower + least.clamp(0.0, SIT_DOWN_M);
        let sink = sink.min((hip.y - FLOOR_M).max(0.0));
        let height = about.y - hip.y + sink;
        let spare = |height: f32| {
            let over = (height / torso - UPRIGHT).clamp(0.0, 2.0 * (1.0 - UPRIGHT));
            let reach = UPRIGHT + over - over * over / (4.0 * (1.0 - UPRIGHT));
            height - height.min(reach * torso)
        };
        let lift = (spare(height) - spare(was.y - hip.y)).max(0.0);
        let risen = height - lift;
        // How far from under the neck the hips are.
        let level = |length: f32| (length * length - risen * risen).max(0.0).sqrt();
        let (least, most) = (level(torso * BENT), level(torso * STRAIGHT));
        let away = off.length();
        let now = if away < least {
            // Which side of the neck they leave by, if it is right over them.
            let side = then.horizontal() * 0.1 * (1.0 - away / least);
            (off + side).normalize_or(Vec3::ZERO) * least
        } else {
            off * (most / away.max(1e-3)).min(1.0)
        };
        let now = now - Vec3::UP * risen;
        let down = -Vec3::UP;
        let raise = Quat::from_rotation_arc(then.normalize_or(down), now.normalize_or(down));
        let rotation = (raise * turned).normalize();
        let trunk = Transform::new(about - rotation.rotate(was), rotation);
        let shorter = now.length() / torso;
        let hip_now = about + now;
        // Lying the feet may be in the air; sitting up they come down to what
        // the hips are on.
        let sat = |up: f32| smoothstep(unlerp(SAT_UP.0, SAT_UP.1, up / torso));
        let before = sat(was.y - hip.y);
        let sat = (sat(risen) - before).max(0.0) / (1.0 - before).max(1e-3);
        let ground = (hip.y - FLAT_M).max(0.0) + ANKLES_M;
        for (role, pose) in body.iter_mut() {
            let Some(was) = pose_of(rest, *role) else {
                continue;
            };
            *pose = match role {
                T::Waist | T::Chest => {
                    let mut part = trunk * was;
                    part.position = about + (part.position - about) * shorter;
                    part
                }
                T::LeftElbow | T::RightElbow => trunk * was,
                _ => {
                    let from = turned.rotate(was.position - hip).horizontal();
                    let mut at = hip_now.horizontal() + from;
                    at.y = was.position.y - lower + if wait { 0.0 } else { lift };
                    Transform::new(at, (turned * was.rotation).normalize())
                }
            };
            pose.position.y = pose.position.y.max(FLOOR_M.min(was.position.y));
        }
        for (foot, knee) in [(T::LeftFoot, T::LeftKnee), (T::RightFoot, T::RightKnee)] {
            let high = pose_of(rest, foot).map_or(0.0, |foot| foot.position.y - ground);
            if let (Some(pose), true) = (pose_of(body, foot), high * sat > 0.0) {
                let knee = pose_of(body, knee).map(|knee| knee.position);
                set(body, foot, lower_foot(&pose, knee, high * sat));
            }
        }
        Some((trunk, lift))
    }

    /// How much of the torso and of the legs is the guess, `0..=1`.
    /// `low` is how high the hips of a body without legs to stand on were.
    fn give_way(
        &self,
        legs: Option<&Legs>,
        low: f32,
        drop: f32,
        lift: f32,
        guess: &BodyGuess,
    ) -> (f32, f32) {
        let Some(legs) = legs else {
            let way = (GOT_UP_M - 0.5 * low).max(0.15);
            let up = smoothstep((lift - SITTING_TALL_M) / way);
            return (up, up);
        };
        if lift > 0.0 {
            let up = smoothstep(lift / FLOATING_M);
            return (up, up);
        }
        let start = LOW_M.min(legs.waist.position.y - LOWERED_M);
        let waist = legs.waist.position.y + drop;
        let torso = smoothstep((start - waist) / (LOW_M - SQUAT_M));
        let (from, to) = LEGS_OUT_M;
        let low = smoothstep((from - neck(&self.head).y) / (from - to));
        (torso, torso * low.max(guess.lying()))
    }

    /// Blends `body` into the guess: `torso` of the trunk, `out` of the legs.
    /// The arms, which nobody sees, stay as they were on the trunk.
    #[allow(clippy::too_many_arguments)]
    fn become_guess(
        &self,
        rest: &[(TrackerRole, Transform)],
        body: &mut [(TrackerRole, Transform)],
        arms: &mut Transform,
        legs: Option<&Legs>,
        guess: &BodyGuess,
        torso: f32,
        out: f32,
    ) {
        use TrackerRole as T;
        let about = neck(&self.head);
        for role in [T::Waist, T::Chest] {
            if let (Some(from), Some(to)) = (pose_of(body, role), guess.pose(role)) {
                let mut pose = mix(&from, &to, torso);
                // Around the neck: half way between lying and up is half up,
                // not folded through the middle.
                pose.position = about + swing(from.position - about, to.position - about, torso);
                pose.position.y = pose.position.y.max(FLOOR_M.min(from.position.y));
                set(body, role, pose);
            }
        }
        // Folding from front to back the hips pass close under the neck.
        let spine = |body: &[(TrackerRole, Transform)]| {
            let waist = pose_of(body, T::Waist)?.position;
            Some((waist, pose_of(body, T::Chest)?))
        };
        if let (Some((hip, then)), Some((waist, mut chest))) = (spine(rest), spine(body)) {
            let least = hip.distance(then.position) * CURLED;
            let along = chest.position - waist;
            if along.length() < least {
                let along = along.normalize_or(Vec3::UP) * least;
                let up = along.y.max(FLOOR_M - waist.y);
                let level = (least * least - up * up).max(0.0).sqrt();
                chest.position = waist + along.horizontal().normalize_or(Vec3::ZERO) * level;
                chest.position.y = waist.y + up;
                set(body, T::Chest, chest);
            }
        }
        let trunk = [T::Chest, T::Waist].into_iter().find_map(|role| {
            let then = pose_of(rest, role)?;
            Some(pose_of(body, role)? * then.inverse())
        });
        *arms = trunk.unwrap_or(*arms);
        for role in [T::LeftElbow, T::RightElbow] {
            if let Some(pose) = pose_of(rest, role) {
                set(body, role, above(FLOOR_M, arms, &pose));
            }
        }
        if let (Some(legs), Some(waist)) = (legs, pose_of(body, T::Waist)) {
            let mut level = self.motion();
            level.position.y = 0.0;
            legs.stand(body, &level, &(level * legs.waist), &waist);
        }
        // Folded this far the frozen knees could bend to any side: they are
        // the first of the legs to go.
        for (role, share) in [
            (T::LeftFoot, out),
            (T::RightFoot, out),
            (T::LeftKnee, torso),
            (T::RightKnee, torso),
        ] {
            if let (Some(from), Some(to)) = (pose_of(body, role), guess.pose(role)) {
                set(body, role, mix(&from, &to, share));
            }
        }
    }

    /// The space changed (recenter): `head` is the same head in the new one.
    /// Returns what carries the old space into it, as the head shows it. Both
    /// spaces are on the floor, so heights stay.
    pub fn change_space(&mut self, head: Transform) -> Transform {
        let yaw = turn(self.head.rotation, head.rotation);
        let mut space = carry(neck(&self.head), neck(&head), yaw);
        space.position.y = 0.0;
        self.frozen = space * self.frozen;
        self.seat.head = space * self.seat.head;
        self.head = head;
        space
    }
}

/// `pose` moved, not under `floor` unless it was there before.
fn above(floor: f32, motion: &Transform, pose: &Transform) -> Transform {
    let mut moved = *motion * *pose;
    moved.position.y = moved.position.y.max(floor.min(pose.position.y));
    moved
}

/// From one arm of a lever to the other, turning instead of cutting across.
fn swing(from: Vec3, to: Vec3, t: f32) -> Vec3 {
    let (a, b) = (from.length(), to.length());
    let down = -Vec3::UP;
    let (along, until) = (from.normalize_or(down), to.normalize_or(down));
    let turn = Quat::IDENTITY.slerp(Quat::from_rotation_arc(along, until), t);
    turn.rotate(along) * (a + (b - a) * t)
}

fn mix(from: &Transform, to: &Transform, t: f32) -> Transform {
    Transform::new(
        from.position.lerp(to.position, t),
        from.rotation.slerp(to.rotation, t),
    )
}

fn pose_of(body: &[(TrackerRole, Transform)], role: TrackerRole) -> Option<Transform> {
    body.iter().find(|(r, _)| *r == role).map(|(_, pose)| *pose)
}

fn set(body: &mut [(TrackerRole, Transform)], role: TrackerRole, pose: Transform) {
    if let Some((_, at)) = body.iter_mut().find(|(r, _)| *r == role) {
        *at = pose;
    }
}

/// One leg as it was: the foot, its pose, the knee and its pose.
type Leg = (TrackerRole, Transform, TrackerRole, Option<Transform>);

/// The legs of a still body that stands on its feet.
#[derive(Clone, Debug)]
pub(crate) struct Legs {
    waist: Transform,
    sides: [Leg; 2],
}

impl Legs {
    pub(crate) fn of(body: &[(TrackerRole, Transform)]) -> Option<Self> {
        use TrackerRole as T;
        let waist = pose_of(body, T::Waist)?;
        let side = |foot, knee| Some((foot, pose_of(body, foot)?, knee, pose_of(body, knee)));
        let sides = [
            side(T::LeftFoot, T::LeftKnee)?,
            side(T::RightFoot, T::RightKnee)?,
        ];
        sides
            .iter()
            .all(|(_, foot, ..)| waist.position.y - foot.position.y > LEGS_DOWN_M)
            .then_some(Self { waist, sides })
    }

    /// Both bones of a leg, or what separates its ends.
    fn length(&self, (_, foot, _, knee): &Leg) -> f32 {
        let hip = self.waist.position;
        let straight = hip.distance(foot.position);
        let bones =
            |knee: &Transform| hip.distance(knee.position) + knee.position.distance(foot.position);
        knee.as_ref().map_or(straight, bones).max(straight)
    }

    /// Nearly straight: standing, not sitting nor crouching.
    pub(crate) fn straight(&self) -> bool {
        self.sides.iter().all(|leg| {
            let height = self.waist.position.y - leg.1.position.y;
            height > STANDING * self.length(leg).max(STANDING_M)
        })
    }

    /// How high a waist at `hip` gets with the feet carried by `level`.
    pub(crate) fn reach(&self, level: &Transform, hip: Vec3) -> f32 {
        let top = self.sides.iter().map(|leg| {
            let foot = (*level * leg.1).position;
            let off = (hip - foot).horizontal().length();
            foot.y + (self.length(leg).powi(2) - off * off).max(0.0).sqrt()
        });
        top.fold(f32::INFINITY, f32::min)
    }

    /// Puts the feet where `level` carries them and the knees between them
    /// and `waist`, which was at `hip`.
    pub(crate) fn stand(
        &self,
        body: &mut [(TrackerRole, Transform)],
        level: &Transform,
        hip: &Transform,
        waist: &Transform,
    ) {
        for (foot, at, knee, bent) in &self.sides {
            let at = *level * *at;
            set(body, *foot, at);
            if let Some(bent) = bent {
                let was = *level * *bent;
                let mut pose = was;
                pose.position = knee_between(hip, &was, &at, waist);
                let thigh = |hip: &Transform, knee: &Transform| {
                    (hip.position - knee.position).normalize_or(Vec3::UP)
                };
                let turn = Quat::from_rotation_arc(thigh(hip, &was), thigh(waist, &pose));
                pose.rotation = (turn * was.rotation).normalize();
                set(body, *knee, pose);
            }
        }
    }

    /// Sits on the floor at `waist`: the feet where `level` carries them, or
    /// further ahead, and the knees up.
    fn sit(&self, body: &mut [(TrackerRole, Transform)], level: &Transform, waist: &Transform) {
        let ahead = (level.rotation * self.waist.rotation).forward();
        let ahead = ahead.horizontal().normalize_or(Vec3::FORWARD);
        let hip = waist.position;
        for (foot, at, knee, bent) in &self.sides {
            let mut pose = *level * *at;
            let short = FEET_AHEAD_M - (pose.position - hip).dot(ahead);
            pose.position += ahead * short.max(0.0);
            set(body, *foot, pose);
            if let Some(bent) = bent {
                let was = *level * *bent;
                let (thigh, shin) = (
                    self.waist.position.distance(bent.position),
                    bent.position.distance(at.position),
                );
                let pole = hip + ahead + Vec3::UP * 2.0;
                let mut to = was;
                to.position = solve_two_bone(hip, pose.position, thigh, shin, pole).mid;
                let old = (*level * self.waist).position - was.position;
                let turn = Quat::from_rotation_arc(
                    old.normalize_or(Vec3::UP),
                    (hip - to.position).normalize_or(Vec3::UP),
                );
                to.rotation = (turn * was.rotation).normalize();
                set(body, *knee, to);
            }
        }
    }
}

/// The foot `down` lower, turning about the knee if there is one.
fn lower_foot(foot: &Transform, knee: Option<Vec3>, down: f32) -> Transform {
    let mut to = *foot;
    to.position.y -= down;
    if let Some(knee) = knee {
        let (shin, low) = (foot.position - knee, to.position - knee);
        let level = (shin.length_squared() - low.y * low.y).max(0.0).sqrt();
        let out = shin.horizontal().normalize_or(Vec3::ZERO) * level;
        to.position = knee + out + Vec3::UP * low.y;
        let down = -Vec3::UP;
        let shin = shin.normalize_or(down);
        let turn = Quat::from_rotation_arc(shin, (to.position - knee).normalize_or(down));
        to.rotation = (turn * foot.rotation).normalize();
    }
    to
}

/// Where the knee of a leg goes with the hip at `now` instead of `hip`, its
/// two bones as long as before. It bends further the way it did, and ahead.
fn knee_between(hip: &Transform, knee: &Transform, foot: &Transform, now: &Transform) -> Vec3 {
    let thigh = hip.position.distance(knee.position);
    let shin = knee.position.distance(foot.position);
    // How far along the line from hip to foot, and how far off it.
    let split = |hip: Vec3| {
        let line = foot.position - hip;
        let length = line.length().max(1e-3);
        let along = (thigh * thigh - shin * shin + length * length) / (2.0 * length);
        let along = along.clamp(-thigh, thigh);
        let off = (thigh * thigh - along * along).max(0.0).sqrt();
        (line.normalize_or(-Vec3::UP), along, off)
    };
    let (old, at, before) = split(hip.position);
    let (line, along, off) = split(now.position);
    let out = knee.position - hip.position - old * at;
    let ahead = now.rotation.forward().horizontal();
    let ahead = ahead.normalize_or(Vec3::FORWARD);
    // Up too, which only counts once the leg is far from upright.
    let side = out + (ahead + Vec3::UP) * (off - before).max(0.0);
    let side = side - line * side.dot(line);
    now.position + line * along + side.normalize_or(ahead) * off
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::estimator::TrackerPose;
    use crate::supervisor::{SupervisorReason, SupervisorState};
    use TrackerRole as T;

    const STANDING: [(TrackerRole, [f32; 3]); 6] = [
        (T::Waist, [0.0, 0.88, 0.0]),
        (T::LeftFoot, [-0.1, 0.09, 0.02]),
        (T::RightFoot, [0.1, 0.09, 0.0]),
        (T::LeftKnee, [-0.1, 0.47, -0.02]),
        (T::RightKnee, [0.1, 0.47, -0.02]),
        (T::Chest, [0.0, 1.27, 0.0]),
    ];

    fn frozen(at: &[(TrackerRole, [f32; 3])]) -> Vec<SupervisedTracker> {
        at.iter()
            .map(|(role, at)| SupervisedTracker {
                tracker: TrackerPose {
                    role: *role,
                    pose: Transform::new(Vec3::from_array(*at), Quat::IDENTITY),
                    linear_velocity: Vec3::ZERO,
                    angular_velocity: Vec3::ZERO,
                    confidence: 1.0,
                    planted: false,
                },
                state: SupervisorState::Tracking,
                reason: SupervisorReason::Accepted,
                held: true,
                stale: true,
            })
            .collect()
    }

    fn at(trackers: &[SupervisedTracker], role: TrackerRole) -> Vec3 {
        let found = trackers.iter().find(|t| t.tracker.role == role);
        found.unwrap().tracker.pose.position
    }

    #[test]
    fn crouching_bends_the_knees_and_leaves_the_feet_on_the_floor() {
        let eyes = Vec3::new(0.0, 1.6, 0.0);
        let mut anchor = HeadAnchor::new(head(eyes, 0.0, 0.0));
        let rest = frozen(&STANDING);
        let mut last = rest.clone();
        for i in 0..=130 {
            // Down to the floor, while walking 1.3 m and turning around.
            let down = i as f32 / 100.0;
            let step = Vec3::new(down, -down, 0.0);
            anchor.follow(head(eyes + step, i as f32, 0.0));
            let mut now = rest.clone();
            let mut hands = [Transform::new(Vec3::new(0.3, 0.8, -0.2), Quat::IDENTITY)];
            anchor.place(&mut now, &mut hands, None);
            assert!(hands[0].position.y >= FLOOR_M);
            for (now, last) in now.iter().zip(&last) {
                let (now, last) = (&now.tracker, &last.tracker);
                assert!(now.pose.position.y >= 0.05 - 1e-4, "{i} {:?}", now.role);
                let moved = now.pose.position.distance(last.pose.position);
                assert!(moved < 0.08, "{i} {:?} {moved}", now.role);
            }
            let waist = at(&now, T::Waist);
            assert!((waist.y - (0.88 - down).max(SQUAT_M)).abs() < 1e-3);
            for (foot, knee) in [(T::LeftFoot, T::LeftKnee), (T::RightFoot, T::RightKnee)] {
                assert!((at(&now, foot).y - 0.09).abs() < 1e-4);
                for (a, b) in [(T::Waist, knee), (knee, foot)] {
                    let bone = at(&now, a).distance(at(&now, b));
                    assert!((bone - at(&rest, a).distance(at(&rest, b))).abs() < 0.01);
                }
            }
            last = now;
        }
        // Crouched, the knees are ahead.
        anchor = HeadAnchor::new(head(eyes, 0.0, 0.0));
        anchor.follow(head(eyes - Vec3::UP * 0.4, 0.0, 0.0));
        let mut now = rest.clone();
        anchor.place(&mut now, &mut [], None);
        assert!(at(&now, T::LeftKnee).z < -0.25);
    }

    #[test]
    fn getting_up_from_a_crouch_straightens_the_legs_before_lifting_the_feet() {
        // Frozen with the knees bent and the torso a little short.
        let crouch = [
            (T::Waist, [0.0, 0.75, 0.1]),
            (T::LeftFoot, [-0.1, 0.09, 0.02]),
            (T::RightFoot, [0.1, 0.09, 0.0]),
            (T::LeftKnee, [-0.1, 0.45, -0.15]),
            (T::RightKnee, [0.1, 0.45, -0.15]),
            (T::Chest, [0.0, 1.12, 0.0]),
        ];
        let rest = frozen(&crouch);
        let eyes = Vec3::new(0.0, 1.4, 0.0);
        let mut last = rest.clone();
        for i in 0..=60 {
            let up = i as f32 / 200.0;
            let mut anchor = HeadAnchor::new(head(eyes, 0.0, 0.0));
            anchor.follow(head(eyes + Vec3::UP * up, 0.0, 0.0));
            let mut now = rest.clone();
            anchor.place(&mut now, &mut [], None);
            for (now, last) in now.iter().zip(&last) {
                let moved = now.tracker.pose.position;
                let moved = moved.distance(last.tracker.pose.position);
                assert!(moved < 0.04, "{i} {:?} {moved}", now.tracker.role);
            }
            let off = at(&now, T::LeftFoot).y - 0.09;
            assert!(up > 0.15 || off.abs() < 1e-4, "{up} {off}");
            // Taller than the user is, the neck does not stretch either.
            let torso = at(&now, T::Chest).y - at(&now, T::Waist).y;
            assert!((0.365..0.37 + STRETCH_M).contains(&torso), "{up} {torso}");
            assert!((at(&now, T::Waist).y - 0.75 - up).abs() < STRETCH_M + 1e-3);
            last = now;
        }
        assert!(at(&last, T::LeftFoot).y > 0.15);
    }

    /// The menu opened in `rest`; the head goes through `path` in 2 s and
    /// stays. Everything moves without jumps, over the floor.
    fn behind_the_menu(
        rest: &[SupervisedTracker],
        path: impl Fn(f32) -> Transform,
    ) -> Vec<SupervisedTracker> {
        let start = path(0.0);
        let mut anchor = HeadAnchor::new(start);
        let mut guess = BodyGuess::new(&crate::meta::tests::skeleton(), &start).unwrap();
        let mut last = rest.to_vec();
        for i in 0..288_u32 {
            let head = path((i as f32 / 144.0).min(1.0));
            anchor.follow(head);
            guess.follow(&head, u64::from(i + 1) * 13_888_889);
            let mut now = rest.to_vec();
            let mut hands = [Transform::new(Vec3::new(0.3, 0.8, -0.2), Quat::IDENTITY)];
            anchor.place(&mut now, &mut hands, Some(&guess));
            assert!(hands[0].position.y >= FLOOR_M - 1e-4);
            for (now, last) in now.iter().zip(&last) {
                let (now, last) = (&now.tracker, &last.tracker);
                assert!(now.pose.position.y > 0.03, "{i} {:?}", now.role);
                let moved = now.pose.position.distance(last.pose.position);
                assert!(moved < 0.1, "{i} {:?} {moved}", now.role);
            }
            let torso = at(&now, T::Waist).distance(at(&now, T::Chest));
            assert!((0.25..0.5).contains(&torso), "{i} {torso}");
            last = now;
        }
        last
    }

    #[test]
    fn lying_down_behind_the_menu_lays_the_whole_body_on_the_floor() {
        let rest = frozen(&STANDING);
        let lying = behind_the_menu(&rest, |t| {
            // Back onto the floor, face up.
            head(Vec3::new(0.0, 1.6 - 1.42 * t, 0.5 * t), 0.0, 80.0 * t)
        });
        let neck = Vec3::new(0.0, 0.1, 0.5);
        assert!(at(&lying, T::Waist).y < 0.2, "{:?}", at(&lying, T::Waist));
        // The feet towards where the user looked, away from the head, knees up.
        for foot in [T::LeftFoot, T::RightFoot] {
            let foot = at(&lying, foot);
            assert!(foot.y < 0.2 && foot.z < neck.z - 0.9, "{foot:?}");
        }
        let chest = lying.iter().find(|t| t.tracker.role == T::Chest).unwrap();
        assert!(chest.tracker.pose.rotation.up().y < 0.5);
    }

    #[test]
    fn kneeling_behind_the_menu_does_not_squash_the_torso() {
        let rest = frozen(&STANDING);
        let low = behind_the_menu(&rest, |t| {
            head(Vec3::new(0.0, 1.6 - 0.85 * t, 0.0), 0.0, 0.0)
        });
        assert!(at(&low, T::Waist).y < 0.3);
        assert!(at(&low, T::Chest).y > at(&low, T::Waist).y + 0.2);
        // Over feet that stayed.
        near(at(&low, T::LeftFoot), at(&rest, T::LeftFoot));
    }

    #[test]
    fn a_body_frozen_bent_over_straightens_instead_of_floating() {
        // Hands on the knees: the waist far behind the neck.
        let bent = frozen(&[
            (T::Waist, [0.0, 0.5, 0.45]),
            (T::LeftFoot, [-0.1, 0.09, 0.3]),
            (T::RightFoot, [0.1, 0.09, 0.3]),
            (T::LeftKnee, [-0.1, 0.38, 0.05]),
            (T::RightKnee, [0.1, 0.38, 0.05]),
            (T::Chest, [0.0, 0.77, 0.23]),
        ]);
        let up = behind_the_menu(&bent, |t| {
            head(Vec3::new(0.0, 0.93 + 0.67 * t, 0.0), 0.0, 0.0)
        });
        for foot in [T::LeftFoot, T::RightFoot] {
            assert!(at(&up, foot).y < 0.12, "{:?}", at(&up, foot));
        }
        let waist = at(&up, T::Waist);
        assert!(waist.y > 0.75 && waist.z < 0.25, "{waist:?}");
    }

    #[test]
    fn getting_up_from_bed_behind_the_menu_stands_the_body_up() {
        let bed = frozen(&[
            (T::Waist, [0.0, 0.5, -0.6]),
            (T::LeftFoot, [-0.1, 0.45, -1.4]),
            (T::RightFoot, [0.1, 0.45, -1.4]),
            (T::Chest, [0.0, 0.52, -0.2]),
        ]);
        let up = behind_the_menu(&bed, |t| {
            head(Vec3::new(0.0, 0.6 + t, 0.0), 0.0, 80.0 * (1.0 - t))
        });
        assert!(at(&up, T::LeftFoot).y < 0.15);
        assert!(at(&up, T::Waist).y > 0.7);
    }

    #[test]
    fn sitting_up_behind_the_menu_turns_the_torso_about_still_hips() {
        // On the floor, knees up, the head towards +Z.
        let floor = [
            (T::Waist, [0.0, 0.08, -0.5]),
            (T::LeftFoot, [-0.1, 0.1, -1.05]),
            (T::RightFoot, [0.1, 0.1, -1.05]),
            (T::LeftKnee, [-0.1, 0.4, -0.75]),
            (T::RightKnee, [0.1, 0.4, -0.75]),
            (T::Chest, [0.0, 0.1, -0.12]),
        ];
        let rest = frozen(&floor);
        let hip = at(&rest, T::Waist);
        // The head whose neck is on a torso leaning back this much.
        let lean = |degrees: f32| {
            let (up, back) = (90.0 - degrees).to_radians().sin_cos();
            let top = hip + Vec3::new(0.0, up, back) * 0.5;
            let mut eyes = head(Vec3::ZERO, 0.0, degrees);
            eyes.position = top - neck(&eyes);
            eyes
        };
        for end in [40.0, 10.0] {
            let sat = behind_the_menu(&rest, |t| lean(88.0 + (end - 88.0) * t));
            for (role, _) in floor.iter().filter(|(role, _)| *role != T::Chest) {
                let moved = at(&sat, *role).distance(at(&rest, *role));
                assert!(moved < 0.09, "{end} {role:?} {moved}");
            }
            let chest = at(&sat, T::Chest);
            let along = (chest - hip).normalize_or(Vec3::UP);
            let torso = (neck(&lean(end)) - hip).normalize_or(Vec3::UP);
            assert!(along.dot(torso) > 0.95, "{end} {chest:?}");
        }
        // And on to their feet.
        let up = behind_the_menu(&rest, |t| {
            let mut eyes = lean(88.0 * (1.0 - t));
            eyes.position.y += t * t;
            eyes
        });
        assert!(at(&up, T::LeftFoot).y < 0.15);
        assert!(at(&up, T::Waist).y > 0.7);
    }

    /// Sitting on the floor with the legs ahead, leaning forward a little.
    const SITTING: [(TrackerRole, [f32; 3]); 6] = [
        (T::Waist, [0.0, 0.12, 0.1]),
        (T::LeftFoot, [-0.1, 0.09, -0.6]),
        (T::RightFoot, [0.1, 0.09, -0.6]),
        (T::LeftKnee, [-0.1, 0.33, -0.3]),
        (T::RightKnee, [0.1, 0.33, -0.3]),
        (T::Chest, [0.0, 0.46, 0.03]),
    ];

    /// The head on a neck at `at`, looking up by `pitch` degrees.
    fn head_over(at: Vec3, pitch: f32) -> Transform {
        let mut eyes = head(Vec3::ZERO, 0.0, pitch);
        eyes.position = at - neck(&eyes);
        eyes
    }

    #[test]
    fn lying_back_from_sitting_behind_the_menu_lays_the_torso_down() {
        // 2026-12-18: the torso stayed upright with the head under it.
        let rest = frozen(&SITTING);
        let lying = behind_the_menu(&rest, |t| {
            let (up, back) = (90.0 * (1.0 - t)).to_radians().sin_cos();
            let at = Vec3::new(0.0, 0.14 + 0.48 * up, -0.02 + 0.12 * t + 0.48 * back);
            head_over(at, 80.0 * t)
        });
        let (waist, chest) = (at(&lying, T::Waist), at(&lying, T::Chest));
        assert!(chest.y < 0.2 && waist.y < 0.15, "{waist:?} {chest:?}");
        assert!(chest.z > waist.z + 0.25, "{waist:?} {chest:?}");
        assert!(waist.distance(at(&rest, T::Waist)) < 0.12, "{waist:?}");
        for foot in [T::LeftFoot, T::RightFoot] {
            assert!(at(&lying, foot).distance(at(&rest, foot)) < 0.12);
        }
    }

    #[test]
    fn lying_back_from_a_crouch_behind_the_menu_leaves_the_hips_by_the_feet() {
        // 2026-12-18: the hips ended up beyond the head, the feet apart.
        let rest = frozen(&[
            (T::Waist, [0.0, 0.33, 0.1]),
            (T::LeftFoot, [-0.1, 0.07, -0.1]),
            (T::RightFoot, [0.1, 0.07, -0.1]),
            (T::LeftKnee, [-0.1, 0.43, -0.3]),
            (T::RightKnee, [0.1, 0.43, -0.3]),
            (T::Chest, [0.0, 0.68, 0.05]),
        ]);
        let lying = behind_the_menu(&rest, |t| {
            // Down onto the floor first, and then back on it.
            let (down, back) = ((t / 0.5).min(1.0), ((t - 0.5) / 0.5).max(0.0));
            let (up, away) = (90.0 * (1.0 - back)).to_radians().sin_cos();
            let at = Vec3::new(0.0, 0.8 - 0.18 * down - 0.48 * (1.0 - up), 0.5 * away);
            head_over(at, 30.0 * back)
        });
        let (waist, chest) = (at(&lying, T::Waist), at(&lying, T::Chest));
        assert!(waist.y < 0.2 && chest.y < 0.25, "{waist:?} {chest:?}");
        assert!(waist.z < 0.15 && chest.z > waist.z + 0.25, "{waist:?}");
        for (foot, knee) in [(T::LeftFoot, T::LeftKnee), (T::RightFoot, T::RightKnee)] {
            let (foot, knee) = (at(&lying, foot), at(&lying, knee));
            assert!(foot.y < 0.12 && foot.z < waist.z - 0.35, "{foot:?}");
            assert!(knee.y > foot.y + 0.1 && knee.z < waist.z, "{knee:?}");
        }
    }

    #[test]
    fn sitting_up_behind_the_menu_puts_raised_feet_down() {
        // As Meta leaves them lying down, on the floor and 0.4 m over it.
        for bed in [0.0, 0.4] {
            let rest = frozen(&[
                (T::Waist, [0.0, 0.08 + bed, -0.5]),
                (T::LeftFoot, [-0.1, 0.28 + bed, -1.15]),
                (T::RightFoot, [0.1, 0.24 + bed, -1.15]),
                (T::LeftKnee, [-0.1, 0.38 + bed, -0.8]),
                (T::RightKnee, [0.1, 0.38 + bed, -0.8]),
                (T::Chest, [0.0, 0.1 + bed, -0.12]),
            ]);
            let sat = behind_the_menu(&rest, |t| {
                let (up, back) = (80.0 * t).to_radians().sin_cos();
                let at = Vec3::new(0.0, 0.1 + bed + 0.48 * up, -0.5 + 0.48 * back);
                head_over(at, 80.0 * (1.0 - t))
            });
            for (foot, knee) in [(T::LeftFoot, T::LeftKnee), (T::RightFoot, T::RightKnee)] {
                let up = at(&sat, foot).y - bed;
                assert!((0.04..0.11).contains(&up), "{bed} {up}");
                let shin = |body: &[SupervisedTracker]| at(body, foot).distance(at(body, knee));
                assert!((shin(&sat) - shin(&rest)).abs() < 0.02);
            }
        }
    }

    #[test]
    fn crouching_to_look_at_the_floor_behind_the_menu_is_not_lying_face_down() {
        // 2026-12-18: the feet went a metre behind, and the torso with them.
        let rest = frozen(&STANDING);
        let start = head_over(Vec3::new(0.0, 1.5, 0.0), -75.0);
        let mut anchor = HeadAnchor::new(start);
        let mut guess = BodyGuess::new(&crate::meta::tests::skeleton(), &start).unwrap();
        for i in 0..432_u32 {
            let s = i as f32 / 72.0;
            let low = smoothstep((s - 0.5) / 1.2) - smoothstep((s - 3.0) / 0.8);
            let eyes = head_over(Vec3::new(0.0, 1.5 - 0.86 * low, 0.0), -75.0);
            anchor.follow(eyes);
            guess.follow(&eyes, u64::from(i + 1) * 13_888_889);
            let mut now = rest.clone();
            anchor.place(&mut now, &mut [], Some(&guess));
            for role in [T::LeftFoot, T::RightFoot, T::Waist] {
                let off = at(&now, role).horizontal().length();
                assert!(off < 0.5, "{s} {role:?} {off}");
            }
        }
    }

    #[test]
    fn looking_at_the_floor_after_getting_up_keeps_the_hips_under_the_neck() {
        let rest = frozen(&SITTING);
        let start = head_over(Vec3::new(0.0, 0.6, 0.0), 0.0);
        let mut anchor = HeadAnchor::new(start);
        let mut guess = BodyGuess::new(&crate::meta::tests::skeleton(), &start).unwrap();
        let mut farthest = 0.0_f32;
        for i in 0..576_u32 {
            let s = i as f32 / 72.0;
            let up = smoothstep((s - 1.0) / 1.5);
            // Looking for their feet on the way up, which takes them back.
            let look = smoothstep((s - 1.0) / 1.0);
            let back = 0.3 * smoothstep((s - 2.2) / 0.8);
            let at = Vec3::new(0.0, 0.6 + 0.9 * up - 0.03 * look, back);
            let eyes = head_over(at, -65.0 * look);
            anchor.follow(eyes);
            guess.follow(&eyes, u64::from(i + 1) * 13_888_889);
            let mut now = rest.clone();
            anchor.place(&mut now, &mut [], Some(&guess));
            if s > 3.0 {
                let waist = self::at(&now, T::Waist);
                farthest = farthest.max((waist - neck(&eyes)).horizontal().length());
            }
        }
        assert!(farthest < 0.13, "{farthest}");
    }

    #[test]
    fn swaying_while_sitting_behind_the_menu_leaves_the_legs_alone() {
        let rest = frozen(&SITTING);
        let mut farthest = 0.0_f32;
        for end in [(0.08, 0.02), (-0.08, 0.06), (0.0, 0.1)] {
            let sat = behind_the_menu(&rest, |t| {
                head_over(Vec3::new(end.0 * t, 0.6 + end.1 * t, 0.0), 0.0)
            });
            for role in [T::LeftFoot, T::RightFoot, T::LeftKnee, T::RightKnee] {
                farthest = farthest.max(at(&sat, role).distance(at(&rest, role)));
            }
        }
        assert!(farthest < 0.06, "{farthest}");
    }

    #[test]
    fn the_feet_of_who_got_up_behind_the_menu_do_not_dance() {
        let rest = frozen(&SITTING);
        let start = head_over(Vec3::new(0.0, 0.6, 0.0), 0.0);
        let mut anchor = HeadAnchor::new(start);
        let mut guess = BodyGuess::new(&crate::meta::tests::skeleton(), &start).unwrap();
        let mut last: Option<Vec<SupervisedTracker>> = None;
        let mut fastest = 0.0_f32;
        for i in 0..720_u32 {
            let s = i as f32 / 72.0;
            let up = smoothstep((s - 1.0) / 1.5);
            // Up, where the feet step under the body, and then 0.6 m aside.
            let aside = 0.6 * smoothstep((s - 4.0) / 3.0);
            let eyes = head_over(Vec3::new(aside, 0.6 + 0.88 * up, 0.0), 0.0);
            anchor.follow(eyes);
            guess.follow(&eyes, u64::from(i + 1) * 13_888_889);
            let mut now = rest.clone();
            anchor.place(&mut now, &mut [], Some(&guess));
            if let Some(last) = last.filter(|_| s > 2.5) {
                for foot in [T::LeftFoot, T::RightFoot] {
                    fastest = fastest.max(at(&now, foot).distance(at(&last, foot)) * 72.0);
                }
            }
            last = Some(now);
        }
        assert!((0.3..2.4).contains(&fastest), "{fastest} m/s");
        let last = last.unwrap();
        assert!((at(&last, T::LeftFoot).x - 0.5).abs() < 0.15);
    }

    #[test]
    fn a_lying_body_stays_in_one_piece_and_above_the_floor() {
        let bed = [
            (T::Waist, [0.0, 0.5, 0.6]),
            (T::LeftFoot, [-0.1, 0.45, 1.4]),
            (T::RightFoot, [0.1, 0.45, 1.4]),
            (T::Chest, [0.0, 0.52, 0.2]),
        ];
        let rest = frozen(&bed);
        let eyes = Vec3::new(0.0, 0.6, -0.2);
        for (down, real) in [(0.2, 0.2), (0.55, 0.4)] {
            let mut anchor = HeadAnchor::new(head(eyes, 0.0, 80.0));
            anchor.follow(head(eyes - Vec3::UP * down, 0.0, 80.0));
            let mut now = rest.clone();
            anchor.place(&mut now, &mut [], None);
            for (role, _) in bed {
                // On the floor each part rests on its own.
                let (now, then) = (at(&now, role), at(&rest, role) - Vec3::UP * real);
                assert!(now.distance(then) < 0.075, "{down} {role:?} {now:?}");
                assert!(now.y >= FLOOR_M - 1e-4);
                assert!(down > real || now.distance(then) < 1e-3, "{role:?}");
            }
        }
    }

    const WAIST: Vec3 = Vec3::new(0.0, 0.95, 0.02);

    fn head(position: Vec3, yaw: f32, pitch: f32) -> Transform {
        Transform::new(
            position,
            Quat::from_axis_angle(Vec3::UP, yaw.to_radians())
                * Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), pitch.to_radians()),
        )
    }

    fn near(a: Vec3, b: Vec3) {
        assert!(a.distance(b) < 1e-3, "{a:?} {b:?}");
    }

    #[test]
    fn the_body_moves_with_the_head_in_every_axis() {
        let eyes = Vec3::new(0.0, 1.6, 0.0);
        let mut anchor = HeadAnchor::new(head(eyes, 0.0, 0.0));
        near(anchor.motion().transform_point(WAIST), WAIST);
        let step = Vec3::new(0.4, -0.5, 0.7);
        anchor.follow(head(eyes + step, 0.0, 0.0));
        near(anchor.motion().transform_point(WAIST), WAIST + step);
    }

    #[test]
    fn nodding_and_looking_aside_leave_the_body_alone() {
        let start = head(Vec3::new(0.0, 1.6, 0.0), 0.0, 0.0);
        let pivot = neck(&start);
        let mut anchor = HeadAnchor::new(start);
        for (yaw, pitch) in [(0.0, 40.0), (0.0, -50.0), (45.0, 0.0), (-45.0, 20.0)] {
            let mut turned = head(Vec3::ZERO, yaw, pitch);
            turned.position = pivot - turned.rotation.rotate(EYES_TO_NECK);
            anchor.follow(turned);
            near(anchor.motion().transform_point(WAIST), WAIST);
            assert!(anchor.motion().rotation.angle_to(Quat::IDENTITY) < 1e-3);
        }
    }

    #[test]
    fn turning_around_takes_the_body_along() {
        let mut anchor = HeadAnchor::new(head(Vec3::new(0.0, 1.6, 0.0), 0.0, 0.0));
        for degrees in 0..=400 {
            anchor.follow(head(Vec3::new(0.0, 1.6, 0.0), degrees as f32, 0.0));
        }
        // The neck keeps its 50°, through the half turn too.
        let body = turn(Quat::IDENTITY, anchor.motion().rotation).to_degrees();
        assert!((body - -10.0).abs() < 0.5, "{body}");
    }

    #[test]
    fn a_recenter_keeps_the_body_under_the_head() {
        let old = head(Vec3::new(1.0, 1.6, 2.0), 30.0, 10.0);
        let mut anchor = HeadAnchor::new(old);
        let moved = head(Vec3::new(1.2, 1.5, 2.0), 110.0, 0.0);
        anchor.follow(moved);
        let shown = anchor.motion().transform_point(WAIST);
        let space = carry(
            Vec3::new(0.3, 0.0, -2.0),
            Vec3::ZERO,
            -80.0_f32.to_radians(),
        );
        let found = anchor.change_space(space * moved);
        near(found.transform_point(shown), space.transform_point(shown));
        near(
            (anchor.motion() * found).transform_point(WAIST),
            space.transform_point(shown),
        );
    }
}
