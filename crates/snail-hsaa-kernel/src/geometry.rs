//! Rotation-only mapping of pixels between eye views (render → output,
//! output now → output last frame). Same conventions as `snail_ssw`:
//! view space looks down −Z, `+Y` up, pixel centers at `i + 0.5`.

use crate::vec::V3;

/// An eye frustum (tangents of its four half-angles) and its pixel size.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Intrinsics {
    /// `tan(angleLeft)`, negative for a normal frustum.
    pub tan_left: f32,
    pub tan_right: f32,
    pub tan_up: f32,
    /// `tan(angleDown)`, negative for a normal frustum.
    pub tan_down: f32,
    pub width: f32,
    pub height: f32,
}

impl Intrinsics {
    /// View-space ray (z = −1) through continuous pixel `(x, y)`.
    #[inline]
    pub fn ray(&self, x: f32, y: f32) -> V3 {
        let u = x / self.width;
        let v = y / self.height;
        V3::new(
            self.tan_left + u * (self.tan_right - self.tan_left),
            self.tan_up - v * (self.tan_up - self.tan_down),
            -1.0,
        )
    }

    /// Continuous pixel position of view-space direction `d`.
    #[inline]
    pub fn project(&self, d: V3) -> Mapped {
        if d.z > -1e-6 {
            return Mapped::NONE;
        }
        let tx = d.x / -d.z;
        let ty = d.y / -d.z;
        Mapped {
            x: (tx - self.tan_left) / (self.tan_right - self.tan_left) * self.width,
            y: (self.tan_up - ty) / (self.tan_up - self.tan_down) * self.height,
            valid: true,
        }
    }
}

/// A row-major 3×3 rotation.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3 {
    pub r0: V3,
    pub r1: V3,
    pub r2: V3,
}

impl Default for Mat3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat3 {
    pub const IDENTITY: Self = Self {
        r0: V3::new(1.0, 0.0, 0.0),
        r1: V3::new(0.0, 1.0, 0.0),
        r2: V3::new(0.0, 0.0, 1.0),
    };

    /// From rows.
    pub const fn from_rows(m: [[f32; 3]; 3]) -> Self {
        Self {
            r0: V3::from_array(m[0]),
            r1: V3::from_array(m[1]),
            r2: V3::from_array(m[2]),
        }
    }

    #[inline]
    pub fn apply(&self, v: V3) -> V3 {
        V3::new(self.r0.dot(v), self.r1.dot(v), self.r2.dot(v))
    }
}

/// A point mapped into another view; `valid` is false when the direction
/// is behind that view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mapped {
    pub x: f32,
    pub y: f32,
    pub valid: bool,
}

impl Mapped {
    pub const NONE: Self = Self {
        x: 0.0,
        y: 0.0,
        valid: false,
    };
}

/// Pixel mapping `from` view → `to` view: ray through the `from` pixel,
/// rotate by `rel` (from-view → tracking → to-view), project into `to`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Projection {
    pub rel: Mat3,
    pub from: Intrinsics,
    pub to: Intrinsics,
}

impl Projection {
    #[inline]
    pub fn map(&self, x: f32, y: f32) -> Mapped {
        self.to.project(self.rel.apply(self.from.ray(x, y)))
    }

    /// True when `from` and `to` share the same size and frustum and `rel` is
    /// the identity rotation (1:1 unjittered native pass).
    #[inline]
    pub fn is_native_identity(&self) -> bool {
        let eps = 1e-6f32;
        if self.from.width <= 0.0
            || self.from.height <= 0.0
            || self.from.width != self.to.width
            || self.from.height != self.to.height
        {
            return false;
        }
        if (self.from.tan_left - self.to.tan_left).abs() > eps
            || (self.from.tan_right - self.to.tan_right).abs() > eps
            || (self.from.tan_up - self.to.tan_up).abs() > eps
            || (self.from.tan_down - self.to.tan_down).abs() > eps
        {
            return false;
        }
        (self.rel.r0.x - 1.0).abs() <= eps
            && self.rel.r0.y.abs() <= eps
            && self.rel.r0.z.abs() <= eps
            && self.rel.r1.x.abs() <= eps
            && (self.rel.r1.y - 1.0).abs() <= eps
            && self.rel.r1.z.abs() <= eps
            && self.rel.r2.x.abs() <= eps
            && self.rel.r2.y.abs() <= eps
            && (self.rel.r2.z - 1.0).abs() <= eps
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(w: f32, h: f32) -> Intrinsics {
        Intrinsics {
            tan_left: -1.0,
            tan_right: 1.0,
            tan_up: 1.0,
            tan_down: -1.0,
            width: w,
            height: h,
        }
    }

    #[test]
    fn identity_is_a_rescale() {
        let p = Projection {
            rel: Mat3::IDENTITY,
            from: k(100.0, 80.0),
            to: k(500.0, 400.0),
        };
        let m = p.map(10.5, 20.25);
        assert!(m.valid);
        assert!((m.x - 52.5).abs() < 1e-3 && (m.y - 101.25).abs() < 1e-3);
    }

    #[test]
    fn behind_the_view_is_invalid() {
        let flip = Mat3::from_rows([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0]]);
        let p = Projection {
            rel: flip,
            from: k(10.0, 10.0),
            to: k(10.0, 10.0),
        };
        assert!(!p.map(5.0, 5.0).valid);
    }

    #[test]
    fn detects_native_identity_only_when_exact() {
        let base = Projection {
            rel: Mat3::IDENTITY,
            from: k(1600.0, 1792.0),
            to: k(1600.0, 1792.0),
        };
        assert!(base.is_native_identity());

        let mut scaled = base;
        scaled.to = k(1120.0, 1254.0);
        assert!(!scaled.is_native_identity());

        let mut jittered_tan = base;
        jittered_tan.to.tan_left += 0.001;
        jittered_tan.to.tan_right += 0.001;
        assert!(!jittered_tan.is_native_identity());

        let mut rotated = base;
        rotated.rel = Mat3::from_rows([[0.999, 0.01, 0.0], [-0.01, 0.999, 0.0], [0.0, 0.0, 1.0]]);
        assert!(!rotated.is_native_identity());
    }
}
