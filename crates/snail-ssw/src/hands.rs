//! Hands that follow the real controller (V4).
//!
//! A hand moves faster than anything else on screen: at 36 fps it easily goes
//! past what the motion search reaches (and what a vector can hold), its skin has
//! little to match, and one finger looks like the next. Neither its vectors nor
//! its measured depth are to be trusted.
//!
//! Both sides know where the controller was. The PC starts from there and asks the
//! picture how the hand moved, all of it as one piece ([`HandTracker::find`]), and
//! learns on the way how the arm of this avatar follows the controller. The
//! headset then moves it like the controller goes on ([`HandField::steer`]), so a
//! hand that brakes or turns does not overshoot.
//!
//! Pixels here are those of the undistorted eye unless they are said to be encoded;
//! both have the same size, and are the same without foveated encoding.

use crate::depth::{DepthField, EyeLens};
use crate::depth_wire::WireDepth;
use crate::field::{FieldShape, MotionField};
use crate::geometry::{EyeIntrinsics, Quat};
use crate::panels::{self, Map};
use crate::plane::{Plane, PlaneRef};
use crate::warp::anchor_mask;

/// Position and orientation in tracking space.
pub type Rigid = ([f32; 3], Quat);

/// Pose `k` of the way from `a` to `b`, not too far from each other.
pub fn between(a: Rigid, b: Rigid, k: f32) -> Option<Rigid> {
    let ((pa, Quat(qa)), (pb, Quat(qb))) = (a, b);
    let dot: f32 = qa.iter().zip(&qb).map(|(a, b)| a * b).sum();
    let sign = if dot < 0.0 { -1.0 } else { 1.0 };
    let turn = Quat(std::array::from_fn(|i| qa[i] + k * (sign * qb[i] - qa[i])));
    let at = std::array::from_fn(|i| pa[i] + k * (pb[i] - pa[i]));
    Some((at, turn.normalized()?))
}

/// Tunables of [`HandTracker`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandConfig {
    /// The hand is looked for up to this far from the grip, metres.
    pub reach_m: f32,
    /// What goes with the hand and is joined to it belongs to it up to this far:
    /// a menu, a tool, the forearm. Cutting them where the hand ends tears them.
    pub grow_m: f32,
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
    /// How far behind the controller the game draws the hand, milliseconds, until
    /// the hands show it. VRChat: one frame.
    pub lag_ms: f32,
}

impl Default for HandConfig {
    fn default() -> Self {
        Self {
            reach_m: 0.22,
            grow_m: 0.45,
            search: 40.0,
            grain: 3.0,
            gain: 0.15,
            cling: 20.0,
            rounds: 12,
            lag_ms: 14.0,
        }
    }
}

/// Times a picture is halved: the smaller, the farther a hand can be recognized from.
const LEVELS: usize = 4;

/// Both eyes of a frame at half the size, a quarter…
#[derive(Clone, Debug)]
pub struct HandPicture {
    /// Input size of an eye.
    size: [usize; 2],
    pub(crate) levels: Vec<[Plane; 2]>,
}

impl HandPicture {
    /// From the input planes of both eyes.
    pub fn new(eyes: [PlaneRef<'_>; 2]) -> Self {
        let size = [eyes[0].width(), eyes[0].height()];
        Self::from_halves(size, eyes.map(Plane::downsample))
    }

    /// From planes already halved; `size` is what they were.
    pub fn from_halves(size: [usize; 2], halves: [Plane; 2]) -> Self {
        let mut levels = vec![halves];
        while levels.len() < LEVELS {
            let [left, right] = &levels[levels.len() - 1];
            levels.push([left, right].map(|eye| Plane::downsample(eye.view())));
        }
        Self { size, levels }
    }
}

/// Two frames in a row of the game, both eyes.
#[derive(Clone, Copy)]
pub struct HandFrames<'a> {
    /// The frame before.
    pub previous: &'a HandPicture,
    /// The frame described by the field.
    pub current: &'a HandPicture,
    /// Projection of each eye (any resolution; it is rescaled).
    pub intrinsics: [EyeIntrinsics; 2],
    /// Head poses of both frames, `[previous, current]`.
    pub heads: [Rigid; 2],
    /// Distance between the eyes.
    pub ipd_m: f32,
    /// How the pictures are distorted (foveated encoding), if they are.
    pub lens: Option<EyeLens<'a>>,
}

/// How a hand goes on, for [`HandField::steer`]. In encoded sizes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HandMove {
    /// Inverse depth of the hand seen from the head.
    pub inverse: f32,
    /// What it turns around, from the grip, in the axes of the tracking space, and
    /// how much farther than the controller it goes (0 = the same).
    pub arm: [f32; 4],
    /// Motion per interval at the grip that the controller does not explain.
    pub shift: [f32; 2],
    /// The same per pixel away from it: turn, growth, and the two ways a hand that
    /// tilts gets narrower.
    pub bend: [f32; 4],
    /// Where each eye sees the grip.
    pub grips: [[f32; 2]; 2],
}

/// A flat piece (a menu, a screen) as one eye sees it: all of it moves alike, however
/// little its blocks have to say. In encoded sizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelMove {
    /// Its own motion per interval, what the head does not explain, as a projective map
    /// of undistorted pixels.
    pub(crate) own: Map,
    /// The points `p` of its plane, in the axes of the head, have `plane · p = 1`.
    pub(crate) plane: [f32; 3],
    /// The hand that carries it plus one, or 0.
    pub(crate) hand: u8,
    /// How it follows that hand, as [`HandMove::arm`].
    pub(crate) arm: [f32; 4],
}

/// Owner of the blocks of the first panel; before it, nobody and both hands.
pub(crate) const PANELS: u8 = 3;
/// In both eyes.
pub(crate) const MOST_PANELS: usize = 2 * panels::MOST_IN_EYE;

/// Which blocks go with a controller, and how.
#[derive(Clone, Debug, PartialEq)]
pub struct HandField {
    pub(crate) shape: FieldShape,
    /// 0 = none, a hand plus one, or a panel plus [`PANELS`].
    pub(crate) owner: Vec<u8>,
    pub(crate) moves: [Option<HandMove>; 2],
    pub(crate) panels: [Option<PanelMove>; MOST_PANELS],
    /// Milliseconds the hands are behind the controllers.
    pub(crate) lag_ms: f32,
}

/// The vectors a mesh is drawn with when hands are steered, in field order.
#[derive(Clone, Debug, PartialEq)]
pub struct Steered {
    /// Encoded pixels per interval, of every block.
    pub vectors: Vec<[f32; 2]>,
    /// Which ones are of a hand: drawn over what is about as near, whose measured
    /// depth is often that of the hand it surrounds.
    pub front: Vec<bool>,
}

/// How the hand of the avatar follows the controller. An avatar has other arms
/// than its owner: its hand is drawn next to the controller and not on it, turns
/// around its own wrist, and may go farther or less far.
///
/// It is learned from how the hands moved in the picture, field after field, as
/// least squares that forget.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Arm {
    /// As [`HandMove::arm`].
    is: [f32; 4],
    normal: [[f32; 4]; 4],
    right: [f32; 4],
}

/// Where the point `p` goes when the controller goes from pose `a` to `b`.
fn carry([x, y, z, more]: [f32; 4], a: Rigid, b: Rigid, p: [f32; 3]) -> [f32; 3] {
    let pivot = [x, y, z];
    let held = std::array::from_fn(|i| p[i] - a.0[i] - pivot[i]);
    let turned = b.1.rotate(a.1.conjugate().rotate(held));
    std::array::from_fn(|i| b.0[i] + more * (b.0[i] - a.0[i]) + pivot[i] + turned[i])
}

impl Arm {
    /// A point went `off` farther than [`carry`] says along `axis`.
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

/// An eye in tracking space.
#[derive(Clone, Copy)]
pub(crate) struct Eye {
    pub(crate) k: EyeIntrinsics,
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

    /// Point that the pixel `at` shows, `inverse` deep.
    fn point(&self, at: [f32; 2], inverse: f32) -> [f32; 3] {
        let ray = self.turn.rotate(self.k.ray(at[0], at[1]));
        std::array::from_fn(|i| self.at[i] + ray[i] / inverse)
    }

    fn see(&self, p: [f32; 3]) -> Option<[f32; 2]> {
        let view = std::array::from_fn(|i| p[i] - self.at[i]);
        self.k.project(self.turn.conjugate().rotate(view))
    }
}

/// Where another eye sees, after a rigid motion, what a pixel of this one shows:
/// everything between two pictures in one product.
#[derive(Clone, Copy)]
pub(crate) struct Track {
    /// Homogeneous pixel from `(x, y, 1, inverse depth)`.
    rows: [[f32; 4]; 3],
}

impl Track {
    fn new(from: &Eye, to: &Eye, moved: impl Fn([f32; 3]) -> [f32; 3]) -> Self {
        let view = |p: [f32; 3]| {
            let p = moved(p);
            to.turn
                .conjugate()
                .rotate(std::array::from_fn(|i| p[i] - to.at[i]))
        };
        let origin = view(from.at);
        // Motions are affine: how a direction turns is the same from any point.
        let toward = |x: f32, y: f32| {
            let ray = from.turn.rotate(from.k.ray(x, y));
            let end = view(std::array::from_fn(|i| from.at[i] + ray[i]));
            std::array::from_fn::<f32, 3, _>(|i| end[i] - origin[i])
        };
        let (w, h) = (from.k.width as f32, from.k.height as f32);
        let (corner, right, below) = (toward(0.0, 0.0), toward(w, 0.0), toward(0.0, h));
        let columns = [
            std::array::from_fn(|i| (right[i] - corner[i]) / w),
            std::array::from_fn(|i| (below[i] - corner[i]) / h),
            corner,
            origin,
        ];
        let k = &to.k;
        let per_x = k.width as f32 / (k.tan_right - k.tan_left);
        let per_y = k.height as f32 / (k.tan_up - k.tan_down);
        let pixel = |v: [f32; 3]| {
            [
                (v[0] + k.tan_left * v[2]) * per_x,
                -(v[1] + k.tan_up * v[2]) * per_y,
                -v[2],
            ]
        };
        let columns = columns.map(pixel);
        Self {
            rows: std::array::from_fn(|r| std::array::from_fn(|c| columns[c][r])),
        }
    }

