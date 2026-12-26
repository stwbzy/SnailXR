//! CPU reference of the headset synthesis (plan §2.4): a regular mesh with a
//! vertex per block corner, each displaced by `r · mv`, rasterized over the
//! unwarped frame with a depth test (−|mv| heuristic until PR-10 brings
//! estimated depth). The Vulkan graphics pipeline of PR-8 draws the same
//! mesh; this module defines the expected pixels.
//!
//! Static content (SSW-14): blocks that surely do not move ([`anchor_mask`]:
//! menus, text, walls) are drawn exactly where they were, instead of being
//! stretched by the corners they share with a moving neighbor. The moving
//! side takes the whole deformation: where it advances over an anchor it
//! slides on top of it, and where it leaves one it stretches, so no hole
//! opens.

use crate::depth::{reproject, DepthField};
use crate::field::MotionField;
use crate::geometry::EyeIntrinsics;
use crate::hands::Steered;
use crate::plane::{Plane, PlaneRef};

/// One mesh vertex: where it samples the source and where it lands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MeshVertex {
    /// Source position in frame pixels.
    pub src: [f32; 2],
    /// Destination position in frame pixels.
    pub dst: [f32; 2],
    /// Depth key, larger is nearer: |mv| in encoded pixels, or the inverse
    /// depth when it is known ([`HeadMotion`]).
    pub depth: f32,
}

/// Lowest confidence of a static block that is certain. Flat blocks have
/// confidence 1 at most.
pub const ANCHOR_CONFIDENCE: u8 = 2;
/// Confidence of a static block with sharp detail, such as text.
pub const SHARP_CONFIDENCE: u8 = 3;

/// Blocks drawn exactly in place (SSW-14), in field order (`FieldShape::index`):
/// the certainly static ones, and the ones without a trusted motion that
/// touch a *sharp* static block by a side. The latter are the mixed blocks
/// around a moving object or a laser over a menu: they hold static text too,
/// which must not be dragged along. Over smooth backgrounds a stretched
/// border looks better than a still one, so those blocks keep following.
pub fn anchor_mask(field: &MotionField) -> Vec<bool> {
    let s = field.shape();
    let (gw, gh) = (usize::from(s.grid_w()), usize::from(s.grid_h()));
    let still = |i: usize| field.vectors()[i] == [0, 0];
    let certain = |i: usize| still(i) && field.confidence()[i] >= ANCHOR_CONFIDENCE;
    let sharp = |i: usize| still(i) && field.confidence()[i] >= SHARP_CONFIDENCE;
    let mut mask = Vec::with_capacity(s.blocks());
    for eye in 0..usize::from(s.eyes()) {
        for by in 0..gh {
            for bx in 0..gw {
                let i = s.index(eye, bx, by);
                mask.push(
                    certain(i)
                        || (still(i) || field.confidence()[i] == 0)
                            && (bx > 0 && sharp(i - 1)
                                || bx + 1 < gw && sharp(i + 1)
                                || by > 0 && sharp(i - gw)
                                || by + 1 < gh && sharp(i + gw)),
                );
            }
        }
    }
    mask
}

/// A field with the vectors of the hands in place of their own, if there are any
/// ([`crate::HandField::steer`]).
struct Blocks<'a> {
    field: &'a MotionField,
    anchors: Vec<bool>,
    hands: Option<&'a Steered>,
}

impl<'a> Blocks<'a> {
    fn new(field: &'a MotionField, hands: Option<&'a Steered>) -> Self {
        let mut anchors = anchor_mask(field);
        if let Some(hands) = hands {
            for (anchor, front) in anchors.iter_mut().zip(&hands.front) {
                *anchor &= !front;
            }
        }
        Self {
            field,
            anchors,
            hands,
        }
    }

    /// Vector of a block that follows a hand (never overrides a sharp static anchor).
    fn hand(&self, eye: usize, bx: usize, by: usize) -> Option<[f32; 2]> {
        let index = self.field.shape().index(eye, bx, by);
        if self.anchors[index] {
            return None;
        }
        let hands = self.hands?;
        let v = hands.vectors[index];
        (hands.front[index] || v != self.field.effective_px(eye, bx, by)).then_some(v)
    }

    /// How much nearer corner `(cx, cy)` counts for the hands around it.
    fn nearer(&self, eye: usize, depth: &DepthField, cx: usize, cy: usize) -> f32 {
        let shape = depth.shape();
        let Some(hands) = self.hands.filter(|h| h.front.len() == shape.blocks()) else {
            return 1.0;
        };
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        let (mut sum, mut near) = (0.0, 0.0);
        for by in cy.saturating_sub(1)..(cy + 1).min(gh) {
            for bx in cx.saturating_sub(1)..(cx + 1).min(gw) {
                let i = shape.index(eye, bx, by);
                sum += depth.inverse()[i];
                near += depth.inverse()[i] * if hands.front[i] { HAND_NEARER } else { 1.0 };
            }
        }
        if sum > 0.0 {
            near / sum
        } else {
            1.0
        }
    }

    /// Vector of a block in encoded pixels, if it is trusted.
    fn vector(&self, eye: usize, bx: usize, by: usize) -> Option<[f32; 2]> {
        let trusted = self.field.confidence()[self.field.shape().index(eye, bx, by)] > 0;
        self.hand(eye, bx, by)
            .or_else(|| trusted.then(|| self.field.effective_px(eye, bx, by)))
    }
}

/// Motion of corner `(cx, cy)` as seen by the blocks that are not anchors, in
/// encoded pixels: the mean of the adjacent confident non-anchor blocks,
/// scaled by how much it moves **toward** the adjacent anchors. Moving away
/// from them it is zero (the corner stays attached), across them half.
fn corner_motion(blocks: &Blocks<'_>, eye: usize, cx: usize, cy: usize) -> [f32; 2] {
    let s = blocks.field.shape();
    let (gw, gh) = (usize::from(s.grid_w()), usize::from(s.grid_h()));
    let mut sum = [0f32; 2];
    let mut n = 0f32;
    // Sum of the directions from the corner to the anchors.
    let mut toward = [0f32; 2];
    let mut anchors = false;
    for by in cy.saturating_sub(1)..(cy + 1).min(gh) {
        for bx in cx.saturating_sub(1)..(cx + 1).min(gw) {
            let i = s.index(eye, bx, by);
            if blocks.anchors[i] {
                anchors = true;
                toward[0] += if bx == cx { 1.0 } else { -1.0 };
                toward[1] += if by == cy { 1.0 } else { -1.0 };
            } else if let Some(v) = blocks.vector(eye, bx, by) {
                sum[0] += v[0];
                sum[1] += v[1];
                n += 1.0;
            }
        }
    }
    if n == 0.0 {
        return [0.0; 2];
    }
    let mv = [sum[0] / n, sum[1] / n];
    if !anchors {
        return mv;
    }
    let length = (mv[0] * mv[0] + mv[1] * mv[1]).sqrt()
        * (toward[0] * toward[0] + toward[1] * toward[1]).sqrt();
    if length < 1e-6 {
        return [0.0; 2];
    }
    let cos = (mv[0] * toward[0] + mv[1] * toward[1]) / length;
    let k = (0.5 + cos).clamp(0.0, 1.0);
    [mv[0] * k, mv[1] * k]
}

