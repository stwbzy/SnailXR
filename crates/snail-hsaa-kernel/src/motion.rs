//! Scene motion from a block grid (in output pixels; content at `p − v`
//! last frame is at `p` now). The 4th component carries the pre-dilated 3×3
//! motion/disocclusion activity so per-pixel HSAA only reads 4 blocks instead
//! of 13.

use crate::geometry::Projection;
use crate::source::SourceRegion;
use crate::vec::V2;
use crate::Math;

/// A block grid of motion vectors, confidences (`0..=1`), and pre-dilated
/// 3×3 activity (output pixels).
pub trait MotionBlocks {
    fn grid_w(&self) -> u32;
    fn grid_h(&self) -> u32;
    /// Block side in output pixels.
    fn block_px(&self) -> f32;
    /// Vector, confidence (`0..=1`), and pre-dilated 3×3 activity (output px)
    /// of block `(bx, by)`, in range.
    fn block(&self, bx: u32, by: u32) -> MotionSample;
}

/// A motion grid that is never read (`Params::HAS_MOTION` unset).
pub struct NoMotion;

impl MotionBlocks for NoMotion {
    fn grid_w(&self) -> u32 {
        1
    }
    fn grid_h(&self) -> u32 {
        1
    }
    fn block_px(&self) -> f32 {
        1.0
    }
    fn block(&self, _: u32, _: u32) -> MotionSample {
        MotionSample {
            vector: V2::ZERO,
            confidence: 1.0,
            activity: 0.0,
        }
    }
}

/// Vector, confidence, and pre-dilated 3×3 activity at a point/block.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MotionSample {
    pub vector: V2,
    pub confidence: f32,
    pub activity: f32,
}

/// Vector, confidence, and pre-dilated activity at continuous output `(x, y)`:
/// vector/confidence bilinear between block centers; activity from the nearest
/// containing block of those 4 loaded blocks (zero extra reads).
pub fn motion_at<M: Math, B: MotionBlocks>(b: &B, x: f32, y: f32) -> MotionSample {
    let gw = b.grid_w();
    let gh = b.grid_h();
    let gx = (x / b.block_px() - 0.5).max(0.0).min((gw - 1) as f32);
    let gy = (y / b.block_px() - 0.5).max(0.0).min((gh - 1) as f32);
    let x0f = M::floor(gx);
    let y0f = M::floor(gy);
    let x0 = x0f as u32;
    let y0 = y0f as u32;
    let x1 = (x0 + 1).min(gw - 1);
    let y1 = (y0 + 1).min(gh - 1);
    let tx = gx - x0f;
    let ty = gy - y0f;
    let w00 = (1.0 - tx) * (1.0 - ty);
    let w10 = tx * (1.0 - ty);
    let w01 = (1.0 - tx) * ty;
    let w11 = tx * ty;
    let b00 = b.block(x0, y0);
    let b10 = b.block(x1, y0);
    let b01 = b.block(x0, y1);
    let b11 = b.block(x1, y1);
    let activity = if ty < 0.5 {
        if tx < 0.5 {
            b00.activity
        } else {
            b10.activity
        }
    } else if tx < 0.5 {
        b01.activity
    } else {
        b11.activity
    };
    MotionSample {
        vector: V2::new(
            w00 * b00.vector.x + w10 * b10.vector.x + w01 * b01.vector.x + w11 * b11.vector.x,
            w00 * b00.vector.y + w10 * b10.vector.y + w01 * b01.vector.y + w11 * b11.vector.y,
        ),
        confidence: w00 * b00.confidence
            + w10 * b10.confidence
            + w01 * b01.confidence
            + w11 * b11.confidence,
        activity,
    }
}

/// Pre-dilated 3×3 motion activity (output px) for the block containing `(x, y)`.
pub fn motion_activity<M: Math, B: MotionBlocks>(b: &B, x: f32, y: f32) -> f32 {
    let gw = b.grid_w() as i32;
    let gh = b.grid_h() as i32;
    let bx = (M::floor(x / b.block_px()).max(0.0) as i32).min(gw - 1);
    let by = (M::floor(y / b.block_px()).max(0.0) as i32).min(gh - 1);
    b.block(bx as u32, by as u32).activity
}

/// Dimensions of one eye's pre-HSAA GPU motion pyramid and output block grid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MotionGridGeometry {
    pub l0_width: u32,
    pub l0_height: u32,
    pub l1_width: u32,
    pub l1_height: u32,
    pub l2_width: u32,
    pub l2_height: u32,
    pub grid_w: u32,
    pub grid_h: u32,
    pub l0_scale: f32,
    pub block_px: f32,
}

/// Derives the fixed GPU motion pyramid & block grid geometry purely from
/// the stream's output eye dimensions (immune to Auto-DRS render scale changes).
pub fn motion_grid_geometry(output_w: u32, output_h: u32) -> MotionGridGeometry {
    let l0_scale_u = if output_w >= 512 && output_h >= 512 {
        4
    } else if output_w >= 128 && output_h >= 128 {
        2
    } else {
        1
    };
    let l0_width = output_w.div_ceil(l0_scale_u).max(4);
    let l0_height = output_h.div_ceil(l0_scale_u).max(4);
    let l1_width = l0_width.div_ceil(2).max(2);
    let l1_height = l0_height.div_ceil(2).max(2);
    let l2_width = l1_width.div_ceil(2).max(1);
    let l2_height = l1_height.div_ceil(2).max(1);
    let grid_w = l0_width.div_ceil(8).max(1);
    let grid_h = l0_height.div_ceil(8).max(1);
    let l0_scale = l0_scale_u as f32;
    let block_px = (8 * l0_scale_u) as f32;
    MotionGridGeometry {
        l0_width,
        l0_height,
        l1_width,
        l1_height,
        l2_width,
        l2_height,
        grid_w,
        grid_h,
        l0_scale,
        block_px,
    }
}

