//! Hands that follow the real controller (V4). A vector says how a hand moved
//! between two game frames, and extrapolating it draws a straight line: a hand
//! that brakes or turns overshoots. The headset knows where the controller is at
//! every refresh, so the blocks it carries move like it instead.
//!
//! The game decides what goes with a controller, not us: a block follows one only
//! if it is next to it in space **and** the motion measured in the picture is the
//! one the controller explains. What an avatar does on its own keeps its vector.

use crate::depth::{DepthField, EyeLens};
use crate::field::MotionField;
use crate::geometry::{EyeIntrinsics, Quat};

/// Position and orientation in the space of the head pose.
pub type Rigid = ([f32; 3], Quat);

/// One controller around the frame on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandPath {
    /// What the game drew the frame before with.
    pub before: Rigid,
    /// What the game drew the frame on screen with.
    pub drawn: Rigid,
    /// Where it was at the first refresh of that frame. It differs from `drawn`
    /// by the error of the prediction, which must stay as it is: correcting it
    /// only in the synthesized refreshes would make the hand tremble.
    pub first: Rigid,
    /// Where it is at the refresh being drawn.
    pub now: Rigid,
    /// How much the avatar has been following it, `0..=1` ([`HandTrust`]).
    pub trust: f32,
}

/// Blocks next to a controller that moved, and how many of them moved with it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct HandEvidence {
    /// Blocks that could tell.
    pub near: u32,
    /// The ones that agreed.
    pub agreed: u32,
}

/// Whether the hand of the avatar goes with a controller. Nothing follows one
/// until the picture has shown it, and it stops soon after that ends (a menu, a
/// seat with its own animation, a hand resting on something).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandTrust(f32);

impl HandTrust {
    /// Trust already earned, for tests and the lab.
    pub const FULL: Self = Self(1.0);
    /// Fewer blocks than this prove nothing.
    const ENOUGH: u32 = 4;

    /// Value for [`HandPath::trust`].
    pub const fn value(self) -> f32 {
        self.0
    }

    /// Notes what one field showed. Call it once per field.
    pub fn note(&mut self, evidence: HandEvidence) {
        if evidence.near < Self::ENOUGH {
            return;
        }
        // Around a hand there is always something else: 40 % is plenty.
        let share = evidence.agreed as f32 / evidence.near as f32;
        let seen = (4.0 * share - 0.6).clamp(0.0, 1.0);
        self.0 = seen.max(0.5 * (self.0 + seen));
    }
}

/// What [`follow_hands`] found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Followed {
    /// Vectors for [`crate::EyeMesh::new`]; `None` when no block follows a hand.
    pub vectors: Option<Vec<[f32; 2]>>,
    /// For the trust of each hand, in the order given.
    pub evidence: Vec<HandEvidence>,
}

/// Tunables of [`follow_hands`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandConfig {
    /// Distance to the grip, metres, up to which a block may be the hand and
    /// from which it is not.
    pub reach_m: [f32; 2],
    /// Same, for blocks whose vector cannot tell because the hand went faster
    /// than the search ([`Self::measurable_px`]).
    pub sure_m: [f32; 2],
    /// Allowed difference between the measured motion and the one of the
    /// controller: encoded pixels, and fraction of the latter.
    pub tolerance: [f32; 2],
    /// Longest motion per interval the estimator can be trusted to find,
    /// encoded pixels.
    pub measurable_px: f32,
    /// Shortest motion per interval that tells the hand from what is still.
    pub telling_px: f32,
    /// Above this confidence, a block that did not move is not a hand too fast
    /// to be measured.
    pub sure_still: u8,
}

impl Default for HandConfig {
    fn default() -> Self {
        Self {
            reach_m: [0.2, 0.3],
            sure_m: [0.12, 0.18],
            tolerance: [2.0, 0.35],
            measurable_px: 40.0,
            telling_px: 6.0,
            sure_still: 1,
        }
    }
}

/// Where the world point `p` goes when it is carried from pose `a` to pose `b`.
fn carry(a: Rigid, b: Rigid, p: [f32; 3]) -> [f32; 3] {
    let held =
        a.1.conjugate()
            .rotate(std::array::from_fn(|i| p[i] - a.0[i]));
    let turned = b.1.rotate(held);
    std::array::from_fn(|i| b.0[i] + turned[i])
}

/// 1 up to `range[0]`, 0 from `range[1]`.
fn fade(x: f32, range: [f32; 2]) -> f32 {
    ((range[1] - x) / (range[1] - range[0])).clamp(0.0, 1.0)
}

fn length<const N: usize>(v: [f32; N]) -> f32 {
    v.iter().map(|c| c * c).sum::<f32>().sqrt()
}

