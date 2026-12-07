//! Tiny vector types and the YCoCg transform.

use core::ops::{Add, Mul, Sub};

use crate::Math;

/// Three floats: an RGB or YCoCg colour, or a direction.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Two floats: a pixel position or a motion vector.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V2 {
    pub x: f32,
    pub y: f32,
}

impl V3 {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn splat(v: f32) -> Self {
        Self::new(v, v, v)
    }

    #[inline]
    pub const fn from_array(a: [f32; 3]) -> Self {
        Self::new(a[0], a[1], a[2])
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    /// Component-wise product.
    #[inline]
    pub fn mul_v(self, o: Self) -> Self {
        Self::new(self.x * o.x, self.y * o.y, self.z * o.z)
    }

    #[inline]
    pub fn min(self, o: Self) -> Self {
        Self::new(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }

    #[inline]
    pub fn max(self, o: Self) -> Self {
        Self::new(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }

    /// Component-wise clamp into `lo..=hi`.
    #[inline]
    pub fn clamp(self, lo: Self, hi: Self) -> Self {
        self.max(lo).min(hi)
    }

    #[inline]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
}

impl V2 {
    pub const ZERO: Self = Self::new(0.0, 0.0);

    #[inline]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[inline]
    pub fn length_squared(self) -> f32 {
        self.x * self.x + self.y * self.y
    }
}

impl Add for V3 {
    type Output = Self;
    #[inline]
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl Sub for V3 {
    type Output = Self;
    #[inline]
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl Mul<f32> for V3 {
    type Output = Self;
    #[inline]
    fn mul(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}

/// RGB to YCoCg (`Y` in `0..=1`, `Co`/`Cg` in `−0.5..=0.5`). Luma and the
/// two chroma axes decorrelate game content well, so an axis-aligned box
/// around a neighbourhood describes "colours that belong here" tightly.
#[inline]
pub fn rgb_to_ycocg(c: V3) -> V3 {
    V3::new(
        0.25 * c.x + 0.5 * c.y + 0.25 * c.z,
        0.5 * c.x - 0.5 * c.z,
        -0.25 * c.x + 0.5 * c.y - 0.25 * c.z,
    )
}

/// Inverse of [`rgb_to_ycocg`].
#[inline]
pub fn ycocg_to_rgb(c: V3) -> V3 {
    let t = c.x - c.z;
    V3::new(t + c.y, c.x + c.z, t - c.y)
}

/// Fast reversible perceptual transform (`sqrt`, approximate gamma-2 EOTF)
/// so dark shadows and bright highlights receive balanced weight when
/// inputs are linear light.
#[inline]
pub fn to_perceptual<M: Math>(c: V3) -> V3 {
    V3::new(
        M::sqrt(c.x.max(0.0)),
        M::sqrt(c.y.max(0.0)),
        M::sqrt(c.z.max(0.0)),
    )
}

/// Exact inverse of [`to_perceptual`].
#[inline]
pub fn from_perceptual(c: V3) -> V3 {
    let x = c.x.max(0.0);
    let y = c.y.max(0.0);
    let z = c.z.max(0.0);
    V3::new(x * x, y * y, z * z)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestMath;

    #[test]
    fn ycocg_round_trips() {
        for c in [
            V3::new(0.0, 0.0, 0.0),
            V3::new(1.0, 1.0, 1.0),
            V3::new(0.9, 0.1, 0.4),
        ] {
            let back = ycocg_to_rgb(rgb_to_ycocg(c));
            assert!((back - c).dot(back - c) < 1e-12, "{c:?} → {back:?}");
        }
    }

    #[test]
    fn perceptual_round_trips() {
        for v in [0.0f32, 0.02, 0.5, 0.8, 1.0] {
            let c = V3::new(v, (v * 0.5).min(1.0), (1.0 - v).max(0.0));
            let back = from_perceptual(to_perceptual::<TestMath>(c));
            assert!((back - c).dot(back - c) < 1e-12, "{c:?} → {back:?}");
        }
    }
}
