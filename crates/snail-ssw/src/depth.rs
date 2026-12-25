//! Stereo depth (V2 of `SSW_V2_PLAN.md`): CPU reference of how far every block
//! is, from the two eyes of the current frame, so that head translation moves
//! a static world by its real parallax instead of by one guessed vector per
//! block.
//!
//! Depth is kept as **inverse** depth (1/m): on a 3D plane it is an affine
//! function of the image coordinates, so fitting local planes to it keeps
//! straight lines straight, and "infinitely far" is simply 0.
//!
//! Per eye: a matching cost for every inverse-depth level (other eye, plus the
//! previous frame seen from the known head motion, which pins the horizontal
//! lines stereo cannot), semi-global aggregation, a continuous refinement of
//! the textured blocks and a robust plane fit that also fills the flat ones.
//!
//! Uses only the images the game hands over (ADR-0011).

use crate::estimate::EyeInput;
use crate::field::{FieldShape, MotionField};
use crate::geometry::{EyeIntrinsics, Quat};
use crate::plane::{Plane, PlaneRef};

/// Tunables of [`estimate_depth`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthConfig {
    /// Inverse-depth levels searched.
    pub levels: usize,
    /// Nearest distance searched, as inverse depth (1/m).
    pub max_inverse: f32,
    /// Pixels, of the halved images, added around a block when comparing it.
    pub window: usize,
    /// Weights of the other eye and of the previous frame in the cost.
    pub weights: [f32; 2],
    /// Texture (standard deviation) from which costs are scaled down. Small text
    /// never matches exactly and would saturate at every depth.
    pub texture_scale: f32,
    /// Largest cost of a single comparison: what is hidden from the other eye,
    /// or moved on its own, must not outweigh everything else.
    pub cost_cap: f32,
    /// Aggregation penalties for neighbors one level apart and further apart.
    pub smoothness: [f32; 2],
    /// Halving steps of the continuous refinement.
    pub refine_steps: usize,
    /// Rounds of the plane fit.
    pub plane_rounds: usize,
    /// Reach of the plane fit, in blocks.
    pub plane_reach: usize,
    /// Residual, relative to the depth, from which the fit distrusts a block.
    pub plane_tolerance: f32,
    /// The previous frame is left out when, for the median block, the depth the
    /// eyes agree on explains it this much worse than its best depth: then
    /// the game moved the camera, not the head.
    pub motion_mismatch: f32,
    /// Most that the previous frame can hold against a depth, over what not
    /// moving at all costs. The player's own body goes with the head, and
    /// without this it would look infinitely far.
    pub attached_cost: f32,
}

impl Default for DepthConfig {
    fn default() -> Self {
        Self {
            levels: 32,
            max_inverse: 4.0,
            window: 1,
            weights: [0.7, 0.5],
            texture_scale: 20.0,
            cost_cap: 25.0,
            smoothness: [0.6, 6.0],
            refine_steps: 3,
            plane_rounds: 2,
            plane_reach: 3,
            plane_tolerance: 0.04,
            motion_mismatch: 2.0,
            attached_cost: 1.0,
        }
    }
}

impl DepthConfig {
    /// Inverse depth of a (fractional) level: denser far away, where a room is.
    pub fn level(&self, l: f32) -> f32 {
        self.max_inverse * (l / (self.levels - 1) as f32).powf(1.5)
    }
}

/// One eye of [`estimate_depth`], at input resolution.
#[derive(Clone, Copy, Debug)]
pub struct DepthInput<'a> {
    /// Current frame.
    pub current: PlaneRef<'a>,
    /// Previous frame already turned to the current orientation
    /// ([`crate::prewarp_rotation`]).
    pub previous: PlaneRef<'a>,
    /// Projection of this eye.
    pub intrinsics: EyeIntrinsics,
    /// Where this eye was in the previous frame, metres in the current view
    /// axes ([`eye_translation`]).
    pub moved: [f32; 3],
}

/// Inverse depth (1/m) of every block of a [`FieldShape`], both eyes.
#[derive(Clone, Debug, PartialEq)]
pub struct DepthField {
    shape: FieldShape,
    inverse: Vec<f32>,
    /// Blocks that go with the head instead of staying in the world
    /// ([`attach_to_head`]).
    attached: Vec<bool>,
}

impl DepthField {
    /// Field from one value per block, in [`FieldShape::index`] order; `None`
    /// if the count is wrong or a value is negative or not finite.
    pub fn from_parts(shape: FieldShape, inverse: Vec<f32>) -> Option<Self> {
        (inverse.len() == shape.blocks() && inverse.iter().all(|w| w.is_finite() && *w >= 0.0))
            .then(|| Self::in_the_world(shape, inverse))
    }

