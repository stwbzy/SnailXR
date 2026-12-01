//! Long session without a headset: 30 simulated minutes of standing, walking,
//! turning, crouching, reaching and tracking loss, repeated. Nothing may
//! drift: every cycle ends standing at the same spot and the body must end
//! up in the same place relative to the head each time.

use core::f32::consts::{FRAC_PI_2, TAU};

use snail_body::math::{smoothstep, Quat, Transform, Vec3};
use snail_body::skeleton::BodyProportions;
use snail_body::{BodyConfig, BodyEstimator, BodyInput, TrackerRole, TrackerSet};

const RATE_HZ: f64 = 90.0;
const CYCLE_S: f32 = 120.0;
const CYCLES: usize = 15;
/// Same per-frame limit as the scenario gates.
const MAX_JUMP_M: f32 = 0.05;

/// Small deterministic wobble in `[-1, 1]`.
fn wobble(t: f32, seed: f32) -> f32 {
    0.6 * (t * 1.37 + seed).sin() + 0.4 * (t * 3.11 + seed * 2.3).sin()
}

/// ~2 mm headset noise plus ~1 cm slow sway.
fn jitter(t: f32) -> Vec3 {
    Vec3::new(
        0.002 * (t * 91.0).sin() + 0.008 * wobble(t * 0.4, 1.0),
        0.002 * (t * 83.0).sin() + 0.003 * wobble(t * 0.3, 2.0),
        0.002 * (t * 77.0).sin() + 0.008 * wobble(t * 0.4, 3.0),
    )
}

fn window(c: f32, from: f32, len: f32) -> Option<f32> {
    (c >= from && c < from + len).then(|| (c - from) / len)
}

/// Bend down and back up within `u` in `[0, 1]` (hold in the middle).
fn dip(u: f32) -> f32 {
    if u < 0.3 {
        smoothstep(u / 0.3)
    } else if u < 0.6 {
        1.0
    } else if u < 0.9 {
        1.0 - smoothstep((u - 0.6) / 0.3)
    } else {
        0.0
    }
}

/// One cycle, `c` seconds into it:
/// - 0–40 stand, 40–56 walk a 1 m circle back to the start,
/// - 56–60 stand, 60–72 turn 360° in place, 72–84 crouch twice,
/// - 84–92 reach forward twice, 92–97 controllers lost,
/// - 97–97.5 headset lost, 97.5–120 stand.
fn sample(time_s: f64) -> BodyInput {
    let p = BodyProportions::from_height(1.70);
    let t = time_s as f32;
    let c = t % CYCLE_S;
    let mut pos = Vec3::new(0.0, p.eye_height, 0.0);
    let mut yaw = 0.04 * wobble(t * 0.5, 4.0);
    let mut pitch = 0.1 + 0.05 * wobble(t * 0.5, 5.0);
    let mut swing = 0.05 * wobble(t, 6.0);
    if let Some(u) = window(c, 40.0, 16.0) {
        // Circle of radius 1 m, counter-clockwise, starting facing -Z.
        let a = TAU * smoothstep(u);
        let moving = (u * (1.0 - u) * 4.0).min(1.0);
        let phase = t * TAU * 0.9;
        pos += Vec3::new(a.cos() - 1.0, 0.02 * moving * (2.0 * phase).sin(), -a.sin());
        yaw += a;
        pitch += 0.05;
        swing = 0.35 * moving * phase.sin();
    }
    if let Some(u) = window(c, 60.0, 12.0) {
        yaw += TAU * smoothstep(u);
    }
    if let Some(u) = window(c, 72.0, 12.0) {
        let d = dip((u * 2.0) % 1.0);
        pos += Vec3::new(0.0, -p.eye_height * 0.42 * d, -0.04 * d);
        pitch += 0.4 * d;
    }
    if let Some(u) = window(c, 84.0, 8.0) {
        let d = dip((u * 2.0) % 1.0);
        pos += Vec3::new(0.0, -0.15 * d, -0.25 * d);
        pitch += 0.75 * d;
    }
    let body = Quat::from_yaw(yaw);
    let rot = body * Quat::from_axis_angle(Vec3::RIGHT, -pitch);
    // `pos` is the level eye position; the head pitches about the neck.
    let pivot = pos + jitter(t) + body.rotate(p.eye_to_c1);
    let head = Transform::new(pivot - rot.rotate(p.eye_to_c1), rot);
    let arm = 0.62;
    let hand = |side: f32| {
        let fwd = side * arm * swing.sin();
        let local = Vec3::new(0.22 * side, -0.80 + arm * (1.0 - swing.cos()), fwd);
        Transform::new(
            pos + body.rotate(local),
            body * Quat::from_axis_angle(Vec3::RIGHT, -FRAC_PI_2),
        )
    };
    let hands_lost = window(c, 92.0, 5.0).is_some();
    let head_lost = window(c, 97.0, 0.5).is_some();
    BodyInput {
        time_s,
        head: (!head_lost).then_some(head),
        left_hand: (!hands_lost).then(|| hand(-1.0)),
        right_hand: (!hands_lost).then(|| hand(1.0)),
    }
}

