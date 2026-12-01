//! Minimal 3D math for body estimation: vectors, quaternions and rigid transforms.
//!
//! Coordinates follow SnailXR (`snail_core::Pose`): right-handed, +X right, +Y up,
//! -Z forward, metres. Quaternions are unit `[x, y, z, w]`. Yaw is the rotation
//! about +Y, counter-clockwise seen from above, and yaw `0` faces -Z.

use core::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

use snail_core::Pose;

/// Below this length a direction is considered degenerate.
pub const EPSILON: f32 = 1.0e-6;

/// Three-component vector.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self::new(0.0, 0.0, 0.0);
    pub const UP: Self = Self::new(0.0, 1.0, 0.0);
    pub const DOWN: Self = Self::new(0.0, -1.0, 0.0);
    pub const FORWARD: Self = Self::new(0.0, 0.0, -1.0);
    pub const BACK: Self = Self::new(0.0, 0.0, 1.0);
    pub const RIGHT: Self = Self::new(1.0, 0.0, 0.0);

    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    pub const fn from_array(a: [f32; 3]) -> Self {
        Self::new(a[0], a[1], a[2])
    }

    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    pub fn cross(self, o: Self) -> Self {
        Self::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    pub fn length_squared(self) -> f32 {
        self.dot(self)
    }

    pub fn length(self) -> f32 {
        self.length_squared().sqrt()
    }

    pub fn distance(self, o: Self) -> f32 {
        (self - o).length()
    }

    /// Unit vector, or `fallback` when the length is degenerate or not finite.
    pub fn normalize_or(self, fallback: Self) -> Self {
        let len = self.length();
        if len.is_finite() && len > EPSILON {
            self / len
        } else {
            fallback
        }
    }

    /// Projection onto the floor plane (y = 0).
    pub fn horizontal(self) -> Self {
        Self::new(self.x, 0.0, self.z)
    }

    pub fn lerp(self, o: Self, t: f32) -> Self {
        self + (o - self) * t
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    /// Component-wise clamp of the length to `max`.
    pub fn clamp_length(self, max: f32) -> Self {
        let len = self.length();
        if len > max && len > EPSILON {
            self * (max / len)
        } else {
            self
        }
    }

    /// Yaw of a horizontal direction (`0` = -Z), or `None` when it is vertical.
    pub fn yaw(self) -> Option<f32> {
        if !self.is_finite() {
            return None;
        }
        let h = self.horizontal();
        if h.length_squared() <= EPSILON * EPSILON {
            None
        } else {
            Some((-h.x).atan2(-h.z))
        }
    }

    /// Horizontal unit direction for `yaw` (`0` = -Z).
    pub fn from_yaw(yaw: f32) -> Self {
        let (s, c) = yaw.sin_cos();
        Self::new(-s, 0.0, -c)
    }
}

impl Add for Vec3 {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}

impl AddAssign for Vec3 {
    fn add_assign(&mut self, o: Self) {
        *self = *self + o;
    }
}

impl Sub for Vec3 {
    type Output = Self;
    fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}

impl SubAssign for Vec3 {
    fn sub_assign(&mut self, o: Self) {
        *self = *self - o;
    }
}

impl Mul<f32> for Vec3 {
    type Output = Self;
    fn mul(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }
}

impl Div<f32> for Vec3 {
    type Output = Self;
    fn div(self, s: f32) -> Self {
        Self::new(self.x / s, self.y / s, self.z / s)
    }
}

impl Neg for Vec3 {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z)
    }
}