    fn in_the_world(shape: FieldShape, inverse: Vec<f32>) -> Self {
        Self {
            attached: vec![false; inverse.len()],
            shape,
            inverse,
        }
    }

    /// Field whose lengths the caller took from `shape`.
    pub(crate) fn with_attached(shape: FieldShape, inverse: Vec<f32>, attached: Vec<bool>) -> Self {
        debug_assert!(inverse.len() == shape.blocks() && attached.len() == shape.blocks());
        Self {
            shape,
            inverse,
            attached,
        }
    }

    /// Grid of the field.
    pub const fn shape(&self) -> FieldShape {
        self.shape
    }

    /// Inverse depth of every block.
    pub fn inverse(&self) -> &[f32] {
        &self.inverse
    }

    /// Blocks that go with the head: no parallax moves them.
    pub fn attached(&self) -> &[bool] {
        &self.attached
    }

    /// Inverse depth at block corner `(cx, cy)`: the mean of the blocks around.
    pub fn corner(&self, eye: usize, cx: usize, cy: usize) -> f32 {
        self.mean_around(eye, cx, cy, |i| self.inverse[i])
    }

    /// Something of the world known to be `inverse` deep.
    pub(crate) fn put(&mut self, index: usize, inverse: f32) {
        self.inverse[index] = inverse;
        self.attached[index] = false;
    }

    /// Inverse depth that gives the parallax of corner `(cx, cy)`: what goes
    /// with the head counts as infinitely far.
    pub fn parallax_corner(&self, eye: usize, cx: usize, cy: usize) -> f32 {
        let value = |i: usize| {
            if self.attached[i] {
                0.0
            } else {
                self.inverse[i]
            }
        };
        self.mean_around(eye, cx, cy, value)
    }

    fn mean_around(&self, eye: usize, cx: usize, cy: usize, value: impl Fn(usize) -> f32) -> f32 {
        let (gw, gh) = grid(self.shape);
        let (mut sum, mut n) = (0.0, 0.0);
        for by in cy.saturating_sub(1)..(cy + 1).min(gh) {
            for bx in cx.saturating_sub(1)..(cx + 1).min(gw) {
                sum += value(self.shape.index(eye, bx, by));
                n += 1.0;
            }
        }
        sum / n
    }

    fn corners(&self, eye: usize) -> Vec<f32> {
        let (gw, gh) = grid(self.shape);
        (0..(gw + 1) * (gh + 1))
            .map(|i| self.corner(eye, i % (gw + 1), i / (gw + 1)))
            .collect()
    }
}

fn grid(shape: FieldShape) -> (usize, usize) {
    (usize::from(shape.grid_w()), usize::from(shape.grid_h()))
}

/// Position of an eye at pose `to` relative to the same eye at pose `from`, in
/// the view axes of `from`. Poses are head position and orientation, and
/// `offset_x` is the eye's place on the head: ∓ half the IPD.
pub fn eye_translation(from: ([f32; 3], Quat), to: ([f32; 3], Quat), offset_x: f32) -> [f32; 3] {
    let eye = |(position, q): ([f32; 3], Quat)| {
        let offset = q.rotate([offset_x, 0.0, 0.0]);
        std::array::from_fn(|i| position[i] + offset[i])
    };
    let (a, b): ([f32; 3], [f32; 3]) = (eye(from), eye(to));
    from.1
        .conjugate()
        .rotate(std::array::from_fn(|i| b[i] - a[i]))
}

/// Where a point seen by `from` at pixel `at`, `inverse` deep, lands in an eye
/// `to` displaced by `translation` metres and turned the same way. `None`
/// when it ends up behind.
pub fn reproject(
    from: &EyeIntrinsics,
    to: &EyeIntrinsics,
    at: [f32; 2],
    inverse: f32,
    translation: [f32; 3],
) -> Option<[f32; 2]> {
    let ray = from.ray(at[0], at[1]);
    to.project(std::array::from_fn(|i| ray[i] - translation[i] * inverse))
}

