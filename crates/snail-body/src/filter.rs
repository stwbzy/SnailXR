//! Smoothing primitives: One Euro filters for points and orientations.
//!
//! All filters are deterministic and take an explicit `dt`. A `dt` that is not
//! finite or not positive leaves the state untouched; a gap longer than
//! [`MAX_GAP_S`] re-seeds the filter with the new input (after a tracking loss
//! the old state is worthless, and blending from it would drag the body).

use core::f32::consts::TAU;

use crate::math::{Quat, Vec3};

/// Longer gaps than this restart a filter from the current input.
pub const MAX_GAP_S: f32 = 0.25;
/// Smallest positive `dt` used in finite-difference speed estimates (prevents
/// `delta / dt` from overflowing to `Inf` and poisoning the filter with `NaN`).
const MIN_DT_S: f32 = 1.0e-5;
const MAX_RAW_SPEED: f32 = 1.0e4;

fn usable_dt(dt: f32) -> bool {
    dt.is_finite() && dt > 0.0
}

fn alpha(cutoff_hz: f32, dt: f32) -> f32 {
    let tau = 1.0 / (TAU * cutoff_hz);
    1.0 / (1.0 + tau / dt)
}

/// One Euro filter parameters (Casiez et al., CHI 2012).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OneEuroParams {
    /// Cutoff at rest, Hz. Lower = steadier when still.
    pub min_cutoff: f32,
    /// Cutoff increase per unit of speed. Higher = less lag when moving.
    pub beta: f32,
    /// Cutoff for the speed estimate, Hz.
    pub d_cutoff: f32,
    /// `false` passes input through untouched.
    pub enabled: bool,
}

impl OneEuroParams {
    pub const PASSTHROUGH: Self = Self {
        min_cutoff: 1.0,
        beta: 0.0,
        d_cutoff: 1.0,
        enabled: false,
    };