/// The vectors of `field` (encoded pixels per interval, in field order) so that
/// `ratio` times each one puts the hands where the controllers are.
///
/// `intrinsics` are at the encoded resolution, `head` is the pose the frame on
/// screen was drawn from, `offsets` the place of each eye on it (∓ half the IPD)
/// and `lens` the distortion of a foveated stream.
#[allow(clippy::too_many_arguments)]
pub fn follow_hands(
    field: &MotionField,
    depth: &DepthField,
    intrinsics: &[EyeIntrinsics; 2],
    head: Rigid,
    offsets: [f32; 2],
    lens: Option<EyeLens<'_>>,
    hands: &[HandPath],
    ratio: f32,
    config: &HandConfig,
) -> Followed {
    let shape = field.shape();
    if shape.eyes() != 2 || hands.is_empty() || ratio.is_nan() || ratio <= 0.0 {
        return Followed::default();
    }
    let mut evidence = vec![HandEvidence::default(); hands.len()];
    let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
    let fine = depth.shape();
    let finer = usize::from(shape.block_px() / fine.block_px()).max(1);
    let block = f32::from(shape.block_px());
    let mut out: Option<Vec<[f32; 2]>> = None;
    for eye in 0..2 {
        let k = intrinsics[eye];
        let size = [k.width as f32, k.height as f32];
        let through = |map: &dyn Fn(usize, [f32; 2]) -> [f32; 2], p: [f32; 2]| {
            let uv = map(eye, [p[0] / size[0], p[1] / size[1]]);
            [uv[0] * size[0], uv[1] * size[1]]
        };
        let turned = head.1.rotate([offsets[eye], 0.0, 0.0]);
        let from: [f32; 3] = std::array::from_fn(|i| head.0[i] + turned[i]);
        let see = |world: [f32; 3]| {
            let view = std::array::from_fn(|i| world[i] - from[i]);
            let at = k.project(head.1.conjugate().rotate(view))?;
            Some(lens.map_or(at, |lens| through(lens.to_encoded, at)))
        };
        for i in 0..gw * gh {
            let (bx, by) = (i % gw, i / gw);
            // Nearest of the blocks a coarsened field merged: the hand is in front.
            let mut inverse = 0f32;
            for y in by * finer..((by + 1) * finer).min(usize::from(fine.grid_h())) {
                for x in bx * finer..((bx + 1) * finer).min(usize::from(fine.grid_w())) {
                    inverse = inverse.max(depth.inverse()[fine.index(eye, x, y)]);
                }
            }
            if inverse <= 1e-3 {
                continue;
            }
            let at = [bx, by].map(|b| (b as f32 + 0.5) * block);
            let linear = lens.map_or(at, |lens| through(lens.to_linear, at));
            let ray = k.ray(linear[0], linear[1]).map(|c| c / inverse);
            let seen = head.1.rotate(ray);
            let world: [f32; 3] = std::array::from_fn(|i| from[i] + seen[i]);
            let index = shape.index(eye, bx, by);
            let measured = field.effective_px(eye, bx, by);
            let mut best = (0.0, measured);
            for (hand, evidence) in hands.iter().zip(&mut evidence) {
                let away = length(std::array::from_fn::<f32, 3, _>(|i| {
                    world[i] - hand.drawn.0[i]
                }));
                if away >= config.reach_m[1] {
                    continue;
                }
                let (Some(was), Some(will)) = (
                    see(carry(hand.drawn, hand.before, world)),
                    see(carry(hand.first, hand.now, world)),
                ) else {
                    continue;
                };
                let past = [at[0] - was[0], at[1] - was[1]];
                let next = [will[0] - at[0], will[1] - at[1]];
                let off = length([measured[0] - past[0], measured[1] - past[1]]);
                let allowed = config.tolerance[0] + config.tolerance[1] * length(past);
                let went = length(past);
                let telling = went > config.telling_px;
                let measurable = went <= config.measurable_px;
                let confidence = field.confidence()[index];
                let agrees = if confidence > 0 {
                    // What hardly moved may be anything around the hand.
                    let reach = if telling {
                        config.reach_m
                    } else {
                        config.sure_m
                    };
                    fade(off, [allowed, 2.0 * allowed]) * fade(away, reach)
                } else {
                    0.0
                };
                if telling && measurable && confidence > 0 && away < config.sure_m[0] {
                    evidence.near += 1;
                    evidence.agreed += u32::from(agrees > 0.5);
                }
                let still = confidence > config.sure_still && length(measured) < 0.25 * went;
                let blind = if measurable || still {
                    0.0
                } else {
                    fade(away, config.sure_m)
                };
                // The measured vector keeps what the controller does not explain
                // (fingers, a wrong depth). One past what can be measured is cut
                // short at best, and has nothing to keep.
                let (weight, target) = if measurable {
                    let own: [f32; 2] =
                        std::array::from_fn(|c| measured[c] + next[c] / ratio - past[c]);
                    (agrees, own)
                } else {
                    (agrees.max(blind), next.map(|c| c / ratio))
                };
                let weight = weight * hand.trust;
                if weight > best.0 {
                    let mixed =
                        std::array::from_fn(|c| measured[c] + weight * (target[c] - measured[c]));
                    best = (weight, mixed);
                }
            }
            if best.0 > 0.0 {
                let all = out.get_or_insert_with(|| {
                    let mut all = Vec::with_capacity(shape.blocks());
                    for eye in 0..2 {
                        all.extend((0..gw * gh).map(|i| field.effective_px(eye, i % gw, i / gw)));
                    }
                    all
                });
                all[index] = best.1;
            }
        }
    }
    Followed {
        vectors: out,
        evidence,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::FieldShape;

    const EYE: EyeIntrinsics = EyeIntrinsics::symmetric(1.0, 640, 640);
    const HEAD: Rigid = ([0.0; 3], Quat::IDENTITY);
    /// Pixels a point half a metre away moves per metre.
    const PX_PER_M: f32 = 640.0;

    fn at(x: f32) -> Rigid {
        ([x, 0.0, -0.5], Quat::IDENTITY)
    }

    /// A wall 4 m away with a hand-sized patch at 0.5 m around the controller,
    /// which moved `px` in the last interval.
    fn scene(px: f32) -> (MotionField, DepthField) {
        let shape = FieldShape::covering(2, 640, 640, 16, 2).unwrap();
        let mut field = MotionField::zeroed(shape);
        let mut inverse = vec![0.25; shape.blocks()];
        for eye in 0..2 {
            for i in 0..shape.blocks_per_eye() {
                let (bx, by) = (i % 40, i / 40);
                let hand = (17..23).contains(&bx) && (17..23).contains(&by);
                let v = if hand {
                    (px * 2.0).clamp(-127.0, 127.0) as i8
                } else {
                    0
                };
                field.set(eye, bx, by, [v, 0], if hand { 3 } else { 2 });
                if hand {
                    inverse[shape.index(eye, bx, by)] = 2.0;
                }
            }
        }
        (field, DepthField::from_parts(shape, inverse).unwrap())
    }

    fn follow(measured_px: f32, hand: HandPath, ratio: f32) -> Followed {
        let (field, depth) = scene(measured_px);
        let config = HandConfig::default();
        follow_hands(
            &field,
            &depth,
            &[EYE; 2],
            HEAD,
            [0.0; 2],
            None,
            &[hand],
            ratio,
            &config,
        )
    }

    fn middle(followed: &Followed) -> f32 {
        followed.vectors.as_ref().expect("the hand follows")[20 * 40 + 20][0]
    }

    fn path(before: f32, drawn: f32, first: f32, now: f32) -> HandPath {
        HandPath {
            before: at(before),
            drawn: at(drawn),
            first: at(first),
            now: at(now),
            trust: 1.0,
        }
    }

    #[test]
    fn a_hand_that_stops_stops_and_the_wall_never_moves() {
        let step = 20.0 / PX_PER_M;
        let stopped = follow(20.0, path(-step, 0.0, 0.0, 0.0), 0.5);
        assert!(middle(&stopped).abs() < 0.1);
        let vectors = stopped.vectors.unwrap();
        assert_eq!(vectors[5 * 40 + 20], [0.0; 2]);
        // Turning back: half an interval later it is 10 px to the left.
        let back = follow(20.0, path(-step, 0.0, 0.0, -step / 2.0), 0.5);
        assert!((0.5 * middle(&back) + 10.0).abs() < 0.1);
    }

    #[test]
    fn a_steady_hand_keeps_the_vector_of_the_picture() {
        // The controller explains 20 px and the picture says 22: a finger.
        let step = 20.0 / PX_PER_M;
        let steady = follow(22.0, path(-step, 0.0, 0.0, step / 2.0), 0.5);
        assert!((middle(&steady) - 22.0).abs() < 0.1);
    }

    #[test]
    fn the_error_of_the_prediction_is_not_corrected() {
        // Drawn 3 cm from where it really was, and still since then.
        let step = 20.0 / PX_PER_M;
        let still = follow(20.0, path(-step, 0.0, 0.03, 0.03), 0.5);
        assert!(middle(&still).abs() < 0.1);
    }

    #[test]
    fn a_hand_too_fast_to_measure_follows_the_controller() {
        let step = 100.0 / PX_PER_M;
        let mut hand = path(-step, 0.0, 0.0, step / 2.0);
        // The vector stops at 63 px.
        let fast = follow(100.0, hand, 0.5);
        assert!((middle(&fast) - 100.0).abs() < 1.0);
        hand.trust = 0.0;
        assert!(follow(100.0, hand, 0.5).vectors.is_none());
    }

    #[test]
    fn trust_is_earned_in_one_field_and_lost_in_a_few() {
        let step = 20.0 / PX_PER_M;
        let hand = path(-step, 0.0, 0.0, step / 2.0);
        let mut trust = HandTrust::default();
        assert_eq!(trust.value(), 0.0);
        trust.note(follow(20.0, hand, 0.5).evidence[0]);
        assert_eq!(trust.value(), 1.0);
        // The avatar rests its hand while the controller goes on.
        let ignored = follow(0.0, hand, 0.5);
        assert!(ignored.vectors.is_none());
        for _ in 0..4 {
            trust.note(ignored.evidence[0]);
        }
        assert!(trust.value() < 0.1);
        // Nothing to see proves nothing.
        trust = HandTrust::FULL;
        trust.note(HandEvidence::default());
        assert_eq!(trust, HandTrust::FULL);
    }
}
