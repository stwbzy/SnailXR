//! Lying on a bed or the floor: how the body rolls over, and where the legs
//! rest.
//!
//! Rolling over ([`LyingRoll`]) goes from one resting side to another (back,
//! either side, face down), never stopping half way: a glance only lifts a
//! shoulder. It runs down the body like a real one, chest first, hips after
//! it and the legs last, each starting and stopping smoothly.
//!
//! What tells a glance from a roll are the hands. On the back they lie one on
//! each side of the body; on a side both are in front of the chest, on the
//! side the face looks to (seen in every recording of a user in bed).
//!
//! They also tell a side from lying face down with the head turned, and the
//! arms how far the chest is turned in between ([`Arms`]): it turns to where
//! both shoulders reach the hands at ease.
//!
//! The legs ([`LyingLegs`]) rest apart and almost straight on the back. On a
//! side the upper one bends forward over the lower one. They stay where they
//! lie until the body has clearly moved.

use core::f32::consts::{PI, TAU};

use crate::math::{angle_diff, smoothstep, unlerp, wrap_angle, Quat, Transform, Vec3};
use crate::skeleton::BodyProportions;

const DEG: f32 = PI / 180.0;
/// Left, right.
const SIDES: [f32; 2] = [-1.0, 1.0];

/// Roll of the body resting on a side.
const SIDE_ROLL: f32 = 82.0 * DEG;
/// Head roll that leaves the back for a side.
const LEAVE_BACK: f32 = 62.0 * DEG;
/// The same with both hands on that side already: the body is on its way.
const LEAVE_BACK_AGREE: f32 = 48.0 * DEG;
/// With a hand on each side it is only looking: the neck alone gets here.
const LEAVE_BACK_APART: f32 = 97.0 * DEG;
/// On a side: the head back up to here goes back onto the back, past the
/// second one onto the front.
const LEAVE_SIDE: (f32, f32) = (30.0 * DEG, 140.0 * DEG);
/// Face down, the head turned to a side stays this far from facing up.
const LEAVE_FRONT: f32 = 75.0 * DEG;
/// Between a side and face down the head may look the same way (turned to a
/// side): from the first angle on, hands on both sides mean face down; up to
/// the second one, both hands where the face looks mean that side.
const FRONT_APART: f32 = 112.0 * DEG;
const SIDE_TOGETHER: f32 = 135.0 * DEG;
/// A neck does not turn further than this: the body did.
const NECK_LIMIT: f32 = 105.0 * DEG;
/// How long the head holds a new side before the body goes there: with the
/// hands there too, without knowing, and with the hands saying otherwise.
const DWELL_AGREE_S: f32 = 0.05;
const DWELL_S: f32 = 0.25;
const DWELL_DISAGREE_S: f32 = 1.0;
/// Before that is face down for sure, the head turned to a side.
const DWELL_FRONT_S: f32 = 0.3;
/// Both hands this far to one side of the neck, metres.
const HANDS_ASIDE_M: f32 = 0.06;
/// Turning the head lifts a shoulder: from this twist on, by this share, up
/// to this much, and the hips follow a share of it.
const LEAN_FROM: f32 = 25.0 * DEG;
const LEAN_SHARE: f32 = 0.45;
const LEAN_MAX: f32 = 22.0 * DEG;
const LEAN_HIPS: f32 = 0.35;
/// The chest turns this far, in this many steps to each side, looking for
/// ease of the arms; the hips follow a share of it.
const EASE_MAX: f32 = 30.0 * DEG;
const EASE_STEPS: i32 = 6;
const EASE_HIPS: f32 = 0.3;
/// Turn of the chest as unwelcome as an arm one unit out of its ease.
const EASE_TURN: f32 = 22.0 * DEG;
/// Shoulder to wrist, as a share of the arm, within which an arm is at ease;
/// a wrist this far beyond it, or this far behind the chest, is one unit out.
const ARM_EASE: (f32, f32) = (0.15, 0.90);
const ARM_UNIT_M: f32 = 0.04;
/// Hands on the bed beside the body are this far behind the chest.
const ARM_BEHIND_M: f32 = 0.12;
/// Lying on a side the chest never turns further face down than this: the
/// arms would go through it.
const SIDE_MAX: f32 = 95.0 * DEG;
/// How fast the chest goes to another side and the hips follow it, and how
/// fast it leans and eases the arms (critically damped), 1/s.
const CHEST_RATE: f32 = 9.5;
const HIPS_RATE: f32 = 13.0;
const LEAN_RATE: f32 = 5.0;
const EASE_RATE: f32 = 6.0;
/// Lying down straight onto a side, the hips start this much of the way.
const ENTRY_HIPS: f32 = 0.5;
/// The waist does not twist further than this.
const WAIST_TWIST: f32 = 45.0 * DEG;

/// Critically damped move of `x` (as an offset from its target) with speed
/// `v`: no jump in speed when the target changes, no overshoot.
fn settle<T>(offset: T, v: T, rate: f32, dt: f32) -> (T, T)
where
    T: Copy
        + core::ops::Add<Output = T>
        + core::ops::Sub<Output = T>
        + core::ops::Mul<f32, Output = T>,
{
    let decay = (-rate * dt).exp();
    let step = (v + offset * rate) * dt;
    ((offset + step) * decay, (v - step * rate) * decay)
}