/// Builds the `(grid_w + 1) × (grid_h + 1)` vertex grid of one eye, row-major.
///
/// `frame_width/height` is the frame being warped and `pixels_per_encoded`
/// its scale relative to the encoded eye (1.0 on the headset, 0.5 for the
/// ½-res luma in the lab). Corner vectors average the adjacent *confident*
/// blocks; corners with none stay put. These are the corners of the blocks
/// that may move: [`mesh_warp`] draws anchors at their source position.
pub fn build_mesh(
    field: &MotionField,
    eye: usize,
    frame_width: usize,
    frame_height: usize,
    pixels_per_encoded: f32,
    ratio: f32,
) -> Vec<MeshVertex> {
    let blocks = Blocks::new(field, None);
    corners(
        &blocks,
        eye,
        [frame_width, frame_height],
        pixels_per_encoded,
        ratio,
    )
}

fn corners(
    blocks: &Blocks<'_>,
    eye: usize,
    [frame_width, frame_height]: [usize; 2],
    pixels_per_encoded: f32,
    ratio: f32,
) -> Vec<MeshVertex> {
    let s = blocks.field.shape();
    let (gw, gh) = (usize::from(s.grid_w()), usize::from(s.grid_h()));
    let block = f32::from(s.block_px()) * pixels_per_encoded;
    let mut out = Vec::with_capacity((gw + 1) * (gh + 1));
    for cy in 0..=gh {
        for cx in 0..=gw {
            let mv = corner_motion(blocks, eye, cx, cy);
            let src = [
                (cx as f32 * block).min(frame_width as f32),
                (cy as f32 * block).min(frame_height as f32),
            ];
            out.push(MeshVertex {
                src,
                dst: [
                    src[0] + ratio * mv[0] * pixels_per_encoded,
                    src[1] + ratio * mv[1] * pixels_per_encoded,
                ],
                depth: (mv[0] * mv[0] + mv[1] * mv[1]).sqrt(),
            });
        }
    }
    out
}

/// How the head moves an eye from the shown frame to the refresh being drawn,
/// and how far everything is.
#[derive(Clone, Copy, Debug)]
pub struct HeadMotion<'a> {
    /// Depth of the shown frame.
    pub depth: &'a DepthField,
    /// Projection of the eye (any resolution; it is rescaled).
    pub intrinsics: EyeIntrinsics,
    /// Eye position at the refresh, metres in the view axes of the shown
    /// frame ([`crate::eye_translation`]).
    pub translation: [f32; 3],
}

/// Default inverse-depth discontinuity threshold (1/m) for V3 mesh cutting.
/// Smooth walls vary by < 0.08 1/m per block; a hand at 0.55 m over a 2.5 m
/// wall jumps by ~1.4 1/m.
pub const DEFAULT_DEPTH_CUT_THRESHOLD: f32 = 0.28;

/// Default inverse-depth tolerance (1/m) when checking whether a reprojected
/// sample in the other eye or temporal history is unoccluded background.
pub const DEFAULT_DEPTH_GATE_TOLERANCE: f32 = 0.22;

/// Rotates 3D vector `v` by Rodrigues axis-angle vector `axis_angle`
/// (`direction = unit axis`, `length = angle in radians`).
pub fn rotate_rodrigues(v: [f32; 3], axis_angle: [f32; 3]) -> [f32; 3] {
    let angle = (axis_angle[0] * axis_angle[0]
        + axis_angle[1] * axis_angle[1]
        + axis_angle[2] * axis_angle[2])
        .sqrt();
    if !angle.is_finite() || angle < 1e-6 {
        return v;
    }
    let k = axis_angle.map(|c| c / angle);
    let (s, c) = angle.sin_cos();
    let dot = k[0] * v[0] + k[1] * v[1] + k[2] * v[2];
    let cross = [
        k[1] * v[2] - k[2] * v[1],
        k[2] * v[0] - k[0] * v[2],
        k[0] * v[1] - k[1] * v[0],
    ];
    let omc = 1.0 - c;
    [
        v[0] * c + cross[0] * s + k[0] * dot * omc,
        v[1] * c + cross[1] * s + k[1] * dot * omc,
        v[2] * c + cross[2] * s + k[2] * dot * omc,
    ]
}

/// Reprojects `pixel` from `from_k` to `to_k` under eye translation `translation`
/// (`E_to - E_from` in view axes) and optional view-space Rodrigues rotation
/// `stick_rotation` (for Reflex-2 local stick-turn warp).
pub fn reproject_with_rotation(
    from_k: &EyeIntrinsics,
    to_k: &EyeIntrinsics,
    pixel: [f32; 2],
    inverse: f32,
    translation: [f32; 3],
    stick_rotation: [f32; 3],
) -> Option<[f32; 2]> {
    let base = from_k.ray(pixel[0], pixel[1]);
    let mut ray = std::array::from_fn(|i| base[i] - translation[i] * inverse);
    if stick_rotation != [0.0; 3] {
        ray = rotate_rodrigues(ray, stick_rotation);
    }
    to_k.project(ray)
}

/// How much nearer than it is a hand counts when choosing what is in front, as
/// in `ssw_warp.vert`. What is really over it is usually much nearer.
pub const HAND_NEARER: f32 = 1.5;

/// Mesh of one eye, ready to draw.
#[derive(Clone, Debug)]
pub struct EyeMesh {
    grid_w: usize,
    /// Corners of the blocks that may move on their own.
    moving: Vec<MeshVertex>,
    /// Corners of the anchors.
    still: Vec<MeshVertex>,
    anchors: Vec<bool>,
    /// Per-quad vertices when V3 depth-cut or stick-turn rotation is active.
    cut_quads: Option<Vec<[MeshVertex; 4]>>,
}

