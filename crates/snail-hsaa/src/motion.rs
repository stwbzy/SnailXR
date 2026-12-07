//! Scene motion that head rotation does not explain, per block, in output
//! pixels. In the server it comes from the SSW estimator (`ssw_motion.comp`),
//! which measures it on frames already compensated for head rotation.
//!
//! Convention (same as `snail_ssw::MotionField`): content that was at `p` in
//! the previous frame (re-rendered with the current orientation) is at
//! `p + v` now. So the history for the current pixel `p` is fetched at
//! `p − v`, then rotated into the previous view.

use snail_ssw::{MotionField, MAX_CONFIDENCE};

/// Block grid of motion vectors and confidences.
#[derive(Clone, Debug, PartialEq)]
pub struct MotionGrid {
    grid_w: usize,
    grid_h: usize,
    block_px: f32,
    vectors: Vec<[f32; 2]>,
    confidence: Vec<f32>,
    dilated_activity: Vec<f32>,
}

impl MotionGrid {
    /// Grid of `grid_w × grid_h` blocks of `block_px` output pixels. Returns
    /// `None` on an empty grid, a non-positive block or mismatched lengths.
    pub fn new(
        grid_w: usize,
        grid_h: usize,
        block_px: f32,
        vectors: Vec<[f32; 2]>,
        confidence: Vec<f32>,
    ) -> Option<Self> {
        let n = grid_w.checked_mul(grid_h)?;
        if n == 0 || block_px <= 0.0 || vectors.len() != n || confidence.len() != n {
            return None;
        }
        let confidence = confidence.into_iter().map(|c| c.clamp(0.0, 1.0)).collect();
        let mut dilated_activity = vec![0.0f32; n];
        for by in 0..grid_h {
            for bx in 0..grid_w {
                let mut m2 = 0.0f32;
                let y0 = by.saturating_sub(1);
                let y1 = (by + 1).min(grid_h - 1);
                let x0 = bx.saturating_sub(1);
                let x1 = (bx + 1).min(grid_w - 1);
                for ny in y0..=y1 {
                    for nx in x0..=x1 {
                        let v = vectors[ny * grid_w + nx];
                        m2 = m2.max(v[0] * v[0] + v[1] * v[1]);
                    }
                }
                dilated_activity[by * grid_w + bx] = m2.sqrt();
            }
        }
        Some(Self {
            grid_w,
            grid_h,
            block_px,
            vectors,
            confidence,
            dilated_activity,
        })
    }

    /// One eye of an SSW field. `output_per_field_px` converts the field's
    /// encoded-eye pixels into HSAA output pixels (1.0 when HSAA writes the
    /// stream canvas the field was measured on).
    pub fn from_ssw(field: &MotionField, eye: usize, output_per_field_px: f32) -> Option<Self> {
        let shape = field.shape();
        if eye >= usize::from(shape.eyes()) {
            return None;
        }
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        let mut vectors = Vec::with_capacity(gw * gh);
        let mut confidence = Vec::with_capacity(gw * gh);
        for by in 0..gh {
            for bx in 0..gw {
                let v = field.effective_px(eye, bx, by);
                vectors.push(v.map(|c| c * output_per_field_px));
                let c = field.confidence()[shape.index(eye, bx, by)];
                confidence.push(f32::from(c) / f32::from(MAX_CONFIDENCE));
            }
        }
        Self::new(
            gw,
            gh,
            f32::from(shape.block_px()) * output_per_field_px,
            vectors,
            confidence,
        )
    }

    /// Largest motion magnitude in the block under `(x, y)` and its eight
    /// neighbours: a dilated "does anything move near here" test, so object
    /// edges that only partly cover a block still count as moving.
    pub fn activity(&self, x: f32, y: f32) -> f32 {
        snail_hsaa_kernel::motion_activity::<crate::StdMath, _>(self, x, y)
    }