/// Unit quaternion `[x, y, z, w]`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    pub const IDENTITY: Self = Self::new(0.0, 0.0, 0.0, 1.0);

    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    pub const fn from_array(a: [f32; 4]) -> Self {
        Self::new(a[0], a[1], a[2], a[3])
    }

    pub const fn to_array(self) -> [f32; 4] {
        [self.x, self.y, self.z, self.w]
    }

    /// Rotation of `angle` radians about `axis` (normalized internally).
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Self {
        let a = axis.normalize_or(Vec3::UP);
        let (s, c) = (angle * 0.5).sin_cos();
        Self::new(a.x * s, a.y * s, a.z * s, c)
    }

    /// Rotation about +Y.
    pub fn from_yaw(yaw: f32) -> Self {
        Self::from_axis_angle(Vec3::UP, yaw)
    }

    /// Shortest rotation taking unit direction `from` to unit direction `to`.
    pub fn from_rotation_arc(from: Vec3, to: Vec3) -> Self {
        let f = from.normalize_or(Vec3::FORWARD);
        let t = to.normalize_or(Vec3::FORWARD);
        let d = f.dot(t);
        if d >= 1.0 - 1.0e-6 {
            return Self::IDENTITY;
        }
        if d <= -1.0 + 1.0e-6 {
            // Opposite: rotate half a turn about any axis perpendicular to `f`.
            let axis = f.cross(Vec3::RIGHT).normalize_or_else(|| f.cross(Vec3::UP));
            return Self::from_axis_angle(axis, core::f32::consts::PI);
        }
        let c = f.cross(t);
        Self::new(c.x, c.y, c.z, 1.0 + d).normalize()
    }

    /// Orientation whose local -Z maps to `forward` and local +Y is as close as
    /// possible to `up`. Degenerate inputs fall back to identity axes.
    pub fn look_rotation(forward: Vec3, up: Vec3) -> Self {
        let f = forward.normalize_or(Vec3::FORWARD);
        let mut r = f.cross(up);
        if r.length_squared() <= 1.0e-8 {
            // `up` parallel to `forward`: pick any perpendicular right axis.
            r = f.cross(Vec3::BACK);
            if r.length_squared() <= 1.0e-8 {
                r = f.cross(Vec3::RIGHT);
            }
        }
        let r = r.normalize_or(Vec3::RIGHT);
        let u = r.cross(f);
        Self::from_basis(r, u, -f)
    }

    /// Orientation whose local +Y maps to `up` exactly and local -Z is as close
    /// as possible to `forward`. When they are parallel, `fallback_right` gives
    /// the local +X instead.
    pub fn from_up_forward(up: Vec3, forward: Vec3, fallback_right: Vec3) -> Self {
        let u = up.normalize_or(Vec3::UP);
        let mut r = forward.cross(u);
        if r.length_squared() <= 1.0e-6 {
            r = fallback_right - u * fallback_right.dot(u);
        }
        let r = r.normalize_or_else(|| u.cross(Vec3::BACK));
        let f = u.cross(r);
        Self::from_basis(r, u, -f)
    }

    /// Quaternion from an orthonormal basis given as the images of +X, +Y, +Z.
    pub fn from_basis(x_axis: Vec3, y_axis: Vec3, z_axis: Vec3) -> Self {
        let (m00, m01, m02) = (x_axis.x, y_axis.x, z_axis.x);
        let (m10, m11, m12) = (x_axis.y, y_axis.y, z_axis.y);
        let (m20, m21, m22) = (x_axis.z, y_axis.z, z_axis.z);
        let trace = m00 + m11 + m22;
        let q = if trace > 0.0 {
            let s = (trace + 1.0).sqrt() * 2.0;
            Self::new((m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, 0.25 * s)
        } else if m00 > m11 && m00 > m22 {
            let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
            Self::new(0.25 * s, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s)
        } else if m11 > m22 {
            let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
            Self::new((m01 + m10) / s, 0.25 * s, (m12 + m21) / s, (m02 - m20) / s)
        } else {
            let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
            Self::new((m02 + m20) / s, (m12 + m21) / s, 0.25 * s, (m10 - m01) / s)
        };
        q.normalize()
    }

    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z + self.w * o.w
    }

    pub fn length(self) -> f32 {
        self.dot(self).sqrt()
    }

    /// Unit quaternion, or identity when degenerate or not finite.
    pub fn normalize(self) -> Self {
        let len = self.length();
        if len.is_finite() && len > EPSILON {
            Self::new(self.x / len, self.y / len, self.z / len, self.w / len)
        } else {
            Self::IDENTITY
        }
    }

    pub fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite() && self.w.is_finite()
    }

    /// Rotates `v`.
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let u = Vec3::new(self.x, self.y, self.z);
        let t = u.cross(v) * 2.0;
        v + t * self.w + u.cross(t)
    }

    pub fn forward(self) -> Vec3 {
        self.rotate(Vec3::FORWARD)
    }

    pub fn up(self) -> Vec3 {
        self.rotate(Vec3::UP)
    }

    pub fn right(self) -> Vec3 {
        self.rotate(Vec3::RIGHT)
    }

    /// Angle in radians between two orientations, in `[0, π]`.
    pub fn angle_to(self, o: Self) -> f32 {
        let d = self.dot(o).abs().min(1.0);
        2.0 * d.acos()
    }

    /// Spherical interpolation along the shortest arc.
    pub fn slerp(self, o: Self, t: f32) -> Self {
        let mut d = self.dot(o);
        let mut o = o;
        if d < 0.0 {
            d = -d;
            o = Self::new(-o.x, -o.y, -o.z, -o.w);
        }
        if d > 0.9995 {
            return Self::new(
                self.x + (o.x - self.x) * t,
                self.y + (o.y - self.y) * t,
                self.z + (o.z - self.z) * t,
                self.w + (o.w - self.w) * t,
            )
            .normalize();
        }
        let theta = d.min(1.0).acos();
        let sin_theta = theta.sin();
        let a = ((1.0 - t) * theta).sin() / sin_theta;
        let b = (t * theta).sin() / sin_theta;
        Self::new(
            self.x * a + o.x * b,
            self.y * a + o.y * b,
            self.z * a + o.z * b,
            self.w * a + o.w * b,
        )
        .normalize()
    }

    /// Splits `self` into `swing * twist`, where `twist` rotates about `axis`.
    pub fn swing_twist(self, axis: Vec3) -> (Self, Self) {
        let a = axis.normalize_or(Vec3::UP);
        let r = Vec3::new(self.x, self.y, self.z);
        let p = a * r.dot(a);
        let twist = Self::new(p.x, p.y, p.z, self.w);
        let twist = if twist.length() <= EPSILON {
            Self::IDENTITY
        } else {
            twist.normalize()
        };
        (self * twist.conjugate(), twist)
    }

    /// Yaw of the orientation that stays well defined when looking straight up
    /// or down: the local up vector stands in for the forward vector only near
    /// gimbal lock (|pitch| > ~45°), so head roll does not pull yaw during
    /// normal looking slightly up or down.
    pub fn robust_yaw(self) -> f32 {
        let f = self.forward();
        let u = self.up();
        let blend = ((f.y.abs() - 0.7) / 0.25).clamp(0.0, 1.0);
        // Looking down, local up leans forward; looking up, it leans backward.
        let k = if f.y < 0.0 { blend } else { -blend };
        let h = f.horizontal() + u.horizontal() * k;
        h.yaw().unwrap_or(0.0)
    }
}