impl EyeMesh {
    /// Mesh of `field` for a `width × height` frame; arguments as in
    /// [`build_mesh`]. With `head`, the field is only what the head does not
    /// explain ([`crate::estimate_compensated`]): the parallax of the real
    /// pose goes underneath, whole and not scaled by `ratio`, and depth
    /// decides what is in front. `hands` are the vectors of
    /// [`crate::HandField::steer`], which take the place of the ones of the field.
    pub fn new(
        field: &MotionField,
        eye: usize,
        [width, height]: [usize; 2],
        pixels_per_encoded: f32,
        ratio: f32,
        head: Option<&HeadMotion<'_>>,
        hands: Option<&Steered>,
    ) -> Self {
        let shape = field.shape();
        let blocks = Blocks::new(field, hands);
        let grid_w = usize::from(shape.grid_w());
        let mut moving = corners(&blocks, eye, [width, height], pixels_per_encoded, ratio);
        let mut still: Vec<_> = moving
            .iter()
            .map(|v| MeshVertex {
                dst: v.src,
                depth: 0.0,
                ..*v
            })
            .collect();
        if let Some(head) = head {
            let k = head.intrinsics.scaled_to(width, height);
            // The field may have been coarsened to fit the budget.
            let finer = usize::from(shape.block_px() / head.depth.shape().block_px());
            for (i, (m, s)) in moving.iter_mut().zip(&mut still).enumerate() {
                let fine = head.depth.shape();
                let cx = (i % (grid_w + 1) * finer).min(usize::from(fine.grid_w()));
                let cy = (i / (grid_w + 1) * finer).min(usize::from(fine.grid_h()));
                let inverse = head.depth.corner(eye, cx, cy);
                let parallax = head.depth.parallax_corner(eye, cx, cy);
                let to = reproject(&k, &k, m.src, parallax, head.translation).unwrap_or(m.src);
                m.dst = [m.dst[0] + to[0] - m.src[0], m.dst[1] + to[1] - m.src[1]];
                s.dst = to;
                let front = inverse * blocks.nearer(eye, head.depth, cx, cy);
                (m.depth, s.depth) = (front, front);
            }
        }
        let first = shape.index(eye, 0, 0);
        Self {
            grid_w,
            moving,
            still,
            anchors: blocks.anchors[first..first + shape.blocks_per_eye()].to_vec(),
            cut_quads: None,
        }
    }

    /// Builds a V3 depth-cut eye mesh (and optional Rodrigues stick-turn
    /// rotation) that matches `ssw_warp.vert` when V3 inpainting is enabled.
    ///
    /// At every corner `(cx, cy)` shared by up to 4 blocks:
    /// - Blocks with different `attached` (head-locked HUD/body vs world) never
    ///   average together.
    /// - Within the same `attached` class, if `d_max - d_min > depth_cut_threshold`,
    ///   the corner splits into two disjoint clusters around `d_mid = (d_min + d_max) / 2`
    ///   so foreground islands and background surfaces each stay 100% crack-free
    ///   while cleanly detaching across the silhouette boundary.
    #[allow(clippy::too_many_arguments)]
    pub fn new_v3(
        field: &MotionField,
        eye: usize,
        [width, height]: [usize; 2],
        pixels_per_encoded: f32,
        ratio: f32,
        head: &HeadMotion<'_>,
        hands: Option<&Steered>,
        depth_cut_threshold: f32,
        stick_rotation: [f32; 3],
    ) -> Self {
        let shape = field.shape();
        let blocks = Blocks::new(field, hands);
        let grid_w = usize::from(shape.grid_w());
        let grid_h = usize::from(shape.grid_h());
        let block = f32::from(shape.block_px()) * pixels_per_encoded;
        let k = head.intrinsics.scaled_to(width, height);
        let finer = usize::from(shape.block_px() / head.depth.shape().block_px()).max(1);
        let depth_shape = head.depth.shape();
        let (dgw, dgh) = (
            usize::from(depth_shape.grid_w()),
            usize::from(depth_shape.grid_h()),
        );

        let block_depth = |bx: usize, by: usize| -> (f32, bool) {
            let dbx = (bx * finer).min(dgw.saturating_sub(1));
            let dby = (by * finer).min(dgh.saturating_sub(1));
            let idx = depth_shape.index(eye, dbx, dby);
            (head.depth.inverse()[idx], head.depth.attached()[idx])
        };

        let mut cut_quads = Vec::with_capacity(grid_w * grid_h);
        for by in 0..grid_h {
            for bx in 0..grid_w {
                let self_idx = shape.index(eye, bx, by);
                let self_anchor = blocks.anchors[self_idx];
                let (d_self, att_self) = block_depth(bx, by);
                let offsets = [(0usize, 0usize), (1, 0), (1, 1), (0, 1)];
                let quad = offsets.map(|(ox, oy)| {
                    let cx = bx + ox;
                    let cy = by + oy;
                    // Gather same-attached neighbors at corner (cx, cy).
                    let mut nbs: [(usize, usize, f32); 4] = [(0, 0, 0.0); 4];
                    let mut nb_count = 0usize;
                    let mut d_min = f32::INFINITY;
                    let mut d_max = f32::NEG_INFINITY;
                    for nby in cy.saturating_sub(1)..(cy + 1).min(grid_h) {
                        for nbx in cx.saturating_sub(1)..(cx + 1).min(grid_w) {
                            let (d, att) = block_depth(nbx, nby);
                            if att == att_self {
                                nbs[nb_count] = (nbx, nby, d);
                                nb_count += 1;
                                d_min = d_min.min(d);
                                d_max = d_max.max(d);
                            }
                        }
                    }
                    let effective_thresh = depth_cut_threshold.max(0.35 * d_max);
                    let split = depth_cut_threshold > 0.0 && (d_max - d_min) > effective_thresh;
                    let d_mid = 0.5 * (d_min + d_max);
                    let self_near = d_self >= d_mid;

                    let mut d_sum = 0.0_f32;
                    let mut near_sum = 0.0_f32;
                    let mut d_n = 0.0_f32;
                    let mut mv_sum = [0.0_f32; 2];
                    let mut mv_n = 0.0_f32;
                    let mut toward = [0.0_f32; 2];
                    let mut has_anchors = false;

                    for &(nbx, nby, d) in &nbs[..nb_count] {
                        if split && (d >= d_mid) != self_near {
                            continue;
                        }
                        d_sum += d;
                        d_n += 1.0;
                        let ni = shape.index(eye, nbx, nby);
                        near_sum += d * if hands.is_some_and(|h| h.front[ni]) {
                            HAND_NEARER
                        } else {
                            1.0
                        };
                        if blocks.anchors[ni] {
                            has_anchors = true;
                            toward[0] += if nbx == cx { 1.0 } else { -1.0 };
                            toward[1] += if nby == cy { 1.0 } else { -1.0 };
                        } else if let Some(v) = blocks.vector(eye, nbx, nby) {
                            mv_sum[0] += v[0];
                            mv_sum[1] += v[1];
                            mv_n += 1.0;
                        }
                    }

                    let inverse = if d_n > 0.0 { d_sum / d_n } else { d_self };
                    let parallax = if att_self { 0.0 } else { inverse };
                    let mv = if self_anchor || mv_n == 0.0 {
                        [0.0; 2]
                    } else {
                        let m = [mv_sum[0] / mv_n, mv_sum[1] / mv_n];
                        if !has_anchors {
                            m
                        } else {
                            let len = (m[0] * m[0] + m[1] * m[1]).sqrt()
                                * (toward[0] * toward[0] + toward[1] * toward[1]).sqrt();
                            if len < 1e-6 {
                                [0.0; 2]
                            } else {
                                let k_att = (0.5 + (m[0] * toward[0] + m[1] * toward[1]) / len)
                                    .clamp(0.0, 1.0);
                                [m[0] * k_att, m[1] * k_att]
                            }
                        }
                    };
                    let src = [
                        (cx as f32 * block).min(width as f32),
                        (cy as f32 * block).min(height as f32),
                    ];
                    let rot = if att_self { [0.0; 3] } else { stick_rotation };
                    let to = reproject_with_rotation(&k, &k, src, parallax, head.translation, rot)
                        .unwrap_or(src);
                    let dst = [
                        to[0] + ratio * mv[0] * pixels_per_encoded,
                        to[1] + ratio * mv[1] * pixels_per_encoded,
                    ];
                    MeshVertex {
                        src,
                        dst,
                        depth: if d_n > 0.0 { near_sum / d_n } else { d_self },
                    }
                });
                cut_quads.push(quad);
            }
        }

        let first = shape.index(eye, 0, 0);
        Self {
            grid_w,
            moving: Vec::new(),
            still: Vec::new(),
            anchors: blocks.anchors[first..first + shape.blocks_per_eye()].to_vec(),
            cut_quads: Some(cut_quads),
        }
    }