/// An angle that follows its target the short way round.
#[derive(Clone, Copy, Debug, Default)]
struct Follow {
    angle: f32,
    speed: f32,
}

impl Follow {
    fn to(&mut self, target: f32, rate: f32, dt: f32) {
        let (offset, speed) = settle(angle_diff(target, self.angle), self.speed, rate, dt);
        self.angle = wrap_angle(target + offset);
        self.speed = speed;
    }
}

/// What the body rests on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Rest {
    #[default]
    Back,
    /// `1.0` towards positive rolls, `-1.0` the other way.
    Side(f32),
    Front,
}

impl Rest {
    fn roll(self) -> f32 {
        match self {
            Self::Back => 0.0,
            Self::Side(s) => s * SIDE_ROLL,
            Self::Front => PI,
        }
    }

    /// The side `head` (its roll) and the hands belong to, coming from this
    /// one.
    fn next(self, head: f32, hands: HandsAside) -> Self {
        let turned = head.abs();
        let agree = hands == HandsAside::Together(head.signum());
        let leave_back = match hands {
            _ if agree => LEAVE_BACK_AGREE,
            HandsAside::Apart if self == Self::Back => LEAVE_BACK_APART,
            _ => LEAVE_BACK,
        };
        let from_any = || {
            if turned > LEAVE_SIDE.1 {
                Self::Front
            } else if turned > leave_back {
                Self::Side(head.signum())
            } else {
                Self::Back
            }
        };
        match self {
            Self::Side(_) if hands == HandsAside::Apart && turned > FRONT_APART => Self::Front,
            Self::Side(s) if (LEAVE_SIDE.0..=LEAVE_SIDE.1).contains(&(s * head)) => self,
            Self::Front if agree && (LEAVE_BACK_AGREE..SIDE_TOGETHER).contains(&turned) => {
                Self::Side(head.signum())
            }
            Self::Front if turned > LEAVE_FRONT => self,
            _ => from_any(),
        }
    }
}

/// Which side of the body the hands are on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HandsAside {
    /// A hand is not tracked.
    Unknown,
    /// One on each side (or in the middle).
    Apart,
    /// Both towards positive (`1.0`) or negative (`-1.0`) rolls.
    Together(f32),
}

impl HandsAside {
    /// `side`: the direction of positive rolls.
    pub fn of(hands: [Option<Vec3>; 2], neck: Vec3, side: Vec3) -> Self {
        let [Some(l), Some(r)] = hands.map(|h| h.map(|h| (h - neck).dot(side))) else {
            return Self::Unknown;
        };
        if l.min(r) > HANDS_ASIDE_M {
            Self::Together(1.0)
        } else if l.max(r) < -HANDS_ASIDE_M {
            Self::Together(-1.0)
        } else {
            Self::Apart
        }
    }
}

/// The arms, as far as they tell how the chest is turned: a shoulder cannot
/// be further from the wrist than the arm is long, and hands lie in front of
/// the chest.
#[derive(Clone, Copy, Debug)]
pub struct Arms<'a> {
    pub neck: Vec3,
    /// From the hips to the head, horizontal.
    pub axis: Vec3,
    pub wrists: [Option<Vec3>; 2],
    pub p: &'a BodyProportions,
}

impl Arms<'_> {
    /// How far out of its ease the chest rolled `roll` puts the arms.
    fn strain(&self, roll: f32) -> f32 {
        let face = facing(self.axis, roll);
        let right = face.cross(self.axis);
        let arm = self.p.arm_length();
        let outside = |wrist: Vec3, side: f32| {
            let shoulder = self.neck + right * (side * self.p.shoulder_half_width)
                - self.axis * self.p.shoulder_drop;
            let to = wrist - shoulder;
            let reach = to.length();
            let far = (reach - ARM_EASE.1 * arm).max(ARM_EASE.0 * arm - reach);
            let behind = -to.dot(face) - ARM_BEHIND_M * self.p.height / REF_HEIGHT;
            (far.max(0.0) / ARM_UNIT_M).powi(2) + (behind.max(0.0) / ARM_UNIT_M).powi(2)
        };
        (self.wrists.iter().zip(SIDES))
            .filter_map(|(wrist, side)| wrist.map(|w| outside(w, side)))
            .sum()
    }

    /// Turn of the chest from `roll` that puts the arms at ease: `0` when
    /// they already are. The average of all turns by how good they are, so
    /// it moves smoothly with the hands.
    fn ease(&self, roll: f32) -> f32 {
        let (mut sum, mut weight) = (0.0, 0.0);
        let mut costs = [0.0; 2 * EASE_STEPS as usize + 1];
        let turn = |i: usize| (i as i32 - EASE_STEPS) as f32 * EASE_MAX / EASE_STEPS as f32;
        for (i, cost) in costs.iter_mut().enumerate() {
            *cost = self.strain(roll + turn(i)) + (turn(i) / EASE_TURN).powi(2);
        }
        let best = costs.iter().copied().fold(f32::INFINITY, f32::min);
        for (i, cost) in costs.iter().enumerate() {
            let w = (best - cost).exp();
            sum += turn(i) * w;
            weight += w;
        }
        sum / weight
    }
}

