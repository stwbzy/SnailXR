//! Analytic two-bone IK (hip → knee → ankle, shoulder → elbow → wrist).
//!
//! Closed form, no iterations: the same input always gives the same joint,
//! and bone lengths are preserved exactly.

use crate::math::{Quat, Vec3, EPSILON};

/// Solved chain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TwoBone {
    /// Middle joint (knee / elbow).
    pub mid: Vec3,
    /// Reached end point; differs from the target only when it is out of reach.
    pub end: Vec3,
    /// Unit direction the joint bends towards (perpendicular to root → end).
    pub bend: Vec3,
}

/// Soft IK: beyond this fraction of the full length, the reach approaches
/// full extension exponentially instead of linearly. Near a straight joint
/// the middle joint is extremely sensitive to the target distance (it moves
/// like `sqrt`); softening removes the knee "pop" when the leg straightens and
/// never lets the bend plane become undefined.
const SOFT_START: f32 = 0.94;

/// Places the middle joint of `root → mid → end` so the end reaches `target`
/// (or as close as the bones allow), bending towards `pole`.
pub fn solve_two_bone(root: Vec3, target: Vec3, upper: f32, lower: f32, pole: Vec3) -> TwoBone {
    let upper = upper.max(EPSILON);
    let lower = lower.max(EPSILON);
    let to_target = target - root;
    let dir = to_target.normalize_or(Vec3::DOWN);
    let min_reach = (upper - lower).abs() + 1.0e-3;
    let d = soft_reach(to_target.length(), upper + lower).max(min_reach);
    let end = root + dir * d;

    let bend = perpendicular_towards(dir, pole - root);
    let cos_root = ((upper * upper + d * d - lower * lower) / (2.0 * upper * d)).clamp(-1.0, 1.0);
    let sin_root = (1.0 - cos_root * cos_root).max(0.0).sqrt();
    let mid = root + dir * (upper * cos_root) + bend * (upper * sin_root);
    TwoBone { mid, end, bend }
}

/// Distance the chain actually reaches for a target at `d`, total length `full`.
fn soft_reach(d: f32, full: f32) -> f32 {
    let start = full * SOFT_START;
    if d.is_nan() || d <= start {
        return d.max(0.0);
    }
    let soft = full - start;
    start + soft * (1.0 - (-(d - start) / soft).exp())
}

/// Orientation for a joint tracker: local +Y along `along` (towards the
/// parent), local -Z towards `facing`.
pub fn joint_rotation(along: Vec3, facing: Vec3) -> Quat {
    let side = along.cross(Vec3::BACK);
    Quat::from_up_forward(along, facing, side)
}

/// Unit vector perpendicular to `dir`, as close as possible to `hint`.
fn perpendicular_towards(dir: Vec3, hint: Vec3) -> Vec3 {
    let p = hint - dir * hint.dot(dir);
    if p.length_squared() > 1.0e-8 {
        return p.normalize_or(Vec3::FORWARD);
    }
    // Pole on the chain line: any stable perpendicular.
    let alt = if dir.dot(Vec3::FORWARD).abs() < 0.9 {
        Vec3::FORWARD
    } else {
        Vec3::UP
    };
    (alt - dir * alt.dot(dir)).normalize_or(Vec3::RIGHT)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THIGH: f32 = 0.42;
    const SHIN: f32 = 0.42;

    fn check_lengths(root: Vec3, s: &TwoBone) {
        assert!((root.distance(s.mid) - THIGH).abs() < 1e-4);
        assert!((s.mid.distance(s.end) - SHIN).abs() < 1e-4);
    }

    #[test]
    fn reachable_target_is_hit_and_bends_towards_pole() {
        let hip = Vec3::new(0.0, 0.9, 0.0);
        let ankle = Vec3::new(0.0, 0.3, 0.0);
        let s = solve_two_bone(hip, ankle, THIGH, SHIN, hip + Vec3::FORWARD);
        check_lengths(hip, &s);
        assert!(s.end.distance(ankle) < 1e-5);
        assert!(s.mid.z < -0.2, "knee should point forward: {:?}", s.mid);
        assert!((s.mid.y - 0.6).abs() < 1e-4);
    }

    #[test]
    fn out_of_reach_extends_towards_target() {
        let hip = Vec3::new(0.0, 1.0, 0.0);
        let s = solve_two_bone(
            hip,
            Vec3::new(0.0, -1.0, 0.0),
            THIGH,
            SHIN,
            hip + Vec3::FORWARD,
        );
        check_lengths(hip, &s);
        assert!(s.end.x.abs() < 1e-6 && s.end.y < hip.y - 0.8);
        // Nearly straight, still bending slightly forward (no flip).
        assert!(s.mid.z <= 0.0);
    }

    #[test]
    fn too_close_and_degenerate_inputs_stay_finite() {
        let hip = Vec3::new(0.0, 1.0, 0.0);
        for target in [hip, hip + Vec3::new(0.0, -0.001, 0.0)] {
            for pole in [hip, hip + Vec3::DOWN, Vec3::new(f32::NAN, 0.0, 0.0)] {
                let s = solve_two_bone(hip, target, THIGH, SHIN, pole);
                assert!(s.mid.is_finite() && s.end.is_finite() && s.bend.is_finite());
            }
        }
    }

    #[test]
    fn small_target_motion_gives_small_knee_motion() {
        let hip = Vec3::new(0.0, 0.9, 0.0);
        let mut prev = None;
        for i in 0..200 {
            let ankle = Vec3::new(0.0, 0.2 + i as f32 * 0.002, -0.1);
            let s = solve_two_bone(hip, ankle, THIGH, SHIN, hip + Vec3::FORWARD);
            if let Some(p) = prev {
                let p: TwoBone = p;
                assert!(p.mid.distance(s.mid) < 0.01);
            }
            prev = Some(s);
        }
    }

    #[test]
    fn soft_reach_is_continuous_monotonic_and_bounded() {
        let full = THIGH + SHIN;
        let mut prev = 0.0;
        for i in 0..400 {
            let d = i as f32 * 0.005;
            let r = soft_reach(d, full);
            assert!(r >= prev && r <= full);
            if d <= full * SOFT_START {
                assert_eq!(r, d);
            }
            // Never steeper than the input (no amplification).
            assert!(r - prev <= 0.005 + 1e-6);
            prev = r;
        }
    }

    #[test]
    fn joint_rotation_axes() {
        let q = joint_rotation(Vec3::UP, Vec3::FORWARD);
        assert!(q.up().distance(Vec3::UP) < 1e-5);
        assert!(q.forward().distance(Vec3::FORWARD) < 1e-5);
        let q = joint_rotation(Vec3::FORWARD, Vec3::FORWARD);
        assert!(q.is_finite() && (q.length() - 1.0).abs() < 1e-4);
    }
}