/// Where the body sits relative to the head at the end of a cycle.
#[derive(Debug)]
struct Rest {
    waist: Vec3,
    left: Vec3,
    right: Vec3,
}

fn flat(v: Vec3) -> Vec3 {
    Vec3::new(v.x, 0.0, v.z)
}

#[test]
fn thirty_minutes_do_not_drift() {
    let config = BodyConfig {
        trackers: TrackerSet::Six,
        ..BodyConfig::default()
    };
    let mut est = BodyEstimator::new(config).unwrap();
    let frames = (f64::from(CYCLE_S) * CYCLES as f64 * RATE_HZ) as usize;
    let mut failures = Vec::new();
    let mut rests = Vec::new();
    let mut prev: Option<(u32, Vec<(TrackerRole, Vec3)>)> = None;
    let mut max_jump = (0.0_f32, None, 0.0_f64);
    let mut idle_steps = Vec::new();
    for i in 0..frames {
        let time_s = i as f64 / RATE_HZ;
        let c = time_s as f32 % CYCLE_S;
        let input = sample(time_s);
        let steps_before = est.steps_taken();
        let frame = est.update(&input).frame;
        // Standing still (after the first settle) must never step.
        let idle = (2.0..40.0).contains(&c) || (100.0..CYCLE_S).contains(&c);
        if idle && (i as f64) > 2.0 * RATE_HZ && est.steps_taken() > steps_before {
            idle_steps.push(time_s);
        }
        let Some(frame) = frame else {
            prev = None;
            continue;
        };
        let now: Vec<_> = frame
            .trackers
            .iter()
            .map(|tr| (tr.role, tr.pose.position))
            .collect();
        if let Some(bad) = now.iter().find(|(_, p)| !p.is_finite()) {
            failures.push(format!("{time_s:.2}s: {:?} is not finite", bad.0));
            break;
        }
        // Includes coming back from the lost headset (it returns where it
        // was, so the body must carry on without a re-placement).
        if let Some((rev, before)) = &prev {
            if *rev == frame.revision {
                for ((role, a), (_, b)) in before.iter().zip(&now) {
                    let d = (*b - *a).length();
                    if d > max_jump.0 {
                        max_jump = (d, Some(*role), time_s);
                    }
                }
            }
        }
        prev = Some((frame.revision, now));
        if i % (f64::from(CYCLE_S) * RATE_HZ) as usize
            == (f64::from(CYCLE_S) * RATE_HZ) as usize - 1
        {
            let head = flat(input.head.unwrap().position);
            let at = |role| flat(frame.tracker(role).unwrap().pose.position) - head;
            rests.push(Rest {
                waist: at(TrackerRole::Waist),
                left: at(TrackerRole::LeftFoot),
                right: at(TrackerRole::RightFoot),
            });
        }
    }
    if !idle_steps.is_empty() {
        failures.push(format!("stepped while standing still at {idle_steps:?}"));
    }
    if max_jump.0 > MAX_JUMP_M {
        failures.push(format!(
            "{:?} jumped {} m at {:.2}s",
            max_jump.1, max_jump.0, max_jump.2
        ));
    }
    // Sanity: the walks really stepped.
    if est.steps_taken() < 8 * CYCLES as u64 {
        failures.push(format!(
            "only {} steps in {CYCLES} walks",
            est.steps_taken()
        ));
    }
    assert_eq!(rests.len(), CYCLES);
    for (n, r) in rests.iter().enumerate() {
        let mid = (r.left + r.right) * 0.5;
        let width = (r.left - r.right).length();
        if r.waist.length() > 0.15 || mid.length() > 0.2 || !(0.1..=0.5).contains(&width) {
            failures.push(format!("cycle {n}: body not under the head: {r:?}"));
        }
        let first = &rests[0];
        let drift = (r.waist - first.waist)
            .length()
            .max((mid - (first.left + first.right) * 0.5).length());
        if drift > 0.05 {
            failures.push(format!("cycle {n}: drifted {drift} m from cycle 0: {r:?}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