/// Roll of the chest and the hips about the body axis, `0` facing up.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rolls {
    pub chest: f32,
    pub hips: f32,
    /// How fast the hips roll, rad/s.
    pub hips_speed: f32,
}

/// See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct LyingRoll {
    rest: Rest,
    /// The side the head asks for, and for how long.
    wanted: Option<(Rest, f32)>,
    /// Roll of the chest and the hips from side to side.
    chest: Follow,
    hips: Follow,
    /// On top of it: the chest after the head, and after the arms.
    lean: Follow,
    ease: Follow,
}

impl LyingRoll {
    /// Lying down with the head rolled `head`.
    pub fn enter(&mut self, head: f32, hands: HandsAside) {
        self.rest = Rest::Back.next(head, hands);
        self.wanted = None;
        let roll = self.rest.roll();
        let hips = match self.rest {
            Rest::Side(_) => roll * ENTRY_HIPS,
            _ => roll,
        };
        let still = |angle| Follow { angle, speed: 0.0 };
        self.chest = still(roll);
        self.hips = still(hips);
        self.lean = still(0.0);
        self.ease = still(0.0);
    }

    /// `head`: roll of the face about the body axis, `None` while it looks
    /// along it.
    pub fn update(
        &mut self,
        head: Option<f32>,
        hands: HandsAside,
        arms: Option<&Arms>,
        dt: f32,
    ) -> Rolls {
        let mut lean: f32 = 0.0;
        if let Some(head) = head {
            self.choose(head, hands, dt);
            let twist = angle_diff(self.rest.roll(), head);
            lean = twist.signum() * ((twist.abs() - LEAN_FROM).max(0.0) * LEAN_SHARE).min(LEAN_MAX);
        }
        let rest = self.rest.roll();
        let mut ease = arms.map_or(0.0, |arms| arms.ease(rest + lean));
        if let Rest::Side(s) = self.rest {
            let over = (s * (rest + lean + ease) - SIDE_MAX).max(0.0);
            // The lean gives way first.
            let from_lean = over.min((s * lean).max(0.0));
            lean -= s * from_lean;
            ease -= s * (over - from_lean);
        }
        if dt > 0.0 {
            self.chest.to(rest, CHEST_RATE, dt);
            self.hips.to(self.chest.angle, HIPS_RATE, dt);
            self.lean.to(lean, LEAN_RATE, dt);
            self.ease.to(ease, EASE_RATE, dt);
            let twist = angle_diff(self.hips.angle, self.chest.angle);
            let over = twist - twist.clamp(-WAIST_TWIST, WAIST_TWIST);
            self.hips.angle = wrap_angle(self.hips.angle + over);
        }
        self.rolls()
    }

    /// Resting face down.
    pub fn is_front(&self) -> bool {
        self.rest == Rest::Front
    }

    pub fn rolls(&self) -> Rolls {
        let (lean, ease) = (self.lean, self.ease);
        let share = |lean: f32, ease: f32| lean * LEAN_HIPS + ease * EASE_HIPS;
        Rolls {
            chest: wrap_angle(self.chest.angle + lean.angle + ease.angle),
            hips: wrap_angle(self.hips.angle + share(lean.angle, ease.angle)),
            hips_speed: self.hips.speed + share(lean.speed, ease.speed),
        }
    }

    fn choose(&mut self, head: f32, hands: HandsAside, dt: f32) {
        let next = self.rest.next(head, hands);
        if next == self.rest {
            self.wanted = None;
            return;
        }
        let held = match self.wanted {
            Some((side, held)) if side == next => held + dt,
            _ => 0.0,
        };
        let dwell = if angle_diff(self.rest.roll(), head).abs() > NECK_LIMIT {
            0.0
        } else {
            match (next, hands) {
                (_, HandsAside::Unknown) => DWELL_S,
                (Rest::Front, HandsAside::Together(_)) => DWELL_S,
                (Rest::Front, HandsAside::Apart) if head.abs() < SIDE_TOGETHER => DWELL_FRONT_S,
                (Rest::Front, HandsAside::Apart) => DWELL_AGREE_S,
                (Rest::Side(s), HandsAside::Together(h)) if s == h => DWELL_AGREE_S,
                (Rest::Back, HandsAside::Apart) => DWELL_AGREE_S,
                _ => DWELL_DISAGREE_S,
            }
        };
        if held >= dwell {
            self.rest = next;
            self.wanted = None;
        } else {
            self.wanted = Some((next, held));
        }
    }
}

/// Where a body along `axis` (hips to head, horizontal) rolled `roll` faces.
pub fn facing(axis: Vec3, roll: f32) -> Vec3 {
    let side = axis.cross(Vec3::UP).normalize_or(Vec3::RIGHT);
    Vec3::UP * roll.cos() + side * roll.sin()
}