    /// Maps the user `smoothing` setting (`0..=1`) to parameters. `0` is a pass
    /// through; `1` rests at 0.5 Hz. `beta` is in units of the filtered value per
    /// second (m/s for positions, rad/s for rotations).
    pub fn from_smoothing(smoothing: f32, beta: f32) -> Self {
        let s = if smoothing.is_finite() {
            smoothing.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if s <= 0.0 {
            return Self::PASSTHROUGH;
        }
        // Geometric interpolation 12 Hz → 0.5 Hz.
        let min_cutoff = 12.0 * (0.5_f32 / 12.0).powf(s);
        Self {
            min_cutoff,
            beta,
            d_cutoff: 1.0,
            enabled: true,
        }
    }
}

/// One Euro filter over a 3D point.
#[derive(Clone, Copy, Debug)]
pub struct OneEuroVec3 {
    pub params: OneEuroParams,
    value: Option<Vec3>,
    speed: f32,
}

impl OneEuroVec3 {
    pub fn new(params: OneEuroParams) -> Self {
        Self {
            params,
            value: None,
            speed: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.value = None;
        self.speed = 0.0;
    }

    pub fn value(&self) -> Option<Vec3> {
        self.value
    }

    pub fn update(&mut self, x: Vec3, dt: f32) -> Vec3 {
        if !x.is_finite() {
            return self.value.unwrap_or(Vec3::ZERO);
        }
        if !self.params.enabled {
            self.value = Some(x);
            self.speed = 0.0;
            return x;
        }
        let prev = match self.value {
            Some(p) if usable_dt(dt) && dt <= MAX_GAP_S => p,
            Some(p) if !usable_dt(dt) => return p,
            _ => {
                self.value = Some(x);
                self.speed = 0.0;
                return x;
            }
        };
        let dt = dt.max(MIN_DT_S);
        let raw_speed = ((x - prev).length() / dt).min(MAX_RAW_SPEED);
        if !raw_speed.is_finite() {
            return prev;
        }
        self.speed += (raw_speed - self.speed) * alpha(self.params.d_cutoff, dt);
        let cutoff = self.params.min_cutoff + self.params.beta * self.speed;
        let out = prev.lerp(x, alpha(cutoff, dt));
        self.value = Some(out);
        out
    }
}

/// One Euro filter over an orientation (slerp towards the input).
#[derive(Clone, Copy, Debug)]
pub struct OneEuroQuat {
    pub params: OneEuroParams,
    value: Option<Quat>,
    speed: f32,
}

impl OneEuroQuat {
    pub fn new(params: OneEuroParams) -> Self {
        Self {
            params,
            value: None,
            speed: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.value = None;
        self.speed = 0.0;
    }

    pub fn value(&self) -> Option<Quat> {
        self.value
    }

    pub fn update(&mut self, q: Quat, dt: f32) -> Quat {
        if !q.is_finite() {
            return self.value.unwrap_or(Quat::IDENTITY);
        }
        let q = q.normalize();
        if !self.params.enabled {
            self.value = Some(q);
            self.speed = 0.0;
            return q;
        }
        let prev = match self.value {
            Some(p) if usable_dt(dt) && dt <= MAX_GAP_S => p,
            Some(p) if !usable_dt(dt) => return p,
            _ => {
                self.value = Some(q);
                self.speed = 0.0;
                return q;
            }
        };
        let dt = dt.max(MIN_DT_S);
        let raw_speed = (prev.angle_to(q) / dt).min(MAX_RAW_SPEED);
        if !raw_speed.is_finite() {
            return prev;
        }
        self.speed += (raw_speed - self.speed) * alpha(self.params.d_cutoff, dt);
        let cutoff = self.params.min_cutoff + self.params.beta * self.speed;
        let out = prev.slerp(q, alpha(cutoff, dt));
        self.value = Some(out);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 90.0;

    #[test]
    fn passthrough_returns_input() {
        let mut f = OneEuroVec3::new(OneEuroParams::from_smoothing(0.0, 1.0));
        let a = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(f.update(a, DT), a);
        let b = Vec3::new(1.5, 2.0, 3.0);
        assert_eq!(f.update(b, DT), b);
    }

    #[test]
    fn jitter_is_attenuated_and_steps_converge() {
        let mut f = OneEuroVec3::new(OneEuroParams::from_smoothing(0.6, 1.0));
        let base = Vec3::new(0.0, 1.6, 0.0);
        f.update(base, DT);
        let mut max_dev = 0.0_f32;
        for i in 0..900 {
            // ±5 mm alternating noise.
            let n = if i % 2 == 0 { 0.005 } else { -0.005 };
            let out = f.update(base + Vec3::new(n, 0.0, 0.0), DT);
            max_dev = max_dev.max(out.distance(base));
        }
        assert!(max_dev < 0.002, "jitter leaked: {max_dev}");
        let target = base + Vec3::new(0.3, 0.0, 0.0);
        let mut out = base;
        for _ in 0..180 {
            out = f.update(target, DT);
        }
        assert!(out.distance(target) < 0.005);
    }

    #[test]
    fn invalid_dt_keeps_state_and_long_gap_reseeds() {
        let mut f = OneEuroVec3::new(OneEuroParams::from_smoothing(0.8, 1.0));
        let a = Vec3::new(0.0, 1.0, 0.0);
        f.update(a, DT);
        assert_eq!(f.update(Vec3::new(5.0, 0.0, 0.0), 0.0), a);
        assert_eq!(f.update(Vec3::new(5.0, 0.0, 0.0), f32::NAN), a);
        assert_eq!(f.update(Vec3::new(f32::NAN, 0.0, 0.0), DT), a);
        let far = Vec3::new(2.0, 1.0, 0.0);
        assert_eq!(f.update(far, 1.0), far);
    }

    #[test]
    fn quat_filter_converges_and_stays_unit() {
        let mut f = OneEuroQuat::new(OneEuroParams::from_smoothing(0.5, 1.0));
        f.update(Quat::IDENTITY, DT);
        let target = Quat::from_yaw(1.0);
        let mut out = Quat::IDENTITY;
        for _ in 0..270 {
            out = f.update(target, DT);
            assert!((out.length() - 1.0).abs() < 1e-4);
        }
        assert!(out.angle_to(target) < 0.01);
    }

    #[test]
    fn tiny_dt_never_poisons_filters_and_passthrough_ignores_zero_dt() {
        let mut vf = OneEuroVec3::new(OneEuroParams::from_smoothing(0.5, 1.0));
        let mut qf = OneEuroQuat::new(OneEuroParams::from_smoothing(0.5, 1.0));
        vf.update(Vec3::ZERO, DT);
        qf.update(Quat::IDENTITY, DT);
        let tiny = 1.0e-40_f32;
        assert!(vf.update(Vec3::new(0.2, 0.0, 0.0), tiny).is_finite());
        assert!(vf.update(Vec3::new(0.3, 0.0, 0.0), DT).is_finite());
        assert!(qf.update(Quat::from_yaw(0.5), tiny).is_finite());
        let q_next = qf.update(Quat::from_yaw(0.6), DT);
        assert!(q_next.is_finite() && q_next.angle_to(Quat::from_yaw(0.6)) < 0.6);

        let mut pass = OneEuroVec3::new(OneEuroParams::PASSTHROUGH);
        pass.update(Vec3::ZERO, DT);
        let target = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(pass.update(target, 0.0), target);
    }
}