impl Mul for Quat {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self::new(
            self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
            self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
        )
    }
}

impl Vec3 {
    fn normalize_or_else(self, f: impl FnOnce() -> Vec3) -> Vec3 {
        let len = self.length();
        if len.is_finite() && len > EPSILON {
            self / len
        } else {
            f().normalize_or(Vec3::UP)
        }
    }
}

/// Rigid transform: rotation followed by translation.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Transform {
    pub position: Vec3,
    pub rotation: Quat,
}

impl Transform {
    pub const IDENTITY: Self = Self {
        position: Vec3::ZERO,
        rotation: Quat::IDENTITY,
    };

    pub const fn new(position: Vec3, rotation: Quat) -> Self {
        Self { position, rotation }
    }

    /// Maps a point from local to parent space.
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        self.position + self.rotation.rotate(p)
    }

    pub fn inverse(&self) -> Self {
        let inv = self.rotation.conjugate();
        Self::new(inv.rotate(-self.position), inv)
    }

    pub fn is_finite(&self) -> bool {
        self.position.is_finite() && self.rotation.is_finite()
    }

    /// Converts a `snail_core::Pose` (velocities are dropped).
    pub fn from_pose(pose: &Pose) -> Self {
        Self::new(
            Vec3::from_array(pose.position),
            Quat::from_array(pose.orientation).normalize(),
        )
    }
}