/// How much a roll is lying on a side, and how much face down, `0..=1`.
pub fn sideness(roll: f32) -> (f32, f32) {
    let roll = wrap_angle(roll).abs();
    let front = smoothstep(unlerp(115.0 * DEG, 165.0 * DEG, roll));
    let side = smoothstep(unlerp(15.0 * DEG, 70.0 * DEG, roll));
    (side * (1.0 - front), front)
}

/// An arm of a lying body: where its elbow goes.
#[derive(Clone, Copy, Debug)]
pub struct RestingArm<'a> {
    pub shoulder: Vec3,
    pub wrist: Vec3,
    pub chest: &'a Transform,
    /// The spine: hips and base of the neck.
    pub spine: [Vec3; 2],
    /// `-1.0` left, `1.0` right.
    pub side: f32,
    pub rolls: Rolls,
    /// Lowest an elbow lies.
    pub bed: f32,
    /// Where the elbow points now (chest space).
    pub last: Option<Vec3>,
    pub p: &'a BodyProportions,
}

/// Places tried around the shoulder→wrist line.
const ELBOW_STEPS: usize = 36;
/// Half width (as a share of the shoulders) and half depth (metres at
/// [`REF_HEIGHT`]) of the torso an arm keeps out of.
const TORSO_WIDTH: f32 = 0.85;
const TORSO_DEPTH_M: f32 = 0.13;
/// How bad it is to go through the torso, into the bed and up in the air (per
/// this many metres, squared) and to leave the place the elbow is in.
const THROUGH_TORSO: f32 = 18.0;
const INTO_BED_M: f32 = 0.03;
const HELD_UP_M: f32 = 0.08;
const ELBOW_STAY: f32 = 0.5;

impl RestingArm<'_> {
    /// Where the elbow likes to point (chest space: right, up, backwards):
    /// it falls outwards on the back, lies in front of the body on a side
    /// (the upper one along the flank) and out on the bed face down.
    fn comfort(&self) -> Vec3 {
        let (side, front) = sideness(self.rolls.chest);
        let back = 1.0 - side - front;
        let out = self.side;
        // The same side the legs call upper.
        let on_side = if out * self.rolls.chest > 0.0 {
            Vec3::new(out * 0.5, -0.7, -0.4)
        } else {
            Vec3::new(0.0, -0.5, -0.8)
        };
        Vec3::new(out * 0.8, -0.5, 0.2) * back
            + on_side * side
            + Vec3::new(out * 0.95, 0.15, -0.2) * front
    }

    /// How deep `at` is inside the torso, `0..=1`.
    fn inside(&self, at: Vec3) -> f32 {
        let [hips, neck] = self.spine;
        let line = neck - hips;
        let t = (at - hips).dot(line) / line.dot(line).max(1.0e-4);
        if !(-0.05..=1.0).contains(&t) {
            return 0.0;
        }
        let off = self.chest.rotation.conjugate().rotate(at - hips - line * t);
        let wide = off.x / (self.p.shoulder_half_width * TORSO_WIDTH);
        let deep = off.z / (TORSO_DEPTH_M * self.p.height / REF_HEIGHT);
        (1.0 - wide.hypot(deep)).max(0.0)
    }

    /// Direction of the elbow from the shoulder→wrist line.
    pub fn elbow(&self) -> Vec3 {
        let p = self.p;
        let axis = (self.wrist - self.shoulder).normalize_or(Vec3::DOWN);
        let across = |v: Vec3| v - axis * v.dot(axis);
        let comfort = across(self.chest.rotation.rotate(self.comfort()));
        let e1 = comfort.normalize_or(across(Vec3::UP).normalize_or(Vec3::RIGHT));
        let e2 = axis.cross(e1);
        let last = self
            .last
            .map(|l| across(self.chest.rotation.rotate(l)).normalize_or(e1));
        let arm = |dir: Vec3| {
            let pole = self.shoulder + dir;
            crate::ik::solve_two_bone(self.shoulder, self.wrist, p.upper_arm, p.forearm, pole).mid
        };
        let dir = |k: usize| {
            let (s, c) = (k as f32 * TAU / ELBOW_STEPS as f32).sin_cos();
            e1 * c + e2 * s
        };
        let cost = |k: usize| {
            let d = dir(k);
            let elbow = arm(d);
            // A hand may rest on the body, so the forearm counts less there.
            let through = [0.6, 1.0]
                .map(|t| self.inside(self.shoulder.lerp(elbow, t)))
                .into_iter()
                .chain(
                    [(0.35, 1.0), (0.65, 0.3)]
                        .map(|(t, w)| w * self.inside(elbow.lerp(self.wrist, t))),
                )
                .map(|deep| deep * (deep + 0.2))
                .sum::<f32>();
            let sunk = (self.bed - elbow.y).max(0.0) / INTO_BED_M;
            // Nothing holds an elbow up over the shoulder and the hand.
            let up = (elbow.y - self.shoulder.y.max(self.wrist.y) - 0.03).max(0.0) / HELD_UP_M;
            (1.0 - d.dot(e1))
                + last.map_or(0.0, |l| ELBOW_STAY * (1.0 - d.dot(l)))
                + through * THROUGH_TORSO
                + sunk * sunk
                + up * up
        };
        let mut costs = [0.0; ELBOW_STEPS];
        let mut best = 0;
        for k in 0..ELBOW_STEPS {
            costs[k] = cost(k);
            if costs[k] < costs[best] {
                best = k;
            }
        }
        // Between the best place and its neighbours, so it moves smoothly.
        let mut sum = Vec3::ZERO;
        for near in 0..=6 {
            let k = (best + ELBOW_STEPS + near - 3) % ELBOW_STEPS;
            sum += dir(k) * ((costs[best] - costs[k]) * 4.0).exp();
        }
        sum.normalize_or(e1)
    }
}

