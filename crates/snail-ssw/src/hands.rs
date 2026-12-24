//! Hands that follow the real controller (V4).
//!
//! A hand moves faster than anything else on screen: at 36 fps it easily goes
//! past what the motion search reaches (and what a vector can hold), its skin has
//! little to match, and one finger looks like the next. Neither its vectors nor
//! its measured depth are to be trusted.
//!
//! Both sides know where the controller was. The PC starts from there and asks the
//! picture how the hand moved, all of it as one piece ([`match_hands`]), and learns
//! on the way how the arm of this avatar follows the controller ([`Arm`]). The
//! headset then moves it like the controller goes on ([`HandField::steer`]), so a
//! hand that brakes or turns does not overshoot.

use crate::depth::DepthField;
use crate::field::{FieldShape, MotionField};
use crate::geometry::{EyeIntrinsics, Quat};
use crate::plane::{Plane, PlaneRef};

/// Position and orientation in tracking space.
pub type Rigid = ([f32; 3], Quat);

/// Tunables of [`match_hands`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandConfig {
    /// Farther than this from the grip nothing is the hand, metres.
    pub reach_m: f32,
    /// How far from where the controller says the hand is searched, input pixels.
    pub search: f32,
    /// Mean difference below which two blocks look the same.
    pub grain: f32,
    /// Part of the change around the controller it must explain to have a hand.
    pub gain: f32,
    /// How much each neighbor as bright weighs against what a block shows.
    pub cling: f32,
    /// Rounds in which the blocks listen to their neighbors.
    pub rounds: usize,
}

impl Default for HandConfig {
    fn default() -> Self {
        Self {
            reach_m: 0.3,
            search: 40.0,
            grain: 3.0,
            gain: 0.15,
            cling: 20.0,
            rounds: 12,
        }
    }
}

/// Two frames in a row of the game, both eyes.
#[derive(Clone, Copy, Debug)]
pub struct HandFrames<'a> {
    /// Eyes of the frame before.
    pub previous: [PlaneRef<'a>; 2],
    /// Eyes of the frame described by the field.
    pub current: [PlaneRef<'a>; 2],
    /// Projection of each eye (any resolution; it is rescaled).
    pub intrinsics: [EyeIntrinsics; 2],
    /// Head poses of both frames, `[previous, current]`.
    pub heads: [Rigid; 2],
    /// Distance between the eyes.
    pub ipd_m: f32,
}

/// Which blocks go with a controller.
#[derive(Clone, Debug, PartialEq)]
pub struct HandField {
    shape: FieldShape,
    /// 0 = none, otherwise the hand plus one.
    owner: Vec<u8>,
    /// Motion per interval the controller does not explain, encoded pixels.
    rest: Vec<[f32; 2]>,
    /// Inverse depth of each hand seen from the head.
    inverse: [f32; 2],
    /// How each hand followed its controller in this field.
    arms: [Arm; 2],
    /// The same, with what this field taught.
    learned: [Arm; 2],
}

/// How the hand of the avatar follows the controller. An avatar has other arms
/// than its owner: its hand is drawn next to the controller and not on it, turns
/// around its own wrist, and may go farther or less far.
///
/// It is learned from how the hands moved in the picture, field after field, as
/// least squares that forget.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Arm {
    /// What the hand turns around, from the grip, in the axes of the tracking
    /// space, and how much farther than the controller it goes (0 = the same).
    is: [f32; 4],
    normal: [[f32; 4]; 4],
    right: [f32; 4],
}

impl Arm {
    /// Where the point `p` goes when the controller goes from pose `a` to `b`.
    fn carry(&self, a: Rigid, b: Rigid, p: [f32; 3]) -> [f32; 3] {
        let [x, y, z, more] = self.is;
        let pivot = [x, y, z];
        let held = std::array::from_fn(|i| p[i] - a.0[i] - pivot[i]);
        let turned = b.1.rotate(a.1.conjugate().rotate(held));
        std::array::from_fn(|i| b.0[i] + more * (b.0[i] - a.0[i]) + pivot[i] + turned[i])
    }

