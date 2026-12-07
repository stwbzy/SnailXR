//! What the GPU kernel reads per eye and frame besides [`Params`]: where the
//! eye's render sits in the texture the game submitted.

use crate::pixel::Params;

/// One eye's rectangle in the submitted texture. Render pixel `(x, y)` is
/// texel `(x0 + step_x·x, y0 + step_y·y)`; a step is `-1` when the game's UV
/// bounds run backwards along that axis (a flipped image).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SourceRegion {
    pub x0: i32,
    pub y0: i32,
    pub step_x: i32,
    pub step_y: i32,
}

impl Default for SourceRegion {
    fn default() -> Self {
        Self::WHOLE
    }
}

impl SourceRegion {
    /// The whole texture, upright.
    pub const WHOLE: Self = Self {
        x0: 0,
        y0: 0,
        step_x: 1,
        step_y: 1,
    };

    /// Texel column of render column `x`.
    #[inline]
    pub fn texel_x(&self, x: u32) -> i32 {
        self.x0.wrapping_add(self.step_x.wrapping_mul(x as i32))
    }

    /// Texel row of render row `y`.
    #[inline]
    pub fn texel_y(&self, y: u32) -> i32 {
        self.y0.wrapping_add(self.step_y.wrapping_mul(y as i32))
    }
}

/// The GPU kernel's parameter block (binding 0): the frame's [`Params`] and
/// the eye's [`SourceRegion`]. Only 4-byte fields, so `repr(C)` is also its
/// std430 layout.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuFrame {
    pub params: Params,
    pub source: SourceRegion,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_walk_the_texture_both_ways() {
        let upright = SourceRegion {
            x0: 10,
            y0: 4,
            step_x: 1,
            step_y: 1,
        };
        assert_eq!((upright.texel_x(0), upright.texel_y(3)), (10, 7));
        let flipped = SourceRegion {
            x0: 10,
            y0: 99,
            step_x: 1,
            step_y: -1,
        };
        assert_eq!((flipped.texel_x(5), flipped.texel_y(0)), (15, 99));
        assert_eq!(flipped.texel_y(99), 0);
    }
}