    /// Corners of block `(bx, by)`: top left, top right, bottom right and
    /// bottom left.
    pub fn quad(&self, bx: usize, by: usize) -> [MeshVertex; 4] {
        if let Some(quads) = &self.cut_quads {
            return quads[by * self.grid_w + bx];
        }
        let vertices = if self.anchors[by * self.grid_w + bx] {
            &self.still
        } else {
            &self.moving
        };
        let v = |x: usize, y: usize| vertices[y * (self.grid_w + 1) + x];
        [v(bx, by), v(bx + 1, by), v(bx + 1, by + 1), v(bx, by + 1)]
    }

    /// Blocks per row.
    pub const fn grid_w(&self) -> usize {
        self.grid_w
    }

    /// Rows of blocks.
    pub fn grid_h(&self) -> usize {
        self.anchors.len() / self.grid_w
    }
}

/// Synthesizes one eye: `frame` extrapolated by `ratio` source intervals.
pub fn mesh_warp(
    frame: PlaneRef<'_>,
    field: &MotionField,
    eye: usize,
    pixels_per_encoded: f32,
    ratio: f32,
) -> Plane {
    let size = [frame.width(), frame.height()];
    let mesh = EyeMesh::new(field, eye, size, pixels_per_encoded, ratio, None, None);
    draw_mesh(frame, &mesh)
}

/// Draws `mesh` over the unwarped frame.
pub fn draw_mesh(frame: PlaneRef<'_>, mesh: &EyeMesh) -> Plane {
    let mut out = frame.to_owned();
    let mut zbuf = vec![-1.0f32; frame.width() * frame.height()];
    for by in 0..mesh.grid_h() {
        for bx in 0..mesh.grid_w() {
            let [a, b, c, d] = mesh.quad(bx, by);
            for tri in [[a, b, c], [a, c, d]] {
                raster_triangle(frame, &mut out, &mut zbuf, tri);
            }
        }
    }
    out
}

/// Inputs for V3 disocclusion inpainting on holes uncovered by a depth-cut mesh.
#[derive(Clone, Copy, Debug)]
pub struct InpaintContext<'a> {
    /// Depth field of the current frame (both eyes).
    pub depth: &'a DepthField,
    /// Eye index (`0` = left, `1` = right).
    pub eye: usize,
    /// Intrinsics of this eye (rescaled automatically to `frame` dimensions).
    pub intrinsics: EyeIntrinsics,
    /// Eye movement from source frame to target refresh (`E_target - E_src`), view axes.
    pub head_moved: [f32; 3],
    /// Rodrigues view-space rotation applied to non-attached world blocks.
    pub stick_rotation: [f32; 3],
    /// Tier 1 (stereo): `(other_eye_plane, other_intrinsics, E_other_src - E_target)`.
    pub other_eye: Option<(PlaneRef<'a>, EyeIntrinsics, [f32; 3])>,
    /// Tier 2 (temporal): `(history_eye_plane, history_depth, E_hist_src - E_target)`.
    pub history: Option<(PlaneRef<'a>, &'a DepthField, [f32; 3])>,
    /// Depth-gate tolerance in `1/m` for rejecting foreground occluders in Tier 1 & 2.
    pub depth_gate_tolerance: f32,
}

/// Hole-fill statistics from [`draw_mesh_inpainted`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct InpaintStats {
    pub holes: usize,
    pub filled_other_eye: usize,
    pub filled_history: usize,
    pub filled_bg_pull: usize,
}