    /// The point `p` went `off` farther than [`Self::carry`] says along `axis`.
    fn learn(&mut self, a: Rigid, b: Rigid, axis: [f32; 3], off: f32) {
        let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        // What each unknown moves along the axis.
        let back = a.1.rotate(b.1.conjugate().rotate(axis));
        let moved = std::array::from_fn(|i| b.0[i] - a.0[i]);
        let row = [
            axis[0] - back[0],
            axis[1] - back[1],
            axis[2] - back[2],
            dot(axis, moved),
        ];
        let sum: f32 = row.iter().zip(&self.is).map(|(r, x)| r * x).sum();
        for i in 0..4 {
            for j in 0..4 {
                self.normal[i][j] += row[i] * row[j];
            }
            self.right[i] += row[i] * (off + sum);
        }
    }

    /// Solves what was learned and forgets a little.
    fn settle(&mut self) {
        let mut m = self.normal;
        let mut v = self.right;
        for (i, row) in m.iter_mut().enumerate() {
            // Without turns nothing says where the pivot is: at the grip.
            row[i] += if i < 3 { 0.05 } else { 0.002 };
        }
        for i in 0..4 {
            for k in i + 1..4 {
                let f = m[k][i] / m[i][i];
                let above = m[i];
                for (a, b) in m[k].iter_mut().zip(above).skip(i) {
                    *a -= f * b;
                }
                v[k] -= f * v[i];
            }
        }
        for i in (0..4).rev() {
            let known: f32 = (i + 1..4).map(|j| m[i][j] * self.is[j]).sum();
            let limit = if i < 3 { 0.2 } else { 1.0 };
            self.is[i] = ((v[i] - known) / m[i][i]).clamp(-limit, limit.min(0.5));
        }
        self.normal.iter_mut().flatten().for_each(|n| *n *= 0.95);
        self.right.iter_mut().for_each(|n| *n *= 0.95);
    }
}

fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

/// An eye in tracking space.
#[derive(Clone, Copy)]
struct Eye {
    k: EyeIntrinsics,
    at: [f32; 3],
    turn: Quat,
}

impl Eye {
    /// Eye 0 or 1 of a head.
    fn new(k: EyeIntrinsics, head: Rigid, ipd: f32, eye: usize) -> Self {
        let side = head.1.rotate([ipd * (eye as f32 - 0.5), 0.0, 0.0]);
        Self {
            k,
            at: std::array::from_fn(|i| head.0[i] + side[i]),
            turn: head.1,
        }
    }

    /// What a pixel shows, one metre deep, from the eye.
    fn ray(&self, at: [f32; 2]) -> [f32; 3] {
        self.turn.rotate(self.k.ray(at[0], at[1]))
    }

    /// Point at `inverse` depth along a [`Self::ray`].
    fn along(&self, ray: [f32; 3], inverse: f32) -> [f32; 3] {
        std::array::from_fn(|i| self.at[i] + ray[i] / inverse)
    }

    fn see(&self, p: [f32; 3]) -> Option<[f32; 2]> {
        let view = std::array::from_fn(|i| p[i] - self.at[i]);
        self.k.project(self.turn.conjugate().rotate(view))
    }
}

/// A pixel of the current frame and its [`Eye::ray`].
type Seen = ([f32; 2], [f32; 3]);

/// A block that may be the hand.
struct Candidate {
    index: usize,
    eye: usize,
    /// Its center.
    at: [f32; 2],
    window: Vec<Seen>,
    /// Mismatch if nothing had moved it.
    still: f32,
    /// Measured inverse depth.
    deep: f32,
    /// Mean brightness.
    tone: f32,
}

/// What the picture says that the controller does not, for a whole hand: the game
/// draws it a little later or earlier, or smooths it. In input pixels.
#[derive(Clone, Copy, Default)]
struct Slip {
    shift: [f32; 2],
    /// Around the grip, per pixel: turn, growth, and the two ways a hand that
    /// tilts gets narrower.
    bend: [f32; 4],
}

impl Slip {
    /// Ways to change it.
    const WAYS: usize = 12;

    /// What it adds at `from` the grip, forwards in time.
    fn at(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let [turn, grow, flat, lean] = self.bend;
        [
            self.shift[0] + (grow + flat) * x + (lean - turn) * y,
            self.shift[1] + (grow - flat) * y + (lean + turn) * x,
        ]
    }

    /// The steps around it, of as many pixels at the fingertips.
    fn step(mut self, way: usize, by: f32) -> Self {
        let by = if way.is_multiple_of(2) { by } else { -by };
        match way / 2 {
            axis @ 0..=1 => self.shift[axis] += by,
            n => self.bend[n - 2] += by / HAND_PX,
        }
        self
    }