    /// Where the pixel `at`, `inverse` deep, was; `None` behind.
    #[inline]
    pub(crate) fn at(&self, at: [f32; 2], inverse: f32) -> Option<[f32; 2]> {
        let [x, y, z] = self
            .rows
            .map(|r| r[0] * at[0] + r[1] * at[1] + r[2] + r[3] * inverse);
        (z > 1e-6 * inverse).then(|| [x / z, y / z])
    }
}

/// The lens of both eyes as tables, one entry per input pixel: it is asked
/// thousands of times per field.
struct LensTables {
    to_linear: [[Vec<f32>; 2]; 2],
    to_encoded: [[Vec<f32>; 2]; 2],
}

impl LensTables {
    fn new(lens: &EyeLens<'_>, size: [usize; 2]) -> Self {
        let table = |warp: &dyn Fn(usize, [f32; 2]) -> [f32; 2]| {
            [0, 1].map(|eye| {
                [0, 1].map(|axis| {
                    let length = size[axis] as f32;
                    (0..=size[axis])
                        .map(|i| warp(eye, [i as f32 / length; 2])[axis] * length)
                        .collect()
                })
            })
        };
        Self {
            to_linear: table(lens.to_linear),
            to_encoded: table(lens.to_encoded),
        }
    }

    fn look([along_x, along_y]: &[Vec<f32>; 2], [x, y]: [f32; 2]) -> [f32; 2] {
        let axis = |table: &[f32], v: f32| {
            let v = v.clamp(0.0, (table.len() - 1) as f32);
            let i = (v as usize).min(table.len() - 2);
            table[i] + (table[i + 1] - table[i]) * (v - i as f32)
        };
        [axis(along_x, x), axis(along_y, y)]
    }
}

/// A block that may be the hand.
struct Candidate {
    index: usize,
    eye: usize,
    /// Its center, as encoded.
    at: [f32; 2],
    /// What it shows.
    now: [f32; PATCH * PATCH],
    /// Mismatch if nothing had moved it.
    still: f32,
    /// Measured inverse depth.
    deep: f32,
    /// Mean brightness.
    tone: f32,
    /// True when the motion field proved this block is sharp static detail
    /// (menus, text, static walls) — never a moving hand.
    anchor: bool,
    /// Beyond [`HandConfig::reach_m`]: only if it is joined to the hand.
    far: bool,
}

/// What the picture says that the controller does not, for a whole hand: the game
/// draws it a little later or earlier, or smooths it. In pixels, as in [`HandMove`].
#[derive(Clone, Copy, Default)]
struct Slip {
    shift: [f32; 2],
    bend: [f32; 4],
}

impl Slip {
    /// Ways to change it.
    const WAYS: usize = 12;

    /// What it adds at `from` the grip, forwards in time.
    #[inline]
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

/// Bilinear sample at `[x, y]`, where pixel 0 is at 0. Clamped to the edge.
#[inline]
fn sample(plane: &Plane, [x, y]: [f32; 2]) -> f32 {
    let (data, width) = (plane.data(), plane.width());
    let last = [width - 1, plane.height() - 1].map(|n| n as f32);
    // In this order, a NaN becomes 0.
    let (x, y) = (x.max(0.0).min(last[0]), y.max(0.0).min(last[1]));
    let (x0, y0) = (x as usize, y as usize);
    let (tx, ty) = (x - x0 as f32, y - y0 as f32);
    let at = y0 * width + x0;
    let right = usize::from(x < last[0]);
    let below = if y < last[1] { width } else { 0 };
    let see = |i: usize| f32::from(data[i]);
    let top = see(at) + (see(at + right) - see(at)) * tx;
    let bottom = see(at + below) + (see(at + below + right) - see(at + below)) * tx;
    top + (bottom - top) * ty
}

/// Samples per side of what is compared of a block: it and half of its neighbors.
pub(crate) const PATCH: usize = 4;

/// Samples of a [`Plane`] in rows from `corner`, `right` apart, and `down` between rows.
fn patch(plane: &Plane, corner: [f32; 2], right: [f32; 2], down: [f32; 2]) -> [f32; PATCH * PATCH] {
    std::array::from_fn(|i| {
        let (x, y) = ((i % PATCH) as f32, (i / PATCH) as f32);
        sample(
            plane,
            std::array::from_fn(|c| corner[c] + x * right[c] + y * down[c]),
        )
    })
}

/// A place of the picture that changed, and where it comes from.
struct Spot {
    eye: usize,
    /// As encoded.
    at: [f32; 2],
    from_grip: [f32; 2],
    /// In the frame before and as encoded, if nothing moved it.
    still: [f32; 2],
    /// In the frame before, if the controller did.
    carried: [f32; 2],
}

/// A [`Spot`] in the pixels of one level.
struct Probe {
    from_grip: [f32; 2],
    carried: [f32; 2],
    now: f32,
    /// Difference if nothing moved it.
    still: f32,
}

/// Places of one level where slips are tried.
struct Trial<'a> {
    planes: &'a [Plane; 2],
    lens: Option<&'a LensTables>,
    /// Input pixels in one of these.
    scale: f32,
    eyes: [Vec<Probe>; 2],
    /// All that changed.
    change: f32,
}

impl<'a> Trial<'a> {
    fn new(scene: &'a Scene<'_>, level: usize, spots: &[Spot], skip: usize) -> Self {
        let scale = (2 << level) as f32;
        let [now, before] = [&scene.current.levels[level], &scene.previous.levels[level]];
        let pixel = |at: [f32; 2]| at.map(|c| c / scale - 0.5);
        let mut eyes = [Vec::new(), Vec::new()];
        let mut change = 1.0;
        for s in spots.iter().step_by(skip) {
            let now = sample(&now[s.eye], pixel(s.at));
            let still = (now - sample(&before[s.eye], pixel(s.still))).abs();
            change += still;
            // Nothing to gain where nothing changed.
            if still > 0.0 {
                eyes[s.eye].push(Probe {
                    from_grip: s.from_grip,
                    carried: s.carried,
                    now,
                    still,
                });
            }
        }
        Self {
            planes: before,
            lens: scene.lens.as_ref(),
            scale,
            eyes,
            change,
        }
    }

    /// Part of what changed that they explain if they slip like that.
    fn gain(&self, slip: Slip) -> f32 {
        let gain = match self.lens {
            None => self.explained(slip, |_, at| at),
            Some(lens) => {
                self.explained(slip, |eye, at| LensTables::look(&lens.to_encoded[eye], at))
            }
        };
        // In doubt, the controller is right.
        gain / self.change - 0.0015 * slip.size()
    }