/// Chest rise with the breath, metres, and breaths per second.
const BREATH_M: f32 = 0.004;
const BREATH_HZ: f32 = 0.23;

/// How far the breath lifts the chest at `phase` seconds.
pub fn breath(phase: f32) -> f32 {
    BREATH_M * (phase * BREATH_HZ * TAU).sin()
}

/// One breath, seconds: the phase wraps here.
pub const BREATH_S: f32 = 1.0 / BREATH_HZ;

/// Hip and knee bend of a resting leg, and how far the knee falls outwards
/// from where the hips face.
#[derive(Clone, Copy)]
struct Bend {
    hip: f32,
    knee: f32,
    open: f32,
}

impl Bend {
    const fn new(hip: f32, knee: f32, open: f32) -> Self {
        Self {
            hip: hip * DEG,
            knee: knee * DEG,
            open: open * DEG,
        }
    }

    fn mix(self, o: Self, t: f32) -> Self {
        Self {
            hip: self.hip + (o.hip - self.hip) * t,
            knee: self.knee + (o.knee - self.knee) * t,
            open: self.open + (o.open - self.open) * t,
        }
    }
}

/// On the back, `[left, right]`: nobody lies symmetrical.
const ON_BACK: [Bend; 2] = [Bend::new(20.0, 44.0, 35.0), Bend::new(28.0, 60.0, 42.0)];
/// Face down a knee is drawn up along the bed, never into it.
const ON_FRONT: [Bend; 2] = [Bend::new(6.0, 14.0, 80.0), Bend::new(34.0, 66.0, 80.0)];
/// On a side, the leg on top and the one on the bed.
const SIDE_UPPER: Bend = Bend::new(60.0, 86.0, 0.0);
const SIDE_LOWER: Bend = Bend::new(30.0, 58.0, 0.0);
/// On the back the feet lie this much further apart than the hips, metres at
/// [`REF_HEIGHT`], and fall outwards.
const SPREAD_M: f32 = 0.05;
const SPLAY: f32 = 22.0 * DEG;
/// The feet hang relaxed, toes pointed: on the back, a side and the front.
const POINTED: [f32; 3] = [12.0 * DEG, 30.0 * DEG, 60.0 * DEG];
/// The upper foot rests on the lower leg, and passes over it on the way.
const UPPER_REST_M: f32 = 0.06;
const UPPER_LIFT_M: f32 = 0.04;
const REF_HEIGHT: f32 = 1.70;
/// Ankle tracker over the bed, as a share of its standing height (heel down).
const ANKLE_SCALE: f32 = 0.8;
/// The feet stay where they lie until they should be this far away, metres.
const STICK_M: f32 = 0.025;
/// How fast the upper and the lower leg follow, 1/s: the last of the body.
const UPPER_RATE: f32 = 7.5;
const LOWER_RATE: f32 = 6.0;
/// The most a leg stretches lying down.
const STRETCH: f32 = 0.995;

/// The body the legs hang from.
#[derive(Clone, Copy, Debug)]
pub struct LyingBody<'a> {
    pub hips: [Vec3; 2],
    /// From the hips to the head, horizontal.
    pub axis: Vec3,
    pub rolls: Rolls,
    pub floor_y: f32,
    pub p: &'a BodyProportions,
}

#[derive(Clone, Copy, Debug)]
struct Resting {
    /// Where the foot lies; lags behind the pose, see [`STICK_M`].
    at: Vec3,
    pos: Vec3,
    vel: Vec3,
}

/// See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct LyingLegs {
    feet: [Option<Resting>; 2],
}

impl LyingLegs {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Feet lying down. They start from `from`, so sitting back stretches
    /// the legs along the bed instead of moving them there at once.
    pub fn update(&mut self, body: &LyingBody, from: [Vec3; 2], dt: f32) -> [Transform; 2] {
        [0, 1].map(|i| {
            let hip = body.hips[i];
            let pose = body.ankle(i);
            let foot = self.feet[i].get_or_insert(Resting {
                at: pose,
                pos: if dt > 0.0 { from[i] } else { pose },
                vel: Vec3::ZERO,
            });
            let off = (pose - foot.at).horizontal();
            foot.at += off - off.clamp_length(STICK_M);
            foot.at.y = pose.y;
            if dt > 0.0 {
                let rate = if body.is_upper(i) {
                    UPPER_RATE
                } else {
                    LOWER_RATE
                };
                let (offset, vel) = settle(foot.pos - foot.at, foot.vel, rate, dt);
                foot.pos = foot.at + offset;
                foot.vel = vel;
            }
            // Never further than the leg reaches (the hips drag the foot).
            let drop = foot.pos.y - hip.y;
            let reach = body.p.leg_length() * STRETCH;
            let flat = (reach * reach - drop * drop).max(0.0).sqrt();
            let ankle = hip + (foot.pos - hip).horizontal().clamp_length(flat) + Vec3::UP * drop;
            foot.pos = ankle;
            body.foot(i, ankle)
        })
    }
}