    fn size(&self) -> f32 {
        let [turn, grow, flat, lean] = self.bend.map(f32::abs);
        self.shift[0].hypot(self.shift[1]) + HAND_PX * (turn + 2.0 * (grow + flat + lean))
    }
}

/// Where to look in a block, from its center.
const CORNER: [f32; 2] = [-0.25, 0.25];
/// From the grip to the fingertips, more or less.
const HAND_PX: f32 = 100.0;

/// Both frames at half the size, a quarter…: the smaller, the farther a hand can
/// be recognized from.
struct Smaller {
    /// Input pixels in one of these.
    scale: f32,
    current: [Plane; 2],
    previous: [Plane; 2],
}

impl Smaller {
    fn all(frames: &HandFrames<'_>) -> Vec<Self> {
        let half = |eyes: [PlaneRef<'_>; 2]| eyes.map(Plane::downsample);
        let mut levels: Vec<Self> = Vec::new();
        for level in 1..=4 {
            let (current, previous) = match levels.last() {
                Some(l) => (
                    half([l.current[0].view(), l.current[1].view()]),
                    half([l.previous[0].view(), l.previous[1].view()]),
                ),
                None => (half(frames.current), half(frames.previous)),
            };
            levels.push(Self {
                scale: (1 << level) as f32,
                current,
                previous,
            });
        }
        levels
    }

    fn see(&self, plane: &Plane, at: [f32; 2]) -> f32 {
        plane.view().sample(at[0] / self.scale, at[1] / self.scale)
    }

    /// Mean difference between what some pixels show now and what the frame before
    /// showed where `source` says what they see was. Infinite out of view.
    fn mismatch(
        &self,
        eye: usize,
        window: &[Seen],
        source: impl Fn([f32; 3]) -> Option<[f32; 2]>,
    ) -> f32 {
        let (w, h) = (self.previous[eye].width(), self.previous[eye].height());
        let inside = |at: &[f32; 2]| {
            let [x, y] = at.map(|c| c / self.scale);
            x >= 0.0 && y >= 0.0 && x <= w as f32 && y <= h as f32
        };
        let mut sum = 0.0;
        for &(at, ray) in window {
            let Some(from) = source(ray).filter(inside) else {
                return f32::INFINITY;
            };
            sum += (self.see(&self.current[eye], at) - self.see(&self.previous[eye], from)).abs();
        }
        if window.is_empty() {
            f32::INFINITY
        } else {
            sum / window.len() as f32
        }
    }

    /// What `spots` gain if they slip like that, of what changed there.
    /// Looks at one of every `skip`.
    fn gain(&self, spots: &[Spot], skip: usize, slip: Slip) -> f32 {
        let (mut gain, mut change) = (0.0, 1.0);
        for s in spots.iter().step_by(skip) {
            let adds = slip.at(s.from_grip);
            let from = [s.carried[0] - adds[0], s.carried[1] - adds[1]];
            let now = self.see(&self.current[s.eye], s.at);
            let still = (now - self.see(&self.previous[s.eye], s.still)).abs();
            gain += (still - (now - self.see(&self.previous[s.eye], from)).abs()).max(0.0);
            change += still;
        }
        // In doubt, the controller is right.
        gain / change - 0.0015 * slip.size()
    }
}

/// A place of the picture that changed, and where it comes from.
struct Spot {
    eye: usize,
    at: [f32; 2],
    from_grip: [f32; 2],
    /// In the frame before, if nothing moved it.
    still: [f32; 2],
    /// In the frame before, if the controller did.
    carried: [f32; 2],
}

/// Places looked at for every slip tried: from afar and up close.
const COARSE: usize = 150;
const FINE: usize = 400;

/// The slip that explains most of what changed, and how much.
fn best_slip(levels: &[Smaller], spots: &[Spot], config: &HandConfig) -> (Slip, f32) {
    let Some(coarse) = levels.last() else {
        return (Slip::default(), 0.0);
    };
    let few = |n: usize| (spots.len() / n) | 1;
    let mut tries: Vec<(Slip, f32)> = (0..9 * 9 * 7)
        .map(|i| {
            let part = |i: usize, n: usize| (i as f32 / n as f32 - 1.0) * config.search;
            let slip = Slip {
                shift: [part(i % 9, 4), part(i / 9 % 9, 4)],
                bend: [part(i / 81, 3) / HAND_PX, 0.0, 0.0, 0.0],
            };
            (slip, coarse.gain(spots, few(COARSE), slip))
        })
        .collect();
    let mut step = config.search / 8.0;
    for (i, level) in levels.iter().rev().enumerate() {
        // The next finger may look better from afar.
        tries.sort_by(|a, b| b.1.total_cmp(&a.1));
        tries.truncate(6 >> i.min(2));
        for (slip, gain) in &mut tries {
            *gain = level.gain(spots, few(FINE), *slip);
            for _ in 0..8 {
                let before = *gain;
                for way in 0..Slip::WAYS {
                    let next = slip.step(way, step);
                    let g = level.gain(spots, few(FINE), next);
                    if g > *gain {
                        (*slip, *gain) = (next, g);
                    }
                }
                if *gain <= before {
                    break;
                }
            }
        }
        step /= 2.0;
    }
    tries
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .unwrap_or_default()
}

/// Decides which blocks of the current frame were carried by a controller between two
/// frames. `hands` are their poses `[previous, current]` when the game drew each
/// frame, and `learned` is [`HandField::learned`] of the field before.
///
/// The depth measured on a hand is not to be trusted: bare skin has nothing to
/// match, and the gaps between fingers take the depth of the fingers. The
/// controller knows better.
///
/// A hand is one piece: how it hangs and how far it was from where the controller
/// says are the same for all of it, the ones that explain most of the
/// picture. Deciding block by block would twist the fingers.
pub fn match_hands(
    frames: &HandFrames<'_>,
    depth: &DepthField,
    hands: &[Option<[Rigid; 2]>; 2],
    learned: [Arm; 2],
    config: &HandConfig,
) -> HandField {
    let shape = depth.shape();
    let per_eye = shape.blocks_per_eye();
    let gw = usize::from(shape.grid_w());
    let mut out = HandField {
        shape,
        owner: vec![0; shape.blocks()],
        rest: vec![[0.0; 2]; shape.blocks()],
        inverse: [0.0; 2],
        arms: learned,
        learned,
    };
    // The grid covers the eye in encoded pixels, one or two per input one.
    let (width, height) = (frames.current[0].width(), frames.current[0].height());
    let per_input = (gw * usize::from(shape.block_px()) / width).max(1) as f32;
    let block = f32::from(shape.block_px()) / per_input;
    let [then, now] = [0, 1].map(|frame: usize| {
        [0, 1].map(|eye| {
            let k = frames.intrinsics[eye].scaled_to(width, height);
            Eye::new(k, frames.heads[frame], frames.ipd_m, eye)
        })
    });

    // Depth of a grip, seen from the head.
    let grips = [0, 1].map(|hand: usize| {
        let (position, _) = hands[hand]?[1];
        let (head, turn) = frames.heads[1];
        let from_head = std::array::from_fn(|i| position[i] - head[i]);
        Some(-turn.conjugate().rotate(from_head)[2]).filter(|&deep| deep > 0.08)
    });

    let levels = Smaller::all(frames);
    let half = &levels[0];
    let mut candidates: [Vec<Candidate>; 2] = [Vec::new(), Vec::new()];
    for index in 0..shape.blocks() {
        let (eye, i) = (index / per_eye, index % per_eye);
        let (bx, by) = (i % gw, i / gw);
        let at = [bx, by].map(|b| (b as f32 + 0.5) * block);
        let ray = now[eye].ray(at);
        let nearest = (0..2)
            .filter_map(|h| {
                let point = now[eye].along(ray, 1.0 / grips[h]?);
                Some((h, distance(point, hands[h]?[1].0)))
            })
            .min_by(|a, b| a.1.total_cmp(&b.1));
        let Some((hand, _)) = nearest.filter(|&(_, away)| away <= config.reach_m) else {
            continue;
        };
        // 4×4 samples over the block and half of its neighbors.
        let window: Vec<Seen> = (0..16)
            .map(|s| {
                let d = [s % 4, s / 4].map(|c| ((c as f32 + 0.5) / 2.0 - 1.0) * block);
                [at[0] + d[0], at[1] + d[1]]
            })
            .filter(|p| p[0] > 0.0 && p[1] > 0.0 && p[0] < width as f32 && p[1] < height as f32)
            .map(|p| (p, now[eye].ray(p)))
            .collect();
        let deep = depth.inverse()[index].max(0.01);
        let still = half.mismatch(eye, &window, |ray| then[eye].see(now[eye].along(ray, deep)));
        let bright = |(p, _): &Seen| half.see(&half.current[eye], *p);
        let tone = window.iter().map(bright).sum::<f32>() / window.len().max(1) as f32;
        if still.is_finite() {
            candidates[hand].push(Candidate {
                index,
                eye,
                at,
                window,
                still,
                deep,
                tone,
            });
        }
    }

    for (hand, blocks) in candidates.iter().enumerate() {
        let (Some([before, drawn]), Some(grip)) = (hands[hand], grips[hand]) else {
            continue;
        };
        let grip_at = [0, 1].map(|eye: usize| now[eye].see(drawn.0));
        let from_grip = |eye: usize, at: [f32; 2]| {
            let grip = grip_at[eye].unwrap_or(at);
            [at[0] - grip[0], at[1] - grip[1]]
        };
        let cost = |b: &Candidate, slip: Slip| {
            let adds = slip.at(from_grip(b.eye, b.at));
            half.mismatch(b.eye, &b.window, |ray| {
                let point = now[b.eye].along(ray, 1.0 / grip);
                let at = then[b.eye].see(learned[hand].carry(drawn, before, point))?;
                Some([at[0] - adds[0], at[1] - adds[1]])
            })
        };
        // Two by two in every block that changed.
        let mut spots = Vec::new();
        for b in blocks {
            if b.still.is_nan() || b.still <= config.grain {
                continue;
            }
            for c in 0..4 {
                let at = [
                    b.at[0] + CORNER[c % 2] * block,
                    b.at[1] + CORNER[c / 2] * block,
                ];
                let ray = now[b.eye].ray(at);
                let point = now[b.eye].along(ray, 1.0 / grip);
                let old = then[b.eye];
                let still = old.see(now[b.eye].along(ray, b.deep));
                let carried = old.see(learned[hand].carry(drawn, before, point));
                if let (Some(still), Some(carried)) = (still, carried) {
                    spots.push(Spot {
                        eye: b.eye,
                        at,
                        from_grip: from_grip(b.eye, at),
                        still,
                        carried,
                    });
                }
            }
        }
        if spots.len() < 32 {
            continue;
        }
        let (slip, gain) = best_slip(&levels, &spots, config);
        if gain < config.gain {
            continue;
        }
        out.inverse[hand] = 1.0 / grip;
        // What the arm should have said, at the corners of the hand.
        let arm = &mut out.learned[hand];
        for corner in 0..8 {
            let eye = corner / 4;
            let Some(center) = grip_at[eye] else {
                continue;
            };
            let from = [0, 1].map(|c| if corner >> c & 1 == 0 { -0.5 } else { 0.5 } * HAND_PX);
            let point = now[eye].along(
                now[eye].ray([center[0] + from[0], center[1] + from[1]]),
                1.0 / grip,
            );
            let Some(said) = then[eye].see(learned[hand].carry(drawn, before, point)) else {
                continue;
            };
            let off = slip.at(from).map(|c| -c * grip);
            let ahead = then[eye].k.ray(said[0], said[1]);
            for axis in 0..2 {
                let mut next = said;
                next[axis] += 1.0;
                let per_px = then[eye].k.ray(next[0], next[1])[axis] - ahead[axis];
                let mut unit = [0.0; 3];
                unit[axis] = per_px.signum();
                let unit = then[eye].turn.rotate(unit);
                arm.learn(drawn, before, unit, off[axis] * per_px.abs());
            }
        }
        arm.settle();
        // For or against the hand, by what each block shows.
        let mut votes = vec![None; shape.blocks()];
        for b in blocks {
            let cost = cost(b, slip);
            let vote = if cost.is_finite() {
                (b.still - cost).clamp(-TELLING, TELLING)
            } else {
                0.0
            };
            votes[b.index] = Some((vote, b.tone));
        }
        for index in agree(&votes, shape, config) {
            out.owner[index] = hand as u8 + 1;
            let (eye, i) = (index / per_eye, index % per_eye);
            let at = [i % gw, i / gw].map(|b| (b as f32 + 0.5) * block);
            out.rest[index] = slip.at(from_grip(eye, at)).map(|c| c * per_input);
        }
    }
    out
}

/// Blocks that go with the hand. A finger may look like the one next to it and
/// skin looks the same wherever it goes, so what a block shows spreads to the ones
/// around it that are as bright: every block ends up with the mean of its own vote
/// and theirs, each as heavy as it is telling.
fn agree(votes: &[Option<(f32, f32)>], shape: FieldShape, config: &HandConfig) -> Vec<usize> {
    let gw = usize::from(shape.grid_w());
    let gh = usize::from(shape.grid_h());
    let mut mind = vec![0f32; votes.len()];
    let known: Vec<usize> = (0..votes.len()).filter(|&i| votes[i].is_some()).collect();
    let mut listen = |index: usize| {
        let Some((vote, tone)) = votes[index] else {
            return;
        };
        let i = index % shape.blocks_per_eye();
        let (bx, by) = (i % gw, i / gw);
        let around = [
            (bx > 0).then(|| index - 1),
            (bx + 1 < gw).then(|| index + 1),
            (by > 0).then(|| index - gw),
            (by + 1 < gh).then(|| index + gw),
        ];
        // In doubt, it is not the hand.
        let (mut sum, mut weight) = (vote - DOUBT, vote.abs() + DOUBT);
        for j in around.into_iter().flatten() {
            if let Some((_, other)) = votes[j] {
                let w = config.cling * (-((other - tone) / ALIKE).powi(2)).exp();
                sum += w * mind[j];
                weight += w;
            }
        }
        mind[index] = sum / weight;
    };
    // Back and forth, so that it reaches the whole hand in a few rounds.
    for _ in 0..config.rounds {
        known.iter().for_each(|&i| listen(i));
        known.iter().rev().for_each(|&i| listen(i));
    }
    known.into_iter().filter(|&i| mind[i] > 0.0).collect()
}

/// Weight of a block that says nothing, in grey levels.
const DOUBT: f32 = 1.0;
/// Most a block can say, for or against.
const TELLING: f32 = 20.0;
/// Blocks this different in brightness hardly listen to each other.
const ALIKE: f32 = 15.0;

impl HandField {
    /// Whose every block is, in field order: 0 for none, or the hand plus one.
    pub fn owner(&self) -> &[u8] {
        &self.owner
    }