/// Re-renders the previous frame of `input` from the current pose: turned like
/// [`crate::prewarp_rotation`] and with the parallax of `depth`. What a static
/// world leaves is then no motion at all. `moved` as in [`DepthInput`], `block` as in
/// [`estimate_depth`].
pub fn compensate_head(
    input: &EyeInput<'_>,
    previous_q: Quat,
    current_q: Quat,
    moved: [f32; 3],
    depth: &DepthField,
    eye: usize,
    block: usize,
) -> (Plane, Vec<bool>) {
    let previous = input.previous;
    let (width, height) = (previous.width(), previous.height());
    let k = input.intrinsics.scaled_to(width, height);
    let m = (previous_q.conjugate() * current_q).matrix();
    let (gw, gh) = grid(depth.shape());
    let corners = depth.corners(eye);
    let mut valid = vec![false; width * height];
    let mut out = Plane::filled(width, height, 0).expect("nonempty view");
    for y in 0..height {
        for x in 0..width {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (gx, gy) = (px / block as f32, py / block as f32);
            let (cx, cy) = ((gx as usize).min(gw - 1), (gy as usize).min(gh - 1));
            let (u, v) = (gx - cx as f32, gy - cy as f32);
            let row = |cy: usize| {
                let i = cy * (gw + 1) + cx;
                corners[i] + (corners[i + 1] - corners[i]) * u
            };
            let inverse = row(cy) + (row(cy + 1) - row(cy)) * v;
            let ray = k.ray(px, py);
            let r: [f32; 3] = std::array::from_fn(|i| ray[i] - moved[i] * inverse);
            let d = std::array::from_fn(|i| m[i][0] * r[0] + m[i][1] * r[1] + m[i][2] * r[2]);
            let Some([sx, sy]) = k.project(d) else {
                continue;
            };
            if sx < 0.0 || sy < 0.0 || sx > width as f32 || sy > height as f32 {
                continue;
            }
            valid[y * width + x] = true;
            *out.at_mut(x, y) = previous.sample(sx, sy).round() as u8;
        }
    }
    (out, valid)
}

/// How a foveated picture is distorted: both ways between eye UV (`0..=1`) as
/// encoded and as seen, given the eye.
#[derive(Clone, Copy)]
pub struct EyeLens<'a> {
    /// Encoded to linear.
    pub to_linear: &'a dyn Fn(usize, [f32; 2]) -> [f32; 2],
    /// Linear to encoded.
    pub to_encoded: &'a dyn Fn(usize, [f32; 2]) -> [f32; 2],
}

/// Tells what goes with the head (the player's own body, a HUD) from what stays
/// in the world. `field` is what the parallax of `depth` leaves unexplained
/// ([`crate::estimate_compensated`]). A block whose own motion only undoes
/// that parallax never moved in view: it is marked, and its vector becomes its
/// whole motion. Otherwise it would tremble whenever the head changes speed,
/// because the parallax follows the real pose and the vector is extrapolated.
///
/// `intrinsics` are at the encoded resolution and `moved` is as in [`DepthInput`].
/// `lens` is how the encoded picture is distorted (foveated encoding), if it is.
///
/// # Panics
///
/// If the two grids differ.
pub fn attach_to_head(
    field: &mut MotionField,
    depth: &mut DepthField,
    intrinsics: &[EyeIntrinsics; 2],
    moved: &[[f32; 3]; 2],
    lens: Option<EyeLens<'_>>,
) {
    let shape = field.shape();
    assert_eq!(shape, depth.shape());
    let (gw, gh) = grid(shape);
    let block = f32::from(shape.block_px());
    let quant = f32::from(shape.quant());
    for eye in 0..2 {
        let k = intrinsics[eye];
        // Where a point of the picture, in encoded pixels, was before the head moved.
        let size = [k.width as f32, k.height as f32];
        let through = |map: &dyn Fn(usize, [f32; 2]) -> [f32; 2], p: [f32; 2]| {
            let uv = map(eye, [p[0] / size[0], p[1] / size[1]]);
            [uv[0] * size[0], uv[1] * size[1]]
        };
        let before = |at: [f32; 2], inverse: f32| match lens {
            None => reproject(&k, &k, at, inverse, moved[eye]),
            Some(lens) => {
                let at = through(lens.to_linear, at);
                let to = reproject(&k, &k, at, inverse, moved[eye])?;
                Some(through(lens.to_encoded, to))
            }
        };
        for i in 0..gw * gh {
            let (bx, by) = (i % gw, i / gw);
            let index = shape.index(eye, bx, by);
            let confidence = field.confidence()[index];
            let at = [bx, by].map(|b| (b as f32 + 0.5) * block);
            let Some(before) = before(at, depth.inverse[index]) else {
                continue;
            };
            let own = field.effective_px(eye, bx, by);
            let whole = [own[0] + at[0] - before[0], own[1] + at[1] - before[1]];
            let length = |v: [f32; 2]| v[0].hypot(v[1]);
            if confidence > 0 && length(own) > ATTACHED_FROM_PX && length(whole) < 0.5 * length(own)
            {
                depth.attached[index] = true;
                let vector = whole.map(|v| (v * quant).round().clamp(-127.0, 127.0) as i8);
                field.set(eye, bx, by, vector, confidence);
            }
        }
    }
}

