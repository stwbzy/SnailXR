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
    hands: Option<&'a [[f32; 2]]>,
}

impl<'a> Blocks<'a> {
    fn new(field: &'a MotionField, hands: Option<&'a [[f32; 2]]>) -> Self {
        let mut blocks = Self {
            field,
            anchors: anchor_mask(field),
            hands,
        };
        let s = field.shape();
        let grid_w = usize::from(s.grid_w());
        for i in 0..s.blocks() {
            let (eye, at) = (i / s.blocks_per_eye(), i % s.blocks_per_eye());
            if blocks.hand(eye, at % grid_w, at / grid_w).is_some() {
                blocks.anchors[i] = false;
            }
        }
        blocks
    }

    /// Vector of a block that follows a hand.
    fn hand(&self, eye: usize, bx: usize, by: usize) -> Option<[f32; 2]> {
        let v = self.hands?[self.field.shape().index(eye, bx, by)];
        (v != self.field.effective_px(eye, bx, by)).then_some(v)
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

/// Mesh of one eye, ready to draw.
#[derive(Clone, Debug)]
pub struct EyeMesh {
    grid_w: usize,
    /// Corners of the blocks that may move on their own.
    moving: Vec<MeshVertex>,
    /// Corners of the anchors.
    still: Vec<MeshVertex>,
    anchors: Vec<bool>,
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
        hands: Option<&[[f32; 2]]>,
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
                (m.depth, s.depth) = (inverse, inverse);
            }
        }
        let first = shape.index(eye, 0, 0);
        Self {
            grid_w,
            moving,
            still,
            anchors: blocks.anchors[first..first + shape.blocks_per_eye()].to_vec(),
        }
    }

    /// Corners of block `(bx, by)`: top left, top right, bottom right and
    /// bottom left.
    pub fn quad(&self, bx: usize, by: usize) -> [MeshVertex; 4] {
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
}