    /// How each hand follows its controller, for the next [`match_hands`].
    pub const fn learned(&self) -> [Arm; 2] {
        self.learned
    }

    /// Puts the hands where they are in a measured `depth`.
    pub fn place(&self, depth: &mut DepthField) {
        if depth.shape() != self.shape {
            return;
        }
        for (index, &owner) in self.owner.iter().enumerate() {
            if let Some(hand) = usize::from(owner).checked_sub(1) {
                depth.put(index, self.inverse[hand]);
            }
        }
    }

    /// The vectors of `field`, in encoded pixels per interval and field order, so
    /// that `ratio` times each one puts the hands where the controllers went.
    /// `None` when there is no hand to move.
    ///
    /// `hands` are the poses at the first refresh of the frame on screen and at
    /// the one being drawn. From the first refresh, and not from what the game
    /// drew: the error of its prediction stays as it is, or the hand would
    /// tremble between real and synthesized frames.
    pub fn steer(
        &self,
        field: &MotionField,
        intrinsics: &[EyeIntrinsics; 2],
        (head, ipd_m): (Rigid, f32),
        hands: &[Option<[Rigid; 2]>; 2],
        ratio: f32,
    ) -> Option<Vec<[f32; 2]>> {
        let shape = self.shape;
        if field.shape() != shape
            || ratio.is_nan()
            || ratio <= 0.0
            || self.owner.iter().all(|&o| o == 0)
        {
            return None;
        }
        let gw = usize::from(shape.grid_w());
        let block = f32::from(shape.block_px());
        let eyes = [0, 1].map(|eye| Eye::new(intrinsics[eye], head, ipd_m, eye));
        let steered = |index: usize, eye: usize, bx: usize, by: usize| {
            let hand = usize::from(self.owner[index]).checked_sub(1)?;
            let [first, now] = (*hands.get(hand)?)?;
            let at = [bx, by].map(|b| (b as f32 + 0.5) * block);
            let point = eyes[eye].along(eyes[eye].ray(at), self.inverse[hand]);
            let to = eyes[eye].see(self.arms[hand].carry(first, now, point))?;
            let rest = self.rest[index];
            Some(std::array::from_fn(|c| rest[c] + (to[c] - at[c]) / ratio))
        };
        let vector = |index: usize| {
            let (eye, i) = (
                index / shape.blocks_per_eye(),
                index % shape.blocks_per_eye(),
            );
            let (bx, by) = (i % gw, i / gw);
            steered(index, eye, bx, by).unwrap_or_else(|| field.effective_px(eye, bx, by))
        };
        Some((0..shape.blocks()).map(vector).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: usize = 320;
    const IPD: f32 = 0.064;
    const HEAD: Rigid = ([0.0; 3], Quat([0.0, 0.0, 0.0, 1.0]));

    fn eye_k() -> EyeIntrinsics {
        EyeIntrinsics {
            width: SIDE,
            height: SIDE,
            tan_left: -1.0,
            tan_right: 1.0,
            tan_up: 1.0,
            tan_down: -1.0,
        }
    }

    fn shape() -> FieldShape {
        FieldShape::new(2, 40, 40, 8, 2).unwrap()
    }

    /// Turned `angle` around the line of sight.
    fn pose(x: f32, y: f32, angle: f32) -> Rigid {
        let q = Quat([0.0, 0.0, (angle / 2.0).sin(), (angle / 2.0).cos()]);
        ([x, y, -0.4], q)
    }

    /// Four fingers and a palm, in metres around the grip. Bare skin.
    fn skin(x: f32, y: f32) -> bool {
        let palm = x.abs() < 0.045 && y.abs() < 0.05;
        let finger = |i: i32| (x - (i as f32 - 1.5) * 0.025).abs() < 0.007;
        palm || ((0.0..0.12).contains(&y) && (0..4).any(finger))
    }

    /// A papered wall far away and a hand at `hand`.
    fn draw(hand: Rigid) -> [Plane; 2] {
        [0, 1].map(|index| {
            let eye = Eye::new(eye_k(), HEAD, IPD, index);
            Plane::from_fn(SIDE, SIDE, |x, y| {
                let ray = eye.ray([x as f32 + 0.5, y as f32 + 0.5]);
                let p = eye.along(ray, 1.0 / 0.4);
                let from = std::array::from_fn(|i| p[i] - hand.0[i]);
                let [u, v, _] = hand.1.conjugate().rotate(from);
                if skin(u, v) {
                    200
                } else {
                    (60 + (x / 5 * 7 + y / 5 * 13) % 5 * 8) as u8
                }
            })
            .unwrap()
        })
    }

    fn found(images: [Rigid; 2], controller: [Rigid; 2], learned: [Arm; 2]) -> HandField {
        let [previous, current] = images.map(draw);
        let frames = HandFrames {
            previous: [previous[0].view(), previous[1].view()],
            current: [current[0].view(), current[1].view()],
            intrinsics: [eye_k(); 2],
            heads: [HEAD; 2],
            ipd_m: IPD,
        };
        let depth = DepthField::from_parts(shape(), vec![0.1; shape().blocks()]).unwrap();
        let hands = [None, Some(controller)];
        match_hands(&frames, &depth, &hands, learned, &HandConfig::default())
    }

    /// Blocks of the left eye with only skin, and with only wall.
    fn blocks_of(hand: Rigid) -> [Vec<usize>; 2] {
        let image = &draw(hand)[0];
        let count = |i: usize| {
            (0..64)
                .filter(|p| image.view().at(i % 40 * 8 + p % 8, i / 40 * 8 + p / 8) == 200)
                .count()
        };
        [64, 0].map(|n| (0..1600).filter(|&i| count(i) == n).collect())
    }

    fn part(field: &HandField, blocks: &[usize]) -> f32 {
        let with = blocks.iter().filter(|&&i| field.owner()[i] == 2).count();
        with as f32 / blocks.len() as f32
    }

    /// Where `steer` leaves a block of the left eye, and where the hand took it.
    fn off(field: &HandField, index: usize, path: [Rigid; 2]) -> f32 {
        let zero = MotionField::zeroed(shape());
        let steered = field
            .steer(&zero, &[eye_k(); 2], (HEAD, IPD), &[None, Some(path)], 0.5)
            .unwrap();
        let at = [index % 40, index / 40].map(|b| (b as f32 + 0.5) * 8.0);
        let eye = Eye::new(eye_k(), HEAD, IPD, 0);
        let point = eye.along(eye.ray(at), 1.0 / 0.4);
        let truth = eye
            .see(Arm::default().carry(path[0], path[1], point))
            .unwrap();
        let [dx, dy] = steered[index];
        (at[0] + 0.5 * dx - truth[0]).hypot(at[1] + 0.5 * dy - truth[1])
    }

    #[test]
    fn a_fast_hand_goes_whole_and_brakes_with_the_controller() {
        // 40 px and 17° between two frames, far more than its fingers are apart.
        let path = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.02, 0.3)];
        let field = found(path, path, Default::default());
        let [hand, wall] = blocks_of(path[1]);
        assert!(part(&field, &hand) > 0.95, "{}", part(&field, &hand));
        assert!(part(&field, &wall) < 0.05, "{}", part(&field, &wall));
        for next in [
            pose(0.1, 0.03, 0.45),
            pose(0.05, 0.02, 0.3),
            pose(0.03, 0.05, 0.1),
        ] {
            for &i in &hand {
                let off = off(&field, i, [path[1], next]);
                assert!(off < 2.0, "{off} px at {i}");
            }
        }
    }