/// Draws a V3 depth-cut `mesh` and fills uncovered disocclusion holes in order:
/// 1. Stereo other-eye reprojection (with depth-occlusion gate);
/// 2. Temporal background history cache (with depth-occlusion gate);
/// 3. Background-only neighbor pull (never stretches foreground objects).
pub fn draw_mesh_inpainted(
    frame: PlaneRef<'_>,
    mesh: &EyeMesh,
    ctx: &InpaintContext<'_>,
) -> (Plane, InpaintStats) {
    let (width, height) = (frame.width(), frame.height());
    let mut out = frame.to_owned();
    let mut zbuf = vec![-1.0f32; width * height];
    for by in 0..mesh.grid_h() {
        for bx in 0..mesh.grid_w() {
            let [a, b, c, d] = mesh.quad(bx, by);
            for tri in [[a, b, c], [a, c, d]] {
                raster_triangle(frame, &mut out, &mut zbuf, tri);
            }
        }
    }

    let mut stats = InpaintStats::default();
    let k = ctx.intrinsics.scaled_to(width, height);
    let dshape = ctx.depth.shape();
    let (dgw, dgh) = (usize::from(dshape.grid_w()), usize::from(dshape.grid_h()));
    let inv_block_x = dgw as f32 / width.max(1) as f32;
    let inv_block_y = dgh as f32 / height.max(1) as f32;
    let inv_stick = ctx.stick_rotation.map(|c| -c);
    let other_eye_idx = 1 - ctx.eye.min(1);
    let has_other_depth = usize::from(dshape.eyes()) > other_eye_idx;

    let sample_depth_at = |field: &DepthField, eye_idx: usize, px: f32, py: f32| -> (f32, bool) {
        let s = field.shape();
        let gw = usize::from(s.grid_w());
        let gh = usize::from(s.grid_h());
        let bx = ((px / width.max(1) as f32 * gw as f32).floor() as isize)
            .clamp(0, gw.saturating_sub(1) as isize) as usize;
        let by = ((py / height.max(1) as f32 * gh as f32).floor() as isize)
            .clamp(0, gh.saturating_sub(1) as isize) as usize;
        let idx = s.index(eye_idx, bx, by);
        (field.inverse()[idx], field.attached()[idx])
    };

    for y in 0..height {
        for x in 0..width {
            if zbuf[y * width + x] >= 0.0 {
                continue;
            }
            stats.holes += 1;
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            let cbx =
                ((px * inv_block_x).floor() as isize).clamp(0, dgw.saturating_sub(1) as isize);
            let cby =
                ((py * inv_block_y).floor() as isize).clamp(0, dgh.saturating_sub(1) as isize);

            // Estimate background inverse depth (minimum non-attached depth in
            // 3×3 + ±2 horizontal window so wide hand sweeps still see the wall).
            let mut d_bg = f32::INFINITY;
            let mut bg_block = (cbx as usize, cby as usize);
            let offsets: [(isize, isize); 11] = [
                (0, 0),
                (-1, 0),
                (1, 0),
                (0, -1),
                (0, 1),
                (-1, -1),
                (1, -1),
                (-1, 1),
                (1, 1),
                (-2, 0),
                (2, 0),
            ];
            for (ox, oy) in offsets {
                let bx = (cbx + ox).clamp(0, dgw.saturating_sub(1) as isize) as usize;
                let by = (cby + oy).clamp(0, dgh.saturating_sub(1) as isize) as usize;
                let idx = dshape.index(ctx.eye, bx, by);
                if !ctx.depth.attached()[idx] {
                    let d = ctx.depth.inverse()[idx];
                    if d < d_bg {
                        d_bg = d;
                        bg_block = (bx, by);
                    }
                }
            }
            if !d_bg.is_finite() {
                d_bg = 0.0;
            }

            // Undo stick-turn rotation on the target pixel ray before querying
            // current-frame other-eye / temporal-history sources.
            let unrot_px = if inv_stick != [0.0; 3] {
                reproject_with_rotation(&k, &k, [px, py], 0.0, [0.0; 3], inv_stick)
                    .unwrap_or([px, py])
            } else {
                [px, py]
            };

            // Tier 1: Stereo other-eye reprojection with occlusion depth gate.
            if let Some((other_plane, other_k_raw, other_shift)) = ctx.other_eye {
                let other_k = other_k_raw.scaled_to(other_plane.width(), other_plane.height());
                if let Some([ox, oy]) =
                    reproject_with_rotation(&k, &other_k, unrot_px, d_bg, other_shift, [0.0; 3])
                {
                    let in_bounds = ox >= 1.0
                        && ox <= (other_plane.width().saturating_sub(2)) as f32
                        && oy >= 1.0
                        && oy <= (other_plane.height().saturating_sub(2)) as f32;
                    if in_bounds {
                        let ok_depth = if has_other_depth {
                            let (d_o, att_o) = sample_depth_at(ctx.depth, other_eye_idx, ox, oy);
                            !att_o && d_o <= d_bg + ctx.depth_gate_tolerance
                        } else {
                            true
                        };
                        if ok_depth {
                            *out.at_mut(x, y) =
                                other_plane.sample_sharp(ox, oy).round().clamp(0.0, 255.0) as u8;
                            stats.filled_other_eye += 1;
                            continue;
                        }
                    }
                }
            }

            // Tier 2: Temporal background history cache with occlusion depth gate.
            if let Some((hist_plane, hist_depth, hist_shift)) = ctx.history {
                let hist_k = ctx
                    .intrinsics
                    .scaled_to(hist_plane.width(), hist_plane.height());
                if let Some([hx, hy]) =
                    reproject_with_rotation(&k, &hist_k, unrot_px, d_bg, hist_shift, [0.0; 3])
                {
                    let in_bounds = hx >= 1.0
                        && hx <= (hist_plane.width().saturating_sub(2)) as f32
                        && hy >= 1.0
                        && hy <= (hist_plane.height().saturating_sub(2)) as f32;
                    if in_bounds {
                        let scale_x = width.max(1) as f32 / hist_plane.width().max(1) as f32;
                        let scale_y = height.max(1) as f32 / hist_plane.height().max(1) as f32;
                        let (d_h, att_h) =
                            sample_depth_at(hist_depth, ctx.eye, hx * scale_x, hy * scale_y);
                        if !att_h && d_h <= d_bg + ctx.depth_gate_tolerance {
                            *out.at_mut(x, y) =
                                hist_plane.sample_sharp(hx, hy).round().clamp(0.0, 255.0) as u8;
                            stats.filled_history += 1;
                            continue;
                        }
                    }
                }
            }

            // Tier 3: Background-only pull preserving local sub-block texture
            // continuity (never collapses a hole to a single constant pixel).
            let src_shift = ctx.head_moved.map(|c| -c);
            let bg_shift_x = (bg_block.0 as f32 - cbx as f32) / inv_block_x;
            let bg_shift_y = (bg_block.1 as f32 - cby as f32) / inv_block_y;
            let mut sx = (px + bg_shift_x).clamp(0.5, width.saturating_sub(1) as f32);
            let mut sy = (py + bg_shift_y).clamp(0.5, height.saturating_sub(1) as f32);
            if let Some([rx, ry]) =
                reproject_with_rotation(&k, &k, unrot_px, d_bg, src_shift, [0.0; 3])
            {
                let (d_here, att_here) = sample_depth_at(ctx.depth, ctx.eye, rx, ry);
                if !att_here && d_here <= d_bg + ctx.depth_gate_tolerance {
                    sx = rx;
                    sy = ry;
                }
            }
            *out.at_mut(x, y) = frame.sample_sharp(sx, sy).round().clamp(0.0, 255.0) as u8;
            stats.filled_bg_pull += 1;
        }
    }

    (out, stats)
}