/// Own motion, in encoded pixels, below which [`attach_to_head`] does not
/// bother: the vectors are quantized to half a pixel.
const ATTACHED_FROM_PX: f32 = 0.9;

/// Depth of both eyes. `shape` is the grid of the motion field, `ipd_m` the
/// distance between the eyes and `block` the side of a block in input pixels.
/// The two eyes must look the same way (parallel
/// displays), which is what OpenVR and OpenXR runtimes on the Quest report.
///
/// # Panics
///
/// If `shape` is not a two-eye grid, the planes differ in size or `block` is
/// odd.
pub fn estimate_depth(
    eyes: &[DepthInput<'_>; 2],
    ipd_m: f32,
    shape: FieldShape,
    block: usize,
    config: &DepthConfig,
) -> DepthField {
    assert!(shape.eyes() == 2 && block.is_multiple_of(2));
    let size = |p: PlaneRef<'_>| (p.width(), p.height());
    assert!(eyes
        .iter()
        .all(|e| size(e.current) == size(eyes[0].current) && size(e.previous) == size(e.current)));
    // Half the resolution finds the same depths for a fraction of the reads.
    let small = [0, 1].map(|e| [eyes[e].current, eyes[e].previous].map(Plane::downsample));
    let solve = |eye: usize| {
        let other = if eye == 0 { ipd_m } else { -ipd_m };
        View::new(eyes, &small, eye, [other, 0.0, 0.0], shape, block, config).solve()
    };
    let inverse = std::thread::scope(|scope| {
        let right = scope.spawn(|| solve(1));
        let mut inverse = solve(0);
        inverse.extend(right.join().expect("depth of the right eye"));
        inverse
    });
    DepthField::in_the_world(shape, inverse)
}

/// Everything about the eye being solved.
struct View<'a> {
    config: &'a DepthConfig,
    /// Current frame, halved.
    current: PlaneRef<'a>,
    /// Full size of the images, which every coordinate below refers to.
    size: [f32; 2],
    /// The other eye and the previous frame: halved image, projection, position.
    references: [(PlaneRef<'a>, EyeIntrinsics, [f32; 3]); 2],
    k: EyeIntrinsics,
    gw: usize,
    gh: usize,
    /// Block side in input pixels.
    block: usize,
    /// Cost scale of every block ([`DepthConfig::texture_scale`]).
    scale: Vec<f32>,
}

const STEREO: usize = 0;
const MOTION: usize = 1;

impl<'a> View<'a> {
    fn new(
        eyes: &[DepthInput<'a>; 2],
        small: &'a [[Plane; 2]; 2],
        eye: usize,
        other: [f32; 3],
        shape: FieldShape,
        block: usize,
        config: &'a DepthConfig,
    ) -> Self {
        let (gw, gh) = grid(shape);
        let current = eyes[eye].current;
        let (width, height) = (current.width(), current.height());
        let k = |e: usize| eyes[e].intrinsics.scaled_to(width, height);
        Self {
            config,
            current: small[eye][0].view(),
            size: [width as f32, height as f32],
            references: [
                (small[1 - eye][0].view(), k(1 - eye), other),
                (small[eye][1].view(), k(eye), eyes[eye].moved),
            ],
            k: k(eye),
            gw,
            gh,
            block,
            scale: (0..gw * gh)
                .map(|i| {
                    let texture = deviation(current, i % gw * block, i / gw * block, block);
                    config.texture_scale / texture.max(config.texture_scale)
                })
                .collect(),
        }
    }

    fn center(&self, i: usize) -> [f32; 2] {
        [i % self.gw, i / self.gw].map(|b| (b as f32 + 0.5) * self.block as f32)
    }

    /// Mean absolute difference (scaled and capped) between block `i`,
    /// `inverse` deep, and what one of the references shows there; `None` if
    /// it falls outside. Every other pixel is enough, like a chessboard.
    fn difference(&self, i: usize, reference: usize, inverse: f32) -> Option<f32> {
        let (image, k, translation) = &self.references[reference];
        let at = self.center(i);
        let to = reproject(&self.k, k, at, inverse, *translation)?;
        if to[0] < 0.0 || to[1] < 0.0 || to[0] > self.size[0] || to[1] > self.size[1] {
            return None;
        }
        let shift = [to[0] - at[0], to[1] - at[1]].map(|v| v / 2.0);
        let (bx, by) = (i % self.gw, i / self.gw);
        let (side, pad) = (self.block / 2, self.config.window);
        let range =
            |b: usize, end: usize| (b * side).saturating_sub(pad)..((b + 1) * side + pad).min(end);
        let (mut sum, mut n) = (0.0, 0.0);
        for y in range(by, self.current.height()) {
            for x in range(bx, self.current.width()).filter(|x| (x + y) % 2 == 0) {
                let seen = image.sample(x as f32 + 0.5 + shift[0], y as f32 + 0.5 + shift[1]);
                sum += (f32::from(self.current.at(x, y)) - seen).abs();
                n += 1.0;
            }
        }
        (n > 0.0).then(|| (sum / n * self.scale[i]).min(self.config.cost_cap))
    }

    /// Cost of every level of every block against one reference.
    fn volume(&self, reference: usize) -> Vec<f32> {
        let levels = self.config.levels;
        let mut out = Vec::with_capacity(self.gw * self.gh * levels);
        for i in 0..self.gw * self.gh {
            let costs: Vec<_> = (0..levels)
                .map(|l| self.difference(i, reference, self.config.level(l as f32)))
                .collect();
            // Depths the reference cannot see are neither good nor bad.
            let (sum, n) = costs
                .iter()
                .flatten()
                .fold((0.0, 0.0), |(sum, n), c| (sum + c, n + 1.0));
            let unseen = if n > 0.0 { sum / n } else { 0.0 };
            out.extend(costs.iter().map(|c| c.unwrap_or(unseen)));
        }
        out
    }

    /// Whether the previous frame agrees with the depths the eyes see.
    fn head_explains_motion(&self, stereo: &[f32], motion: &[f32]) -> bool {
        let levels = self.config.levels;
        let mut mismatch: Vec<f32> = stereo
            .chunks(levels)
            .zip(motion.chunks(levels))
            .filter(|(s, _)| {
                let (low, high) = bounds(s);
                high - low > 4.0
            })
            .map(|(s, m)| m[lowest(s)] - bounds(m).0)
            .collect();
        if mismatch.is_empty() {
            return true;
        }
        let middle = mismatch.len() / 2;
        *mismatch.select_nth_unstable_by(middle, f32::total_cmp).1 < self.config.motion_mismatch
    }

    fn solve(&self) -> Vec<f32> {
        let levels = self.config.levels;
        let stereo = self.volume(STEREO);
        let mut motion = self.volume(MOTION);
        let mut weights = self.config.weights;
        if !self.head_explains_motion(&stereo, &motion) {
            weights[MOTION] = 0.0;
        }
        // Level 0 is infinitely far: no parallax.
        for block in motion.chunks_mut(levels) {
            let most = block[0] + self.config.attached_cost;
            block.iter_mut().for_each(|c| *c = c.min(most));
        }
        let cost: Vec<f32> = stereo
            .iter()
            .zip(&motion)
            .map(|(s, m)| weights[STEREO] * s + weights[MOTION] * m)
            .collect();
        let total = self.aggregate(&cost);
        let mut inverse = Vec::with_capacity(self.gw * self.gh);
        let mut trust = Vec::with_capacity(self.gw * self.gh);
        for (cost, total) in cost.chunks(levels).zip(total.chunks(levels)) {
            let best = lowest(total);
            inverse.push(self.config.level(best as f32 + vertex(total, best)));
            // How much worse the block matches two levels away: how well it
            // pins its own depth.
            let around = cost[best.saturating_sub(2)].min(cost[(best + 2).min(levels - 1)]);
            trust.push((around - cost[best]).clamp(0.02, 10.0));
        }
        self.refine(&mut inverse, &trust, weights);
        for _ in 0..self.config.plane_rounds {
            inverse = self.fit_planes(&inverse, &trust);
        }
        inverse
    }

    /// Semi-global aggregation (Hirschmüller 2008) in eight directions.
    fn aggregate(&self, cost: &[f32]) -> Vec<f32> {
        let levels = self.config.levels;
        let [near, far] = self.config.smoothness;
        let (gw, gh) = (self.gw as isize, self.gh as isize);
        let mut total = vec![0f32; cost.len()];
        let mut path = vec![0f32; cost.len()];
        for (dx, dy) in [
            (1, 0),
            (-1, 0),
            (0, 1),
            (0, -1),
            (1, 1),
            (-1, -1),
            (1, -1),
            (-1, 1),
        ] {
            for step in 0..gw * gh {
                // Visits every block after the one it comes from.
                let forward = dy > 0 || (dy == 0 && dx > 0);
                let b = if forward { step } else { gw * gh - 1 - step };
                let (x, y) = (b % gw, b / gw);
                let i = b as usize * levels;
                let (px, py) = (x - dx, y - dy);
                if px < 0 || py < 0 || px >= gw || py >= gh {
                    path[i..i + levels].copy_from_slice(&cost[i..i + levels]);
                    continue;
                }
                let from = (py * gw + px) as usize * levels;
                let floor = bounds(&path[from..from + levels]).0;
                for l in 0..levels {
                    let mut best = path[from + l].min(floor + far);
                    if l > 0 {
                        best = best.min(path[from + l - 1] + near);
                    }
                    if l + 1 < levels {
                        best = best.min(path[from + l + 1] + near);
                    }
                    path[i + l] = cost[i + l] + best - floor;
                }
            }
            for (t, p) in total.iter_mut().zip(&path) {
                *t += p;
            }
        }
        total
    }

    /// Descends to the exact depth of the blocks with enough texture.
    fn refine(&self, inverse: &mut [f32], trust: &[f32], weights: [f32; 2]) {
        for (i, w) in inverse.iter_mut().enumerate() {
            if trust[i] < 0.5 {
                continue;
            }
            let cap = self.config.cost_cap;
            let part = |r: usize, w: f32, cap: f32| match weights[r] {
                0.0 => 0.0,
                weight => weight * self.difference(i, r, w).unwrap_or(cap).min(cap),
            };
            let still = self.difference(i, MOTION, 0.0).unwrap_or(cap);
            let most = (still + self.config.attached_cost).min(cap);
            let cost = |w: f32| part(STEREO, w, cap) + part(MOTION, w, most);
            let mut step = 0.02 * w.max(0.2);
            let mut here = cost(*w);
            for _ in 0..self.config.refine_steps {
                let (near, far) = (cost(*w + step), cost((*w - step).max(0.0)));
                if near < here && near <= far {
                    (*w, here) = (*w + step, near);
                } else if far < here {
                    (*w, here) = ((*w - step).max(0.0), far);
                } else {
                    step *= 0.5;
                }
            }
        }
    }

    /// Replaces every block by a plane fitted to its surroundings, ignoring
    /// blocks that lie on another surface.
    fn fit_planes(&self, inverse: &[f32], trust: &[f32]) -> Vec<f32> {
        let reach = self.config.plane_reach as isize;
        let (gw, gh) = (self.gw as isize, self.gh as isize);
        (0..inverse.len())
            .map(|i| {
                let (x, y) = (i as isize % gw, i as isize / gw);
                let own = inverse[i];
                let tolerance = self.config.plane_tolerance * own.max(0.25);
                let mut plane = [own, 0.0, 0.0];
                for round in 0..4 {
                    let spread = if round == 0 { 3.0 } else { 1.0 } * tolerance;
                    let mut m = [[0f64; 4]; 3];
                    for ny in (y - reach).max(0)..(y + reach + 1).min(gh) {
                        for nx in (x - reach).max(0)..(x + reach + 1).min(gw) {
                            let j = (ny * gw + nx) as usize;
                            let (dx, dy) = ((nx - x) as f32, (ny - y) as f32);
                            let fit = plane[0] + plane[1] * dx + plane[2] * dy;
                            let off = (inverse[j] - fit) / spread;
                            let weight = f64::from(trust[j] / (1.0 + off * off).powi(2));
                            let v = [1.0, f64::from(dx), f64::from(dy)];
                            for (row, a) in m.iter_mut().zip(v) {
                                for (cell, b) in row.iter_mut().zip(v) {
                                    *cell += weight * a * b;
                                }
                                row[3] += weight * a * f64::from(inverse[j]);
                            }
                        }
                    }
                    plane = solve3(m);
                }
                plane[0].clamp(0.0, self.config.max_inverse)
            })
            .collect()
    }
}

/// Standard deviation of the `side`-pixel block at `(x0, y0)`.
fn deviation(image: PlaneRef<'_>, x0: usize, y0: usize, side: usize) -> f32 {
    let (mut sum, mut squares, mut n) = (0.0, 0.0, 0.0);
    for y in y0..(y0 + side).min(image.height()) {
        for x in x0..(x0 + side).min(image.width()) {
            let v = f32::from(image.at(x, y));
            sum += v;
            squares += v * v;
            n += 1.0;
        }
    }
    (squares / n - (sum / n).powi(2)).max(0.0).sqrt()
}

/// Least and greatest value.
fn bounds(values: &[f32]) -> (f32, f32) {
    values
        .iter()
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(low, high), v| {
            (low.min(*v), high.max(*v))
        })
}

fn lowest(values: &[f32]) -> usize {
    (0..values.len())
        .min_by(|&a, &b| values[a].total_cmp(&values[b]))
        .unwrap_or(0)
}

/// Offset (±½) of the minimum of the parabola through `best` and its neighbors.
fn vertex(values: &[f32], best: usize) -> f32 {
    if best == 0 || best + 1 >= values.len() {
        return 0.0;
    }
    let (a, b, c) = (values[best - 1], values[best], values[best + 1]);
    let curve = a + c - 2.0 * b;
    if curve < 1e-3 {
        return 0.0;
    }
    (0.5 * (a - c) / curve).clamp(-0.5, 0.5)
}

/// Solves the 3×3 system `m[..][..3] · x = m[..][3]`, slightly damped.
fn solve3(mut m: [[f64; 4]; 3]) -> [f32; 3] {
    for (i, row) in m.iter_mut().enumerate() {
        row[i] += 1e-5;
    }
    for p in 0..3 {
        let pivot = m[p].map(|v| v / m[p][p]);
        m[p] = pivot;
        for (q, row) in m.iter_mut().enumerate() {
            if q != p {
                let factor = row[p];
                for (cell, v) in row.iter_mut().zip(pivot) {
                    *cell -= factor * v;
                }
            }
        }
    }
    m.map(|row| row[3] as f32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testscene::textured;

    const IPD: f32 = 0.064;

    /// Off-center like the Quest's.
    fn eye(e: usize, width: usize, height: usize) -> EyeIntrinsics {
        let (out, inner) = (1.2, 0.9);
        EyeIntrinsics {
            tan_left: if e == 0 { -out } else { -inner },
            tan_right: if e == 0 { inner } else { out },
            tan_up: 1.0,
            tan_down: -1.1,
            width,
            height,
        }
    }

    /// A textured wall facing the viewer, seen from `head`.
    fn wall(e: usize, inverse: f32, head: [f32; 3]) -> Plane {
        let (w, h) = (128, 128);
        let k = eye(e, w, h);
        let paint = textured(512, 512, [0.0, 0.0], 7);
        let x = if e == 0 { -IPD } else { IPD } / 2.0;
        Plane::from_fn(w, h, |px, py| {
            let ray = k.ray(px as f32 + 0.5, py as f32 + 0.5);
            let distance = 1.0 / inverse + head[2];
            let on = [head[0] + x + ray[0] * distance, head[1] + ray[1] * distance];
            // One paint pixel per image pixel at the wall's distance.
            let scale = 61.0 * inverse;
            paint
                .view()
                .sample(256.0 + on[0] * scale, 256.0 - on[1] * scale)
                .round() as u8
        })
        .unwrap()
    }

    fn solve(inverse: f32, moved: [f32; 3], previous_head: [f32; 3]) -> DepthField {
        let now = [0, 1].map(|e| wall(e, inverse, [0.0; 3]));
        let before = [0, 1].map(|e| wall(e, inverse, previous_head));
        let shape = FieldShape::covering(2, 256, 256, 16, 2).unwrap();
        let inputs = [0, 1].map(|e| DepthInput {
            current: now[e].view(),
            previous: before[e].view(),
            intrinsics: eye(e, 128, 128),
            moved,
        });
        estimate_depth(&inputs, IPD, shape, 8, &DepthConfig::default())
    }

    #[test]
    fn finds_the_distance_of_a_wall() {
        for inverse in [0.25, 0.8, 2.0] {
            let head = [-0.004, 0.002, 0.0];
            let depth = solve(inverse, head, head);
            let mut off: Vec<f32> = depth
                .inverse()
                .iter()
                .map(|w| (w - inverse).abs())
                .collect();
            off.sort_by(f32::total_cmp);
            // 1/m; the whole image moves under 0.1 px for a 10 mm step.
            assert!(off[off.len() * 9 / 10] < 0.08, "{inverse}: {off:?}");
        }
    }

    #[test]
    fn a_camera_the_head_did_not_move_does_not_spoil_the_depth() {
        // The game walked 6 cm sideways while the head stood still.
        let depth = solve(0.8, [0.0; 3], [-0.06, 0.0, 0.0]);
        let mut off: Vec<f32> = depth.inverse().iter().map(|w| (w - 0.8).abs()).collect();
        off.sort_by(f32::total_cmp);
        assert!(off[off.len() * 9 / 10] < 0.08, "{off:?}");
    }

    #[test]
    fn compensation_leaves_a_static_wall_still() {
        let head = [-0.03, 0.01, 0.02];
        let (now, before) = (wall(0, 0.8, [0.0; 3]), wall(0, 0.8, head));
        let shape = FieldShape::covering(2, 256, 256, 16, 2).unwrap();
        let depth = DepthField::from_parts(shape, vec![0.8; shape.blocks()]).unwrap();
        let q = Quat::IDENTITY;
        let input = EyeInput {
            previous: before.view(),
            current: now.view(),
            intrinsics: eye(0, 128, 128),
        };
        let (seen, valid) = compensate_head(&input, q, q, head, &depth, 0, 8);
        let error = |image: &Plane| {
            let both = image.data().iter().zip(now.data()).zip(&valid);
            let (sum, n) = both
                .filter(|(_, valid)| **valid)
                .fold((0.0, 0.0), |(sum, n), ((a, b), _)| {
                    (sum + f32::from(a.abs_diff(*b)), n + 1.0)
                });
            sum / n
        };
        assert!(error(&seen) < 0.4 * error(&before), "{}", error(&seen));
    }

    #[test]
    fn eye_translation_is_seen_from_the_first_pose() {
        let left = Quat::from_axis_angle([0.0, 1.0, 0.0], std::f32::consts::FRAC_PI_2);
        // Looking left (−x), a step towards −x is a step forward (−z).
        let t = eye_translation(([0.0; 3], left), ([-1.0, 0.0, 0.0], left), 0.03);
        assert!((t[2] + 1.0).abs() < 1e-5 && t[0].abs() < 1e-5, "{t:?}");
        // Turning in place moves the eyes, which are not on the axis.
        let t = eye_translation(([0.0; 3], Quat::IDENTITY), ([0.0; 3], left), 0.03);
        assert!(
            (t[0] + 0.03).abs() < 1e-5 && (t[2] + 0.03).abs() < 1e-5,
            "{t:?}"
        );
    }

    #[test]
    fn a_body_that_goes_with_the_head_gets_no_parallax() {
        let shape = FieldShape::covering(2, 256, 256, 16, 2).unwrap();
        let k = [0, 1].map(|e| eye(e, 256, 256));
        // The head moved 2 cm to the right since the previous frame.
        let moved = [[-0.02, 0.0, 0.0]; 2];
        let mut depth = DepthField::from_parts(shape, vec![2.0; shape.blocks()]).unwrap();
        let at = [136.0, 136.0];
        let before = reproject(&k[0], &k[0], at, 2.0, moved[0]).unwrap();
        // The left half undoes the parallax, the right half is a still world.
        let undo = [0, 1].map(|i| ((before[i] - at[i]) * 2.0).round() as i8);
        assert!(undo[0].abs() > 4);
        let mut field = MotionField::zeroed(shape);
        for (eye, i) in (0..2).flat_map(|eye| (0..256).map(move |i| (eye, i))) {
            let vector = if i % 16 < 8 { undo } else { [0, 0] };
            field.set(eye, i % 16, i / 16, vector, 3);
        }
        let (whole, untouched) = (field.clone(), depth.clone());
        attach_to_head(&mut field, &mut depth, &k, &moved, None);
        for (i, attached) in depth.attached().iter().enumerate() {
            assert_eq!(*attached, i % 16 < 8, "block {i}");
        }
        assert!(field.vectors().iter().flatten().all(|v| v.abs() <= 1));
        assert_eq!(depth.parallax_corner(0, 4, 4), 0.0);
        assert_eq!(depth.parallax_corner(0, 12, 4), 2.0);
        // It is still near: it stays in front of the world.
        assert_eq!(depth.corner(0, 4, 4), 2.0);

        // A lens that halves the picture halves the vectors that undo it.
        let half = |v: [i8; 2]| v.map(|c| (f32::from(c) / 2.0).round() as i8);
        let vectors = whole.vectors().iter().map(|&v| half(v)).collect();
        let mut field =
            MotionField::from_parts(shape, vectors, whole.confidence().to_vec()).unwrap();
        let mut squeezed = untouched;
        let lens = EyeLens {
            to_linear: &|_, uv| uv.map(|c| c * 2.0 - 0.5),
            to_encoded: &|_, uv| uv.map(|c| (c + 0.5) / 2.0),
        };
        attach_to_head(&mut field, &mut squeezed, &k, &moved, Some(lens));
        assert_eq!(squeezed.attached(), depth.attached());
    }

    #[test]
    fn corners_and_bad_parts() {
        let shape = FieldShape::new(2, 2, 2, 16, 2).unwrap();
        let depth =
            DepthField::from_parts(shape, vec![0.0, 1.0, 2.0, 3.0, 4.0, 4.0, 4.0, 4.0]).unwrap();
        assert_eq!(depth.corner(0, 0, 0), 0.0);
        assert_eq!(depth.corner(0, 1, 1), 1.5);
        assert_eq!(depth.corner(0, 2, 1), 2.0);
        assert_eq!(depth.corner(1, 1, 1), 4.0);
        assert!(DepthField::from_parts(shape, vec![0.0; 7]).is_none());
        assert!(DepthField::from_parts(shape, vec![f32::NAN; 8]).is_none());
    }
}