    #[test]
    fn a_hand_drawn_late_keeps_its_own_motion() {
        let drawn = [pose(-0.03, 0.0, 0.0), pose(0.03, 0.0, 0.0)];
        let controller = [pose(-0.02, 0.0, 0.0), pose(0.05, 0.0, 0.0)];
        let field = found(drawn, controller, Default::default());
        let [hand, _] = blocks_of(drawn[1]);
        assert!(part(&field, &hand) > 0.95);
        // It moved 24 px and the controller 28: the rest is −4, as seen at half size.
        let mean =
            |c: usize| hand.iter().map(|&i| field.rest[i][c]).sum::<f32>() / hand.len() as f32;
        assert!(
            (mean(0) + 4.0).abs() < 1.5 && mean(1).abs() < 1.5,
            "{} {}",
            mean(0),
            mean(1)
        );
    }

    #[test]
    fn a_hand_that_ignores_the_controller_stays() {
        let still = pose(0.0, 0.0, 0.0);
        let controller = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.0, 0.2)];
        let field = found([still; 2], controller, Default::default());
        assert!(field.owner().iter().all(|&o| o == 0));
        let zero = MotionField::zeroed(shape());
        let hands = [None, Some(controller)];
        assert!(field
            .steer(&zero, &[eye_k(); 2], (HEAD, IPD), &hands, 0.5)
            .is_none());
    }

    #[test]
    fn hands_are_placed_where_the_controller_is() {
        let path = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.0, 0.0)];
        let field = found(path, path, Default::default());
        let mut depth = DepthField::from_parts(shape(), vec![0.1; shape().blocks()]).unwrap();
        field.place(&mut depth);
        let [hand, wall] = blocks_of(path[1]);
        let near = hand
            .iter()
            .filter(|&&i| (depth.inverse()[i] - 2.5).abs() < 0.01);
        assert!(near.count() * 20 > hand.len() * 19);
        let far = wall.iter().filter(|&&i| depth.inverse()[i] == 0.1).count();
        assert!(far * 20 > wall.len() * 19);
    }

    #[test]
    fn an_arm_learns_its_wrist_and_its_length() {
        let real = Arm {
            is: [0.01, -0.07, 0.02, 0.25],
            ..Default::default()
        };
        let mut arm = Arm::default();
        let turned = |x: f32, y: f32, z: f32| Quat([x, y, z, 1.0]).normalized().unwrap();
        for step in 0..60 {
            let t = step as f32;
            let a = (
                [0.1 * t.sin(), 0.1 * (1.3 * t).cos(), -0.4],
                turned(0.1 * t.cos(), 0.0, 0.0),
            );
            let b = (
                [0.1 * (t + 0.5).sin(), 0.1 * (1.3 * t + 0.6).cos(), -0.4],
                turned(0.1 * (0.7 * t).sin(), 0.15 * (2.1 * t).sin(), 0.2 * t.cos()),
            );
            let p = [a.0[0] + 0.03, a.0[1] + 0.05, a.0[2]];
            let (should, says) = (real.carry(a, b, p), arm.carry(a, b, p));
            for axis in 0..2 {
                for _ in 0..4 {
                    let unit = std::array::from_fn(|i| if i == axis { 1.0 } else { 0.0 });
                    arm.learn(a, b, unit, should[axis] - says[axis]);
                }
            }
            arm.settle();
        }
        for i in 0..4 {
            assert!((arm.is[i] - real.is[i]).abs() < 0.03, "{:?}", arm.is);
        }
    }
}