impl LyingBody<'_> {
    fn is_upper(&self, i: usize) -> bool {
        SIDES[i] * self.rolls.hips > 0.0
    }

    fn face(&self) -> Vec3 {
        facing(self.axis, self.rolls.hips)
    }

    /// How leg `i` rests. The upper leg starts bending with the chest,
    /// before the hips turn: it is what pushes a body over.
    fn bend(&self, i: usize) -> Bend {
        let (side, front) = sideness(self.rolls.hips);
        let (early, _) = sideness(self.rolls.chest);
        let (on_side, bent) = if self.is_upper(i) {
            (SIDE_UPPER, side.max(early * (1.0 - front) * 0.6))
        } else {
            (SIDE_LOWER, side)
        };
        ON_BACK[i].mix(ON_FRONT[i], front).mix(on_side, bent)
    }

    /// Where the knee of leg `i` points.
    pub fn knee_facing(&self, i: usize) -> Vec3 {
        let out = self.face().cross(self.axis) * SIDES[i];
        let (s, c) = self.bend(i).open.sin_cos();
        self.face() * c + out * s
    }

    /// Ankle of leg `i` at rest.
    fn ankle(&self, i: usize) -> Vec3 {
        let p = self.p;
        let scale = p.height / REF_HEIGHT;
        let (side, _) = sideness(self.rolls.hips);
        let upper = self.is_upper(i);
        let bend = self.bend(i);
        let down = -self.axis;
        let out = self.face().cross(self.axis) * SIDES[i];
        let knee = self.knee_facing(i);
        let (hs, hc) = bend.hip.sin_cos();
        let (ks, kc) = (bend.knee - bend.hip).sin_cos();
        let mut ankle = self.hips[i]
            + (down * hc + knee * hs) * p.thigh
            + (down * kc - knee * ks) * p.shin
            + out * (SPREAD_M * scale * (1.0 - side));
        ankle.y = self.floor_y + p.ankle_height * ANKLE_SCALE;
        if upper {
            ankle.y += (UPPER_REST_M * side + UPPER_LIFT_M * 4.0 * side * (1.0 - side)) * scale;
        }
        ankle
    }

    /// The foot at `ankle`: along the shin, relaxed.
    fn foot(&self, i: usize, ankle: Vec3) -> Transform {
        let hip = self.hips[i];
        let face = self.face();
        let leg = crate::ik::solve_two_bone(
            hip,
            ankle,
            self.p.thigh,
            self.p.shin,
            hip + self.knee_facing(i),
        );
        let shin = (leg.mid - ankle).normalize_or(self.axis);
        // The toes go halfway with the knee.
        let ahead = face.lerp(self.knee_facing(i), 0.5);
        let toes = (ahead - shin * ahead.dot(shin)).normalize_or(face);
        let (side, front) = sideness(self.rolls.hips);
        let back = 1.0 - side - front;
        let pointed = POINTED[0] * back + POINTED[1] * side + POINTED[2] * front;
        let (s, c) = pointed.sin_cos();
        let up = shin * c + toes * s;
        let forward = toes * c - shin * s;
        // Outwards is a turn about the shin: right foot clockwise from above.
        let splay = Quat::from_axis_angle(shin, -SIDES[i] * SPLAY * back);
        let right = forward.cross(up);
        Transform::new(ankle, splay * Quat::from_up_forward(up, forward, right))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 90.0;

    fn run(roll: &mut LyingRoll, secs: f32, head: f32, hands: HandsAside) -> Vec<Rolls> {
        (0..(secs / DT) as usize)
            .map(|_| roll.update(Some(head * DEG), hands, None, DT))
            .collect()
    }

    fn body(p: &BodyProportions, roll: f32) -> LyingBody<'_> {
        // Head towards -Z, so positive rolls (axis × up) face +X, the right.
        let face = facing(Vec3::FORWARD, roll);
        let right = face.cross(Vec3::FORWARD);
        let hip = Vec3::UP * 0.14;
        LyingBody {
            hips: SIDES.map(|s| hip + right * (s * p.hip_half_width)),
            axis: Vec3::FORWARD,
            rolls: Rolls {
                chest: roll,
                hips: roll,
                hips_speed: 0.0,
            },
            floor_y: 0.0,
            p,
        }
    }

    #[test]
    fn a_glance_lifts_a_shoulder_and_comes_back() {
        let mut roll = LyingRoll::default();
        roll.enter(0.0, HandsAside::Apart);
        let seen = run(&mut roll, 0.9, 80.0, HandsAside::Apart);
        assert!(seen
            .iter()
            .all(|r| r.chest < 25.0 * DEG && r.hips < 10.0 * DEG));
        let last = *run(&mut roll, 2.0, 0.0, HandsAside::Apart).last().unwrap();
        assert!(last.chest.abs() < DEG && last.hips.abs() < DEG);
    }

    #[test]
    fn rolling_over_runs_down_the_body_and_ends_on_the_side() {
        for s in [-1.0, 1.0] {
            let mut roll = LyingRoll::default();
            roll.enter(0.0, HandsAside::Apart);
            let seen = run(&mut roll, 2.2, 88.0 * s, HandsAside::Together(s));
            let at = |deg: f32, f: fn(&Rolls) -> f32| {
                seen.iter().position(|r| f(r) * s > deg * DEG).unwrap() as f32 * DT
            };
            let (chest, hips) = (at(45.0, |r| r.chest), at(45.0, |r| r.hips));
            assert!(chest < 0.6, "chest took {chest} s");
            assert!(
                (0.05..0.5).contains(&(hips - chest)),
                "hips {hips}, chest {chest}"
            );
            let last = seen.last().unwrap();
            assert!(last.hips * s > 78.0 * DEG && last.chest * s > 78.0 * DEG);
            // Starts and stops softly: speed never jumps, no overshoot.
            for w in seen.windows(2) {
                assert!((w[1].hips_speed - w[0].hips_speed).abs() < 0.35);
                assert!(w[1].hips * s <= SIDE_ROLL + LEAN_MAX);
            }
        }
    }

    #[test]
    fn looking_aside_for_long_with_a_hand_on_each_side_is_not_a_roll() {
        for deg in [-87.0, -77.0, 77.0] {
            let mut roll = LyingRoll::default();
            roll.enter(0.0, HandsAside::Apart);
            let seen = run(&mut roll, 10.0, deg, HandsAside::Apart);
            assert!(seen
                .iter()
                .all(|r| r.chest.abs() < 25.0 * DEG && r.hips.abs() < 10.0 * DEG));
        }
    }

    #[test]
    fn elbows_keep_out_of_the_torso_and_the_bed() {
        let p = BodyProportions::from_height(1.70);
        let axis = Vec3::FORWARD;
        // On each side with the hands in front of the chest, on the back with
        // them on the belly and face down with them beside the head.
        let cases = [
            (82.0, [(0.18, 0.10, -0.1), (0.14, 0.03, -0.06)]),
            (-82.0, [(-0.14, 0.03, -0.06), (-0.25, 0.08, -0.18)]),
            (0.0, [(-0.08, 0.28, 0.05), (0.08, 0.28, 0.05)]),
            (180.0, [(0.30, 0.03, -0.25), (-0.30, 0.03, -0.25)]),
        ];
        for (deg, wrists) in cases {
            let roll = deg * DEG;
            let face = facing(axis, roll);
            let chest = Transform::new(
                Vec3::UP * 0.15,
                Quat::from_up_forward(axis, face, face.cross(axis)),
            );
            let neck = chest.position + axis * 0.15;
            for (i, side) in SIDES.into_iter().enumerate() {
                let (x, y, z) = wrists[i];
                let arm = RestingArm {
                    shoulder: neck + chest.rotation.right() * (side * p.shoulder_half_width)
                        - axis * p.shoulder_drop,
                    wrist: Vec3::new(x, y, z),
                    chest: &chest,
                    spine: [chest.position - axis * 0.3, neck],
                    side,
                    rolls: Rolls {
                        chest: roll,
                        hips: roll,
                        hips_speed: 0.0,
                    },
                    bed: 0.05,
                    last: None,
                    p: &p,
                };
                let pole = arm.shoulder + arm.elbow();
                let leg = crate::ik::solve_two_bone(
                    arm.shoulder,
                    arm.wrist,
                    p.upper_arm,
                    p.forearm,
                    pole,
                );
                let elbow = leg.mid;
                let on_bed = elbow.y > 0.03 || arm.shoulder.y < 0.05;
                assert!(on_bed, "{deg}° {side}: elbow in the bed {elbow:?}");
                assert!(arm.inside(elbow) < 0.05, "{deg}° {side}: {elbow:?}");
                let half = arm.inside(elbow.lerp(arm.wrist, 0.35));
                assert!(half < 0.2, "{deg}° {side}: forearm {half} deep");
            }
        }
    }

    #[test]
    fn on_a_side_looking_half_up_stays_there() {
        let mut roll = LyingRoll::default();
        roll.enter(88.0 * DEG, HandsAside::Unknown);
        run(&mut roll, 2.0, 88.0, HandsAside::Together(1.0));
        let seen = run(&mut roll, 5.0, 40.0, HandsAside::Together(1.0));
        assert!(seen.iter().all(|r| r.hips > 65.0 * DEG));
        let back = run(&mut roll, 2.5, 0.0, HandsAside::Apart);
        assert!(back.last().unwrap().hips.abs() < 3.0 * DEG);
    }

    #[test]
    fn from_face_down_the_hands_bring_the_body_to_the_side() {
        let mut roll = LyingRoll::default();
        roll.enter(170.0 * DEG, HandsAside::Apart);
        // The head turned to a side, a hand on each side: still face down.
        let down = run(&mut roll, 3.0, 95.0, HandsAside::Apart);
        assert!(down.iter().all(|r| r.hips.abs() > 150.0 * DEG));
        let aside = run(&mut roll, 1.0, 95.0, HandsAside::Together(1.0));
        assert!((aside.last().unwrap().hips - SIDE_ROLL).abs() < 8.0 * DEG);
        // And back: the head cannot look further down than this.
        let down = run(&mut roll, 1.5, 115.0, HandsAside::Apart);
        assert!(down.last().unwrap().hips.abs() > 165.0 * DEG);
    }

    #[test]
    fn the_chest_turns_until_both_arms_are_at_ease() {
        let p = BodyProportions::from_height(1.70);
        let arms = |l: Vec3, r: Vec3| Arms {
            neck: Vec3::UP * 0.15,
            axis: Vec3::FORWARD,
            wrists: [Some(l), Some(r)],
            p: &p,
        };
        // On the back, the hands at the hips: nothing to do.
        let rest = arms(Vec3::new(0.3, 0.15, 0.4), Vec3::new(-0.3, 0.15, 0.4));
        assert!(rest.ease(0.0).abs() < 4.0 * DEG);
        // Reaching far across with the left hand lifts that shoulder.
        let across = arms(Vec3::new(-0.45, 0.25, 0.15), Vec3::new(-0.35, 0.15, 0.3));
        let ease = across.ease(0.0);
        assert!((8.0 * DEG..=EASE_MAX).contains(&-ease), "ease {ease}");
        assert!(across.strain(ease) < across.strain(0.0));
    }

    #[test]
    fn hands_tell_only_what_both_say() {
        let aside = |l: f32, r: f32| {
            HandsAside::of(
                [l, r].map(|x| Some(Vec3::new(x, 0.1, 0.0))),
                Vec3::ZERO,
                Vec3::RIGHT,
            )
        };
        assert_eq!(aside(0.3, 0.1), HandsAside::Together(1.0));
        assert_eq!(aside(-0.3, -0.1), HandsAside::Together(-1.0));
        assert_eq!(aside(0.3, -0.2), HandsAside::Apart);
        let one = HandsAside::of([None, Some(Vec3::RIGHT)], Vec3::ZERO, Vec3::RIGHT);
        assert_eq!(one, HandsAside::Unknown);
    }

    #[test]
    fn on_a_side_the_upper_leg_bends_forward_over_the_lower_one() {
        let p = BodyProportions::from_height(1.70);
        for roll in [-SIDE_ROLL, SIDE_ROLL] {
            let b = body(&p, roll);
            let upper = usize::from(roll > 0.0);
            assert!(b.hips[upper].y > b.hips[1 - upper].y, "roll {roll}");
            let feet = [0, 1].map(|i| b.ankle(i));
            let ahead = (feet[upper] - feet[1 - upper]).dot(b.face());
            assert!((0.08..0.30).contains(&ahead), "ahead {ahead}");
            assert!(feet[upper].y > feet[1 - upper].y);
            // Bent, and the other one less.
            let bent = |i: usize| b.hips[i].distance(feet[i]) / p.leg_length();
            assert!(bent(upper) < 0.80 && (0.82..0.92).contains(&bent(1 - upper)));
        }
    }

    #[test]
    fn on_the_back_the_feet_lie_apart_and_fall_outwards() {
        let p = BodyProportions::from_height(1.70);
        let b = body(&p, 0.0);
        let right = (b.hips[1] - b.hips[0]).normalize_or(Vec3::RIGHT);
        let feet = LyingLegs::default().update(&b, [Vec3::ZERO; 2], 0.0);
        let apart = (feet[1].position - feet[0].position).dot(right);
        assert!((0.20..0.35).contains(&apart), "apart {apart}");
        for (i, foot) in feet.iter().enumerate() {
            let toes = foot.rotation.forward();
            assert!(toes.y > 0.4, "toes {toes:?}");
            assert!(toes.dot(right) * SIDES[i] > 0.15, "toes {toes:?}");
        }
    }

    #[test]
    fn resting_feet_ignore_small_moves_and_slide_smoothly_after_big_ones() {
        let p = BodyProportions::from_height(1.70);
        let mut legs = LyingLegs::default();
        let still = body(&p, 0.0);
        let rest = legs.update(&still, [Vec3::ZERO; 2], 0.0);
        let moved = |by: f32| {
            let mut b = still;
            b.hips = b.hips.map(|h| h + Vec3::RIGHT * by);
            b
        };
        for i in 0..90 {
            let feet = legs.update(&moved(0.02 * (i as f32 * 0.3).sin()), [Vec3::ZERO; 2], DT);
            assert!(feet[0].position.distance(rest[0].position) < 1e-3);
        }
        let mut last = rest;
        for _ in 0..180 {
            let feet = legs.update(&moved(0.20), [Vec3::ZERO; 2], DT);
            assert!(feet[0].position.distance(last[0].position) < 0.01);
            last = feet;
        }
        let slid = (last[0].position - rest[0].position).x;
        assert!((slid - 0.20 + STICK_M).abs() < 0.01, "slid {slid}");
    }
}