fn raster_triangle(frame: PlaneRef<'_>, out: &mut Plane, zbuf: &mut [f32], tri: [MeshVertex; 3]) {
    let (width, height) = (out.width(), out.height());
    let [p0, p1, p2] = tri.map(|t| t.dst);
    let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p2[0] - p0[0]) * (p1[1] - p0[1]);
    if area.abs() < 1e-6 {
        return;
    }
    let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
    let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
    let max_x = (p0[0].max(p1[0]).max(p2[0]).ceil().max(0.0) as usize).min(width);
    let max_y = (p0[1].max(p1[1]).max(p2[1]).ceil().max(0.0) as usize).min(height);
    const EDGE: f32 = -1e-4;
    for y in min_y..max_y {
        for x in min_x..max_x {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let w0 = ((p1[0] - px) * (p2[1] - py) - (p2[0] - px) * (p1[1] - py)) / area;
            let w1 = ((p2[0] - px) * (p0[1] - py) - (p0[0] - px) * (p2[1] - py)) / area;
            let w2 = 1.0 - w0 - w1;
            if w0 < EDGE || w1 < EDGE || w2 < EDGE {
                continue;
            }
            let depth = w0 * tri[0].depth + w1 * tri[1].depth + w2 * tri[2].depth;
            let i = y * width + x;
            if depth <= zbuf[i] {
                continue;
            }
            zbuf[i] = depth;
            let sx = w0 * tri[0].src[0] + w1 * tri[1].src[0] + w2 * tri[2].src[0];
            let sy = w0 * tri[0].src[1] + w1 * tri[1].src[1] + w2 * tri[2].src[1];
            *out.at_mut(x, y) = frame.sample_sharp(sx, sy).round().clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::{FieldShape, MotionField};
    use crate::testscene::textured;

    fn uniform(shape: FieldShape, v: [i8; 2]) -> MotionField {
        let mut field = MotionField::zeroed(shape);
        for eye in 0..usize::from(shape.eyes()) {
            for by in 0..usize::from(shape.grid_h()) {
                for bx in 0..usize::from(shape.grid_w()) {
                    field.set(eye, bx, by, v, 3);
                }
            }
        }
        field
    }

    #[test]
    fn zero_field_or_zero_ratio_is_identity() {
        let frame = textured(64, 48, [0.0, 0.0], 1);
        let shape = FieldShape::covering(1, 64, 48, 16, 2).unwrap();
        assert_eq!(
            mesh_warp(frame.view(), &MotionField::zeroed(shape), 0, 1.0, 0.5),
            frame
        );
        assert_eq!(
            mesh_warp(frame.view(), &uniform(shape, [8, 2]), 0, 1.0, 0.0),
            frame
        );
    }

    #[test]
    fn uniform_motion_shifts_by_ratio_times_vector() {
        let frame = textured(64, 48, [0.0, 0.0], 2);
        let shape = FieldShape::covering(1, 64, 48, 16, 2).unwrap();
        // 4 encoded px right, 2 down (quant 2), half an interval → (2, 1).
        let out = mesh_warp(frame.view(), &uniform(shape, [8, 4]), 0, 1.0, 0.5);
        for y in 4..44 {
            for x in 4..60 {
                assert_eq!(
                    out.view().at(x, y),
                    frame.view().at(x - 2, y - 1),
                    "({x},{y})"
                );
            }
        }
        // Uncovered left/top strip keeps the original pixels.
        assert_eq!(out.view().at(0, 20), frame.view().at(0, 20));
    }

    #[test]
    fn a_coarsened_field_keeps_the_depth_in_its_place() {
        let fine = FieldShape::covering(1, 128, 96, 16, 2).unwrap();
        let mut inverse = vec![0.5; fine.blocks()];
        inverse[fine.index(0, 6, 4)] = 3.0;
        let depth = DepthField::from_parts(fine, inverse).unwrap();
        let head = HeadMotion {
            depth: &depth,
            intrinsics: EyeIntrinsics {
                tan_left: -1.0,
                tan_right: 1.0,
                tan_up: 0.75,
                tan_down: -0.75,
                width: 128,
                height: 96,
            },
            translation: [0.02, 0.0, 0.0],
        };
        let mesh =
            |field: &MotionField| EyeMesh::new(field, 0, [128, 96], 1.0, 0.5, Some(&head), None);
        let field = uniform(fine, [0, 0]);
        let (own, coarse) = (mesh(&field), mesh(&field.coarsen().unwrap()));
        for (bx, by) in (0..12).map(|i| (i % 4, i / 4)) {
            assert_eq!(coarse.quad(bx, by)[0], own.quad(2 * bx, 2 * by)[0]);
        }
    }

    #[test]
    fn pixels_per_encoded_scales_the_mesh() {
        let frame = textured(32, 24, [0.0, 0.0], 3);
        let shape = FieldShape::covering(1, 64, 48, 16, 2).unwrap();
        // 8 encoded px → 4 frame px at half resolution, ratio 0.5 → 2 px.
        let out = mesh_warp(frame.view(), &uniform(shape, [16, 0]), 0, 0.5, 0.5);
        for y in 2..22 {
            for x in 4..30 {
                assert_eq!(out.view().at(x, y), frame.view().at(x - 2, y));
            }
        }
    }

    #[test]
    fn mesh_corners_ignore_unconfident_blocks_and_faster_motion_wins() {
        let shape = FieldShape::new(1, 2, 1, 16, 2).unwrap();
        let mut field = MotionField::zeroed(shape);
        field.set(0, 0, 0, [4, 0], 3);
        field.set(0, 1, 0, [40, 0], 0);
        let mesh = build_mesh(&field, 0, 32, 16, 1.0, 1.0);
        assert_eq!(mesh.len(), 6);
        assert_eq!(mesh[1].dst, [18.0, 0.0]); // shared corner: only block 0 counts
        assert_eq!(mesh[2].dst, [32.0, 0.0]); // corner of the unconfident block stays
        assert_eq!(mesh[0].depth, 2.0);
    }

    #[test]
    fn static_blocks_are_never_deformed_by_a_moving_neighbor() {
        let frame = textured(112, 48, [0.0, 0.0], 5);
        let shape = FieldShape::covering(1, 112, 48, 16, 2).unwrap();
        let mut field = uniform(shape, [0, 0]);
        // Columns 2 and 3 move 12 px right.
        for by in 0..3 {
            field.set(0, 2, by, [24, 0], 3);
            field.set(0, 3, by, [24, 0], 3);
        }
        for ratio in [0.5, 1.0, 1.5] {
            let out = mesh_warp(frame.view(), &field, 0, 1.0, ratio);
            let shift = (12.0 * ratio) as usize;
            for y in 0..48 {
                // Behind the object, and ahead beyond its reach: untouched.
                for x in (0..32).chain(64 + shift..112) {
                    assert_eq!(out.view().at(x, y), frame.view().at(x, y), "({x},{y})");
                }
                // The leading block slides rigidly over the static one.
                for x in 48 + shift + 1..64 + shift - 1 {
                    assert_eq!(out.view().at(x, y), frame.view().at(x - shift, y));
                }
            }
        }
    }

    #[test]
    fn corners_follow_motion_toward_anchors_and_stay_when_it_leaves_them() {
        let shape = FieldShape::new(1, 3, 1, 16, 2).unwrap();
        let mut field = uniform(shape, [0, 0]);
        field.set(0, 1, 0, [8, 0], 3);
        assert_eq!(anchor_mask(&field), [true, false, true]);
        let mesh = build_mesh(&field, 0, 48, 16, 1.0, 1.0);
        assert_eq!(mesh[1].dst[0], 16.0, "trailing corner attached");
        assert_eq!(mesh[2].dst[0], 36.0, "leading corner moves 4 px");
        // Flat static blocks (confidence 1) are not anchors: plain mean.
        field.set(0, 0, 0, [0, 0], 1);
        let mesh = build_mesh(&field, 0, 48, 16, 1.0, 1.0);
        assert_eq!(anchor_mask(&field), [false, false, true]);
        assert_eq!(mesh[1].dst[0], 18.0);
    }

    #[test]
    fn untrusted_blocks_stay_next_to_static_ones_and_follow_inside_an_object() {
        let shape = FieldShape::new(1, 7, 3, 16, 2).unwrap();
        let mut field = uniform(shape, [0, 0]);
        for by in 0..3 {
            for bx in 2..7 {
                field.set(0, bx, by, [16, 0], 3);
            }
        }
        field.set(0, 2, 1, [0, 0], 0); // object edge over the static menu
        field.set(0, 4, 1, [0, 0], 0); // failed match inside the object
        let mask = anchor_mask(&field);
        assert!(mask[shape.index(0, 2, 1)]);
        assert!(!mask[shape.index(0, 4, 1)]);
        // Over a smooth static background the edge follows the object.
        field.set(0, 1, 1, [0, 0], 2);
        let mask = anchor_mask(&field);
        assert!(mask[shape.index(0, 1, 1)] && !mask[shape.index(0, 2, 1)]);
    }

    #[test]
    fn v3_depth_cut_is_watertight_on_smooth_walls_and_cleanly_cuts_foreground_cliffs() {
        let shape = FieldShape::new(2, 8, 6, 16, 2).unwrap();
        let field = MotionField::zeroed(shape);
        let k = EyeIntrinsics::symmetric(1.0, 128, 96);

        // 1) Smooth slanted wall: inverse depth varies by 0.05 per block (< 0.28).
        let mut smooth_inv = vec![0.3; shape.blocks()];
        for by in 0..6 {
            for bx in 0..8 {
                smooth_inv[shape.index(0, bx, by)] = 0.25 + 0.04 * bx as f32;
            }
        }
        let smooth_depth = DepthField::from_parts(shape, smooth_inv).unwrap();
        let head = HeadMotion {
            depth: &smooth_depth,
            intrinsics: k,
            translation: [0.04, 0.0, 0.0],
        };
        let mesh = EyeMesh::new_v3(
            &field,
            0,
            [128, 96],
            1.0,
            0.0,
            &head,
            None,
            DEFAULT_DEPTH_CUT_THRESHOLD,
            [0.0; 3],
        );
        // Adjacent quads must share exact corner positions on smooth gradients (0 cracks).
        for by in 0..6 {
            for bx in 0..7 {
                let left = mesh.quad(bx, by);
                let right = mesh.quad(bx + 1, by);
                assert!((left[1].dst[0] - right[0].dst[0]).abs() < 1e-4);
                assert!((left[2].dst[0] - right[3].dst[0]).abs() < 1e-4);
            }
        }

        // 2) Foreground pillar at 0.5 m (inv=2.0) over 3.0 m wall (inv=0.33):
        // the wall quad adjacent to the pillar must NOT get dragged by the pillar's depth.
        let mut cliff_inv = vec![0.33; shape.blocks()];
        for by in 1..5 {
            for bx in 3..5 {
                cliff_inv[shape.index(0, bx, by)] = 2.0;
            }
        }
        let cliff_depth = DepthField::from_parts(shape, cliff_inv).unwrap();
        let cliff_head = HeadMotion {
            depth: &cliff_depth,
            intrinsics: k,
            translation: [0.05, 0.0, 0.0],
        };
        let cliff_mesh = EyeMesh::new_v3(
            &field,
            0,
            [128, 96],
            1.0,
            0.0,
            &cliff_head,
            None,
            DEFAULT_DEPTH_CUT_THRESHOLD,
            [0.0; 3],
        );
        // Wall block (2, 2) right edge stays at wall parallax (~1 px), while
        // pillar block (3, 2) left edge moves by foreground parallax (~6.4 px).
        let wall_q = cliff_mesh.quad(2, 2);
        let fg_q = cliff_mesh.quad(3, 2);
        assert!(
            (wall_q[1].dst[0] - fg_q[0].dst[0]).abs() > 4.0,
            "expected clean depth cut separation, got wall={:?} vs fg={:?}",
            wall_q[1].dst,
            fg_q[0].dst
        );
    }

    #[test]
    fn v3_inpaint_fills_horizontal_holes_from_other_eye_and_vertical_from_history() {
        // 256x192 with 8-px blocks gives realistic VR block-to-disparity ratio
        // (~2.5 blocks of stereo disparity at 0.45 m, matching Quest 1280x1440 / 32 px).
        let (w, h) = (256usize, 192usize);
        let block = 8usize;
        let shape =
            FieldShape::new(2, (w / block) as u8, (h / block) as u8, block as u8, 2).unwrap();
        let k = EyeIntrinsics::symmetric(1.0, w, h);
        let ipd = 0.064_f32;
        let bg_z = 3.0_f32;
        let fg_z = 0.45_f32;

        // Render synthetic stereo frame: rich patterned wall + bright foreground card
        let render = |eye_pos: [f32; 3]| -> Plane {
            Plane::from_fn(w, h, |x, y| {
                let tx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
                let ty = 1.0 - (y as f32 + 0.5) / h as f32 * 2.0;
                let fx = eye_pos[0] + tx * fg_z;
                let fy = eye_pos[1] + ty * fg_z;
                if (-0.12..=0.12).contains(&fx) && (-0.12..=0.12).contains(&fy) {
                    230
                } else {
                    let bx = ((eye_pos[0] + tx * bg_z) * 14.0).floor() as i32;
                    let by = ((eye_pos[1] + ty * bg_z) * 14.0).floor() as i32;
                    if (bx + by).rem_euclid(2) == 0 {
                        55
                    } else {
                        165
                    }
                }
            })
            .unwrap()
        };

        let build_depth = |head_offset: [f32; 3]| -> DepthField {
            let mut inv = vec![1.0 / bg_z; shape.blocks()];
            for eye in 0..2 {
                let ex = head_offset[0] + if eye == 0 { -ipd * 0.5 } else { ipd * 0.5 };
                let ey = head_offset[1];
                for by in 0..usize::from(shape.grid_h()) {
                    for bx in 0..usize::from(shape.grid_w()) {
                        let tx = ((bx as f32 + 0.5) * block as f32) / w as f32 * 2.0 - 1.0;
                        let ty = 1.0 - ((by as f32 + 0.5) * block as f32) / h as f32 * 2.0;
                        let fx = ex + tx * fg_z;
                        let fy = ey + ty * fg_z;
                        if (-0.12..=0.12).contains(&fx) && (-0.12..=0.12).contains(&fy) {
                            inv[shape.index(eye, bx, by)] = 1.0 / fg_z;
                        }
                    }
                }
            }
            DepthField::from_parts(shape, inv).unwrap()
        };

        let left_src = render([-ipd * 0.5, 0.0, 0.0]);
        let right_src = render([ipd * 0.5, 0.0, 0.0]);
        let depth = build_depth([0.0; 3]);
        let field = MotionField::zeroed(shape);

        // Horizontal sway right by 5 cm: opens a disocclusion hole on the right
        // edge of the foreground card that the right eye already sees directly.
        let head_sway = [0.05, 0.0, 0.0];
        let head = HeadMotion {
            depth: &depth,
            intrinsics: k,
            translation: head_sway,
        };
        let mesh = EyeMesh::new_v3(
            &field,
            0,
            [w, h],
            1.0,
            0.0,
            &head,
            None,
            DEFAULT_DEPTH_CUT_THRESHOLD,
            [0.0; 3],
        );
        let target_truth = render([-ipd * 0.5 + head_sway[0], 0.0, 0.0]);
        let v2_mesh = EyeMesh::new(&field, 0, [w, h], 1.0, 0.0, Some(&head), None);
        let v2_out = draw_mesh(left_src.view(), &v2_mesh);
        let (v3_out, stats) = draw_mesh_inpainted(
            left_src.view(),
            &mesh,
            &InpaintContext {
                depth: &depth,
                eye: 0,
                intrinsics: k,
                head_moved: head_sway,
                stick_rotation: [0.0; 3],
                other_eye: Some((right_src.view(), k, [ipd - head_sway[0], 0.0, 0.0])),
                history: None,
                depth_gate_tolerance: DEFAULT_DEPTH_GATE_TOLERANCE,
            },
        );
        assert!(
            stats.holes > 100,
            "expected disocclusion holes, got {stats:?}"
        );
        assert!(
            stats.filled_other_eye > stats.holes / 2,
            "expected stereo other-eye to fill majority of horizontal holes: {stats:?}"
        );
        let psnr_v2 = crate::plane::psnr(target_truth.view(), v2_out.view(), 8);
        let psnr_v3 = crate::plane::psnr(target_truth.view(), v3_out.view(), 8);
        assert!(
            psnr_v3 > psnr_v2 + 1.5,
            "expected V3 to beat V2 on horizontal disocclusion: v2={psnr_v2:.2} dB, v3={psnr_v3:.2} dB"
        );

        // Vertical bob down by 5 cm: stereo IPD cannot see under the card,
        // so temporal history from a frame 5 cm lower fills the gap.
        let hist_src = render([-ipd * 0.5, -0.05, 0.0]);
        let hist_depth = build_depth([0.0, -0.05, 0.0]);
        let head_bob = [0.0, -0.05, 0.0];
        let bob_head = HeadMotion {
            depth: &depth,
            intrinsics: k,
            translation: head_bob,
        };
        let bob_mesh = EyeMesh::new_v3(
            &field,
            0,
            [w, h],
            1.0,
            0.0,
            &bob_head,
            None,
            DEFAULT_DEPTH_CUT_THRESHOLD,
            [0.0; 3],
        );
        let (_, bob_stats) = draw_mesh_inpainted(
            left_src.view(),
            &bob_mesh,
            &InpaintContext {
                depth: &depth,
                eye: 0,
                intrinsics: k,
                head_moved: head_bob,
                stick_rotation: [0.0; 3],
                other_eye: Some((right_src.view(), k, [ipd, -head_bob[1], 0.0])),
                history: Some((hist_src.view(), &hist_depth, [0.0, 0.0, 0.0])),
                depth_gate_tolerance: DEFAULT_DEPTH_GATE_TOLERANCE,
            },
        );
        assert!(
            bob_stats.filled_history > 50,
            "expected temporal history to fill vertical disocclusion holes: {bob_stats:?}"
        );
    }

    #[test]
    fn rodrigues_stick_rotation_moves_world_while_keeping_attached_hud_pinned() {
        let shape = FieldShape::new(1, 4, 4, 16, 2).unwrap();
        let mut attached = vec![false; shape.blocks()];
        // Mark block (1, 1) as head-attached HUD.
        attached[shape.index(0, 1, 1)] = true;
        let depth = DepthField::with_attached(shape, vec![0.5; shape.blocks()], attached);
        let field = MotionField::zeroed(shape);
        let k = EyeIntrinsics::symmetric(1.0, 64, 64);
        let head = HeadMotion {
            depth: &depth,
            intrinsics: k,
            translation: [0.0; 3],
        };
        let yaw = 0.1_f32; // ~5.7 deg around +Y
        let mesh = EyeMesh::new_v3(
            &field,
            0,
            [64, 64],
            1.0,
            0.0,
            &head,
            None,
            DEFAULT_DEPTH_CUT_THRESHOLD,
            [0.0, yaw, 0.0],
        );
        let hud_q = mesh.quad(1, 1);
        for v in hud_q {
            assert!(
                (v.dst[0] - v.src[0]).abs() < 1e-4 && (v.dst[1] - v.src[1]).abs() < 1e-4,
                "attached HUD corner moved under stick yaw: {v:?}"
            );
        }
        let world_q = mesh.quad(3, 3);
        let shifted = world_q[0].dst[0] - world_q[0].src[0];
        assert!(
            shifted.abs() > 2.5,
            "world corner did not rotate under stick yaw: shift={shifted}"
        );
    }
}
