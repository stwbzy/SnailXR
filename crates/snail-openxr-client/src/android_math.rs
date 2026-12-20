//! Pure quaternion math helpers shared by the Android OpenXR runtime and host tests.
#![forbid(unsafe_code)]

/// Normalizes an `[x, y, z, w]` quaternion, returning `None` for non-finite or near-zero inputs.
pub(crate) fn quat_normalize_xyzw(q: [f32; 4]) -> Option<[f32; 4]> {
    if !q.iter().all(|v| v.is_finite()) {
        return None;
    }
    let norm_sq: f32 = q.iter().map(|v| v * v).sum();
    if norm_sq < 1e-12 {
        return None;
    }
    let inv = norm_sq.sqrt().recip();
    Some(q.map(|v| v * inv))
}

/// Hamilton product of two `[x, y, z, w]` quaternions.
pub(crate) fn quat_mul_xyzw(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Rotates a 3D vector `v` by unit `[x, y, z, w]` quaternion `q`.
pub(crate) fn quat_rotate_xyzw(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let tx = 2.0 * (q[1] * v[2] - q[2] * v[1]);
    let ty = 2.0 * (q[2] * v[0] - q[0] * v[2]);
    let tz = 2.0 * (q[0] * v[1] - q[1] * v[0]);
    [
        v[0] + q[3] * tx + (q[1] * tz - q[2] * ty),
        v[1] + q[3] * ty + (q[2] * tx - q[0] * tz),
        v[2] + q[3] * tz + (q[0] * ty - q[1] * tx),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quat_normalize_rejects_zero_and_non_finite() {
        assert_eq!(quat_normalize_xyzw([0.0; 4]), None);
        assert_eq!(quat_normalize_xyzw([f32::NAN, 0.0, 0.0, 1.0]), None);
        assert_eq!(quat_normalize_xyzw([f32::INFINITY, 0.0, 0.0, 1.0]), None);
        let q = quat_normalize_xyzw([0.0, 0.0, 0.0, 2.0]).unwrap();
        assert!((q[3] - 1.0).abs() < 1e-6);
    }

    #[test]
    fn quat_mul_and_rotate_90_deg_yaw() {
        let half = core::f32::consts::FRAC_PI_4;
        let yaw90 = [0.0, half.sin(), 0.0, half.cos()];
        let rotated = quat_rotate_xyzw(yaw90, [0.0, 0.0, -1.0]);
        assert!((rotated[0] - (-1.0)).abs() < 1e-5);
        assert!(rotated[1].abs() < 1e-5);
        assert!(rotated[2].abs() < 1e-5);

        let yaw180 = quat_mul_xyzw(yaw90, yaw90);
        let flipped = quat_rotate_xyzw(yaw180, [0.0, 0.0, -1.0]);
        assert!(flipped[0].abs() < 1e-5);
        assert!((flipped[2] - 1.0).abs() < 1e-5);
    }
}
