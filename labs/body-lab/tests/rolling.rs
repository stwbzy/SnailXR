//! Lying on a bed and rolling over, end to end: head and hands in, trackers
//! out (6 of them on the body: waist, chest, knees and feet).

use snail_body::math::{smoothstep, Quat, Transform, Vec3};
use snail_body::{BodyConfig, BodyEstimator, BodyFrame, BodyInput, Posture, TrackerRole};

const DT: f64 = 1.0 / 90.0;
const NECK: Vec3 = Vec3::new(0.0, 0.17, 0.0);

/// Head at the origin of the bed, feet towards `-Z`; the face `roll` degrees
/// from facing up, towards `+X` when positive. `aside`: the hands go with it.
fn lying(roll: f32, aside: f32) -> (Transform, [Option<Transform>; 2]) {
    let roll = roll.to_radians();
    let face = Vec3::UP * roll.cos() + Vec3::RIGHT * roll.sin();
    let rot = Quat::from_up_forward(Vec3::BACK, face, Vec3::RIGHT);
    let head = Transform::new(NECK + rot.rotate(Vec3::new(0.0, 0.078, -0.068)), rot);
    let hand = |side: f32| {
        let apart = Vec3::new(side * 0.25, 0.0, -0.45);
        let front = Vec3::new(0.30 * aside.signum(), 0.0, -0.2 + 0.1 * side);
        let at = NECK + apart.lerp(front, aside.abs());
        Some(Transform::new(Vec3::new(at.x, 0.1, at.z), rot))
    };
    (head, [hand(-1.0), hand(1.0)])
}

struct Bed {
    body: BodyEstimator,
    t: f64,
    frames: Vec<BodyFrame>,
}

impl Bed {
    fn new() -> Self {
        let mut bed = Self {
            body: BodyEstimator::new(BodyConfig {
                trackers: snail_body::TrackerSet::Eight,
                ..BodyConfig::default()
            })
            .expect("valid config"),
            t: 0.0,
            frames: Vec::new(),
        };
        bed.run(3.0, |_| lying(0.0, 0.0));
        bed
    }

    fn run(&mut self, secs: f64, pose: impl Fn(f32) -> (Transform, [Option<Transform>; 2])) {
        self.frames.clear();
        for i in 0..(secs / DT) as usize {
            let (head, hands) = pose((i as f64 * DT) as f32);
            self.t += DT;
            let input = BodyInput {
                time_s: self.t,
                head: Some(head),
                left_hand: hands[0],
                right_hand: hands[1],
            };
            self.frames.extend(self.body.update(&input).frame);
        }
    }
}

fn at(f: &BodyFrame, role: TrackerRole) -> Transform {
    f.tracker(role).expect("tracker").pose
}

/// Roll of a tracker towards `+X`, degrees.
fn roll(f: &BodyFrame, role: TrackerRole) -> f32 {
    let face = at(f, role).rotation.forward();
    face.x.atan2(face.y).to_degrees()
}

const BODY: [TrackerRole; 6] = [
    TrackerRole::Waist,
    TrackerRole::Chest,
    TrackerRole::LeftFoot,
    TrackerRole::RightFoot,
    TrackerRole::LeftKnee,
    TrackerRole::RightKnee,
];

#[test]
fn rolling_onto_each_side_is_smooth_and_ends_with_the_upper_leg_forward() {
    use TrackerRole as T;
    for side in [-1.0_f32, 1.0] {
        let mut bed = Bed::new();
        bed.run(4.0, |t| {
            let u = smoothstep(t / 0.9) * side;
            lying(88.0 * u, u)
        });
        for w in bed.frames.windows(2) {
            assert_eq!(w[1].posture.current, Posture::Lying);
            for role in BODY {
                let (a, b) = (at(&w[0], role), at(&w[1], role));
                let (moved, turned) = (
                    a.position.distance(b.position),
                    a.rotation.angle_to(b.rotation),
                );
                assert!(moved < 0.02, "{role:?} moved {moved} m");
                assert!(turned < 0.09, "{role:?} turned {turned} rad");
                assert!(b.position.y > 0.02, "{role:?} in the bed: {:?}", b.position);
            }
        }
        let end = bed.frames.last().unwrap();
        for role in [T::Waist, T::Chest] {
            let roll = roll(end, role) * side;
            assert!((72.0..100.0).contains(&roll), "{role:?} rolled {roll}");
        }
        // The chest leads.
        let when = |role| bed.frames.iter().position(|f| roll(f, role) * side > 45.0);
        assert!(when(T::Chest) < when(T::Waist));
        // Supine with the feet at -Z the left side of the body is at -X.
        let (upper, lower) = if side > 0.0 {
            (T::LeftKnee, T::RightKnee)
        } else {
            (T::RightKnee, T::LeftKnee)
        };
        let (upper, lower) = (at(end, upper).position, at(end, lower).position);
        assert!((upper.x - lower.x) * side > 0.08, "{upper:?} {lower:?}");
        assert!(upper.y > lower.y);
    }
}

#[test]
fn looking_aside_with_the_hands_in_place_does_not_roll_the_body() {
    let mut bed = Bed::new();
    let rest = bed.frames.last().unwrap().clone();
    bed.run(3.0, |t| {
        let there = smoothstep(t / 0.4) * (1.0 - smoothstep((t - 1.1) / 0.4));
        lying(75.0 * there, 0.0)
    });
    for f in &bed.frames {
        assert!(roll(f, TrackerRole::Waist).abs() < 10.0);
        for foot in [TrackerRole::LeftFoot, TrackerRole::RightFoot] {
            let slid = at(f, foot).position.distance(at(&rest, foot).position);
            assert!(slid < 0.03, "{foot:?} slid {slid}");
        }
    }
}