    #[inline]
    fn explained(&self, slip: Slip, encoded: impl Fn(usize, [f32; 2]) -> [f32; 2]) -> f32 {
        let per_px = 1.0 / self.scale;
        let mut gain = 0.0;
        for (eye, probes) in self.eyes.iter().enumerate() {
            let plane = &self.planes[eye];
            for p in probes {
                let adds = slip.at(p.from_grip);
                let from = encoded(eye, [p.carried[0] - adds[0], p.carried[1] - adds[1]]);
                let was = sample(plane, from.map(|c| c * per_px - 0.5));
                gain += (p.still - (p.now - was).abs()).max(0.0);
            }
        }
        gain
    }
}

/// Places looked at for every slip tried: from afar and up close.
const COARSE: usize = 150;
const FINE: usize = 400;

/// The slip that explains most of what changed, and how much.
fn best_slip(scene: &Scene<'_>, spots: &[Spot], config: &HandConfig) -> (Slip, f32) {
    let few = |n: usize| (spots.len() / n) | 1;
    let trial = Trial::new(scene, LEVELS - 1, spots, few(COARSE));
    let mut tries: Vec<(Slip, f32)> = (0..9 * 9 * 7)
        .map(|i| {
            let part = |i: usize, n: usize| (i as f32 / n as f32 - 1.0) * config.search;
            let slip = Slip {
                shift: [part(i % 9, 4), part(i / 9 % 9, 4)],
                bend: [part(i / 81, 3) / HAND_PX, 0.0, 0.0, 0.0],
            };
            (slip, trial.gain(slip))
        })
        .collect();
    let mut step = config.search / 8.0;
    for (i, level) in (0..LEVELS).rev().enumerate() {
        // The next finger may look better from afar.
        tries.sort_by(|a, b| b.1.total_cmp(&a.1));
        tries.truncate(6 >> i.min(2));
        let trial = Trial::new(scene, level, spots, few(FINE));
        for (slip, gain) in &mut tries {
            *gain = trial.gain(*slip);
            for _ in 0..8 {
                let before = *gain;
                for way in 0..Slip::WAYS {
                    let next = slip.step(way, step);
                    let g = trial.gain(next);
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

/// What [`HandTracker::find`] looks at.
pub(crate) struct Scene<'a> {
    pub(crate) current: &'a HandPicture,
    pub(crate) previous: &'a HandPicture,
    lens: Option<LensTables>,
    then: [Eye; 2],
    pub(crate) now: [Eye; 2],
    /// If nothing moved.
    pub(crate) still: [Track; 2],
    /// Distance between the eyes, metres.
    pub(crate) ipd: f32,
    /// Input pixels per block.
    block: f32,
    /// Encoded pixels per input one.
    pub(crate) per_input: f32,
    pub(crate) shape: FieldShape,
}

/// A controller between the two frames.
struct Grip {
    /// In the frame before and in this one.
    poses: [Rigid; 2],
    /// Inverse depth now, seen from the head.
    inverse: f32,
    /// Where each eye sees it now.
    at: [[f32; 2]; 2],
    /// Pixels around it that the hand may cover, and what it carries.
    reach_px: f32,
    grow_px: f32,
}

/// What was found of one hand.
struct Found {
    slip: Slip,
    /// Where each eye saw in the frame before what is at the grip.
    was: [Option<[f32; 2]>; 2],
    arm: Arm,
    blocks: Vec<usize>,
}

impl<'a> Scene<'a> {
    pub(crate) fn new(frames: &HandFrames<'a>, shape: FieldShape) -> Option<Self> {
        let size = frames.current.size;
        if frames.previous.size != size || shape.eyes() != 2 {
            return None;
        }
        // The grid covers the eye in encoded pixels, one or two per input one.
        let across = usize::from(shape.grid_w()) * usize::from(shape.block_px());
        let per_input = (across / size[0]).max(1) as f32;
        let [then, now] = [0, 1].map(|frame: usize| {
            [0, 1].map(|eye| {
                let k = frames.intrinsics[eye].scaled_to(size[0], size[1]);
                Eye::new(k, frames.heads[frame], frames.ipd_m, eye)
            })
        });
        Some(Self {
            current: frames.current,
            previous: frames.previous,
            lens: frames.lens.as_ref().map(|lens| LensTables::new(lens, size)),
            still: [0, 1].map(|eye: usize| Track::new(&now[eye], &then[eye], |p| p)),
            then,
            now,
            ipd: frames.ipd_m,
            block: f32::from(shape.block_px()) / per_input,
            per_input,
            shape,
        })
    }

    /// Center of a block of the field, in encoded input pixels.
    pub(crate) fn center(&self, index: usize) -> [f32; 2] {
        let (gw, i) = (
            usize::from(self.shape.grid_w()),
            index % self.shape.blocks_per_eye(),
        );
        [i % gw, i / gw].map(|b| (b as f32 + 0.5) * self.block)
    }

    /// Undistorted pixel of an encoded one.
    pub(crate) fn linear(&self, eye: usize, at: [f32; 2]) -> [f32; 2] {
        match &self.lens {
            Some(lens) => LensTables::look(&lens.to_linear[eye], at),
            None => at,
        }
    }

    pub(crate) fn encoded(&self, eye: usize, at: [f32; 2]) -> [f32; 2] {
        match &self.lens {
            Some(lens) => LensTables::look(&lens.to_encoded[eye], at),
            None => at,
        }
    }

    /// What is around the encoded pixel `at` of the current frame.
    pub(crate) fn shown(&self, eye: usize, at: [f32; 2]) -> [f32; PATCH * PATCH] {
        let step = self.block / 2.0;
        let corner = at.map(|c| (c - 1.5 * step) / 2.0 - 0.5);
        let plane = &self.current.levels[0][eye];
        patch(plane, corner, [step / 2.0, 0.0], [0.0, step / 2.0])
    }

    /// Mean difference between what is `now` around the encoded pixel `at` and what
    /// the frame before showed where `source` says it was (undistorted, both).
    /// Infinite out of view.
    pub(crate) fn mismatch(
        &self,
        eye: usize,
        at: [f32; 2],
        now: &[f32; PATCH * PATCH],
        source: impl Fn([f32; 2]) -> Option<[f32; 2]>,
    ) -> f32 {
        let [w, h] = self.previous.size.map(|n| n as f32);
        let from = |x: f32, y: f32| {
            let from = source(self.linear(eye, [at[0] + x, at[1] + y]))?;
            Some(self.encoded(eye, from))
        };
        // Over a block it is as good as straight.
        let step = self.block / 2.0;
        let (Some(center), Some(right), Some(down)) =
            (from(0.0, 0.0), from(step, 0.0), from(0.0, step))
        else {
            return f32::INFINITY;
        };
        if !(0.0..=w).contains(&center[0]) || !(0.0..=h).contains(&center[1]) {
            return f32::INFINITY;
        }
        let [right, down] =
            [right, down].map(|to| [0, 1].map(|c: usize| (to[c] - center[c]) / 2.0));
        let corner = [0, 1].map(|c: usize| center[c] / 2.0 - 0.5 - 1.5 * (right[c] + down[c]));
        let was = patch(&self.previous.levels[0][eye], corner, right, down);
        let apart: f32 = now.iter().zip(&was).map(|(a, b)| (a - b).abs()).sum();
        apart / now.len() as f32
    }

    fn grip(&self, heads: &[Rigid; 2], poses: [Rigid; 2], config: &HandConfig) -> Option<Grip> {
        let (head, turn) = heads[1];
        let from_head = std::array::from_fn(|i| poses[1].0[i] - head[i]);
        let deep = -turn.conjugate().rotate(from_head)[2];
        if deep <= 0.08 {
            return None;
        }
        let k = self.now[0].k;
        let per_m = k.width as f32 / (k.tan_right - k.tan_left) / deep;
        Some(Grip {
            poses,
            inverse: 1.0 / deep,
            at: [self.now[0].see(poses[1].0)?, self.now[1].see(poses[1].0)?],
            reach_px: config.reach_m * per_m,
            grow_px: config.grow_m.max(config.reach_m) * per_m,
        })
    }

    /// Blocks of an eye near each grip, each with the nearest one.
    fn candidates(
        &self,
        eye: usize,
        grips: &[Option<Grip>; 2],
        depth: &DepthField,
        anchors: Option<&[bool]>,
    ) -> [Vec<Candidate>; 2] {
        let shape = self.shape;
        let gw = usize::from(shape.grid_w());
        let mut out = [Vec::new(), Vec::new()];
        if grips.iter().all(Option::is_none) {
            return out;
        }
        // Pixels may not be square.
        let k = self.now[0].k;
        let squash = (k.width as f32 / (k.tan_right - k.tan_left))
            / (k.height as f32 / (k.tan_up - k.tan_down));
        for i in 0..shape.blocks_per_eye() {
            let index = eye * shape.blocks_per_eye() + i;
            let at = [i % gw, i / gw].map(|b| (b as f32 + 0.5) * self.block);
            let seen = self.linear(eye, at);
            let nearest = (0..2)
                .filter_map(|h| {
                    let grip = grips[h].as_ref()?;
                    let [x, y] = grip.at[eye];
                    let away = (seen[0] - x).hypot((seen[1] - y) * squash);
                    // In metres, as far as the comparison goes.
                    (away <= grip.grow_px).then_some((h, away / grip.reach_px))
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            let Some((hand, away)) = nearest else {
                continue;
            };
            let now = self.shown(eye, at);
            let deep = depth.inverse()[index].max(0.01);
            let still = self.mismatch(eye, at, &now, |p| self.still[eye].at(p, deep));
            if still.is_finite() {
                let anchor = anchors.is_some_and(|a| a.get(index).copied().unwrap_or(false));
                out[hand].push(Candidate {
                    index,
                    eye,
                    at,
                    now,
                    still,
                    deep,
                    tone: now.iter().sum::<f32>() / now.len() as f32,
                    anchor,
                    far: away > 1.0,
                });
            }
        }
        out
    }

    /// The hand that `grip` holds among the `blocks` around it, if there is one.
    fn hand(
        &self,
        grip: &Grip,
        blocks: &[Candidate],
        mut arm: Arm,
        config: &HandConfig,
    ) -> Option<Found> {
        let [before, drawn] = grip.poses;
        let carried = [0, 1].map(|eye: usize| {
            Track::new(&self.now[eye], &self.then[eye], |p| {
                carry(arm.is, drawn, before, p)
            })
        });
        let from_grip = |eye: usize, at: [f32; 2]| {
            let [x, y] = grip.at[eye];
            [at[0] - x, at[1] - y]
        };
        // Two by two in every non-anchor block that changed.
        let mut spots = Vec::new();
        for b in blocks
            .iter()
            .filter(|b| !b.anchor && !b.far && b.still > config.grain)
        {
            for c in 0..4 {
                let at = [
                    b.at[0] + CORNER[c % 2] * self.block,
                    b.at[1] + CORNER[c / 2] * self.block,
                ];
                let seen = self.linear(b.eye, at);
                let still = self.still[b.eye].at(seen, b.deep);
                let carried = carried[b.eye].at(seen, grip.inverse);
                if let (Some(still), Some(carried)) = (still, carried) {
                    spots.push(Spot {
                        eye: b.eye,
                        at,
                        from_grip: from_grip(b.eye, seen),
                        still: self.encoded(b.eye, still),
                        carried,
                    });
                }
            }
        }
        if spots.len() < 32 {
            return None;
        }
        let (slip, gain) = best_slip(self, &spots, config);
        if gain < config.gain {
            return None;
        }
        // Verify the winning motion actually follows the controller rather than
        // letting `slip` cancel out controller motion to latch onto a static
        // menu or scene behind the hand (which has tiny depth/head mismatch).
        let (mut ctrl_energy, mut ctrl_dot_net) = (0.0_f32, 0.0_f32);
        for s in &spots {
            let still_lin = self.linear(s.eye, s.still);
            let v_ctrl = [s.carried[0] - still_lin[0], s.carried[1] - still_lin[1]];
            let v_slip = slip.at(s.from_grip);
            let v_net = [v_ctrl[0] - v_slip[0], v_ctrl[1] - v_slip[1]];
            ctrl_energy += v_ctrl[0] * v_ctrl[0] + v_ctrl[1] * v_ctrl[1];
            ctrl_dot_net += v_ctrl[0] * v_net[0] + v_ctrl[1] * v_net[1];
        }
        let mean_ctrl_sq = ctrl_energy / spots.len() as f32;
        if mean_ctrl_sq < MIN_CTRL_MOTION_PX * MIN_CTRL_MOTION_PX
            || ctrl_dot_net < MIN_CTRL_AGREEMENT * ctrl_energy
        {
            return None;
        }
        // For or against the hand, by what each block shows. Sharp static
        // anchors act as hard barriers so `agree` cannot flood-fill onto menus.
        let votes: Vec<(usize, f32, f32)> = blocks
            .iter()
            .map(|b| {
                if b.anchor {
                    return (b.index, -TELLING, b.tone);
                }
                let adds = slip.at(from_grip(b.eye, self.linear(b.eye, b.at)));
                let cost = self.mismatch(b.eye, b.at, &b.now, |p| {
                    let from = carried[b.eye].at(p, grip.inverse)?;
                    Some([from[0] - adds[0], from[1] - adds[1]])
                });
                let doubt = if b.far { FAR_DOUBT } else { 0.0 };
                let vote = if cost.is_finite() {
                    (b.still - cost - doubt).clamp(-TELLING, TELLING)
                } else {
                    0.0
                };
                (b.index, vote, b.tone)
            })
            .collect();
        let near: Vec<usize> = blocks.iter().filter(|b| !b.far).map(|b| b.index).collect();
        let mut blocks = agree(&votes, self.shape, config);
        if near.len() < votes.len() {
            blocks = joined(&blocks, &near, &votes, self.shape);
        }
        let was = [0, 1].map(|eye: usize| {
            let [x, y] = carried[eye].at(grip.at[eye], grip.inverse)?;
            Some([x - slip.shift[0], y - slip.shift[1]])
        });
        self.teach(&mut arm, grip, slip);
        Some(Found {
            slip,
            was,
            arm,
            blocks,
        })
    }

    /// What the arm should have said, at the corners of the hand.
    fn teach(&self, arm: &mut Arm, grip: &Grip, slip: Slip) {
        let ([before, drawn], said_by) = (grip.poses, arm.is);
        for corner in 0..8 {
            let eye = corner / 4;
            let from = [0, 1].map(|c| if corner >> c & 1 == 0 { -0.5 } else { 0.5 } * HAND_PX);
            let [x, y] = grip.at[eye];
            let point = self.now[eye].point([x + from[0], y + from[1]], grip.inverse);
            let then = &self.then[eye];
            let Some(said) = then.see(carry(said_by, drawn, before, point)) else {
                continue;
            };
            let off = slip.at(from).map(|c| -c / grip.inverse);
            let ahead = then.k.ray(said[0], said[1]);
            for axis in 0..2 {
                let mut next = said;
                next[axis] += 1.0;
                let per_px = then.k.ray(next[0], next[1])[axis] - ahead[axis];
                let mut unit = [0.0; 3];
                unit[axis] = per_px.signum();
                let unit = then.turn.rotate(unit);
                arm.learn(drawn, before, unit, off[axis] * per_px.abs());
            }
        }
        arm.settle();
    }
}

/// `work` for 0 and for 1 at the same time.
pub(crate) fn both<T: Send>(work: impl Fn(usize) -> T + Sync) -> [T; 2] {
    std::thread::scope(|scope| {
        let other = scope.spawn(|| work(1));
        let first = work(0);
        match other.join() {
            Ok(second) => [first, second],
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// How far behind the controllers the hands are drawn. Games read the controllers a
/// frame or two before they draw, and frames last more or less: whenever a hand
/// changes speed, the picture says which delay explains where it was.
#[derive(Clone, Debug)]
struct Lag {
    /// Index in [`LAGS_MS`]; anything else until the hands show it.
    known: Option<usize>,
    /// Squared pixels each one was off by, forgetting.
    off: [f32; LAGS_MS.len()],
}

const LAGS_MS: [f32; 9] = [0.0, 7.0, 14.0, 21.0, 28.0, 35.0, 42.0, 49.0, 56.0];

impl Lag {
    /// Chooses again after `off` pixels² each.
    fn learn(&mut self, off: [f32; LAGS_MS.len()], now_ms: f32) {
        for (sum, off) in self.off.iter_mut().zip(off) {
            // A wild one must not decide alone.
            *sum = 0.98 * *sum + off.min(400.0);
        }
        let near = |i: &usize| (LAGS_MS[*i] - now_ms).abs();
        let used = (0..LAGS_MS.len()).min_by(|a, b| near(a).total_cmp(&near(b)));
        let best = (0..LAGS_MS.len()).min_by(|&a, &b| self.off[a].total_cmp(&self.off[b]));
        if let (Some(used), Some(best)) = (used, best) {
            // Changing it is a small jump: only when it clearly pays.
            if self.off[best] < 0.85 * self.off[used] - 50.0 {
                self.known = Some(best);
            }
        }
    }
}

/// Finds the hands of a game, frame after frame, and learns how they follow the
/// controllers.
#[derive(Clone, Debug)]
pub struct HandTracker {
    config: HandConfig,
    arms: [Arm; 2],
    lag: Lag,
    panels: PanelMemory,
}

/// What is known of the panels from the fields before.
#[derive(Clone, Debug, Default)]
struct PanelMemory {
    /// How the ones of each eye moved last, and the blocks they had.
    last: [Vec<(Map, Vec<usize>)>; 2],
    /// How sure it is that each hand carries one (over 0) or not.
    holds: [f32; 2],
}

impl Default for HandTracker {
    fn default() -> Self {
        Self::new(HandConfig::default())
    }
}

impl PanelMemory {
    /// The panels, and which of the hands with those `poses`, `lag_ms` before each frame,
    /// carries them.
    fn find(
        &mut self,
        scene: &Scene<'_>,
        heads: &[Rigid; 2],
        field: &MotionField,
        depth: &DepthField,
        (poses, lag_ms): (&[Option<[Rigid; 2]>; 2], f32),
        config: &HandConfig,
    ) -> Option<HandField> {
        let shape = field.shape();
        let grips = [0, 1].map(|hand| scene.grip(heads, poses[hand]?, config));
        // Where the controllers would have taken what is near them.
        let carried = grips.each_ref().map(|grip| {
            let [before, drawn] = grip.as_ref()?.poses;
            Some([0, 1].map(|eye: usize| {
                Track::new(&scene.now[eye], &scene.then[eye], |p| {
                    carry([0.0; 4], drawn, before, p)
                })
            }))
        });
        let guesses = [0, 1].map(|eye: usize| {
            let mut out: Vec<Map> = Vec::new();
            for (grip, tracks) in grips.iter().zip(&carried) {
                let (Some(grip), Some(tracks)) = (grip, tracks) else {
                    continue;
                };
                let first = shape.index(eye, 0, 0);
                let pairs: Vec<_> = (first..first + shape.blocks_per_eye())
                    .step_by(5)
                    .filter_map(|index| {
                        let inverse = depth.inverse()[index];
                        let at = scene.linear(eye, scene.center(index));
                        let away = (at[0] - grip.at[eye][0]).hypot(at[1] - grip.at[eye][1]);
                        let near = away < 3.0 * grip.reach_px
                            && inverse > 0.5 * grip.inverse
                            && inverse < 2.0 * grip.inverse;
                        near.then(|| Some((at, tracks[eye].at(at, inverse)?)))?
                    })
                    .collect();
                out.extend(Map::fit(&pairs, false));
            }
            out
        });
        let found = panels::find(scene, field, depth, &self.last, &guesses);
        self.last = Default::default();
        let per_input = scene.per_input;
        let mut out = HandField {
            shape,
            owner: vec![0; shape.blocks()],
            moves: [None; 2],
            panels: [None; MOST_PANELS],
            lag_ms,
        };
        // How well each hand explains each panel, and how much there is to explain.
        let mut fits: Vec<[Option<[f32; 2]>; 2]> = Vec::new();
        for (slot, panel) in found.iter().enumerate().take(MOST_PANELS) {
            let eye = panel.eye;
            self.last[eye].push((panel.map, panel.blocks.clone()));
            let Some(plane) = panels::plane_of(scene, depth, &panel.blocks) else {
                fits.push([None; 2]);
                continue;
            };
            let k = &scene.now[eye].k;
            let step = panel.blocks.len() / 150 + 1;
            let places: Vec<_> = panel
                .blocks
                .iter()
                .step_by(step)
                .filter_map(|&index| {
                    let at = scene.linear(eye, scene.center(index));
                    let inverse = panels::inverse_at(k, scene.ipd, plane, eye, at);
                    Some((at, inverse, scene.still[eye].at(at, inverse)?))
                })
                .collect();
            let own: Vec<_> = places
                .iter()
                .map(|&(at, _, still)| {
                    let was = panel.map.at(at);
                    let to = [0, 1].map(|c: usize| at[c] + still[c] - was[c]);
                    (at.map(|c| c * per_input), to.map(|c| c * per_input))
                })
                .collect();
            let Some(own) = Map::fit(&own, true) else {
                fits.push([None; 2]);
                continue;
            };
            let going = PanelMove {
                own,
                plane,
                hand: 0,
                arm: [0.0; 4],
            };
            if !going.is_sane() {
                fits.push([None; 2]);
                continue;
            }
            fits.push([0, 1].map(|hand: usize| {
                let (grip, tracks) = (grips[hand].as_ref()?, carried[hand].as_ref()?);
                let nearest = places
                    .iter()
                    .map(|(at, ..)| (at[0] - grip.at[eye][0]).hypot(at[1] - grip.at[eye][1]))
                    .fold(f32::INFINITY, f32::min);
                if nearest > CARRIED_WITHIN * grip.reach_px {
                    return None;
                }
                let (mut own, mut hands, mut off) = (0.0, 0.0, 0.0);
                for &(at, inverse, still) in &places {
                    let (was, says) = (panel.map.at(at), tracks[eye].at(at, inverse)?);
                    let apart =
                        |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2);
                    own += apart(was, still);
                    hands += apart(says, still);
                    off += apart(was, says);
                }
                let mean = |sum: f32| (sum / places.len() as f32).sqrt() * per_input;
                Some([mean(off), mean(own).max(mean(hands))])
            }));
            for &index in &panel.blocks {
                out.owner[index] = PANELS + slot as u8;
            }
            out.panels[slot] = Some(going);
        }
        for hand in 0..2 {
            // The one it explains best in each eye.
            let best = [0, 1].map(|eye: usize| {
                (0..fits.len())
                    .filter(|&slot| found[slot].eye == eye)
                    .filter_map(|slot| Some((slot, fits[slot][hand]?)))
                    .min_by(|a, b| (a.1[0] / a.1[1]).total_cmp(&(b.1[0] / b.1[1])))
            });
            let says: Vec<f32> = best
                .iter()
                .flatten()
                .filter(|(_, [_, much])| *much > MIN_CTRL_MOTION_PX)
                .map(|(_, [off, much])| off / much)
                .collect();
            if !says.is_empty() {
                let ratio = says.iter().sum::<f32>() / says.len() as f32;
                let vote = ((0.7 - ratio) / 0.4).clamp(-1.0, 1.0);
                self.holds[hand] = (self.holds[hand] + 0.5 * vote).clamp(-1.0, 1.0);
            }
            if self.holds[hand] > 0.0 {
                for (slot, _) in best.into_iter().flatten() {
                    if let Some(panel) = out.panels[slot].as_mut().filter(|p| p.hand == 0) {
                        panel.hand = hand as u8 + 1;
                    }
                }
            }
        }
        out.owner.iter().any(|&o| o > 0).then_some(out)
    }
}

impl HandTracker {
    /// With other tunables.
    pub fn new(config: HandConfig) -> Self {
        Self {
            config,
            arms: Default::default(),
            lag: Lag {
                known: None,
                off: Default::default(),
            },
            panels: PanelMemory::default(),
        }
    }

    /// Milliseconds the hands are behind the controllers, as far as is known.
    pub fn lag_ms(&self) -> f32 {
        self.lag.known.map_or(self.config.lag_ms, |i| LAGS_MS[i])
    }

    /// Decides which blocks of the current frame were carried by a controller between
    /// two frames. `controller(hand, frame, lag_ms)` is its pose so long before the
    /// one with which the previous (0) or the current (1) frame was drawn. `None`
    /// when there is no hand to speak of.
    ///
    /// The depth measured on a hand is not to be trusted: bare skin has nothing to
    /// match, and the gaps between fingers take the depth of the fingers. The
    /// controller knows better.
    ///
    /// A hand is one piece: how it hangs and how far it was from where the controller
    /// says are the same for all of it, the ones that explain most of the
    /// picture. Deciding block by block would twist the fingers.
    pub fn find(
        &mut self,
        frames: &HandFrames<'_>,
        depth: &DepthField,
        controller: &dyn Fn(usize, usize, f32) -> Option<Rigid>,
    ) -> Option<HandField> {
        self.find_with_anchors(frames, depth, None, controller)
    }

    /// The panels that move in `field` and which hand carries them, then the hands in the
    /// rest. `anchors` as in [`Self::find_with_anchors`].
    pub fn find_with_panels(
        &mut self,
        frames: &HandFrames<'_>,
        field: &MotionField,
        depth: &DepthField,
        anchors: &[bool],
        controller: &dyn Fn(usize, usize, f32) -> Option<Rigid>,
    ) -> Option<HandField> {
        let lag_ms = self.lag_ms();
        let poses =
            [0, 1].map(|hand| Some([controller(hand, 0, lag_ms)?, controller(hand, 1, lag_ms)?]));
        let scene = Scene::new(frames, depth.shape())?;
        let heads = &frames.heads;
        // Each knows nothing of the other, and there is little time.
        let mut memory = std::mem::take(&mut self.panels);
        let config = self.config;
        let (found, panels) = std::thread::scope(|scope| {
            let panels =
                scope.spawn(|| memory.find(&scene, heads, field, depth, (&poses, lag_ms), &config));
            let found = self.find_with_anchors(frames, depth, Some(anchors), controller);
            (found, panels.join().expect("panel search"))
        });
        self.panels = memory;
        let Some(mut panels) = panels else {
            return found;
        };
        let Some(mut found) = found else {
            return Some(panels);
        };
        // A hand with its sleeve looks like a small panel too, but the hand knows better
        // how it goes on. A big one is a menu, and a hand never takes a piece of it.
        let mut blocks = [[0usize; 2]; MOST_PANELS];
        for (&panel, &hand) in panels.owner.iter().zip(&found.owner) {
            if let Some(slot) = panel.checked_sub(PANELS) {
                blocks[usize::from(slot)][0] += 1;
                blocks[usize::from(slot)][1] += usize::from(hand > 0);
            }
        }
        for (slot, [all, of_hands]) in blocks.into_iter().enumerate() {
            let share = all as f32 / panels.shape.blocks_per_eye() as f32;
            let held = panels.panels[slot].is_some_and(|p| p.hand > 0);
            let small = share < SURELY_PANEL[usize::from(!held)];
            if small && of_hands * 3 > all {
                panels.drop_panel(slot);
            }
        }
        found.panels = panels.panels;
        for (owner, &panel) in found.owner.iter_mut().zip(&panels.owner) {
            if panel > 0 {
                *owner = panel;
            }
        }
        Some(found)
    }

    /// Like [`Self::find`], additionally accepting a per-block static-anchor
    /// mask (`crate::anchor_mask` on `depth.shape()`) so sharp static UI menus
    /// and text blocks are excluded from hand search and act as barriers in
    /// region growing.
    pub fn find_with_anchors(
        &mut self,
        frames: &HandFrames<'_>,
        depth: &DepthField,
        anchors: Option<&[bool]>,
        controller: &dyn Fn(usize, usize, f32) -> Option<Rigid>,
    ) -> Option<HandField> {
        let anchors = anchors.filter(|a| a.len() == depth.shape().blocks());
        // Blocks of 16 px see too little of a hand each: with 32 it is found better
        // (0.4 dB) and in half the time.
        let shape = depth.shape();
        let (w, h) = (shape.grid_w().div_ceil(2), shape.grid_h().div_ceil(2));
        let wide = FieldShape::new(shape.eyes(), w, h, 32, shape.quant());
        match wide {
            Ok(wide) if shape.block_px() == 16 => {
                let depth = WireDepth::new(depth, wide).field();
                let coarse_anchors = anchors.map(|a| coarsen_anchors(a, shape, wide));
                let mut found = self
                    .find_in(frames, &depth, coarse_anchors.as_deref(), controller)?
                    .on(shape);
                if let Some(fine_anchors) = anchors {
                    let carried = found.carried_anchors(fine_anchors);
                    let anchors = fine_anchors.iter().zip(carried);
                    for (owner, (&is_anchor, carried)) in found.owner.iter_mut().zip(anchors) {
                        if is_anchor && !carried {
                            *owner = 0;
                        }
                    }
                    if !found.owner.iter().any(|&o| o > 0) {
                        return None;
                    }
                }
                Some(found)
            }
            _ => self.find_in(frames, depth, anchors, controller),
        }
    }

    fn find_in(
        &mut self,
        frames: &HandFrames<'_>,
        depth: &DepthField,
        anchors: Option<&[bool]>,
        controller: &dyn Fn(usize, usize, f32) -> Option<Rigid>,
    ) -> Option<HandField> {
        let shape = depth.shape();
        let scene = Scene::new(frames, shape)?;
        let per_input = scene.per_input;
        let config = &self.config;
        let lag_ms = self.lag_ms();
        let poses = |hand: usize, lag_ms: f32| {
            Some([controller(hand, 0, lag_ms)?, controller(hand, 1, lag_ms)?])
        };
        let grips = [0, 1].map(|hand| scene.grip(&frames.heads, poses(hand, lag_ms)?, config));
        // An eye each, then a hand each.
        let [mut around, others] = both(|eye| scene.candidates(eye, &grips, depth, anchors));
        for (blocks, others) in around.iter_mut().zip(others) {
            blocks.extend(others);
        }
        let found = both(|hand| {
            scene.hand(
                grips[hand].as_ref()?,
                &around[hand],
                self.arms[hand],
                config,
            )
        });

        let mut out = HandField {
            shape,
            owner: vec![0; shape.blocks()],
            moves: [None; 2],
            panels: [None; MOST_PANELS],
            lag_ms,
        };
        for (hand, found) in found.into_iter().enumerate() {
            let (Some(found), Some(grip)) = (found, &grips[hand]) else {
                continue;
            };
            for index in found.blocks {
                out.owner[index] = hand as u8 + 1;
            }
            let arm = self.arms[hand].is;
            let off = LAGS_MS.map(|lag_ms| {
                let [before, drawn] = poses(hand, lag_ms)?;
                let off = [0, 1].map(|eye: usize| {
                    let at = scene.now[eye].point(grip.at[eye], grip.inverse);
                    let says = scene.then[eye].see(carry(arm, drawn, before, at))?;
                    let was = found.was[eye]?;
                    Some((says[0] - was[0]).powi(2) + (says[1] - was[1]).powi(2))
                });
                Some(off[0]? + off[1]?)
            });
            if off.iter().all(Option::is_some) {
                self.lag.learn(off.map(Option::unwrap_or_default), lag_ms);
            }
            out.moves[hand] = Some(HandMove {
                inverse: grip.inverse,
                arm,
                shift: found.slip.shift.map(|c| c * per_input),
                bend: found.slip.bend,
                grips: grip.at.map(|at| at.map(|c| c * per_input)),
            });
            self.arms[hand] = found.arm;
        }
        out.owner.iter().any(|&o| o > 0).then_some(out)
    }
}

/// Blocks that go with the hand, from `(index, vote, tone)` in field order. A finger
/// may look like the one next to it and skin looks the same wherever it goes, so what
/// a block shows spreads to the ones around it that are as bright: every block ends
/// up with the mean of its own vote and theirs, each as heavy as it is telling.
fn agree(votes: &[(usize, f32, f32)], shape: FieldShape, config: &HandConfig) -> Vec<usize> {
    let gw = usize::from(shape.grid_w());
    let gh = usize::from(shape.grid_h());
    let mut place = vec![usize::MAX; shape.blocks()];
    for (i, &(index, ..)) in votes.iter().enumerate() {
        place[index] = i;
    }
    // Nobody: weighs nothing.
    let nobody = votes.len();
    // Who each one listens to and how much, its own vote and one over the total.
    type Listener = ([(usize, f32); 4], f32, f32);
    let blocks: Vec<Listener> = votes
        .iter()
        .map(|&(index, vote, tone)| {
            let i = index % shape.blocks_per_eye();
            let (bx, by) = (i % gw, i / gw);
            let around = [
                (bx > 0).then(|| index - 1),
                (bx + 1 < gw).then(|| index + 1),
                (by > 0).then(|| index - gw),
                (by + 1 < gh).then(|| index + gw),
            ];
            // In doubt, it is not the hand.
            let mut weight = vote.abs() + DOUBT;
            let around = around.map(|other| {
                let Some(other) = other.map(|o| place[o]).filter(|&o| o < nobody) else {
                    return (nobody, 0.0);
                };
                let apart = (votes[other].2 - tone) / ALIKE;
                let w = config.cling * (-apart * apart).exp();
                weight += w;
                (other, w)
            });
            (around, vote - DOUBT, 1.0 / weight)
        })
        .collect();
    let mut mind = vec![0f32; nobody + 1];
    let mut listen = |i: usize| {
        let (around, own, share) = &blocks[i];
        let theirs: f32 = around.iter().map(|&(other, w)| w * mind[other]).sum();
        mind[i] = (own + theirs) * share;
    };
    // Back and forth, so that it reaches the whole hand in a few rounds.
    for _ in 0..config.rounds {
        (0..nobody).for_each(&mut listen);
        (0..nobody).rev().for_each(&mut listen);
    }
    let on_hand = |(i, &(index, ..)): (usize, &(usize, f32, f32))| (mind[i] > 0.0).then_some(index);
    votes.iter().enumerate().filter_map(on_hand).collect()
}

/// The blocks beside `index` in its eye.
fn neighbors(index: usize, shape: FieldShape) -> [Option<usize>; 4] {
    let (gw, per_eye) = (usize::from(shape.grid_w()), shape.blocks_per_eye());
    let i = index % per_eye;
    [
        (!i.is_multiple_of(gw)).then(|| index - 1),
        (i % gw + 1 < gw).then(|| index + 1),
        (i >= gw).then(|| index - gw),
        (i + gw < per_eye).then(|| index + gw),
    ]
}

/// The part of `blocks` joined to some of the ones `near` the grip, without the
/// holes inside it, or on its edge if they do not clearly stay behind: they are what has nothing to
/// match, like the background of a menu. In field order.
fn joined(
    blocks: &[usize],
    near: &[usize],
    votes: &[(usize, f32, f32)],
    shape: FieldShape,
) -> Vec<usize> {
    let around = |index: usize| neighbors(index, shape);
    let mut owned = vec![false; shape.blocks()];
    blocks.iter().for_each(|&b| owned[b] = true);
    let mut out = vec![false; shape.blocks()];
    let mut next: Vec<usize> = near.iter().copied().filter(|&b| owned[b]).collect();
    next.iter().for_each(|&b| out[b] = true);
    while let Some(index) = next.pop() {
        for other in around(index).into_iter().flatten() {
            if owned[other] && !out[other] {
                out[other] = true;
                next.push(other);
            }
        }
    }
    for _ in 0..3 {
        let holes: Vec<usize> = votes
            .iter()
            .filter(|(index, vote, _)| {
                let held = around(*index).into_iter().flatten().filter(|&o| out[o]);
                !out[*index] && held.count() >= if *vote > -STAYS { 3 } else { 4 }
            })
            .map(|(index, ..)| *index)
            .collect();
        if holes.is_empty() {
            break;
        }
        holes.iter().for_each(|&b| out[b] = true);
    }
    // A finger may end just past the last block that is sure.
    let rim: Vec<usize> = votes
        .iter()
        .filter(|(index, vote, _)| {
            !out[*index]
                && *vote > -SILENT
                && neighbors(*index, shape)
                    .into_iter()
                    .flatten()
                    .any(|o| out[o])
        })
        .map(|(index, ..)| *index)
        .collect();
    rim.iter().for_each(|&b| out[b] = true);
    (0..out.len()).filter(|&b| out[b]).collect()
}

/// A block with a vote over minus this says nothing against the hand.
const SILENT: f32 = 0.5;
/// What a block beyond the hand must explain on top, in grey levels.
const FAR_DOUBT: f32 = 4.0;
/// A block with a vote under this clearly stays where it is, in grey levels.
const STAYS: f32 = 3.0;
/// Weight of a block that says nothing, in grey levels.
const DOUBT: f32 = 1.0;
/// Most a block can say, for or against.
const TELLING: f32 = 20.0;
/// Blocks this different in brightness hardly listen to each other.
const ALIKE: f32 = 15.0;
/// Minimum RMS pixel motion the controller must induce across changed spots
/// before `HandTracker` accepts a hand match.
const MIN_CTRL_MOTION_PX: f32 = 1.5;
/// Share of the view of a panel too big to be a hand and its sleeve: one that a hand
/// carries, and one that seems to go alone.
const SURELY_PANEL: [f32; 2] = [0.06, 0.22];
/// A panel this near a grip may be carried by it, in reaches of the hand.
const CARRIED_WITHIN: f32 = 2.0;
/// Minimum directional agreement `dot(v_ctrl, v_net) / |v_ctrl|^2` required so
/// `Slip` cannot cancel out controller motion to latch onto a static menu.
const MIN_CTRL_AGREEMENT: f32 = 0.35;
/// Maximum believable controller step in one SSW interval (metres and radians)
/// before treating it as a tracking jump/teleport.
const MAX_HAND_STEP_M: f32 = 0.35;
const MAX_HAND_STEP_RAD: f32 = 0.785; // ~45 deg

/// Coarsens a 16-px anchor mask to a 32-px grid: a coarse block is an anchor
/// when at least half of its sub-blocks are sharp static anchors.
fn coarsen_anchors(fine: &[bool], from: FieldShape, to: FieldShape) -> Vec<bool> {
    let (fw, fh) = (usize::from(from.grid_w()), usize::from(from.grid_h()));
    let (tw, th) = (usize::from(to.grid_w()), usize::from(to.grid_h()));
    let mut out = vec![false; to.blocks()];
    for eye in 0..usize::from(to.eyes()) {
        for ty in 0..th {
            for tx in 0..tw {
                let mut total = 0usize;
                let mut anchored = 0usize;
                for dy in 0..2 {
                    let fy = ty * 2 + dy;
                    if fy >= fh {
                        continue;
                    }
                    for dx in 0..2 {
                        let fx = tx * 2 + dx;
                        if fx >= fw {
                            continue;
                        }
                        total += 1;
                        if fine[from.index(eye, fx, fy)] {
                            anchored += 1;
                        }
                    }
                }
                if total > 0 && anchored * 2 >= total {
                    out[to.index(eye, tx, ty)] = true;
                }
            }
        }
    }
    out
}

/// Most anchors together that may be part of a hand; menus have many more.
const FEW_ANCHORS: usize = 8;

/// Which `anchors` are in groups of up to [`FEW_ANCHORS`] with at least three of
/// every four blocks around `like` wanted.
fn few_together(anchors: &[bool], shape: FieldShape, like: impl Fn(usize) -> bool) -> Vec<bool> {
    let mut seen = vec![false; anchors.len()];
    let mut out = vec![false; anchors.len()];
    for first in 0..anchors.len() {
        if !anchors[first] || seen[first] {
            continue;
        }
        seen[first] = true;
        let mut group = vec![first];
        let (mut next, mut wanted, mut around) = (0, 0, 0);
        while let Some(&index) = group.get(next) {
            next += 1;
            for other in neighbors(index, shape).into_iter().flatten() {
                if !anchors[other] {
                    around += 1;
                    wanted += usize::from(like(other));
                } else if !seen[other] {
                    seen[other] = true;
                    group.push(other);
                }
            }
        }
        if group.len() <= FEW_ANCHORS && wanted * 4 >= around * 3 {
            group.iter().for_each(|&index| out[index] = true);
        }
    }
    out
}

/// Rejects impossible controller tracking jumps/teleports between `first` and `now`.
fn hand_step_sane(first: Rigid, now: Rigid) -> bool {
    let d = std::array::from_fn::<f32, 3, _>(|i| now.0[i] - first.0[i]);
    let dist_sq = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
    if !dist_sq.is_finite() || dist_sq > MAX_HAND_STEP_M * MAX_HAND_STEP_M {
        return false;
    }
    let dot: f32 = first
        .1
         .0
        .iter()
        .zip(&now.1 .0)
        .map(|(a, b)| a * b)
        .sum::<f32>()
        .abs()
        .min(1.0);
    let angle = 2.0 * dot.acos();
    angle.is_finite() && angle <= MAX_HAND_STEP_RAD
}

impl HandField {
    /// Grid of the field.
    pub const fn shape(&self) -> FieldShape {
        self.shape
    }

    /// Whose every block is, in field order: 0 for none, or the hand plus one.
    pub fn owner(&self) -> &[u8] {
        &self.owner
    }

    /// How each hand goes on.
    pub const fn moves(&self) -> &[Option<HandMove>; 2] {
        &self.moves
    }

    /// Milliseconds the hands are behind the controllers.
    pub const fn lag_ms(&self) -> f32 {
        self.lag_ms
    }

    fn drop_panel(&mut self, slot: usize) {
        self.panels[slot] = None;
        for owner in &mut self.owner {
            if *owner == PANELS + slot as u8 {
                *owner = 0;
            }
        }
    }

    /// The `anchors` that go with a hand even so: a few alone in the middle of one,
    /// whose skin happened to match in place. Left behind they cut the fingers.
    pub fn carried_anchors(&self, anchors: &[bool]) -> Vec<bool> {
        if anchors.len() != self.owner.len() {
            return vec![false; anchors.len()];
        }
        let mut carried = few_together(anchors, self.shape, |i| self.owner[i] > 0);
        for (carried, &owner) in carried.iter_mut().zip(&self.owner) {
            *carried = owner >= PANELS || *carried && owner > 0;
        }
        carried
    }

    /// Puts the hands and the panels where they are in a measured `depth`.
    pub fn place(&self, depth: &mut DepthField, intrinsics: &[EyeIntrinsics; 2], ipd_m: f32) {
        if depth.shape() != self.shape {
            return;
        }
        for index in 0..self.owner.len() {
            if let Some(inverse) = self.inverse_of(index, intrinsics, ipd_m, None) {
                depth.put(index, inverse);
            }
        }
    }

    /// Calls `put(block, vector)` for every block of a hand or a panel, in field order.
    /// The vectors are encoded pixels per interval, and `ratio` times each one puts
    /// the hands where the controllers went. Nothing for a hand without poses.
    ///
    /// `intrinsics` are at the encoded resolution, `head` is where the frame on
    /// screen was drawn from, and `hands` are the poses its hands were drawn with
    /// ([`Self::lag_ms`] before its render time) and those as much later as the
    /// frame has been on screen: where a frame drawn for this refresh would have
    /// them. At its first refresh both are the same and nothing moves.
    pub fn steer(
        &self,
        intrinsics: &[EyeIntrinsics; 2],
        head: (Rigid, f32),
        hands: &[Option<[Rigid; 2]>; 2],
        ratio: f32,
        lens: Option<EyeLens<'_>>,
        mut put: impl FnMut(usize, [f32; 2]),
    ) {
        if ratio.is_nan() || ratio <= 0.0 {
            return;
        }
        self.displace(intrinsics, head, hands, ratio, lens, |index, by| {
            put(index, by.map(|c| c / ratio));
        });
    }

    /// Direct displacement `to - at` in encoded pixels for each block of a hand or a
    /// panel, without dividing by `ratio`. Used by Reflex-2 Unified Late-Warp on real
    /// frames (`ratio = 0`) where `slip_ratio = 0.0` so only measured
    /// controller motion is applied with zero blind slip extrapolation.
    pub fn steer_direct(
        &self,
        intrinsics: &[EyeIntrinsics; 2],
        head: (Rigid, f32),
        hands: &[Option<[Rigid; 2]>; 2],
        slip_ratio: f32,
        lens: Option<EyeLens<'_>>,
        put: impl FnMut(usize, [f32; 2]),
    ) {
        self.displace(intrinsics, head, hands, slip_ratio.max(0.0), lens, put);
    }

    fn displace(
        &self,
        intrinsics: &[EyeIntrinsics; 2],
        (head, ipd_m): (Rigid, f32),
        hands: &[Option<[Rigid; 2]>; 2],
        ratio: f32,
        lens: Option<EyeLens<'_>>,
        mut put: impl FnMut(usize, [f32; 2]),
    ) {
        let shape = self.shape;
        let gw = usize::from(shape.grid_w());
        let block = f32::from(shape.block_px());
        let eyes = [0, 1].map(|eye| Eye::new(intrinsics[eye], head, ipd_m, eye));
        let along = |hand: usize, arm: [f32; 4]| {
            let [first, now] = hands[hand]?;
            hand_step_sane(first, now).then(|| {
                [0, 1].map(|eye: usize| {
                    Track::new(&eyes[eye], &eyes[eye], |p| carry(arm, first, now, p))
                })
            })
        };
        let tracks = [0, 1].map(|hand: usize| {
            let going = self.moves[hand]?;
            Some((going, along(hand, going.arm)?))
        });
        let carried = self.panels.map(|panel| {
            let panel = panel?;
            let tracks = usize::from(panel.hand)
                .checked_sub(1)
                .and_then(|hand| along(hand, panel.arm));
            Some((panel, tracks))
        });
        let warped = |warp: &dyn Fn(usize, [f32; 2]) -> [f32; 2], eye: usize, at: [f32; 2]| {
            let k = &intrinsics[eye];
            let [w, h] = [k.width as f32, k.height as f32];
            let [x, y] = warp(eye, [at[0] / w, at[1] / h]);
            [x * w, y * h]
        };
        for (index, &owner) in self.owner.iter().enumerate() {
            let (eye, i) = (
                index / shape.blocks_per_eye(),
                index % shape.blocks_per_eye(),
            );
            let at = [i % gw, i / gw].map(|b| (b as f32 + 0.5) * block);
            let seen = || lens.map_or(at, |lens| warped(lens.to_linear, eye, at));
            let to = if owner == 0 {
                None
            } else if owner >= PANELS {
                let Some((panel, tracks)) = &carried[usize::from(owner - PANELS)] else {
                    continue;
                };
                let seen = seen();
                match tracks {
                    Some(tracks) => {
                        let k = &eyes[eye].k;
                        let inverse = panels::inverse_at(k, ipd_m, panel.plane, eye, seen);
                        tracks[eye].at(seen, inverse)
                    }
                    None => {
                        let to = panel.own.at(seen);
                        Some([0, 1].map(|c: usize| seen[c] + ratio * (to[c] - seen[c])))
                    }
                }
            } else {
                let Some((going, tracks)) = &tracks[usize::from(owner - 1)] else {
                    continue;
                };
                let seen = seen();
                let slip = Slip {
                    shift: going.shift,
                    bend: going.bend,
                };
                let grip = going.grips[eye];
                let adds = slip.at([seen[0] - grip[0], seen[1] - grip[1]]);
                tracks[eye]
                    .at(seen, going.inverse)
                    .map(|to| [to[0] + ratio * adds[0], to[1] + ratio * adds[1]])
            };
            let Some(to) = to else {
                continue;
            };
            let to = lens.map_or(to, |lens| warped(lens.to_encoded, eye, to));
            put(index, [to[0] - at[0], to[1] - at[1]]);
        }
    }

    /// Inverse depth of block `index` if it is of a hand or a panel; `intrinsics` as in
    /// [`Self::steer`].
    pub fn inverse_of(
        &self,
        index: usize,
        intrinsics: &[EyeIntrinsics; 2],
        ipd_m: f32,
        lens: Option<EyeLens<'_>>,
    ) -> Option<f32> {
        let owner = self.owner[index];
        if owner < PANELS {
            return Some(self.moves[usize::from(owner.checked_sub(1)?)]?.inverse);
        }
        let panel = self.panels[usize::from(owner - PANELS)]?;
        let shape = self.shape;
        let gw = usize::from(shape.grid_w());
        let (eye, i) = (
            index / shape.blocks_per_eye(),
            index % shape.blocks_per_eye(),
        );
        let at = [i % gw, i / gw].map(|b| (b as f32 + 0.5) * f32::from(shape.block_px()));
        let k = &intrinsics[eye];
        let [w, h] = [k.width as f32, k.height as f32];
        let seen = lens.map_or(at, |lens| {
            let [x, y] = (lens.to_linear)(eye, [at[0] / w, at[1] / h]);
            [x * w, y * h]
        });
        Some(panels::inverse_at(k, ipd_m, panel.plane, eye, seen))
    }

    /// The vectors of `field` with the hands steered ([`Self::steer`]), in field order.
    pub fn steered(
        &self,
        field: &MotionField,
        intrinsics: &[EyeIntrinsics; 2],
        head: (Rigid, f32),
        hands: &[Option<[Rigid; 2]>; 2],
        ratio: f32,
    ) -> Steered {
        let shape = field.shape();
        let gw = usize::from(shape.grid_w());
        let vectors = (0..shape.blocks())
            .map(|index| {
                let (eye, i) = (
                    index / shape.blocks_per_eye(),
                    index % shape.blocks_per_eye(),
                );
                field.effective_px(eye, i % gw, i / gw)
            })
            .collect();
        let mut out = Steered {
            vectors,
            front: vec![false; shape.blocks()],
        };
        if shape == self.shape {
            let free = self.free(field);
            self.steer(intrinsics, head, hands, ratio, None, |index, vector| {
                if free[index] {
                    (out.vectors[index], out.front[index]) = (vector, true);
                }
            });
        }
        out
    }

    /// Everything still but the hands, whole displacements ([`Self::steer_direct`]).
    pub fn steered_alone(
        &self,
        field: &MotionField,
        intrinsics: &[EyeIntrinsics; 2],
        head: (Rigid, f32),
        hands: &[Option<[Rigid; 2]>; 2],
    ) -> Steered {
        let blocks = field.shape().blocks();
        let mut out = Steered {
            vectors: vec![[0.0; 2]; blocks],
            front: vec![false; blocks],
        };
        if field.shape() == self.shape {
            let free = self.free(field);
            self.steer_direct(intrinsics, head, hands, 0.0, None, |index, vector| {
                if free[index] {
                    (out.vectors[index], out.front[index]) = (vector, true);
                }
            });
        }
        out
    }

    /// Blocks of `field` that nothing keeps in place.
    fn free(&self, field: &MotionField) -> Vec<bool> {
        let anchors = anchor_mask(field);
        let carried = self.carried_anchors(&anchors);
        let both = anchors.iter().zip(carried);
        both.map(|(anchor, carried)| !anchor || carried).collect()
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
                let p = eye.point([x as f32 + 0.5, y as f32 + 0.5], 1.0 / 0.4);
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

    fn found(images: [Rigid; 2], controller: [Rigid; 2]) -> Option<HandField> {
        let [previous, current] =
            images.map(|hand| HandPicture::new(draw(hand).each_ref().map(Plane::view)));
        let frames = HandFrames {
            previous: &previous,
            current: &current,
            intrinsics: [eye_k(); 2],
            heads: [HEAD; 2],
            ipd_m: IPD,
            lens: None,
        };
        let depth = DepthField::from_parts(shape(), vec![0.1; shape().blocks()]).unwrap();
        let controller = |hand, frame: usize, _| (hand == 1).then_some(controller[frame]);
        HandTracker::default().find(&frames, &depth, &controller)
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
        let paths = [None, Some(path)];
        let steered = field.steered(&zero, &[eye_k(); 2], (HEAD, IPD), &paths, 0.5);
        let at = [index % 40, index / 40].map(|b| (b as f32 + 0.5) * 8.0);
        let eye = Eye::new(eye_k(), HEAD, IPD, 0);
        let point = eye.point(at, 1.0 / 0.4);
        let truth = eye.see(carry([0.0; 4], path[0], path[1], point)).unwrap();
        let [dx, dy] = steered.vectors[index];
        (at[0] + 0.5 * dx - truth[0]).hypot(at[1] + 0.5 * dy - truth[1])
    }

    #[test]
    fn a_fast_hand_goes_whole_and_brakes_with_the_controller() {
        // 40 px and 17° between two frames, far more than its fingers are apart.
        let path = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.02, 0.3)];
        let field = found(path, path).unwrap();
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
        let field = found(drawn, controller).unwrap();
        let [hand, _] = blocks_of(drawn[1]);
        assert!(part(&field, &hand) > 0.95);
        // It moved 24 px and the controller 28: the rest is −4, as seen at half size.
        let going = field.moves()[1].unwrap();
        let slip = Slip {
            shift: going.shift,
            bend: going.bend,
        };
        // In the middle of the hand.
        let [x, y] = slip.at([0.0, -20.0]);
        assert!((x + 4.0).abs() < 1.5 && y.abs() < 1.5, "{x} {y}");
    }

    #[test]
    fn a_hand_that_ignores_the_controller_stays() {
        let still = pose(0.0, 0.0, 0.0);
        let controller = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.0, 0.2)];
        assert_eq!(found([still; 2], controller), None);
    }

    /// Grey of a menu at `u, v`: dark, with some words.
    fn menu(u: f32, v: f32) -> u8 {
        let [a, b] = [u, v].map(|c| (c * 30.0).floor() as i32);
        match (a.wrapping_mul(73_856_093) ^ b.wrapping_mul(19_349_663)).rem_euclid(11) {
            0..3 => 170,
            3 => 90,
            _ => 25,
        }
    }

    /// Where the ray of a pixel meets a menu of 40 × 50 cm that hangs from `hand`,
    /// as `(u, v, inverse depth)`.
    fn on_menu(index: usize, hand: Rigid, at: [f32; 2]) -> Option<[f32; 3]> {
        let eye = Eye::new(eye_k(), HEAD, IPD, index);
        let ([near, far], back) = (
            [1.0, 0.5].map(|inverse| eye.point(at, inverse)),
            hand.1.conjugate(),
        );
        let [a, b] = [near, far].map(|p| back.rotate(std::array::from_fn(|i| p[i] - hand.0[i])));
        // Its plane is z = 0 of the hand; 1 m and 2 m away along the ray.
        let t = a[2] / (a[2] - b[2]);
        let [u, v] = [0, 1].map(|c: usize| a[c] + (b[c] - a[c]) * t);
        let shown = 1.0 + t > 0.0 && (-0.2..0.2).contains(&u) && (0.0..0.5).contains(&v);
        shown.then_some([u, v, 1.0 / (1.0 + t)])
    }

    /// The panels of two frames with a menu at `menus` and the right controller where
    /// `controller` says; the last ones were `off` pixels another way.
    fn panels_of(menus: [Rigid; 2], controller: Option<[Rigid; 2]>, off: f32) -> Option<HandField> {
        let [previous, current] = menus.map(|hand| {
            let eyes = [0, 1].map(|index| {
                Plane::from_fn(SIDE, SIDE, |x, y| {
                    on_menu(index, hand, [x as f32 + 0.5, y as f32 + 0.5])
                        .map_or((60 + (x / 5 * 7 + y / 5 * 13) % 5 * 8) as u8, |[u, v, _]| {
                            menu(u, v)
                        })
                })
                .unwrap()
            });
            HandPicture::new(eyes.each_ref().map(Plane::view))
        });
        let frames = HandFrames {
            previous: &previous,
            current: &current,
            intrinsics: [eye_k(); 2],
            heads: [HEAD; 2],
            ipd_m: IPD,
            lens: None,
        };
        let inverse = (0..shape().blocks())
            .map(|i| on_menu(i / 1600, menus[1], center(i)).map_or(0.1, |[.., inverse]| inverse))
            .collect();
        let depth = DepthField::from_parts(shape(), inverse).unwrap();
        let zero = MotionField::zeroed(shape());
        // As if it had been moving so already.
        let last = [0, 1].map(|index| {
            let pairs: Vec<_> = (0..1600)
                .filter_map(|i| Some((center(i), menu_was(index, menus, center(i))?)))
                .map(|(at, [x, y])| (at, [x + off, y - 0.7 * off]))
                .collect();
            let map = Map::fit(&pairs, false).unwrap();
            let on = |i: &usize| on_menu(index, menus[0], center(*i)).is_some();
            let blocks = (0..1600).filter(on).map(|i| index * 1600 + i).collect();
            vec![(map, blocks)]
        });
        let mut memory = PanelMemory {
            last,
            ..Default::default()
        };
        let config = HandConfig::default();
        let scene = Scene::new(&frames, shape()).unwrap();
        memory.find(
            &scene,
            &frames.heads,
            &zero,
            &depth,
            (&[None, controller], 14.0),
            &config,
        )
    }

    fn center(i: usize) -> [f32; 2] {
        [i % 1600 % 40, i % 1600 / 40].map(|b| (b as f32 + 0.5) * 8.0)
    }

    /// Where what the menu shows at `at` was with it at `menus[0]`.
    fn menu_was(index: usize, menus: [Rigid; 2], at: [f32; 2]) -> Option<[f32; 2]> {
        let [.., inverse] = on_menu(index, menus[1], at)?;
        let eye = Eye::new(eye_k(), HEAD, IPD, index);
        eye.see(carry([0.0; 4], menus[1], menus[0], eye.point(at, inverse)))
    }

    /// A menu that goes 40 px and turns, tilted towards the eyes.
    const MENUS: [Rigid; 2] = [
        ([-0.04, -0.15, -0.55], Quat([0.1, 0.05, 0.0, 0.993_7])),
        ([0.06, -0.12, -0.5], Quat([0.1, 0.05, 0.05, 0.992_5])),
    ];

    #[test]
    fn a_menu_moves_in_one_piece() {
        // Much as it went before, and starting all at once.
        [3.0, 45.0].into_iter().for_each(in_one_piece);
    }

    fn in_one_piece(off: f32) {
        let found = panels_of(MENUS, None, off).unwrap();
        for index in 0..2 {
            // Blocks with only menu, and with none.
            let blocks = |wanted: usize| -> Vec<usize> {
                let corners = [(-4.0, -4.0), (4.0, -4.0), (-4.0, 4.0), (4.0, 4.0)];
                let on = |i: usize, (a, b): (f32, f32)| {
                    let [x, y] = center(i);
                    on_menu(index, MENUS[1], [x + a, y + b]).is_some()
                };
                (0..1600)
                    .filter(|&i| corners.iter().filter(|c| on(i, **c)).count() == wanted)
                    .collect()
            };
            let owner = &found.owner[index * 1600..][..1600];
            let of_panel =
                |blocks: &[usize]| blocks.iter().filter(|&&i| owner[i] >= PANELS).count();
            let (whole, none) = (blocks(4), blocks(0));
            let with = of_panel(&whole);
            assert!(with * 20 > whole.len() * 19, "{with} of {}", whole.len());
            let out = of_panel(&none);
            assert!(out < whole.len() / 5, "{out} out of {}", whole.len());
            for &i in whole.iter().filter(|&&i| owner[i] >= PANELS) {
                let panel = found.panels[usize::from(owner[i] - PANELS)].unwrap();
                assert_eq!(panel.hand, 0);
                // It goes on as far as it came.
                let (at, was) = (center(i), menu_was(index, MENUS, center(i)).unwrap());
                let to = panel.own.at(at);
                let off = (to[0] + was[0] - 2.0 * at[0]).hypot(to[1] + was[1] - 2.0 * at[1]);
                assert!(off < 1.0, "{off} px at {at:?}");
            }
        }
    }

    #[test]
    fn a_menu_in_the_hand_follows_the_controller() {
        let found = panels_of(MENUS, Some(MENUS), 3.0).unwrap();
        let held = found.panels.iter().flatten();
        assert!(held.clone().count() == 2 && held.clone().all(|p| p.hand == 2));
        // Another way from here, and it goes along to the pixel.
        let next = ([0.09, -0.2, -0.45], Quat([0.1, 0.05, -0.1, 0.988_7]));
        let paths = [None, Some([MENUS[1], next])];
        let zero = MotionField::zeroed(shape());
        let steered = found.steered(&zero, &[eye_k(); 2], (HEAD, IPD), &paths, 0.5);
        for i in (0..shape().blocks()).filter(|&i| found.owner[i] >= PANELS) {
            let index = i / 1600;
            let Some(to) = menu_was(index, [next, MENUS[1]], center(i)) else {
                continue;
            };
            let ([x, y], [dx, dy]) = (center(i), steered.vectors[i]);
            let off = (x + 0.5 * dx - to[0]).hypot(y + 0.5 * dy - to[1]);
            assert!(off < 2.0, "{off} px at {:?}", center(i));
        }
    }

    #[test]
    fn a_menu_that_floats_ignores_the_controller() {
        let away = MENUS.map(|(p, q)| ([-p[0], p[1], p[2]], q));
        let found = panels_of(MENUS, Some(away), 3.0).unwrap();
        assert!(found.panels.iter().flatten().all(|p| p.hand == 0));
    }

    #[test]
    fn a_still_menu_is_no_panel() {
        assert_eq!(panels_of([MENUS[0]; 2], None, 3.0), None);
    }

    #[test]
    fn hands_are_placed_where_the_controller_is() {
        let path = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.0, 0.0)];
        let field = found(path, path).unwrap();
        let mut depth = DepthField::from_parts(shape(), vec![0.1; shape().blocks()]).unwrap();
        let eye = EyeIntrinsics::symmetric(1.0, 640, 720);
        field.place(&mut depth, &[eye; 2], 0.064);
        let [hand, wall] = blocks_of(path[1]);
        let near = hand
            .iter()
            .filter(|&&i| (depth.inverse()[i] - 2.5).abs() < 0.01);
        assert!(near.count() * 20 > hand.len() * 19);
        let far = wall.iter().filter(|&&i| depth.inverse()[i] == 0.1).count();
        assert!(far * 20 > wall.len() * 19);
    }

    #[test]
    fn the_lag_that_explains_the_hands_is_learned() {
        let mut lag = HandTracker::default().lag;
        // Nothing moves, or as fast all the time: every lag is as good.
        (0..100).for_each(|_| lag.learn([1.0; LAGS_MS.len()], 14.0));
        assert_eq!(lag.known, None);
        // It is drawn 28 ms late, and shakes.
        for _ in 0..30 {
            lag.learn(LAGS_MS.map(|ms| ((ms - 28.0) / 3.0).powi(2) + 2.0), 14.0);
        }
        assert_eq!(lag.known.map(|i| LAGS_MS[i]), Some(28.0));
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
            let (should, says) = (carry(real.is, a, b, p), carry(arm.is, a, b, p));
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

    #[test]
    fn a_static_menu_with_noisy_depth_is_never_claimed_when_wrist_rotates() {
        // Reproduces VRChat Main Menu + wrist twist: high-contrast static menu
        // cards at z = -0.8 m with slight head bob and slightly noisy stereo
        // depth (`b.still > grain` on sharp menu edges) while the controller
        // rotates 18 deg in front of the menu. `Slip` must not cancel out the
        // controller rotation to falsely claim static menu blocks.
        let head_a = ([0.0, 0.0, 0.0], Quat::IDENTITY);
        let head_b = ([0.015, 0.0, 0.0], Quat::IDENTITY);
        let render_menu = |head: Rigid| -> [Plane; 2] {
            [0, 1].map(|index| {
                let eye = Eye::new(eye_k(), head, IPD, index);
                Plane::from_fn(SIDE, SIDE, |x, y| {
                    let p = eye.point([x as f32 + 0.5, y as f32 + 0.5], 1.0 / 0.8);
                    // High-contrast grid of UI cards floating at z = -0.8 m.
                    let cx = (p[0] * 40.0).floor() as i32;
                    let cy = (p[1] * 40.0).floor() as i32;
                    if (cx + cy).rem_euclid(2) == 0 {
                        220
                    } else {
                        30
                    }
                })
                .unwrap()
            })
        };
        let prev = HandPicture::new(render_menu(head_a).each_ref().map(Plane::view));
        let cur = HandPicture::new(render_menu(head_b).each_ref().map(Plane::view));
        let frames = HandFrames {
            previous: &prev,
            current: &cur,
            intrinsics: [eye_k(); 2],
            heads: [head_a, head_b],
            ipd_m: IPD,
            lens: None,
        };
        // Noisy stereo depth (0.2 1/m instead of true 1.25 1/m) makes `b.still`
        // exceed `grain` across the static menu when the head moves 1.5 cm.
        let depth = DepthField::from_parts(shape(), vec![0.2; shape().blocks()]).unwrap();
        let ctrl = [pose(0.0, -0.05, 0.0), pose(0.0, -0.05, 0.32)];
        let controller = |hand, frame: usize, _| (hand == 1).then_some(ctrl[frame]);
        assert_eq!(
            HandTracker::default().find(&frames, &depth, &controller),
            None,
            "rotating wrist in front of a static menu must never claim menu blocks"
        );
    }

    #[test]
    fn anchor_blocks_wall_off_static_menus_even_next_to_a_moving_hand() {
        let path = [pose(-0.05, 0.0, 0.0), pose(0.05, 0.02, 0.25)];
        let [previous, current] =
            path.map(|hand| HandPicture::new(draw(hand).each_ref().map(Plane::view)));
        let frames = HandFrames {
            previous: &previous,
            current: &current,
            intrinsics: [eye_k(); 2],
            heads: [HEAD; 2],
            ipd_m: IPD,
            lens: None,
        };
        let depth = DepthField::from_parts(shape(), vec![0.1; shape().blocks()]).unwrap();
        // Mark the upper half of the eye (e.g. a static menu above the hand) as
        // sharp static anchors.
        let mut anchors = vec![false; shape().blocks()];
        let gw = usize::from(shape().grid_w());
        for eye in 0..2 {
            for by in 0..14 {
                for bx in 0..gw {
                    anchors[shape().index(eye, bx, by)] = true;
                }
            }
        }
        let controller = |hand, frame: usize, _| (hand == 1).then_some(path[frame]);
        let field = HandTracker::default()
            .find_with_anchors(&frames, &depth, Some(&anchors), &controller)
            .expect("moving hand below anchors must still be detected");
        // Zero anchored blocks may ever be claimed as hand.
        for (i, (&owner, &is_anchor)) in field.owner().iter().zip(&anchors).enumerate() {
            assert!(
                !(is_anchor && owner != 0),
                "anchor block {i} was falsely claimed by hand {owner}"
            );
        }
    }

    #[test]
    fn what_is_joined_to_the_hand_goes_with_it_and_nothing_else() {
        let shape = FieldShape::new(2, 12, 8, 32, 2).unwrap();
        // Two columns near the grip, a menu beside them with a hole and a patch
        // that stays in the middle, and something alone at the other side.
        let at = |x: usize, y: usize| shape.index(0, x, y);
        let near = [at(1, 3), at(2, 3), at(1, 4), at(2, 4)];
        let mut owned = near.to_vec();
        let mut votes: Vec<(usize, f32, f32)> = (0..shape.blocks_per_eye())
            .map(|i| (i, -20.0, 90.0))
            .collect();
        for y in 2..7 {
            owned.extend((3..8).map(|x| at(x, y)));
        }
        owned.retain(|&b| b != at(5, 4) && b != at(7, 4));
        votes[at(5, 4)].1 = -20.0;
        votes[at(7, 4)].1 = -2.0;
        votes[at(8, 3)].1 = 0.0;
        owned.push(at(10, 3));
        let got = joined(&owned, &near, &votes, shape);
        for (x, y) in [(1, 3), (3, 2), (6, 6), (5, 4), (7, 4), (8, 3)] {
            assert!(got.contains(&at(x, y)), "{x} {y}");
        }
        for (x, y) in [(10, 3), (8, 5), (0, 3)] {
            assert!(!got.contains(&at(x, y)), "{x} {y}");
        }
        assert!(got.is_sorted());
    }

    #[test]
    fn only_a_few_anchors_inside_a_hand_are_carried() {
        let shape = FieldShape::new(2, 12, 8, 16, 2).unwrap();
        let mut field = HandField {
            shape,
            owner: vec![0; shape.blocks()],
            moves: [None; 2],
            panels: [None; MOST_PANELS],
            lag_ms: 0.0,
        };
        let at = |x: usize, y: usize| shape.index(0, x, y);
        for y in 0..8 {
            (0..6).for_each(|x| field.owner[at(x, y)] = 1);
        }
        let mut anchors = vec![false; shape.blocks()];
        // A fingertip, the edge of the hand, and a menu bigger than any.
        for (x, y) in [(2, 2), (3, 2), (6, 5)] {
            anchors[at(x, y)] = true;
        }
        let carried = field.carried_anchors(&anchors);
        assert!(carried[at(2, 2)] && carried[at(3, 2)] && !carried[at(6, 5)]);
        for y in 3..6 {
            (1..5).for_each(|x| anchors[at(x, y)] = true);
        }
        assert!(!field.carried_anchors(&anchors).contains(&true));
    }
}