impl Mul for Transform {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self::new(self.transform_point(o.position), self.rotation * o.rotation)
    }
}

/// Wraps an angle to `(-π, π]`.
pub fn wrap_angle(a: f32) -> f32 {
    use core::f32::consts::{PI, TAU};
    if !a.is_finite() {
        return 0.0;
    }
    let mut r = a % TAU;
    if r > PI {
        r -= TAU;
    } else if r <= -PI {
        r += TAU;
    }
    r
}

/// Signed shortest difference `to - from`, wrapped to `(-π, π]`.
pub fn angle_diff(from: f32, to: f32) -> f32 {
    wrap_angle(to - from)
}

/// Smoothstep on `[0, 1]`.
pub fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Linear remap of `v` from `[a, b]` to `[0, 1]`, clamped.
pub fn unlerp(a: f32, b: f32, v: f32) -> f32 {
    if (b - a).abs() <= EPSILON {
        return if v >= b { 1.0 } else { 0.0 };
    }
    ((v - a) / (b - a)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::{FRAC_PI_2, PI};

    fn close(a: f32, b: f32, eps: f32) -> bool {
        (a - b).abs() <= eps
    }

    fn vclose(a: Vec3, b: Vec3, eps: f32) -> bool {
        a.distance(b) <= eps
    }

    #[test]
    fn yaw_round_trips_and_matches_quaternion() {
        for i in -17..=17 {
            let yaw = i as f32 * 0.18;
            let dir = Vec3::from_yaw(yaw);
            assert!(close(dir.yaw().unwrap(), wrap_angle(yaw), 1e-5));
            let q = Quat::from_yaw(yaw);
            assert!(vclose(q.forward(), dir, 1e-5));
            assert!(close(angle_diff(q.robust_yaw(), yaw), 0.0, 1e-4));
        }
    }

    #[test]
    fn positive_yaw_turns_left() {
        // Counter-clockwise from above: facing -Z, +90° faces -X (left).
        assert!(vclose(
            Vec3::from_yaw(FRAC_PI_2),
            Vec3::new(-1.0, 0.0, 0.0),
            1e-6
        ));
    }

    #[test]
    fn robust_yaw_survives_looking_straight_down_and_up() {
        for &yaw in &[0.0_f32, 1.0, -2.5] {
            for &pitch in &[-FRAC_PI_2, -1.4, 1.4, FRAC_PI_2] {
                let q = Quat::from_yaw(yaw) * Quat::from_axis_angle(Vec3::RIGHT, pitch);
                assert!(
                    close(angle_diff(q.robust_yaw(), yaw), 0.0, 1e-3),
                    "yaw {yaw} pitch {pitch} got {}",
                    q.robust_yaw()
                );
            }
        }
    }

    #[test]
    fn robust_yaw_is_continuous_across_pitch() {
        let yaw = 0.7;
        let mut prev = None;
        for i in -90..=90 {
            let pitch = i as f32 * PI / 180.0 * 0.999;
            let q = Quat::from_yaw(yaw) * Quat::from_axis_angle(Vec3::RIGHT, pitch);
            let y = q.robust_yaw();
            if let Some(p) = prev {
                assert!(angle_diff(p, y).abs() < 0.02);
            }
            prev = Some(y);
        }
    }

    #[test]
    fn rotate_and_multiply_agree() {
        let a = Quat::from_axis_angle(Vec3::new(0.3, 1.0, -0.2), 0.8);
        let b = Quat::from_axis_angle(Vec3::new(-1.0, 0.1, 0.4), -1.3);
        let v = Vec3::new(0.2, -0.5, 1.1);
        assert!(vclose((a * b).rotate(v), a.rotate(b.rotate(v)), 1e-5));
    }

    #[test]
    fn look_rotation_builds_requested_axes() {
        let f = Vec3::new(0.3, -0.2, -1.0).normalize_or(Vec3::FORWARD);
        let q = Quat::look_rotation(f, Vec3::UP);
        assert!(vclose(q.forward(), f, 1e-5));
        assert!(q.up().y > 0.9);
        // Degenerate up still yields a valid rotation.
        let q = Quat::look_rotation(Vec3::UP, Vec3::UP);
        assert!(vclose(q.forward(), Vec3::UP, 1e-5));
        assert!(close(q.length(), 1.0, 1e-5));
    }

    #[test]
    fn up_forward_keeps_up_exact() {
        let up = Vec3::new(0.2, 1.0, 0.1).normalize_or(Vec3::UP);
        let q = Quat::from_up_forward(up, Vec3::new(1.0, 0.0, -1.0), Vec3::RIGHT);
        assert!(vclose(q.up(), up, 1e-5));
        assert!(q.forward().dot(Vec3::new(1.0, 0.0, -1.0)) > 0.9);
        // Forward parallel to up: falls back to the given right axis.
        let q = Quat::from_up_forward(Vec3::UP, Vec3::UP, Vec3::RIGHT);
        assert!(vclose(q.right(), Vec3::RIGHT, 1e-5));
        assert!(vclose(q.up(), Vec3::UP, 1e-5));
    }

    #[test]
    fn rotation_arc_handles_opposite_vectors() {
        let q = Quat::from_rotation_arc(Vec3::UP, Vec3::DOWN);
        assert!(vclose(q.rotate(Vec3::UP), Vec3::DOWN, 1e-5));
        let q = Quat::from_rotation_arc(Vec3::UP, Vec3::RIGHT);
        assert!(vclose(q.rotate(Vec3::UP), Vec3::RIGHT, 1e-5));
    }

    #[test]
    fn slerp_endpoints_and_midpoint() {
        let a = Quat::from_yaw(0.0);
        let b = Quat::from_yaw(1.0);
        assert!(a.slerp(b, 0.0).angle_to(a) < 1e-3);
        assert!(a.slerp(b, 1.0).angle_to(b) < 1e-3);
        assert!(a.slerp(b, 0.5).angle_to(Quat::from_yaw(0.5)) < 1e-3);
    }

    #[test]
    fn swing_twist_recomposes() {
        let q = Quat::from_yaw(0.9) * Quat::from_axis_angle(Vec3::RIGHT, 0.4);
        let (swing, twist) = q.swing_twist(Vec3::UP);
        assert!((swing * twist).angle_to(q) < 1e-3);
        assert!(close(angle_diff(twist.robust_yaw(), 0.9), 0.0, 1e-3));
    }

    #[test]
    fn transform_inverse() {
        let t = Transform::new(Vec3::new(1.0, 2.0, 3.0), Quat::from_yaw(0.6));
        let p = Vec3::new(-0.4, 0.2, 0.9);
        assert!(vclose(
            t.inverse().transform_point(t.transform_point(p)),
            p,
            1e-5
        ));
    }

    #[test]
    fn robust_yaw_ignores_head_roll_at_moderate_pitch() {
        let deg = core::f32::consts::PI / 180.0;
        let q = Quat::from_axis_angle(Vec3::RIGHT, -15.0 * deg)
            * Quat::from_axis_angle(Vec3::FORWARD, 30.0 * deg);
        assert!(
            q.robust_yaw().abs() < 2.0 * deg,
            "roll leaked into robust_yaw: {:.2}°",
            q.robust_yaw().to_degrees()
        );
    }

    #[test]
    fn degenerate_values_never_produce_nan() {
        assert_eq!(Vec3::ZERO.normalize_or(Vec3::UP), Vec3::UP);
        assert_eq!(Quat::new(0.0, 0.0, 0.0, 0.0).normalize(), Quat::IDENTITY);
        assert_eq!(
            Quat::new(f32::NAN, 0.0, 0.0, 1.0).normalize(),
            Quat::IDENTITY
        );
        assert_eq!(wrap_angle(f32::INFINITY), 0.0);
        assert!(Vec3::UP.yaw().is_none());
    }
}