    /// Vector and confidence at continuous output coordinates, bilinear
    /// between block centers.
    pub fn at(&self, x: f32, y: f32) -> ([f32; 2], f32) {
        let s = snail_hsaa_kernel::motion_at::<crate::StdMath, _>(self, x, y);
        ([s.vector.x, s.vector.y], s.confidence)
    }

    /// Grid size in blocks.
    pub const fn grid_size(&self) -> (usize, usize) {
        (self.grid_w, self.grid_h)
    }

    /// Block side in output pixels.
    pub const fn block_px(&self) -> f32 {
        self.block_px
    }

    /// Vectors, row-major.
    pub fn vectors(&self) -> &[[f32; 2]] {
        &self.vectors
    }

    /// Confidences (`0..=1`), row-major.
    pub fn confidences(&self) -> &[f32] {
        &self.confidence
    }

    /// Pre-dilated 3×3 motion/disocclusion activity (output px), row-major.
    pub fn dilated_activities(&self) -> &[f32] {
        &self.dilated_activity
    }
}

impl snail_hsaa_kernel::MotionBlocks for MotionGrid {
    #[inline]
    fn grid_w(&self) -> u32 {
        self.grid_w as u32
    }
    #[inline]
    fn grid_h(&self) -> u32 {
        self.grid_h as u32
    }
    #[inline]
    fn block_px(&self) -> f32 {
        self.block_px
    }
    #[inline]
    fn block(&self, bx: u32, by: u32) -> snail_hsaa_kernel::MotionSample {
        let idx = by as usize * self.grid_w + bx as usize;
        let v = self.vectors[idx];
        snail_hsaa_kernel::MotionSample {
            vector: snail_hsaa_kernel::V2::new(v[0], v[1]),
            confidence: self.confidence[idx],
            activity: self.dilated_activity[idx],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_ssw::FieldShape;

    #[test]
    fn rejects_inconsistent_grids() {
        assert!(MotionGrid::new(0, 2, 8.0, vec![], vec![]).is_none());
        assert!(MotionGrid::new(2, 2, 8.0, vec![[0.0; 2]; 3], vec![1.0; 4]).is_none());
        assert!(MotionGrid::new(1, 1, 0.0, vec![[0.0; 2]], vec![1.0]).is_none());
    }

    #[test]
    fn interpolates_between_block_centers() {
        let g = MotionGrid::new(2, 1, 10.0, vec![[0.0, 0.0], [4.0, -2.0]], vec![1.0, 0.0]).unwrap();
        assert_eq!(g.at(5.0, 5.0), ([0.0, 0.0], 1.0));
        assert_eq!(g.at(15.0, 5.0), ([4.0, -2.0], 0.0));
        let (v, c) = g.at(10.0, 5.0);
        assert!((v[0] - 2.0).abs() < 1e-6 && (c - 0.5).abs() < 1e-6);
        // Outside the grid it clamps to the border blocks.
        assert_eq!(g.at(-50.0, 99.0).0, [0.0, 0.0]);
        // Activity is dilated: the still block next to a moving one is active.
        let g3 = MotionGrid::new(
            4,
            1,
            10.0,
            vec![[0.0; 2], [0.0; 2], [0.0; 2], [3.0, 4.0]],
            vec![1.0; 4],
        )
        .unwrap();
        assert_eq!(g3.activity(5.0, 5.0), 0.0);
        assert_eq!(g3.activity(25.0, 5.0), 5.0);
    }

    #[test]
    fn converts_an_ssw_field() {
        let shape = FieldShape::new(2, 4, 3, 16, 4).unwrap();
        let mut field = MotionField::zeroed(shape);
        field.set(1, 2, 1, [8, -4], 3);
        let g = MotionGrid::from_ssw(&field, 1, 1.0).unwrap();
        let (v, c) = g.at(2.0 * 16.0 + 8.0, 16.0 + 8.0);
        assert_eq!(v, field.effective_px(1, 2, 1));
        assert!((c - 1.0).abs() < 1e-6);
        assert!(MotionGrid::from_ssw(&field, 2, 1.0).is_none());
    }
}