/// GPU parameter block for the pre-HSAA motion estimator shaders (std430,
/// plain 4-byte fields without padding).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MotionFrame {
    pub to_render: Projection,
    pub to_previous: Projection,
    pub source: SourceRegion,
    pub output_width: u32,
    pub output_height: u32,
    pub l0_width: u32,
    pub l0_height: u32,
    pub l1_width: u32,
    pub l1_height: u32,
    pub l2_width: u32,
    pub l2_height: u32,
    pub grid_w: u32,
    pub grid_h: u32,
    pub l0_scale: f32,
    pub flags: u32,
    pub source_inv_w: f32,
    pub source_inv_h: f32,
}

impl MotionFrame {
    /// A previous L0 pyramid exists and `to_previous` is valid.
    pub const HAS_PREV: u32 = 1;
    /// Source texture is linear light; convert to perceptual before YCoCg.
    pub const LINEAR_INPUT: u32 = 2;
    /// Previous frame produced a valid motion field to seed coarse search.
    pub const HAS_TEMPORAL: u32 = 4;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestMath;

    /// 3×2 grid of 8 px blocks, one moving block at (2, 1).
    struct Grid;

    impl Grid {
        fn raw_vector(&self, bx: u32, by: u32) -> V2 {
            if (bx, by) == (2, 1) {
                V2::new(4.0, -3.0)
            } else {
                V2::ZERO
            }
        }
    }

    impl MotionBlocks for Grid {
        fn grid_w(&self) -> u32 {
            3
        }
        fn grid_h(&self) -> u32 {
            2
        }
        fn block_px(&self) -> f32 {
            8.0
        }
        fn block(&self, bx: u32, by: u32) -> MotionSample {
            let mut m2 = 0.0f32;
            let mut j = -1i32;
            while j <= 1 {
                let ny = by as i32 + j;
                let mut i = -1i32;
                while i <= 1 {
                    let nx = bx as i32 + i;
                    if (0..3).contains(&nx) && (0..2).contains(&ny) {
                        m2 = m2.max(self.raw_vector(nx as u32, ny as u32).length_squared());
                    }
                    i += 1;
                }
                j += 1;
            }
            MotionSample {
                vector: self.raw_vector(bx, by),
                confidence: bx as f32 * 0.5,
                activity: TestMath::sqrt(m2),
            }
        }
    }

    #[test]
    fn interpolates_between_block_centers() {
        let s = motion_at::<TestMath, _>(&Grid, 16.0, 12.0);
        // Halfway from (1,1) to (2,1) horizontally, on row 1 exactly.
        assert!((s.vector.x - 2.0).abs() < 1e-6 && (s.vector.y + 1.5).abs() < 1e-6);
        assert!((s.confidence - 0.75).abs() < 1e-6);
    }

    #[test]
    fn activity_reaches_neighbouring_blocks() {
        assert!((motion_activity::<TestMath, _>(&Grid, 12.0, 4.0) - 5.0).abs() < 1e-6);
        assert_eq!(motion_activity::<TestMath, _>(&Grid, -50.0, 4.0), 0.0);
        for y in [-10.0f32, 0.0, 3.9, 4.0, 7.9, 8.0, 12.0, 15.9, 25.0] {
            for x in [-50.0f32, 0.0, 4.0, 7.9, 8.0, 12.0, 15.9, 16.0, 23.9, 40.0] {
                let via_at = motion_at::<TestMath, _>(&Grid, x, y).activity;
                let via_act = motion_activity::<TestMath, _>(&Grid, x, y);
                assert!(
                    (via_at - via_act).abs() < 1e-6,
                    "mismatch at ({x}, {y}): motion_at={via_at}, motion_activity={via_act}"
                );
            }
        }
    }

    #[test]
    fn motion_grid_geometry_scales_with_output() {
        let g = motion_grid_geometry(1600, 1792);
        assert_eq!((g.l0_width, g.l0_height), (400, 448));
        assert_eq!((g.l1_width, g.l1_height), (200, 224));
        assert_eq!((g.l2_width, g.l2_height), (100, 112));
        assert_eq!((g.grid_w, g.grid_h), (50, 56));
        assert_eq!((g.l0_scale, g.block_px), (4.0, 32.0));

        let g_med = motion_grid_geometry(384, 384);
        assert_eq!((g_med.l0_width, g_med.l0_height), (192, 192));
        assert_eq!((g_med.grid_w, g_med.grid_h), (24, 24));
        assert_eq!((g_med.l0_scale, g_med.block_px), (2.0, 16.0));

        let g_small = motion_grid_geometry(120, 104);
        assert_eq!((g_small.l0_width, g_small.l0_height), (120, 104));
        assert_eq!((g_small.grid_w, g_small.grid_h), (15, 13));
        assert_eq!((g_small.l0_scale, g_small.block_px), (1.0, 8.0));
    }
}
