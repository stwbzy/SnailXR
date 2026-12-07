//! Where a pixel of one eye view lands in another, by rotation only. Used to
//! place the render samples in the output (render → output) and to fetch the
//! history (output now → output last frame).

use snail_hsaa_kernel::{Intrinsics, Mat3, Projection};
use snail_ssw::{EyeIntrinsics, Quat};

/// An eye image: its orientation (view → tracking, like `snail_core::Pose`)
/// and its frustum/resolution.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeView {
    /// Rotation from this view's space into tracking space.
    pub orientation: Quat,
    /// Frustum tangents and pixel size.
    pub intrinsics: EyeIntrinsics,
}

impl EyeView {
    /// View with a given orientation and frustum.
    pub const fn new(orientation: Quat, intrinsics: EyeIntrinsics) -> Self {
        Self {
            orientation,
            intrinsics,
        }
    }
}

/// Precomputed pixel mapping `from` → `to`.
#[derive(Clone, Copy, Debug)]
pub struct ViewMap {
    projection: Projection,
}

/// The kernel's form of an eye frustum.
pub fn kernel_intrinsics(k: &EyeIntrinsics) -> Intrinsics {
    Intrinsics {
        tan_left: k.tan_left,
        tan_right: k.tan_right,
        tan_up: k.tan_up,
        tan_down: k.tan_down,
        width: k.width as f32,
        height: k.height as f32,
    }
}

impl ViewMap {
    /// Mapping of continuous pixel coordinates of `from` into `to`.
    pub fn new(from: &EyeView, to: &EyeView) -> Self {
        // from-view → tracking → to-view.
        let rel = to.orientation.conjugate() * from.orientation;
        Self {
            projection: Projection {
                rel: Mat3::from_rows(rel.matrix()),
                from: kernel_intrinsics(&from.intrinsics),
                to: kernel_intrinsics(&to.intrinsics),
            },
        }
    }

    /// The mapping as the kernel (and the GPU parameter buffer) holds it.
    pub const fn projection(&self) -> Projection {
        self.projection
    }

    /// `true` when both views share orientation and frustum shape, so the
    /// mapping is a pure scale (lets callers skip work).
    pub fn is_identity_rotation(&self) -> bool {
        let m = self.projection.rel;
        (m.r0.x - 1.0).abs() < 1e-7 && (m.r1.y - 1.0).abs() < 1e-7 && (m.r2.z - 1.0).abs() < 1e-7
    }

    /// Continuous coordinates in `to` of the `from` point `(x, y)`, or
    /// `None` when that direction is behind the `to` view.
    #[inline]
    pub fn map(&self, x: f32, y: f32) -> Option<[f32; 2]> {
        let m = self.projection.map(x, y);
        m.valid.then_some([m.x, m.y])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_orientation_is_a_pure_rescale() {
        let k = EyeIntrinsics::symmetric(1.0, 100, 80);
        let a = EyeView::new(Quat::IDENTITY, k);
        let b = EyeView::new(Quat::IDENTITY, k.scaled_to(500, 400));
        let map = ViewMap::new(&a, &b);
        assert!(map.is_identity_rotation());
        let p = map.map(10.5, 20.25).unwrap();
        assert!((p[0] - 52.5).abs() < 1e-3 && (p[1] - 101.25).abs() < 1e-3);
    }

    #[test]
    fn round_trip_through_a_rotation() {
        let k = EyeIntrinsics::symmetric(1.0, 200, 200);
        let a = EyeView::new(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.05), k);
        let b = EyeView::new(Quat::from_axis_angle([1.0, 0.0, 0.0], -0.03), k);
        let there = ViewMap::new(&a, &b).map(70.0, 130.0).unwrap();
        let back = ViewMap::new(&b, &a).map(there[0], there[1]).unwrap();
        assert!((back[0] - 70.0).abs() < 1e-2 && (back[1] - 130.0).abs() < 1e-2);
        // Turning the head left (+yaw) moves content to the right.
        let left = EyeView::new(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.05), k);
        let ahead = EyeView::new(Quat::IDENTITY, k);
        let p = ViewMap::new(&ahead, &left).map(100.0, 100.0).unwrap();
        assert!(p[0] > 100.0);
    }
}
